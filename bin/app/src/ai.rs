//! The settings for models: the device's accounts with providers of them, those the leaders of its
//! ledgers share with it, and the models dictation takes. Those writing modules are picked where
//! they write (see `crate::write`).

use freya::prelude::*;
use rigatonn_app_core::{AccountView, UseView, llm};

use crate::{model::use_model, platform, theme::use_palette, widgets::*};

/// Every account, a form to add one, and the models dictation takes.
#[derive(PartialEq)]
pub struct AiSettings;

impl Component for AiSettings {
    fn render(&self) -> impl IntoElement {
        let model = use_model();
        let ai = model.read().as_ref().map(|s| s.ai.clone());
        let mut adding = use_state(|| false);
        let Some(ai) = ai else {
            return rect();
        };
        let p = use_palette();
        let used = |id: &str| ai.uses.iter().find(|u| u.id == id).cloned();
        let (Some(speech), Some(dictation)) = (used("speech"), used("dictation")) else {
            return rect();
        };
        rect()
            .width(Size::fill())
            .spacing(12.)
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
                    .child(title("Dictation"))
                    .child(ModelPick {
                        used: speech,
                        accounts: ai.accounts.clone(),
                        label: "Speech to text",
                        system: platform::can_listen(),
                    })
                    .child(ModelPick {
                        used: dictation,
                        accounts: ai.accounts.clone(),
                        label: "Model",
                        system: false,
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
        let own = account.shared_by.is_empty();
        if editing() {
            return rect().width(Size::fill()).child(AccountForm {
                account: Some(account.clone()),
                on_done: EventHandler::new(move |()| editing.set(false)),
            });
        }
        let list = {
            let (model, id) = (model.clone(), account.id.clone());
            move |()| {
                let (model, id) = (model.clone(), id.clone());
                listing.set(true);
                spawn(async move {
                    outcome.set(Some(model.list_models(&id).await));
                    listing.set(false);
                });
            }
        };
        let remove = {
            let (model, id) = (model.clone(), account.id.clone());
            move |()| {
                if let Some(err) = model.remove_account(&id) {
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
                if own {
                    "This device's own.".to_string()
                } else {
                    format!("Shared by the leader of {}.", account.shared_by.join(", "))
                },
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
                    .maybe(own, |row| {
                        row.child(
                            Btn::new("Change")
                                .text()
                                .on_press(move |()| editing.set(true)),
                        )
                    })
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
                    .maybe(own, |row| {
                        row.child(Btn::new("Remove").text().on_press(remove))
                    }),
            )
    }

    fn render_key(&self) -> DiffKey {
        DiffKey::from(&self.0.id)
    }
}

/// Adds an account, or changes one of the device's own.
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
                let (model, on_done, id) = (model.clone(), on_done.clone(), id.clone());
                saving.set(true);
                problem.set(None);
                spawn(async move {
                    let saved = model
                        .save_account(
                            &id,
                            &name.peek(),
                            &preset.peek(),
                            &base_url.peek(),
                            &wire.peek(),
                            &key.peek(),
                        )
                        .await;
                    saving.set(false);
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
            .child(
                Field::new(name)
                    .label("What to call it".to_string())
                    .placeholder(Some(format!("{}, or work, personal…", chosen.name))),
            )
            .maybe(custom, |el| {
                el.child(Field::new(base_url).label("Its address".to_string()))
                    .child(Select::new().selected_item("Known addresses").children(
                        llm::COMPATIBLE.iter().map(|(label, url)| {
                            MenuItem::new()
                                .on_press(move |_| base_url.set(url.to_string()))
                                .child(format!("{label}: {url}"))
                                .into_element()
                        }),
                    ))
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

/// The model a use takes: an account's, picked or typed.
#[derive(PartialEq)]
pub struct ModelPick {
    pub used: UseView,
    pub accounts: Vec<AccountView>,
    pub label: &'static str,
    /// it may take the system's instead, which is what it takes when it has no model
    pub system: bool,
}

/// What [`ModelPick`] offers when the system's is picked.
const SYSTEM: &str = "The system's";

impl Component for ModelPick {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let used = &self.used;
        let mut account = use_state(|| used.account.clone().unwrap_or_default());
        let mut typed = use_state(|| used.model.clone());
        let mut problem = use_state(|| None::<String>);

        let picked = self.accounts.iter().find(|a| a.id == *account.read());
        let gone = used.account.is_some()
            && !self
                .accounts
                .iter()
                .any(|a| Some(&a.id) == used.account.as_ref());
        let save = {
            let (model, what) = (model.clone(), used.id.clone());
            move |()| problem.set(model.pick_model(&what, &account.peek(), &typed.peek()))
        };
        let system = self.system && account.read().is_empty();
        let unsaved = *account.read() != used.account.clone().unwrap_or_default()
            || (!system && *typed.read() != used.model);
        rect()
            .width(Size::fill())
            .spacing(6.)
            .child(small(self.label, p.text_muted))
            .maybe(gone, |el| {
                el.child(small(
                    "Its account is gone: pick another.".to_string(),
                    p.error,
                ))
            })
            .child(if self.accounts.is_empty() && !self.system {
                small("Add an account first.", p.text_muted).into_element()
            } else {
                Select::new()
                    .selected_item(match picked {
                        Some(a) => a.label.clone(),
                        None if system => SYSTEM.to_string(),
                        None => "Pick an account".to_string(),
                    })
                    .maybe(self.system, |select| {
                        select.child(
                            MenuItem::new()
                                .selected(system)
                                .on_press(move |_| account.set(String::new()))
                                .child(SYSTEM),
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
            .maybe_child(failure(&p, problem.read().clone()))
            .maybe((picked.is_some() || system) && unsaved, |el| {
                el.child(button_row().child(Btn::new("Use it").on_press(save)))
            })
    }

    fn render_key(&self) -> DiffKey {
        DiffKey::from(&self.used.id)
    }
}
