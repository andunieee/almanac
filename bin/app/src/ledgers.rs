//! The ledgers this device holds, which their members share. Each has its own entries, synced
//! with its other members, and a leader who picks the state module everybody runs over them (which
//! builds its state) and the modules that show it (UIs, views, forms), who the members are (and
//! what they're called), and the rule that says who may write what. Only the leader changes
//! those; everyone else follows.

use freya::prelude::*;
use rigatonn_app_core::{LedgerView, PeerView, Role};

use crate::{
    model::use_model,
    platform,
    theme::use_palette,
    use_nav,
    widgets::*,
    write::{self, WriteModule},
};

#[derive(PartialEq)]
pub struct LedgersScreen;

impl Component for LedgersScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let nav = use_nav();
        let mut problem = use_state(|| None::<String>);
        // the state module picked for a new ledger, which is named before it's founded
        let mut picked = use_state(|| None::<Vec<u8>>);
        let mut name = use_state(String::new);
        let mut writing = use_state(|| false);
        let (ledgers, peers) = model
            .read()
            .as_ref()
            .map(|s| (s.ledgers.clone(), s.peers.known.clone()))
            .unwrap_or_default();
        let pick = move |()| {
            spawn(async move {
                if let Some((file, wasm)) = platform::pick_module().await {
                    name.set(program_name(&file));
                    picked.set(Some(wasm));
                    problem.set(None);
                }
            });
        };
        let found = move |()| {
            let Some(wasm) = picked.peek().clone() else {
                return;
            };
            let failed = model.found_ledger(name.peek().clone(), wasm);
            if failed.is_none() {
                picked.set(None);
                nav.show_ui();
            }
            problem.set(failed);
        };

        let new_ledger: Element = if picked.read().is_some() {
            card(&p)
                .child(title("New ledger"))
                .child(Field::new(name).label("Ledger".to_string()))
                .child(small(
                    "The ledger holds the entries its members share; the state module picked \
                     makes its state of them. Its leader can run another build of it later, and \
                     add UIs that show it.",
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
                .child(
                    button_row()
                        .child(Btn::new("New ledger…").on_press(pick))
                        .maybe(write::here(), |row| {
                            row.child(
                                Btn::new(if writing() {
                                    "Close"
                                } else {
                                    "Have a model write one…"
                                })
                                .outline()
                                .on_press(move |()| writing.toggle()),
                            )
                        }),
                )
                .child(small(
                    "A new ledger runs the state module picked (a .wasm file), which builds its \
                     state from its entries, or one a model writes. Ledgers peers share with this \
                     device are offered on the Peers tab.",
                    p.text_muted,
                ))
                .maybe(writing(), |el| {
                    el.child(WriteModule {
                        ledger: None,
                        uis: Vec::new(),
                        views: Vec::new(),
                    })
                })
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
                    "No ledgers yet. Start one with a state module (a .wasm file), or get one a \
                     peer shares with this device.",
                ))
            })
            .child(new_ledger)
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
    Rule,
    Members,
    Modules,
    Models,
    Write,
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
            Editing::Members | Editing::Modules | Editing::Models | Editing::Write => {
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
                let current = (ledger.name.clone(), ledger.rule.clone());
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
                            nav.show_ui();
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
                        .child(Btn::new("Update state module…").text().on_press(update))
                        .child(
                            Btn::new("Modules")
                                .text()
                                .on_press(move |()| editing.set(Editing::Modules)),
                        )
                        .child(
                            Btn::new("Shared models")
                                .text()
                                .on_press(move |()| editing.set(Editing::Models)),
                        )
                        .maybe(write::here(), |el| {
                            el.child(
                                Btn::new("Write with a model…")
                                    .text()
                                    .on_press(move |()| editing.set(Editing::Write)),
                            )
                        })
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
            .child(small(
                [
                    match ledger.uis.as_slice() {
                        [] => "No UI".to_string(),
                        uis => format!("UIs: {}", uis.join(", ")),
                    },
                    match ledger.views.as_slice() {
                        [] => String::new(),
                        views => format!("views: {}", views.join(", ")),
                    },
                    if ledger.forms { "forms".into() } else { String::new() },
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
                el.child(Members(ledger.clone(), self.1.clone()))
            })
            .maybe(editing() == Editing::Modules, |el| {
                el.child(Modules(ledger.clone()))
            })
            .maybe(editing() == Editing::Models, |el| {
                el.child(SharedModels(ledger.clone()))
            })
            .maybe(editing() == Editing::Write, |el| {
                el.child(WriteModule {
                    ledger: Some(ledger.id.clone()),
                    uis: ledger.uis.clone(),
                    views: ledger.views.clone(),
                })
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

/// The modules a ledger names besides its state module, as its leader sees them: UIs and views can
/// be added (from a file, named), replaced or taken out, and so can its forms.
#[derive(PartialEq)]
struct Modules(LedgerView);

impl Component for Modules {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut problem = use_state(|| None::<String>);
        // a UI or view picked to add, being named: whether it's a UI, and its WASM
        let mut adding = use_state(|| None::<(bool, Vec<u8>)>);
        let mut name = use_state(String::new);
        let ledger = &self.0;
        let id = ledger.id.clone();

        // picks a file for `role`, or to add a UI or a view if there's no role yet
        let pick = |role: Option<Role>, ui: bool| {
            let (model, id) = (model.clone(), id.clone());
            move |()| {
                let (model, id, role) = (model.clone(), id.clone(), role.clone());
                spawn(async move {
                    if let Some((file, wasm)) = platform::pick_module().await {
                        match role {
                            Some(role) => problem.set(model.set_module(&id, role, Some(wasm))),
                            None => {
                                name.set(program_name(&file));
                                adding.set(Some((ui, wasm)));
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
                let Some((ui, wasm)) = adding.peek().clone() else {
                    return;
                };
                let name = name.peek().clone();
                let role = if ui { Role::Ui(name) } else { Role::View(name) };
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
                    .uis
                    .iter()
                    .map(|ui| row(Role::Ui(ui.clone()), format!("UI {ui}"))),
            )
            .children(
                ledger
                    .views
                    .iter()
                    .map(|view| row(Role::View(view.clone()), format!("View {view}"))),
            )
            .maybe(ledger.forms, |el| {
                el.child(row(Role::Forms, "Forms".into()))
            })
            .child(
                button_row()
                    .child(Btn::new("Add a UI…").text().on_press(pick(None, true)))
                    .child(Btn::new("Add a view…").text().on_press(pick(None, false)))
                    .maybe(!ledger.forms, |el| {
                        el.child(
                            Btn::new("Add forms…")
                                .text()
                                .on_press(pick(Some(Role::Forms), false)),
                        )
                    }),
            )
            .map(adding.read().clone(), |el, (ui, _)| {
                el.child(
                    Field::new(name).label(
                        if ui {
                            "The UI's name"
                        } else {
                            "The view's name"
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
            .child(small(
                "UIs show the state and ask for entries; views answer a server's visitors with \
                 pages of it; forms describe the entries the state module takes, for apps that edit \
                 them. Every member gets them.",
                p.text_muted,
            ))
            .maybe_child(failure(&p, problem.read().clone()))
    }
}

fn label_text(p: &crate::theme::Palette, text: String) -> impl IntoElement {
    label().font_size(12.).color(p.text).text(text)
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

/// The device's own accounts with providers of models, which the ledger it leads may share with
/// its members.
#[derive(PartialEq)]
struct SharedModels(LedgerView);

impl Component for SharedModels {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut problem = use_state(|| None::<String>);
        let ledger = &self.0;
        let own: Vec<_> = model
            .read()
            .as_ref()
            .map(|s| s.ai.accounts.clone())
            .unwrap_or_default()
            .into_iter()
            .filter(|a| a.shared_by.is_empty())
            .collect();
        rect()
            .width(Size::fill())
            .spacing(6.)
            .child(small(
                "Members can use the accounts it shares, with their keys, which they keep: to \
                 take one back from them, revoke its key with its provider.",
                p.text_muted,
            ))
            .maybe(own.is_empty(), |el| {
                el.child(small(
                    "This device has no accounts of its own: add one under Models.",
                    p.text_muted,
                ))
            })
            .children(own.into_iter().map(|account| {
                let shared = ledger.ai.contains(&account.id);
                let (model, ledger, id) = (model.clone(), ledger.id.clone(), account.id.clone());
                check_row(&p, shared, true, true, account.label, move |share| {
                    problem.set(model.share_account(&ledger, &id, share))
                })
                .into_element()
            }))
            .maybe_child(failure(&p, problem.read().clone()))
    }
}
