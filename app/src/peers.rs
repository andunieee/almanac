//! Who this device syncs with. Peers sync the ledgers both are members of, and offer the ones
//! they share with this device that it doesn't have yet. They're added by ticket (typed, pasted
//! or scanned) or picked from those found around, which advertise the ledgers they have.

use app_core::{NearbyView, PeerView, PeersView};
use freya::prelude::*;

use crate::{model::use_model, platform, theme::use_palette, widgets::*};

#[derive(PartialEq)]
pub struct PeersScreen;

impl Component for PeersScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut log_open = use_state(|| false);
        let Some(peers) = model.read().as_ref().map(|s| s.peers.clone()) else {
            return rect();
        };
        let sync = {
            let model = model.clone();
            move |()| {
                model.sync_now();
            }
        };

        rect()
            .width(Size::fill())
            .spacing(12.)
            .child(ThisDevice(peers.clone()))
            .child(AddPeer)
            .maybe(!peers.nearby.is_empty(), |el| {
                el.child(heading("Around")).children(
                    peers
                        .nearby
                        .iter()
                        .map(|n| Nearby(n.clone()).into_element()),
                )
            })
            .child(heading("Peers"))
            .maybe(peers.known.is_empty(), |el| {
                el.child(small("None yet.", p.text_muted))
            })
            .children(
                peers
                    .known
                    .iter()
                    .map(|peer| Peer(peer.clone()).into_element()),
            )
            .maybe(!peers.known.is_empty(), |el| {
                el.child(button_row().child(Btn::new("Sync now").outline().on_press(sync)))
            })
            .maybe(!peers.log.is_empty(), |el| {
                el.child(
                    button_row().child(
                        Btn::new(format!(
                            "{} What happened",
                            if log_open() { "▾" } else { "▸" }
                        ))
                        .text()
                        .on_press(move |()| log_open.toggle()),
                    ),
                )
                .maybe(log_open(), |el| {
                    el.children(
                        peers
                            .log
                            .iter()
                            .map(|line| small(line.clone(), p.text_muted).into_element()),
                    )
                })
            })
    }
}

#[derive(PartialEq)]
struct ThisDevice(PeersView);

impl Component for ThisDevice {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let mut show_code = use_state(|| false);
        let peers = &self.0;
        let ticket = peers.ticket.clone();
        card(&p)
            .child(heading("This device"))
            .child(small(
                format!(
                    "Other devices add this one by its ticket.{}",
                    if peers.bluetooth {
                        " Nearby ones also reach it over Bluetooth."
                    } else {
                        ""
                    }
                ),
                p.text_muted,
            ))
            .child(code(peers.node_id.clone(), p.text))
            .child(
                button_row()
                    .child(
                        Btn::new("Copy ticket")
                            .outline()
                            .on_press(move |()| platform::copy(ticket.clone())),
                    )
                    .child(
                        Btn::new(if show_code() {
                            "Hide code"
                        } else {
                            "Show code"
                        })
                        .outline()
                        .on_press(move |()| show_code.toggle()),
                    ),
            )
            .maybe_child(show_code().then(|| qr_view(&peers.qr, 240.)).flatten())
    }
}

#[derive(PartialEq)]
struct AddPeer;

impl Component for AddPeer {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut address = use_state(String::new);
        let mut name = use_state(String::new);
        let mut problem = use_state(|| None::<String>);
        let add = {
            let model = model.clone();
            move |()| {
                let failed = model.add_peer(&address.peek(), &name.peek());
                if failed.is_none() {
                    address.set(String::new());
                    name.set(String::new());
                }
                problem.set(failed);
            }
        };
        // a scanned code is added right away
        let scan = move |()| {
            let model = model.clone();
            spawn(async move {
                match platform::scan_code().await {
                    Ok(code) => {
                        let failed = model.add_peer(code.trim(), &name.peek());
                        if failed.is_some() {
                            address.set(code.trim().to_string());
                        } else {
                            name.set(String::new());
                        }
                        problem.set(failed);
                    }
                    Err(err) if err == "cancelled" => {}
                    Err(err) => problem.set(Some(format!("Couldn't scan: {err}"))),
                }
            });
        };

        card(&p)
            .child(heading("Add a peer"))
            .child(Field::new(address).label("Ticket or node id".to_string()))
            .child(Field::new(name).label("Name (optional)".to_string()))
            .maybe_child(failure(&p, problem.read().clone()))
            .child(
                button_row()
                    .child(Btn::new("Add").on_press(add))
                    .maybe(platform::can_scan(), |el| {
                        el.child(Btn::new("Scan code").outline().on_press(scan))
                    }),
            )
    }
}

#[derive(PartialEq)]
struct Nearby(NearbyView);

impl Component for Nearby {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut problem = use_state(|| None::<String>);
        let nearby = &self.0;
        let has = if !nearby.shared.is_empty() {
            format!(
                "Has {}{}",
                nearby.shared.join(", "),
                if nearby.others > 0 {
                    format!(" and {} more", nearby.others)
                } else {
                    String::new()
                }
            )
        } else if nearby.others > 0 {
            format!("Has {} ledgers this device doesn't", nearby.others)
        } else {
            "Has no ledgers".into()
        };
        let id = nearby.id.clone();
        card(&p)
            .child(title(nearby.short.clone()))
            .child(small(
                format!("On the {}", nearby.around.join(" and ")),
                p.text_muted,
            ))
            .child(small(has, p.text_muted))
            .maybe_child(failure(&p, problem.read().clone()))
            .child(
                button_row().child(
                    Btn::new("Add")
                        .text()
                        .on_press(move |()| problem.set(model.add_peer(&id, ""))),
                ),
            )
    }

    fn render_key(&self) -> DiffKey {
        DiffKey::from(&self.0.id)
    }
}

#[derive(PartialEq)]
struct Peer(PeerView);

impl Component for Peer {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let peer = &self.0;
        let mut renaming = use_state(|| false);
        let mut name = use_state(|| peer.label.clone());
        let mut problem = use_state(|| None::<String>);
        let id = peer.id.clone();

        let actions = {
            let model = model.clone();
            let rename = {
                let (model, id) = (model.clone(), id.clone());
                let label = peer.label.clone();
                if renaming() {
                    Btn::new("Save").text().on_press(move |()| {
                        let failed = model.rename_peer(&id, &name.peek());
                        renaming.set(failed.is_some());
                        problem.set(failed);
                    })
                } else {
                    Btn::new("Rename").text().on_press(move |()| {
                        name.set(label.clone());
                        renaming.set(true);
                    })
                }
            };
            let (keep_model, keep_id, keep_label) = (model.clone(), id.clone(), peer.label.clone());
            let (block_model, block_id, blocked) = (model.clone(), id.clone(), peer.blocked);
            let forget_id = id.clone();
            button_row()
                .child(rename)
                .maybe(!peer.kept && !peer.blocked, |el| {
                    el.child(Btn::new("Keep connected").text().on_press(move |()| {
                        problem.set(keep_model.add_peer(&keep_id, &keep_label))
                    }))
                })
                .child(
                    Btn::new(if peer.blocked { "Unblock" } else { "Block" })
                        .text()
                        .on_press(move |()| {
                            problem.set(block_model.block_peer(&block_id, !blocked))
                        }),
                )
                .child(
                    Btn::new("Forget")
                        .text()
                        .on_press(move |()| problem.set(model.forget_peer(&forget_id))),
                )
        };

        card(&p)
            .child(title(if peer.label.is_empty() {
                peer.short.clone()
            } else {
                peer.label.clone()
            }))
            .child(small(status(peer), p.text_muted))
            .maybe(!peer.shared.is_empty(), |el| {
                el.child(small(
                    format!("Syncs {}", peer.shared.join(", ")),
                    p.text_muted,
                ))
            })
            .maybe(!peer.last_sync.is_empty(), |el| {
                el.child(small(
                    format!("Last synced {}", peer.last_sync),
                    p.text_muted,
                ))
            })
            .maybe(!peer.problem.is_empty() && !peer.connected, |el| {
                el.child(small(
                    format!("Unreachable: {}", peer.problem),
                    p.text_muted,
                ))
            })
            .children(peer.offers.iter().map(|offer| {
                let (model, id, program) = (model.clone(), id.clone(), offer.id.clone());
                button_row()
                    .child(label().font_size(12.).color(p.text_muted).text(format!(
                        "Shares {} ({} KiB) with this device",
                        offer.name,
                        offer.size / 1024
                    )))
                    .child(
                        Btn::new("Get it")
                            .text()
                            .on_press(move |()| problem.set(model.fetch_program(&id, &program))),
                    )
                    .into_element()
            }))
            .maybe_child(failure(&p, problem.read().clone()))
            .maybe(renaming(), |el| {
                el.child(Field::new(name).label("Name".to_string()))
            })
            .child(actions)
    }

    fn render_key(&self) -> DiffKey {
        DiffKey::from(&self.0.id)
    }
}

fn status(peer: &PeerView) -> String {
    let mut parts = vec![if peer.blocked {
        "Blocked".to_string()
    } else if peer.connected && !peer.via.is_empty() {
        format!("Connected ({})", peer.via)
    } else if peer.connected {
        "Connected".into()
    } else if peer.kept {
        "Not connected".into()
    } else {
        "Connected to this device before".into()
    }];
    if !peer.around.is_empty() {
        parts.push(format!("on the {}", peer.around.join(" and ")));
    }
    parts.push(peer.short.clone());
    parts.join(" · ")
}
