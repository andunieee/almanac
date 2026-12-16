//! The peers: this device's key, the peers connected, and joining a ledger another leader leads
//! with an invite it made. It finds peers on the local network too.

use freya::prelude::*;
use rigatonn_app::{theme::use_palette, widgets::*};

use crate::model::use_model;

#[derive(PartialEq)]
pub struct PeersScreen;

impl Component for PeersScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut invite = use_state(String::new);
        let mut problem = use_state(|| None::<String>);
        let Some(peers) = model.read().as_ref().map(|s| s.peers.clone()) else {
            return rect();
        };
        let join = {
            let model = model.clone();
            move |()| {
                let failed = model.attempt(|a| a.join(&invite.peek()));
                if failed.is_none() {
                    invite.set(String::new());
                }
                problem.set(failed);
            }
        };
        rect()
            .width(Size::fill())
            .spacing(16.)
            .child(
                card(&p)
                    .child(title("This device"))
                    .child(small(
                        "Its key, which ledgers name it by as a member:",
                        p.text_muted,
                    ))
                    .child(code(peers.node_id.clone(), p.text)),
            )
            .child(
                card(&p)
                    .child(title("Peers"))
                    .child(small(
                        if peers.connected.is_empty() {
                            "None connected.".to_string()
                        } else {
                            format!("Connected: {}", peers.connected.join(", "))
                        },
                        p.text_muted,
                    ))
                    .child(
                        Field::new(invite)
                            .label("Join a ledger, with an invite its leader made".to_string()),
                    )
                    .child(button_row().child(Btn::new("Join").on_press(join)))
                    .maybe_child(failure(&p, problem.read().clone()))
                    .maybe(!peers.note.is_empty(), |el| {
                        el.child(small(peers.note.clone(), p.text_muted))
                    }),
            )
    }
}
