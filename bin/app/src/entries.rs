//! The selected program's raw log: every entry, newest first, deleted and rejected ones too,
//! with the versions each went through. Changes are new versions, which sync like any entry.

use freya::prelude::*;
use rigatonn_app_core::{EntryView, VersionView};

use crate::{
    model::{Model, use_model},
    theme::{Palette, use_palette},
    widgets::*,
};

#[derive(PartialEq)]
pub struct EntriesScreen;

impl Component for EntriesScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let snapshot = model.read();
        let Some(snapshot) = snapshot.as_ref() else {
            return rect();
        };
        if snapshot.view.ledger.is_none() {
            return rect().child(text("There's no ledger."));
        }
        let entries = &snapshot.entries;
        rect()
            .width(Size::fill())
            .spacing(12.)
            .child(small(
                if entries.is_empty() {
                    "No entries yet.".to_string()
                } else {
                    match entries.len() {
                        1 => "1 entry".into(),
                        n => format!("{n} entries, newest first"),
                    }
                },
                p.text_muted,
            ))
            .children(entries.iter().map(|entry| {
                EntryCard {
                    entry: entry.clone(),
                    generation: snapshot.generation,
                }
                .into_element()
            }))
    }
}

#[derive(PartialEq)]
struct EntryCard {
    entry: EntryView,
    /// fetches the history again when anything changed
    generation: u64,
}

impl Component for EntryCard {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let entry = &self.entry;
        let mut editing = use_state(|| false);
        let mut show_history = use_state(|| false);
        let mut problem = use_state(|| None::<String>);
        let kind = use_state(|| entry.kind.clone());
        let values = use_state(|| entry.values.clone());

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
            let (mut kind, mut values) = (kind, values);
            let (current_kind, current_values) = (entry.kind.clone(), entry.values.clone());
            button_row()
                // a deleted entry comes back by reverting to a version from before
                .maybe(!entry.deleted, |el| {
                    let (model, id) = (model.clone(), entry.id.clone());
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
            .child(
                title(if entry.deleted { "deleted".to_string() } else { entry.kind.clone() })
                    .maybe(entry.deleted, |el| el.text_decoration(TextDecoration::LineThrough)),
            )
            .child(small(
                format!(
                    "{} · {} · by {}",
                    entry.when_text,
                    versions_text(entry),
                    who(&entry.author, &entry.author_name, entry.author_is_me)
                ),
                p.text_muted,
            ))
            .maybe(!entry.deleted, |el| el.child(code(entry.values.clone(), p.text)))
            .map(entry.failure.clone(), |el, failure| {
                el.child(small(
                    format!("This program rejects it, so it has no effect on its state: {failure}. Edit or delete it to fix that."),
                    p.error,
                ))
            })
            .maybe(!entry.rejected_by.is_empty(), |el| {
                el.child(small(
                    format!(
                        "Rejected by {}, so it has no effect on {}.",
                        entry.rejected_by.join(", "),
                        if entry.rejected_by.len() == 1 { "its state" } else { "their states" }
                    ),
                    p.text_muted,
                ))
            })
            .maybe_child(failure(&p, problem.read().clone()))
            .maybe(editing(), |el| {
                el.child(Field::new(kind).label("Kind".to_string()))
                    .child(Field::new(values).label("Values (JSON)".to_string()).multiline(true))
            })
            .child(actions)
            .maybe(show_history(), |el| {
                el.child(divider(&p)).children(history(&p, &model, entry, problem))
            })
    }

    fn render_key(&self) -> DiffKey {
        DiffKey::from(&self.entry.id)
    }
}

fn versions_text(entry: &EntryView) -> String {
    if entry.versions <= 1 {
        "original".into()
    } else {
        format!(
            "{} versions, newest {}",
            entry.versions, entry.published_text
        )
    }
}

/// A peer's key prefix, or "this device".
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

/// Every version of the entry, newest first, with who made it and who it came from.
fn history(
    p: &Palette,
    model: &Model,
    entry: &EntryView,
    problem: State<Option<String>>,
) -> Vec<Element> {
    model
        .history(&entry.id)
        .into_iter()
        .map(|version| version_view(p, model, entry, version, problem).into_element())
        .collect()
}

fn version_view(
    p: &Palette,
    model: &Model,
    entry: &EntryView,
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
