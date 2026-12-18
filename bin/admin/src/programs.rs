//! A ledger's programs: their files on one side, the one picked in an editor, and the
//! conversation with the agent beside them (see [`crate::chat`]). What's typed is kept as it's
//! typed; publishing compiles what changed and has every member run it.
//!
//! Narrower, the files go above the editor, in a row; narrower still, the editor and the
//! conversation take the whole width in turns.

use freya::{code_editor::*, prelude::*};
use almanac_app::{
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
/// The narrowest the editor gets beside the files and the conversation.
const EDITOR_MIN_WIDTH: f32 = 480.;

/// How the screen is laid out, by how wide it is.
#[derive(Clone, Copy, PartialEq)]
enum Layout {
    /// the files, the editor and the conversation side by side
    Wide,
    /// the files in a row above the editor, the conversation beside them
    Compact,
    /// the editor (with the files above it) or the conversation, each the whole width
    Narrow,
}

impl Layout {
    fn of(width: f32) -> Layout {
        if width >= FILES_WIDTH + EDITOR_MIN_WIDTH + CHAT_WIDTH {
            Layout::Wide
        } else if width >= EDITOR_MIN_WIDTH + CHAT_WIDTH {
            Layout::Compact
        } else {
            Layout::Narrow
        }
    }
}

#[derive(PartialEq)]
pub struct ProgramsScreen;

impl Component for ProgramsScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut picked = use_state(|| "state.rs".to_string());
        let mut layout = use_state(|| Layout::Wide);
        // when it's narrow, whether the conversation is shown rather than the editor
        let mut chatting = use_state(|| false);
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
        let files = Files {
            ledger: ledger.clone(),
            picked: shown.as_ref().map(|f| f.name.clone()),
            on_pick: EventHandler::new(move |file| picked.set(file)),
            compact: layout() != Layout::Wide,
        };
        let editor = rect()
            .width(Size::flex(1.))
            .height(Size::fill())
            .padding(12.)
            .spacing(8.)
            .content(Content::flex())
            .maybe(layout() != Layout::Wide, |el| el.child(files.clone()))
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
            });
        let chat = rect()
            .height(Size::fill())
            .border(Border::new().fill(p.border).width(1.))
            .child(Chat(ledger.clone()));
        let screen = rect().expanded().on_sized(move |e: Event<SizedEventData>| {
            let fits = Layout::of(e.area.width());
            if fits != *layout.peek() {
                layout.set(fits);
            }
        });
        match layout() {
            Layout::Wide => screen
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
                                .child(files),
                        ),
                )
                .child(editor)
                .child(chat.width(Size::px(CHAT_WIDTH))),
            Layout::Compact => screen
                .horizontal()
                .content(Content::flex())
                .child(editor)
                .child(chat.width(Size::px(CHAT_WIDTH))),
            Layout::Narrow => screen
                .content(Content::flex())
                .child(
                    button_row()
                        .padding((8., 12.))
                        .border(Border::new().fill(p.border).width(1.))
                        .child(
                            Btn::new("Files")
                                .kind(if chatting() {
                                    BtnKind::Text
                                } else {
                                    BtnKind::Filled
                                })
                                .on_press(move |()| chatting.set(false)),
                        )
                        .child(
                            Btn::new("Agent")
                                .kind(if chatting() {
                                    BtnKind::Filled
                                } else {
                                    BtnKind::Text
                                })
                                .on_press(move |()| chatting.set(true)),
                        ),
                )
                .child(match chatting() {
                    true => chat.width(Size::fill()).height(Size::flex(1.)),
                    false => editor.width(Size::fill()).height(Size::flex(1.)),
                }),
        }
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

/// The files, those not published marked, adding one, and publishing them: in a column, or,
/// `compact`, in rows that wrap, above the editor.
#[derive(PartialEq, Clone)]
struct Files {
    ledger: LedgerView,
    picked: Option<String>,
    on_pick: EventHandler<String>,
    compact: bool,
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

        let compact = self.compact;
        let files = ledger.files.iter().map(|file| {
            let picked = self.picked.as_ref() == Some(&file.name);
            let (on_pick, name) = (self.on_pick.clone(), file.name.clone());
            rect()
                .maybe(!compact, |el| el.width(Size::fill()))
                .padding(if compact { (4., 8.) } else { (6., 8.) })
                .corner_radius(6.)
                .maybe(picked, |el| el.background(p.surface))
                .maybe(compact && !picked, |el| {
                    el.border(Border::new().fill(p.border).width(1.))
                })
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
        });
        let adding_now = *adding.read();
        let add_form = adding_now.map(|what| {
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
        });
        let mut add_buttons: Vec<Element> = Vec::new();
        if adding_now.is_none() {
            add_buttons.push(
                Btn::new(if compact { "+ View" } else { "Add a view" })
                    .text()
                    .on_press(move |()| adding.set(Some("view")))
                    .into_element(),
            );
            add_buttons.push(
                Btn::new(if compact { "+ Report" } else { "Add a report" })
                    .text()
                    .on_press(move |()| adding.set(Some("report")))
                    .into_element(),
            );
            if !has_schema {
                let mut add = add.clone();
                add_buttons.push(
                    Btn::new(if compact { "+ Schema" } else { "Add a schema" })
                        .text()
                        .on_press(move |()| add("schema"))
                        .into_element(),
                );
            }
        }
        let mut publishing = vec![
            Btn::new(if busy { "Publishing…" } else { "Publish" })
                .enabled(!busy && ledger.unpublished)
                .on_press(publish)
                .into_element(),
        ];
        if ledger.unpublished && !busy {
            publishing.push(
                Btn::new(if compact {
                    "Discard"
                } else {
                    "Discard changes"
                })
                .text()
                .on_press(discard)
                .into_element(),
            );
        }

        let shown = match compact {
            true => rect()
                .width(Size::fill())
                .spacing(6.)
                .child(
                    button_row()
                        .content(Content::wrap_spacing(6.))
                        .spacing(6.)
                        .children(files)
                        .maybe(ledger.leads, |el| {
                            el.children(add_buttons).children(publishing)
                        }),
                )
                .maybe(ledger.leads, |el| el.maybe_child(add_form)),
            false => rect()
                .width(Size::fill())
                .padding(8.)
                .spacing(4.)
                .children(files)
                .maybe(ledger.leads, |el| {
                    el.child(divider(&p))
                        .child(match add_form {
                            Some(form) => form,
                            None => rect().width(Size::fill()).spacing(2.).children(add_buttons),
                        })
                        .child(divider(&p))
                        .children(publishing)
                }),
        };
        shown
            .maybe(!ledger.leads, |el| {
                el.child(small(
                    format!(
                        "Only its leaders change its programs: {}.",
                        ledger.leaders.join(", ")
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
