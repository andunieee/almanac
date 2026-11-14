//! The programs this device holds. Each is its own WASM with its own entries: different builds
//! of a program are different programs, which only sync with peers that have the same one.

use app_core::ProgramView;
use freya::prelude::*;

use crate::{model::use_model, platform, theme::use_palette, widgets::*};

#[derive(PartialEq)]
pub struct ProgramsScreen;

impl Component for ProgramsScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut problem = use_state(|| None::<String>);
        let programs = model
            .read()
            .as_ref()
            .map(|s| s.programs.clone())
            .unwrap_or_default();
        let import = move |()| {
            let model = model.clone();
            spawn(async move {
                if let Some((name, wasm)) = platform::pick_program().await {
                    problem.set(model.import_program(name, wasm));
                }
            });
        };

        rect()
            .width(Size::fill())
            .spacing(12.)
            .children(
                programs
                    .iter()
                    .map(|program| ProgramCard(program.clone()).into_element()),
            )
            .maybe(programs.is_empty(), |el| {
                el.child(text("No programs yet. Import one, or get one from a peer."))
            })
            .child(button_row().child(Btn::new("Import a program…").on_press(import)))
            .child(small(
                "Peers that have a program this device doesn't offer it on the Peers tab.",
                p.text_muted,
            ))
            .maybe_child(failure(&p, problem.read().clone()))
    }
}

#[derive(PartialEq)]
struct ProgramCard(ProgramView);

impl Component for ProgramCard {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let program = &self.0;
        let mut renaming = use_state(|| false);
        let mut removing = use_state(|| false);
        let name = use_state(|| program.name.clone());
        let mut problem = use_state(|| None::<String>);
        let hash = program.hash.clone();

        let actions = if renaming() {
            let (model, hash) = (model.clone(), hash.clone());
            button_row()
                .child(Btn::new("Save").text().on_press(move |()| {
                    let failed = model.rename_program(&hash, &name.peek());
                    renaming.set(failed.is_some());
                    problem.set(failed);
                }))
                .child(
                    Btn::new("Cancel")
                        .text()
                        .on_press(move |()| renaming.set(false)),
                )
        } else if removing() {
            let (model, hash) = (model.clone(), hash.clone());
            button_row()
                .child(
                    Btn::new("Remove")
                        .text()
                        .on_press(move |()| problem.set(model.remove_program(&hash))),
                )
                .child(
                    Btn::new("Keep")
                        .text()
                        .on_press(move |()| removing.set(false)),
                )
        } else {
            let mut name = name;
            let current = program.name.clone();
            button_row()
                .maybe(!program.selected, |el| {
                    let (model, hash) = (model.clone(), hash.clone());
                    el.child(
                        Btn::new("Open")
                            .text()
                            .on_press(move |()| problem.set(model.select_program(&hash))),
                    )
                })
                .child(Btn::new("Rename").text().on_press(move |()| {
                    name.set(current.clone());
                    renaming.set(true);
                }))
                .child(
                    Btn::new("Remove…")
                        .text()
                        .on_press(move |()| removing.set(true)),
                )
        };

        card(&p)
            .maybe(program.selected, |el| el.border(Border::new().fill(p.accent).width(1.5)))
            .child(title(format!(
                "{}{}",
                program.name,
                if program.selected { " (open)" } else { "" }
            )))
            .child(small(
                format!(
                    "{} entries · {} KiB{}",
                    program.entries,
                    program.size / 1024,
                    if program.has_ui { "" } else { " · no UI" }
                ),
                p.text_muted,
            ))
            .child(code(program.short.clone(), p.text_muted))
            .maybe(renaming(), |el| el.child(Field::new(name).label("Name".to_string())))
            .maybe(removing(), |el| {
                el.child(small(
                    format!(
                        "Remove {} and its entries from this device? Peers that have it keep theirs.",
                        program.name
                    ),
                    p.error,
                ))
            })
            .maybe_child(failure(&p, problem.read().clone()))
            .child(actions)
    }

    fn render_key(&self) -> DiffKey {
        DiffKey::from(&self.0.hash)
    }
}
