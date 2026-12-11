//! Dictation: the user says (or types) what to put in, and a model puts it into the program's
//! UI, filling in its form for them to check, or adding it too. The model is the user's, from a
//! provider they set up in the settings.

use freya::prelude::*;
use rigatonn_app_core::{DictateMode, llm};

use crate::{model::use_model, platform, theme::use_palette, use_nav, widgets::*};

/// What dictation is doing.
#[derive(Clone, Copy, PartialEq)]
enum Busy {
    Idle,
    Listening,
    Working,
}

/// Above the program's UI: what to say, and what the model made of it.
#[derive(PartialEq)]
pub struct DictationBar;

impl Component for DictationBar {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let nav = use_nav();
        let mut said = use_state(String::new);
        let mut busy = use_state(|| Busy::Idle);
        // what the model said it did, or what went wrong
        let mut outcome = use_state(|| None::<Result<String, String>>);
        let configured = model.read().as_ref().is_some_and(|s| s.assistant.is_some());
        if !configured {
            return card(&p)
                .child(small(
                    "Say or type what to enter, and a model fills it in: set one up in the \
                     settings first.",
                    p.text_muted,
                ))
                .child(
                    button_row().child(
                        Btn::new("Set up dictation")
                            .text()
                            .on_press(move |()| nav.open_settings()),
                    ),
                );
        }

        let run = {
            let model = model.clone();
            move |mode: DictateMode| {
                let model = model.clone();
                busy.set(Busy::Working);
                outcome.set(None);
                spawn(async move {
                    let result = model.dictate(&said.peek(), mode).await;
                    if result.is_ok() {
                        said.set(String::new());
                    }
                    outcome.set(Some(result));
                    busy.set(Busy::Idle);
                });
            }
        };
        let listen = move |()| {
            if busy() == Busy::Listening {
                platform::stop_listening();
                return;
            }
            busy.set(Busy::Listening);
            outcome.set(None);
            spawn(async move {
                match platform::listen().await {
                    Ok(heard) => said.set(heard),
                    Err(err) => outcome.set(Some(Err(err))),
                }
                busy.set(Busy::Idle);
            });
        };
        let idle = busy() == Busy::Idle;
        let has_text = !said.read().trim().is_empty();
        let (mut fill, mut add) = (run.clone(), run);

        card(&p)
            .child(
                Field::new(said)
                    .placeholder(
                        "Say or type what to enter: \"12.50 for lunch, paid by Ana\"".to_string(),
                    )
                    .enabled(idle),
            )
            .child(
                button_row()
                    .maybe(platform::can_listen(), |row| {
                        row.child(
                            Btn::new(if busy() == Busy::Listening {
                                "Stop"
                            } else {
                                "Speak"
                            })
                            .outline()
                            .enabled(busy() != Busy::Working)
                            .on_press(listen),
                        )
                    })
                    .child(
                        Btn::new("Fill in")
                            .outline()
                            .enabled(idle && has_text)
                            .on_press(move |()| fill(DictateMode::Fill)),
                    )
                    .child(
                        Btn::new("Add it")
                            .enabled(idle && has_text)
                            .on_press(move |()| add(DictateMode::Add)),
                    ),
            )
            .map(
                match busy() {
                    Busy::Listening => Some("Listening…"),
                    Busy::Working => Some("The model is on it…"),
                    Busy::Idle => None,
                },
                |el, doing| el.child(small(doing, p.text_muted)),
            )
            .map(outcome.read().clone(), |el, outcome| {
                el.child(match outcome {
                    Ok(done) => small(done, p.text_muted),
                    Err(err) => small(err, p.error),
                })
            })
    }
}

/// The settings for dictation: the provider of the model, and which of its models.
#[derive(PartialEq)]
pub struct AssistantSettings;

impl Component for AssistantSettings {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let assistant = model.read().as_ref().and_then(|s| s.assistant.clone());
        let mut editing = use_state(|| false);
        let mut preset = use_state(|| {
            assistant
                .as_ref()
                .map_or("anthropic".to_string(), |a| a.provider.clone())
        });
        let base_url = use_state(|| {
            assistant
                .as_ref()
                .map(|a| a.base_url.clone())
                .unwrap_or_default()
        });
        let mut wire = use_state(|| {
            assistant
                .as_ref()
                .map_or("openai".to_string(), |a| a.wire.clone())
        });
        let mut key = use_state(String::new);
        let mut connecting = use_state(|| false);
        let mut problem = use_state(|| None::<String>);

        if let Some(assistant) = assistant.as_ref().filter(|_| !editing()) {
            let pick = |m: String| {
                let model = model.clone();
                move |_| {
                    problem.set(model.set_assistant_model(&m));
                }
            };
            let forget = {
                let model = model.clone();
                move |()| problem.set(model.forget_assistant())
            };
            return card(&p)
                .child(title(assistant.name.clone()))
                .child(small(
                    "What's dictated goes to this model, with the program's UI as it shows.",
                    p.text_muted,
                ))
                .child(
                    Select::new()
                        .selected_item(assistant.model.clone())
                        .children(assistant.models.iter().map(|m| {
                            MenuItem::new()
                                .selected(*m == assistant.model)
                                .on_press(pick(m.clone()))
                                .child(m.clone())
                                .into_element()
                        })),
                )
                .maybe_child(failure(&p, problem.read().clone()))
                .child(
                    button_row()
                        .child(
                            Btn::new("Change")
                                .text()
                                .on_press(move |()| editing.set(true)),
                        )
                        .child(Btn::new("Remove").text().on_press(forget)),
                );
        }

        let chosen = llm::preset(&preset.read()).unwrap_or(&llm::PRESETS[0]);
        let custom = chosen.id == "custom";
        let connect = {
            let model = model.clone();
            move |()| {
                let model = model.clone();
                connecting.set(true);
                problem.set(None);
                spawn(async move {
                    let failed = model
                        .connect_assistant(
                            &preset.peek(),
                            &base_url.peek(),
                            &wire.peek(),
                            &key.peek(),
                        )
                        .await;
                    if failed.is_none() {
                        key.set(String::new());
                        editing.set(false);
                    }
                    problem.set(failed);
                    connecting.set(false);
                });
            }
        };
        card(&p)
            .child(small(
                "Dictation puts what's said into the program's UI with a model, from a provider of \
                 your choice: what's said and the UI showing go to it.",
                p.text_muted,
            ))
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
            .maybe(custom, |el| {
                el.child(Field::new(base_url).label("Its address".to_string()))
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
                        assistant
                            .as_ref()
                            .filter(|a| a.has_key)
                            .map(|_| "The one it has".to_string()),
                    )
                    .password(true),
            )
            .child(small(chosen.hint, p.text_muted))
            .maybe_child(failure(&p, problem.read().clone()))
            .child(
                button_row()
                    .child(
                        Btn::new(if connecting() {
                            "Connecting…"
                        } else {
                            "Connect"
                        })
                        .enabled(!connecting())
                        .on_press(connect),
                    )
                    .maybe(assistant.is_some(), |row| {
                        row.child(
                            Btn::new("Cancel")
                                .text()
                                .on_press(move |()| editing.set(false)),
                        )
                    }),
            )
    }
}
