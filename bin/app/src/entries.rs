//! The selected ledger's entries, newest first unless the filters say otherwise, each a line that
//! opens to its values as a tree, its history, and editing and deleting it. Changes are new
//! versions, which sync like any entry.

use freya::prelude::*;
use almanac_app_core::{FoundEntry, PathKey, VersionView, hypereffect::Value};

use almanac_i18n::t;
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
        let mut page = use_state(|| 0u32);
        // what was found, and whether there's more past it
        let mut result = use_state(|| None::<Result<(Vec<FoundEntry>, bool), String>>);
        let mut asked = use_state(|| 0u64);
        let mut example = use_state(String::new);
        let generation = model.read().as_ref().map_or(0, |s| s.generation);
        let ledger = model.read().as_ref().and_then(|s| s.view.ledger_id.clone());
        {
            let model = model.clone();
            use_side_effect_with_deps(&ledger, move |_| {
                let model = model.clone();
                spawn(async move {
                    let kinds = model.entry_kinds().await;
                    example.set(kinds.into_iter().take(3).collect::<Vec<_>>().join(", "));
                });
            });
        }
        let find = {
            let model = model.clone();
            move || {
                let limit = match limit.peek().trim().parse::<u32>() {
                    Ok(limit) if (1..=1000).contains(&limit) => limit,
                    _ => {
                        result.set(Some(Err(t!("per-page-range"))));
                        return;
                    }
                };
                let n = *asked.peek() + 1;
                asked.set(n);
                let model = model.clone();
                let (kinds, from, to) =
                    (kinds.peek().clone(), from.peek().clone(), to.peek().clone());
                let (newest_first, deleted) = (*newest_first.peek(), *deleted.peek());
                let skip = *page.peek() * limit;
                spawn(async move {
                    let found = model
                        .find_entries(&kinds, &from, &to, limit + 1, newest_first, deleted, skip)
                        .await
                        .map(|mut found| {
                            let more = found.len() > limit as usize;
                            found.truncate(limit as usize);
                            (found, more)
                        });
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
        let mut with_deleted = find.clone();
        let mut previous = find.clone();
        let mut next = find;
        if model
            .read()
            .as_ref()
            .is_none_or(|s| s.view.ledger.is_none())
        {
            return rect().child(text(t!("no-ledger")));
        }

        let more = matches!(&*result.read(), Some(Ok((_, true))));
        let pages = button_row()
            .child(
                Btn::new(t!("previous"))
                    .outline()
                    .enabled(page() > 0)
                    .on_press(move |()| {
                        *page.write() -= 1;
                        previous();
                    }),
            )
            .child(small(t!("page", number = (page() + 1)), p.text_muted))
            .child(
                Btn::new(t!("next"))
                    .outline()
                    .enabled(more)
                    .on_press(move |()| {
                        *page.write() += 1;
                        next();
                    }),
            );
        let found: Element = match &*result.read() {
            None => small(t!("reading"), p.text_muted).into_element(),
            Some(Err(err)) => small(err.clone(), p.error).into_element(),
            Some(Ok((entries, _))) if entries.is_empty() => {
                small(t!("no-entries"), p.text_muted).into_element()
            }
            Some(Ok((entries, _))) => rect()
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
            .child(Field::new(kinds).label(t!("kinds")).placeholder(
                match &*example.read() {
                    example if example.is_empty() => t!("kinds-any"),
                    example => t!("kinds-example", example = example.as_str()),
                },
            ))
            .child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .spacing(8.)
                    .content(Content::flex())
                    .child(
                        rect().width(Size::flex(1.)).child(
                            Field::new(from)
                                .label(t!("from-day"))
                                .placeholder(t!("date-format")),
                        ),
                    )
                    .child(
                        rect().width(Size::flex(1.)).child(
                            Field::new(to)
                                .label(t!("to-day"))
                                .placeholder(t!("date-format")),
                        ),
                    ),
            )
            .child(Field::new(limit).label(t!("per-page")))
            .child(
                button_row()
                    .child(Btn::new(t!("find")).on_press(move |()| {
                        page.set(0);
                        on_press();
                    }))
                    .child(
                        Btn::new(if newest_first() {
                            t!("newest-first")
                        } else {
                            t!("oldest-first")
                        })
                        .outline()
                        .on_press(move |()| {
                            newest_first.toggle();
                            page.set(0);
                            reorder();
                        }),
                    )
                    .child(
                        Btn::new(if deleted() {
                            t!("hide-deleted")
                        } else {
                            t!("show-deleted")
                        })
                        .outline()
                        .on_press(move |()| {
                            deleted.toggle();
                            page.set(0);
                            with_deleted();
                        }),
                    ),
            );
        rect()
            .width(Size::fill())
            .spacing(12.)
            .child(
                button_row().child(
                    Btn::new(format!(
                        "{} {}",
                        if filters() { "▾" } else { "▸" },
                        t!("filters")
                    ))
                    .text()
                    .on_press(move |()| filters.toggle()),
                ),
            )
            .maybe(filters(), |el| el.child(filters_form))
            .child(found)
            .maybe(page() > 0 || more, |el| el.child(pages))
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
                        if entry.deleted {
                            format!(" · {}", t!("deleted"))
                        } else {
                            String::new()
                        }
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
                .child(Btn::new(t!("save-version")).on_press(move |()| {
                    let failed = model.edit_entry(&id, &kind.peek(), &values.peek());
                    editing.set(failed.is_some());
                    problem.set(failed);
                }))
                .child(
                    Btn::new(t!("cancel"))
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
                    el.child(Btn::new(t!("edit")).text().on_press(move |()| {
                        kind.set(current_kind.clone());
                        values.set(current_values.clone());
                        editing.set(true);
                    }))
                    .child(
                        Btn::new(t!("delete"))
                            .text()
                            .on_press(move |()| problem.set(model.delete_entry(&id))),
                    )
                })
                .child(
                    Btn::new(if show_history() {
                        t!("hide-history")
                    } else {
                        t!("history")
                    })
                    .text()
                    .on_press(move |()| show_history.toggle()),
                )
        };

        card(&p)
            .child(summary)
            .child(small(t!("by-author", author = entry.author.as_str()), p.text_muted))
            .child(Tree {
                value: entry.values.clone(),
                name: None,
                heading: None,
                at: entry.id.clone(),
                depth: 1,
                path: Some(Vec::new()),
                on_focus: None,
                shown: std::rc::Rc::new(entry.shown.clone()),
                unfolded: None,
            })
            .maybe_child(failure(&p, problem.read().clone()))
            .maybe(editing(), |el| {
                el.child(Field::new(kind).label(t!("kind"))).child(
                    Field::new(values)
                        .label(t!("values-json"))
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
        t!("this-device")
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
        t!("deleted")
    } else {
        version.kind.clone()
    };
    let number = version.number;
    rect()
        .width(Size::fill())
        .spacing(2.)
        .child(
            label()
                .width(Size::fill())
                .font_weight(FontWeight::SEMI_BOLD)
                .text(if version.current {
                    t!("version-current", number = number, what = what)
                } else {
                    t!("version", number = number, what = what)
                }),
        )
        .child(small(
            t!(
                "version-origin",
                author = who(&version.author, &version.author_name, version.author_is_me),
                published = version.published_text.as_str(),
                from = who(&version.from, &version.from_name, version.from_is_me),
                stored = version.stored_text.as_str()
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
                    Btn::new(t!("revert"))
                        .text()
                        .on_press(move |()| problem.set(model.revert_entry(&id, &key))),
                ),
            )
        })
}
