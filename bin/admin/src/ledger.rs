//! What a ledger's config says besides its programs: its name, its members and leader, the rule
//! that says who may write what, and the models it lends its members' apps. Only its leaders
//! change them, and its admins who's a member. And its state, which can be rebuilt, and the
//! configs it had.

use freya::prelude::*;
use almanac_app::{theme::use_palette, widgets::*};

use crate::{
    admin::{LedgerView, Lending, MemberView, Publishing},
    model::use_model,
    models::ModelPick,
};

#[derive(PartialEq)]
pub struct LedgerScreen;

impl Component for LedgerScreen {
    fn render(&self) -> impl IntoElement {
        let model = use_model();
        let Some(ledger) = model.ledger() else {
            return rect();
        };
        rect()
            .width(Size::fill())
            .spacing(16.)
            .child(About(ledger.clone()))
            .child(State(ledger.clone()))
            .child(Members(ledger.clone()))
            .child(Rule(ledger.clone()))
            .child(Lent(ledger.clone(), Lending::Inference))
            .child(Lent(ledger.clone(), Lending::Speech))
            .child(History(ledger))
    }
}

/// Its name, who leads it, and taking it off this device.
#[derive(PartialEq)]
struct About(LedgerView);

impl Component for About {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let ledger = &self.0;
        let name = use_state(|| ledger.name.clone());
        let mut removing = use_state(|| false);
        let mut problem = use_state(|| None::<String>);
        let id = ledger.id.clone();
        let rename = {
            let (model, id) = (model.clone(), id.clone());
            move |()| problem.set(model.attempt(|a| a.rename(&id, &name.peek())))
        };
        let remove = {
            let (model, id) = (model.clone(), id.clone());
            move |()| problem.set(model.attempt(|a| a.remove(&id)))
        };
        card(&p)
            .child(title(ledger.name.clone()))
            .child(small(
                format!(
                    "Led by {}.{}",
                    ledger.leaders.join(", "),
                    match ledger.role.as_str() {
                        "leader" => " This device is one of its leaders.",
                        "admin" => " This device is an admin of it: it invites and takes out members.",
                        _ => "",
                    }
                ),
                p.text_muted,
            ))
            .child(code(
                format!("{} · config {}", ledger.id, ledger.version),
                p.text_muted,
            ))
            .maybe(ledger.leads, |el| {
                el.child(Field::new(name).label("Its name".to_string()))
                    .maybe(*name.read() != ledger.name, |el| {
                        el.child(button_row().child(Btn::new("Rename").on_press(rename)))
                    })
            })
            .maybe_child(failure(&p, problem.read().clone()))
            .child(if removing() {
                button_row()
                    .child(small(
                        format!(
                            "Remove {} from this device? Its other members keep it.",
                            ledger.name
                        ),
                        p.error,
                    ))
                    .child(Btn::new("Remove").text().on_press(remove))
                    .child(
                        Btn::new("Keep it")
                            .text()
                            .on_press(move |()| removing.set(false)),
                    )
            } else {
                button_row().child(
                    Btn::new("Remove from this device…")
                        .text()
                        .on_press(move |()| removing.set(true)),
                )
            })
    }

    fn render_key(&self) -> DiffKey {
        DiffKey::from(&format!("about/{}/{}", self.0.id, self.0.version))
    }
}

/// Who syncs it: its leaders and admins, and the members they name, who join with the invites
/// they make.
#[derive(PartialEq)]
struct Members(LedgerView);

impl Component for Members {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let ledger = &self.0;
        let mut invite = use_state(|| None::<String>);
        let mut problem = use_state(|| None::<String>);
        let make = {
            let (model, id) = (model.clone(), ledger.id.clone());
            move |()| {
                let mut made = None;
                let failed = model.attempt(|a| a.invite(&id).map(|code| made = Some(code)));
                invite.set(made);
                problem.set(failed);
            }
        };
        card(&p)
            .child(title("Members"))
            .child(small(
                "Only they sync the ledger. A device becomes a member with an invite, used once, \
                 which its app, alm or server joins with while this device is running.",
                p.text_muted,
            ))
            .children(ledger.members.iter().map(|member| {
                MemberRow {
                    ledger: ledger.id.clone(),
                    leads: ledger.leads,
                    admin: ledger.role == "admin",
                    member: member.clone(),
                }
                .into_element()
            }))
            .maybe(ledger.leads || ledger.role == "admin", |el| {
                el.child(divider(&p))
                    .maybe_child(invite.read().clone().map(|invite| code(invite, p.text)))
                    .child(button_row().child(Btn::new("Make an invite").on_press(make)))
            })
            .maybe_child(failure(&p, problem.read().clone()))
    }
}

/// A member, and what a leader can do with it: rename it, give it a role, take it out; and an
/// admin, take it out if it's neither a leader nor an admin.
#[derive(PartialEq)]
struct MemberRow {
    ledger: String,
    leads: bool,
    admin: bool,
    member: MemberView,
}

impl Component for MemberRow {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let member = &self.member;
        let mut renaming = use_state(|| false);
        let name = use_state(|| member.name.clone());
        let mut problem = use_state(|| None::<String>);
        let (id, key) = (self.ledger.clone(), member.key.clone());
        let act = |f: fn(&crate::admin::Admin, &str, &str) -> Result<(), String>| {
            let (model, id, key) = (model.clone(), id.clone(), key.clone());
            move |()| problem.set(model.attempt(|a| f(a, &id, &key)))
        };
        let rename = {
            let (model, id, key) = (model.clone(), id.clone(), key.clone());
            move |()| {
                let failed = model.attempt(|a| a.rename_member(&id, &key, &name.peek()));
                if failed.is_none() {
                    renaming.set(false);
                }
                problem.set(failed);
            }
        };
        let called = match member.name.as_str() {
            "" => member.short.clone(),
            name => name.to_string(),
        };
        let synced = match &member.synced {
            Some(when) => format!("synced {when}"),
            None => "never synced with this device".into(),
        };
        let marks: Vec<&str> = [
            (member.role == "leader", "a leader"),
            (member.role == "admin", "an admin"),
            (member.me, "this device"),
            (!member.me && member.connected, "connected"),
            (!member.me, synced.as_str()),
        ]
        .into_iter()
        .filter_map(|(on, mark)| on.then_some(mark))
        .collect();
        rect()
            .width(Size::fill())
            .spacing(4.)
            .child(
                button_row()
                    .child(label().font_weight(FontWeight::SEMI_BOLD).text(called))
                    .maybe(!marks.is_empty(), |row| {
                        row.child(small(marks.join(", "), p.text_muted))
                    }),
            )
            .child(code(member.key.clone(), p.text_muted))
            .maybe(renaming(), |el| {
                el.child(Field::new(name).label("What to call it".to_string()))
                    .child(
                        button_row().child(Btn::new("Save").on_press(rename)).child(
                            Btn::new("Cancel")
                                .text()
                                .on_press(move |()| renaming.set(false)),
                        ),
                    )
            })
            .maybe(self.leads && !renaming(), |el| {
                el.child(
                    button_row()
                        .child(
                            Btn::new("Rename")
                                .text()
                                .on_press(move |()| renaming.set(true)),
                        )
                        .maybe(member.role != "leader", |row| {
                            row.child(
                                Btn::new("Make a leader")
                                    .text()
                                    .on_press(act(|a, id, key| a.set_role(id, key, "leader"))),
                            )
                        })
                        .maybe(member.role != "admin", |row| {
                            row.child(
                                Btn::new("Make an admin")
                                    .text()
                                    .on_press(act(|a, id, key| a.set_role(id, key, "admin"))),
                            )
                        })
                        .maybe(member.role != "member", |row| {
                            row.child(
                                Btn::new("Make a member")
                                    .text()
                                    .on_press(act(|a, id, key| a.set_role(id, key, "member"))),
                            )
                        })
                        .child(
                            Btn::new("Take out")
                                .text()
                                .on_press(act(|a, id, key| a.remove_member(id, key))),
                        ),
                )
            })
            .maybe(self.admin && member.role == "member" && !renaming(), |el| {
                el.child(
                    button_row().child(
                        Btn::new("Take out")
                            .text()
                            .on_press(act(|a, id, key| a.remove_member(id, key))),
                    ),
                )
            })
            .maybe_child(failure(&p, problem.read().clone()))
    }

    fn render_key(&self) -> DiffKey {
        DiffKey::from(&self.member.key)
    }
}

/// The CEL expression that says who may write what.
#[derive(PartialEq)]
struct Rule(LedgerView);

impl Component for Rule {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let ledger = &self.0;
        let rule = use_state(|| ledger.rule.clone());
        let mut outcome = use_state(|| None::<Result<String, String>>);
        let save = {
            let (model, id) = (model.clone(), ledger.id.clone());
            move |()| {
                let result = model.admin.set_rule(&id, &rule.peek());
                model.refresh();
                outcome.set(Some(result.map(|rejected| match rejected {
                    0 => "Saved.".to_string(),
                    n => format!("Saved, but {n} of the entries aren't in effect under it."),
                })));
            }
        };
        card(&p)
            .child(title("Who may write what"))
            .child(small(
                "A CEL expression every version of every entry is checked with: `entry` (its \
                 kind, values, when), `previous`, `author` (key, name, member, leader, role) and \
                 `creator`. `true` lets anyone who has the ledger write.",
                p.text_muted,
            ))
            .child(
                rect()
                    .font_family(MONO)
                    .child(Field::new(rule).multiline(true).enabled(ledger.leads)),
            )
            .maybe(ledger.leads && *rule.read() != ledger.rule, |el| {
                el.child(button_row().child(Btn::new("Save").on_press(save)))
            })
            .map(outcome.read().clone(), |el, outcome| {
                el.child(match outcome {
                    Ok(done) => small(done, p.text_muted),
                    Err(err) => small(err, p.error),
                })
            })
    }

    fn render_key(&self) -> DiffKey {
        DiffKey::from(&format!("rule/{}/{}", self.0.id, self.0.version))
    }
}

/// The models the ledger lends its members' apps for one thing, the first the one they use.
#[derive(PartialEq)]
struct Lent(LedgerView, Lending);

impl Component for Lent {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut problem = use_state(|| None::<String>);
        let (ledger, what) = (&self.0, self.1);
        let accounts = model
            .read()
            .as_ref()
            .map(|s| s.ai.accounts.clone())
            .unwrap_or_default();
        let (heading, about, lent) = match what {
            Lending::Inference => (
                "Inference",
                "The members' apps ask these models: to put what's said into the ledger's \
                 views, and about the ledger. They use the first, unless a member picks \
                 another.",
                &ledger.inference,
            ),
            Lending::Speech => (
                "Speech",
                "The members' apps turn what's said into text with the first of these; \
                 without one, dictation is typed.",
                &ledger.speech,
            ),
        };
        let lend = {
            let (model, id) = (model.clone(), ledger.id.clone());
            EventHandler::new(move |(account, picked): (String, String)| {
                problem.set(model.attempt(|a| a.lend(&id, what, &account, &picked)));
            })
        };
        card(&p)
            .child(title(heading))
            .child(small(about, p.text_muted))
            .children(lent.iter().enumerate().map(|(i, lent)| {
                let (first, out) = (model.clone(), model.clone());
                let (id, id2) = (ledger.id.clone(), ledger.id.clone());
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .cross_align(Alignment::center())
                    .spacing(8.)
                    .child(
                        label()
                            .width(Size::flex(1.))
                            .color(p.text)
                            .text(if i == 0 {
                                format!("{} (the first)", lent.label)
                            } else {
                                lent.label.clone()
                            }),
                    )
                    .maybe(ledger.leads && i > 0, |el| {
                        el.child(Btn::new("Make it the first").text().on_press(move |()| {
                            problem.set(first.attempt(|a| a.lend_first(&id, what, i)))
                        }))
                    })
                    .maybe(ledger.leads, |el| {
                        el.child(Btn::new("Stop lending").text().on_press(move |()| {
                            problem.set(out.attempt(|a| a.stop_lending(&id2, what, i)))
                        }))
                    })
                    .into_element()
            }))
            .maybe(ledger.leads, |el| {
                el.child(ModelPick {
                    key: format!("{}/{what:?}/{}", ledger.id, ledger.version),
                    account: String::new(),
                    model: String::new(),
                    accounts,
                    label: "Lend another model",
                    action: "Lend it",
                    optional: false,
                    on_pick: lend,
                })
            })
            .child(small(
                "Their keys go to every member, and stay in the configs that had them: revoke a \
                 key with its provider for members not to have it.",
                p.text_muted,
            ))
            .maybe_child(failure(&p, problem.read().clone()))
    }
}

/// Whether the state module halted, and running the entries through it again.
#[derive(PartialEq)]
struct State(LedgerView);

impl Component for State {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let ledger = &self.0;
        let busy = ledger.replaying == Publishing::Busy;
        let replay = |all: bool| {
            let (model, id) = (model.clone(), ledger.id.clone());
            move |()| {
                let model = model.clone();
                let replaying = model.admin.replay(&id, all);
                spawn(async move {
                    replaying.await;
                    model.refresh();
                });
            }
        };
        let said = match ledger.replaying.clone() {
            Publishing::Idle => None,
            Publishing::Busy => Some(note("Running the entries…", p.text_muted)),
            Publishing::Done(Ok(done)) => Some(note(done, p.text_muted)),
            Publishing::Done(Err(err)) => Some(note(err, p.error)),
        };
        card(&p)
            .child(title("Its state"))
            .child(match &ledger.halted {
                Some(halted) => note(
                    format!(
                        "The state module halted {halted}. The state stays as it was before \
                         that entry, until it's edited or deleted, or a fixed state module is \
                         published."
                    ),
                    p.error,
                ),
                None => note("The state module took every entry.", p.text_muted),
            })
            .child(
                button_row()
                    .maybe(ledger.halted.is_some(), |row| {
                        row.child(
                            Btn::new("Apply what isn't applied")
                                .outline()
                                .enabled(!busy)
                                .on_press(replay(false)),
                        )
                    })
                    .child(
                        Btn::new("Rebuild it from every entry")
                            .outline()
                            .enabled(!busy)
                            .on_press(replay(true)),
                    ),
            )
            .maybe_child(said)
    }
}

/// Every config it had, the latest first: who made it, when, and what it changed.
#[derive(PartialEq)]
struct History(LedgerView);

impl Component for History {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let mut all = use_state(|| false);
        let history = &self.0.history;
        let shown = if all() { history.len() } else { history.len().min(5) };
        card(&p)
            .child(title("History"))
            .children(history[..shown].iter().map(|config| {
                rect()
                    .width(Size::fill())
                    .spacing(2.)
                    .child(
                        button_row()
                            .child(
                                label()
                                    .font_weight(FontWeight::SEMI_BOLD)
                                    .text(format!("v{}", config.version)),
                            )
                            .child(small(
                                format!("by {}, {}", config.by, config.made),
                                p.text_muted,
                            )),
                    )
                    .child(small(
                        match config.changes.as_slice() {
                            [] => "changed nothing it shows".to_string(),
                            changes => changes.join("; "),
                        },
                        p.text,
                    ))
                    .into_element()
            }))
            .maybe(history.len() > shown, |el| {
                el.child(button_row().child(
                    Btn::new(format!("All {}", history.len()))
                        .text()
                        .on_press(move |()| all.set(true)),
                ))
            })
    }
}
