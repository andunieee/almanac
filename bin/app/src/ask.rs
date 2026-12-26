//! Asking a model about the selected ledger, as the server's `ask` view did: it reads the ledger,
//! answers in a chat and draws on a canvas above it, which can ask it again with its buttons.
//! The model is the one of those the ledger's leader lends for inference that this device uses.

use freya::prelude::*;
use almanac_app_core::Speaker;

use almanac_i18n::t;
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
            return rect().child(text(t!("no-ledger")));
        }
        let ask = &snapshot.ask;
        if !ask.model && ask.chat.is_empty() {
            return rect().width(Size::fill()).child(small(
                t!("ask-no-model"),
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
                        Speaker::User => (t!("ask-you"), p.text_muted),
                        Speaker::Model => (t!("ask-model"), p.accent),
                        Speaker::Failure => (t!("ask-failed"), p.error),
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
                el.child(small(t!("model-working"), p.text_muted))
            })
            .child(
                Field::new(said)
                    .placeholder(if ask.chat.is_empty() {
                        t!("ask-first")
                    } else {
                        t!("ask-more")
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
                        Btn::new(t!("ask"))
                            .enabled(can_send)
                            .on_press(move |()| on_press()),
                    )
                    .maybe(ask.busy, |row| {
                        row.child(
                            Btn::new(t!("stop"))
                                .outline()
                                .on_press(move |()| stop.stop_ask()),
                        )
                    })
                    .maybe(!ask.chat.is_empty(), |row| {
                        row.child(
                            Btn::new(t!("ask-new"))
                                .outline()
                                .enabled(!ask.busy)
                                .on_press(move |()| new.new_ask()),
                        )
                    }),
            )
    }
}
