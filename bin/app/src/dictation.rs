//! Dictation: the user says (or types) what to put in, and a model puts it into the ledger's
//! UI, filling in its form for them to check, or adding it too. The model is the one picked for
//! dictation in the settings (see [`crate::ai`]), and what's said is turned into text by the one
//! picked for speech, or else by the system's speech recognition, if it has one.

use freya::prelude::*;
use rigatonn_app_core::DictateMode;

use crate::{model::use_model, platform, theme::use_palette, use_nav, widgets::*};

/// What dictation is doing.
#[derive(Clone, Copy, PartialEq)]
enum Busy {
    Idle,
    Listening,
    /// a model is turning what was recorded into text
    Hearing,
    Working,
}

/// Above the ledger's UI: what to say, and what the model made of it.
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
        // whether the use `id` has a model of an account there is
        let picked = |id: &str| {
            model.read().as_ref().is_some_and(|s| {
                s.ai.uses.iter().any(|u| {
                    u.id == id
                        && u.account
                            .as_ref()
                            .is_some_and(|a| s.ai.accounts.iter().any(|b| &b.id == a))
                })
            })
        };
        let configured = picked("dictation");
        // a model turns what's said into text, or else the system does, if it can
        let transcribes = picked("speech");
        let can_speak = transcribes || platform::can_listen();
        if !configured {
            return card(&p).child(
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
        let listen = {
            let model = model.clone();
            move |()| {
                if busy() == Busy::Listening {
                    if transcribes {
                        platform::stop_recording();
                    } else {
                        platform::stop_listening();
                    }
                    return;
                }
                busy.set(Busy::Listening);
                outcome.set(None);
                let model = model.clone();
                spawn(async move {
                    let heard = if transcribes {
                        match platform::record().await {
                            Ok((audio, file)) => {
                                busy.set(Busy::Hearing);
                                model.transcribe(audio, file).await
                            }
                            Err(err) => Err(err),
                        }
                    } else {
                        platform::listen().await
                    };
                    match heard {
                        Ok(heard) => said.set(heard),
                        Err(err) => outcome.set(Some(Err(err))),
                    }
                    busy.set(Busy::Idle);
                });
            }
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
                    .maybe(can_speak, |row| {
                        row.child(
                            Btn::new(if busy() == Busy::Listening {
                                "Stop"
                            } else {
                                "Speak"
                            })
                            .outline()
                            .enabled(matches!(busy(), Busy::Idle | Busy::Listening))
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
                    Busy::Hearing => Some("Turning it into text…"),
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
