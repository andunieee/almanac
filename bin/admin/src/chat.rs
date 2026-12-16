//! The conversation with the agent about a ledger's programs: what's said, what the agent says
//! and does (it edits the files as it goes, for the editor to show), saying more, and which
//! model it works with.

use freya::prelude::*;
use rigatonn_app::{theme::use_palette, widgets::*};

use crate::{
    admin::{AiView, LedgerView, LineKind},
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
        let ai = model
            .read()
            .as_ref()
            .map(|s| s.ai.clone())
            .unwrap_or_default();
        let has_model = ai.agent.is_some();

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
        let stop = {
            let (model, id) = (model.clone(), ledger.id.clone());
            move |()| problem.set(model.attempt(|a| a.stop_chat(&id)))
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
                LineKind::Agent => said_by_agent(line.text.clone()).into(),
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
                            "Pick the model it works with below."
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
                    .child(AgentPick {
                        ai,
                        enabled: !chat.busy,
                    })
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
                            .maybe(chat.busy, |row| {
                                row.child(Btn::new("Stop").text().on_press(stop))
                            })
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

/// What the agent says, in the markdown it writes.
fn said_by_agent(said: String) -> MarkdownViewer {
    MarkdownViewer::new(said)
        .width(Size::fill())
        .code_editor_font_family(MONO)
        .heading_h1(18.)
        .heading_h2(16.)
        .heading_h3(15.)
        .heading_h4(14.)
        .heading_h5(14.)
        .heading_h6(14.)
        .paragraph_size(14.)
        .code_font_size(13.)
        .table_font_size(13.)
}

/// The account and model the agent works with: a model is used once it's picked, or typed for an
/// account that doesn't list its models.
#[derive(PartialEq)]
struct AgentPick {
    ai: AiView,
    enabled: bool,
}

impl Component for AgentPick {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let (using, chosen) = self.ai.agent.clone().unwrap_or_default();
        let mut account = use_state(|| using.clone());
        let typed = use_state(|| chosen.clone());
        let mut problem = use_state(|| None::<String>);
        if self.ai.accounts.is_empty() {
            return rect().child(small(
                "Add an account in Models to pick the model the agent works with.",
                p.text_muted,
            ));
        }
        let picked = self.ai.accounts.iter().find(|a| a.id == *account.read());
        let choose = EventHandler::new(move |chosen: String| {
            let account = account.peek().clone();
            problem.set(model.attempt(|a| a.choose_model(&account, &chosen)));
        });
        let models: Element = match picked {
            None => small("Pick an account", p.text_muted).into(),
            Some(a) if a.suggestions.is_empty() => {
                let choose = choose.clone();
                rect()
                    .width(Size::fill())
                    .spacing(6.)
                    .child(
                        Field::new(typed)
                            .placeholder(Some("Its model, as the provider calls it".to_string()))
                            .enabled(self.enabled),
                    )
                    .maybe(a.id != using || *typed.read() != chosen, |el| {
                        el.child(
                            button_row().child(
                                Btn::new("Use it")
                                    .enabled(self.enabled)
                                    .on_press(move |()| choose.call(typed.peek().clone())),
                            ),
                        )
                    })
                    .into()
            }
            Some(a) => Select::new()
                .cursor(CursorIcon::Pointer)
                .selected_item(if a.id == using {
                    chosen.clone()
                } else {
                    "Pick a model".to_string()
                })
                .children(a.suggestions.iter().map(|m| {
                    let (choose, picked) = (choose.clone(), m.clone());
                    MenuItem::new()
                        .selected(a.id == using && *m == chosen)
                        .on_press(move |_| choose.call(picked.clone()))
                        .child(m.clone())
                        .into_element()
                }))
                .into(),
        };
        rect()
            .width(Size::fill())
            .spacing(6.)
            .child(
                button_row()
                    .child(
                        Select::new()
                            .cursor(CursorIcon::Pointer)
                            .selected_item(
                                picked.map_or("Pick an account".to_string(), |a| a.label.clone()),
                            )
                            .children(self.ai.accounts.iter().map(|a| {
                                let id = a.id.clone();
                                MenuItem::new()
                                    .selected(a.id == *account.read())
                                    .on_press(move |_| account.set(id.clone()))
                                    .child(a.label.clone())
                                    .into_element()
                            })),
                    )
                    .child(models),
            )
            .maybe_child(failure(&p, problem.read().clone()))
    }
}
