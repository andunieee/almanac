//! A ledger's programs: their files on one side, the one picked in an editor, and the
//! conversation with the model beside them (see [`crate::chat`]). What's typed is kept as it's
//! typed; publishing compiles what changed and has every member run it.

use freya::{code_editor::*, prelude::*};
use rigatonn_app::{
    theme::{Palette, use_palette},
    widgets::*,
};

use crate::{
    admin::{FileView, LedgerView, Publishing},
    chat::Chat,
    model::{Model, use_model},
};

/// The width of the column of files, and of the conversation.
const FILES_WIDTH: f32 = 220.;
const CHAT_WIDTH: f32 = 380.;

#[derive(PartialEq)]
pub struct ProgramsScreen;

impl Component for ProgramsScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut picked = use_state(|| "state.rs".to_string());
        let Some(ledger) = model.ledger() else {
            return rect();
        };
        // the file picked, or the first, if it's gone
        let shown = ledger
            .files
            .iter()
            .find(|f| f.name == *picked.read())
            .or(ledger.files.first())
            .cloned();
        rect()
            .expanded()
            .horizontal()
            .content(Content::flex())
            .child(
                rect()
                    .width(Size::px(FILES_WIDTH))
                    .height(Size::fill())
                    .border(Border::new().fill(p.border).width(1.))
                    .child(
                        ScrollView::new()
                            .width(Size::fill())
                            .height(Size::fill())
                            .child(Files {
                                ledger: ledger.clone(),
                                picked: shown.as_ref().map(|f| f.name.clone()),
                                on_pick: EventHandler::new(move |file| picked.set(file)),
                            }),
                    ),
            )
            .child(
                rect()
                    .width(Size::flex(1.))
                    .height(Size::fill())
                    .padding(12.)
                    .spacing(8.)
                    .content(Content::flex())
                    .map(shown, |el, file| {
                        el.child(file_bar(&model, &p, &ledger, &file))
                            .child(Editor {
                                ledger: ledger.id.clone(),
                                file: file.name.clone(),
                                text: file.text.clone(),
                                revision: file.revision,
                                enabled: ledger.leads,
                                dark: p.dark,
                            })
                    }),
            )
            .child(
                rect()
                    .width(Size::px(CHAT_WIDTH))
                    .height(Size::fill())
                    .border(Border::new().fill(p.border).width(1.))
                    .child(Chat(ledger)),
            )
    }
}

/// Above the editor: the file's name, whether it's published, and taking it out.
fn file_bar(model: &Model, p: &Palette, ledger: &LedgerView, file: &FileView) -> Rect {
    let (model, id, name) = (model.clone(), ledger.id.clone(), file.name.clone());
    button_row()
        .child(
            label()
                .font_family(MONO)
                .font_weight(FontWeight::SEMI_BOLD)
                .text(file.name.clone()),
        )
        .child(small(
            if file.published {
                "published"
            } else {
                "not published"
            },
            p.text_muted,
        ))
        .maybe(ledger.leads && file.name != "state.rs", |row| {
            row.child(Btn::new("Delete").text().on_press(move |()| {
                model.attempt(|a| a.delete_file(&id, &name));
            }))
        })
}

/// The files, those not published marked, adding one, and publishing them.
#[derive(PartialEq)]
struct Files {
    ledger: LedgerView,
    picked: Option<String>,
    on_pick: EventHandler<String>,
}

impl Component for Files {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let ledger = &self.ledger;
        // what's being added: `view`, `report` or `schema`, named
        let mut adding = use_state(|| None::<&'static str>);
        let name = use_state(String::new);
        let mut problem = use_state(|| None::<String>);
        let has_schema = ledger.files.iter().any(|f| f.name == "schema.rs");
        let busy = ledger.publishing == Publishing::Busy;

        let add = {
            let (model, id, on_pick) = (model.clone(), ledger.id.clone(), self.on_pick.clone());
            move |what: &'static str| {
                match model.admin.add_file(&id, what, &name.peek()) {
                    Ok(file) => {
                        adding.set(None);
                        problem.set(None);
                        on_pick.call(file);
                    }
                    Err(err) => problem.set(Some(err)),
                }
                model.refresh();
            }
        };
        let publish = {
            let (model, id) = (model.clone(), ledger.id.clone());
            move |()| {
                let model = model.clone();
                let published = model.admin.publish(&id);
                spawn(async move {
                    published.await;
                    model.refresh();
                });
            }
        };
        let discard = {
            let (model, id) = (model.clone(), ledger.id.clone());
            move |()| problem.set(model.attempt(|a| a.discard(&id)))
        };

        rect()
            .width(Size::fill())
            .padding(8.)
            .spacing(4.)
            .children(ledger.files.iter().map(|file| {
                let picked = self.picked.as_ref() == Some(&file.name);
                let (on_pick, name) = (self.on_pick.clone(), file.name.clone());
                rect()
                    .width(Size::fill())
                    .padding((6., 8.))
                    .corner_radius(6.)
                    .maybe(picked, |el| el.background(p.surface))
                    .cursor(CursorIcon::Pointer)
                    .on_press(move |_| on_pick.call(name.clone()))
                    .child(
                        label()
                            .font_family(MONO)
                            .font_size(13.)
                            .color(if picked { p.accent } else { p.text })
                            .text(if file.published {
                                file.name.clone()
                            } else {
                                format!("{} •", file.name)
                            }),
                    )
                    .into_element()
            }))
            .maybe(ledger.leads, |el| {
                el.child(divider(&p))
                    .child(match *adding.read() {
                        Some(what) => {
                            let mut add = add.clone();
                            rect()
                                .width(Size::fill())
                                .spacing(6.)
                                .maybe(what != "schema", |el| {
                                    el.child(
                                        Field::new(name)
                                            .label(format!("The {what}'s name"))
                                            .placeholder(Some("main, by_month…".to_string())),
                                    )
                                })
                                .child(
                                    button_row()
                                        .child(Btn::new("Add").on_press(move |()| add(what)))
                                        .child(
                                            Btn::new("Cancel")
                                                .text()
                                                .on_press(move |()| adding.set(None)),
                                        ),
                                )
                                .into_element()
                        }
                        None => rect()
                            .width(Size::fill())
                            .spacing(2.)
                            .child(
                                Btn::new("Add a view")
                                    .text()
                                    .on_press(move |()| adding.set(Some("view"))),
                            )
                            .child(
                                Btn::new("Add a report")
                                    .text()
                                    .on_press(move |()| adding.set(Some("report"))),
                            )
                            .maybe(!has_schema, |el| {
                                let mut add = add.clone();
                                el.child(
                                    Btn::new("Add a schema")
                                        .text()
                                        .on_press(move |()| add("schema")),
                                )
                            })
                            .into_element(),
                    })
                    .child(divider(&p))
                    .child(
                        Btn::new(if busy { "Publishing…" } else { "Publish" })
                            .enabled(!busy && ledger.unpublished)
                            .on_press(publish),
                    )
                    .maybe(ledger.unpublished && !busy, |el| {
                        el.child(Btn::new("Discard changes").text().on_press(discard))
                    })
            })
            .maybe(!ledger.leads, |el| {
                el.child(small(
                    format!(
                        "{} leads this ledger: only it changes its programs.",
                        ledger.leader
                    ),
                    p.text_muted,
                ))
            })
            .maybe_child(failure(&p, problem.read().clone()))
            .map(
                match &ledger.publishing {
                    Publishing::Busy => Some(Ok("Compiling what changed…".to_string())),
                    Publishing::Done(result) => Some(result.clone()),
                    Publishing::Idle => None,
                },
                |el, outcome| {
                    el.child(match outcome {
                        Ok(done) => small(done, p.text_muted).into_element(),
                        Err(err) => code(err, p.error).into_element(),
                    })
                },
            )
    }
}

/// A file being written, its Rust highlighted. What's typed is kept as it's typed; when the file
/// changes otherwise (its `revision` goes up), or the system goes light or dark, it's drawn again
/// with what it has.
#[derive(PartialEq)]
struct Editor {
    ledger: String,
    file: String,
    text: String,
    revision: u64,
    enabled: bool,
    dark: bool,
}

const EDITOR_FONT_SIZE: f32 = 13.;

impl Component for Editor {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let a11y_id = use_hook(AccessibilityId::new_unique);
        let editor = use_state(|| {
            let rust = EditorLanguage::new(
                tree_sitter_rust::LANGUAGE,
                tree_sitter_rust::HIGHLIGHTS_QUERY,
            );
            let mut editor = CodeEditorData::new(Rope::from_str(&self.text), rust);
            editor.set_theme(if self.dark {
                EditorSyntaxTheme::dark()
            } else {
                EditorSyntaxTheme::light()
            });
            editor.parse();
            editor.measure(EDITOR_FONT_SIZE, MONO);
            editor
        });
        let (ledger, file) = (self.ledger.clone(), self.file.clone());
        let mut kept = use_state(|| self.text.clone());
        use_side_effect(move || {
            let typed = editor.read().rope.to_string();
            if typed != *kept.peek() {
                kept.set(typed.clone());
                model.attempt(|a| a.edit(&ledger, &file, typed));
            }
        });
        rect()
            .width(Size::fill())
            .height(Size::flex(1.))
            .border(Border::new().fill(p.border).width(1.))
            .corner_radius(p.card_radius)
            .overflow(Overflow::Clip)
            .child(
                CodeEditor::new(editor, a11y_id)
                    .read_only(!self.enabled)
                    .show_whitespace(false)
                    .font_family(MONO)
                    .font_size(EDITOR_FONT_SIZE)
                    .background(p.surface)
                    .text(p.text)
                    .cursor(p.accent)
                    .gutter_selected(p.text)
                    .gutter_unselected(p.text_muted)
                    .line_selected_background(p.surface_alt)
                    .highlight(p.accent_soft),
            )
    }

    fn render_key(&self) -> DiffKey {
        DiffKey::from(&format!(
            "{}/{}/{}/{}",
            self.ledger, self.file, self.revision, self.dark
        ))
    }
}
