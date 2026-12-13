//! What a ledger's config says besides its programs: its name, its members and leader, the rule
//! that says who may write what, and the models its members take dictation with. Only the leader
//! changes them; a member offered to lead takes over here.

use freya::prelude::*;
use rigatonn_app::{theme::use_palette, widgets::*};

use crate::{
    admin::{LedgerView, MemberView},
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
            .child(Members(ledger.clone()))
            .child(Rule(ledger.clone()))
            .child(Dictation(ledger))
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
        let take_over = {
            let (model, id) = (model.clone(), id.clone());
            move |()| problem.set(model.attempt(|a| a.take_over(&id)))
        };
        let remove = {
            let (model, id) = (model.clone(), id.clone());
            move |()| problem.set(model.attempt(|a| a.remove(&id)))
        };
        card(&p)
            .child(title(ledger.name.clone()))
            .child(small(
                if ledger.leads {
                    "This device leads it.".to_string()
                } else {
                    format!("Led by {}.", ledger.leader)
                },
                p.text_muted,
            ))
            .maybe(ledger.offered_to_me, |el| {
                el.child(
                    button_row()
                        .child(small(
                            format!("{} offers this device to lead it.", ledger.leader),
                            p.text,
                        ))
                        .child(Btn::new("Take over").on_press(take_over)),
                )
            })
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

/// Who syncs it: the leader, and the members it names, which it adds by their keys.
#[derive(PartialEq)]
struct Members(LedgerView);

impl Component for Members {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let ledger = &self.0;
        let mut key = use_state(String::new);
        let mut name = use_state(String::new);
        let mut problem = use_state(|| None::<String>);
        let add = {
            let (model, id) = (model.clone(), ledger.id.clone());
            move |()| {
                let failed = model.attempt(|a| a.add_member(&id, &key.peek(), &name.peek()));
                if failed.is_none() {
                    key.set(String::new());
                    name.set(String::new());
                }
                problem.set(failed);
            }
        };
        card(&p)
            .child(title("Members"))
            .child(small(
                "Only they sync the ledger. A peer is added by its key, which its app shows \
                 in its peers, or its ticket, or from the peers connected.",
                p.text_muted,
            ))
            .children(ledger.members.iter().map(|member| {
                MemberRow {
                    ledger: ledger.id.clone(),
                    leads: ledger.leads,
                    member: member.clone(),
                }
                .into_element()
            }))
            .maybe(ledger.leads && !ledger.newcomers.is_empty(), |el| {
                el.child(divider(&p))
                    .child(small("Connected, and not members:", p.text_muted))
                    .children(ledger.newcomers.iter().map(|newcomer| {
                        let (model, id) = (model.clone(), ledger.id.clone());
                        let (key, name) = (newcomer.key.clone(), newcomer.name.clone());
                        button_row()
                            .child(label().text(newcomer.name.clone()))
                            .child(code(newcomer.key[..12].to_string(), p.text_muted))
                            .child(Btn::new("Add").text().on_press(move |()| {
                                problem.set(model.attempt(|a| a.add_member(&id, &key, &name)))
                            }))
                            .into_element()
                    }))
            })
            .maybe(ledger.leads, |el| {
                el.child(divider(&p))
                    .child(Field::new(key).label("A new member's key or ticket".to_string()))
                    .child(Field::new(name).label("What to call it".to_string()))
                    .child(button_row().child(Btn::new("Add").on_press(add)))
            })
            .maybe_child(failure(&p, problem.read().clone()))
    }
}

/// A member, and what the leader can do with it: rename it, offer it to lead, take it out.
#[derive(PartialEq)]
struct MemberRow {
    ledger: String,
    leads: bool,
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
        let marks: Vec<&str> = [
            (member.leader, "leads it"),
            (member.offered, "offered to lead it"),
            (member.me, "this device"),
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
                        .maybe(!member.leader && !member.offered, |row| {
                            row.child(
                                Btn::new("Offer to lead")
                                    .text()
                                    .on_press(act(|a, id, key| a.offer_lead(id, Some(key)))),
                            )
                        })
                        .maybe(member.offered, |row| {
                            row.child(
                                Btn::new("Take the offer back")
                                    .text()
                                    .on_press(act(|a, id, _| a.offer_lead(id, None))),
                            )
                        })
                        .maybe(!member.leader, |row| {
                            row.child(
                                Btn::new("Take out")
                                    .text()
                                    .on_press(act(|a, id, key| a.remove_member(id, key))),
                            )
                        }),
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
                 kind, values, when), `previous`, `author` (key, name, member, leader) and \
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

/// The models the ledger's members take dictation with, which it lends them.
#[derive(PartialEq)]
struct Dictation(LedgerView);

impl Component for Dictation {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut problem = use_state(|| None::<String>);
        let ledger = &self.0;
        let accounts = model
            .read()
            .as_ref()
            .map(|s| s.ai.accounts.clone())
            .unwrap_or_default();
        let now = |lent: &Option<crate::admin::Lent>| {
            lent.as_ref()
                .map(|l| (l.account.clone(), l.model.clone()))
                .unwrap_or_default()
        };
        let (chat, speech) = (now(&ledger.dictation), now(&ledger.speech));
        let set =
            |which: &'static str| {
                let (model, id, chat, speech) = (
                    model.clone(),
                    ledger.id.clone(),
                    chat.clone(),
                    speech.clone(),
                );
                EventHandler::new(move |picked: (String, String)| {
                    let (chat, speech) = match which {
                        "chat" => (picked, speech.clone()),
                        _ => (chat.clone(), picked),
                    };
                    problem.set(model.attempt(|a| {
                        a.set_dictation(&id, (&chat.0, &chat.1), (&speech.0, &speech.1))
                    }));
                })
            };
        card(&p)
            .child(title("Dictation"))
            .child(small(
                "The members' apps put what's said into the ledger's views with a model it \
                 lends them, and turn speech into text with another, or with the system's \
                 when there's none. Their keys go to every member, and stay in the configs \
                 that had them: revoke a key with its provider for members not to have it.",
                p.text_muted,
            ))
            .map(ledger.dictation.as_ref(), |el, lent| {
                el.child(small(format!("Dictation: {}", lent.label), p.text))
            })
            .map(ledger.speech.as_ref(), |el, lent| {
                el.child(small(format!("Speech: {}", lent.label), p.text))
            })
            .maybe(ledger.leads, |el| {
                el.child(ModelPick {
                    key: format!("{}/dictation/{}", ledger.id, ledger.version),
                    account: chat.0.clone(),
                    model: chat.1.clone(),
                    accounts: accounts.clone(),
                    label: "The model that fills the views in",
                    optional: true,
                    on_pick: set("chat"),
                })
                .child(ModelPick {
                    key: format!("{}/speech/{}", ledger.id, ledger.version),
                    account: speech.0.clone(),
                    model: speech.1.clone(),
                    accounts,
                    label: "The model that turns speech into text",
                    optional: true,
                    on_pick: set("speech"),
                })
            })
            .maybe_child(failure(&p, problem.read().clone()))
    }
}
