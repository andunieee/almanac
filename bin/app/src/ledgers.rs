//! The ledgers this device holds, which their members share. Each has its own entries, synced
//! with its other members, and a leader who picks the state module everybody runs over them
//! (which builds its state) and the modules that show it (views, reports, its schema), who the
//! members are (and what they're called), and the rule that says who may write what. Only the
//! leader changes those; everyone else follows. Ledgers are founded in the admin app, which also
//! takes members out and changes rules.

use freya::prelude::*;
use almanac_app_core::{LedgerView, Role};

use almanac_i18n::t;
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
                el.child(text(t!("no-ledgers")))
            })
    }
}

/// A name for a ledger from its state module's file's: "shared_expenses" is "Shared expenses".
fn program_name(file: &str) -> String {
    let words = file.trim().replace(['_', '-'], " ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => t!("ledger"),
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
                    .child(Btn::new(t!("save")).text().on_press(move |()| {
                        let failed = model.rename_ledger(&id, &name.peek());
                        if failed.is_none() {
                            editing.set(Editing::Nothing);
                        }
                        problem.set(failed);
                    }))
                    .child(Btn::new(t!("cancel")).text().on_press(close))
            }
            Editing::Members | Editing::Modules => {
                button_row().child(Btn::new(t!("done")).text().on_press(close))
            }
            Editing::Removing => {
                let (model, id) = (model.clone(), id.clone());
                button_row()
                    .child(
                        Btn::new(t!("remove-ledger"))
                            .text()
                            .on_press(move |()| problem.set(model.remove_ledger(&id))),
                    )
                    .child(Btn::new(t!("keep")).text().on_press(close))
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
                        el.child(Btn::new(t!("open")).text().on_press(move |()| {
                            problem.set(model.select_ledger(&id));
                            nav.show_view();
                        }))
                    })
                    .maybe(ledger.leads || ledger.role == "admin", |el| {
                        el.child(
                            Btn::new(t!("members"))
                                .text()
                                .on_press(move |()| editing.set(Editing::Members)),
                        )
                    })
                    .maybe(ledger.leads, |el| {
                        let current = current.clone();
                        el.child(Btn::new(t!("rename")).text().on_press(move |()| {
                            name.set(current.clone());
                            editing.set(Editing::Name);
                        }))
                        .child(Btn::new(t!("update-state")).text().on_press(update))
                        .child(
                            Btn::new(t!("modules"))
                                .text()
                                .on_press(move |()| editing.set(Editing::Modules)),
                        )
                    })
                    .child(
                        Btn::new(t!("remove"))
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
                    "admin" => t!("name-admin", name = name.as_str()),
                    _ => name.clone(),
                }
            })
            .collect::<Vec<_>>();
        card(&p)
            .maybe(ledger.selected, |el| {
                el.border(Border::new().fill(p.accent).width(1.5))
            })
            .child(title(if ledger.selected {
                t!("name-open", name = ledger.name.as_str())
            } else {
                ledger.name.clone()
            }))
            .child(small(format!("{} KiB", ledger.size / 1024), p.text_muted))
            .child(small(
                match ledger.role.as_str() {
                    "leader" => t!("led-by-you-lead", leaders = ledger.leaders.join(", ")),
                    "admin" => t!("led-by-you-admin", leaders = ledger.leaders.join(", ")),
                    _ => t!("led-by", leaders = ledger.leaders.join(", ")),
                },
                p.text_muted,
            ))
            .child(small(
                if members.is_empty() {
                    t!("no-other-members")
                } else {
                    t!("members-list", members = members.join(", "))
                },
                p.text_muted,
            ))
            .child(small(
                [
                    match ledger.views.as_slice() {
                        [] => t!("no-view"),
                        views => t!("views-list", views = views.join(", ")),
                    },
                    match ledger.reports.as_slice() {
                        [] => String::new(),
                        reports => t!("reports-list", reports = reports.join(", ")),
                    },
                    if ledger.schema {
                        t!("schema-short")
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
                el.child(small(t!("model-used", model = ledger.inference[0].as_str()), p.text_muted))
            })
            .maybe(ledger.inference.len() > 1, |el| {
                let used = ledger.inference_used.unwrap_or(0) as usize;
                el.child(
                    Select::new()
                        .cursor(CursorIcon::Pointer)
                        .selected_item(t!("model-used", model = ledger.inference[used].as_str()))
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
            .child(code(t!("state-module", module = ledger.state.as_str()), p.text_muted))
            .child(code(t!("rule", rule = ledger.rule.as_str()), p.text_muted))
            .child(code(
                t!(
                    "config-version",
                    ledger = ledger.short.as_str(),
                    version = ledger.version
                ),
                p.text_muted,
            ))
            .maybe(editing() == Editing::Name, |el| {
                el.child(Field::new(name).label(t!("name")))
            })
            .maybe(editing() == Editing::Members, |el| {
                el.child(Members(ledger.clone()))
            })
            .maybe(editing() == Editing::Modules, |el| {
                el.child(Modules(ledger.clone()))
            })
            .maybe(editing() == Editing::Removing, |el| {
                el.child(small(
                    t!("remove-question", ledger = ledger.name.as_str()),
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
                    Btn::new(t!("replace"))
                        .text()
                        .on_press(pick(Some(role), false)),
                )
                .child(
                    Btn::new(t!("take-out"))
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
                    .map(|view| row(Role::View(view.clone()), t!("view-named", name = view.as_str()))),
            )
            .children(
                ledger
                    .reports
                    .iter()
                    .map(|report| row(Role::Report(report.clone()), t!("report-named", name = report.as_str()))),
            )
            .maybe(ledger.schema, |el| {
                el.child(row(Role::Schema, t!("schema")))
            })
            .child(
                button_row()
                    .child(Btn::new(t!("add-view")).text().on_press(pick(None, true)))
                    .child(Btn::new(t!("add-report")).text().on_press(pick(None, false)))
                    .maybe(!ledger.schema, |el| {
                        el.child(
                            Btn::new(t!("add-schema"))
                                .text()
                                .on_press(pick(Some(Role::Schema), false)),
                        )
                    }),
            )
            .map(adding.read().clone(), |el, (view, _)| {
                el.child(
                    Field::new(name).label(if view {
                        t!("view-name")
                    } else {
                        t!("report-name")
                    }),
                )
                .child(
                    button_row()
                        .child(Btn::new(t!("add")).text().on_press(add.clone()))
                        .child(
                            Btn::new(t!("cancel"))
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

/// The roles a leader gives members.
const ROLES: [&str; 3] = ["leader", "admin", "member"];

fn role_name(role: &str) -> String {
    match role {
        "leader" => t!("role-leader"),
        "admin" => t!("role-admin"),
        _ => t!("role-member"),
    }
}

/// What's pressed to give a role.
fn give_role(role: &str) -> String {
    match role {
        "leader" => t!("make-leader"),
        "admin" => t!("make-admin"),
        _ => t!("make-member"),
    }
}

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
                            .text(format!("{name} · {}", role_name(&member.role))),
                    )
                    .maybe(ledger.leads, |row| {
                        let others = ROLES.into_iter().filter(|r| *r != member.role);
                        row.children(others.map(|role| {
                            let (model, id) = (model.clone(), ledger.id.clone());
                            let peer = member.id.clone();
                            Btn::new(give_role(role))
                                .text()
                                .on_press(move |()| problem.set(model.set_role(&id, &peer, role)))
                                .into_element()
                        }))
                    })
                    .maybe(removable, |row| {
                        let (model, id) = (model.clone(), ledger.id.clone());
                        let peer = member.id.clone();
                        row.child(
                            Btn::new(t!("take-out"))
                                .text()
                                .on_press(move |()| problem.set(model.remove_member(&id, &peer))),
                        )
                    })
                    .into_element()
            }))
            .maybe_child(failure(&p, problem.read().clone()))
    }
}
