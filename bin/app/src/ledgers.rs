//! The ledgers this device holds, which their members share. Each has its own entries, synced
//! with its other members, and a leader who picks the state module everybody runs over them
//! (which builds its state) and the modules that show it (views, reports, its schema), who the
//! members are (and what they're called), and the rule that says who may write what. Only the
//! leader changes those; everyone else follows. Ledgers are founded in the admin app, which also
//! takes members out and changes rules.

use freya::prelude::*;
use almanac_app_core::{LedgerView, Role};

use crate::{model::use_model, platform, theme::use_palette, use_nav, widgets::*};

#[derive(PartialEq)]
pub struct LedgersScreen;

impl Component for LedgersScreen {
    fn render(&self) -> impl IntoElement {
        let model = use_model();
        let ledgers = model
            .read()
            .as_ref()
            .map(|s| s.ledgers.clone())
            .unwrap_or_default();
        rect()
            .width(Size::fill())
            .spacing(12.)
            .children(
                ledgers
                    .iter()
                    .map(|ledger| LedgerCard(ledger.clone()).into_element()),
            )
            .maybe(ledgers.is_empty(), |el| {
                el.child(text(
                    "No ledgers yet: join one with an invite, or found one in the admin app.",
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
struct LedgerCard(LedgerView);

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
                    .maybe(ledger.leads || ledger.role == "admin", |el| {
                        el.child(
                            Btn::new("Members")
                                .text()
                                .on_press(move |()| editing.set(Editing::Members)),
                        )
                    })
                    .maybe(ledger.leads, |el| {
                        let current = current.clone();
                        el.child(Btn::new("Rename").text().on_press(move |()| {
                            name.set(current.clone());
                            editing.set(Editing::Name);
                        }))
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
            .filter(|m| m.role != "leader")
            .map(|m| {
                let name = if m.name.is_empty() { &m.short } else { &m.name };
                match m.role.as_str() {
                    "admin" => format!("{name} (admin)"),
                    _ => name.clone(),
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
                format!(
                    "Led by {}.{}",
                    ledger.leaders.join(", "),
                    match ledger.role.as_str() {
                        "leader" => " This device is one of its leaders.",
                        "admin" => " This device is an admin of it: it adds and takes out members.",
                        _ => "",
                    }
                ),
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
            .maybe(ledger.inference.len() == 1, |el| {
                el.child(small(format!("Model: {}", ledger.inference[0]), p.text_muted))
            })
            .maybe(ledger.inference.len() > 1, |el| {
                let used = ledger.inference_used.unwrap_or(0) as usize;
                el.child(
                    Select::new()
                        .cursor(CursorIcon::Pointer)
                        .selected_item(format!("Model: {}", ledger.inference[used]))
                        .children(ledger.inference.iter().enumerate().map(|(i, lent)| {
                            let (model, id) = (model.clone(), id.clone());
                            MenuItem::new()
                                .selected(i == used)
                                .on_press(move |_| {
                                    problem.set(model.choose_inference(&id, i as u32))
                                })
                                .child(lent.clone())
                                .into_element()
                        })),
                )
            })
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
                el.child(Members(ledger.clone()))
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

/// The roles a leader gives members, and what's pressed to give each.
const ROLES: [(&str, &str); 3] = [
    ("leader", "Make a leader"),
    ("admin", "Make an admin"),
    ("member", "Make a member"),
];

/// A ledger's members, as its leaders and admins see them: leaders give them roles, and take them
/// out, and admins take out members that are neither. Devices become members with invites (see
/// the Peers tab).
#[derive(PartialEq)]
struct Members(LedgerView);

impl Component for Members {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut problem = use_state(|| None::<String>);
        let ledger = &self.0;

        rect()
            .width(Size::fill())
            .spacing(6.)
            .children(ledger.members.iter().filter(|m| !m.is_me).map(|member| {
                let name = if member.name.is_empty() {
                    member.short.clone()
                } else {
                    format!("{} ({})", member.name, member.short)
                };
                let removable = ledger.leads || member.role == "member";
                button_row()
                    .child(
                        label()
                            .font_size(12.)
                            .color(p.text)
                            .text(format!("{name} · {}", member.role)),
                    )
                    .maybe(ledger.leads, |row| {
                        let others = ROLES.into_iter().filter(|(r, _)| *r != member.role);
                        row.children(others.map(|(role, label)| {
                            let (model, id) = (model.clone(), ledger.id.clone());
                            let peer = member.id.clone();
                            Btn::new(label)
                                .text()
                                .on_press(move |()| problem.set(model.set_role(&id, &peer, role)))
                                .into_element()
                        }))
                    })
                    .maybe(removable, |row| {
                        let (model, id) = (model.clone(), ledger.id.clone());
                        let peer = member.id.clone();
                        row.child(
                            Btn::new("Take out")
                                .text()
                                .on_press(move |()| problem.set(model.remove_member(&id, &peer))),
                        )
                    })
                    .into_element()
            }))
            .maybe_child(failure(&p, problem.read().clone()))
    }
}
