//! The ledgers this device holds, which their members share. Each has its own entries, synced
//! with its other members, and a leader who picks the programs everybody runs over them (each
//! builds its own state), who the members are (and what they're called), and the rule that says
//! who may write what. Only the leader changes those; everyone else follows.

use freya::prelude::*;
use rigatonn_app_core::{LedgerView, PeerView, ProgramView};

use crate::{model::use_model, platform, theme::use_palette, use_nav, widgets::*};

#[derive(PartialEq)]
pub struct LedgersScreen;

impl Component for LedgersScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let nav = use_nav();
        let mut problem = use_state(|| None::<String>);
        // the program picked for a new ledger, which is named before it's founded
        let mut picked = use_state(|| None::<Vec<u8>>);
        let mut name = use_state(String::new);
        let mut program = use_state(String::new);
        let (ledgers, peers) = model
            .read()
            .as_ref()
            .map(|s| (s.ledgers.clone(), s.peers.known.clone()))
            .unwrap_or_default();
        let pick = move |()| {
            spawn(async move {
                if let Some((file, wasm)) = platform::pick_program().await {
                    let named = program_name(&file);
                    name.set(named.clone());
                    program.set(named);
                    picked.set(Some(wasm));
                    problem.set(None);
                }
            });
        };
        let found = move |()| {
            let Some(wasm) = picked.peek().clone() else {
                return;
            };
            let failed = model.found_ledger(name.peek().clone(), program.peek().clone(), wasm);
            if failed.is_none() {
                picked.set(None);
                nav.show_program();
            }
            problem.set(failed);
        };

        let new_ledger: Element = if picked.read().is_some() {
            card(&p)
                .child(title("New ledger"))
                .child(Field::new(name).label("Ledger".to_string()))
                .child(Field::new(program).label("Its program".to_string()))
                .child(small(
                    "The ledger holds the entries its members share; the program makes its \
                     state of them, and shows it. Its leader can add other programs, which \
                     make their own.",
                    p.text_muted,
                ))
                .maybe_child(failure(&p, problem.read().clone()))
                .child(button_row().child(Btn::new("Start").on_press(found)).child(
                    Btn::new("Cancel").text().on_press(move |()| {
                        picked.set(None);
                        problem.set(None);
                    }),
                ))
                .into()
        } else {
            rect()
                .width(Size::fill())
                .spacing(12.)
                .child(button_row().child(Btn::new("New ledger…").on_press(pick)))
                .child(small(
                    "A new ledger runs the program picked (a .wasm file); its leader can add \
                     others, which build their own state from the same entries. Ledgers peers \
                     share with this device are offered on the Peers tab.",
                    p.text_muted,
                ))
                .maybe_child(failure(&p, problem.read().clone()))
                .into()
        };

        rect()
            .width(Size::fill())
            .spacing(12.)
            .children(
                ledgers
                    .iter()
                    .map(|ledger| LedgerCard(ledger.clone(), peers.clone()).into_element()),
            )
            .maybe(ledgers.is_empty(), |el| {
                el.child(text(
                    "No ledgers yet. Start one with a program (a .wasm file), or get one a \
                     peer shares with this device.",
                ))
            })
            .child(new_ledger)
    }
}

/// A name for a program from its file's: "expense_stats" is "Expense stats".
fn program_name(file: &str) -> String {
    let words = file.trim().replace(['_', '-'], " ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "Program".into(),
    }
}

/// What a card is showing besides the ledger: a form to change something.
#[derive(Clone, Copy, PartialEq)]
enum Editing {
    Nothing,
    Name,
    Rule,
    Members,
    /// naming a program picked to add
    Adding,
    Removing,
}

#[derive(PartialEq)]
struct LedgerCard(LedgerView, Vec<PeerView>);

impl Component for LedgerCard {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let nav = use_nav();
        let ledger = &self.0;
        let mut editing = use_state(|| Editing::Nothing);
        let mut name = use_state(|| ledger.name.clone());
        let mut rule = use_state(|| ledger.rule.clone());
        let mut program = use_state(String::new);
        let mut picked = use_state(|| None::<Vec<u8>>);
        let mut problem = use_state(|| None::<String>);
        let id = ledger.id.clone();
        let close = move |()| editing.set(Editing::Nothing);

        let actions = match editing() {
            Editing::Name => {
                let (model, id) = (model.clone(), id.clone());
                button_row()
                    .child(Btn::new("Save").text().on_press(move |()| {
                        let failed = model.rename_ledger(&id, &name.peek());
                        if failed.is_none() {
                            editing.set(Editing::Nothing);
                        }
                        problem.set(failed);
                    }))
                    .child(Btn::new("Cancel").text().on_press(close))
            }
            Editing::Rule => {
                let (model, id) = (model.clone(), id.clone());
                button_row()
                    .child(Btn::new("Save").text().on_press(move |()| {
                        let failed = model.set_rule(&id, &rule.peek());
                        if failed.is_none() {
                            editing.set(Editing::Nothing);
                        }
                        problem.set(failed);
                    }))
                    .child(Btn::new("Cancel").text().on_press(close))
            }
            Editing::Members => button_row().child(Btn::new("Done").text().on_press(close)),
            Editing::Adding => {
                let (model, id) = (model.clone(), id.clone());
                button_row()
                    .child(Btn::new("Add").text().on_press(move |()| {
                        let Some(wasm) = picked.peek().clone() else {
                            return;
                        };
                        let programs = || {
                            model.read().as_ref().map_or(0, |s| {
                                s.ledgers
                                    .iter()
                                    .find(|l| l.id == id)
                                    .map_or(0, |l| l.programs.len())
                            })
                        };
                        let before = programs();
                        let failed = model.add_program(&id, program.peek().clone(), wasm);
                        // it can be in, and reject some of the entries, which it says
                        if programs() > before {
                            editing.set(Editing::Nothing);
                            picked.set(None);
                        }
                        problem.set(failed);
                    }))
                    .child(Btn::new("Cancel").text().on_press(move |()| {
                        picked.set(None);
                        editing.set(Editing::Nothing);
                    }))
            }
            Editing::Removing => {
                let (model, id) = (model.clone(), id.clone());
                button_row()
                    .child(
                        Btn::new("Remove")
                            .text()
                            .on_press(move |()| problem.set(model.remove_ledger(&id))),
                    )
                    .child(Btn::new("Keep").text().on_press(close))
            }
            Editing::Nothing => {
                let current = (ledger.name.clone(), ledger.rule.clone());
                let add = move |()| {
                    spawn(async move {
                        if let Some((file, wasm)) = platform::pick_program().await {
                            program.set(program_name(&file));
                            picked.set(Some(wasm));
                            problem.set(None);
                            editing.set(Editing::Adding);
                        }
                    });
                };
                button_row()
                    .maybe(!ledger.selected, |el| {
                        let (model, id) = (model.clone(), id.clone());
                        el.child(Btn::new("Open").text().on_press(move |()| {
                            problem.set(model.select_ledger(&id));
                            nav.show_program();
                        }))
                    })
                    .maybe(ledger.leads, |el| {
                        let (current_name, current_rule) = current.clone();
                        el.child(Btn::new("Rename").text().on_press(move |()| {
                            name.set(current_name.clone());
                            editing.set(Editing::Name);
                        }))
                        .child(Btn::new("Rule").text().on_press(move |()| {
                            rule.set(current_rule.clone());
                            editing.set(Editing::Rule);
                        }))
                        .child(
                            Btn::new("Members")
                                .text()
                                .on_press(move |()| editing.set(Editing::Members)),
                        )
                        .child(Btn::new("Add a program…").text().on_press(add))
                    })
                    .child(
                        Btn::new("Remove…")
                            .text()
                            .on_press(move |()| editing.set(Editing::Removing)),
                    )
            }
        };

        let members = ledger
            .members
            .iter()
            .filter(|m| !m.leader)
            .map(|m| {
                if m.name.is_empty() {
                    m.short.clone()
                } else {
                    m.name.clone()
                }
            })
            .collect::<Vec<_>>();
        let removable = ledger.programs.len() > 1;
        card(&p)
            .maybe(ledger.selected, |el| el.border(Border::new().fill(p.accent).width(1.5)))
            .child(title(format!(
                "{}{}",
                ledger.name,
                if ledger.selected { " (open)" } else { "" }
            )))
            .child(small(
                format!(
                    "{} · {} KiB",
                    match ledger.entries {
                        1 => "1 entry".to_string(),
                        n => format!("{n} entries"),
                    },
                    ledger.size / 1024
                ),
                p.text_muted,
            ))
            .child(small(
                if ledger.leads {
                    format!("This device ({}) leads it.", ledger.leader)
                } else {
                    format!("Led by {}.", ledger.leader)
                },
                p.text_muted,
            ))
            .maybe(ledger.offered_to_me, |el| {
                let (model, id) = (model.clone(), id.clone());
                el.child(
                    button_row()
                        .child(small(
                            format!("{} offers this device to lead it.", ledger.leader),
                            p.text,
                        ))
                        .child(
                            Btn::new("Take over")
                                .text()
                                .on_press(move |()| problem.set(model.take_over(&id))),
                        ),
                )
            })
            .maybe_child(
                ledger
                    .offered_to
                    .as_ref()
                    .filter(|_| !ledger.offered_to_me)
                    .map(|to| {
                        small(
                            format!("Offered to {to}, who leads it once it takes over."),
                            p.text_muted,
                        )
                    }),
            )
            .child(small(
                if members.is_empty() {
                    "No other members.".to_string()
                } else {
                    format!("Members: {}", members.join(", "))
                },
                p.text_muted,
            ))
            .child(
                label()
                    .margin((8., 0., 0., 0.))
                    .font_size(12.)
                    .color(p.text_muted)
                    .text(if ledger.programs.len() == 1 {
                        "Its program"
                    } else {
                        "Its programs, each making its own state of the entries"
                    }),
            )
            .children(ledger.programs.iter().map(|program| {
                ProgramRow {
                    ledger: ledger.id.clone(),
                    program: program.clone(),
                    leads: ledger.leads,
                    removable,
                }
                .into_element()
            }))
            .child(code(format!("rule: {}", ledger.rule), p.text_muted))
            .child(code(
                format!("{} · config {}", ledger.short, ledger.version),
                p.text_muted,
            ))
            .maybe(editing() == Editing::Name, |el| {
                el.child(Field::new(name).label("Name".to_string()))
            })
            .maybe(editing() == Editing::Rule, |el| {
                el.child(Field::new(rule).label("Who may write what (CEL)".to_string()))
                    .child(small(
                        "It sees entry (kind, values, void, when, published), previous (the \
                         same, or null for a new entry), author (key, name, member, leader) \
                         and creator (the key of who made the entry). E.g. \
                         `previous == null || creator == author.key || author.leader`.",
                        p.text_muted,
                    ))
            })
            .maybe(editing() == Editing::Adding, |el| {
                el.child(Field::new(program).label("The new program's name".to_string()))
                    .child(small(
                        "It runs over the ledger's entries, and makes its own state of them.",
                        p.text_muted,
                    ))
            })
            .maybe(editing() == Editing::Members, |el| {
                el.child(Members(ledger.clone(), self.1.clone()))
            })
            .maybe(editing() == Editing::Removing, |el| {
                el.child(small(
                    format!(
                        "Remove {} and its entries from this device? Its other members keep theirs.",
                        ledger.name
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

/// One of a ledger's programs: it can be opened, and its leader updates, renames or removes
/// it.
#[derive(PartialEq)]
struct ProgramRow {
    ledger: String,
    program: ProgramView,
    leads: bool,
    /// it isn't the ledger's only program
    removable: bool,
}

impl Component for ProgramRow {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let nav = use_nav();
        let program = &self.program;
        let mut renaming = use_state(|| false);
        let mut name = use_state(|| program.name.clone());
        let mut problem = use_state(|| None::<String>);
        let (ledger, id) = (self.ledger.clone(), program.id.clone());

        let actions = if renaming() {
            let (model, ledger, id) = (model.clone(), ledger.clone(), id.clone());
            button_row()
                .child(Btn::new("Save").text().on_press(move |()| {
                    let failed = model.rename_program(&ledger, &id, &name.peek());
                    renaming.set(failed.is_some());
                    problem.set(failed);
                }))
                .child(
                    Btn::new("Cancel")
                        .text()
                        .on_press(move |()| renaming.set(false)),
                )
        } else {
            let update = {
                let (model, ledger, id) = (model.clone(), ledger.clone(), id.clone());
                move |()| {
                    let (model, ledger, id) = (model.clone(), ledger.clone(), id.clone());
                    spawn(async move {
                        if let Some((_, wasm)) = platform::pick_program().await {
                            problem.set(model.update_program(&ledger, &id, wasm));
                        }
                    });
                }
            };
            let current = program.name.clone();
            button_row()
                .maybe(!program.selected, |el| {
                    let (model, ledger, id) = (model.clone(), ledger.clone(), id.clone());
                    el.child(Btn::new("Open").text().on_press(move |()| {
                        problem.set(model.select_program(&ledger, &id));
                        nav.show_program();
                    }))
                })
                .maybe(self.leads, |el| {
                    el.child(Btn::new("Rename").text().on_press(move |()| {
                        name.set(current.clone());
                        renaming.set(true);
                    }))
                    .child(Btn::new("Update…").text().on_press(update))
                })
                .maybe(self.leads && self.removable, |el| {
                    let (model, ledger, id) = (model.clone(), ledger.clone(), id.clone());
                    el.child(
                        Btn::new("Take out")
                            .text()
                            .on_press(move |()| problem.set(model.remove_program(&ledger, &id))),
                    )
                })
        };

        rect()
            .width(Size::fill())
            .padding((8., 0.))
            .spacing(4.)
            .child(
                label()
                    .font_size(15.)
                    .font_weight(FontWeight::SEMI_BOLD)
                    .text(format!(
                        "{}{}",
                        program.name,
                        if program.selected { " (open)" } else { "" }
                    )),
            )
            .child(code(
                format!(
                    "build {} · {} KiB{}",
                    program.module,
                    program.size / 1024,
                    if program.has_ui { "" } else { " · no UI" }
                ),
                p.text_muted,
            ))
            .maybe(renaming(), |el| {
                el.child(Field::new(name).label("Name".to_string()))
            })
            .maybe_child(failure(&p, problem.read().clone()))
            .child(actions)
    }

    fn render_key(&self) -> DiffKey {
        DiffKey::from(&self.program.id)
    }
}

/// A ledger's members, as its leader sees them: they can be taken out or offered to lead, and
/// the known peers that aren't members yet added.
#[derive(PartialEq)]
struct Members(LedgerView, Vec<PeerView>);

impl Component for Members {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut problem = use_state(|| None::<String>);
        let ledger = &self.0;
        let others: Vec<PeerView> = self
            .1
            .iter()
            .filter(|peer| !peer.blocked && ledger.members.iter().all(|m| m.id != peer.id))
            .cloned()
            .collect();

        rect()
            .width(Size::fill())
            .spacing(6.)
            .children(ledger.members.iter().filter(|m| !m.leader).map(|member| {
                let (model, id, peer) = (model.clone(), ledger.id.clone(), member.id.clone());
                let (lead_model, lead_id) = (model.clone(), id.clone());
                // offering it again takes the offer back
                let (lead_peer, lead_label) = match member.offered {
                    true => (String::new(), "Take back the offer"),
                    false => (peer.clone(), "Offer to lead"),
                };
                button_row()
                    .child(
                        label()
                            .font_size(12.)
                            .color(p.text)
                            .text(if member.name.is_empty() {
                                member.short.clone()
                            } else {
                                format!("{} ({})", member.name, member.short)
                            }),
                    )
                    .child(
                        Btn::new("Take out")
                            .text()
                            .on_press(move |()| problem.set(model.remove_member(&id, &peer))),
                    )
                    .child(Btn::new(lead_label).text().on_press(move |()| {
                        problem.set(lead_model.hand_over(&lead_id, &lead_peer))
                    }))
                    .into_element()
            }))
            .maybe(others.is_empty(), |el| {
                el.child(small(
                    "Add peers on the Peers tab to make them members.",
                    p.text_muted,
                ))
            })
            .children(others.iter().map(|peer| {
                let (model, id, key) = (model.clone(), ledger.id.clone(), peer.id.clone());
                let name = peer.name.clone();
                button_row()
                    .child(
                        label()
                            .font_size(12.)
                            .color(p.text_muted)
                            .text(if name.is_empty() {
                                peer.short.clone()
                            } else {
                                format!("{name} ({})", peer.short)
                            }),
                    )
                    .child(
                        Btn::new("Add")
                            .text()
                            .on_press(move |()| problem.set(model.add_member(&id, &key, ""))),
                    )
                    .into_element()
            }))
            .maybe_child(failure(&p, problem.read().clone()))
    }
}
