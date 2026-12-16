//! The ledgers this device holds, which their members share. Each has its own entries, synced
//! with its other members, and a leader who picks the state module everybody runs over them
//! (which builds its state) and the modules that show it (views, reports, its schema), who the
//! members are (and what they're called), and the rule that says who may write what. Only the
//! leader changes those; everyone else follows. Ledgers are founded in the admin app, which also
//! takes members out and changes rules.

use freya::prelude::*;
use rigatonn_app_core::{LedgerView, PeerView, Role};

use crate::{model::use_model, platform, theme::use_palette, use_nav, widgets::*};

#[derive(PartialEq)]
pub struct LedgersScreen;

impl Component for LedgersScreen {
    fn render(&self) -> impl IntoElement {
        let model = use_model();
        let (ledgers, peers) = model
            .read()
            .as_ref()
            .map(|s| (s.ledgers.clone(), s.peers.known.clone()))
            .unwrap_or_default();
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
                    "No ledgers yet: get one from a peer, or found one in the admin app.",
                ))
            })
    }
}

/// A name for a ledger from its state module's file's: "shared_expenses" is "Shared expenses".
fn program_name(file: &str) -> String {
    let words = file.trim().replace(['_', '-'], " ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "Ledger".into(),
    }
}

/// What a card is showing besides the ledger: a form to change something.
#[derive(Clone, Copy, PartialEq)]
enum Editing {
    Nothing,
    Name,
    Members,
    Modules,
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
            Editing::Members | Editing::Modules => {
                button_row().child(Btn::new("Done").text().on_press(close))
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
                let current = ledger.name.clone();
                let update = {
                    let (model, id) = (model.clone(), id.clone());
                    move |()| {
                        let (model, id) = (model.clone(), id.clone());
                        spawn(async move {
                            if let Some((_, wasm)) = platform::pick_module().await {
                                problem.set(model.update_state(&id, wasm));
                            }
                        });
                    }
                };
                button_row()
                    .maybe(!ledger.selected, |el| {
                        let (model, id) = (model.clone(), id.clone());
                        el.child(Btn::new("Open").text().on_press(move |()| {
                            problem.set(model.select_ledger(&id));
                            nav.show_view();
                        }))
                    })
                    .maybe(ledger.leads, |el| {
                        let current = current.clone();
                        el.child(Btn::new("Rename").text().on_press(move |()| {
                            name.set(current.clone());
                            editing.set(Editing::Name);
                        }))
                        .child(
                            Btn::new("Members")
                                .text()
                                .on_press(move |()| editing.set(Editing::Members)),
                        )
                        .child(Btn::new("Update state module…").text().on_press(update))
                        .child(
                            Btn::new("Modules")
                                .text()
                                .on_press(move |()| editing.set(Editing::Modules)),
                        )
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
        card(&p)
            .maybe(ledger.selected, |el| {
                el.border(Border::new().fill(p.accent).width(1.5))
            })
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
                    .map(|to| small(format!("Offered to {to}."), p.text_muted)),
            )
            .child(small(
                if members.is_empty() {
                    "No other members.".to_string()
                } else {
                    format!("Members: {}", members.join(", "))
                },
                p.text_muted,
            ))
            .child(small(
                [
                    match ledger.views.as_slice() {
                        [] => "No view".to_string(),
                        views => format!("Views: {}", views.join(", ")),
                    },
                    match ledger.reports.as_slice() {
                        [] => String::new(),
                        reports => format!("reports: {}", reports.join(", ")),
                    },
                    if ledger.schema {
                        "schema".into()
                    } else {
                        String::new()
                    },
                ]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" · "),
                p.text_muted,
            ))
            .child(code(format!("state module {}", ledger.state), p.text_muted))
            .child(code(format!("rule: {}", ledger.rule), p.text_muted))
            .child(code(
                format!("{} · config {}", ledger.short, ledger.version),
                p.text_muted,
            ))
            .maybe(editing() == Editing::Name, |el| {
                el.child(Field::new(name).label("Name".to_string()))
            })
            .maybe(editing() == Editing::Members, |el| {
                el.child(Members(ledger.clone(), self.1.clone()))
            })
            .maybe(editing() == Editing::Modules, |el| {
                el.child(Modules(ledger.clone()))
            })
            .maybe(editing() == Editing::Removing, |el| {
                el.child(small(
                    format!("Remove {} and its entries from this device?", ledger.name),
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

/// The modules a ledger names besides its state module, as its leader sees them: views and reports
/// can be added (from a file, named), replaced or taken out, and so can its schema.
#[derive(PartialEq)]
struct Modules(LedgerView);

impl Component for Modules {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut problem = use_state(|| None::<String>);
        // a view or report picked to add, being named: whether it's a view, and its WASM
        let mut adding = use_state(|| None::<(bool, Vec<u8>)>);
        let mut name = use_state(String::new);
        let ledger = &self.0;
        let id = ledger.id.clone();

        // picks a file for `role`, or to add a view or a report if there's no role yet
        let pick = |role: Option<Role>, view: bool| {
            let (model, id) = (model.clone(), id.clone());
            move |()| {
                let (model, id, role) = (model.clone(), id.clone(), role.clone());
                spawn(async move {
                    if let Some((file, wasm)) = platform::pick_module().await {
                        match role {
                            Some(role) => problem.set(model.set_module(&id, role, Some(wasm))),
                            None => {
                                name.set(program_name(&file));
                                adding.set(Some((view, wasm)));
                                problem.set(None);
                            }
                        }
                    }
                });
            }
        };
        let row = |role: Role, label: String| {
            let (model, id, out) = (model.clone(), id.clone(), role.clone());
            button_row()
                .child(label_text(&p, label))
                .child(
                    Btn::new("Replace…")
                        .text()
                        .on_press(pick(Some(role), false)),
                )
                .child(
                    Btn::new("Take out")
                        .text()
                        .on_press(move |()| problem.set(model.set_module(&id, out.clone(), None))),
                )
                .into_element()
        };
        let add = {
            let (model, id) = (model.clone(), id.clone());
            move |()| {
                let Some((view, wasm)) = adding.peek().clone() else {
                    return;
                };
                let name = name.peek().clone();
                let role = if view {
                    Role::View(name)
                } else {
                    Role::Report(name)
                };
                let failed = model.set_module(&id, role, Some(wasm));
                if failed.is_none() {
                    adding.set(None);
                }
                problem.set(failed);
            }
        };

        rect()
            .width(Size::fill())
            .spacing(6.)
            .children(
                ledger
                    .views
                    .iter()
                    .map(|view| row(Role::View(view.clone()), format!("View {view}"))),
            )
            .children(
                ledger
                    .reports
                    .iter()
                    .map(|report| row(Role::Report(report.clone()), format!("Report {report}"))),
            )
            .maybe(ledger.schema, |el| {
                el.child(row(Role::Schema, "Schema".into()))
            })
            .child(
                button_row()
                    .child(Btn::new("Add a view…").text().on_press(pick(None, true)))
                    .child(Btn::new("Add a report…").text().on_press(pick(None, false)))
                    .maybe(!ledger.schema, |el| {
                        el.child(
                            Btn::new("Add a schema…")
                                .text()
                                .on_press(pick(Some(Role::Schema), false)),
                        )
                    }),
            )
            .map(adding.read().clone(), |el, (view, _)| {
                el.child(
                    Field::new(name).label(
                        if view {
                            "The view's name"
                        } else {
                            "The report's name"
                        }
                        .to_string(),
                    ),
                )
                .child(
                    button_row()
                        .child(Btn::new("Add").text().on_press(add.clone()))
                        .child(
                            Btn::new("Cancel")
                                .text()
                                .on_press(move |()| adding.set(None)),
                        ),
                )
            })
            .maybe_child(failure(&p, problem.read().clone()))
    }
}

fn label_text(p: &crate::theme::Palette, text: String) -> impl IntoElement {
    label().font_size(12.).color(p.text).text(text)
}

/// A ledger's members, as its leader sees them: they can be offered to lead, and the known peers
/// that aren't members yet (and that added this device, as it added them) added. Only the admin
/// app takes them out.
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
            .filter(|peer| peer.addable.iter().any(|l| l.id == ledger.id))
            .cloned()
            .collect();

        rect()
            .width(Size::fill())
            .spacing(6.)
            .children(ledger.members.iter().filter(|m| !m.leader).map(|member| {
                let (lead_model, lead_id, peer) =
                    (model.clone(), ledger.id.clone(), member.id.clone());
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
                    .child(Btn::new(lead_label).text().on_press(move |()| {
                        problem.set(lead_model.hand_over(&lead_id, &lead_peer))
                    }))
                    .into_element()
            }))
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
