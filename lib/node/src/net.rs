//! Keeps ledgers in sync with peers over iroh.
//!
//! One endpoint serves any number of ledgers, each known by its [`LedgerId`], and only to their
//! members. A peer opens a bidirectional stream for each thing it wants (a [`Request`]): the
//! ledgers this node offers it, a ledger's configs, the WASM of one of the modules they name, or
//! a sync session of a ledger's entries. When two peers connect, each asks for the other's
//! catalog and syncs the ledgers they both have, following first the newer config of either,
//! with the modules it names that aren't here (by their hash); ledgers one of them lacks can be
//! joined ([`Cmd::Fetch`]). Ledgers are synced again when they change
//! locally ([`Cmd::Sync`]) and every minute. Peers this node was asked to keep
//! ([`Cmd::Connect`]), and the other members of the ledgers it holds, are redialed whenever
//! they're gone. Each node goes by a name it picks ([`Options::name`], [`Cmd::Rename`]), which
//! peers learn with its catalog, its hello and its advert.
//!
//! Peers on the local network are found with mDNS, which also advertises the node's name and
//! the (short) ids of the ledgers it has. Networks often carry multicast one way only (e.g. from Wi-Fi to
//! wired, not back), so a node that finds a peer also says hello to it directly ([`HELLO_ALPN`]),
//! and each knows the other is around. With the `ble` feature, peers nearby are also reached
//! over Bluetooth Low Energy, which carries iroh's connections when there's no network at all.

use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
    str::FromStr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use iroh::{
    Endpoint, EndpointAddr, PublicKey, SecretKey, TransportAddr,
    address_lookup::UserData,
    endpoint::{
        ConnectingError, Connection, ConnectionError, IncomingAddr, RecvStream, SendStream,
        TransportErrorCode, presets,
    },
};
use iroh_tickets::endpoint::EndpointTicket;
use almanac::{ApplyReport, Author, LedgerId, Lineage, ModuleHash, Modules, Store};
use almanac_common::entry::PeerPrefix;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::library::{Ledger, Library};
use crate::session::{Outcome, SharedEnv, SyncStats, read_frame, sync_session, write_frame};

pub const ALPN: &[u8] = b"almanac/sync/13";
/// Tells a peer found on the local network that this node is around too: a [`Hello`] on a
/// unidirectional stream, and the connection closes.
pub const HELLO_ALPN: &[u8] = b"almanac/hello/2";
/// How often peers around are said hello to again, and how long one is around after its last.
const HELLO_INTERVAL: Duration = Duration::from_secs(30);
const HELLO_EXPIRY: Duration = Duration::from_secs(95);
const RESYNC_INTERVAL: Duration = Duration::from_secs(60);
/// How often the node's own address is refreshed, and BLE neighbours are looked at.
const WATCH_INTERVAL: Duration = Duration::from_secs(5);
/// Advertised (as mDNS user data) before the ledgers' short ids, comma-separated, and the
/// node's name after a `;`.
const ADVERT_PREFIX: &str = "alm:";
/// The most bytes of its name a node advertises.
const ADVERT_NAME_LEN: usize = 40;
/// TLS's alert for a peer that offers none of the protocols this node speaks: a build of
/// Almanac's from before the protocols' last change, or another app on iroh. Not this node's to
/// fix, so it isn't reported.
const NO_PROTOCOL: u8 = 120;
/// How long a dial by id alone waits for local discovery before falling back to the internet.
const LOCAL_DISCOVERY_WAIT: Duration = Duration::from_secs(2);

/// A ledger a node offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerInfo {
    pub id: LedgerId,
    pub name: String,
    /// the version of its config the node has
    pub version: u64,
    /// the hash of that config: two of one version may differ, the first made standing
    #[serde(with = "serde_bytes")]
    pub head: [u8; 32],
    /// bytes of WASM of the modules that config names
    pub size: u64,
}

/// What a node tells a connected peer about itself: what it's called, and the ledgers the peer
/// is a member of.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalog {
    pub name: String,
    pub ledgers: Vec<LedgerInfo>,
}

/// What a node around says when it says hello.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Hello {
    name: String,
    /// the short ids of the ledgers it has, as its advert lists them
    ledgers: Vec<String>,
    /// where to dial it
    addr: EndpointAddr,
}

/// A peer on the local network, found with mDNS or because it said hello.
struct Around {
    mdns: bool,
    /// when it last said hello
    heard: Option<tokio::time::Instant>,
    /// when this node last said hello to it
    greeted: Option<tokio::time::Instant>,
    addr: EndpointAddr,
}

/// What a peer asks for, first thing on a stream.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Request {
    /// the ledgers offered to it (those it's a member of), and the node's name; answered with
    /// a [`Catalog`]
    Catalog,
    /// every config a ledger had; answered with a `Result<Lineage, String>`
    Config { ledger: LedgerId },
    /// what a ledger's config names by hash (a module's WASM, or a source); answered with a
    /// `Result<serde_bytes::ByteBuf, String>`
    Module {
        ledger: LedgerId,
        module: ModuleHash,
    },
    /// a sync session of a ledger's entries; answered with a `Result<(), String>`, then the
    /// session's turns
    Sync { ledger: LedgerId },
    /// the sender's catalog (its name, the ledgers it offers, their configs) changed: ask
    /// again; not answered
    CatalogChanged,
    /// to the leader: an invite it made, used by the sender, called `name`, to become a member;
    /// answered with a `Result<(), String>`
    Redeem {
        ledger: LedgerId,
        nonce: [u8; 16],
        name: String,
    },
}

/// The ledgers a node holds, and whom it talks to.
pub trait Host: Send + Sync + 'static {
    type Store: Store + Send + Sync + 'static;

    fn library(&self) -> &Library<Self::Store>;

    /// Whether to talk to `peer` at all (e.g. it's not blocked).
    fn accept(&self, peer: &PublicKey) -> bool {
        let _ = peer;
        true
    }
}

impl<S: Store + Send + Sync + 'static> Host for Arc<Library<S>> {
    type Store = S;

    fn library(&self) -> &Library<S> {
        self
    }
}

/// A ledger `peer` is a member of.
fn shared_with<H: Host>(
    host: &H,
    ledger: &LedgerId,
    peer: &PublicKey,
) -> Result<Arc<Ledger<H::Store>>, String> {
    host.library()
        .get(ledger)
        .filter(|l| l.env().config().is_member(peer.as_bytes()))
        .ok_or_else(|| format!("ledger {} isn't shared with you here", ledger.short()))
}

/// What the node goes by, and how it may reach peers besides the internet (iroh's relays and
/// hole punching).
#[derive(Debug, Clone)]
pub struct Options {
    /// what peers see this node as, until it's renamed (e.g. the device's name)
    pub name: String,
    /// find peers on the local network, and advertise the ledgers held to them
    pub mdns: bool,
    /// reach peers nearby over Bluetooth Low Energy (needs the `ble` feature)
    pub ble: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            name: String::new(),
            mdns: true,
            ble: false,
        }
    }
}

pub enum Cmd {
    /// connect to a peer (a node id or a ticket) and keep connected to it, syncing what's
    /// shared
    Connect { peer: String },
    /// stop keeping a peer, and drop the connection to it
    Disconnect { peer: PublicKey },
    /// reconcile a ledger (or all of them) with every connected peer that has it, e.g. after
    /// a local change
    Sync { ledger: Option<LedgerId> },
    /// the ledgers held, or their configs, changed: advertise them again, and tell connected
    /// peers
    LedgersChanged,
    /// join a ledger a peer offers: get its configs and state module from it
    Fetch { peer: PublicKey, ledger: LedgerId },
    /// become a member of a ledger with an invite its leader made, and join it from the leader
    Join { invite: crate::Invite },
    /// go by another name, and tell peers
    Rename { name: String },
}

/// How a peer was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    Mdns,
    Ble,
}

pub enum Event {
    PeerConnected(PublicKey),
    PeerDisconnected(PublicKey),
    /// dialing a peer this node keeps failed
    Unreachable {
        peer: PublicKey,
        error: String,
    },
    /// what a connected peer is called, and offers
    Catalog {
        peer: PublicKey,
        catalog: Catalog,
    },
    /// a peer around, with its name (empty if it didn't say) and the short ids of the ledgers
    /// it advertises
    Discovered {
        peer: PublicKey,
        source: Source,
        name: String,
        ledgers: Vec<String>,
    },
    /// a peer isn't around anymore
    Lost {
        peer: PublicKey,
        source: Source,
    },
    /// a session is bringing in entries: how many came so far
    Receiving {
        peer: PublicKey,
        ledger: LedgerId,
        received: usize,
    },
    /// a session finished, and the entries it brought in are being applied
    Applying {
        peer: PublicKey,
        ledger: LedgerId,
        received: usize,
    },
    /// a session finished; the entries it brought in have been applied
    Synced {
        peer: PublicKey,
        ledger: LedgerId,
        received: usize,
        sent: usize,
        report: ApplyReport,
    },
    /// a session settled the ledger's log against its config's cutoff from the peer's, or
    /// didn't manage to: until it's settled, it syncs only to settle (see
    /// [`almanac::Cutoff`])
    Settled {
        peer: PublicKey,
        ledger: LedgerId,
        settled: bool,
    },
    /// a ledger's newer config, got from a peer, is in effect: the state was rebuilt under it
    Followed {
        peer: PublicKey,
        ledger: LedgerId,
        report: ApplyReport,
    },
    /// joining a ledger, asked for with [`Cmd::Fetch`], finished
    Fetched {
        peer: PublicKey,
        ledger: LedgerId,
        result: Result<(), String>,
    },
    Error(String),
}

/// How a connection to a peer goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    Direct,
    Relay,
    Bluetooth,
}

#[derive(Clone)]
pub struct Handle {
    pub cmd_tx: UnboundedSender<Cmd>,
    pub node_id: PublicKey,
    addr: Arc<Mutex<EndpointAddr>>,
    connections: Connections,
}

impl Handle {
    /// An invite to a ledger this node leads, with the nonce [`Library::invite`] made.
    pub fn invite(&self, ledger: LedgerId, nonce: [u8; 16]) -> crate::Invite {
        crate::Invite {
            ledger,
            nonce,
            leader: self.node_id,
            relay: lock(&self.addr).relay_urls().next().cloned(),
        }
    }

    /// A ticket other peers can connect to this node with: its id and current addresses.
    pub fn ticket(&self) -> String {
        EndpointTicket::new(lock(&self.addr).clone()).to_string()
    }

    /// The connected peers, and how each connection goes.
    pub fn connected(&self) -> HashMap<PublicKey, Option<Via>> {
        lock(&self.connections)
            .iter()
            .map(|(peer, conn)| (*peer, via(conn)))
            .collect()
    }
}

fn via(conn: &Connection) -> Option<Via> {
    let paths = conn.paths();
    let path = paths.iter().find(|p| p.is_selected())?;
    Some(match path.remote_addr() {
        TransportAddr::Relay(_) => Via::Relay,
        TransportAddr::Ip(_) => Via::Direct,
        _ => Via::Bluetooth,
    })
}

/// Why a peer couldn't be reached, saying so when it runs another version of almanac.
fn unreachable(err: &impl std::fmt::Display) -> String {
    let err = err.to_string();
    if err.contains("doesn't support any known protocol") {
        return "it runs another version of almanac, which this one can't sync with: update \
                both to the same"
            .into();
    }
    err
}

/// A peer address: a ticket, or just a node id (found through the network then).
pub fn parse_addr(peer: &str) -> anyhow::Result<EndpointAddr> {
    let peer = peer.trim();
    if let Ok(ticket) = EndpointTicket::from_str(peer) {
        return Ok(ticket.into());
    }
    let id = PublicKey::from_str(peer)
        .map_err(|_| anyhow::anyhow!("not a node id nor a ticket: {peer}"))?;
    Ok(EndpointAddr::from(id))
}

/// Loads the node's secret key from `dir`, creating it on first use.
pub fn load_or_create_secret(dir: &Path) -> anyhow::Result<SecretKey> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("iroh.key");
    if path.exists() {
        let bytes: [u8; 32] = std::fs::read(&path)?
            .try_into()
            .map_err(|_| anyhow::anyhow!("{} must hold 32 bytes", path.display()))?;
        return Ok(SecretKey::from_bytes(&bytes));
    }
    let key = SecretKey::generate();
    std::fs::write(&path, key.to_bytes())?;
    Ok(key)
}

/// Who the versions made with `secret` are by: they're signed with it.
pub fn author_of(secret: &SecretKey) -> Author {
    Author::from_secret(secret.to_bytes())
}

/// What entries made or received here record about a peer: its key's first 8 bytes.
pub fn prefix_of(peer: &PublicKey) -> PeerPrefix {
    PeerPrefix::of(peer.as_bytes())
}

/// Starts the node on its own thread and runtime. Events are delivered on the returned channel.
pub fn spawn<H: Host>(
    host: H,
    secret: SecretKey,
    options: Options,
) -> (Handle, mpsc::Receiver<Event>) {
    let (cmd_tx, cmd_rx) = unbounded_channel();
    let (evt_tx, evt_rx) = mpsc::channel();
    let node_id = secret.public();
    let handle = Handle {
        cmd_tx,
        node_id,
        addr: Arc::new(Mutex::new(EndpointAddr::from(node_id))),
        connections: Arc::default(),
    };
    let (addr, connections) = (handle.addr.clone(), handle.connections.clone());

    thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("iroh tokio runtime");
        rt.block_on(run(
            host,
            secret,
            options,
            cmd_rx,
            evt_tx,
            addr,
            connections,
        ));
    });

    (handle, evt_rx)
}

type Connections = Arc<Mutex<HashMap<PublicKey, Connection>>>;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A peer this node knows of.
#[derive(Default, Clone)]
struct Peer {
    /// keep connected to it: redial when it's gone
    keep: bool,
    addr: Option<EndpointAddr>,
    /// what it offers, as of the last time it said
    catalog: Option<Vec<LedgerInfo>>,
}

struct Node<H: Host> {
    host: Arc<H>,
    endpoint: Endpoint,
    connections: Connections,
    peers: Arc<Mutex<HashMap<PublicKey, Peer>>>,
    /// ledgers being synced with a peer right now: no point in starting another session
    syncing: Arc<Mutex<HashSet<(PublicKey, LedgerId)>>>,
    /// the peers on the local network
    around: Arc<Mutex<HashMap<PublicKey, Around>>>,
    /// dials in progress, so a peer is dialed once and a direct address can replace an
    /// attempt by id alone
    dialing: Dialing,
    /// whether local discovery can find peers before a dial by id alone
    mdns: bool,
    /// what this node goes by
    name: Arc<Mutex<String>>,
    events: mpsc::Sender<Event>,
}

type Dialing = Arc<Mutex<HashMap<PublicKey, DialingPeer>>>;

struct DialingPeer {
    seq: u64,
    addr: EndpointAddr,
    task: tokio::task::AbortHandle,
}

static NEXT_DIAL: AtomicU64 = AtomicU64::new(1);

impl<H: Host> Clone for Node<H> {
    fn clone(&self) -> Self {
        Node {
            host: self.host.clone(),
            endpoint: self.endpoint.clone(),
            connections: self.connections.clone(),
            peers: self.peers.clone(),
            syncing: self.syncing.clone(),
            around: self.around.clone(),
            dialing: self.dialing.clone(),
            mdns: self.mdns,
            name: self.name.clone(),
            events: self.events.clone(),
        }
    }
}

impl<H: Host> Node<H> {
    fn emit(&self, event: Event) {
        self.events.send(event).ok();
    }

    fn error(&self, msg: String) {
        self.emit(Event::Error(msg));
    }

    /// Runs host code, which may open stores or compile modules, off the async threads.
    async fn blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&H) -> T + Send + 'static,
    ) -> anyhow::Result<T> {
        let host = self.host.clone();
        Ok(tokio::task::spawn_blocking(move || f(&host)).await?)
    }

    /// The ledgers offered to `peer`: those it's a member of.
    fn offered(host: &H, peer: &PublicKey) -> Vec<LedgerInfo> {
        if !host.accept(peer) {
            return Vec::new();
        }
        host.library()
            .list()
            .iter()
            .filter(|l| l.env().config().is_member(peer.as_bytes()))
            .map(|l| l.info())
            .collect()
    }

    /// Registers a connection, answers what the peer asks on it, and syncs what's shared.
    async fn serve(self, conn: Connection) {
        let peer = conn.remote_id();
        if let Some(dial) = lock(&self.dialing).remove(&peer) {
            dial.task.abort();
        }
        if !self.host.accept(&peer) {
            conn.close(1u32.into(), b"blocked");
            return;
        }
        lock(&self.connections).insert(peer, conn.clone());
        self.emit(Event::PeerConnected(peer));
        tokio::spawn(self.clone().refresh(conn.clone()));

        while let Ok((send, recv)) = conn.accept_bi().await {
            tokio::spawn(self.clone().respond(peer, send, recv));
        }

        // only forget the connection if the peer didn't reconnect in the meantime
        let mut connections = lock(&self.connections);
        if connections
            .get(&peer)
            .is_some_and(|c| c.stable_id() == conn.stable_id())
        {
            connections.remove(&peer);
            drop(connections);
            self.emit(Event::PeerDisconnected(peer));
        }
    }

    /// Asks a connected peer what it offers, and syncs the ledgers both have, following its
    /// configs first where they're newer.
    async fn refresh(self, conn: Connection) {
        let peer = conn.remote_id();
        let catalog: Catalog = match self.ask(&conn, &Request::Catalog).await {
            Ok(catalog) => catalog,
            Err(err) => return self.error(format!("catalog of {}: {err:#}", peer.fmt_short())),
        };
        lock(&self.peers).entry(peer).or_default().catalog = Some(catalog.ledgers.clone());
        self.emit(Event::Catalog {
            peer,
            catalog: catalog.clone(),
        });
        // another config may make the peer a member here: it's signed by a leader or an admin
        let held = self.blocking(move |h| {
            let ledgers = h.library().list();
            let held: HashMap<LedgerId, [u8; 32]> =
                ledgers.iter().map(|l| (l.id, l.info().head)).collect();
            held
        });
        let held = match held.await {
            Ok(held) => held,
            Err(err) => return self.error(format!("{err:#}")),
        };
        for theirs in catalog.ledgers {
            let Some(&head) = held.get(&theirs.id) else {
                continue;
            };
            let node = self.clone();
            let conn = conn.clone();
            tokio::spawn(async move {
                if theirs.head != head {
                    node.follow(&conn, theirs.id).await;
                }
                node.sync_with(conn, theirs.id).await;
            });
        }
    }

    /// Sends a request that's answered with a single frame, and reads the answer.
    async fn ask<T: serde::de::DeserializeOwned>(
        &self,
        conn: &Connection,
        request: &Request,
    ) -> anyhow::Result<T> {
        let (mut send, mut recv) = conn.open_bi().await?;
        write_frame(&mut send, request).await?;
        send.finish().ok();
        read_frame(&mut recv)
            .await?
            .ok_or_else(|| anyhow::anyhow!("peer closed the stream"))
    }

    /// Gets a ledger's lineage from a peer, and what its config names that isn't here.
    async fn ask_ledger(
        &self,
        conn: &Connection,
        ledger: LedgerId,
    ) -> Result<(Lineage, Modules), String> {
        let lineage = self
            .ask::<Result<Lineage, String>>(conn, &Request::Config { ledger })
            .await
            .map_err(|e| format!("{e:#}"))??;
        let config = almanac::verify_lineage(&lineage).map_err(|e| e.to_string())?;
        if config.ledger != ledger {
            return Err("the peer sent another ledger's configs".into());
        }
        let config = config.clone();
        let missing = self
            .blocking(move |h| h.library().missing_modules(&ledger, &config))
            .await
            .map_err(|e| format!("{e:#}"))?;
        let mut modules = Modules::new();
        for module in missing {
            let request = Request::Module { ledger, module };
            let wasm = self
                .ask::<Result<serde_bytes::ByteBuf, String>>(conn, &request)
                .await
                .map_err(|e| format!("{e:#}"))??
                .into_vec();
            if ModuleHash::of(&wasm) != module {
                return Err("the peer sent another module than the one asked for".into());
            }
            modules.insert(module, wasm);
        }
        Ok((lineage, modules))
    }

    /// Follows a ledger's newer config from a connected peer.
    async fn follow(&self, conn: &Connection, ledger: LedgerId) {
        let peer = conn.remote_id();
        let result = match self.ask_ledger(conn, ledger).await {
            Ok((lineage, modules)) => self
                .blocking(move |h| h.library().follow(&ledger, lineage, modules))
                .await
                .and_then(|r| r)
                .map_err(|e| format!("{e:#}")),
            Err(err) => Err(err),
        };
        match result {
            Ok(Some(report)) => {
                self.emit(Event::Followed {
                    peer,
                    ledger,
                    report,
                });
                self.ledgers_changed().await;
                // to settle its log, if the config's cutoff moved
                tokio::spawn(self.resync(ledger));
            }
            Ok(None) => {}
            Err(err) => self.error(format!(
                "following {} from {}: {err}",
                ledger.short(),
                peer.fmt_short()
            )),
        }
    }

    /// Answers a stream the peer opened.
    async fn respond(self, peer: PublicKey, mut send: SendStream, mut recv: RecvStream) {
        let conn = lock(&self.connections).get(&peer).cloned();
        let result = async {
            let Some(request) = read_frame::<Request>(&mut recv).await? else {
                return Ok(());
            };
            match request {
                Request::Catalog => {
                    let ledgers = self.blocking(move |h| Self::offered(h, &peer)).await?;
                    let catalog = Catalog {
                        name: lock(&self.name).clone(),
                        ledgers,
                    };
                    write_frame(&mut send, &catalog).await?;
                    send.finish().ok();
                }
                Request::Config { ledger } => {
                    let lineage = self
                        .blocking(move |h| shared_with(h, &ledger, &peer).map(|l| l.lineage()))
                        .await?;
                    write_frame(&mut send, &lineage).await?;
                    send.finish().ok();
                }
                Request::Module { ledger, module } => {
                    let wasm = self
                        .blocking(move |h| {
                            let ledger = shared_with(h, &ledger, &peer)?;
                            let modules = ledger.modules();
                            let wasm = modules
                                .get(&module)
                                .ok_or_else(|| "it runs no such module".to_string())?;
                            Ok::<_, String>(serde_bytes::ByteBuf::from(wasm.clone()))
                        })
                        .await?;
                    write_frame(&mut send, &wasm).await?;
                    send.finish().ok();
                }
                Request::Sync { ledger } => {
                    let env = self
                        .blocking(move |h| shared_with(h, &ledger, &peer).map(|l| l.env.clone()))
                        .await?;
                    let reply: Result<(), String> = env.as_ref().map(|_| ()).map_err(Clone::clone);
                    write_frame(&mut send, &reply).await?;
                    let env = match env {
                        Ok(env) => env,
                        Err(error) => {
                            send.finish().ok();
                            anyhow::bail!("refused to sync {}: {error}", ledger.short());
                        }
                    };
                    let receiving = self.receiving(peer, ledger);
                    let stats =
                        sync_session(&env, recv, send, false, prefix_of(&peer), receiving).await?;
                    self.finish(peer, ledger, stats, env).await;
                }
                Request::CatalogChanged => {
                    send.finish().ok();
                    if let Some(conn) = conn {
                        self.clone().refresh(conn).await;
                    }
                }
                Request::Redeem {
                    ledger,
                    nonce,
                    name,
                } => {
                    let key = *peer.as_bytes();
                    let redeemed = self
                        .blocking(move |h| h.library().redeem(&ledger, &nonce, key, &name))
                        .await?
                        .map_err(|e| format!("{e:#}"));
                    write_frame(&mut send, &redeemed).await?;
                    send.finish().ok();
                    if redeemed.is_ok() {
                        self.ledgers_changed().await;
                    }
                }
            }
            anyhow::Ok(())
        }
        .await;
        if let Err(err) = result {
            self.error(format!("answering {}: {err:#}", peer.fmt_short()));
        }
    }

    /// Opens a sync session for `ledger` with a connected peer that's a member of it, unless
    /// one is going on.
    async fn sync_with(self, conn: Connection, ledger: LedgerId) {
        let peer = conn.remote_id();
        if !lock(&self.syncing).insert((peer, ledger)) {
            return;
        }
        let result = async {
            let env = self
                .blocking(move |h| shared_with(h, &ledger, &peer).map(|l| l.env.clone()))
                .await?
                .map_err(anyhow::Error::msg)?;
            let (mut send, mut recv) = conn.open_bi().await?;
            write_frame(&mut send, &Request::Sync { ledger }).await?;
            let reply = read_frame::<Result<(), String>>(&mut recv)
                .await?
                .ok_or_else(|| anyhow::anyhow!("peer closed the stream"))?;
            reply.map_err(|error| anyhow::anyhow!("peer refused: {error}"))?;
            let receiving = self.receiving(peer, ledger);
            let stats = sync_session(&env, recv, send, true, prefix_of(&peer), receiving).await?;
            anyhow::Ok((stats, env))
        }
        .await;
        lock(&self.syncing).remove(&(peer, ledger));
        match result {
            Ok((stats, env)) => self.finish(peer, ledger, stats, env).await,
            Err(err) => self.error(format!(
                "syncing {} with {}: {err:#}",
                ledger.short(),
                peer.fmt_short()
            )),
        }
    }

    /// What tells how many entries a session with `peer` brought in so far.
    fn receiving(&self, peer: PublicKey, ledger: LedgerId) -> impl Fn(usize) + use<H> {
        let node = self.clone();
        move |received| {
            node.emit(Event::Receiving {
                peer,
                ledger,
                received,
            })
        }
    }

    /// Applies what a session brought in.
    async fn finish(
        &self,
        peer: PublicKey,
        ledger: LedgerId,
        stats: SyncStats,
        env: SharedEnv<H::Store>,
    ) {
        let settling = matches!(stats.outcome, Outcome::Settled(_));
        let report = if stats.received == 0 && !settling {
            Ok(Ok(ApplyReport::default()))
        } else {
            self.emit(Event::Applying {
                peer,
                ledger,
                received: stats.received,
            });
            tokio::task::spawn_blocking(move || lock(&env).catch_up()).await
        };
        match report {
            Ok(Ok(report)) => {
                match stats.outcome {
                    Outcome::Synced => self.emit(Event::Synced {
                        peer,
                        ledger,
                        received: stats.received,
                        sent: stats.sent,
                        report,
                    }),
                    Outcome::Settled(settled) => {
                        self.emit(Event::Settled {
                            peer,
                            ledger,
                            settled,
                        });
                        // the rest syncs now
                        if settled {
                            tokio::spawn(self.resync(ledger));
                        }
                    }
                    Outcome::Taught | Outcome::Skipped => {}
                }
                // what's new here goes on to the other members connected
                if stats.received > 0 {
                    tokio::spawn(self.forward(ledger, peer));
                }
            }
            Ok(Err(err)) => {
                self.error(format!("applying entries from {}: {err}", peer.fmt_short()))
            }
            Err(err) => self.error(format!("applying entries from {}: {err}", peer.fmt_short())),
        }
    }

    /// Syncs `ledger` with the connected peers that have it, besides `from`. Boxed, as syncing
    /// ends up here again.
    fn forward(
        &self,
        ledger: LedgerId,
        from: PublicKey,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>> {
        let node = self.clone();
        Box::pin(async move {
            let peers = lock(&node.peers).clone();
            let connections = lock(&node.connections).clone();
            for (id, peer) in peers {
                let has_it = peer
                    .catalog
                    .is_some_and(|c| c.iter().any(|l| l.id == ledger));
                if id != from
                    && has_it
                    && let Some(conn) = connections.get(&id)
                {
                    tokio::spawn(node.clone().sync_with(conn.clone(), ledger));
                }
            }
        })
    }

    /// Syncs `ledger` again with the connected peers that have it. Boxed, as syncing ends up
    /// here again.
    fn resync(
        &self,
        ledger: LedgerId,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>> {
        let node = self.clone();
        Box::pin(async move { node.sync(Some(ledger)).await })
    }

    /// Syncs `ledger` (or everything) with the connected peers that have it, and redials the
    /// peers this node keeps.
    async fn sync(&self, ledger: Option<LedgerId>) {
        if ledger.is_none() {
            self.keep_members().await;
        }
        let peers = lock(&self.peers).clone();
        let connections = lock(&self.connections).clone();
        for (id, peer) in peers {
            match connections.get(&id) {
                // everything: ask again what it has, which may have changed
                Some(conn) if ledger.is_none() => {
                    tokio::spawn(self.clone().refresh(conn.clone()));
                }
                Some(conn) => {
                    let ledger = ledger.unwrap();
                    let has_it = peer
                        .catalog
                        .is_some_and(|c| c.iter().any(|l| l.id == ledger));
                    if has_it {
                        tokio::spawn(self.clone().sync_with(conn.clone(), ledger));
                    }
                }
                // serving the new connection syncs what's shared
                None if peer.keep => {
                    let addr = self.addr_of(id);
                    self.clone().start_dial(addr);
                }
                None => {}
            }
        }
    }

    /// Where to dial `peer`: where it was last, or where it is on the local network, or just
    /// its id (found through the network then).
    fn addr_of(&self, peer: PublicKey) -> EndpointAddr {
        let known = lock(&self.peers).get(&peer).and_then(|p| p.addr.clone());
        known
            .or_else(|| lock(&self.around).get(&peer).map(|a| a.addr.clone()))
            .unwrap_or_else(|| EndpointAddr::from(peer))
    }

    /// Keeps connected to the other members of the ledgers held (so they sync with each other
    /// directly, not only through the peers they were added by), and dials the new ones. Boxed,
    /// as serving those connections ends up here again.
    fn keep_members(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>> {
        let node = self.clone();
        Box::pin(async move {
            let members = node
                .blocking(|h| {
                    let mut keys = HashSet::new();
                    for ledger in h.library().list() {
                        for member in ledger.config().members {
                            if let Ok(key) = PublicKey::from_bytes(&member.key)
                                && h.accept(&key)
                            {
                                keys.insert(key);
                            }
                        }
                    }
                    keys
                })
                .await
                .unwrap_or_default();
            let me = node.endpoint.id();
            let connected = lock(&node.connections)
                .keys()
                .copied()
                .collect::<HashSet<_>>();
            let mut dial = Vec::new();
            {
                let mut peers = lock(&node.peers);
                for key in members.into_iter().filter(|k| *k != me) {
                    let peer = peers.entry(key).or_default();
                    if !peer.keep && !connected.contains(&key) {
                        dial.push(key);
                    }
                    peer.keep = true;
                }
            }
            for key in dial {
                let addr = node.addr_of(key);
                node.clone().start_dial(addr);
            }
        })
    }

    /// Starts dialing `addr`, unless an attempt with as much addressing is already under way.
    /// A fuller address (say, one learned locally) replaces and cancels the older attempt.
    fn start_dial(self, addr: EndpointAddr) {
        let peer = addr.id;
        if lock(&self.connections).contains_key(&peer) {
            return;
        }
        let mut dialing = lock(&self.dialing);
        if let Some(current) = dialing.get(&peer)
            && (current.addr == addr || (addr.is_empty() && !current.addr.is_empty()))
        {
            return;
        }
        if let Some(current) = dialing.remove(&peer) {
            current.task.abort();
        }
        let seq = NEXT_DIAL.fetch_add(1, Ordering::Relaxed);
        let dialed = addr.clone();
        let node = self.clone();
        let task = tokio::spawn(async move {
            node.dial(addr, seq).await;
        });
        dialing.insert(
            peer,
            DialingPeer {
                seq,
                addr: dialed,
                task: task.abort_handle(),
            },
        );
    }

    async fn dial(self, addr: EndpointAddr, seq: u64) {
        let addr = self.wait_for_local(addr).await;
        let peer = addr.id;
        let current = lock(&self.dialing)
            .get(&peer)
            .is_some_and(|d| d.seq == seq);
        if !current || lock(&self.connections).contains_key(&peer) {
            self.finish_dial(peer, seq);
            return;
        }
        match self.endpoint.connect(addr, ALPN).await {
            Ok(conn) => {
                let current = {
                    let mut dialing = lock(&self.dialing);
                    if dialing.get(&peer).is_some_and(|d| d.seq == seq) {
                        dialing.remove(&peer);
                        true
                    } else {
                        false
                    }
                };
                if !current || lock(&self.connections).contains_key(&peer) {
                    conn.close(0u32.into(), b"replaced");
                    return;
                }
                self.serve(conn).await;
            }
            Err(err) => {
                let current = lock(&self.dialing)
                    .get(&peer)
                    .is_some_and(|d| d.seq == seq);
                self.finish_dial(peer, seq);
                if current && !lock(&self.connections).contains_key(&peer) {
                    self.emit(Event::Unreachable {
                        peer,
                        error: unreachable(&err),
                    });
                }
            }
        }
    }

    fn finish_dial(&self, peer: PublicKey, seq: u64) {
        let mut dialing = lock(&self.dialing);
        if dialing.get(&peer).is_some_and(|d| d.seq == seq) {
            dialing.remove(&peer);
        }
    }

    /// A dial by id alone prefers local addresses: give local discovery a chance to find the
    /// peer before falling back to the internet.
    async fn wait_for_local(&self, addr: EndpointAddr) -> EndpointAddr {
        if !self.mdns || !addr.is_empty() {
            return addr;
        }
        let peer = addr.id;
        let deadline = tokio::time::Instant::now() + LOCAL_DISCOVERY_WAIT;
        loop {
            let found = lock(&self.around)
                .get(&peer)
                .map(|around| around.addr.clone())
                .or_else(|| lock(&self.peers).get(&peer).and_then(|p| p.addr.clone()));
            if let Some(found) = found
                && !found.is_empty()
            {
                return found;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return addr;
            }
            tokio::time::sleep((deadline - now).min(Duration::from_millis(50))).await;
        }
    }

    async fn connect(self, peer: String) {
        let mut addr = match parse_addr(&peer) {
            Ok(addr) => addr,
            Err(err) => return self.error(format!("{err:#}")),
        };
        // one around can be dialed straight on the local network
        if addr.is_empty()
            && let Some(around) = lock(&self.around).get(&addr.id)
        {
            addr = around.addr.clone();
        }
        let id = addr.id;
        if id == self.endpoint.id() {
            return self.error("that's this device".into());
        }
        {
            let mut peers = lock(&self.peers);
            let known = peers.entry(id).or_default();
            known.keep = true;
            if !addr.is_empty() {
                known.addr = Some(addr.clone());
            }
        }
        let existing = lock(&self.connections).get(&id).cloned();
        match existing {
            Some(conn) => self.refresh(conn).await,
            None => self.start_dial(addr),
        }
    }

    /// Asks the leader an invite names to make this node a member, then joins the ledger.
    async fn join(self, invite: crate::Invite) {
        let (peer, ledger) = (invite.leader, invite.ledger);
        let redeemed = async {
            if peer == self.endpoint.id() {
                return Err("that's this device's own invite".to_string());
            }
            let existing = lock(&self.connections).get(&peer).cloned();
            let conn = match existing {
                Some(conn) => conn,
                None => {
                    let mut addr = invite.leader_addr();
                    if let Some(around) = lock(&self.around).get(&peer) {
                        addr = addr.with_addrs(around.addr.addrs.iter().cloned());
                    }
                    let conn = self
                        .endpoint
                        .connect(addr, ALPN)
                        .await
                        .map_err(|e| {
                            format!("can't reach who made the invite: {}", unreachable(&e))
                        })?;
                    tokio::spawn(self.clone().serve(conn.clone()));
                    conn
                }
            };
            let request = Request::Redeem {
                ledger,
                nonce: invite.nonce,
                name: lock(&self.name).clone(),
            };
            self.ask::<Result<(), String>>(&conn, &request)
                .await
                .map_err(|e| format!("{e:#}"))??;
            Ok(conn)
        }
        .await;
        self.fetch_over(peer, redeemed, ledger).await
    }

    fn disconnect(&self, peer: PublicKey) {
        lock(&self.peers).remove(&peer);
        if let Some(dial) = lock(&self.dialing).remove(&peer) {
            dial.task.abort();
        }
        if let Some(conn) = lock(&self.connections).remove(&peer) {
            conn.close(0u32.into(), b"forgotten");
            self.emit(Event::PeerDisconnected(peer));
        }
    }

    /// Joins a ledger a connected peer offers.
    async fn fetch(self, peer: PublicKey, ledger: LedgerId) {
        let conn = lock(&self.connections).get(&peer).cloned();
        self.fetch_over(peer, conn.ok_or("the peer isn't connected".into()), ledger)
            .await
    }

    async fn fetch_over(self, peer: PublicKey, conn: Result<Connection, String>, ledger: LedgerId) {
        let result = async {
            let conn = conn?;
            let (lineage, modules) = self.ask_ledger(&conn, ledger).await?;
            self.blocking(move |h| {
                if h.library().contains(&ledger) {
                    return Ok(());
                }
                h.library().join(lineage, modules).map(|_| ())
            })
            .await
            .and_then(|r| r)
            .map_err(|e| format!("{e:#}"))?;
            Ok::<_, String>(conn)
        }
        .await;
        self.emit(Event::Fetched {
            peer,
            ledger,
            result: result.as_ref().map(|_| ()).map_err(Clone::clone),
        });
        if let Ok(conn) = result {
            self.ledgers_changed().await;
            self.sync_with(conn, ledger).await;
        }
    }

    /// Lets peers on the local network know where to dial this node, on Android, where the
    /// interfaces can't be listed (so the endpoint finds no addresses of its own, and there's
    /// nothing to announce over mDNS). `last` is the address it was told about.
    async fn watch_local_addr(&self, last: &mut Option<IpAddr>) {
        if !cfg!(target_os = "android") {
            return;
        }
        let ip = local_ip();
        if ip == *last {
            return;
        }
        *last = ip;
        let Some(ip) = ip else { return };
        for socket in self.endpoint.bound_sockets() {
            if socket.is_ipv4() {
                self.endpoint
                    .add_external_addr(SocketAddr::new(ip, socket.port()))
                    .await;
            }
        }
    }

    /// As much of this node's name as an advert has room for.
    fn advert_name(&self) -> String {
        let name = lock(&self.name).clone();
        let mut end = name.len().min(ADVERT_NAME_LEN);
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        name[..end].to_string()
    }

    /// The short ids of the ledgers held, as many as fit in an advert with the name.
    async fn advert(&self) -> Vec<String> {
        let ledgers = self
            .blocking(|h| h.library().list().iter().map(|l| l.id).collect::<Vec<_>>())
            .await
            .unwrap_or_default();
        let mut len = ADVERT_PREFIX.len() + 1 + self.advert_name().len();
        let mut advert = Vec::new();
        for ledger in ledgers {
            len += LedgerId::SHORT_HEX_LEN + usize::from(!advert.is_empty());
            if len > UserData::MAX_LENGTH {
                break;
            }
            advert.push(ledger.short());
        }
        advert
    }

    /// Notes a peer found on the local network (`mdns`, or because it said hello), and tells
    /// the host the first time, or when its ledgers changed.
    fn found(
        &self,
        peer: PublicKey,
        addr: EndpointAddr,
        name: String,
        ledgers: Vec<String>,
        mdns: bool,
    ) {
        // dialing it later can go straight to its local addresses
        let kept = match lock(&self.peers).get_mut(&peer) {
            Some(known) => {
                known.addr = Some(addr.clone());
                known.keep
            }
            None => false,
        };
        {
            let mut around = lock(&self.around);
            let entry = around.entry(peer).or_insert(Around {
                mdns: false,
                heard: None,
                greeted: None,
                addr: addr.clone(),
            });
            entry.addr = addr.clone();
            if mdns {
                entry.mdns = true;
            } else {
                entry.heard = Some(tokio::time::Instant::now());
            }
        }
        self.emit(Event::Discovered {
            peer,
            source: Source::Mdns,
            name,
            ledgers,
        });
        if kept && !lock(&self.connections).contains_key(&peer) {
            self.clone().start_dial(addr);
        }
        if mdns {
            tokio::spawn(self.clone().greet(peer));
        }
    }

    /// Says hello to a peer around, unless it was lately.
    async fn greet(self, peer: PublicKey) {
        let addr = {
            let mut around = lock(&self.around);
            let Some(entry) = around.get_mut(&peer) else {
                return;
            };
            if entry
                .greeted
                .is_some_and(|at| at.elapsed() < HELLO_INTERVAL)
            {
                return;
            }
            entry.greeted = Some(tokio::time::Instant::now());
            entry.addr.clone()
        };
        let ledgers = self.advert().await;
        let hello = Hello {
            name: lock(&self.name).clone(),
            ledgers,
            addr: self.endpoint.addr(),
        };
        let result = async {
            let conn = self.endpoint.connect(addr, HELLO_ALPN).await?;
            let mut send = conn.open_uni().await?;
            write_frame(&mut send, &hello).await?;
            send.finish()?;
            send.stopped().await?;
            conn.close(0u32.into(), b"hello");
            anyhow::Ok(())
        }
        .await;
        if let Err(err) = result {
            log::info!("saying hello to {}: {err:#}", peer.fmt_short());
        }
    }

    /// Reads the hello of a peer around.
    async fn heard(self, conn: Connection) {
        let peer = conn.remote_id();
        if !self.host.accept(&peer) {
            return;
        }
        let hello = async {
            let mut recv = conn.accept_uni().await?;
            read_frame::<Hello>(&mut recv)
                .await?
                .ok_or_else(|| anyhow::anyhow!("no hello"))
        }
        .await;
        match hello {
            Ok(hello) if hello.addr.id == peer => {
                self.found(peer, hello.addr, hello.name, hello.ledgers, false)
            }
            Ok(_) => {}
            Err(err) => log::info!("hello from {}: {err:#}", peer.fmt_short()),
        }
    }

    /// Says hello again to the peers mDNS finds, and forgets those not around anymore.
    fn tend_around(&self) {
        let mut lost = Vec::new();
        let mut greet = Vec::new();
        lock(&self.around).retain(|peer, around| {
            let heard = around.heard.is_some_and(|at| at.elapsed() < HELLO_EXPIRY);
            if around.mdns {
                greet.push(*peer);
            }
            if !around.mdns && !heard {
                lost.push(*peer);
            }
            around.mdns || heard
        });
        for peer in lost {
            self.emit(Event::Lost {
                peer,
                source: Source::Mdns,
            });
        }
        for peer in greet {
            tokio::spawn(self.clone().greet(peer));
        }
    }

    /// mDNS lost a peer: it's gone unless it said hello lately.
    fn mdns_lost(&self, peer: PublicKey) {
        let gone = {
            let mut around = lock(&self.around);
            match around.get_mut(&peer) {
                Some(entry) => {
                    entry.mdns = false;
                    let heard = entry.heard.is_some_and(|at| at.elapsed() < HELLO_EXPIRY);
                    if !heard {
                        around.remove(&peer);
                    }
                    !heard
                }
                None => true,
            }
        };
        if gone {
            self.emit(Event::Lost {
                peer,
                source: Source::Mdns,
            });
        }
    }

    /// Advertises the ledgers held, as many as fit.
    async fn advertise(&self) {
        let advert = format!(
            "{ADVERT_PREFIX}{};{}",
            self.advert().await.join(","),
            self.advert_name()
        );
        self.endpoint
            .set_user_data_for_address_lookup(UserData::try_from(advert).ok());
    }

    /// Tells connected peers the ledgers changed, so they ask again what's offered.
    async fn ledgers_changed(&self) {
        self.advertise().await;
        self.keep_members().await;
        let connections = lock(&self.connections).clone();
        for conn in connections.into_values() {
            self.catalog_changed(conn);
        }
    }

    /// Tells a connected peer this node's catalog changed, so it asks again.
    fn catalog_changed(&self, conn: Connection) {
        let node = self.clone();
        tokio::spawn(async move {
            let notify = async {
                let (mut send, _recv) = conn.open_bi().await?;
                write_frame(&mut send, &Request::CatalogChanged).await?;
                send.finish()?;
                send.stopped().await?;
                anyhow::Ok(())
            };
            if let Err(err) = notify.await {
                node.error(format!(
                    "telling {} about the catalog: {err:#}",
                    conn.remote_id().fmt_short()
                ));
            }
        });
    }
}

/// The name and the short ledger ids in an advert, if it's one.
fn parse_advert(user_data: &str) -> Option<(String, Vec<String>)> {
    let advert = user_data.strip_prefix(ADVERT_PREFIX)?;
    let (list, name) = advert.split_once(';').unwrap_or((advert, ""));
    let ledgers = list
        .split(',')
        .filter(|s| s.len() == LedgerId::SHORT_HEX_LEN)
        .map(str::to_string)
        .collect();
    Some((name.to_string(), ledgers))
}

async fn bind(
    secret: SecretKey,
    options: &Options,
    events: &mpsc::Sender<Event>,
) -> anyhow::Result<(Endpoint, Option<Ble>)> {
    #[allow(unused_mut)]
    let mut builder = Endpoint::builder(presets::N0)
        .secret_key(secret.clone())
        .alpns(vec![ALPN.to_vec(), HELLO_ALPN.to_vec()]);
    #[allow(unused_mut, unused_assignments)]
    let mut ble: Option<Ble> = None;
    if options.ble {
        #[cfg(feature = "ble")]
        match iroh_ble_transport::BleTransport::builder()
            .build(secret.public())
            .await
        {
            Ok(transport) => {
                builder = builder
                    .hooks(transport.dedup_hook())
                    .add_custom_transport(transport.as_custom_transport())
                    .address_lookup(transport.address_lookup());
                ble = Some(transport);
            }
            Err(err) => {
                events
                    .send(Event::Error(format!("Bluetooth is unavailable: {err}")))
                    .ok();
            }
        }
        #[cfg(not(feature = "ble"))]
        events
            .send(Event::Error("this build has no Bluetooth support".into()))
            .ok();
    }
    let endpoint = builder.bind().await?;
    Ok((endpoint, ble))
}

#[cfg(feature = "ble")]
type Ble = Arc<iroh_ble_transport::BleTransport>;
#[cfg(not(feature = "ble"))]
type Ble = ();

/// Reports peers found on the local network.
fn watch_mdns<H: Host>(node: &Node<H>) -> anyhow::Result<()> {
    use iroh_mdns_address_lookup::{DiscoveryEvent, MdnsAddressLookup};
    use n0_future::StreamExt;

    let mdns = MdnsAddressLookup::builder().build(node.endpoint.id())?;
    node.endpoint.address_lookup()?.add(mdns.clone());
    let node = node.clone();
    tokio::spawn(async move {
        let mut events = mdns.subscribe().await;
        while let Some(event) = events.next().await {
            match event {
                DiscoveryEvent::Discovered { endpoint_info, .. } => {
                    let Some((name, ledgers)) = endpoint_info
                        .data
                        .user_data()
                        .and_then(|d| parse_advert(&d.to_string()))
                    else {
                        // some other iroh app
                        continue;
                    };
                    let peer = endpoint_info.endpoint_id;
                    node.found(peer, endpoint_info.to_endpoint_addr(), name, ledgers, true);
                }
                DiscoveryEvent::Expired { endpoint_id } => node.mdns_lost(endpoint_id),
                _ => {}
            }
        }
    });
    Ok(())
}

/// Reports the peers BLE has seen and verified (it only knows the key prefixes of the others).
#[cfg(feature = "ble")]
fn watch_ble<H: Host>(node: &Node<H>, ble: Ble) {
    let node = node.clone();
    tokio::spawn(async move {
        let mut nearby: HashSet<PublicKey> = HashSet::new();
        let mut tick = tokio::time::interval(WATCH_INTERVAL);
        loop {
            tick.tick().await;
            let now: HashSet<PublicKey> = ble
                .snapshot_peers()
                .into_iter()
                .filter_map(|p| p.verified_endpoint)
                .collect();
            for peer in now.difference(&nearby) {
                node.emit(Event::Discovered {
                    peer: *peer,
                    source: Source::Ble,
                    name: String::new(),
                    ledgers: Vec::new(),
                });
            }
            for peer in nearby.difference(&now) {
                node.emit(Event::Lost {
                    peer: *peer,
                    source: Source::Ble,
                });
            }
            nearby = now;
        }
    });
}

#[cfg(not(feature = "ble"))]
fn watch_ble<H: Host>(_: &Node<H>, _: Ble) {}

async fn run<H: Host>(
    host: H,
    secret: SecretKey,
    options: Options,
    mut cmd_rx: UnboundedReceiver<Cmd>,
    events: mpsc::Sender<Event>,
    addr: Arc<Mutex<EndpointAddr>>,
    connections: Connections,
) {
    let (endpoint, ble) = match bind(secret, &options, &events).await {
        Ok(bound) => bound,
        Err(err) => {
            events
                .send(Event::Error(format!("iroh bind: {err:#}")))
                .ok();
            return;
        }
    };
    let node = Node {
        host: Arc::new(host),
        endpoint,
        connections,
        peers: Arc::default(),
        syncing: Arc::default(),
        around: Arc::default(),
        dialing: Arc::default(),
        mdns: options.mdns,
        name: Arc::new(Mutex::new(options.name.trim().to_string())),
        events,
    };
    serve_incoming(&node);
    {
        let (endpoint, addr) = (node.endpoint.clone(), addr.clone());
        tokio::spawn(async move {
            use n0_future::StreamExt;
            use n0_watcher::Watcher;
            let mut changes = endpoint.watch_addr().stream();
            while let Some(now) = changes.next().await {
                *lock(&addr) = now;
            }
        });
    }
    node.advertise().await;
    if options.mdns
        && let Err(err) = watch_mdns(&node)
    {
        node.error(format!("local network discovery is unavailable: {err:#}"));
    }
    if let Some(ble) = ble {
        watch_ble(&node, ble);
    }
    node.keep_members().await;

    // the first tick would fire right away, racing the commands sent on startup
    let first = tokio::time::Instant::now() + RESYNC_INTERVAL;
    let mut resync = tokio::time::interval_at(first, RESYNC_INTERVAL);
    let mut watch = tokio::time::interval(WATCH_INTERVAL);
    let mut local = None;
    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => match cmd {
                Some(Cmd::Connect { peer }) => {
                    tokio::spawn(node.clone().connect(peer));
                }
                Some(Cmd::Disconnect { peer }) => node.disconnect(peer),
                Some(Cmd::Sync { ledger }) => node.sync(ledger).await,
                Some(Cmd::LedgersChanged) => {
                    node.ledgers_changed().await;
                    node.sync(None).await;
                }
                Some(Cmd::Fetch { peer, ledger }) => {
                    tokio::spawn(node.clone().fetch(peer, ledger));
                }
                Some(Cmd::Join { invite }) => {
                    tokio::spawn(node.clone().join(invite));
                }
                Some(Cmd::Rename { name }) => {
                    *lock(&node.name) = name.trim().to_string();
                    node.ledgers_changed().await;
                }
                None => break,
            },
            _ = resync.tick() => node.sync(None).await,
            _ = watch.tick() => {
                node.watch_local_addr(&mut local).await;
                node.tend_around();
            }
        }
    }
}

/// This device's address on the network it reaches the internet through, which is what peers on
/// the same network can dial. Connecting a UDP socket sends nothing: it only picks the route.
fn local_ip() -> Option<IpAddr> {
    let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

fn serve_incoming<H: Host>(node: &Node<H>) {
    let node = node.clone();
    tokio::spawn(async move {
        while let Some(incoming) = node.endpoint.accept().await {
            // handshake in its own task so one slow peer doesn't block the others
            let node = node.clone();
            let from = incoming_from(&incoming.remote_addr());
            tokio::spawn(async move {
                match incoming.await {
                    Ok(conn) if conn.alpn() == HELLO_ALPN => node.heard(conn).await,
                    Ok(conn) => node.serve(conn).await,
                    Err(ConnectingError::ConnectionError {
                        source: ConnectionError::TransportError(err),
                        ..
                    }) if err.code == TransportErrorCode::crypto(NO_PROTOCOL) => {
                        log::debug!("accept from {from}: it speaks none of our protocols: {err}")
                    }
                    Err(err) => node.error(format!("accept from {from}: {err}")),
                }
            });
        }
    });
}

/// Where a connection comes from, before its handshake says who: an address, or the node and its
/// relay.
fn incoming_from(addr: &IncomingAddr) -> String {
    match addr {
        IncomingAddr::Ip(ip) => ip.to_string(),
        IncomingAddr::Relay { url, endpoint_id } => {
            format!("{} via {url}", endpoint_id.fmt_short())
        }
        IncomingAddr::Custom(custom) => custom.to_string(),
        other => format!("{other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use almanac::{Member, Query, RedbStore, testing::COUNTER_WAT};
    use std::net::{Ipv4Addr, SocketAddr};

    type Lib = Arc<Library<RedbStore>>;

    /// A node with a library of its own, which it signs with its key.
    async fn node() -> (Node<Lib>, mpsc::Receiver<Event>, tempfile::TempDir) {
        let secret = SecretKey::generate();
        let dir = tempfile::tempdir().unwrap();
        let (library, _) = Library::open(dir.path(), author_of(&secret)).unwrap();
        let endpoint = Endpoint::builder(presets::Minimal)
            .secret_key(secret)
            .alpns(vec![ALPN.to_vec(), HELLO_ALPN.to_vec()])
            .bind()
            .await
            .unwrap();
        let (events, rx) = mpsc::channel();
        let node = Node {
            host: Arc::new(Arc::new(library)),
            endpoint,
            connections: Arc::default(),
            peers: Arc::default(),
            syncing: Arc::default(),
            around: Arc::default(),
            dialing: Arc::default(),
            mdns: false,
            name: Arc::new(Mutex::new("Node".into())),
            events,
        };
        serve_incoming(&node);
        (node, rx, dir)
    }

    /// Where to dial `node`, as there's no discovery in tests.
    fn local_addr(node: &Node<Lib>) -> EndpointAddr {
        let port = node.endpoint.bound_sockets()[0].port();
        EndpointAddr::from(node.endpoint.id())
            .with_ip_addr(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port))
    }

    fn ticket(node: &Node<Lib>) -> String {
        EndpointTicket::new(local_addr(node)).to_string()
    }

    fn count(node: &Node<Lib>, ledger: &LedgerId) -> usize {
        node.host
            .library()
            .get(ledger)
            .map_or(0, |l| l.env().entries(Query::ALL).unwrap().len())
    }

    fn add_member(leader: &Node<Lib>, ledger: &LedgerId, member: &Node<Lib>, name: &str) {
        let key = *member.endpoint.id().as_bytes();
        leader
            .host
            .library()
            .reconfigure(
                ledger,
                |c| {
                    c.members.push(Member {
                        key,
                        name: name.into(),
                        role: almanac::MemberRole::Member,
                    })
                },
                Modules::new(),
            )
            .unwrap();
    }

    fn counter() -> Vec<u8> {
        COUNTER_WAT.as_bytes().to_vec()
    }

    async fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Waits for an event `pick` likes.
    async fn event<T: Send + 'static>(
        events: mpsc::Receiver<Event>,
        pick: impl Fn(Event) -> Option<T> + Send + 'static,
    ) -> (T, mpsc::Receiver<Event>) {
        tokio::task::spawn_blocking(move || {
            loop {
                let event = events.recv_timeout(Duration::from_secs(20)).unwrap();
                if let Some(found) = pick(event) {
                    break (found, events);
                }
            }
        })
        .await
        .unwrap()
    }

    #[test]
    fn adverts() {
        assert_eq!(
            parse_advert("alm:0123456789abcdef,bad,fedcba9876543210;Bea's phone; 2"),
            Some((
                "Bea's phone; 2".into(),
                vec!["0123456789abcdef".into(), "fedcba9876543210".into()]
            ))
        );
        assert_eq!(parse_advert("alm:"), Some((String::new(), vec![])));
        assert_eq!(parse_advert("something else"), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn invited_nodes_reach_members_that_never_heard_of_them() {
        let (leader, _leader_events, _a) = node().await;
        let (old, _old_events, _b) = node().await;
        let (new, _new_events, _c) = node().await;
        let ledger = leader
            .host
            .library()
            .found("Counter", "", counter())
            .unwrap();
        let id = ledger.id;
        add_member(&leader, &id, &old, "old");
        old.host
            .library()
            .join(ledger.lineage(), (*ledger.modules()).clone())
            .unwrap();
        assert!(old.host.library().invite(&id).is_err());

        let nonce = leader.host.library().invite(&id).unwrap();
        let invite = crate::Invite {
            ledger: id,
            nonce,
            leader: leader.endpoint.id(),
            relay: None,
        };
        tokio::spawn(new.clone().connect(ticket(&leader)));
        wait_for("new to reach the leader", || {
            lock(&new.connections).contains_key(&leader.endpoint.id())
        })
        .await;
        new.clone().join(invite.clone()).await;
        let joined = new.host.library().get(&id).expect("new joined");
        let key = *new.endpoint.id().as_bytes();
        assert_eq!(joined.env().config().name_of(&key), Some("Node"));
        let again = leader.host.library().redeem(&id, &nonce, [7; 32], "");
        assert!(again.is_err());

        joined.env().add("k".into(), vec![], Some(1)).unwrap();
        let stale = old.host.library().get(&id).unwrap();
        assert!(!stale.env().config().is_member(&key));
        tokio::spawn(new.clone().connect(ticket(&old)));
        wait_for("old to get new's entry", || count(&old, &id) == 1).await;
        assert!(stale.env().config().is_member(&key));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn members_join_sync_and_follow_the_leader() {
        let (leader, _leader_events, _a) = node().await;
        let (member, member_events, _b) = node().await;
        let (outsider, outsider_events, _c) = node().await;
        let ledger = leader
            .host
            .library()
            .found("Counter", "", counter())
            .unwrap();
        let id = ledger.id;
        for i in 0..30 {
            ledger.env().add("k".into(), vec![], Some(100 + i)).unwrap();
        }

        // the ledger isn't offered to whom isn't a member
        tokio::spawn(member.clone().connect(ticket(&leader)));
        let (catalog, member_events) = event(member_events, |e| match e {
            Event::Catalog { catalog, .. } => Some(catalog),
            _ => None,
        })
        .await;
        assert_eq!(catalog.name, "Node");
        assert!(catalog.ledgers.is_empty());

        // once it's one, it is, and it can join it, getting everything
        add_member(&leader, &id, &member, "Bea");
        leader.ledgers_changed().await;
        let (catalog, member_events) = event(member_events, |e| match e {
            Event::Catalog { catalog, .. } if !catalog.ledgers.is_empty() => Some(catalog),
            _ => None,
        })
        .await;
        assert_eq!(catalog.ledgers, vec![ledger.info()]);
        member.clone().fetch(leader.endpoint.id(), id).await;
        wait_for("the member to get the entries", || {
            count(&member, &id) == 30
        })
        .await;
        let joined = member.host.library().get(&id).unwrap();
        assert_eq!(joined.info(), ledger.info());
        assert_eq!(
            joined
                .env()
                .config()
                .name_of(member.endpoint.id().as_bytes()),
            Some("Bea")
        );

        // what it adds reaches the leader, which remembers who handed it over
        let added = joined.env().add("k".into(), vec![], Some(1)).unwrap();
        member.sync(Some(id)).await;
        wait_for("the leader to get the entry", || count(&leader, &id) == 31).await;
        let history = ledger.env().history(added.id).unwrap();
        assert_eq!(history[0].from, prefix_of(&member.endpoint.id()));

        // the leader's new build and rule reach the member, which runs and enforces them
        let strict = COUNTER_WAT.replace("(i32.const 100)", "(i32.const 1)");
        let module = almanac::ModuleHash::of(strict.as_bytes());
        leader
            .host
            .library()
            .reconfigure(
                &id,
                |c| {
                    c.rule = "author.leader".into();
                    c.state = module;
                },
                almanac::testing::modules(strict.as_bytes()),
            )
            .unwrap();
        leader.ledgers_changed().await;
        let (report, _member_events) = event(member_events, |e| match e {
            Event::Followed { report, .. } => Some(report),
            _ => None,
        })
        .await;
        // the strict build skips all 31: the member's stands, made before the rule
        assert_eq!(report.failed.len(), 31);
        assert!(joined.env().settled().unwrap());
        assert_eq!(joined.modules(), ledger.modules());
        assert_eq!(joined.modules().len(), 1);
        assert_eq!(joined.config(), ledger.config());
        assert!(joined.env().add("k".into(), vec![], None).is_err());

        // whom isn't a member gets nothing, even asking for it
        tokio::spawn(outsider.clone().connect(ticket(&leader)));
        let (catalog, _outsider_events) = event(outsider_events, |e| match e {
            Event::Catalog { catalog, .. } => Some(catalog),
            _ => None,
        })
        .await;
        assert!(catalog.ledgers.is_empty());
        let conn = lock(&outsider.connections)
            .get(&leader.endpoint.id())
            .cloned()
            .unwrap();
        assert!(outsider.ask_ledger(&conn, id).await.is_err());
        let refused = outsider
            .ask::<Result<(), String>>(&conn, &Request::Sync { ledger: id })
            .await
            .unwrap();
        assert!(refused.is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn other_protocols_are_turned_away_quietly() {
        let (node, events, _dir) = node().await;
        let other = Endpoint::builder(presets::Minimal).bind().await.unwrap();
        let dialed = other.connect(local_addr(&node), b"other/sync/1").await;
        assert!(dialed.is_err());
        // the node's side of the handshake ends in a task of its own
        tokio::time::sleep(Duration::from_millis(300)).await;
        let errors: Vec<_> = events
            .try_iter()
            .filter_map(|e| match e {
                Event::Error(err) => Some(err),
                _ => None,
            })
            .collect();
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn finds_peers_on_the_local_network_by_ledger() {
        let (a, _a_events, _a) = node().await;
        let (b, b_events, _b) = node().await;
        let ledger = a.host.library().found("Counter", "", counter()).unwrap();
        for node in [&a, &b] {
            watch_mdns(node).unwrap();
            node.advertise().await;
        }
        let a_id = a.endpoint.id();
        let ((name, ledgers), _) = event(b_events, move |e| match e {
            Event::Discovered {
                peer,
                name,
                ledgers,
                ..
            } if peer == a_id => Some((name, ledgers)),
            _ => None,
        })
        .await;
        assert_eq!((name.as_str(), ledgers), ("Node", vec![ledger.id.short()]));
    }

    /// Where multicast only goes one way, the node that hears the other says hello.
    #[tokio::test(flavor = "multi_thread")]
    async fn those_found_hear_hello() {
        let (a, _a_events, _a) = node().await;
        let (b, b_events, _b) = node().await;
        let ledger = a.host.library().found("Counter", "", counter()).unwrap();
        // as if a heard b over mDNS, while b doesn't listen
        a.found(
            b.endpoint.id(),
            local_addr(&b),
            String::new(),
            Vec::new(),
            true,
        );
        let a_id = a.endpoint.id();
        let ((name, ledgers), b_events) = event(b_events, move |e| match e {
            Event::Discovered {
                peer,
                name,
                ledgers,
                ..
            } if peer == a_id => Some((name, ledgers)),
            _ => None,
        })
        .await;
        assert_eq!((name.as_str(), ledgers), ("Node", vec![ledger.id.short()]));
        // and dialing it by its id alone goes to where it said it is
        assert!(
            lock(&b.around)
                .get(&a_id)
                .is_some_and(|p| !p.addr.is_empty())
        );
        assert!(lock(&b.connections).is_empty());
        drop(b_events);
    }
}
