//! The conversation with the model about a ledger's programs: what's said, what the model says
//! and does (it edits the files as it goes, for the editor to show), and saying more.

use freya::prelude::*;
use rigatonn_app::{theme::use_palette, widgets::*};

use crate::{
    admin::{LedgerView, LineKind},
    model::use_model,
};

#[derive(PartialEq)]
pub struct Chat(pub LedgerView);

impl Component for Chat {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut said = use_state(String::new);
        let mut problem = use_state(|| None::<String>);
        let ledger = &self.0;
        let chat = &ledger.chat;
        let has_model = model.read().as_ref().is_some_and(|s| s.ai.agent.is_some());

        let send = {
            let (model, id) = (model.clone(), ledger.id.clone());
            move |()| match model.attempt(|a| a.ask(&id, &said.peek())) {
                None => {
                    said.set(String::new());
                    problem.set(None);
                }
                failed => problem.set(failed),
            }
        };
        let forget = {
            let (model, id) = (model.clone(), ledger.id.clone());
            move |()| problem.set(model.attempt(|a| a.forget_chat(&id)))
        };
        let lines = chat.lines.iter().map(|line| {
            let el: Element = match line.kind {
                LineKind::User => tinted_card(p.accent, p.on_accent)
                    .child(text(line.text.clone()))
                    .into(),
                LineKind::Model => text(line.text.clone()).into(),
                LineKind::Step => small(line.text.clone(), p.text_muted).into(),
                LineKind::Error => small(line.text.clone(), p.error).into(),
            };
            el
        });

        rect()
            .expanded()
            .content(Content::flex())
            .child(
                rect()
                    .width(Size::fill())
                    .padding((10., 12.))
                    .child(title("Agent"))
                    .child(small(
                        if has_model {
                            "It reads and edits the ledger's files, and compiles them; you \
                             publish them."
                        } else {
                            "Pick a model for it in Models first."
                        },
                        p.text_muted,
                    )),
            )
            .child(
                ScrollView::new()
                    .width(Size::fill())
                    .height(Size::flex(1.))
                    .child(
                        rect()
                            .width(Size::fill())
                            .padding(12.)
                            .spacing(10.)
                            .children(lines)
                            .maybe(chat.busy, |el| {
                                el.child(small("It's working…", p.text_muted))
                            }),
                    ),
            )
            .child(
                rect()
                    .width(Size::fill())
                    .padding(12.)
                    .spacing(6.)
                    .child(
                        Field::new(said)
                            .placeholder(Some(
                                "Keep the expenses of a shared flat, by month and by who paid…"
                                    .to_string(),
                            ))
                            .multiline(true)
                            .enabled(!chat.busy && ledger.leads),
                    )
                    .maybe_child(failure(&p, problem.read().clone()))
                    .child(
                        button_row()
                            .child(
                                Btn::new("Send")
                                    .enabled(!chat.busy && has_model && ledger.leads)
                                    .on_press(send),
                            )
                            .maybe(!chat.lines.is_empty(), |row| {
                                row.child(
                                    Btn::new("Start over")
                                        .text()
                                        .enabled(!chat.busy)
                                        .on_press(forget),
                                )
                            }),
                    ),
            )
    }
}
