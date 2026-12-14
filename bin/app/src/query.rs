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

/// The state at a dotted path.
#[derive(PartialEq)]
struct StateQuery;

impl Component for StateQuery {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let path = use_state(String::new);
        let mut result = use_state(|| None::<Result<Value, String>>);
        let generation = model.read().as_ref().map_or(0, |s| s.generation);
        let read = {
            let model = model.clone();
            move || result.set(Some(model.state_at(&path.peek())))
        };
        // read the whole state at first, and again whenever anything changed
        let mut read_again = read.clone();
        use_side_effect_with_deps(&generation, move |_| read_again());
        let (mut on_submit, mut on_press) = (read.clone(), read);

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
                Some(Err(err)) => small(err.clone(), p.error).into_element(),
                Some(Ok(Value::Null)) => small("Nothing there.", p.text_muted).into_element(),
                Some(Ok(value)) => card(&p)
                    .child(Tree {
                        value: value.clone(),
                        name: None,
                        at: "state".into(),
                        depth: 0,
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
}

impl Component for Tree {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let depth = self.depth;
        let mut open = use_state(move || depth < 2);
        let key = self.name.as_ref().map(|n| format!("{n}: "));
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
                    .maybe_child(key.map(|k| label().color(p.text_muted).text(k)))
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
        let summary = match &self.value {
            Value::Object(_) => format!("{} fields", children.len()),
            _ => format!("{} items", children.len()),
        };
        let at = self.at.clone();
        rect()
            .width(Size::fill())
            .spacing(2.)
            .child(
                rect()
                    .horizontal()
                    .cursor(CursorIcon::Pointer)
                    .on_press(move |_| open.toggle())
                    .child(
                        label()
                            .color(p.text_muted)
                            .text(if open() { "▾ " } else { "▸ " }),
                    )
                    .maybe_child(key.map(|k| label().text(k)))
                    .child(label().color(p.text_muted).text(summary)),
            )
            .maybe(open(), |el| {
                el.child(
                    rect()
                        .width(Size::fill())
                        .padding((0., 0., 0., 16.))
                        .spacing(2.)
                        .children(children.into_iter().map(|(name, value)| {
                            Tree {
                                at: format!("{at}/{name}"),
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
