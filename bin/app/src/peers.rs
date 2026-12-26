//! The selected ledger's peers: its members, the leader whose invite brought it here, and those
//! tied to no ledger; its leader invites devices to it here. Each goes by what it calls itself,
//! unless the ledger's leader named it otherwise.

use freya::prelude::*;
use almanac_app_core::{NearbyView, PeerView, PeersView};

use almanac_i18n::t;
use crate::{model::use_model, platform, theme::use_palette, widgets::*};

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
            .maybe(vpn(), |el| {
                el.child(small(
                    t!("vpn"),
                    p.text_muted,
                ))
            })
            .maybe(!peers.nearby.is_empty(), |el| {
                el.child(heading(t!("around"))).children(
                    peers
                        .nearby
                        .iter()
                        .map(|n| Nearby(n.clone()).into_element()),
                )
            })
            .child(heading(t!("peers")))
            .maybe(peers.known.is_empty(), |el| {
                el.child(small(t!("none-yet"), p.text_muted))
            })
            .children(
                peers
                    .known
                    .iter()
                    .map(|peer| Peer(peer.clone()).into_element()),
            )
            .maybe(!peers.known.is_empty(), |el| {
                el.child(button_row().child(Btn::new(t!("sync-now")).outline().on_press(sync)))
            })
            .maybe(!peers.log.is_empty(), |el| {
                el.child(
                    button_row().child(
                        Btn::new(format!(
                            "{} {}",
                            if log_open() { "▾" } else { "▸" },
                            t!("what-happened")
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
                .child(Btn::new(t!("save")).text().on_press(move |()| {
                    let failed = model.rename(&name.peek());
                    renaming.set(failed.is_some());
                    problem.set(failed);
                }))
                .child(Btn::new(t!("cancel")).text().on_press(move |()| {
                    renaming.set(false);
                    problem.set(None);
                }))
        } else {
            let current = peers.name.clone();
            button_row().child(Btn::new(t!("rename")).text().on_press(move |()| {
                name.set(current.clone());
                renaming.set(true);
            }))
        };
        card(&p)
            .child(heading(if peers.name.is_empty() {
                t!("this-device-title")
            } else {
                peers.name.clone()
            }))
            .maybe(renaming(), |el| {
                el.child(Field::new(name).label(t!("name")))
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
        let mut invite = use_state(|| None::<almanac_app_core::InviteView>);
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
            .child(heading(t!("invite-device")))
            .child(small(
                t!("invite-device-help"),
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
                            Btn::new(t!("copy"))
                                .outline()
                                .on_press(move |()| platform::copy(copied.clone())),
                        ),
                    )
            })
            .child(
                button_row().child(
                    Btn::new(if shown.is_some() {
                        t!("new-invite")
                    } else {
                        t!("make-invite")
                    })
                    .on_press(make),
                ),
            )
    }
}

#[derive(PartialEq)]
struct Nearby(NearbyView);

impl Component for Nearby {
    fn render(&self) -> impl IntoElement {
        let p = use_palette();
        let nearby = &self.0;
        let has = match (nearby.shared.join(", "), nearby.others) {
            (shared, 0) if shared.is_empty() => t!("has-none"),
            (shared, others) if shared.is_empty() => t!("has-others", others = others),
            (shared, 0) => t!("has", ledgers = shared),
            (shared, others) => t!("has-and-more", ledgers = shared, others = others),
        };
        card(&p)
            .child(title(if nearby.name.is_empty() {
                nearby.short.clone()
            } else {
                nearby.name.clone()
            }))
            .child(small(
                around(&nearby.around),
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
                    Btn::new(t!("save")).text().on_press(move |()| {
                        let failed = model.name_peer(&id, &name.peek());
                        renaming.set(failed.is_some());
                        problem.set(failed);
                    })
                } else {
                    Btn::new(t!("rename")).text().on_press(move |()| {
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
                    Btn::new(if peer.blocked {
                    t!("unblock")
                } else {
                    t!("block")
                })
                        .text()
                        .on_press(move |()| {
                            problem.set(block_model.block_peer(&block_id, !blocked))
                        }),
                )
                .child(
                    Btn::new(t!("forget"))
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
                        t!("calls-itself", name = peer.calls_itself.as_str()),
                        p.text_muted,
                    ))
                },
            )
            .child(small(status(peer), p.text_muted))
            .maybe(!peer.shared.is_empty(), |el| {
                el.child(small(
                    t!("member-of", ledgers = peer.shared.join(", ")),
                    p.text_muted,
                ))
            })
            .maybe(peer.shared.is_empty() && peer.offers.is_empty(), |el| {
                el.child(small(t!("not-member"), p.text_muted))
            })
            .maybe(!peer.last_sync.is_empty(), |el| {
                el.child(small(
                    t!("last-synced", when = peer.last_sync.as_str()),
                    p.text_muted,
                ))
            })
            .maybe(!peer.problem.is_empty() && !peer.connected, |el| {
                el.child(small(
                    t!("unreachable", why = peer.problem.as_str()),
                    p.text_muted,
                ))
            })
            .children(peer.offers.iter().map(|offer| {
                let (model, id, ledger) = (model.clone(), id.clone(), offer.id.clone());
                button_row()
                    .child(label().font_size(12.).color(p.text_muted).text(t!(
                        "shares",
                        ledger = offer.name.as_str(),
                        size = (offer.size / 1024)
                    )))
                    .child(
                        Btn::new(t!("get-it"))
                            .text()
                            .on_press(move |()| problem.set(model.fetch_ledger(&id, &ledger))),
                    )
                    .into_element()
            }))
            .maybe_child(failure(&p, problem.read().clone()))
            .maybe(renaming(), |el| {
                el.child(Field::new(name).label(t!("name-for-all")))
            })
            .child(actions)
    }

    fn render_key(&self) -> DiffKey {
        DiffKey::from(&self.0.id)
    }
}

/// Where a peer was seen around.
fn around(sources: &[String]) -> String {
    let on = |source: &str| sources.iter().any(|s| s == source);
    match (on("local network"), on("bluetooth")) {
        (true, true) => t!("on-both"),
        (false, true) => t!("on-bluetooth"),
        _ => t!("on-local-network"),
    }
}

fn status(peer: &PeerView) -> String {
    let mut parts = vec![if peer.blocked {
        t!("blocked")
    } else if peer.connected {
        match peer.via.as_str() {
            "direct" => t!("connected-direct"),
            "relay" => t!("connected-relay"),
            "bluetooth" => t!("connected-bluetooth"),
            _ => t!("connected"),
        }
    } else if peer.kept {
        t!("not-connected")
    } else {
        t!("connected-before")
    }];
    if !peer.around.is_empty() {
        parts.push(around(&peer.around));
    }
    parts.push(peer.short.clone());
    parts.join(" · ")
}
