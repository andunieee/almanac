//! The ledgers this device holds: programs' logs, which their members share. Each has its own
//! entries, synced with its other members, and a leader who picks the program everybody runs,
//! who the members are (and what they're called), and the rule that says who may write what.
//! Only the leader changes those; everyone else follows.

use app_core::{PeerView, ProgramView};
use freya::prelude::*;

use crate::{model::use_model, platform, theme::use_palette, widgets::*};

#[derive(PartialEq)]
pub struct ProgramsScreen;

impl Component for ProgramsScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut problem = use_state(|| None::<String>);
        let (programs, peers) = model
            .read()
            .as_ref()
            .map(|s| (s.programs.clone(), s.peers.known.clone()))
            .unwrap_or_default();
        let import = {
            let model = model.clone();
            move |()| {
                let model = model.clone();
                spawn(async move {
                    if let Some((name, wasm)) = platform::pick_program().await {
                        problem.set(model.import_program(name, wasm));
                    }
                });
            }
        };
        let found = move |()| problem.set(model.found_builtin());

        rect()
            .width(Size::fill())
            .spacing(12.)
            .children(
                programs
                    .iter()
                    .map(|program| ProgramCard(program.clone(), peers.clone()).into_element()),
            )
            .maybe(programs.is_empty(), |el| {
                el.child(text(
                    "No ledgers yet. Start one, or get one a peer shares with this device.",
                ))
            })
            .child(
                button_row()
                    .child(Btn::new("New ledger").on_press(found))
                    .child(Btn::new("New with a program…").outline().on_press(import)),
            )
            .child(small(
                "Ledgers peers share with this device are offered on the Peers tab.",
                p.text_muted,
            ))
            .maybe_child(failure(&p, problem.read().clone()))
    }
}

/// What a card is showing besides the ledger: a form to change something.
#[derive(Clone, Copy, PartialEq)]
enum Editing {
    Nothing,
    Name,
    Rule,
    Members,
    Removing,
}

#[derive(PartialEq)]
struct ProgramCard(ProgramView, Vec<PeerView>);

impl Component for ProgramCard {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let program = &self.0;
        let mut editing = use_state(|| Editing::Nothing);
        let mut name = use_state(|| program.name.clone());
        let mut rule = use_state(|| program.rule.clone());
        let mut problem = use_state(|| None::<String>);
        let id = program.id.clone();
        let close = move |()| editing.set(Editing::Nothing);

        let actions = match editing() {
            Editing::Name => {
                let (model, id) = (model.clone(), id.clone());
                button_row()
                    .child(Btn::new("Save").text().on_press(move |()| {
                        let failed = model.rename_program(&id, &name.peek());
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
            Editing::Removing => {
                let (model, id) = (model.clone(), id.clone());
                button_row()
                    .child(
                        Btn::new("Remove")
                            .text()
                            .on_press(move |()| problem.set(model.remove_program(&id))),
                    )
                    .child(Btn::new("Keep").text().on_press(close))
            }
            Editing::Nothing => {
                let current = (program.name.clone(), program.rule.clone());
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
                    .maybe(program.leads, |el| {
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
                        .child(Btn::new("Change program…").text().on_press(update))
                    })
                    .child(
                        Btn::new("Remove…")
                            .text()
                            .on_press(move |()| editing.set(Editing::Removing)),
                    )
            }
        };

        let members = program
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
            .child(small(
                if program.leads {
                    format!("This device ({}) leads it.", program.leader)
                } else {
                    format!("Led by {}.", program.leader)
                },
                p.text_muted,
            ))
            .child(small(
                if members.is_empty() {
                    "No other members.".to_string()
                } else {
                    format!("Members: {}", members.join(", "))
                },
                p.text_muted,
            ))
            .child(code(format!("rule: {}", program.rule), p.text_muted))
            .child(code(
                format!(
                    "{} · config {} · build {}",
                    program.short, program.version, program.module
                ),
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
            .maybe(editing() == Editing::Members, |el| {
                el.child(Members(program.clone(), self.1.clone()))
            })
            .maybe(editing() == Editing::Removing, |el| {
                el.child(small(
                    format!(
                        "Remove {} and its entries from this device? Its other members keep theirs.",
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

/// A ledger's members, as its leader sees them: they can be taken out or made the leader, and
/// the known peers that aren't members yet added.
#[derive(PartialEq)]
struct Members(ProgramView, Vec<PeerView>);

impl Component for Members {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut problem = use_state(|| None::<String>);
        let program = &self.0;
        let others: Vec<PeerView> = self
            .1
            .iter()
            .filter(|peer| !peer.blocked && program.members.iter().all(|m| m.id != peer.id))
            .cloned()
            .collect();

        rect()
            .width(Size::fill())
            .spacing(6.)
            .children(program.members.iter().filter(|m| !m.leader).map(|member| {
                let (model, id, peer) = (model.clone(), program.id.clone(), member.id.clone());
                let (lead_model, lead_id, lead_peer) = (model.clone(), id.clone(), peer.clone());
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
                    .child(Btn::new("Make leader").text().on_press(move |()| {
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
                let (model, id, key) = (model.clone(), program.id.clone(), peer.id.clone());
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
