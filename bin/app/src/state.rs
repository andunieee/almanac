//! The selected ledger's state at a path, as the server's query view has it, shown as a tree
//! to unfold.

use freya::prelude::*;
use rigatonn_app_core::hypereffect::Value;

use crate::{model::use_model, theme::use_palette, widgets::*};

/// The state at a dotted path, which a key in it can focus on.
#[derive(PartialEq)]
pub struct StateScreen;

impl Component for StateScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        if model
            .read()
            .as_ref()
            .is_none_or(|s| s.view.ledger.is_none())
        {
            return rect().child(text("There's no ledger."));
        }
        let mut path = use_state(String::new);
        // what was read, and at which path
        let mut result = use_state(|| None::<(String, Result<Value, String>)>);
        let generation = model.read().as_ref().map_or(0, |s| s.generation);
        let read = {
            let model = model.clone();
            move || {
                let at = path.peek().trim().to_string();
                let read = model.state_at(&at);
                result.set(Some((at, read)));
            }
        };
        // read the whole state at first, and again whenever anything changed
        let mut read_again = read.clone();
        use_side_effect_with_deps(&generation, move |_| read_again());
        let (mut on_submit, mut on_press) = (read.clone(), read.clone());
        let mut focus = read;
        let on_focus = EventHandler::new(move |at: String| {
            path.set(at);
            focus();
        });

        rect()
            .width(Size::fill())
            .spacing(12.)
            .child(
                Field::new(path)
                    .label("Path".to_string())
                    .placeholder("the whole state, or e.g. months.2026-12".to_string())
                    .on_submit(move |_| on_submit()),
            )
            .child(button_row().child(Btn::new("Read").on_press(move |()| on_press())))
            .child(match &*result.read() {
                None => small("Reading…", p.text_muted).into_element(),
                Some((_, Err(err))) => small(err.clone(), p.error).into_element(),
                Some((_, Ok(Value::Null))) => small("Nothing there.", p.text_muted).into_element(),
                Some((at, Ok(value))) => card(&p)
                    .child(small("Click a key to focus on it.", p.text_muted))
                    .child(Tree {
                        value: value.clone(),
                        name: None,
                        at: format!("state/{at}"),
                        depth: 0,
                        path: Some(at.clone()),
                        on_focus: Some(on_focus),
                    })
                    .into_element(),
            })
    }
}

/// A JSON value, its objects and arrays folded past the first levels.
#[derive(PartialEq)]
pub struct Tree {
    pub value: Value,
    pub name: Option<String>,
    /// where it is, which keys it apart from its siblings
    pub at: String,
    pub depth: usize,
    /// its dotted path in the state, to focus on it by pressing its key, if it's in the state
    pub path: Option<String>,
    pub on_focus: Option<EventHandler<String>>,
}

/// How wide the arrow that folds a tree is, which a leaf leaves blank to line up with it.
const ARROW: f32 = 14.;

impl Component for Tree {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let depth = self.depth;
        let mut open = use_state(move || depth < 2);
        let key = self.name.as_ref().map(|name| {
            let key = label().color(p.text).max_lines(1).text(format!("{name}:"));
            match (&self.path, &self.on_focus) {
                (Some(path), Some(on_focus)) => {
                    let (path, on_focus) = (path.clone(), on_focus.clone());
                    key.cursor(CursorIcon::Pointer)
                        .on_press(move |_| on_focus.call(path.clone()))
                }
                _ => key,
            }
        });
        let children: Vec<(String, Value)> = match &self.value {
            Value::Object(map) => map.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            Value::Array(items) => items
                .iter()
                .enumerate()
                .map(|(i, v)| (i.to_string(), v.clone()))
                .collect(),
            leaf => {
                let (shown, color) = match leaf {
                    Value::String(s) => (s.clone(), p.accent),
                    other => (other.to_string(), p.text),
                };
                return rect()
                    .horizontal()
                    .width(Size::fill())
                    .spacing(8.)
                    .content(Content::flex())
                    .maybe(self.name.is_some(), |el| {
                        el.child(rect().width(Size::px(ARROW)))
                    })
                    .maybe_child(key)
                    .child(
                        SelectableText::new()
                            .span(shown)
                            .width(Size::flex(1.))
                            .font_family(MONO)
                            .color(color),
                    )
                    .into_element();
            }
        };
        let (at, path, on_focus) = (self.at.clone(), self.path.clone(), self.on_focus.clone());
        rect()
            .width(Size::fill())
            .spacing(2.)
            .child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .spacing(8.)
                    .content(Content::flex())
                    .child(
                        label()
                            .width(Size::px(ARROW))
                            .cursor(CursorIcon::Pointer)
                            .color(p.text_muted)
                            .on_press(move |_| open.toggle())
                            .text(if open() { "▾" } else { "▸" }),
                    )
                    .maybe_child(key)
                    // what it holds, unless it's unfolded and shows it below
                    .maybe(!open(), |el| {
                        el.child(
                            label()
                                .width(Size::flex(1.))
                                .max_lines(1)
                                .text_overflow(TextOverflow::Ellipsis)
                                .cursor(CursorIcon::Pointer)
                                .font_family(MONO)
                                .color(p.text_muted)
                                .on_press(move |_| open.toggle())
                                .text(preview(&self.value, PREVIEW_LEN)),
                        )
                    }),
            )
            .maybe(open(), |el| {
                el.child(
                    rect()
                        .width(Size::fill())
                        .padding((0., 0., 0., ARROW + 8.))
                        .spacing(2.)
                        .children(children.into_iter().map(|(name, value)| {
                            Tree {
                                at: format!("{at}/{name}"),
                                path: path.as_ref().map(|path| match path.as_str() {
                                    "" => name.clone(),
                                    path => format!("{path}.{name}"),
                                }),
                                on_focus: on_focus.clone(),
                                value,
                                name: Some(name),
                                depth: depth + 1,
                            }
                            .into_element()
                        })),
                )
            })
            .into_element()
    }

    fn render_key(&self) -> DiffKey {
        DiffKey::from(&format!("tree/{}", self.at))
    }
}

/// About how many characters a folded object or array shows of what it holds.
const PREVIEW_LEN: usize = 120;

/// How long a string or number in a preview gets before it's cut short.
const PREVIEW_VALUE_LEN: usize = 24;

/// What a folded object or array holds, on one line: its keys and values, the values cut short,
/// the objects and arrays in it folded too, and cut short past about `len` characters.
fn preview(value: &Value, len: usize) -> String {
    let (open, close, items): (&str, &str, Vec<String>) = match value {
        Value::Object(map) => (
            "{",
            "}",
            map.iter()
                .map(|(k, v)| format!("{k}: {}", preview_value(v)))
                .collect(),
        ),
        Value::Array(items) => ("[", "]", items.iter().map(preview_value).collect()),
        leaf => return preview_value(leaf),
    };
    let mut shown = open.to_string();
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            shown.push_str(", ");
        }
        if shown.chars().count() >= len {
            shown.push('…');
            break;
        }
        shown.push_str(item);
    }
    shown.push_str(close);
    shown
}

fn preview_value(value: &Value) -> String {
    let cut = |s: String| match s.char_indices().nth(PREVIEW_VALUE_LEN) {
        Some((at, _)) => format!("{}…", &s[..at]),
        None => s,
    };
    match value {
        Value::Object(map) if map.is_empty() => "{}".into(),
        Value::Object(_) => "{…}".into(),
        Value::Array(items) if items.is_empty() => "[]".into(),
        Value::Array(_) => "[…]".into(),
        Value::String(s) => format!("\"{}\"", cut(s.clone()).replace('\n', " ")),
        other => cut(other.to_string()),
    }
}
