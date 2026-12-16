//! Who this device syncs with. Peers sync the ledgers both are members of, and offer the ones
//! they share with this device that it doesn't have yet. They're added by ticket (typed, pasted
//! or scanned) or picked from those found around, which advertise the ledgers they have; the
//! members of the ledgers here are peers too. Each goes by what it calls itself, unless the
//! leader of a ledger it's a member of named it otherwise.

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
            .child(AddPeer)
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
        let mut show_code = use_state(|| false);
        let mut renaming = use_state(|| false);
        let mut name = use_state(String::new);
        let mut problem = use_state(|| None::<String>);
        let peers = &self.0;
        let ticket = peers.ticket.clone();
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
        let mut scanning = use_state(|| false);
        let mut problem = use_state(|| None::<String>);
        let add = {
            let model = model.clone();
            move |()| {
                let failed = model.add_peer(&address.peek());
                if failed.is_none() {
                    address.set(String::new());
                }
                problem.set(failed);
            }
        };
        // a scanned code is added right away
        let scanned = move |code: String| {
            scanning.set(false);
            let failed = model.add_peer(code.trim());
            if failed.is_some() {
                address.set(code.trim().to_string());
            }
            problem.set(failed);
        };

        card(&p)
            .child(heading("Add a peer"))
            .maybe(scanning(), |el| el.child(Scanner::new(scanned)))
            .maybe(!scanning(), |el| {
                el.child(Field::new(address).label("Ticket or node id".to_string()))
            })
            .maybe_child(failure(&p, problem.read().clone()))
            .child(if scanning() {
                button_row().child(
                    Btn::new("Stop scanning")
                        .outline()
                        .on_press(move |()| scanning.set(false)),
                )
            } else {
                button_row().child(Btn::new("Add").on_press(add)).maybe(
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
            .maybe_child(failure(&p, problem.read().clone()))
            .child(
                button_row().child(
                    Btn::new("Add")
                        .text()
                        .on_press(move |()| problem.set(model.add_peer(&id))),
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
            // being connected syncs nothing: they sync the ledgers both are members of
            let add = (!peer.blocked)
                .then(|| peer.addable.clone())
                .unwrap_or_default();
            // adding one that connected on its own accepts it: once both added each other, either
            // can make the other a member of a ledger it leads
            let accept = (!peer.added && !peer.blocked).then(|| {
                let (model, id) = (model.clone(), id.clone());
                Btn::new("Add")
                    .text()
                    .on_press(move |()| problem.set(model.add_peer(&id)))
            });
            let (block_model, block_id, blocked) = (model.clone(), id.clone(), peer.blocked);
            let forget_id = id.clone();
            button_row()
                .maybe_child(accept)
                .children(add.into_iter().map(|ledger| {
                    let (model, id) = (model.clone(), id.clone());
                    Btn::new(format!("Add to {}", ledger.name))
                        .text()
                        .on_press(move |()| problem.set(model.add_member(&ledger.id, &id, "")))
                        .into_element()
                }))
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
            .maybe_child(added(peer).map(|text| small(text, p.text_muted)))
            .maybe(!peer.shared.is_empty(), |el| {
                el.child(small(
                    format!("Member of {}", peer.shared.join(", ")),
                    p.text_muted,
                ))
            })
            .maybe(peer.shared.is_empty() && peer.offers.is_empty(), |el| {
                el.child(small("Shares no ledger with this device", p.text_muted))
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

/// Who added whom, while they haven't both: only then do they share ledgers.
fn added(peer: &PeerView) -> Option<&'static str> {
    match (peer.added, peer.added_you) {
        _ if peer.blocked => None,
        (true, true) => None,
        (true, false) => Some("Hasn't added this device yet"),
        (false, true) => Some("Added this device: add it back to share ledgers"),
        (false, false) => Some("Neither added the other"),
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
