//! The state module's hypereffect elements resolved into plain widgets, for the view to draw.
//!
//! A [`Renderer`] keeps the element tree and signals (in a [`Client`], which evaluates the
//! expressions) and hands out [`ViewTree`]s: every attribute resolved, invisible elements left
//! out, so the toolkit only has to draw what it's given. What the user does comes back to
//! [`Renderer::input`] with the element's id: bound controls write their signal, and handlers
//! run, which may fire an [`Action`] for the state module.

use hypereffect::client::{Client, PickedFile, Resolved, ResolvedTree};
use hypereffect::{Action, Component, Log, RendererMessage, ServerMessage, Value};
use std::collections::HashMap;

/// What to draw: the root's children, and every visible element by id.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewTree {
    pub root: Vec<String>,
    pub elements: HashMap<String, Widget>,
}

/// One element. Children are ids into [`ViewTree::elements`]; variants, gaps and alignments are
/// the protocol's names for them (`primary`, `between`, ...).
#[derive(Clone, Debug, PartialEq)]
pub enum Widget {
    Column {
        children: Vec<String>,
        gap: String,
        align: String,
    },
    Row {
        children: Vec<String>,
        gap: String,
        align: String,
        justify: String,
        wrap: bool,
    },
    Card {
        title: Option<String>,
        children: Vec<String>,
        gap: String,
    },
    /// the protocol's `list`
    ItemList {
        children: Vec<String>,
        empty: Option<String>,
    },
    /// reports [`Input::Tab`]; its children are [`Widget::Tab`]s, of which one is shown
    Tabs {
        tabs: Vec<TabInfo>,
        selected: String,
    },
    Tab {
        label: String,
        children: Vec<String>,
        gap: String,
    },
    /// reports [`Input::Dismiss`], when `dismissable`
    Dialog {
        open: bool,
        title: Option<String>,
        children: Vec<String>,
        dismissable: bool,
    },
    Text {
        text: String,
        variant: String,
    },
    Notice {
        title: Option<String>,
        text: String,
        variant: String,
    },
    Badge {
        text: String,
        variant: String,
    },
    Image {
        src: String,
        alt: String,
        variant: String,
    },
    Divider,
    Progress {
        /// from 0 to 1; indeterminate when missing
        value: Option<f64>,
        label: Option<String>,
        variant: String,
    },
    /// reports [`Input::Press`]
    Button {
        label: String,
        variant: String,
        enabled: bool,
    },
    /// reports [`Input::Text`] as the user types, [`Input::Commit`] when they're done (focus
    /// lost), and [`Input::Submit`] on Enter
    Input {
        label: Option<String>,
        placeholder: Option<String>,
        error: String,
        value: String,
        variant: String,
        enabled: bool,
    },
    /// reports [`Input::Checked`]
    Checkbox {
        label: String,
        checked: bool,
        variant: String,
        enabled: bool,
    },
    /// reports [`Input::Select`]
    Select {
        label: Option<String>,
        options: Vec<SelectOption>,
        selected: Option<String>,
        variant: String,
        enabled: bool,
    },
    /// reports [`Input::Slide`]
    /// asks for files; views get no content from them, as they only hear actions
    File {
        label: Option<String>,
        enabled: bool,
    },
    Slider {
        label: Option<String>,
        value: f64,
        min: f64,
        max: f64,
        step: f64,
        enabled: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct TabInfo {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SelectOption {
    pub value: String,
    pub label: String,
}

/// What the user did with an element.
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    Press,
    Text { value: String },
    Commit,
    Submit,
    Checked { value: bool },
    Select { value: String },
    Slide { value: f64 },
    Tab { id: String },
    Dismiss,
}

/// The renderer side of a session with the state module.
pub struct Renderer {
    client: Client,
    /// values of controls that aren't bound to a signal, by id
    local: HashMap<String, Value>,
    /// what was typed into inputs, by id, shown as long as it still means the bound value
    drafts: HashMap<String, String>,
}

impl Default for Renderer {
    fn default() -> Self {
        Self::new()
    }
}

impl Renderer {
    /// A renderer that just said hello.
    pub fn new() -> Self {
        let mut client = Client::new();
        client.hello();
        Renderer {
            client,
            local: HashMap::new(),
            drafts: HashMap::new(),
        }
    }

    pub fn apply(&mut self, message: &ServerMessage) {
        self.client.apply(message);
    }

    /// Problems with what the state module sent, since the last call.
    pub fn take_diagnostics(&mut self) -> Vec<String> {
        self.client.take_diagnostics()
    }

    /// What the state module logged, since the last call.
    pub fn take_logs(&mut self) -> Vec<Log> {
        self.client.take_logs()
    }

    /// The whole tree, resolved, for a renderer that draws it as it is (hidden elements
    /// included, with their `visible`).
    pub fn tree(&self) -> Vec<ResolvedTree> {
        self.client.tree()
    }

    /// The signal at `path`.
    pub fn signal(&self, path: &str) -> Option<Value> {
        self.client.value(path).cloned()
    }

    /// Writes the signal at `path`, as a bound control does.
    pub fn write_signal(&mut self, path: &str, value: Value) {
        self.client.write(path, value);
    }

    /// Runs the handler of element `id` for `event` (`onPress`, `onChange`...). Returns the
    /// action to send the view, if that fired one.
    pub fn trigger(&mut self, id: &str, event: &str) -> Option<Action> {
        action_of(&self.client.trigger(id, event)?)
    }

    /// The user picked `files` in the file control `id`. Returns the action of its `onChange`,
    /// if it has one: the view only hears that, not the files' content.
    pub fn pick_files(&mut self, id: &str, files: Vec<PickedFile>) -> Option<Action> {
        self.client
            .pick_files(id, files)
            .iter()
            .find_map(|line| action_of(line))
    }

    /// Takes what the user did with element `id`. Returns the action to send the state module, if
    /// that fired one.
    pub fn input(&mut self, id: &str, input: Input) -> Option<Action> {
        let element = self.client.get(id)?;
        let event = match (element.component, input) {
            (Component::Button, Input::Press) => "onPress",
            (Component::Input, Input::Text { value }) => {
                let parsed = if attr_str(&element, "variant") == "number" {
                    parse_number(&value)
                } else {
                    Value::String(value.clone())
                };
                self.drafts.insert(id.into(), value);
                self.write(&element, parsed);
                return None;
            }
            (Component::Input, Input::Commit) => "onChange",
            (Component::Input, Input::Submit) => "onSubmit",
            (Component::Checkbox, Input::Checked { value }) => {
                self.write(&element, Value::Bool(value));
                "onChange"
            }
            (Component::Select, Input::Select { value }) => {
                self.write(&element, Value::String(value));
                "onChange"
            }
            (Component::Slider, Input::Slide { value }) => {
                self.write(&element, number(value));
                "onChange"
            }
            (Component::Tabs, Input::Tab { id }) => {
                self.write(&element, Value::String(id));
                "onChange"
            }
            (Component::Dialog, Input::Dismiss) => "onDismiss",
            _ => return None,
        };
        self.trigger(id, event)
    }

    /// Writes a control's value: to its signal, or to the renderer's own memory.
    fn write(&mut self, element: &Resolved, value: Value) {
        match element.attrs.get("bind").and_then(Value::as_str) {
            Some(path) => self.client.write(path, value),
            None => {
                self.local.insert(element.id.clone(), value);
            }
        }
    }

    /// A control's value: its signal's, or what the renderer remembers for it.
    fn value(&self, element: &Resolved) -> Option<&Value> {
        match element.attrs.get("bind").and_then(Value::as_str) {
            Some(path) => self.client.value(path),
            None => self.local.get(&element.id),
        }
    }

    /// Everything as it should be drawn now.
    pub fn view(&mut self) -> ViewTree {
        self.client.take_changes();
        let ids: Vec<String> = self.client.children(None).to_vec();
        let mut elements = HashMap::new();
        let root = self.visible(&ids);
        for id in &root {
            self.collect(id, &mut elements);
        }
        // forget about what's gone
        let client = &self.client;
        self.local.retain(|id, _| client.contains(id));
        self.drafts.retain(|id, _| client.contains(id));
        ViewTree { root, elements }
    }

    fn visible(&self, ids: &[String]) -> Vec<String> {
        ids.iter()
            .filter(|id| self.client.attr(id, "visible") == Some(Value::Bool(true)))
            .cloned()
            .collect()
    }

    fn collect(&self, id: &str, out: &mut HashMap<String, Widget>) {
        let Some(element) = self.client.get(id) else {
            return;
        };
        let children = self.visible(&element.children);
        for child in &children {
            self.collect(child, out);
        }
        out.insert(id.to_string(), self.widget(&element, children));
    }

    fn widget(&self, el: &Resolved, children: Vec<String>) -> Widget {
        let s = |name| attr_str(el, name);
        let opt = |name| {
            el.attrs
                .get(name)
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        let num = |name| {
            el.attrs
                .get(name)
                .and_then(Value::as_f64)
                .unwrap_or_default()
        };
        let flag = |name| el.attrs.get(name) == Some(&Value::Bool(true));
        let enabled = !flag("disabled");
        let has = |name| el.attrs.get(name).is_some_and(|h| !h.is_null());
        let value = self.value(el);
        match el.component {
            Component::Column => Widget::Column {
                children,
                gap: s("gap"),
                align: s("align"),
            },
            Component::Row => Widget::Row {
                children,
                gap: s("gap"),
                align: s("align"),
                justify: s("justify"),
                wrap: flag("wrap"),
            },
            Component::Card => Widget::Card {
                title: opt("title"),
                children,
                gap: s("gap"),
            },
            Component::List => Widget::ItemList {
                children,
                empty: opt("empty"),
            },
            Component::Tabs => {
                let tabs: Vec<TabInfo> = children
                    .iter()
                    .map(|id| TabInfo {
                        id: id.clone(),
                        label: self
                            .client
                            .attr(id, "label")
                            .and_then(|l| l.as_str().map(str::to_string))
                            .unwrap_or_else(|| id.clone()),
                    })
                    .collect();
                let chosen = value.and_then(Value::as_str);
                let selected = tabs
                    .iter()
                    .find(|t| Some(t.id.as_str()) == chosen)
                    .or(tabs.first())
                    .map(|t| t.id.clone())
                    .unwrap_or_default();
                Widget::Tabs { tabs, selected }
            }
            Component::Tab => Widget::Tab {
                label: s("label"),
                children,
                gap: s("gap"),
            },
            Component::Dialog => Widget::Dialog {
                open: flag("open"),
                title: opt("title"),
                children,
                dismissable: has("onDismiss"),
            },
            Component::Text => Widget::Text {
                text: s("text"),
                variant: s("variant"),
            },
            Component::Notice => Widget::Notice {
                title: opt("title"),
                text: s("text"),
                variant: s("variant"),
            },
            Component::Badge => Widget::Badge {
                text: s("text"),
                variant: s("variant"),
            },
            Component::Image => Widget::Image {
                src: s("src"),
                alt: s("alt"),
                variant: s("variant"),
            },
            Component::Divider => Widget::Divider,
            Component::Progress => Widget::Progress {
                value: el.attrs.get("value").and_then(Value::as_f64),
                label: opt("label"),
                variant: s("variant"),
            },
            Component::Button => Widget::Button {
                label: s("label"),
                variant: s("variant"),
                enabled,
            },
            Component::Input => {
                let number = s("variant") == "number";
                let shown = match value {
                    Some(Value::String(text)) if !number => text.clone(),
                    Some(n @ Value::Number(_)) if number => n.to_string(),
                    _ => String::new(),
                };
                // what was typed, while it still says the same ("1." is 1)
                let value = match self.drafts.get(&el.id) {
                    Some(draft)
                        if number && parse_number(draft) == value.cloned().unwrap_or_default() =>
                    {
                        draft.clone()
                    }
                    Some(draft) if !number && *draft == shown => draft.clone(),
                    _ => shown,
                };
                Widget::Input {
                    label: opt("label"),
                    placeholder: opt("placeholder"),
                    error: s("error"),
                    value,
                    variant: s("variant"),
                    enabled,
                }
            }
            Component::Checkbox => Widget::Checkbox {
                label: s("label"),
                checked: value == Some(&Value::Bool(true)),
                variant: s("variant"),
                enabled,
            },
            Component::Select => {
                let options: Vec<SelectOption> = el
                    .attrs
                    .get("options")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|o| {
                        Some(SelectOption {
                            value: o.get("value")?.as_str()?.into(),
                            label: o.get("label")?.as_str()?.into(),
                        })
                    })
                    .collect();
                let selected = value
                    .and_then(Value::as_str)
                    .filter(|v| options.iter().any(|o| o.value == *v))
                    .map(str::to_string);
                Widget::Select {
                    label: opt("label"),
                    options,
                    selected,
                    variant: s("variant"),
                    enabled,
                }
            }
            Component::File => Widget::File {
                label: opt("label"),
                enabled,
            },
            Component::Slider => {
                let (min, max) = (num("min"), num("max"));
                Widget::Slider {
                    label: opt("label"),
                    value: value
                        .and_then(Value::as_f64)
                        .unwrap_or(min)
                        .clamp(min, max.max(min)),
                    min,
                    max,
                    step: num("step"),
                    enabled,
                }
            }
        }
    }
}

/// The action a renderer's line carries, if it's one.
fn action_of(line: &str) -> Option<Action> {
    match RendererMessage::parse(line.trim_end()) {
        Ok(RendererMessage::Action(action)) => Some(action),
        _ => None,
    }
}

fn attr_str(el: &Resolved, name: &str) -> String {
    el.attrs
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// A JSON number, whole when it can be.
fn number(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < i64::MAX as f64 {
        Value::from(n as i64)
    } else {
        serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number)
    }
}

/// What a number input holds for what was typed: a number, or null.
fn parse_number(text: &str) -> Value {
    text.trim()
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .map_or(Value::Null, number)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hypereffect::{Handler, cel, json, ui};

    fn renderer(messages: Vec<ServerMessage>) -> Renderer {
        let mut r = Renderer::new();
        for m in &messages {
            r.apply(m);
        }
        r
    }

    #[test]
    fn number_inputs_keep_what_was_typed() {
        let mut r = renderer(vec![
            ServerMessage::signal(json!({"amount": 1})),
            ui::input("amount").variant("number").bind("amount").into(),
            ui::text("t")
                .text(cel("has(s.amount) ? string(s.amount) : 'none'"))
                .into(),
        ]);
        let shown = |r: &mut Renderer, id: &str| match &r.view().elements[id] {
            Widget::Input { value, .. } => value.clone(),
            Widget::Text { text, .. } => text.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(shown(&mut r, "amount"), "1");
        r.input("amount", Input::Text { value: "2.".into() });
        assert_eq!(shown(&mut r, "amount"), "2.");
        assert_eq!(shown(&mut r, "t"), "2");
        r.input("amount", Input::Text { value: "x".into() });
        assert_eq!(shown(&mut r, "t"), "none");
        // the state module sets it: that wins over the draft
        r.apply(&ServerMessage::signal(json!({"amount": 7})));
        assert_eq!(shown(&mut r, "amount"), "7");
    }

    #[test]
    fn handlers_patch_and_fire_actions() {
        let mut r = renderer(vec![
            ui::checkbox("c").bind("form.ok").into(),
            ui::button("b")
                .disabled(cel("!has(s.form) || !s.form.ok"))
                .on_press(Handler::action("go").with_patch(json!({"_busy": true})))
                .into(),
            ui::text("hidden").visible(cel("has(s._busy)")).into(),
        ]);
        assert!(!r.view().elements.contains_key("hidden"));
        assert_eq!(r.input("b", Input::Press), None, "disabled");
        r.input("c", Input::Checked { value: true });
        let action = r.input("b", Input::Press).unwrap();
        assert_eq!(action.name, "go");
        assert_eq!(action.signal("form.ok"), Some(&json!(true)));
        // local signals stay here
        assert_eq!(action.signals.get("_busy"), None);
        assert_eq!(r.view().root, vec!["c", "b", "hidden"]);
    }
}
