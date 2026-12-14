//! The accounts with providers of models, and the model the agent works with. A ledger lends one
//! of them to its members for dictation (see [`crate::ledger`]), with [`ModelPick`] too.

use freya::prelude::*;
use rigatonn_app::{theme::use_palette, widgets::*};
use rigatonn_llm as llm;

use crate::{admin::AccountView, model::use_model};

/// Every account, a form to add one, and the model the agent works with.
#[derive(PartialEq)]
pub struct ModelsScreen;

impl Component for ModelsScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let ai = model.read().as_ref().map(|s| s.ai.clone());
        let mut adding = use_state(|| false);
        let Some(ai) = ai else {
            return rect();
        };
        let (account, chosen) = ai.agent.clone().unwrap_or_default();
        rect()
            .width(Size::fill())
            .spacing(12.)
            .child(heading("Accounts"))
            .children(
                ai.accounts
                    .iter()
                    .map(|a| AccountCard(a.clone()).into_element()),
            )
            .child(if adding() {
                AccountForm {
                    account: None,
                    on_done: EventHandler::new(move |()| adding.set(false)),
                }
                .into_element()
            } else {
                button_row()
                    .child(
                        Btn::new("Add an account")
                            .outline()
                            .on_press(move |()| adding.set(true)),
                    )
                    .into_element()
            })
            .child(
                card(&p)
                    .child(title("The agent"))
                    .child(small(
                        "The model that writes ledgers' programs with you.",
                        p.text_muted,
                    ))
                    .child(ModelPick {
                        key: "agent".into(),
                        account,
                        model: chosen,
                        accounts: ai.accounts.clone(),
                        label: "Model",
                        optional: false,
                        on_pick: EventHandler::new(move |(account, chosen): (String, String)| {
                            model.attempt(|a| a.choose_model(&account, &chosen));
                        }),
                    }),
            )
    }
}

/// An account: what it is, and what can be done with it.
#[derive(PartialEq)]
struct AccountCard(AccountView);

impl Component for AccountCard {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let account = &self.0;
        let mut editing = use_state(|| false);
        let mut listing = use_state(|| false);
        let mut outcome = use_state(|| None::<Result<String, String>>);
        if editing() {
            return rect().width(Size::fill()).child(AccountForm {
                account: Some(account.clone()),
                on_done: EventHandler::new(move |()| editing.set(false)),
            });
        }
        let list = {
            let (model, id) = (model.clone(), account.id.clone());
            move |()| {
                let model = model.clone();
                let listed = model.admin.list_models(id.clone());
                listing.set(true);
                spawn(async move {
                    outcome.set(Some(listed.await));
                    listing.set(false);
                    model.refresh();
                });
            }
        };
        let remove = {
            let (model, id) = (model.clone(), account.id.clone());
            move |()| {
                if let Some(err) = model.attempt(|a| a.remove_account(&id)) {
                    outcome.set(Some(Err(err)));
                }
            }
        };
        card(&p)
            .child(title(account.label.clone()))
            .child(small(
                format!("{} · {}", account.provider, account.base_url),
                p.text_muted,
            ))
            .child(small(
                if account.listed {
                    format!("{} models to pick from.", account.suggestions.len())
                } else {
                    "It didn't list its models: type the one to use.".to_string()
                },
                p.text_muted,
            ))
            .map(outcome.read().clone(), |el, outcome| {
                el.child(match outcome {
                    Ok(done) => small(done, p.text_muted),
                    Err(err) => small(err, p.error),
                })
            })
            .child(
                button_row()
                    .child(
                        Btn::new("Change")
                            .text()
                            .on_press(move |()| editing.set(true)),
                    )
                    .child(
                        Btn::new(if listing() {
                            "Asking…"
                        } else {
                            "List its models again"
                        })
                        .text()
                        .enabled(!listing())
                        .on_press(list),
                    )
                    .child(Btn::new("Remove").text().on_press(remove)),
            )
    }

    fn render_key(&self) -> DiffKey {
        DiffKey::from(&self.0.id)
    }
}

/// Adds an account, or changes one.
#[derive(PartialEq)]
struct AccountForm {
    account: Option<AccountView>,
    on_done: EventHandler<()>,
}

impl Component for AccountForm {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let had = self.account.clone();
        let mut preset = use_state(|| {
            had.as_ref()
                .map_or("anthropic".to_string(), |a| a.preset.clone())
        });
        let name = use_state(|| had.as_ref().map(|a| a.name.clone()).unwrap_or_default());
        let mut base_url =
            use_state(|| had.as_ref().map(|a| a.base_url.clone()).unwrap_or_default());
        let mut wire = use_state(|| {
            had.as_ref()
                .map_or("openai".to_string(), |a| a.wire.clone())
        });
        let key = use_state(String::new);
        let mut saving = use_state(|| false);
        let mut problem = use_state(|| None::<String>);

        let chosen = llm::preset(&preset.read()).unwrap_or(&llm::PRESETS[0]);
        let custom = chosen.id == "custom";
        let id = had.as_ref().map(|a| a.id.clone()).unwrap_or_default();
        let save = {
            let (model, on_done) = (model.clone(), self.on_done.clone());
            move |()| {
                let (model, on_done) = (model.clone(), on_done.clone());
                let saved = model.admin.save_account(
                    id.clone(),
                    name.peek().clone(),
                    preset.peek().clone(),
                    base_url.peek().clone(),
                    wire.peek().clone(),
                    key.peek().clone(),
                );
                saving.set(true);
                problem.set(None);
                spawn(async move {
                    let saved = saved.await;
                    saving.set(false);
                    model.refresh();
                    match saved {
                        Ok(_) => on_done.call(()),
                        Err(err) => problem.set(Some(err)),
                    }
                });
            }
        };
        let on_done = self.on_done.clone();
        card(&p)
            .child(title(if had.is_some() {
                "Change the account"
            } else {
                "Add an account"
            }))
            .child(
                Select::new()
                    .cursor(CursorIcon::Pointer)
                    .selected_item(chosen.name)
                    .children(llm::PRESETS.iter().map(|option| {
                        let id = option.id.to_string();
                        MenuItem::new()
                            .selected(option.id == chosen.id)
                            .on_press(move |_| preset.set(id.clone()))
                            .child(option.name)
                            .into_element()
                    })),
            )
            .child(small(chosen.hint, p.text_muted))
            .child(
                Field::new(name)
                    .label("What to call it".to_string())
                    .placeholder(Some(format!("{}, or work, personal…", chosen.name))),
            )
            .maybe(custom, |el| {
                el.child(Field::new(base_url).label("Its address".to_string()))
                    .child(
                        Select::new()
                            .cursor(CursorIcon::Pointer)
                            .selected_item("Known addresses")
                            .children(llm::COMPATIBLE.iter().map(|(label, url)| {
                                MenuItem::new()
                                    .on_press(move |_| base_url.set(url.to_string()))
                                    .child(format!("{label}: {url}"))
                                    .into_element()
                            })),
                    )
                    .child(button_row().children(["openai", "anthropic"].map(|w| {
                        let label = match w {
                            "openai" => "OpenAI's API",
                            _ => "Anthropic's API",
                        };
                        let button = Btn::new(label).on_press(move |()| wire.set(w.into()));
                        if *wire.read() == w {
                            button
                        } else {
                            button.outline()
                        }
                        .into_element()
                    })))
            })
            .child(
                Field::new(key)
                    .label("Key".to_string())
                    .placeholder(
                        had.as_ref()
                            .filter(|a| a.has_key)
                            .map(|_| "The one it has".to_string()),
                    )
                    .password(true),
            )
            .maybe_child(failure(&p, problem.read().clone()))
            .child(
                button_row()
                    .child(
                        Btn::new(if saving() { "Connecting…" } else { "Save" })
                            .enabled(!saving())
                            .on_press(save),
                    )
                    .child(
                        Btn::new("Cancel")
                            .text()
                            .on_press(move |()| on_done.call(())),
                    ),
            )
    }
}

/// A model of one of the accounts, picked or typed, which `on_pick` hears with the account's id
/// once it's used. With `optional`, it may be none (an empty account).
#[derive(PartialEq)]
pub struct ModelPick {
    /// tells picks apart, as what they pick for
    pub key: String,
    /// what it uses now: the account's id, empty if none, and the model
    pub account: String,
    pub model: String,
    pub accounts: Vec<AccountView>,
    pub label: &'static str,
    pub optional: bool,
    pub on_pick: EventHandler<(String, String)>,
}

/// What [`ModelPick`] offers for none.
const NONE: &str = "None";

impl Component for ModelPick {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let mut account = use_state(|| self.account.clone());
        let mut typed = use_state(|| self.model.clone());

        let picked = self.accounts.iter().find(|a| a.id == *account.read());
        let gone = !self.account.is_empty() && !self.accounts.iter().any(|a| a.id == self.account);
        let none = self.optional && account.read().is_empty();
        let unsaved = *account.read() != self.account || (!none && *typed.read() != self.model);
        let use_it = {
            let on_pick = self.on_pick.clone();
            move |()| {
                let model = if account.peek().is_empty() {
                    String::new()
                } else {
                    typed.peek().clone()
                };
                on_pick.call((account.peek().clone(), model))
            }
        };
        rect()
            .width(Size::fill())
            .spacing(6.)
            .child(small(self.label, p.text_muted))
            .maybe(gone, |el| {
                el.child(small(
                    "Its account is gone from here: pick another.".to_string(),
                    p.error,
                ))
            })
            .child(if self.accounts.is_empty() {
                small("Add an account first.", p.text_muted).into_element()
            } else {
                Select::new()
                    .cursor(CursorIcon::Pointer)
                    .selected_item(match picked {
                        Some(a) => a.label.clone(),
                        None if none => NONE.to_string(),
                        None => "Pick an account".to_string(),
                    })
                    .maybe(self.optional, |select| {
                        select.child(
                            MenuItem::new()
                                .selected(none)
                                .on_press(move |_| account.set(String::new()))
                                .child(NONE),
                        )
                    })
                    .children(self.accounts.iter().map(|a| {
                        let id = a.id.clone();
                        MenuItem::new()
                            .selected(a.id == *account.read())
                            .on_press(move |_| account.set(id.clone()))
                            .child(a.label.clone())
                            .into_element()
                    }))
                    .into_element()
            })
            .maybe(picked.is_some(), |el| {
                let suggestions = picked.map(|a| a.suggestions.clone()).unwrap_or_default();
                el.child(
                    Field::new(typed)
                        .label("Model".to_string())
                        .placeholder(Some("Its name, as the provider calls it".to_string())),
                )
                .maybe(!suggestions.is_empty(), |el| {
                    el.child(
                        Select::new()
                            .cursor(CursorIcon::Pointer)
                            .selected_item("Last used, then listed")
                            .children(suggestions.into_iter().map(|m| {
                                let picked = m.clone();
                                MenuItem::new()
                                    .selected(m == *typed.read())
                                    .on_press(move |_| typed.set(picked.clone()))
                                    .child(m)
                                    .into_element()
                            })),
                    )
                })
            })
            .maybe((picked.is_some() || none) && unsaved, |el| {
                el.child(button_row().child(Btn::new("Use it").on_press(use_it)))
            })
    }

    fn render_key(&self) -> DiffKey {
        DiffKey::from(&self.key)
    }
}
