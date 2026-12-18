//! The peers: this device's key, the peers connected, those added by their tickets, and joining
//! a ledger another leader leads with an invite it made. It finds peers on the local network
//! too, and the members of its ledgers by their keys.

use freya::prelude::*;
use almanac_app::{theme::use_palette, widgets::*};

use crate::model::use_model;

#[derive(PartialEq)]
pub struct PeersScreen;

impl Component for PeersScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut invite = use_state(String::new);
        let mut ticket = use_state(String::new);
        let mut problem = use_state(|| None::<String>);
        let mut adding = use_state(|| None::<String>);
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
        let add = {
            let model = model.clone();
            move |()| {
                let failed = model.attempt(|a| a.add_peer(&ticket.peek()));
                if failed.is_none() {
                    ticket.set(String::new());
                }
                adding.set(failed);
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
                        el.child(note(peers.note.clone(), p.text_muted))
                    }),
            )
            .child(
                card(&p)
                    .child(title("Added by their tickets"))
                    .child(small(
                        "Peers that aren't found by their keys alone, nor on this network: \
                         `alm sync` writes its ticket to .almanac/ticket.",
                        p.text_muted,
                    ))
                    .children(peers.added.iter().map(|(key, connected)| {
                        let (model, key) = (model.clone(), key.clone());
                        rect()
                            .horizontal()
                            .width(Size::fill())
                            .cross_align(Alignment::center())
                            .spacing(8.)
                            .child(code(key.clone(), p.text).width(Size::flex(1.)))
                            .child(small(
                                if *connected { "connected" } else { "not connected" },
                                p.text_muted,
                            ))
                            .child(Btn::new("Remove").text().on_press(move |()| {
                                adding.set(model.attempt(|a| a.remove_peer(&key)))
                            }))
                            .into_element()
                    }))
                    .child(Field::new(ticket).label("A peer's ticket".to_string()))
                    .child(button_row().child(Btn::new("Add").on_press(add)))
                    .maybe_child(failure(&p, adding.read().clone())),
            )
    }
}
