//! Joining a ledger with an invite its leader made: scanned, pasted or typed. It's what the app
//! shows while it has no ledger, and it's in the settings after. Or
//! opened from its link.

use freya::prelude::*;

use crate::{model::use_model, platform, scan::Scanner, theme::use_palette, use_nav, widgets::*};

#[derive(PartialEq)]
pub struct JoinScreen;

impl Component for JoinScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let nav = use_nav();
        let mut invite = use_state(String::new);
        let mut scanning = use_state(platform::can_scan);
        let mut problem = use_state(|| None::<String>);
        let join = {
            let model = model.clone();
            move |code: String| {
                let failed = model.join(code.trim());
                match failed {
                    None => nav.show_view(),
                    Some(_) => invite.set(code.trim().to_string()),
                }
                problem.set(failed);
            }
        };
        let scanned = {
            let mut join = join.clone();
            move |code: String| {
                scanning.set(false);
                join(code);
            }
        };
        let typed = {
            let mut join = join.clone();
            move |()| {
                let code = invite.peek().clone();
                join(code)
            }
        };
        let paste = move |()| {
            let mut join = join.clone();
            spawn(async move {
                match platform::paste().await {
                    Some(code) if !code.trim().is_empty() => {
                        invite.set(code.trim().to_string());
                        join(code);
                    }
                    _ => problem.set(Some("There's nothing to paste.".into())),
                }
            });
        };

        let (status, me) = model
            .read()
            .as_ref()
            .map(|s| (s.view.status.clone(), s.peers.node_id.clone()))
            .unwrap_or_default();
        rect()
            .width(Size::fill())
            .spacing(12.)
            .child(small(
                "A ledger's leaders and admins make invites to it, each used once. Scan one, or \
                 paste it, and this device becomes a member and gets the ledger.",
                p.text_muted,
            ))
            .child(small("This device's id:", p.text_muted))
            .child(code(me, p.text))
            .maybe(scanning(), |el| el.child(Scanner::new(scanned)))
            .maybe(!scanning(), |el| {
                el.child(Field::new(invite).label("Invite".to_string()))
            })
            .maybe_child(failure(&p, problem.read().clone()))
            .maybe(!status.is_empty(), |el| {
                el.child(note(status.clone(), p.text_muted))
            })
            .child(if scanning() {
                button_row().child(
                    Btn::new("Paste or type it instead")
                        .outline()
                        .on_press(move |()| scanning.set(false)),
                )
            } else {
                button_row()
                    .child(Btn::new("Join").on_press(typed))
                    .child(Btn::new("Paste").outline().on_press(paste))
                    .maybe(platform::can_scan(), |el| {
                        el.child(Btn::new("Scan code").outline().on_press(move |()| {
                            problem.set(None);
                            scanning.set(true);
                        }))
                    })
            })
    }
}

/// Asks before joining with the invite whose link was opened: any page can open one.
#[derive(PartialEq)]
pub struct OpenedInvite;

impl Component for OpenedInvite {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let nav = use_nav();
        let mut opened = platform::use_opened();
        let mut problem = use_state(|| None::<String>);
        let join = move |()| {
            let link = opened.peek().clone().unwrap_or_default();
            match model.join(link.trim()) {
                None => {
                    opened.set(None);
                    nav.show_view();
                }
                failed => problem.set(failed),
            }
        };
        rect()
            .width(Size::fill())
            .spacing(12.)
            .child(text("You opened an invite to a ledger."))
            .child(small(
                "Join it if you know who made the invite. This device becomes a member, and gets \
                 the ledger, its entries and its views.",
                p.text_muted,
            ))
            .maybe_child(failure(&p, problem.read().clone()))
            .child(
                button_row()
                    .child(Btn::new("Join").on_press(join))
                    .child(
                        Btn::new("Not now")
                            .outline()
                            .on_press(move |()| opened.set(None)),
                    ),
            )
    }
}
