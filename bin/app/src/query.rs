//! Queries of the selected ledger, as the server's query view has them: its state at a path, or
//! its entries, filtered by kind and time, each shown as a tree to unfold.

use freya::prelude::*;
use rigatonn_app_core::{FoundEntry, hypereffect::Value};

use crate::{
    model::use_model,
    theme::{Palette, use_palette},
    widgets::*,
};

#[derive(PartialEq)]
pub struct QueryScreen;

impl Component for QueryScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut tab = use_state(|| 0usize);
        if model
            .read()
            .as_ref()
            .is_none_or(|s| s.view.ledger.is_none())
        {
            return rect().child(text("There's no ledger."));
        }
        let labels = ["State".to_string(), "Entries".to_string()];
        rect()
            .width(Size::fill())
            .spacing(12.)
            .child(tab_bar(&p, &labels, tab(), move |i| tab.set(i)))
            .child(if tab() == 0 {
                StateQuery.into_element()
            } else {
                EntriesQuery.into_element()
            })
    }
}

/// The state at a dotted path, which a key in it can focus on.
#[derive(PartialEq)]
struct StateQuery;

impl Component for StateQuery {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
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

/// The entries, oldest first, filtered by kind and time.
#[derive(PartialEq)]
struct EntriesQuery;

impl Component for EntriesQuery {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let kinds = use_state(String::new);
        let from = use_state(String::new);
        let to = use_state(String::new);
        let limit = use_state(|| "50".to_string());
        let mut result = use_state(|| None::<Result<Vec<FoundEntry>, String>>);
        let generation = model.read().as_ref().map_or(0, |s| s.generation);
        let find = {
            let model = model.clone();
            move || {
                let found = match limit.peek().trim().parse::<u32>() {
                    Ok(limit) => model.find_entries(&kinds.peek(), &from.peek(), &to.peek(), limit),
                    Err(_) => Err("At most how many? Give a number.".into()),
                };
                result.set(Some(found));
            }
        };
        let mut find_again = find.clone();
        use_side_effect_with_deps(&generation, move |_| find_again());
        let mut on_press = find;

        let found: Element = match &*result.read() {
            None => small("Reading…", p.text_muted).into_element(),
            Some(Err(err)) => small(err.clone(), p.error).into_element(),
            Some(Ok(entries)) if entries.is_empty() => {
                small("No entries match.", p.text_muted).into_element()
            }
            Some(Ok(entries)) => rect()
                .width(Size::fill())
                .spacing(12.)
                .child(small(
                    match entries.len() {
                        1 => "1 entry".into(),
                        n => format!("{n} entries, oldest first"),
                    },
                    p.text_muted,
                ))
                .children(
                    entries
                        .iter()
                        .map(|entry| entry_card(&p, entry).into_element()),
                )
                .into_element(),
        };
        rect()
            .width(Size::fill())
            .spacing(12.)
            .child(
                Field::new(kinds)
                    .label("Kinds".to_string())
                    .placeholder("any, or e.g. expense, refund".to_string()),
            )
            .child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .spacing(8.)
                    .content(Content::flex())
                    .child(
                        rect().width(Size::flex(1.)).child(
                            Field::new(from)
                                .label("From".to_string())
                                .placeholder("yyyy-mm-dd".to_string()),
                        ),
                    )
                    .child(
                        rect().width(Size::flex(1.)).child(
                            Field::new(to)
                                .label("To".to_string())
                                .placeholder("yyyy-mm-dd".to_string()),
                        ),
                    ),
            )
            .child(Field::new(limit).label("At most".to_string()))
            .child(button_row().child(Btn::new("Find").on_press(move |()| on_press())))
            .child(found)
    }
}

fn entry_card(p: &Palette, entry: &FoundEntry) -> Rect {
    card(p)
        .child(title(entry.kind.clone()))
        .child(small(
            format!("{} · by {}", entry.when_text, entry.author),
            p.text_muted,
        ))
        .child(Tree {
            value: entry.values.clone(),
            name: None,
            at: entry.id.clone(),
            depth: 1,
            path: None,
            on_focus: None,
        })
}

/// A JSON value, its objects and arrays folded past the first levels.
#[derive(PartialEq)]
struct Tree {
    value: Value,
    name: Option<String>,
    /// where it is, which keys it apart from its siblings
    at: String,
    depth: usize,
    /// its dotted path in the state, to focus on it by pressing its key, if it's in the state
    path: Option<String>,
    on_focus: Option<EventHandler<String>>,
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
