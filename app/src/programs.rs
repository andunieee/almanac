//! The programs this device holds. Each has its own entries, which sync with the peers that
//! have the same program, and runs them with its WASM: updating it to another build keeps the
//! entries and rebuilds the state.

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
        let id = program.id.clone();

        let actions = if renaming() {
            let (model, id) = (model.clone(), id.clone());
            button_row()
                .child(Btn::new("Save").text().on_press(move |()| {
                    let failed = model.rename_program(&id, &name.peek());
                    renaming.set(failed.is_some());
                    problem.set(failed);
                }))
                .child(
                    Btn::new("Cancel")
                        .text()
                        .on_press(move |()| renaming.set(false)),
                )
        } else if removing() {
            let (model, id) = (model.clone(), id.clone());
            button_row()
                .child(
                    Btn::new("Remove")
                        .text()
                        .on_press(move |()| problem.set(model.remove_program(&id))),
                )
                .child(
                    Btn::new("Keep")
                        .text()
                        .on_press(move |()| removing.set(false)),
                )
        } else {
            let mut name = name;
            let current = program.name.clone();
            let update = {
                let (model, id) = (model.clone(), id.clone());
                move |()| {
                    let (model, id) = (model.clone(), id.clone());
                    spawn(async move {
                        if let Some((_, wasm)) = platform::pick_program().await {
                            problem.set(model.update_program(&id, wasm));
                        }
                    });
                }
            };
            button_row()
                .maybe(!program.selected, |el| {
                    let (model, id) = (model.clone(), id.clone());
                    el.child(
                        Btn::new("Open")
                            .text()
                            .on_press(move |()| problem.set(model.select_program(&id))),
                    )
                })
                .child(Btn::new("Rename").text().on_press(move |()| {
                    name.set(current.clone());
                    renaming.set(true);
                }))
                .child(Btn::new("Update…").text().on_press(update))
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
            .child(code(
                format!("{} · build {}", program.short, program.module),
                p.text_muted,
            ))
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
        DiffKey::from(&self.0.id)
    }
}
