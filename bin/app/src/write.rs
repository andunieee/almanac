//! A model writing a module: the state module of a new ledger, or a module of a ledger this device
//! leads (its state module, a UI, its forms, a view), with the model picked for it here. The work
//! shows as it goes. Only desktops, which compile modules, have it.

use freya::prelude::*;

use crate::{ai::ModelPick, model::use_model, theme::use_palette, widgets::*};

/// Whether this device writes modules: desktops do, as they compile them.
pub fn here() -> bool {
    !cfg!(target_os = "android")
}

/// What can be written, by its id, and what it's called.
const WHATS: &[(&str, &str)] = &[
    ("ui", "A UI"),
    ("forms", "Its forms"),
    ("state", "Its state module"),
    ("view", "A view"),
];

/// The use (see `rigatonn_llm::Use`) whose model writes `what`.
fn use_of(what: &str) -> &'static str {
    match what {
        "ui" | "forms" => "uis",
        "view" => "views",
        _ => "states",
    }
}

/// Asks for a module and follows the model writing it: for the ledger `ledger`, or a new
/// ledger.
#[derive(PartialEq)]
pub struct WriteModule {
    pub ledger: Option<String>,
    /// the names of the ledger's UIs and views, to change one of them
    pub uis: Vec<String>,
    pub views: Vec<String>,
}

impl Component for WriteModule {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut what = use_state(|| {
            if self.ledger.is_some() {
                "ui"
            } else {
                "ledger"
            }
        });
        let name = use_state(String::new);
        let ask = use_state(String::new);
        let mut problem = use_state(|| None::<String>);
        let (writing, ai) = model
            .read()
            .as_ref()
            .map(|s| (s.writing.clone(), Some(s.ai.clone())))
            .unwrap_or_default();
        let used = ai
            .as_ref()
            .and_then(|ai| ai.uses.iter().find(|u| u.id == use_of(what())).cloned());
        let named = matches!(what(), "ledger" | "ui" | "view");
        let existing = match what() {
            "ui" => self.uis.clone(),
            "view" => self.views.clone(),
            _ => Vec::new(),
        };
        let start = {
            let (model, ledger) = (model.clone(), self.ledger.clone().unwrap_or_default());
            move |()| {
                problem.set(model.write_module(
                    &ledger,
                    what.peek().as_ref(),
                    &name.peek(),
                    &ask.peek(),
                ));
            }
        };
        card(&p)
            .child(title(if self.ledger.is_some() {
                "Write with a model"
            } else {
                "A new ledger, written by a model"
            }))
            .maybe(self.ledger.is_some(), |el| {
                el.child(button_row().children(WHATS.iter().map(|(id, label)| {
                    let button = Btn::new(*label).on_press(move |()| what.set(id));
                    if what() == *id {
                        button
                    } else {
                        button.outline()
                    }
                    .into_element()
                })))
            })
            .maybe(named, |el| {
                el.child(
                    Field::new(name)
                        .label(
                            match what() {
                                "ledger" => "The ledger's name",
                                "ui" => "The UI's name",
                                _ => "The view's name",
                            }
                            .to_string(),
                        )
                        .enabled(!writing.busy),
                )
                .maybe(!existing.is_empty(), |el| {
                    el.child(small(
                        format!("It has {}.", existing.join(", ")),
                        p.text_muted,
                    ))
                })
            })
            .child(
                Field::new(ask)
                    .label("What it's to do".to_string())
                    .placeholder(Some(
                        "Keep the expenses of a shared flat, by month and by who paid…".to_string(),
                    ))
                    .multiline(true)
                    .enabled(!writing.busy),
            )
            .map(used, |el, used| {
                el.child(ModelPick {
                    used,
                    accounts: ai.map(|ai| ai.accounts).unwrap_or_default(),
                    label: "Model",
                    system: false,
                })
            })
            .maybe_child(failure(&p, problem.read().clone()))
            .child(
                button_row().child(
                    Btn::new(if writing.busy {
                        "Writing…"
                    } else {
                        "Write it"
                    })
                    .enabled(!writing.busy)
                    .on_press(start),
                ),
            )
            .children(writing.log.iter().map(|line| {
                if line.step {
                    small(line.text.clone(), p.text_muted).into_element()
                } else {
                    text(line.text.clone()).into_element()
                }
            }))
            .map(writing.result.clone(), |el, result| {
                el.child(match result {
                    Ok(made) => small(format!("Saved {made}."), p.text_muted),
                    Err(err) => small(err, p.error),
                })
            })
    }
}
