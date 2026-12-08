//! Keeps programs' logs in sync with peers over iroh.
//!
//! One endpoint serves any number of programs, each known by its [`ProgramId`]. A peer opens
//! a bidirectional stream for each thing it wants (a [`Request`]): the programs this node
//! offers it, a program's WASM, or a sync session of a program's entries. When two peers
//! connect, each asks for the other's catalog and syncs the programs they both have; programs
//! one of them lacks can be downloaded ([`Cmd::FetchWasm`]). Programs are synced again when
//! they change locally ([`Cmd::Sync`]) and every minute, and peers this node was asked to keep
//! ([`Cmd::Connect`]) are redialed whenever they're gone.
//!
//! Peers on the local network are found with mDNS, which also advertises the (short) ids of
//! the programs this node offers; with the `ble` feature, peers nearby are also reached over
//! Bluetooth Low Energy, which carries iroh's connections when there's no network at all.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
    str::FromStr,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

use iroh::{
    Endpoint, EndpointAddr, PublicKey, SecretKey, TransportAddr,
    address_lookup::UserData,
    endpoint::{Connection, RecvStream, SendStream, presets},
};
use iroh_tickets::endpoint::EndpointTicket;
use ribolita::{ApplyReport, Author, ModuleHash, ProgramId, Store};
use ribolita_common::entry::PeerPrefix;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::session::{SharedEnv, SyncStats, read_frame, sync_session, write_frame};

pub const ALPN: &[u8] = b"ribolita/sync/5";
const RESYNC_INTERVAL: Duration = Duration::from_secs(60);
/// How often the node's own address is refreshed, and BLE neighbours are looked at.
const WATCH_INTERVAL: Duration = Duration::from_secs(5);
/// Advertised (as mDNS user data) before the programs' short ids, comma-separated.
const ADVERT_PREFIX: &str = "rbl:";

/// A program a node offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramInfo {
    pub id: ProgramId,
    /// the build of it the node has
    pub module: ModuleHash,
    pub name: String,
    /// bytes of WASM
    pub size: u64,
}

/// What a peer asks for, first thing on a stream.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Request {
    /// the programs offered to it; answered with a `Vec<ProgramInfo>`
    Catalog,
    /// a program's WASM; answered with a `Result<serde_bytes::ByteBuf, String>`
    Wasm { program: ProgramId },
    /// a sync session of a program's entries; answered with a `Result<(), String>`, then the
    /// session's turns
    Sync {
        program: ProgramId,
        token: Option<String>,
    },
    /// the programs the sender offers changed: ask again; not answered
    CatalogChanged,
}

/// Decides which programs a node offers, and to whom.
pub trait Host: Send + Sync + 'static {
    type Store: Store + Send + Sync + 'static;

    /// The programs offered to `peer`: it may sync them and download them.
    fn catalog(&self, peer: &PublicKey) -> Vec<ProgramInfo>;

    /// The programs advertised to everyone around (by short id).
    fn advertised(&self) -> Vec<ProgramId> {
        Vec::new()
    }

    /// The environment of a program hosted here.
    fn env(&self, program: &ProgramId) -> Result<SharedEnv<Self::Store>, String>;

    /// A program's WASM.
    fn wasm(&self, program: &ProgramId) -> Result<Vec<u8>, String>;

    /// Whether `peer`, presenting `token`, may sync or download `program`. By default, if it's
    /// in the peer's catalog.
    fn authorize(
        &self,
        program: &ProgramId,
        peer: &PublicKey,
        token: Option<&str>,
    ) -> Result<(), String> {
        let _ = token;
        if self.catalog(peer).iter().any(|p| p.id == *program) {
            Ok(())
        } else {
            Err(format!("program {} isn't offered here", program.short()))
        }
    }

    /// Whether to talk to `peer` at all (e.g. it's not blocked).
    fn accept(&self, peer: &PublicKey) -> bool {
        let _ = peer;
        true
    }
}

/// Hosts a single program that any peer may sync, as devices of the same user do.
pub struct SingleProgram<S: Store + 'static> {
    pub info: ProgramInfo,
    pub wasm: Arc<Vec<u8>>,
    pub env: SharedEnv<S>,
}

impl<S: Store + Send + Sync + 'static> Host for SingleProgram<S> {
    type Store = S;

    fn catalog(&self, _: &PublicKey) -> Vec<ProgramInfo> {
        vec![self.info.clone()]
    }

    fn advertised(&self) -> Vec<ProgramId> {
        vec![self.info.id]
    }

    fn env(&self, program: &ProgramId) -> Result<SharedEnv<S>, String> {
        if *program == self.info.id {
            Ok(self.env.clone())
        } else {
            Err(format!("program {} isn't hosted here", program.short()))
        }
    }

    fn wasm(&self, program: &ProgramId) -> Result<Vec<u8>, String> {
        self.env(program)?;
        Ok(self.wasm.to_vec())
    }
}

/// How the node may reach peers besides the internet (iroh's relays and hole punching).
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// find peers on the local network, and advertise the programs offered to them
    pub mdns: bool,
    /// reach peers nearby over Bluetooth Low Energy (needs the `ble` feature)
    pub ble: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            mdns: true,
            ble: false,
        }
    }
}

pub enum Cmd {
    /// connect to a peer (a node id or a ticket) and keep connected to it, syncing what's
    /// shared; `tokens` are for programs it requires one for, as servers do
    Connect {
        peer: String,
        tokens: Vec<(ProgramId, String)>,
    },
    /// stop keeping a peer, and drop the connection to it
    Disconnect { peer: PublicKey },
    /// reconcile a program (or all of them) with every connected peer that has it, e.g. after
    /// a local change
    Sync { program: Option<ProgramId> },
    /// the programs offered changed: advertise them again, and tell connected peers
    ProgramsChanged,
    /// download a program's WASM from a peer
    FetchWasm { peer: PublicKey, program: ProgramId },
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
    /// what a connected peer offers
    Catalog {
        peer: PublicKey,
        programs: Vec<ProgramInfo>,
    },
    /// a peer around, with the short ids of the programs it advertises
    Discovered {
        peer: PublicKey,
        source: Source,
        programs: Vec<String>,
    },
    /// a peer isn't around anymore
    Lost {
        peer: PublicKey,
        source: Source,
    },
    /// a session finished; the entries it brought in have been applied
    Synced {
        peer: PublicKey,
        program: ProgramId,
        received: usize,
        sent: usize,
        report: ApplyReport,
    },
    /// a download asked for with [`Cmd::FetchWasm`] finished; the WASM is checked to be the
    /// build the peer's catalog lists
    Wasm {
        peer: PublicKey,
        program: ProgramId,
        result: Result<Vec<u8>, String>,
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
    tokens: HashMap<ProgramId, String>,
    /// what it offers, as of the last time it said
    catalog: Option<Vec<ProgramInfo>>,
}

struct Node<H: Host> {
    host: Arc<H>,
    endpoint: Endpoint,
    connections: Connections,
    peers: Arc<Mutex<HashMap<PublicKey, Peer>>>,
    /// programs being synced with a peer right now: no point in starting another session
    syncing: Arc<Mutex<HashSet<(PublicKey, ProgramId)>>>,
    events: mpsc::Sender<Event>,
}

impl<H: Host> Clone for Node<H> {
    fn clone(&self) -> Self {
        Node {
            host: self.host.clone(),
            endpoint: self.endpoint.clone(),
            connections: self.connections.clone(),
            peers: self.peers.clone(),
            syncing: self.syncing.clone(),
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

    /// Registers a connection, answers what the peer asks on it, and syncs what's shared.
    async fn serve(self, conn: Connection) {
        let peer = conn.remote_id();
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

    /// Asks a connected peer what it offers, and syncs the programs both have (and those it
    /// has a token for).
    async fn refresh(self, conn: Connection) {
        let peer = conn.remote_id();
        let catalog = match self.ask_catalog(&conn).await {
            Ok(catalog) => catalog,
            Err(err) => return self.error(format!("catalog of {}: {err:#}", peer.fmt_short())),
        };
        let tokens = {
            let mut peers = lock(&self.peers);
            let known = peers.entry(peer).or_default();
            known.catalog = Some(catalog.clone());
            known.tokens.clone()
        };
        self.emit(Event::Catalog {
            peer,
            programs: catalog.clone(),
        });
        let ours: HashSet<ProgramId> = match self.blocking(move |h| h.catalog(&peer)).await {
            Ok(ours) => ours.into_iter().map(|p| p.id).collect(),
            Err(err) => return self.error(format!("{err:#}")),
        };
        let mut programs: Vec<(ProgramId, Option<String>)> = catalog
            .iter()
            .map(|p| p.id)
            .filter(|id| ours.contains(id) && !tokens.contains_key(id))
            .map(|id| (id, None))
            .collect();
        programs.extend(tokens.into_iter().map(|(id, token)| (id, Some(token))));
        for (program, token) in programs {
            tokio::spawn(self.clone().sync_with(conn.clone(), program, token));
        }
    }

    async fn ask_catalog(&self, conn: &Connection) -> anyhow::Result<Vec<ProgramInfo>> {
        let (mut send, mut recv) = conn.open_bi().await?;
        write_frame(&mut send, &Request::Catalog).await?;
        send.finish().ok();
        read_frame(&mut recv)
            .await?
            .ok_or_else(|| anyhow::anyhow!("peer closed the stream"))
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
                    let catalog = self.blocking(move |h| h.catalog(&peer)).await?;
                    write_frame(&mut send, &catalog).await?;
                    send.finish().ok();
                }
                Request::Wasm { program } => {
                    let wasm = self
                        .blocking(move |h| {
                            h.authorize(&program, &peer, None)?;
                            h.wasm(&program)
                        })
                        .await?
                        .map(serde_bytes::ByteBuf::from);
                    write_frame(&mut send, &wasm).await?;
                    send.finish().ok();
                }
                Request::Sync { program, token } => {
                    let env = self
                        .blocking(move |h| {
                            h.authorize(&program, &peer, token.as_deref())?;
                            h.env(&program)
                        })
                        .await?;
                    let reply: Result<(), String> = env.as_ref().map(|_| ()).map_err(Clone::clone);
                    write_frame(&mut send, &reply).await?;
                    let env = match env {
                        Ok(env) => env,
                        Err(error) => {
                            send.finish().ok();
                            anyhow::bail!("refused to sync {}: {error}", program.short());
                        }
                    };
                    let stats = sync_session(&env, recv, send, false, prefix_of(&peer)).await?;
                    self.finish(peer, program, stats, env).await;
                }
                Request::CatalogChanged => {
                    send.finish().ok();
                    if let Some(conn) = conn {
                        self.clone().refresh(conn).await;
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

    /// Opens a sync session for `program` with a connected peer, unless one is going on.
    async fn sync_with(self, conn: Connection, program: ProgramId, token: Option<String>) {
        let peer = conn.remote_id();
        if !lock(&self.syncing).insert((peer, program)) {
            return;
        }
        let result = async {
            let env = self
                .blocking(move |h| h.env(&program))
                .await?
                .map_err(anyhow::Error::msg)?;
            let (mut send, mut recv) = conn.open_bi().await?;
            write_frame(&mut send, &Request::Sync { program, token }).await?;
            let reply = read_frame::<Result<(), String>>(&mut recv)
                .await?
                .ok_or_else(|| anyhow::anyhow!("peer closed the stream"))?;
            reply.map_err(|error| anyhow::anyhow!("peer refused: {error}"))?;
            let stats = sync_session(&env, recv, send, true, prefix_of(&peer)).await?;
            anyhow::Ok((stats, env))
        }
        .await;
        lock(&self.syncing).remove(&(peer, program));
        match result {
            Ok((stats, env)) => self.finish(peer, program, stats, env).await,
            Err(err) => self.error(format!(
                "syncing {} with {}: {err:#}",
                program.short(),
                peer.fmt_short()
            )),
        }
    }

    /// Applies what a session brought in.
    async fn finish(
        &self,
        peer: PublicKey,
        program: ProgramId,
        stats: SyncStats,
        env: SharedEnv<H::Store>,
    ) {
        let report = if stats.received == 0 {
            Ok(Ok(ApplyReport::default()))
        } else {
            tokio::task::spawn_blocking(move || lock(&env).catch_up()).await
        };
        match report {
            Ok(Ok(report)) => self.emit(Event::Synced {
                peer,
                program,
                received: stats.received,
                sent: stats.sent,
                report,
            }),
            Ok(Err(err)) => {
                self.error(format!("applying entries from {}: {err}", peer.fmt_short()))
            }
            Err(err) => self.error(format!("applying entries from {}: {err}", peer.fmt_short())),
        }
    }

    /// Syncs `program` (or everything) with the connected peers that have it, and redials the
    /// peers this node keeps.
    async fn sync(&self, program: Option<ProgramId>) {
        let peers = lock(&self.peers).clone();
        let connections = lock(&self.connections).clone();
        for (id, peer) in peers {
            match connections.get(&id) {
                // everything: ask again what it has, which may have changed
                Some(conn) if program.is_none() => {
                    tokio::spawn(self.clone().refresh(conn.clone()));
                }
                Some(conn) => {
                    let program = program.unwrap();
                    let token = peer.tokens.get(&program).cloned();
                    let has_it = peer
                        .catalog
                        .is_some_and(|c| c.iter().any(|p| p.id == program));
                    if token.is_some() || has_it {
                        tokio::spawn(self.clone().sync_with(conn.clone(), program, token));
                    }
                }
                // serving the new connection syncs what's shared
                None if peer.keep => {
                    let addr = peer.addr.unwrap_or_else(|| EndpointAddr::from(id));
                    tokio::spawn(self.clone().dial(addr));
                }
                None => {}
            }
        }
    }

    async fn dial(self, addr: EndpointAddr) {
        let peer = addr.id;
        match self.endpoint.connect(addr, ALPN).await {
            Ok(conn) => self.serve(conn).await,
            Err(err) => self.emit(Event::Unreachable {
                peer,
                error: err.to_string(),
            }),
        }
    }

    async fn connect(self, peer: String, tokens: Vec<(ProgramId, String)>) {
        let addr = match parse_addr(&peer) {
            Ok(addr) => addr,
            Err(err) => return self.error(format!("{err:#}")),
        };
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
            known.tokens.extend(tokens);
        }
        let existing = lock(&self.connections).get(&id).cloned();
        match existing {
            Some(conn) => self.refresh(conn).await,
            None => self.dial(addr).await,
        }
    }

    fn disconnect(&self, peer: PublicKey) {
        lock(&self.peers).remove(&peer);
        if let Some(conn) = lock(&self.connections).remove(&peer) {
            conn.close(0u32.into(), b"forgotten");
            self.emit(Event::PeerDisconnected(peer));
        }
    }

    async fn fetch_wasm(self, peer: PublicKey, program: ProgramId) {
        let result = async {
            let conn = match lock(&self.connections).get(&peer).cloned() {
                Some(conn) => conn,
                None => return Err("the peer isn't connected".to_string()),
            };
            let fetch = async {
                let (mut send, mut recv) = conn.open_bi().await?;
                write_frame(&mut send, &Request::Wasm { program }).await?;
                send.finish().ok();
                read_frame::<Result<serde_bytes::ByteBuf, String>>(&mut recv)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("peer closed the stream"))
            };
            let expected = lock(&self.peers)
                .get(&peer)
                .and_then(|p| p.catalog.as_ref()?.iter().find(|p| p.id == program))
                .map(|p| p.module)
                .ok_or_else(|| "the peer doesn't offer it".to_string())?;
            let wasm = fetch.await.map_err(|e| format!("{e:#}"))??.into_vec();
            if ModuleHash::of(&wasm) != expected {
                return Err("the peer sent a different program".into());
            }
            Ok(wasm)
        }
        .await;
        self.emit(Event::Wasm {
            peer,
            program,
            result,
        });
    }

    /// Advertises the programs offered, as many as fit.
    async fn advertise(&self) {
        let programs = match self.blocking(|h| h.advertised()).await {
            Ok(programs) => programs,
            Err(_) => return,
        };
        let mut advert = ADVERT_PREFIX.to_string();
        for (i, program) in programs.iter().enumerate() {
            let sep = if i == 0 { "" } else { "," };
            if advert.len() + sep.len() + ProgramId::SHORT_HEX_LEN > UserData::MAX_LENGTH {
                break;
            }
            advert.push_str(sep);
            advert.push_str(&program.short());
        }
        self.endpoint
            .set_user_data_for_address_lookup(UserData::try_from(advert).ok());
    }

    /// Tells connected peers the programs changed, so they ask again what's offered.
    async fn programs_changed(&self) {
        self.advertise().await;
        let connections = lock(&self.connections).clone();
        for conn in connections.into_values() {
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
                        "telling {} about programs: {err:#}",
                        conn.remote_id().fmt_short()
                    ));
                }
            });
        }
        self.sync(None).await;
    }
}

/// The short program ids in an advert, if it's one.
fn parse_advert(user_data: &str) -> Option<Vec<String>> {
    let list = user_data.strip_prefix(ADVERT_PREFIX)?;
    Some(
        list.split(',')
            .filter(|s| s.len() == ProgramId::SHORT_HEX_LEN)
            .map(str::to_string)
            .collect(),
    )
}

async fn bind(
    secret: SecretKey,
    options: Options,
    events: &mpsc::Sender<Event>,
) -> anyhow::Result<(Endpoint, Option<Ble>)> {
    #[allow(unused_mut)]
    let mut builder = Endpoint::builder(presets::N0)
        .secret_key(secret.clone())
        .alpns(vec![ALPN.to_vec()]);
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
                    let Some(programs) = endpoint_info
                        .data
                        .user_data()
                        .and_then(|d| parse_advert(&d.to_string()))
                    else {
                        // some other iroh app
                        continue;
                    };
                    let peer = endpoint_info.endpoint_id;
                    // dialing it later can go straight to its local addresses
                    if let Some(known) = lock(&node.peers).get_mut(&peer) {
                        known.addr = Some(endpoint_info.to_endpoint_addr());
                    }
                    node.emit(Event::Discovered {
                        peer,
                        source: Source::Mdns,
                        programs,
                    });
                }
                DiscoveryEvent::Expired { endpoint_id } => node.emit(Event::Lost {
                    peer: endpoint_id,
                    source: Source::Mdns,
                }),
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
                    programs: Vec::new(),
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
    let (endpoint, ble) = match bind(secret, options, &events).await {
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
        events,
    };
    serve_incoming(&node);
    node.advertise().await;
    if options.mdns
        && let Err(err) = watch_mdns(&node)
    {
        node.error(format!("local network discovery is unavailable: {err:#}"));
    }
    if let Some(ble) = ble {
        watch_ble(&node, ble);
    }

    // the first tick would fire right away, racing the commands sent on startup
    let first = tokio::time::Instant::now() + RESYNC_INTERVAL;
    let mut resync = tokio::time::interval_at(first, RESYNC_INTERVAL);
    let mut watch = tokio::time::interval(WATCH_INTERVAL);
    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => match cmd {
                Some(Cmd::Connect { peer, tokens }) => {
                    tokio::spawn(node.clone().connect(peer, tokens));
                }
                Some(Cmd::Disconnect { peer }) => node.disconnect(peer),
                Some(Cmd::Sync { program }) => node.sync(program).await,
                Some(Cmd::ProgramsChanged) => node.programs_changed().await,
                Some(Cmd::FetchWasm { peer, program }) => {
                    tokio::spawn(node.clone().fetch_wasm(peer, program));
                }
                None => break,
            },
            _ = resync.tick() => node.sync(None).await,
            _ = watch.tick() => *lock(&addr) = node.endpoint.addr(),
        }
    }
}

fn serve_incoming<H: Host>(node: &Node<H>) {
    let node = node.clone();
    tokio::spawn(async move {
        while let Some(incoming) = node.endpoint.accept().await {
            // handshake in its own task so one slow peer doesn't block the others
            let node = node.clone();
            tokio::spawn(async move {
                match incoming.await {
                    Ok(conn) => node.serve(conn).await,
                    Err(err) => node.error(format!("accept: {err}")),
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ribolita::{MemStore, Query, RunEnvironment, testing::COUNTER_WAT};
    use std::net::{Ipv4Addr, SocketAddr};

    fn env(peer: u8, entries: u64) -> SharedEnv<MemStore> {
        let mut env = RunEnvironment::new(
            std::path::Path::new(""),
            &program(0),
            Author::from_secret([peer; 32]),
        )
        .unwrap();
        for i in 0..entries {
            env.add("k".into(), vec![], Some(100 + i * 2 + peer as u64))
                .unwrap();
        }
        Arc::new(std::sync::Mutex::new(env))
    }

    /// The counter program, made different by a comment.
    fn program(n: u8) -> Vec<u8> {
        format!("{COUNTER_WAT};; {n}").into_bytes()
    }

    /// Tests know programs by the hash of their WASM.
    fn id(wasm: &[u8]) -> ProgramId {
        ProgramId(ModuleHash::of(wasm).0)
    }

    /// Programs by id; `open` is offered to everyone, `guarded` to no one, but synced with a
    /// token if `require_token`; `extra` is only offered.
    struct Programs {
        open: (Vec<u8>, SharedEnv<MemStore>),
        guarded: (Vec<u8>, SharedEnv<MemStore>),
        extra: Option<Vec<u8>>,
        require_token: bool,
    }

    fn info(wasm: &[u8], name: &str) -> ProgramInfo {
        ProgramInfo {
            id: id(wasm),
            module: ModuleHash::of(wasm),
            name: name.into(),
            size: wasm.len() as u64,
        }
    }

    impl Host for Programs {
        type Store = MemStore;

        fn catalog(&self, _: &PublicKey) -> Vec<ProgramInfo> {
            let mut catalog = vec![info(&self.open.0, "open")];
            if !self.require_token {
                catalog.push(info(&self.guarded.0, "guarded"));
            }
            catalog.extend(self.extra.iter().map(|w| info(w, "extra")));
            catalog
        }

        fn advertised(&self) -> Vec<ProgramId> {
            vec![id(&self.open.0)]
        }

        fn env(&self, program: &ProgramId) -> Result<SharedEnv<MemStore>, String> {
            match program {
                p if *p == id(&self.open.0) => Ok(self.open.1.clone()),
                p if *p == id(&self.guarded.0) => Ok(self.guarded.1.clone()),
                _ => Err("unknown program".into()),
            }
        }

        fn wasm(&self, program: &ProgramId) -> Result<Vec<u8>, String> {
            self.extra
                .clone()
                .filter(|w| id(w) == *program)
                .ok_or_else(|| "unknown program".into())
        }

        fn authorize(
            &self,
            program: &ProgramId,
            _: &PublicKey,
            token: Option<&str>,
        ) -> Result<(), String> {
            let guarded = *program == id(&self.guarded.0);
            if guarded && self.require_token && token != Some("secret") {
                return Err("bad token".into());
            }
            Ok(())
        }
    }

    async fn node<H: Host>(host: H) -> (Node<H>, mpsc::Receiver<Event>) {
        let endpoint = Endpoint::builder(presets::Minimal)
            .secret_key(SecretKey::generate())
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await
            .unwrap();
        let (events, rx) = mpsc::channel();
        let node = Node {
            host: Arc::new(host),
            endpoint,
            connections: Arc::default(),
            peers: Arc::default(),
            syncing: Arc::default(),
            events,
        };
        serve_incoming(&node);
        (node, rx)
    }

    fn count(env: &SharedEnv<MemStore>) -> usize {
        env.lock().unwrap().entries(Query::ALL).unwrap().len()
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
            parse_advert("rbl:0123456789abcdef,bad,fedcba9876543210"),
            Some(vec!["0123456789abcdef".into(), "fedcba9876543210".into()])
        );
        assert_eq!(parse_advert("something else"), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn syncs_shared_programs_over_iroh() {
        let (open, guarded, extra) = (program(1), program(2), program(3));
        let (server_open, server_guarded) = (env(1, 30), env(1, 5));
        let (server, _server_events) = node(Programs {
            open: (open.clone(), server_open.clone()),
            guarded: (guarded.clone(), server_guarded.clone()),
            extra: Some(extra.clone()),
            require_token: true,
        })
        .await;
        let (device_open, device_guarded) = (env(2, 40), env(2, 3));
        let (device, device_events) = node(Programs {
            open: (open.clone(), device_open.clone()),
            guarded: (guarded.clone(), device_guarded.clone()),
            extra: None,
            require_token: false,
        })
        .await;

        // the device dials the server by ticket, as there's no discovery in tests
        let port = server.endpoint.bound_sockets()[0].port();
        let addr = EndpointAddr::from(server.endpoint.id())
            .with_ip_addr(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port));
        let ticket = EndpointTicket::new(addr).to_string();
        let server_id = server.endpoint.id();
        tokio::spawn(device.clone().connect(ticket.clone(), vec![]));

        // the device learns what the server has
        let (catalog, device_events) = event(device_events, |e| match e {
            Event::Catalog { programs, .. } => Some(programs),
            _ => None,
        })
        .await;
        assert_eq!(catalog.len(), 2);

        // the shared program syncs, the guarded one isn't offered without a token
        wait_for("the open program to sync", || {
            count(&server_open) == 70 && count(&device_open) == 70
        })
        .await;
        wait_for("both to apply", || {
            server_open.lock().unwrap().state_json("c").unwrap() == 70
                && device_open.lock().unwrap().state_json("c").unwrap() == 70
        })
        .await;
        assert_eq!(
            server_open.lock().unwrap().state_json("").unwrap(),
            device_open.lock().unwrap().state_json("").unwrap()
        );
        assert_eq!((count(&server_guarded), count(&device_guarded)), (5, 3));
        // entries remember who handed them over
        let received = device_open.lock().unwrap().entries(Query::ALL).unwrap();
        let from_server = received
            .iter()
            .find(|e| e.author == PeerPrefix([1; 8]))
            .unwrap();
        let history = device_open.lock().unwrap().history(from_server.id).unwrap();
        assert_eq!(history[0].from, prefix_of(&server_id));

        // a program only the server has can be downloaded
        device.clone().fetch_wasm(server_id, id(&extra)).await;
        let (wasm, device_events) = event(device_events, |e| match e {
            Event::Wasm { result, .. } => Some(result),
            _ => None,
        })
        .await;
        assert_eq!(wasm.unwrap(), extra);

        // with a token the guarded program syncs too; and changes made on the server are
        // pushed back
        let guarded_id = id(&guarded);
        tokio::spawn(
            device
                .clone()
                .connect(ticket, vec![(guarded_id, "secret".into())]),
        );
        wait_for("the guarded program to sync", || {
            count(&server_guarded) == 8 && count(&device_guarded) == 8
        })
        .await;
        server_guarded
            .lock()
            .unwrap()
            .add("k".into(), vec![], Some(1))
            .unwrap();
        wait_for("the server to know the device has it", || {
            server.knows(device.endpoint.id(), guarded_id)
        })
        .await;
        server.sync(Some(guarded_id)).await;
        wait_for("the server's change to reach the device", || {
            count(&device_guarded) == 9
        })
        .await;
        drop(device_events);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn finds_peers_on_the_local_network_by_program() {
        let host = || Programs {
            open: (program(1), env(1, 0)),
            guarded: (program(2), env(1, 0)),
            extra: None,
            require_token: false,
        };
        let (a, _a_events) = node(host()).await;
        let (b, b_events) = node(host()).await;
        for node in [&a, &b] {
            watch_mdns(node).unwrap();
            node.advertise().await;
        }
        let a_id = a.endpoint.id();
        let (programs, _) = event(b_events, move |e| match e {
            Event::Discovered { peer, programs, .. } if peer == a_id => Some(programs),
            _ => None,
        })
        .await;
        assert_eq!(programs, vec![id(&program(1)).short()]);
    }

    impl<H: Host> Node<H> {
        /// whether this node knows `peer` has `program`, or a token for it
        fn knows(&self, peer: PublicKey, program: ProgramId) -> bool {
            lock(&self.peers).get(&peer).is_some_and(|p| {
                p.tokens.contains_key(&program)
                    || p.catalog
                        .as_ref()
                        .is_some_and(|c| c.iter().any(|i| i.id == program))
            })
        }
    }
}
