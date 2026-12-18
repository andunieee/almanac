//! The selected ledger's entries, newest first unless the filters say otherwise, each a line that
//! opens to its values as a tree, its history, and editing and deleting it. Changes are new
//! versions, which sync like any entry.

use freya::prelude::*;
use almanac_app_core::{FoundEntry, PathKey, VersionView, hypereffect::Value};

use crate::{
    model::{Model, use_model},
    state::Tree,
    theme::{Palette, use_palette},
    widgets::*,
};

#[derive(PartialEq)]
pub struct EntriesScreen;

impl Component for EntriesScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut filters = use_state(|| false);
        let kinds = use_state(String::new);
        let from = use_state(String::new);
        let to = use_state(String::new);
        let limit = use_state(|| "50".to_string());
        let mut newest_first = use_state(|| true);
        let mut deleted = use_state(|| false);
        let mut result = use_state(|| None::<Result<Vec<FoundEntry>, String>>);
        let mut asked = use_state(|| 0u64);
        let generation = model.read().as_ref().map_or(0, |s| s.generation);
        let find = {
            let model = model.clone();
            move || {
                let Ok(limit) = limit.peek().trim().parse::<u32>() else {
                    result.set(Some(Err("At most how many? Give a number.".into())));
                    return;
                };
                let n = *asked.peek() + 1;
                asked.set(n);
                let model = model.clone();
                let (kinds, from, to) =
                    (kinds.peek().clone(), from.peek().clone(), to.peek().clone());
                let (newest_first, deleted) = (*newest_first.peek(), *deleted.peek());
                spawn(async move {
                    let found =
                        model.find_entries(&kinds, &from, &to, limit, newest_first, deleted).await;
                    // only what was asked last
                    if *asked.peek() == n {
                        result.set(Some(found));
                    }
                });
            }
        };
        let mut find_again = find.clone();
        use_side_effect_with_deps(&generation, move |_| find_again());
        let mut on_press = find.clone();
        let mut reorder = find.clone();
        let mut with_deleted = find;
        if model
            .read()
            .as_ref()
            .is_none_or(|s| s.view.ledger.is_none())
        {
            return rect().child(text("There's no ledger."));
        }

        let found: Element = match &*result.read() {
            None => small("Reading…", p.text_muted).into_element(),
            Some(Err(err)) => small(err.clone(), p.error).into_element(),
            Some(Ok(entries)) if entries.is_empty() => {
                small("No entries match.", p.text_muted).into_element()
            }
            Some(Ok(entries)) => rect()
                .width(Size::fill())
                .spacing(8.)
                .children(entries.iter().map(|entry| {
                    EntryCard {
                        entry: entry.clone(),
                        generation,
                    }
                    .into_element()
                }))
                .into_element(),
        };
        let filters_form = rect()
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
            .child(
                button_row()
                    .child(Btn::new("Find").on_press(move |()| on_press()))
                    .child(
                        Btn::new(if newest_first() {
                            "Newest first"
                        } else {
                            "Oldest first"
                        })
                        .outline()
                        .on_press(move |()| {
                            newest_first.toggle();
                            reorder();
                        }),
                    )
                    .child(
                        Btn::new(if deleted() {
                            "Hide deleted"
                        } else {
                            "Show deleted"
                        })
                        .outline()
                        .on_press(move |()| {
                            deleted.toggle();
                            with_deleted();
                        }),
                    ),
            );
        rect()
            .width(Size::fill())
            .spacing(12.)
            .child(
                button_row().child(
                    Btn::new(if filters() {
                        "▾ Filters"
                    } else {
                        "▸ Filters"
                    })
                    .text()
                    .on_press(move |()| filters.toggle()),
                ),
            )
            .maybe(filters(), |el| el.child(filters_form))
            .child(found)
    }
}

#[derive(PartialEq)]
struct EntryCard {
    entry: FoundEntry,
    /// fetches the history again when anything changed
    generation: u64,
}

impl Component for EntryCard {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let entry = &self.entry;
        let mut open = use_state(|| false);
        let mut editing = use_state(|| false);
        let mut show_history = use_state(|| false);
        let mut problem = use_state(|| None::<String>);
        let mut kind = use_state(String::new);
        let mut values = use_state(String::new);

        let summary = rect()
            .width(Size::fill())
            .spacing(2.)
            .cursor(CursorIcon::Pointer)
            .on_press(move |_| open.toggle())
            .child(
                label()
                    .width(Size::fill())
                    .max_lines(1)
                    .text_overflow(TextOverflow::Ellipsis)
                    .font_weight(FontWeight::SEMI_BOLD)
                    .text(format!(
                        "{} · {}{}",
                        entry.kind,
                        entry.when_text,
                        if entry.deleted { " · deleted" } else { "" }
                    ))
                    .maybe(entry.deleted, |el| {
                        el.text_decoration(TextDecoration::LineThrough)
                    }),
            )
            .child(
                label()
                    .width(Size::fill())
                    .max_lines(1)
                    .text_overflow(TextOverflow::Ellipsis)
                    .font_size(12.)
                    .color(p.text_muted)
                    .text(one_line(entry)),
            );
        if !open() {
            return card(&p).child(summary);
        }

        let actions = if editing() {
            let (model, id) = (model.clone(), entry.id.clone());
            button_row()
                .child(Btn::new("Save as a new version").on_press(move |()| {
                    let failed = model.edit_entry(&id, &kind.peek(), &values.peek());
                    editing.set(failed.is_some());
                    problem.set(failed);
                }))
                .child(
                    Btn::new("Cancel")
                        .outline()
                        .on_press(move |()| editing.set(false)),
                )
        } else {
            let (model, id) = (model.clone(), entry.id.clone());
            let current_kind = entry.kind.clone();
            let current_values = format!("{:#}", entry.values);
            // a deleted entry comes back by reverting to a version from before
            button_row()
                .maybe(!entry.deleted, |el| {
                    el.child(Btn::new("Edit").text().on_press(move |()| {
                        kind.set(current_kind.clone());
                        values.set(current_values.clone());
                        editing.set(true);
                    }))
                    .child(
                        Btn::new("Delete")
                            .text()
                            .on_press(move |()| problem.set(model.delete_entry(&id))),
                    )
                })
                .child(
                    Btn::new(if show_history() {
                        "Hide history"
                    } else {
                        "History"
                    })
                    .text()
                    .on_press(move |()| show_history.toggle()),
                )
        };

        card(&p)
            .child(summary)
            .child(small(format!("by {}", entry.author), p.text_muted))
            .child(Tree {
                value: entry.values.clone(),
                name: None,
                heading: None,
                at: entry.id.clone(),
                depth: 1,
                path: Some(Vec::new()),
                on_focus: None,
                shown: std::rc::Rc::new(entry.shown.clone()),
            })
            .maybe_child(failure(&p, problem.read().clone()))
            .maybe(editing(), |el| {
                el.child(Field::new(kind).label("Kind".to_string())).child(
                    Field::new(values)
                        .label("Values (JSON)".to_string())
                        .multiline(true),
                )
            })
            .child(actions)
            .maybe(show_history(), |el| {
                el.child(divider(&p))
                    .children(model.history(&entry.id).into_iter().map(|version| {
                        version_view(&p, &model, entry, version, problem).into_element()
                    }))
            })
    }

    fn render_key(&self) -> DiffKey {
        DiffKey::from(&self.entry.id)
    }
}

/// Its values on one line, as the schema shows them where it says how.
fn one_line(entry: &FoundEntry) -> String {
    let plain = |value: &Value| match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    let shown = |path: Vec<PathKey>, value: &Value| {
        entry
            .shown
            .get(&path)
            .cloned()
            .unwrap_or_else(|| plain(value))
    };
    match &entry.values {
        Value::Object(map) => map
            .iter()
            .map(|(key, value)| format!("{key}: {}", shown(vec![PathKey::Key(key.clone())], value)))
            .collect::<Vec<_>>()
            .join(", "),
        Value::Array(pairs) => pairs
            .iter()
            .enumerate()
            .filter_map(|(i, pair)| match pair.as_array()?.as_slice() {
                [key, value] => Some(format!(
                    "{}: {}",
                    plain(key),
                    shown(vec![PathKey::Index(i as u64), PathKey::Index(1)], value)
                )),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(", "),
        other => plain(other),
    }
}

/// Who made or sent a version: this device, or a peer by its name, or else its key prefix.
fn who(prefix: &str, name: &str, is_me: bool) -> String {
    if is_me {
        "this device".into()
    } else if !name.is_empty() {
        name.into()
    } else {
        prefix.chars().take(8).collect()
    }
}

fn version_view(
    p: &Palette,
    model: &Model,
    entry: &FoundEntry,
    version: VersionView,
    mut problem: State<Option<String>>,
) -> Rect {
    let what = if version.deleted {
        "deleted"
    } else {
        &version.kind
    };
    rect()
        .width(Size::fill())
        .spacing(2.)
        .child(
            label()
                .width(Size::fill())
                .font_weight(FontWeight::SEMI_BOLD)
                .text(format!(
                    "v{}: {what}{}",
                    version.number,
                    if version.current { " (current)" } else { "" }
                )),
        )
        .child(small(
            format!(
                "by {}, published {}, from {}, stored {}",
                who(&version.author, &version.author_name, version.author_is_me),
                version.published_text,
                who(&version.from, &version.from_name, version.from_is_me),
                version.stored_text
            ),
            p.text_muted,
        ))
        .maybe(!version.deleted, |el| {
            el.child(code(version.values.clone(), p.text))
        })
        .maybe(!version.current, |el| {
            let (model, id, key) = (model.clone(), entry.id.clone(), version.key.clone());
            el.child(
                button_row().child(
                    Btn::new("Revert to this")
                        .text()
                        .on_press(move |()| problem.set(model.revert_entry(&id, &key))),
                ),
            )
        })
}
