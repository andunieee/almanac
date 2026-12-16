//! Dictation: what the user said (or typed) put into a ledger's view by a model, which works
//! it like the user would. It sees the form, fills its fields and, when asked to add what was said,
//! presses the state module's own buttons, so the state module turns it into entries as it does for
//! the user (units, choices) and rejects what it doesn't take, which the model then reads. Nothing
//! needs to know the entries' shape besides the state module.

use crate::{
    engine::Engine,
    view::{Input, ViewTree, Widget},
};
use rigatonn::Store;
use rigatonn_llm::{
    Call, Client, Provider, Tool, Turn,
    agent::{Stop, Tools, converse},
};
use serde_json::{Value, json};
use std::fmt::Write;

/// Model replies before giving up: a few entries, each filled, added and checked.
const MAX_STEPS: usize = 40;
/// The longest description of the view the model is given, in bytes.
const MAX_DESCRIPTION: usize = 12_000;
/// Items of a list described, the first ones.
const MAX_ITEMS: usize = 8;
/// What a call answered once a later one shows the view as it is.
const OLD_VIEW: &str = "(the view as it was then: a later call shows it as it is)";

const SYSTEM: &str = "\
You put what the user of an app said into the form of the view it shows, as they would by hand. \
You see the view as a list of elements, each with its id, and work it with tools: \
`fill` sets a field, a choice, a checkbox or which tab shows, and `press` presses a button. \
Every call answers with the view as it is afterwards.

- Fill in only what the user said, or what follows from it plainly. Leave the rest as it is.
- Write values as the field takes them, the way the user would type them: amounts as the form \
  shows them (e.g. 12.50, not cents), choices by one of their values.
- What was said may have been heard wrong by speech recognition: read it as what was likely meant.
- If something can't go anywhere in the form, don't force it: say so at the end.
{mode}
When you're done, stop calling tools and reply to the user with one or two short sentences: \
what you did, and what you couldn't.";

const FILL_ONLY: &str = "\
- Don't submit anything: the user checks the form and submits it themselves. Fill in one entry \
  only: if they said several, fill the first and say so.";

const ADD: &str = "\
- Add what the user said: fill the form, press its button to add it, then check what the view \
  says (a notice, an error) before going on. Add one entry per thing said (e.g. two expenses \
  are two). If the ledger rejects one, fix it if you can tell how, or else leave it and say \
  why at the end. Don't press anything that deletes or changes what's there already.";

/// What the user asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    /// fill the form in, for the user to check and submit
    Fill,
    /// fill it in and submit it, for each thing said
    Add,
}

/// Has the model put `said` into the view the engine runs. `changed` is called whenever
/// it did something, to redraw. Returns what the model says it did.
pub async fn dictate<S: Store + Send + Sync + 'static>(
    client: &Client,
    provider: &Provider,
    engine: &Engine<S>,
    ledger: &str,
    said: &str,
    mode: Mode,
    changed: &dyn Fn(),
) -> Result<String, String> {
    let system = SYSTEM.replace(
        "{mode}",
        match mode {
            Mode::Fill => FILL_ONLY,
            Mode::Add => ADD,
        },
    );
    let now = chrono::Local::now().format("%A %Y-%m-%d %H:%M");
    let mut history = vec![Turn::User(format!(
        "The ledger is {ledger}. It's {now}.\n\nIts view:\n{}\nThe user said: {said}",
        describe(&engine.view().0)
    ))];
    let conversation = format!("dictate-{}", rigatonn::now_secs());
    let mut form = Form {
        engine,
        mode,
        changed,
    };
    converse(
        client,
        provider,
        &conversation,
        &system,
        &mut history,
        &mut form,
        MAX_STEPS,
        &|_| {},
        &Stop::default(),
    )
    .await
}

/// The view the model works, as the user would.
struct Form<'a, S: Store + 'static> {
    engine: &'a Engine<S>,
    mode: Mode,
    changed: &'a dyn Fn(),
}

impl<S: Store + Send + Sync + 'static> Tools for Form<'_, S> {
    fn tools(&self) -> Vec<Tool> {
        tools(self.mode)
    }

    fn call(
        &mut self,
        call: &Call,
    ) -> impl std::future::Future<Output = Result<String, String>> + Send {
        let result = act(self.engine, self.mode, call).map(|()| {
            (self.changed)();
            describe(&self.engine.view().0)
        });
        std::future::ready(result)
    }

    fn step(&self, call: &Call, _: &str, _: bool) -> String {
        call.name.clone()
    }

    /// Only the last view a call answered with is kept whole, as each is the whole view.
    fn forget(&self, history: &mut [Turn]) {
        let mut answered = history
            .iter_mut()
            .rev()
            .filter_map(|turn| match turn {
                Turn::Results(outcomes) => Some(outcomes),
                _ => None,
            })
            .flat_map(|outcomes| outcomes.iter_mut().rev())
            .filter(|outcome| !outcome.error);
        answered.next();
        for outcome in answered {
            outcome.content = OLD_VIEW.into();
        }
    }
}

fn tools(mode: Mode) -> Vec<Tool> {
    let mut tools = vec![Tool {
        name: "fill",
        description: "Sets a field (input), a choice (select), a checkbox, a slider, or the tab \
                      tabs show. Answers with the view afterwards.",
        parameters: json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "the element's id" },
                "value": {
                    "description": "text or a number for a field (empty clears it), an option's \
                                    value for a choice, true or false for a checkbox, a number \
                                    for a slider, a tab's id for tabs",
                    "type": ["string", "number", "boolean"]
                }
            },
            "required": ["id", "value"]
        }),
    }];
    if mode == Mode::Add {
        tools.push(Tool {
            name: "press",
            description: "Presses a button, or Enter in a field. Answers with the view afterwards.",
            parameters: json!({
                "type": "object",
                "properties": { "id": { "type": "string", "description": "the element's id" } },
                "required": ["id"]
            }),
        });
    }
    tools
}

/// Does what the model called for, or says why it can't.
fn act<S: Store + Send + Sync + 'static>(
    engine: &Engine<S>,
    mode: Mode,
    call: &Call,
) -> Result<(), String> {
    let id = call.arguments["id"]
        .as_str()
        .ok_or("Which element? Give its id.")?;
    let view = engine.view().0;
    let widget = view
        .elements
        .get(id)
        .ok_or_else(|| format!("There's no element {id} showing."))?;
    let value = &call.arguments["value"];
    let text = || match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let inputs = match (call.name.as_str(), widget) {
        (_, w) if !enabled(w) => return Err(format!("{id} is disabled.")),
        ("fill", Widget::Input { .. }) => vec![Input::Text { value: text() }, Input::Commit],
        ("fill", Widget::Select { options, .. }) => {
            let value = text();
            // the model may go by what it reads, the label
            let option = options
                .iter()
                .find(|o| o.value == value)
                .or_else(|| options.iter().find(|o| o.label == value))
                .ok_or_else(|| {
                    format!("{value:?} isn't one of {id}'s options: give one of their values.")
                })?;
            vec![Input::Select {
                value: option.value.clone(),
            }]
        }
        ("fill", Widget::Checkbox { .. }) => vec![Input::Checked {
            value: value.as_bool().ok_or("A checkbox takes true or false.")?,
        }],
        ("fill", Widget::Slider { .. }) => vec![Input::Slide {
            value: value
                .as_f64()
                .or_else(|| text().trim().parse().ok())
                .ok_or("A slider takes a number.")?,
        }],
        ("fill", Widget::Tabs { tabs, .. }) => {
            let tab = text();
            if !tabs.iter().any(|t| t.id == tab) {
                return Err(format!("{tab:?} isn't one of {id}'s tabs."));
            }
            vec![Input::Tab { id: tab }]
        }
        ("fill", _) => return Err(format!("{id} can't be filled.")),
        ("press", _) if mode == Mode::Fill => {
            return Err("Nothing is pressed: the user submits it.".into());
        }
        ("press", Widget::Button { .. }) => vec![Input::Press],
        ("press", Widget::Input { .. }) => vec![Input::Submit],
        ("press", _) => return Err(format!("{id} can't be pressed.")),
        (name, _) => return Err(format!("There's no tool {name}.")),
    };
    for input in inputs {
        engine.input(id, input);
    }
    // a press may have added entries, which the view redraws for soon: the model looks now
    if call.name == "press" {
        engine.refresh();
    }
    Ok(())
}

fn enabled(widget: &Widget) -> bool {
    match widget {
        Widget::Button { enabled, .. }
        | Widget::Input { enabled, .. }
        | Widget::Checkbox { enabled, .. }
        | Widget::Select { enabled, .. }
        | Widget::Slider { enabled, .. } => *enabled,
        _ => true,
    }
}

/// The view as the model reads it: an element a line, nested by indent, with what it says and
/// holds. Only the shown tab and open dialogs, and a list's first items.
pub fn describe(view: &ViewTree) -> String {
    let mut out = String::new();
    for id in &view.root {
        describe_element(view, id, 0, &mut out);
    }
    if out.len() > MAX_DESCRIPTION {
        let mut end = MAX_DESCRIPTION;
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
        out.push_str("\n… (the rest is left out)\n");
    }
    if out.is_empty() {
        out.push_str("(nothing shows)\n");
    }
    out
}

fn describe_element(view: &ViewTree, id: &str, depth: usize, out: &mut String) {
    let Some(widget) = view.elements.get(id) else {
        return;
    };
    let pad = "  ".repeat(depth);
    let quoted = |s: &Option<String>| s.as_ref().map(|s| format!(" {s:?}")).unwrap_or_default();
    let off = |enabled: &bool| if *enabled { "" } else { " (disabled)" };
    let children = |children: &[String], out: &mut String| {
        for child in children {
            describe_element(view, child, depth + 1, out);
        }
    };
    match widget {
        Widget::Column { children: c, .. } | Widget::Row { children: c, .. } => {
            // containers only group: their children are described a level up
            for child in c {
                describe_element(view, child, depth, out);
            }
        }
        Widget::Card {
            title, children: c, ..
        } => {
            let _ = writeln!(out, "{pad}card {id}{}:", quoted(title));
            children(c, out);
        }
        Widget::ItemList { children: c, empty } => {
            if c.is_empty() {
                let _ = writeln!(out, "{pad}list {id}: empty{}", quoted(empty));
                return;
            }
            let _ = writeln!(out, "{pad}list {id}, {} items:", c.len());
            children(&c[..c.len().min(MAX_ITEMS)], out);
            if c.len() > MAX_ITEMS {
                let _ = writeln!(out, "{pad}  … {} more", c.len() - MAX_ITEMS);
            }
        }
        Widget::Tabs { tabs, selected } => {
            let names: Vec<String> = tabs
                .iter()
                .map(|t| format!("{} {:?}", t.id, t.label))
                .collect();
            let _ = writeln!(
                out,
                "{pad}tabs {id}, showing {selected}: {}",
                names.join(", ")
            );
            describe_element(view, selected, depth + 1, out);
        }
        Widget::Tab {
            label, children: c, ..
        } => {
            let _ = writeln!(out, "{pad}tab {id} {label:?}:");
            children(c, out);
        }
        Widget::Dialog {
            open,
            title,
            children: c,
            ..
        } => {
            if *open {
                let _ = writeln!(out, "{pad}dialog {id}{}, open:", quoted(title));
                children(c, out);
            }
        }
        Widget::Text { text, .. } if !text.is_empty() => {
            let _ = writeln!(out, "{pad}text: {text:?}");
        }
        Widget::Notice {
            title,
            text,
            variant,
        } => {
            let _ = writeln!(out, "{pad}notice ({variant}){}: {text:?}", quoted(title));
        }
        Widget::Badge { text, .. } => {
            let _ = writeln!(out, "{pad}badge: {text:?}");
        }
        Widget::Button { label, enabled, .. } => {
            let _ = writeln!(out, "{pad}button {id} {label:?}{}", off(enabled));
        }
        Widget::Input {
            label,
            placeholder,
            error,
            value,
            variant,
            enabled,
        } => {
            let kind = if variant == "number" { " number" } else { "" };
            let _ = write!(
                out,
                "{pad}field {id}{kind}{} = {value:?}{}",
                quoted(label),
                off(enabled)
            );
            if let Some(placeholder) = placeholder {
                let _ = write!(out, ", e.g. {placeholder:?}");
            }
            if !error.is_empty() {
                let _ = write!(out, ", error: {error:?}");
            }
            out.push('\n');
        }
        Widget::Checkbox {
            label,
            checked,
            enabled,
            ..
        } => {
            let _ = writeln!(
                out,
                "{pad}checkbox {id} {label:?} = {checked}{}",
                off(enabled)
            );
        }
        Widget::Select {
            label,
            options,
            selected,
            enabled,
            ..
        } => {
            let options: Vec<String> = options
                .iter()
                .map(|o| {
                    if o.value == o.label {
                        format!("{:?}", o.value)
                    } else {
                        format!("{:?} ({})", o.value, o.label)
                    }
                })
                .collect();
            let _ = writeln!(
                out,
                "{pad}choice {id}{} = {}{}, options: {}",
                quoted(label),
                selected
                    .as_deref()
                    .map_or("none".into(), |s| format!("{s:?}")),
                off(enabled),
                options.join(", ")
            );
        }
        Widget::Slider {
            label,
            value,
            min,
            max,
            step,
            enabled,
        } => {
            let _ = writeln!(
                out,
                "{pad}slider {id}{} = {value}, from {min} to {max} by {step}{}",
                quoted(label),
                off(enabled)
            );
        }
        Widget::Progress { label, value, .. } => {
            let value = value.map_or("busy".into(), |v| format!("{:.0}%", v * 100.));
            let _ = writeln!(out, "{pad}progress{}: {value}", quoted(label));
        }
        Widget::Text { .. } | Widget::Image { .. } | Widget::Divider | Widget::File { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::Renderer;
    use hypereffect::{Handler, ServerMessage, cel, json, ui};

    #[test]
    fn describes_what_the_model_works() {
        let mut r = Renderer::new();
        let messages: Vec<ServerMessage> = vec![
            ServerMessage::signal(json!({"new": {"amount": 3}})),
            ui::card("new").title("New expense").into(),
            ui::input("amount")
                .parent("new")
                .variant("number")
                .label("Amount")
                .bind("new.amount")
                .into(),
            ui::select("who")
                .parent("new")
                .label("Paid by")
                .options(json!([{"value": "a", "label": "Ana"}, {"value": "b", "label": "b"}]))
                .bind("new.who")
                .into(),
            ui::button("add")
                .parent("new")
                .label("Add")
                .disabled(cel("!has(s.new.who)"))
                .on_press(Handler::action("add"))
                .into(),
            ui::dialog("confirm").title("Sure?").open(false).into(),
        ];
        for m in &messages {
            r.apply(m);
        }
        assert_eq!(
            describe(&r.view()),
            "card new \"New expense\":\n\
             \x20 field amount number \"Amount\" = \"3\"\n\
             \x20 choice who \"Paid by\" = none, options: \"a\" (Ana), \"b\"\n\
             \x20 button add \"Add\" (disabled)\n"
        );
    }
}
