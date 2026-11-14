//! Everything the Ribolita app does, behind the interface its UI calls. It holds any number of programs (one is built in, see `build.rs`; others are
//! imported from files or downloaded from peers), runs the UI of the one selected, resolving
//! the hypereffect elements it sends into widgets for the UI to draw, and keeps every program's
//! log in sync with the peers that have the same program. The UI draws [`AppView`]s and the
//! other views, and reports what the user does with [`RibolitaApp::input`] and the rest.

mod engine;
mod library;
mod peers;
pub mod view;

pub use engine::Engine;
pub use library::{Env, Library, Program};
pub use view::{Input, UiView, Widget};

use iroh::PublicKey;
use library::lock;
use peers::{PeerBook, SourceKind};
use ribolita::{ProgramHash, Query, RedbStore, RunError, entry_values, now_secs};
use ribolita_common::entry::{EntryId, PeerPrefix, StoredEntry};
use ribolita_common::{rmp_json, ui::EntryValues};
use ribolita_node::{
    SharedEnv,
    net::{self, Host, ProgramInfo},
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
};

include!(concat!(env!("OUT_DIR"), "/embedded.rs"));

/// Something went wrong; the exception's message says what.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    Failed(String),
}

impl From<anyhow::Error> for AppError {
    fn from(err: anyhow::Error) -> Self {
        AppError::Failed(format!("{err:#}"))
    }
}

impl From<RunError> for AppError {
    fn from(err: RunError) -> Self {
        match err {
            RunError::Rejected(reason) => AppError::Failed(format!("The program says: {reason}")),
            err => AppError::Failed(err.to_string()),
        }
    }
}

fn failed(msg: impl Into<String>) -> AppError {
    AppError::Failed(msg.into())
}

/// Told when the app's views changed on their own: the state changed, peers came and went, a
/// program arrived. It should fetch the views again soon, on its UI thread; it's called from
/// others.
pub trait AppListener: Send + Sync {
    fn changed(&self);
}

impl<F: Fn() + Send + Sync> AppListener for F {
    fn changed(&self) {
        self()
    }
}

/// What the program screen draws.
#[derive(Clone, Debug, PartialEq)]
pub struct AppView {
    /// the selected program's name and hash, if there's any
    pub program: Option<String>,
    pub program_hash: Option<String>,
    /// its elements
    pub ui: UiView,
    /// what went wrong lately, if anything
    pub status: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProgramView {
    pub hash: String,
    /// the first 16 hex digits of the hash
    pub short: String,
    pub name: String,
    /// bytes of WASM
    pub size: u64,
    pub selected: bool,
    pub has_ui: bool,
    /// live entries
    pub entries: u64,
}

/// An entry as the raw log shows it: its newest version.
#[derive(Clone, Debug, PartialEq)]
pub struct EntryView {
    pub id: String,
    /// when the event happened, in seconds since the unix epoch
    pub when: u64,
    /// the same, as local time
    pub when_text: String,
    pub kind: String,
    /// as JSON: an object, or a list of `[key, value]` pairs when keys repeat
    pub values: String,
    /// when the newest version was published, as local time
    pub published_text: String,
    pub versions: u32,
    /// the newest version deletes it
    pub deleted: bool,
    /// why the program rejected it, in which case it has no effect
    pub failure: Option<String>,
    /// who made the newest version (a peer's key prefix), and whether that's this device
    pub author: String,
    pub author_is_me: bool,
}

/// One version of an entry.
#[derive(Clone, Debug, PartialEq)]
pub struct VersionView {
    /// identifies the version, to revert to it
    pub key: String,
    /// its place among the entry's versions, from 0 for the oldest
    pub number: u32,
    /// when it was published, as local time
    pub published_text: String,
    pub kind: String,
    pub values: String,
    pub deleted: bool,
    pub author: String,
    pub author_is_me: bool,
    /// the peer it was received from (this device for the versions made here)
    pub from: String,
    pub from_is_me: bool,
    pub stored_text: String,
    /// it's the entry (the newest version)
    pub current: bool,
}

/// The peers screen.
#[derive(Clone, Debug, PartialEq)]
pub struct PeersView {
    /// this device's id, and a ticket with its addresses too, which others can connect to
    pub node_id: String,
    pub ticket: String,
    /// the ticket as a QR code
    pub qr: QrView,
    pub known: Vec<PeerView>,
    /// peers around that aren't known
    pub nearby: Vec<NearbyView>,
    pub bluetooth: bool,
    /// what happened lately, newest first
    pub log: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QrView {
    /// modules per side
    pub size: u32,
    /// row by row, dark ones true
    pub modules: Vec<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PeerView {
    pub id: String,
    /// a few characters of the id
    pub short: String,
    pub label: String,
    pub connected: bool,
    /// how the connection goes: "direct", "relay", "bluetooth", or "" when unknown
    pub via: String,
    /// where it was seen around: "local network", "bluetooth"
    pub around: Vec<String>,
    /// the names of the programs it has too, which sync
    pub shared: Vec<String>,
    /// the programs it has that this device doesn't
    pub offers: Vec<OfferView>,
    /// kept connected (the user added it)
    pub kept: bool,
    pub blocked: bool,
    pub last_sync: String,
    /// why it couldn't be reached, last time it wasn't
    pub problem: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OfferView {
    pub hash: String,
    pub name: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NearbyView {
    pub id: String,
    pub short: String,
    pub around: Vec<String>,
    /// the names of the programs it advertises that this device has too
    pub shared: Vec<String>,
    /// how many others it advertises
    pub others: u32,
}

/// The programs and peers, as the node sees them.
struct AppHost {
    library: Arc<Library>,
    book: Arc<Mutex<PeerBook>>,
}

impl Host for AppHost {
    type Store = RedbStore;

    fn catalog(&self, peer: &PublicKey) -> Vec<ProgramInfo> {
        if lock(&self.book).is_blocked(peer) {
            return Vec::new();
        }
        self.library.list().iter().map(|p| info(p)).collect()
    }

    fn advertised(&self) -> Vec<ProgramHash> {
        self.library.list().iter().map(|p| p.hash).collect()
    }

    fn env(&self, program: &ProgramHash) -> Result<SharedEnv<RedbStore>, String> {
        self.library
            .get(program)
            .map(|p| p.env.clone())
            .ok_or_else(|| format!("program {} isn't here", program.short()))
    }

    fn wasm(&self, program: &ProgramHash) -> Result<Vec<u8>, String> {
        self.library
            .get(program)
            .map(|p| p.wasm.to_vec())
            .ok_or_else(|| format!("program {} isn't here", program.short()))
    }

    fn accept(&self, peer: &PublicKey) -> bool {
        !lock(&self.book).is_blocked(peer)
    }
}

fn info(program: &Program) -> ProgramInfo {
    ProgramInfo {
        hash: program.hash,
        name: program.name(),
        size: program.wasm.len() as u64,
    }
}

/// The selected program, and its UI running.
struct Current {
    program: Arc<Program>,
    engine: Arc<Engine<RedbStore>>,
}

struct Shared {
    data_dir: PathBuf,
    library: Arc<Library>,
    book: Arc<Mutex<PeerBook>>,
    node: net::Handle,
    me: PeerPrefix,
    bluetooth: bool,
    current: Mutex<Option<Current>>,
    status: Mutex<String>,
    listener: Arc<dyn AppListener>,
}

impl Shared {
    fn set_status(&self, status: impl Into<String>) {
        *lock(&self.status) = status.into();
    }

    fn cmd(&self, cmd: net::Cmd) -> Result<(), AppError> {
        self.node
            .cmd_tx
            .send(cmd)
            .map_err(|_| failed("The sync node is gone."))
    }

    fn current(&self) -> Option<(Arc<Program>, Arc<Engine<RedbStore>>)> {
        lock(&self.current)
            .as_ref()
            .map(|c| (c.program.clone(), c.engine.clone()))
    }

    fn current_program(&self) -> Result<Arc<Program>, AppError> {
        self.current()
            .map(|(program, _)| program)
            .ok_or_else(|| failed("There's no program."))
    }

    /// Runs `program`'s UI (dropping the one running), or nothing.
    fn select(self: &Arc<Self>, program: Option<Arc<Program>>) {
        let current = program.map(|program| {
            let hash = program.hash;
            let node = self.node.cmd_tx.clone();
            let listener = self.listener.clone();
            let engine = Engine::start(
                program.env.clone(),
                move || {
                    node.send(net::Cmd::Sync {
                        program: Some(hash),
                    })
                    .ok();
                },
                move || listener.changed(),
            );
            std::fs::write(self.data_dir.join("selected"), hash.to_hex()).ok();
            Current { program, engine }
        });
        *lock(&self.current) = current;
        self.set_status("");
    }

    /// The state of `program` changed besides through its UI: it redraws, and peers hear.
    fn changed_entries(&self, program: &ProgramHash, local: bool) {
        if let Some((current, engine)) = self.current()
            && current.hash == *program
        {
            engine.state_changed();
        }
        if local {
            self.cmd(net::Cmd::Sync {
                program: Some(*program),
            })
            .ok();
        }
    }

    fn install(self: &Arc<Self>, name: &str, wasm: Vec<u8>) -> Result<Arc<Program>, AppError> {
        let had_any = !self.library.list().is_empty();
        let program = self.library.install(name, wasm)?;
        self.cmd(net::Cmd::ProgramsChanged).ok();
        if !had_any {
            self.select(Some(program.clone()));
        }
        Ok(program)
    }
}

pub struct RibolitaApp {
    shared: Arc<Shared>,
}

impl RibolitaApp {
    /// Opens the app's data (under `data_dir`, or the platform's place for it), with the
    /// built-in program installed, and starts the selected program's UI and the sync node.
    /// With `bluetooth`, peers nearby are reached over Bluetooth too, when the build has it
    /// (on Android, blew must have the JVM, with the permissions granted).
    pub fn open(
        data_dir: Option<String>,
        bluetooth: bool,
        listener: Arc<dyn AppListener>,
    ) -> Result<Arc<Self>, AppError> {
        let data_dir = data_dir.map(PathBuf::from).unwrap_or_else(default_data_dir);
        let secret = net::load_or_create_secret(&data_dir)?;
        let me = net::prefix_of(&secret.public());
        let (library, problems) = Library::open(&data_dir.join("programs"), me)?;
        let library = Arc::new(library);
        let book = Arc::new(Mutex::new(PeerBook::open(data_dir.join("peers.json"))?));
        for problem in problems {
            lock(&book).note(problem);
        }
        install_builtin(&data_dir, &library)?;

        let bluetooth = bluetooth && cfg!(feature = "ble");
        let options = net::Options {
            mdns: true,
            ble: bluetooth,
        };
        let host = AppHost {
            library: library.clone(),
            book: book.clone(),
        };
        let (node, events) = net::spawn(host, secret, options);
        let shared = Arc::new(Shared {
            data_dir: data_dir.clone(),
            library: library.clone(),
            book: book.clone(),
            node,
            me,
            bluetooth,
            current: Mutex::new(None),
            status: Mutex::new(String::new()),
            listener,
        });

        let selected = std::fs::read_to_string(data_dir.join("selected"))
            .ok()
            .and_then(|s| s.trim().parse::<ProgramHash>().ok())
            .and_then(|hash| library.get(&hash))
            .or_else(|| library.get(&ProgramHash::of(WASM)))
            .or_else(|| library.list().into_iter().next());
        shared.select(selected);

        for peer in lock(&book).saved.iter().filter(|p| p.dial && !p.blocked) {
            let addr = peer.addr.clone().unwrap_or_else(|| peer.id.to_string());
            shared.cmd(net::Cmd::Connect {
                peer: addr,
                tokens: Vec::new(),
            })?;
        }
        {
            let shared = shared.clone();
            thread::Builder::new()
                .name("node-events".into())
                .spawn(move || handle_node_events(events, &shared))
                .map_err(anyhow::Error::from)?;
        }
        Ok(Arc::new(RibolitaApp { shared }))
    }

    /// The name of the program built in.
    pub fn program_name(&self) -> String {
        PROGRAM_NAME.to_string()
    }

    pub fn view(&self) -> AppView {
        match self.shared.current() {
            Some((program, engine)) => {
                let (ui, status) = engine.view();
                let own = lock(&self.shared.status).clone();
                AppView {
                    program: Some(program.name()),
                    program_hash: Some(program.hash.to_hex()),
                    ui,
                    status: if own.is_empty() { status } else { own },
                }
            }
            None => AppView {
                program: None,
                program_hash: None,
                ui: UiView {
                    root: Vec::new(),
                    elements: Default::default(),
                },
                status: "There's no program yet: import one, or get one from a peer.".into(),
            },
        }
    }

    /// What the user did with the element `id`. Fetch the view again afterwards.
    pub fn input(&self, id: String, input: Input) {
        if let Some((_, engine)) = self.shared.current() {
            engine.input(&id, input);
        }
    }

    // programs

    pub fn programs(&self) -> Vec<ProgramView> {
        let current = self.shared.current().map(|(p, _)| p.hash);
        self.shared
            .library
            .list()
            .iter()
            .map(|p| self.program_view(p, Some(p.hash) == current))
            .collect()
    }

    pub fn select_program(&self, hash: String) -> Result<(), AppError> {
        let program = self.program(&hash)?;
        self.shared.select(Some(program));
        Ok(())
    }

    /// Adds a program from its WASM (e.g. a file the user picked). Returns its hash.
    pub fn import_program(&self, name: String, wasm: Vec<u8>) -> Result<String, AppError> {
        let program = self
            .shared
            .install(&name, wasm)
            .map_err(|e| failed(format!("That isn't a program that runs here: {e}")))?;
        Ok(program.hash.to_hex())
    }

    pub fn rename_program(&self, hash: String, name: String) -> Result<(), AppError> {
        self.shared.library.rename(&parse_hash(&hash)?, &name)?;
        self.shared.cmd(net::Cmd::ProgramsChanged)
    }

    /// Drops a program, with its entries and state: they stay on the peers that have them.
    pub fn remove_program(&self, hash: String) -> Result<(), AppError> {
        let hash = parse_hash(&hash)?;
        let was_current = self.shared.current().is_some_and(|(p, _)| p.hash == hash);
        if was_current {
            self.shared.select(None);
        }
        self.shared.library.remove(&hash)?;
        if was_current {
            self.shared
                .select(self.shared.library.list().into_iter().next());
        }
        self.shared.cmd(net::Cmd::ProgramsChanged)
    }

    /// Downloads a program a peer offers. It shows up in [`Self::programs`] once it's here.
    pub fn fetch_program(&self, peer: String, hash: String) -> Result<(), AppError> {
        self.shared.cmd(net::Cmd::FetchWasm {
            peer: parse_peer(&peer)?,
            program: parse_hash(&hash)?,
        })
    }

    // entries of the selected program

    /// The newest `limit` entries, newest first, deleted ones included.
    pub fn entries(&self, limit: u32) -> Result<Vec<EntryView>, AppError> {
        let program = self.shared.current_program()?;
        let raw = program.env().raw_entries(Query::ByTime {
            since: None,
            until: None,
            limit: Some(limit as usize),
        })?;
        Ok(raw
            .into_iter()
            .rev()
            .map(|raw| {
                let entry = raw.current.entry;
                EntryView {
                    id: entry.id.to_string(),
                    when: entry.when(),
                    when_text: local_time(entry.when()),
                    values: values_json(&entry.values),
                    kind: entry.kind,
                    published_text: local_time(entry.version.secs()),
                    versions: raw.versions as u32,
                    deleted: entry.void,
                    failure: raw.failure,
                    author: entry.author.to_hex(),
                    author_is_me: entry.author == self.shared.me,
                }
            })
            .collect())
    }

    /// Every version of an entry, newest first.
    pub fn history(&self, id: String) -> Result<Vec<VersionView>, AppError> {
        let program = self.shared.current_program()?;
        let versions = program.env().history(parse_id(&id)?)?;
        let newest = versions.len().saturating_sub(1);
        Ok(versions
            .into_iter()
            .enumerate()
            .map(|(i, stored)| self.version_view(stored, i as u32, i == newest))
            .rev()
            .collect())
    }

    /// Changes an entry (by adding a version of it). `values` are JSON, as [`EntryView`] has
    /// them. Fails if the program rejects the change.
    pub fn edit_entry(&self, id: String, kind: String, values: String) -> Result<(), AppError> {
        let program = self.shared.current_program()?;
        let values: EntryValues = serde_json::from_str(if values.trim().is_empty() {
            "{}"
        } else {
            &values
        })
        .map_err(|e| failed(format!("The values aren't valid JSON: {e}")))?;
        let kind = kind.trim().to_string();
        if kind.is_empty() {
            return Err(failed("The kind can't be empty."));
        }
        program
            .env()
            .edit(parse_id(&id)?, kind, entry_values(&values))?;
        self.shared.changed_entries(&program.hash, true);
        Ok(())
    }

    /// Deletes an entry (by adding a void version of it).
    pub fn delete_entry(&self, id: String) -> Result<(), AppError> {
        let program = self.shared.current_program()?;
        program.env().delete(parse_id(&id)?)?;
        self.shared.changed_entries(&program.hash, true);
        Ok(())
    }

    /// Makes an older version the entry again (by adding a version with its contents).
    pub fn revert_entry(&self, id: String, version: String) -> Result<(), AppError> {
        let program = self.shared.current_program()?;
        let key = ribolita_common::entry::from_hex(&version)
            .ok_or_else(|| failed("That's not a version."))?;
        program.env().revert(parse_id(&id)?, &key)?;
        self.shared.changed_entries(&program.hash, true);
        Ok(())
    }

    // peers

    pub fn peers(&self) -> PeersView {
        let shared = &self.shared;
        let ticket = shared.node.ticket();
        let connected = shared.node.connected();
        let names = |shorts: &[String]| -> (Vec<String>, u32) {
            let programs = shared.library.list();
            let mut shared_names = Vec::new();
            let mut others = 0;
            for short in shorts {
                match programs.iter().find(|p| p.hash.short() == *short) {
                    Some(p) => shared_names.push(p.name()),
                    None => others += 1,
                }
            }
            (shared_names, others)
        };
        let book = lock(&shared.book);
        let around = |id: &PublicKey| -> Vec<String> {
            let mut around: Vec<String> = book
                .nearby
                .get(id)
                .into_iter()
                .flat_map(|n| n.sources.iter())
                .map(|s| match s {
                    SourceKind::LocalNetwork => "local network".to_string(),
                    SourceKind::Bluetooth => "bluetooth".to_string(),
                })
                .collect();
            around.sort();
            around
        };

        let mut known: Vec<PeerView> = book
            .saved
            .iter()
            .map(|peer| {
                let via = connected.get(&peer.id);
                let shared_programs: Vec<String> = book
                    .catalogs
                    .get(&peer.id)
                    .into_iter()
                    .flatten()
                    .filter_map(|p| shared.library.get(&p.hash).map(|p| p.name()))
                    .collect();
                PeerView {
                    id: peer.id.to_string(),
                    short: peer.id.fmt_short().to_string(),
                    label: peer.label.clone(),
                    connected: via.is_some(),
                    via: match via {
                        Some(Some(net::Via::Direct)) => "direct",
                        Some(Some(net::Via::Relay)) => "relay",
                        Some(Some(net::Via::Bluetooth)) => "bluetooth",
                        _ => "",
                    }
                    .into(),
                    around: around(&peer.id),
                    shared: shared_programs,
                    offers: book
                        .offers(&peer.id, |h| shared.library.contains(h))
                        .into_iter()
                        .map(|p| OfferView {
                            hash: p.hash.to_hex(),
                            name: p.name,
                            size: p.size,
                        })
                        .collect(),
                    kept: peer.dial,
                    blocked: peer.blocked,
                    last_sync: book
                        .last_sync
                        .get(&peer.id)
                        .map(|t| local_time(*t))
                        .unwrap_or_default(),
                    problem: book.problems.get(&peer.id).cloned().unwrap_or_default(),
                }
            })
            .collect();
        known.sort_by_key(|p| (!p.connected, p.blocked, p.label.is_empty(), p.label.clone()));

        let mut nearby: Vec<NearbyView> = book
            .nearby
            .iter()
            .filter(|(id, _)| book.get(id).is_none())
            .map(|(id, found)| {
                let (shared_names, others) = names(&found.programs);
                NearbyView {
                    id: id.to_string(),
                    short: id.fmt_short().to_string(),
                    around: around(id),
                    shared: shared_names,
                    others,
                }
            })
            .collect();
        nearby.sort_by_key(|n| (n.shared.is_empty(), n.id.clone()));

        PeersView {
            node_id: shared.node.node_id.to_string(),
            qr: qr(&ticket),
            ticket,
            known,
            nearby,
            bluetooth: shared.bluetooth,
            log: book.log.iter().cloned().collect(),
        }
    }

    /// Adds a peer by its ticket or node id (or one found around), and keeps it connected,
    /// syncing the programs both have. Servers want a program's API key as `token`.
    pub fn add_peer(
        &self,
        address: String,
        label: String,
        token: Option<String>,
    ) -> Result<(), AppError> {
        let address = address.trim().to_string();
        if address.is_empty() {
            return Err(failed("Which peer? Enter its ticket or node id."));
        }
        let addr = net::parse_addr(&address)?;
        if addr.id == self.shared.node.node_id {
            return Err(failed("That's this device."));
        }
        let ticket = (address != addr.id.to_string()).then_some(address.clone());
        lock(&self.shared.book).add(addr.id, ticket, &label)?;
        let tokens = match token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
        {
            Some(token) => {
                let program = self.shared.current_program()?;
                vec![(program.hash, token)]
            }
            None => Vec::new(),
        };
        self.shared.cmd(net::Cmd::Connect {
            peer: address,
            tokens,
        })
    }

    pub fn rename_peer(&self, id: String, label: String) -> Result<(), AppError> {
        Ok(lock(&self.shared.book).rename(&parse_peer(&id)?, &label)?)
    }

    /// Forgets a peer and drops the connection to it. It can connect again (block it to keep
    /// it away).
    pub fn forget_peer(&self, id: String) -> Result<(), AppError> {
        let peer = parse_peer(&id)?;
        lock(&self.shared.book).forget(&peer)?;
        self.shared.cmd(net::Cmd::Disconnect { peer })
    }

    /// A blocked peer can't connect, nor sync anything.
    pub fn block_peer(&self, id: String, blocked: bool) -> Result<(), AppError> {
        let peer = parse_peer(&id)?;
        lock(&self.shared.book).set_blocked(peer, blocked)?;
        if blocked {
            self.shared.cmd(net::Cmd::Disconnect { peer })
        } else {
            Ok(())
        }
    }

    /// Syncs every program with every peer now, redialing those that are gone.
    pub fn sync_now(&self) -> Result<(), AppError> {
        self.shared.cmd(net::Cmd::Sync { program: None })
    }
}

impl RibolitaApp {
    fn program(&self, hash: &str) -> Result<Arc<Program>, AppError> {
        self.shared
            .library
            .get(&parse_hash(hash)?)
            .ok_or_else(|| failed("That program isn't here anymore."))
    }

    fn program_view(&self, program: &Program, selected: bool) -> ProgramView {
        let (has_ui, entries) = {
            let env = program.env();
            (
                env.has_ui(),
                env.entries(Query::ALL).map_or(0, |e| e.len() as u64),
            )
        };
        ProgramView {
            hash: program.hash.to_hex(),
            short: program.hash.short(),
            name: program.name(),
            size: program.wasm.len() as u64,
            selected,
            has_ui,
            entries,
        }
    }

    fn version_view(&self, stored: StoredEntry, number: u32, current: bool) -> VersionView {
        let me = self.shared.me;
        let StoredEntry {
            entry,
            from,
            stored_at,
        } = stored;
        VersionView {
            key: ribolita_common::entry::to_hex(&entry.version_key()),
            number,
            published_text: local_time(entry.version.secs()),
            values: values_json(&entry.values),
            kind: entry.kind,
            deleted: entry.void,
            author: entry.author.to_hex(),
            author_is_me: entry.author == me,
            from: from.to_hex(),
            from_is_me: from == me,
            stored_text: local_time(stored_at),
            current,
        }
    }
}

/// Installs the built-in program the first time this build runs, so that removing it sticks.
fn install_builtin(data_dir: &Path, library: &Library) -> anyhow::Result<()> {
    let hash = ProgramHash::of(WASM).to_hex();
    let marker = data_dir.join("builtin");
    let installed = std::fs::read_to_string(&marker).unwrap_or_default();
    if installed.lines().any(|line| line.trim() == hash) {
        return Ok(());
    }
    library.install(PROGRAM_NAME, WASM.to_vec())?;
    std::fs::write(&marker, format!("{installed}{hash}\n"))?;
    Ok(())
}

/// Keeps the peer book, redraws when entries arrive, and installs downloaded programs.
fn handle_node_events(events: mpsc::Receiver<net::Event>, shared: &Arc<Shared>) {
    let book = || lock(&shared.book);
    for event in events {
        match event {
            net::Event::Synced {
                peer,
                program,
                received,
                sent,
                report,
            } => {
                let mut book = book();
                book.last_sync.insert(peer, now_secs());
                if received > 0 || sent > 0 {
                    book.note(format!(
                        "synced {}: {received} in, {sent} out with {}",
                        name_of(shared, &program),
                        peer.fmt_short()
                    ));
                }
                for (id, err) in &report.failed {
                    book.note(format!(
                        "entry {id} from {} is invalid: {err}",
                        peer.fmt_short()
                    ));
                }
                drop(book);
                if received > 0 {
                    shared.changed_entries(&program, false);
                }
            }
            net::Event::PeerConnected(peer) => {
                let mut book = book();
                book.problems.remove(&peer);
                if let Err(err) = book.met(peer) {
                    book.note(format!("couldn't save peers: {err:#}"));
                }
            }
            net::Event::PeerDisconnected(peer) => {
                book().catalogs.remove(&peer);
            }
            net::Event::Unreachable { peer, error } => {
                book().problems.insert(peer, error);
            }
            net::Event::Catalog { peer, programs } => {
                book().catalogs.insert(peer, programs);
            }
            net::Event::Discovered {
                peer,
                source,
                programs,
            } => {
                let mut book = book();
                let found = book.nearby.entry(peer).or_default();
                found.sources.insert(source.into());
                if source == net::Source::Mdns {
                    found.programs = programs;
                }
            }
            net::Event::Lost { peer, source } => {
                let mut book = book();
                if let Some(found) = book.nearby.get_mut(&peer) {
                    found.sources.remove(&source.into());
                    if found.sources.is_empty() {
                        book.nearby.remove(&peer);
                    }
                }
            }
            net::Event::Wasm {
                peer,
                program,
                result,
            } => {
                let name = book()
                    .catalogs
                    .get(&peer)
                    .and_then(|c| c.iter().find(|p| p.hash == program))
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| program.short());
                let outcome = result
                    .map_err(|e| e.to_string())
                    .and_then(|wasm| shared.install(&name, wasm).map_err(|e| e.to_string()));
                match outcome {
                    Ok(_) => shared.set_status(format!("Got {name}.")),
                    Err(err) => shared.set_status(format!("Couldn't get {name}: {err}")),
                }
            }
            net::Event::Error(msg) => book().note(msg),
        }
        shared.listener.changed();
    }
}

fn name_of(shared: &Shared, program: &ProgramHash) -> String {
    shared
        .library
        .get(program)
        .map(|p| p.name())
        .unwrap_or_else(|| program.short())
}

fn parse_hash(hash: &str) -> Result<ProgramHash, AppError> {
    hash.parse().map_err(|_| failed("That's not a program."))
}

fn parse_id(id: &str) -> Result<EntryId, AppError> {
    id.parse().map_err(|_| failed("That's not an entry."))
}

fn parse_peer(id: &str) -> Result<PublicKey, AppError> {
    id.trim().parse().map_err(|_| failed("That's not a peer."))
}

fn values_json(values: &[(String, rmpv::Value)]) -> String {
    let values = EntryValues(
        values
            .iter()
            .map(|(k, v)| (k.clone(), rmp_json::rmp_value_to_json_value(v)))
            .collect(),
    );
    serde_json::to_string(&values).unwrap_or_default()
}

fn local_time(secs: u64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_opt(secs as i64, 0) {
        chrono::LocalResult::Single(t) => t.format("%Y-%m-%d %H:%M:%S").to_string(),
        _ => secs.to_string(),
    }
}

/// A QR code of `text`, or an empty one if it doesn't fit.
pub fn qr(text: &str) -> QrView {
    match qrcode::QrCode::new(text.as_bytes()) {
        Ok(code) => QrView {
            size: code.width() as u32,
            modules: code
                .to_colors()
                .into_iter()
                .map(|c| c == qrcode::Color::Dark)
                .collect(),
        },
        Err(_) => QrView {
            size: 0,
            modules: Vec::new(),
        },
    }
}

fn default_data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("DATA_DIR") {
        return PathBuf::from(dir);
    }
    dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ribolita")
}
