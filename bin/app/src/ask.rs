//! Asking a model about the selected ledger, as the server's `ask` view did: it reads the ledger,
//! answers in a chat and draws on a canvas above it, which can ask it again with its buttons.
//! The model is the one of those the ledger's leader lends for inference that this device uses.

use freya::prelude::*;
use almanac_app_core::Speaker;

use crate::{ledger_view::AskCanvas, model::use_model, theme::use_palette, widgets::*};

#[derive(PartialEq)]
pub struct AskScreen;

impl Component for AskScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut said = use_state(String::new);
        let mut problem = use_state(|| None::<String>);
        let snapshot = model.read();
        let Some(snapshot) = snapshot.as_ref() else {
            return rect();
        };
        if snapshot.view.ledger.is_none() {
            return rect().child(text("There's no ledger."));
        }
        let ask = &snapshot.ask;
        if !ask.model && ask.chat.is_empty() {
            return rect().width(Size::fill()).child(small(
                "Asking needs a model, and this ledger's leader lends none: they lend models \
                 for inference in the admin app.",
                p.text_muted,
            ));
        }
        let send = {
            let model = model.clone();
            move || {
                let failed = model.ask(&said.peek());
                if failed.is_none() {
                    said.set(String::new());
                }
                problem.set(failed);
            }
        };
        let (mut on_submit, mut on_press) = (send.clone(), send);
        let can_send = !ask.busy && !said.read().trim().is_empty();
        let (new, stop) = (model.clone(), model.clone());

        rect()
            .width(Size::fill())
            .spacing(16.)
            .maybe(ask.drawn, |el| {
                el.child(AskCanvas {
                    revision: ask.revision,
                })
            })
            .maybe(!ask.chat.is_empty(), |el| {
                el.child(card(&p).children(ask.chat.iter().map(|said| {
                    let (who, color) = match said.by {
                        Speaker::User => ("You", p.text_muted),
                        Speaker::Model => ("Model", p.accent),
                        Speaker::Failure => ("Failed", p.error),
                    };
                    rect()
                        .width(Size::fill())
                        .spacing(2.)
                        .child(small(who, color))
                        .child(
                            SelectableText::new()
                                .span(said.text.clone())
                                .width(Size::fill())
                                .color(if said.by == Speaker::Failure {
                                    p.error
                                } else {
                                    p.text
                                }),
                        )
                        .into_element()
                })))
            })
            .maybe(ask.busy, |el| {
                el.child(small("The model is on it…", p.text_muted))
            })
            .child(
                Field::new(said)
                    .placeholder(if ask.chat.is_empty() {
                        "Ask about the ledger: \"How much did we spend each month?\"".to_string()
                    } else {
                        "Ask something else, or about its answer".to_string()
                    })
                    .on_submit(move |_| {
                        if can_send {
                            on_submit()
                        }
                    }),
            )
            .maybe_child(failure(&p, problem.read().clone()))
            .child(
                button_row()
                    .child(
                        Btn::new("Ask")
                            .enabled(can_send)
                            .on_press(move |()| on_press()),
                    )
                    .maybe(ask.busy, |row| {
                        row.child(
                            Btn::new("Stop")
                                .outline()
                                .on_press(move |()| stop.stop_ask()),
                        )
                    })
                    .maybe(!ask.chat.is_empty(), |row| {
                        row.child(
                            Btn::new("New conversation")
                                .outline()
                                .enabled(!ask.busy)
                                .on_press(move |()| new.new_ask()),
                        )
                    }),
            )
    }
}
