//! This app as a almanac peer: the ledgers it holds, kept in sync with their other members
//! over iroh. It only acts as a member: ledgers are founded and led in the almanac apps, so it
//! never changes a config.

use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, mpsc};

use eframe::egui;
use iroh::PublicKey;
use almanac::{LedgerId, RedbStore};
use almanac_node::net;

pub type Library = almanac_node::Library<RedbStore>;

const LOG_LINES: usize = 50;

#[derive(Default)]
struct Shared {
    /// entries or configs changed from elsewhere since the UI last looked
    changed: bool,
    /// what happened lately, newest last
    log: VecDeque<String>,
    /// ledgers being fetched from a peer
    joining: HashSet<LedgerId>,
    ctx: Option<egui::Context>,
}

pub struct Node {
    pub library: Arc<Library>,
    handle: net::Handle,
    shared: Arc<Mutex<Shared>>,
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|p| p.into_inner())
}

impl Shared {
    fn note(&mut self, line: String) {
        self.log.push_back(line);
        if self.log.len() > LOG_LINES {
            self.log.pop_front();
        }
    }
}

impl Node {
    /// Opens the ledgers under `dir` and starts syncing them, as a peer called `name`.
    pub fn open(dir: &Path, name: &str) -> anyhow::Result<Node> {
        let secret = net::load_or_create_secret(dir)?;
        let (library, problems) = Library::open(&dir.join("ledgers"), net::author_of(&secret))?;
        let library = Arc::new(library);
        let shared = Arc::new(Mutex::new(Shared::default()));
        for problem in problems {
            lock(&shared).note(problem);
        }
        let options = net::Options {
            name: name.to_string(),
            mdns: true,
            ble: false,
        };
        let (handle, events) = net::spawn(library.clone(), secret, options);
        {
            let (shared, handle) = (shared.clone(), handle.clone());
            let library = library.clone();
            std::thread::Builder::new()
                .name("node-events".into())
                .spawn(move || handle_events(events, &library, &shared, &handle))?;
        }
        Ok(Node {
            library,
            handle,
            shared,
        })
    }

    /// Repaints `ctx` whenever something changes from elsewhere.
    pub fn set_ctx(&self, ctx: egui::Context) {
        lock(&self.shared).ctx = Some(ctx);
    }

    /// Whether entries changed from elsewhere since the last call.
    pub fn take_changed(&self) -> bool {
        std::mem::take(&mut lock(&self.shared).changed)
    }

    pub fn log(&self) -> Vec<String> {
        lock(&self.shared).log.iter().rev().cloned().collect()
    }

    pub fn id(&self) -> PublicKey {
        self.handle.node_id
    }

    #[cfg(test)]
    pub fn ticket(&self) -> String {
        self.handle.ticket()
    }

    pub fn connected(&self) -> usize {
        self.handle.connected().len()
    }

    fn cmd(&self, cmd: net::Cmd) -> anyhow::Result<()> {
        self.handle
            .cmd_tx
            .send(cmd)
            .map_err(|_| anyhow::anyhow!("the node stopped"))
    }

    /// Becomes a member of the ledger an invite is to, and joins it.
    pub fn join(&self, invite: &str) -> anyhow::Result<()> {
        let invite: almanac_node::Invite = invite.parse()?;
        anyhow::ensure!(
            !self.library.contains(&invite.ledger),
            "that ledger is here already"
        );
        lock(&self.shared).joining.insert(invite.ledger);
        self.cmd(net::Cmd::Join { invite })
    }

    #[cfg(test)]
    pub fn connect(&self, peer: &str) -> anyhow::Result<()> {
        net::parse_addr(peer)?;
        self.cmd(net::Cmd::Connect {
            peer: peer.trim().to_string(),
        })
    }

    /// Tells the other members of a ledger about a change made here.
    pub fn changed_here(&self, ledger: LedgerId) {
        self.cmd(net::Cmd::Sync {
            ledger: Some(ledger),
        })
        .ok();
    }
}

fn handle_events(
    events: mpsc::Receiver<net::Event>,
    library: &Library,
    shared: &Mutex<Shared>,
    handle: &net::Handle,
) {
    for event in events {
        let mut s = lock(shared);
        match event {
            net::Event::Synced {
                peer,
                ledger,
                received,
                sent,
                report,
            } => {
                if received > 0 || sent > 0 {
                    s.note(format!(
                        "synced {}: {received} in, {sent} out with {}",
                        ledger.short(),
                        peer.fmt_short()
                    ));
                }
                for (id, why) in &report.failed {
                    s.note(format!(
                        "entry {id} from {} is rejected: {why}",
                        peer.fmt_short()
                    ));
                }
                s.changed |= received > 0;
            }
            net::Event::Settled {
                peer,
                ledger,
                settled,
            } => s.note(match settled {
                true => format!("{}'s log is settled, from {}", ledger.short(), peer.fmt_short()),
                false => format!(
                    "{}'s log isn't settled yet: {} had another",
                    ledger.short(),
                    peer.fmt_short()
                ),
            }),
            net::Event::Followed { ledger, .. } => {
                s.note(format!("{} has a new config", ledger.short()));
                s.changed = true;
            }
            net::Event::Fetched {
                peer,
                ledger,
                result,
            } => {
                s.joining.remove(&ledger);
                match result {
                    Ok(()) => s.note(format!(
                        "joined {} from {}",
                        ledger.short(),
                        peer.fmt_short()
                    )),
                    Err(err) => s.note(format!("couldn't join {}: {err}", ledger.short())),
                }
                s.changed = true;
            }
            // a peer lists the ledgers this one is a member of: those not here yet are joined
            net::Event::Catalog { peer, catalog } => {
                for info in catalog.ledgers {
                    if !library.contains(&info.id) && s.joining.insert(info.id) {
                        handle
                            .cmd_tx
                            .send(net::Cmd::Fetch {
                                peer,
                                ledger: info.id,
                            })
                            .ok();
                    }
                }
            }
            net::Event::PeerConnected(peer) => s.note(format!("{} connected", peer.fmt_short())),
            net::Event::PeerDisconnected(peer) => {
                s.note(format!("{} disconnected", peer.fmt_short()))
            }
            net::Event::Unreachable { peer, error } => {
                s.note(format!("{} is unreachable: {error}", peer.fmt_short()))
            }
            net::Event::Error(err) => s.note(err),
            net::Event::Discovered { .. }
            | net::Event::Lost { .. }
            | net::Event::Receiving { .. }
            | net::Event::Applying { .. } => {}
        }
        if let Some(ctx) = &s.ctx {
            ctx.request_repaint();
        }
    }
}
