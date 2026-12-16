//! The selected ledger's peers: its members, the leader whose invite brought it here, and those
//! tied to no ledger. Devices join ledgers with invites (typed, pasted or scanned), which only
//! leaders make. Each goes by what it calls itself, unless the ledger's leader named it
//! otherwise.

use freya::prelude::*;
use rigatonn_app_core::{NearbyView, PeerView, PeersView};

use crate::{model::use_model, platform, scan::Scanner, theme::use_palette, widgets::*};

#[derive(PartialEq)]
pub struct PeersScreen;

impl Component for PeersScreen {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut log_open = use_state(|| false);
        let mut vpn = use_state(|| false);
        use_hook(move || {
            spawn(async move { vpn.set(platform::vpn().await) });
        });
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
            .maybe(peers.can_invite, |el| el.child(Invite))
            .child(Join)
            .maybe(vpn(), |el| {
                el.child(small(
                    "A VPN carries this device's traffic, so peers on the local network can't \
                     find it, nor it them. Let Rigatonn bypass the VPN (e.g. exclude it in the \
                     VPN app) to find them; peers are still reached over the internet.",
                    p.text_muted,
                ))
            })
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
        let model = use_model();
        let mut renaming = use_state(|| false);
        let mut name = use_state(String::new);
        let mut problem = use_state(|| None::<String>);
        let peers = &self.0;
        let rename = if renaming() {
            button_row()
                .child(Btn::new("Save").text().on_press(move |()| {
                    let failed = model.rename(&name.peek());
                    renaming.set(failed.is_some());
                    problem.set(failed);
                }))
                .child(Btn::new("Cancel").text().on_press(move |()| {
                    renaming.set(false);
                    problem.set(None);
                }))
        } else {
            let current = peers.name.clone();
            button_row().child(Btn::new("Rename").text().on_press(move |()| {
                name.set(current.clone());
                renaming.set(true);
            }))
        };
        card(&p)
            .child(heading(if peers.name.is_empty() {
                "This device".to_string()
            } else {
                peers.name.clone()
            }))
            .maybe(renaming(), |el| {
                el.child(Field::new(name).label("Name".to_string()))
            })
            .maybe_child(failure(&p, problem.read().clone()))
            .child(rename)
            .child(code(peers.node_id.clone(), p.text))
    }
}

#[derive(PartialEq)]
struct Invite;

impl Component for Invite {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut invite = use_state(|| None::<rigatonn_app_core::InviteView>);
        let mut problem = use_state(|| None::<String>);
        let make = move |()| match model.invite() {
            Ok(made) => {
                invite.set(Some(made));
                problem.set(None);
            }
            Err(failed) => problem.set(Some(failed)),
        };
        let shown = invite.read().clone();
        card(&p)
            .child(heading("Invite a device"))
            .child(small(
                "The device that reads it becomes a member. Each invite is used once.",
                p.text_muted,
            ))
            .maybe_child(failure(&p, problem.read().clone()))
            .maybe(shown.is_some(), |el| {
                let shown = shown.clone().unwrap();
                let copied = shown.code.clone();
                el.child(code(shown.code.clone(), p.text))
                    .maybe_child(qr_view(&shown.qr, 240.))
                    .child(
                        button_row().child(
                            Btn::new("Copy")
                                .outline()
                                .on_press(move |()| platform::copy(copied.clone())),
                        ),
                    )
            })
            .child(
                button_row().child(
                    Btn::new(if shown.is_some() {
                        "New invite"
                    } else {
                        "Make an invite"
                    })
                    .on_press(make),
                ),
            )
    }
}

#[derive(PartialEq)]
struct Join;

impl Component for Join {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let model = use_model();
        let mut address = use_state(String::new);
        let mut scanning = use_state(|| false);
        let mut problem = use_state(|| None::<String>);
        let add = {
            let model = model.clone();
            move |()| {
                let failed = model.join(&address.peek());
                if failed.is_none() {
                    address.set(String::new());
                }
                problem.set(failed);
            }
        };
        let scanned = move |code: String| {
            scanning.set(false);
            let failed = model.join(code.trim());
            if failed.is_some() {
                address.set(code.trim().to_string());
            }
            problem.set(failed);
        };

        card(&p)
            .child(heading("Join a ledger"))
            .maybe(scanning(), |el| el.child(Scanner::new(scanned)))
            .maybe(!scanning(), |el| {
                el.child(Field::new(address).label("Invite".to_string()))
            })
            .maybe_child(failure(&p, problem.read().clone()))
            .child(if scanning() {
                button_row().child(
                    Btn::new("Stop scanning")
                        .outline()
                        .on_press(move |()| scanning.set(false)),
                )
            } else {
                button_row().child(Btn::new("Join").on_press(add)).maybe(
                    platform::can_scan(),
                    |el| {
                        el.child(Btn::new("Scan code").outline().on_press(move |()| {
                            problem.set(None);
                            scanning.set(true);
                        }))
                    },
                )
            })
    }
}

#[derive(PartialEq)]
struct Nearby(NearbyView);

impl Component for Nearby {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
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
        card(&p)
            .child(title(if nearby.name.is_empty() {
                nearby.short.clone()
            } else {
                nearby.name.clone()
            }))
            .child(small(
                format!("On the {}", nearby.around.join(" and ")),
                p.text_muted,
            ))
            .child(small(has, p.text_muted))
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
        let mut name = use_state(|| peer.name.clone());
        let mut problem = use_state(|| None::<String>);
        let id = peer.id.clone();

        let actions = {
            let model = model.clone();
            // only the leader of a ledger it's a member of names it, for every member
            let rename = peer.nameable.then(|| {
                let (model, id) = (model.clone(), id.clone());
                let current = peer.name.clone();
                if renaming() {
                    Btn::new("Save").text().on_press(move |()| {
                        let failed = model.name_peer(&id, &name.peek());
                        renaming.set(failed.is_some());
                        problem.set(failed);
                    })
                } else {
                    Btn::new("Rename").text().on_press(move |()| {
                        name.set(current.clone());
                        renaming.set(true);
                    })
                }
            });
            let (block_model, block_id, blocked) = (model.clone(), id.clone(), peer.blocked);
            let forget_id = id.clone();
            button_row()
                .maybe_child(rename)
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
            .child(title(if peer.name.is_empty() {
                peer.short.clone()
            } else {
                peer.name.clone()
            }))
            .maybe(
                !peer.calls_itself.is_empty() && peer.calls_itself != peer.name,
                |el| {
                    el.child(small(
                        format!("Calls itself {}", peer.calls_itself),
                        p.text_muted,
                    ))
                },
            )
            .child(small(status(peer), p.text_muted))
            .maybe(!peer.shared.is_empty(), |el| {
                el.child(small(
                    format!("Member of {}", peer.shared.join(", ")),
                    p.text_muted,
                ))
            })
            .maybe(peer.shared.is_empty() && peer.offers.is_empty(), |el| {
                el.child(small("Not a member of this ledger", p.text_muted))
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
                let (model, id, ledger) = (model.clone(), id.clone(), offer.id.clone());
                button_row()
                    .child(label().font_size(12.).color(p.text_muted).text(format!(
                        "Shares {} ({} KiB) with this device",
                        offer.name,
                        offer.size / 1024
                    )))
                    .child(
                        Btn::new("Get it")
                            .text()
                            .on_press(move |()| problem.set(model.fetch_ledger(&id, &ledger))),
                    )
                    .into_element()
            }))
            .maybe_child(failure(&p, problem.read().clone()))
            .maybe(renaming(), |el| {
                el.child(Field::new(name).label("Name, for every member".to_string()))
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
