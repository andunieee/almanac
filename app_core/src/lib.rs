//! Everything the Rigatonn app does, behind the interface its UI calls. It holds any number of
//! ledgers (logs their members share, which the programs each one runs build their states
//! from): founded here with a program from a file, or joined from a member, which brings the
//! programs' WASM along. It runs the UI of the selected ledger's program (any of them), resolving
//! the hypereffect elements it sends into widgets for the UI to draw,
//! keeps every ledger in sync with its other members, and changes the configs of those this
//! device leads. The UI draws [`AppView`]s and the other views, and reports what the user does
//! with [`RigatonnApp::input`] and the rest. What the user says can be put into the program's
//! UI by a model, with [`RigatonnApp::dictate`].

pub mod dictate;
mod engine;
mod peers;
#[doc(hidden)]
pub mod testing;
pub mod time;
pub mod view;

pub use dictate::Mode as DictateMode;
pub use engine::Engine;
pub use hypereffect;
pub use rigatonn_llm as llm;
pub use view::{Input, UiView, Widget};

use iroh::PublicKey;
use peers::{PeerBook, SourceKind};
use rigatonn::{
    LedgerId, Member, Modules, ProgramId, Query, RedbStore, Rule, RunError, entry_values, now_secs,
};
use rigatonn_common::entry::{EntryId, PeerPrefix, StoredEntry};
use rigatonn_common::{rmp_json, ui::EntryValues};
use rigatonn_llm::{Provider, Wire};
use rigatonn_node::{
    library::lock,
    net::{self, Host},
};

pub type Library = rigatonn_node::Library<RedbStore>;
pub type Ledger = rigatonn_node::Ledger<RedbStore>;
/// The UI of a program the app runs.
pub type ProgramUi = Engine<RedbStore>;
use std::{
    collections::HashSet,
    future::Future,
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    thread,
};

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
            RunError::Rejected(reason) => AppError::Failed(format!("Not allowed: {reason}")),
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
    /// the selected ledger's name and id, if there's any
    pub ledger: Option<String>,
    pub ledger_id: Option<String>,
    /// the program of it whose UI runs, by name and id
    pub program: Option<String>,
    pub program_id: Option<String>,
    /// the ledger's programs, to switch between
    pub programs: Vec<ProgramRef>,
    /// why the program halted, if it did: its state stops right before an entry it can't apply
    pub halted: Option<String>,
    /// the program's elements
    pub ui: UiView,
    /// what went wrong lately, if anything
    pub status: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProgramRef {
    pub id: String,
    pub name: String,
}

/// One of a ledger's programs.
#[derive(Clone, Debug, PartialEq)]
pub struct ProgramView {
    pub id: String,
    pub name: String,
    /// the first 16 hex digits of the hash of the module it runs
    pub module: String,
    /// bytes of WASM
    pub size: u64,
    pub has_ui: bool,
    /// its UI is the one that runs
    pub selected: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LedgerView {
    pub id: String,
    /// the first 16 hex digits of the id
    pub short: String,
    pub name: String,
    /// what members run over its entries, each building its own state
    pub programs: Vec<ProgramView>,
    /// bytes of WASM of their modules
    pub size: u64,
    pub selected: bool,
    /// live entries
    pub entries: u64,
    /// the version of its config
    pub version: u64,
    /// this device leads it: it changes its config
    pub leads: bool,
    /// who does, by name or a few characters of its id
    pub leader: String,
    /// the member the leader offers to lead, the same way, if it offers it to one; it leads
    /// once it takes over
    pub offered_to: Option<String>,
    /// that's this device, which can take over
    pub offered_to_me: bool,
    /// the CEL expression that says who may write what
    pub rule: String,
    /// who syncs it, the leader first
    pub members: Vec<MemberView>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MemberView {
    pub id: String,
    pub short: String,
    /// the name the leader gave it, or else what it calls itself; empty if neither is known
    pub name: String,
    pub leader: bool,
    /// the leader offers it to lead
    pub offered: bool,
    pub is_me: bool,
}

/// An entry as the raw log shows it: its newest version.
#[derive(Clone, Debug, PartialEq)]
pub struct EntryView {
    pub id: String,
    /// when the event happened, in seconds since the unix epoch
    pub when: u64,
    /// when it happened by, if it isn't known to the second (see
    /// [`Entry::until`](rigatonn_common::entry::Entry::until))
    pub until: Option<u64>,
    /// the same, as people say it in local time: "2026-01-05, around 14h" (see [`time::label`])
    pub when_text: String,
    pub kind: String,
    /// as JSON: an object, or a list of `[key, value]` pairs when keys repeat
    pub values: String,
    /// when the newest version was published, as local time
    pub published_text: String,
    pub versions: u32,
    /// the newest version deletes it
    pub deleted: bool,
    /// why the selected program rejected it, in which case it has no effect on its state
    pub failure: Option<String>,
    /// the other programs that rejected it
    pub rejected_by: Vec<String>,
    /// who made the newest version (a peer's key prefix), its name if it's known, and whether
    /// that's this device
    pub author: String,
    pub author_name: String,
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
    pub author_name: String,
    pub author_is_me: bool,
    /// the peer it was received from (this device for the versions made here)
    pub from: String,
    pub from_name: String,
    pub from_is_me: bool,
    pub stored_text: String,
    /// it's the entry (the newest version)
    pub current: bool,
}

/// The peers screen.
#[derive(Clone, Debug, PartialEq)]
pub struct PeersView {
    /// what this device goes by
    pub name: String,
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
    /// the name a leader gave it (in the open ledger first), or else what it calls itself;
    /// empty if neither is known
    pub name: String,
    /// what it calls itself, if it said
    pub calls_itself: String,
    /// this device leads a ledger it's a member of, so it names it for every member
    pub nameable: bool,
    pub connected: bool,
    /// how the connection goes: "direct", "relay", "bluetooth", or "" when unknown
    pub via: String,
    /// where it was seen around: "local network", "bluetooth"
    pub around: Vec<String>,
    /// the names of the ledgers here it's a member of, which it syncs
    pub shared: Vec<String>,
    /// the ledgers this device leads that it isn't a member of, which it could be added to
    pub addable: Vec<LedgerRef>,
    /// the ledgers it shares with this device that this device doesn't have yet
    pub offers: Vec<OfferView>,
    /// kept connected (the user added it, or it's a member of a ledger here)
    pub kept: bool,
    pub blocked: bool,
    pub last_sync: String,
    /// why it couldn't be reached, last time it wasn't
    pub problem: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LedgerRef {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OfferView {
    pub id: String,
    pub name: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NearbyView {
    pub id: String,
    pub short: String,
    /// what it calls itself, if it said
    pub name: String,
    pub around: Vec<String>,
    /// the names of the programs it advertises that this device has too
    pub shared: Vec<String>,
    /// how many others it advertises
    pub others: u32,
}

/// The model dictation uses, for the settings.
#[derive(Clone, Debug, PartialEq)]
pub struct AssistantView {
    /// the preset it was made from (see [`llm::PRESETS`])
    pub provider: String,
    /// the preset's name, or the API's host
    pub name: String,
    pub base_url: String,
    /// `openai` or `anthropic`
    pub wire: String,
    pub has_key: bool,
    pub model: String,
    /// the models to pick from
    pub models: Vec<String>,
}

/// The ledgers and peers, as the node sees them.
struct AppHost {
    library: Arc<Library>,
    book: Arc<Mutex<PeerBook>>,
}

impl Host for AppHost {
    type Store = RedbStore;

    fn library(&self) -> &Library {
        &self.library
    }

    fn accept(&self, peer: &PublicKey) -> bool {
        !lock(&self.book).is_blocked(peer)
    }
}

/// The selected ledger, and the UI of one of its programs running.
struct Current {
    program: Arc<Ledger>,
    run: ProgramId,
    engine: Arc<Engine<RedbStore>>,
}

struct Shared {
    data_dir: PathBuf,
    library: Arc<Library>,
    book: Arc<Mutex<PeerBook>>,
    node: net::Handle,
    me: PeerPrefix,
    /// what this device goes by
    name: Mutex<String>,
    bluetooth: bool,
    current: Mutex<Option<Current>>,
    status: Mutex<String>,
    /// the ledgers being joined, so each is asked for once
    joining: Mutex<HashSet<LedgerId>>,
    /// the model dictation uses, if one is set up
    assistant: Mutex<Option<Provider>>,
    llm: Arc<rigatonn_llm::Client>,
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

    fn current(&self) -> Option<(Arc<Ledger>, Arc<Engine<RedbStore>>)> {
        lock(&self.current)
            .as_ref()
            .map(|c| (c.program.clone(), c.engine.clone()))
    }

    fn current_program(&self) -> Result<Arc<Ledger>, AppError> {
        self.current()
            .map(|(program, _)| program)
            .ok_or_else(|| failed("There's no ledger."))
    }

    /// The selected ledger, and the program of it whose UI runs.
    fn current_run(&self) -> Result<(Arc<Ledger>, ProgramId), AppError> {
        lock(&self.current)
            .as_ref()
            .map(|c| (c.program.clone(), c.run))
            .ok_or_else(|| failed("There's no ledger."))
    }

    /// Runs the UI of a ledger's program (`run`, or else its first one), dropping the one
    /// running, or nothing.
    fn select(self: &Arc<Self>, ledger: Option<Arc<Ledger>>, run: Option<ProgramId>) {
        let current = ledger.and_then(|program| {
            let config = program.config();
            let run = run
                .filter(|run| config.program(run).is_some())
                .or_else(|| config.programs.first().map(|p| p.id))?;
            let id = program.id;
            let node = self.node.cmd_tx.clone();
            let listener = self.listener.clone();
            let engine = Engine::start(
                program.env.clone(),
                run,
                move || {
                    node.send(net::Cmd::Sync { ledger: Some(id) }).ok();
                },
                move || listener.changed(),
            );
            let selected = format!("{} {}", id.to_hex(), run.to_hex());
            std::fs::write(self.data_dir.join("selected"), selected).ok();
            Some(Current {
                program,
                run,
                engine,
            })
        });
        *lock(&self.current) = current;
        self.set_status("");
    }

    /// The state of `program` changed besides through its UI: it redraws, and peers hear.
    fn changed_entries(&self, program: &LedgerId, local: bool) {
        if let Some((current, engine)) = self.current()
            && current.id == *program
        {
            engine.state_changed();
        }
        if local {
            self.cmd(net::Cmd::Sync {
                ledger: Some(*program),
            })
            .ok();
        }
    }

    /// Founds a ledger, `name`, running a program, `wasm` called `program`, which this device
    /// leads, and opens it.
    fn found(
        self: &Arc<Self>,
        name: &str,
        program: &str,
        wasm: Vec<u8>,
    ) -> Result<Arc<Ledger>, AppError> {
        let me = lock(&self.name).clone();
        let ledger = self
            .library
            .found(name, &me, vec![(program.to_string(), wasm)])?;
        self.cmd(net::Cmd::LedgersChanged).ok();
        self.select(Some(ledger.clone()), None);
        Ok(ledger)
    }

    /// Changes the config of a ledger this device leads (`modules` has the WASM of the programs
    /// it names that aren't here), and tells the peers. Returns how many entries are rejected
    /// under it.
    fn reconfigure(
        self: &Arc<Self>,
        id: &LedgerId,
        change: impl FnOnce(&mut rigatonn::Config),
        modules: Modules,
    ) -> Result<usize, AppError> {
        let report = self.library.reconfigure(id, change, modules)?;
        self.changed_config(id);
        Ok(report.failed.len())
    }

    /// The config of a ledger this device leads changed: peers hear, and its UI restarts.
    fn changed_config(self: &Arc<Self>, id: &LedgerId) {
        self.cmd(net::Cmd::LedgersChanged).ok();
        self.reconfigured(id);
    }

    /// What `peer` goes by here: the name a leader gave it (in the open ledger first), or
    /// else what it calls itself.
    fn name_of_peer(&self, peer: &PublicKey) -> Option<String> {
        let key = peer.as_bytes();
        let current = self.current().map(|(p, _)| p);
        let given = current
            .into_iter()
            .chain(self.library.list())
            .find_map(|l| l.config().name_of(key).map(str::to_string))
            .filter(|name| !name.is_empty());
        given.or_else(|| lock(&self.book).name_of(peer).map(str::to_string))
    }

    /// The name of whom a version records (by its key prefix), if it's known.
    fn name_of_prefix(&self, prefix: &PeerPrefix) -> String {
        if *prefix == self.me {
            return lock(&self.name).clone();
        }
        let keys = self
            .library
            .list()
            .iter()
            .flat_map(|l| l.config().members)
            .map(|m| m.key)
            .chain(lock(&self.book).saved.iter().map(|p| *p.id.as_bytes()))
            .collect::<Vec<_>>();
        keys.into_iter()
            .find(|key| PeerPrefix::of(key) == *prefix)
            .and_then(|key| PublicKey::from_bytes(&key).ok())
            .and_then(|key| self.name_of_peer(&key))
            .unwrap_or_default()
    }

    /// Keeps the provider dictation uses (or none), here and in the data.
    fn save_assistant(&self, provider: Option<Provider>) -> Result<(), AppError> {
        let path = self.data_dir.join(ASSISTANT_FILE);
        let saved = match &provider {
            Some(provider) => serde_json::to_vec_pretty(provider)
                .map_err(anyhow::Error::from)
                .and_then(|json| Ok(std::fs::write(&path, json)?)),
            None => match std::fs::remove_file(&path) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err.into()),
                _ => Ok(()),
            },
        };
        saved.map_err(|e| failed(format!("Couldn't save the provider: {e:#}")))?;
        *lock(&self.assistant) = provider;
        self.listener.changed();
        Ok(())
    }

    /// A ledger's config changed: its UI may run another module, or another rule.
    fn reconfigured(self: &Arc<Self>, id: &LedgerId) {
        if let Ok((current, run)) = self.current_run()
            && current.id == *id
        {
            self.select(Some(current), Some(run));
        }
    }
}

pub struct RigatonnApp {
    shared: Arc<Shared>,
}

impl RigatonnApp {
    /// Opens the app's data (under `data_dir`, or the platform's place for it), and starts the
    /// UI of the selected ledger's program and the sync node. The device goes by `device_name`
    /// until it's renamed.
    /// With `bluetooth`, peers nearby are reached over Bluetooth too, when the build has it
    /// (on Android, blew must have the JVM, with the permissions granted).
    pub fn open(
        data_dir: Option<String>,
        device_name: String,
        bluetooth: bool,
        listener: Arc<dyn AppListener>,
    ) -> Result<Arc<Self>, AppError> {
        let data_dir = data_dir.map(PathBuf::from).unwrap_or_else(default_data_dir);
        let secret = net::load_or_create_secret(&data_dir)?;
        let name = std::fs::read_to_string(data_dir.join("name"))
            .map(|n| n.trim().to_string())
            .ok()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| device_name.trim().to_string());
        let me = net::prefix_of(&secret.public());
        let ledgers = data_dir.join("ledgers");
        let (library, problems) = Library::open(&ledgers, net::author_of(&secret))?;
        let library = Arc::new(library);
        let book = Arc::new(Mutex::new(PeerBook::open(data_dir.join("peers.json"))?));
        for problem in problems {
            lock(&book).note(problem);
        }

        let bluetooth = bluetooth && cfg!(feature = "ble");
        let options = net::Options {
            name: name.clone(),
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
            name: Mutex::new(name),
            joining: Mutex::default(),
            bluetooth,
            current: Mutex::new(None),
            status: Mutex::new(String::new()),
            assistant: Mutex::new(
                std::fs::read(data_dir.join(ASSISTANT_FILE))
                    .ok()
                    .and_then(|json| serde_json::from_slice(&json).ok()),
            ),
            llm: Arc::new(rigatonn_llm::Client::new("rigatonn-app")),
            listener,
        });

        let selected = std::fs::read_to_string(data_dir.join("selected")).unwrap_or_default();
        let mut selected = selected.split_whitespace();
        let ledger = selected
            .next()
            .and_then(|s| s.parse::<LedgerId>().ok())
            .and_then(|id| library.get(&id));
        let run = selected.next().and_then(|s| s.parse::<ProgramId>().ok());
        match ledger {
            Some(ledger) => shared.select(Some(ledger), run),
            None => shared.select(library.list().into_iter().next(), None),
        }

        for peer in lock(&book).saved.iter().filter(|p| p.dial && !p.blocked) {
            let addr = peer.addr.clone().unwrap_or_else(|| peer.id.to_string());
            shared.cmd(net::Cmd::Connect { peer: addr })?;
        }
        {
            let shared = shared.clone();
            thread::Builder::new()
                .name("node-events".into())
                .spawn(move || handle_node_events(events, &shared))
                .map_err(anyhow::Error::from)?;
        }
        Ok(Arc::new(RigatonnApp { shared }))
    }

    pub fn view(&self) -> AppView {
        match (self.shared.current(), self.shared.current_run()) {
            (Some((ledger, engine)), Ok((_, run))) => {
                let (ui, status) = engine.view();
                let own = lock(&self.shared.status).clone();
                let config = ledger.config();
                let halted = ledger.env().halted(&run).ok().flatten().map(|(id, why)| {
                    format!(
                        "It's halted at the entry of {}, and shows its state from right before \
                         it, until that entry changes or the program does: {why}",
                        time::label(id.secs(), None)
                    )
                });
                AppView {
                    ledger: Some(ledger.name()),
                    ledger_id: Some(ledger.id.to_hex()),
                    program: config.program(&run).map(|p| p.name.clone()),
                    program_id: Some(run.to_hex()),
                    programs: config
                        .programs
                        .iter()
                        .map(|p| ProgramRef {
                            id: p.id.to_hex(),
                            name: p.name.clone(),
                        })
                        .collect(),
                    halted,
                    ui,
                    status: if own.is_empty() { status } else { own },
                }
            }
            _ => AppView {
                ledger: None,
                ledger_id: None,
                program: None,
                program_id: None,
                programs: Vec::new(),
                halted: None,
                ui: UiView {
                    root: Vec::new(),
                    elements: Default::default(),
                },
                status: "There's no ledger yet: found one with a program's .wasm, or get one \
                         from a peer."
                    .into(),
            },
        }
    }

    /// The UI of the selected ledger's program, running, to draw as it is.
    pub fn program_ui(&self) -> Option<Arc<ProgramUi>> {
        self.shared.current().map(|(_, engine)| engine)
    }

    // ledgers and their programs

    pub fn ledgers(&self) -> Vec<LedgerView> {
        let current = self.shared.current_run().ok();
        self.shared
            .library
            .list()
            .iter()
            .map(|l| {
                let run = current.as_ref().filter(|(c, _)| c.id == l.id).map(|c| c.1);
                self.ledger_view(l, run)
            })
            .collect()
    }

    /// Opens a ledger, with the UI of its first program.
    pub fn select_ledger(&self, id: String) -> Result<(), AppError> {
        let ledger = self.program(&id)?;
        self.shared.select(Some(ledger), None);
        Ok(())
    }

    /// Opens a ledger with the UI of one of its programs.
    pub fn select_program(&self, ledger: String, program: String) -> Result<(), AppError> {
        let ledger = self.program(&ledger)?;
        let program = parse_program_id(&program)?;
        if ledger.config().program(&program).is_none() {
            return Err(failed("The ledger has no such program."));
        }
        self.shared.select(Some(ledger), Some(program));
        Ok(())
    }

    /// Founds a ledger, `name`, running a program, called `program`, from its WASM (e.g. a file
    /// the user picked), which this device leads, and opens it. Returns its id.
    pub fn found_ledger(
        &self,
        name: String,
        program: String,
        wasm: Vec<u8>,
    ) -> Result<String, AppError> {
        let (name, program) = (name.trim(), program.trim());
        if name.is_empty() {
            return Err(failed("The ledger needs a name."));
        }
        if program.is_empty() {
            return Err(failed("The program needs a name."));
        }
        let ledger = self
            .shared
            .found(name, program, wasm)
            .map_err(|e| failed(format!("That isn't a program that runs here: {e}")))?;
        Ok(ledger.id.to_hex())
    }

    /// Adds a program to a ledger, as its leader: every member runs it from then on, and it
    /// builds its own state from the entries. Returns how many of them it rejects.
    pub fn add_program(&self, id: String, name: String, wasm: Vec<u8>) -> Result<u32, AppError> {
        let id = parse_program(&id)?;
        if name.trim().is_empty() {
            return Err(failed("The name can't be empty."));
        }
        let (added, report) = self
            .shared
            .library
            .add_program(&id, &name, wasm)
            .map_err(|e| failed(format!("Couldn't run it: {e:#}")))?;
        self.shared.changed_config(&id);
        Ok(report.rejected_by(&added) as u32)
    }

    /// Runs another build of one of a ledger's programs (e.g. a file the user picked), as its
    /// leader: every member runs it from then on. Returns how many of its entries it rejects.
    pub fn update_program(
        &self,
        id: String,
        program: String,
        wasm: Vec<u8>,
    ) -> Result<u32, AppError> {
        let (id, program) = (parse_program(&id)?, parse_program_id(&program)?);
        let report = self
            .shared
            .library
            .update_program(&id, &program, wasm)
            .map_err(|e| failed(format!("Couldn't run it: {e:#}")))?;
        self.shared.changed_config(&id);
        Ok(report.rejected_by(&program) as u32)
    }

    /// Takes a program out of a ledger, as its leader, with its state.
    pub fn remove_program(&self, id: String, program: String) -> Result<(), AppError> {
        let id = parse_program(&id)?;
        self.shared
            .library
            .remove_program(&id, &parse_program_id(&program)?)?;
        self.shared.changed_config(&id);
        Ok(())
    }

    /// Renames one of a ledger's programs, as its leader.
    pub fn rename_program(
        &self,
        id: String,
        program: String,
        name: String,
    ) -> Result<(), AppError> {
        if name.trim().is_empty() {
            return Err(failed("The name can't be empty."));
        }
        let program = parse_program_id(&program)?;
        self.shared.reconfigure(
            &parse_program(&id)?,
            |c| {
                if let Some(p) = c.programs.iter_mut().find(|p| p.id == program) {
                    p.name = name;
                }
            },
            Modules::new(),
        )?;
        Ok(())
    }

    /// Renames a ledger, as its leader.
    pub fn rename_ledger(&self, id: String, name: String) -> Result<(), AppError> {
        if name.trim().is_empty() {
            return Err(failed("The name can't be empty."));
        }
        self.shared
            .reconfigure(&parse_program(&id)?, |c| c.name = name, Modules::new())?;
        Ok(())
    }

    /// Changes the CEL expression that says who may write what in a ledger, as its leader.
    /// Returns how many entries are rejected under it.
    pub fn set_rule(&self, id: String, rule: String) -> Result<u32, AppError> {
        Rule::check(&rule).map_err(|e| failed(format!("That rule doesn't compile: {e}")))?;
        let rejected =
            self.shared
                .reconfigure(&parse_program(&id)?, |c| c.rule = rule, Modules::new())?;
        Ok(rejected as u32)
    }

    /// Makes a peer a member of a ledger, as its leader: it syncs it from then on. It's known
    /// by `name`, or else by what it calls itself, to rules and every member.
    pub fn add_member(&self, id: String, peer: String, name: String) -> Result<(), AppError> {
        let peer = parse_peer(&peer)?;
        let key = *peer.as_bytes();
        let ledger = parse_program(&id)?;
        if self.program(&id)?.config().is_member(&key) {
            return Err(failed("It's a member already."));
        }
        let name = match name.trim() {
            "" => lock(&self.shared.book)
                .name_of(&peer)
                .unwrap_or_default()
                .to_string(),
            name => name.to_string(),
        };
        self.shared.reconfigure(
            &ledger,
            |c| c.members.push(Member { key, name }),
            Modules::new(),
        )?;
        Ok(())
    }

    /// Takes a member out of a ledger, as its leader: it doesn't sync it anymore.
    pub fn remove_member(&self, id: String, peer: String) -> Result<(), AppError> {
        let key = *parse_peer(&peer)?.as_bytes();
        if self.program(&id)?.config().leader == key {
            return Err(failed(
                "The leader can't be taken out: make another member leader first.",
            ));
        }
        self.shared.reconfigure(
            &parse_program(&id)?,
            |c| {
                c.members.retain(|m| m.key != key);
                // nor is it offered to lead anymore
                if c.offered_to == Some(key) {
                    c.offered_to = None;
                }
            },
            Modules::new(),
        )?;
        Ok(())
    }

    /// Offers to hand a ledger to one of its members, who leads it once it takes over (see
    /// [`Self::take_over`]); this device leads until then, and stays a member after. An offer
    /// to another member, or none (`peer` empty), takes it back.
    pub fn hand_over(&self, id: String, peer: String) -> Result<(), AppError> {
        let program = self.program(&id)?;
        let key = match peer.trim() {
            "" => None,
            peer => Some(*parse_peer(peer)?.as_bytes()),
        };
        if let Some(key) = key
            && program.config().name_of(&key).is_none()
        {
            return Err(failed("Only a member can lead it."));
        }
        self.shared
            .reconfigure(&program.id, |c| c.offered_to = key, Modules::new())?;
        Ok(())
    }

    /// Leads a ledger whose leader offers it to this device: it changes its config from then on.
    pub fn take_over(&self, id: String) -> Result<(), AppError> {
        let ledger = parse_program(&id)?;
        self.shared.library.take_over(&ledger)?;
        self.shared.changed_config(&ledger);
        Ok(())
    }

    /// Names a peer in every ledger this device leads that it's a member of: every member sees
    /// it by that name.
    pub fn name_peer(&self, peer: String, name: String) -> Result<(), AppError> {
        let key = *parse_peer(&peer)?.as_bytes();
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err(failed("The name can't be empty."));
        }
        let me = *self.shared.node.node_id.as_bytes();
        let led = self
            .shared
            .library
            .list()
            .into_iter()
            .filter(|l| {
                let config = l.config();
                config.leader == me && config.is_member(&key)
            })
            .collect::<Vec<_>>();
        if led.is_empty() {
            return Err(failed(
                "Only the leader of a ledger it's a member of names it.",
            ));
        }
        for ledger in led {
            if ledger.config().name_of(&key) == Some(name.as_str()) {
                continue;
            }
            self.shared.reconfigure(
                &ledger.id,
                |c| match c.members.iter_mut().find(|m| m.key == key) {
                    Some(member) => member.name = name.clone(),
                    // the leader, where the config doesn't list it as a member too
                    None => c.members.push(Member {
                        key,
                        name: name.clone(),
                    }),
                },
                Modules::new(),
            )?;
        }
        Ok(())
    }

    /// What this device goes by.
    pub fn name(&self) -> String {
        lock(&self.shared.name).clone()
    }

    /// Renames this device: peers see it by the new name, unless a leader named it otherwise.
    /// In the ledgers it leads, it's named so too.
    pub fn rename(&self, name: String) -> Result<(), AppError> {
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err(failed("The name can't be empty."));
        }
        std::fs::write(self.shared.data_dir.join("name"), &name)
            .map_err(|e| failed(format!("Couldn't save the name: {e}")))?;
        *lock(&self.shared.name) = name.clone();
        self.shared.cmd(net::Cmd::Rename { name: name.clone() })?;
        let me = self.shared.node.node_id.to_string();
        if self
            .shared
            .library
            .list()
            .iter()
            .any(|l| l.config().leader == *self.shared.node.node_id.as_bytes())
        {
            self.name_peer(me, name)?;
        }
        Ok(())
    }

    /// Drops a ledger, with its entries and states, here: they stay on the peers that have
    /// them.
    pub fn remove_ledger(&self, id: String) -> Result<(), AppError> {
        let id = parse_program(&id)?;
        let was_current = self.shared.current().is_some_and(|(p, _)| p.id == id);
        if was_current {
            self.shared.select(None, None);
        }
        self.shared.library.remove(&id)?;
        if was_current {
            self.shared
                .select(self.shared.library.list().into_iter().next(), None);
        }
        self.shared.cmd(net::Cmd::LedgersChanged)
    }

    /// Joins a ledger a peer shares with this device. It shows up in [`Self::ledgers`] once
    /// it's here.
    pub fn fetch_ledger(&self, peer: String, id: String) -> Result<(), AppError> {
        self.shared.cmd(net::Cmd::Fetch {
            peer: parse_peer(&peer)?,
            ledger: parse_program(&id)?,
        })
    }

    // entries of the selected program

    /// The newest `limit` entries, newest first, deleted ones included.
    pub fn entries(&self, limit: u32) -> Result<Vec<EntryView>, AppError> {
        let (program, run) = self.shared.current_run()?;
        let config = program.config();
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
                let failure = raw
                    .failures
                    .iter()
                    .find(|(p, _)| *p == run)
                    .map(|(_, why)| why.clone());
                let rejected_by = raw
                    .failures
                    .iter()
                    .filter(|(p, _)| *p != run)
                    .filter_map(|(p, _)| config.program(p).map(|p| p.name.clone()))
                    .collect();
                EntryView {
                    id: entry.id.to_string(),
                    when: entry.when(),
                    until: entry.until,
                    when_text: time::label(entry.when(), entry.until),
                    values: values_json(&entry.values),
                    kind: entry.kind,
                    published_text: local_time(entry.version.secs()),
                    versions: raw.versions as u32,
                    deleted: entry.void,
                    failure,
                    rejected_by,
                    author: entry.author.to_hex(),
                    author_name: self.shared.name_of_prefix(&entry.author),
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

    /// Changes an entry (by adding a version of it), through the selected program. `values`
    /// are JSON, as [`EntryView`] has them; its time stays as it is. Fails if the program
    /// rejects the change.
    pub fn edit_entry(&self, id: String, kind: String, values: String) -> Result<(), AppError> {
        let (program, run) = self.shared.current_run()?;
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
        let id = parse_id(&id)?;
        {
            let mut env = program.env();
            let until = env.get_entry(id)?.and_then(|e| e.until);
            env.edit(&run, id, until, kind, entry_values(&values))?;
        }
        self.shared.changed_entries(&program.id, true);
        Ok(())
    }

    /// Deletes an entry (by adding a void version of it).
    pub fn delete_entry(&self, id: String) -> Result<(), AppError> {
        let program = self.shared.current_program()?;
        program.env().delete(parse_id(&id)?)?;
        self.shared.changed_entries(&program.id, true);
        Ok(())
    }

    /// Makes an older version the entry again (by adding a version with its contents),
    /// through the selected program.
    pub fn revert_entry(&self, id: String, version: String) -> Result<(), AppError> {
        let (program, run) = self.shared.current_run()?;
        let key = rigatonn_common::entry::from_hex(&version)
            .ok_or_else(|| failed("That's not a version."))?;
        program.env().revert(&run, parse_id(&id)?, &key)?;
        self.shared.changed_entries(&program.id, true);
        Ok(())
    }

    // dictation

    /// The model dictation uses, if one is set up.
    pub fn assistant(&self) -> Option<AssistantView> {
        lock(&self.shared.assistant)
            .as_ref()
            .map(|p| AssistantView {
                provider: p.provider.clone(),
                name: p.name(),
                base_url: p.base_url.clone(),
                wire: match p.wire {
                    Wire::OpenAi => "openai",
                    Wire::Anthropic => "anthropic",
                }
                .into(),
                has_key: !p.api_key.is_empty(),
                model: p.model.clone(),
                models: p.choices(),
            })
    }

    /// Sets up the provider dictation uses: one of [`llm::PRESETS`] by its id, at its URL (or at
    /// `base_url`, speaking `wire`, for `custom`), with `api_key` (or the one it has, if it's
    /// empty and the provider is the same). It's asked for its models, and the one it had is kept
    /// if it still lists it, or else the first is picked.
    pub fn connect_assistant(
        &self,
        preset: String,
        base_url: String,
        wire: String,
        api_key: String,
    ) -> impl Future<Output = Result<(), AppError>> + use<> {
        let shared = self.shared.clone();
        let provider = (|| {
            let preset = llm::preset(&preset).ok_or_else(|| failed("Pick a provider."))?;
            let (base_url, wire) = if preset.id == "custom" {
                (base_url, Wire::parse(&wire).unwrap_or(Wire::OpenAi))
            } else {
                (preset.base_url.to_string(), preset.wire)
            };
            let base_url = llm::normalized(&base_url);
            if base_url.is_empty() {
                return Err(failed("Its address, please."));
            }
            let had = lock(&shared.assistant)
                .clone()
                .filter(|had| had.base_url == base_url);
            let api_key = match api_key.trim() {
                "" => had.as_ref().map(|h| h.api_key.clone()).unwrap_or_default(),
                key => key.to_string(),
            };
            Ok(Provider {
                provider: preset.id.to_string(),
                base_url,
                wire,
                api_key,
                model: had.map(|h| h.model).unwrap_or_default(),
                models: Vec::new(),
            })
        })();
        async move {
            let mut provider = provider?;
            let models = {
                let (llm, provider) = (shared.llm.clone(), provider.clone());
                in_background(move || async move {
                    llm.models(&provider.base_url, provider.wire, &provider.api_key)
                        .await
                })
                .await?
                .map_err(|e| failed(format!("Couldn't get its models: {e}")))?
            };
            if !models.contains(&provider.model) {
                provider.model = models.first().cloned().unwrap_or_default();
            }
            provider.models = models;
            if provider.model.is_empty() {
                return Err(failed("It has no models to use."));
            }
            shared.save_assistant(Some(provider))
        }
    }

    /// Picks the model dictation uses, of the provider's.
    pub fn set_assistant_model(&self, model: String) -> Result<(), AppError> {
        let mut provider = lock(&self.shared.assistant)
            .clone()
            .ok_or_else(|| failed("There's no provider set up."))?;
        provider.model = model.trim().to_string();
        self.shared.save_assistant(Some(provider))
    }

    /// Forgets the provider dictation uses, with its key.
    pub fn forget_assistant(&self) -> Result<(), AppError> {
        self.shared.save_assistant(None)
    }

    /// Has the model put what the user said into the UI of the program that runs: filled in for
    /// them to check and submit, or added, as `mode` says. The view changes as it goes. Returns
    /// what the model says it did.
    pub fn dictate(
        &self,
        said: String,
        mode: DictateMode,
    ) -> impl Future<Output = Result<String, AppError>> + use<> {
        let shared = self.shared.clone();
        let started = (|| {
            let said = said.trim().to_string();
            if said.is_empty() {
                return Err(failed("Say what to put in first."));
            }
            let provider = lock(&shared.assistant)
                .clone()
                .ok_or_else(|| failed("Set up a model for dictation in the settings first."))?;
            let (ledger, run) = shared.current_run()?;
            let (_, engine) = shared
                .current()
                .ok_or_else(|| failed("There's no ledger."))?;
            let program = ledger
                .config()
                .program(&run)
                .map(|p| p.name.clone())
                .unwrap_or_default();
            Ok((said, provider, engine, program))
        })();
        async move {
            let (said, provider, engine, program) = started?;
            let llm = shared.llm.clone();
            let listener = shared.listener.clone();
            in_background(move || async move {
                dictate::dictate(&llm, &provider, &engine, &program, &said, mode, &|| {
                    listener.changed()
                })
                .await
            })
            .await?
            .map_err(failed)
        }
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
                match programs.iter().find(|p| p.id.short() == *short) {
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

        // those added or met, and the members of the ledgers here, connected or not
        let me = shared.node.node_id;
        let programs = shared.library.list();
        let configs: Vec<rigatonn::Config> = programs.iter().map(|p| p.config()).collect();
        let mut ids: Vec<PublicKey> = book.saved.iter().map(|p| p.id).collect();
        for config in &configs {
            for member in &config.members {
                if let Ok(key) = PublicKey::from_bytes(&member.key)
                    && key != me
                    && !ids.contains(&key)
                {
                    ids.push(key);
                }
            }
        }
        let calls_itself = |id: &PublicKey| book.name_of(id).unwrap_or_default().to_string();
        let current = shared.current().map(|(p, _)| p.id);
        let mut known: Vec<PeerView> = ids
            .into_iter()
            .map(|id| {
                let saved = book.get(&id);
                let key = id.as_bytes();
                let via = connected.get(&id);
                let member_of: Vec<&rigatonn::Config> =
                    configs.iter().filter(|c| c.is_member(key)).collect();
                // the open ledger's leader names it first
                let given = member_of
                    .iter()
                    .filter(|c| Some(c.ledger) == current)
                    .chain(member_of.iter())
                    .find_map(|c| c.name_of(key).filter(|n| !n.is_empty()));
                PeerView {
                    id: id.to_string(),
                    short: id.fmt_short().to_string(),
                    name: given.map_or_else(|| calls_itself(&id), str::to_string),
                    calls_itself: calls_itself(&id),
                    nameable: member_of.iter().any(|c| c.leader == *me.as_bytes()),
                    connected: via.is_some(),
                    via: match via {
                        Some(Some(net::Via::Direct)) => "direct",
                        Some(Some(net::Via::Relay)) => "relay",
                        Some(Some(net::Via::Bluetooth)) => "bluetooth",
                        _ => "",
                    }
                    .into(),
                    around: around(&id),
                    shared: member_of.iter().map(|c| ledger_name(c)).collect(),
                    addable: configs
                        .iter()
                        .filter(|c| c.leader == *me.as_bytes() && !c.is_member(key))
                        .map(|c| LedgerRef {
                            id: c.ledger.to_hex(),
                            name: ledger_name(c),
                        })
                        .collect(),
                    offers: book
                        .offers(&id, |offer| shared.library.contains(&offer.id))
                        .into_iter()
                        .map(|p| OfferView {
                            id: p.id.to_hex(),
                            name: p.name,
                            size: p.size,
                        })
                        .collect(),
                    kept: saved.is_some_and(|p| p.dial) || !member_of.is_empty(),
                    blocked: saved.is_some_and(|p| p.blocked),
                    last_sync: book
                        .last_sync
                        .get(&id)
                        .map(|t| local_time(*t))
                        .unwrap_or_default(),
                    problem: book.problems.get(&id).cloned().unwrap_or_default(),
                }
            })
            .collect();
        known.sort_by_key(|p| (!p.connected, p.blocked, p.name.is_empty(), p.name.clone()));

        let mut nearby: Vec<NearbyView> = book
            .nearby
            .iter()
            .filter(|(id, _)| book.get(id).is_none())
            .map(|(id, found)| {
                let (shared_names, others) = names(&found.programs);
                NearbyView {
                    id: id.to_string(),
                    short: id.fmt_short().to_string(),
                    name: found.name.clone(),
                    around: around(id),
                    shared: shared_names,
                    others,
                }
            })
            .collect();
        nearby.sort_by_key(|n| (n.shared.is_empty(), n.id.clone()));

        PeersView {
            name: lock(&shared.name).clone(),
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
    /// syncing the ledgers both are members of.
    pub fn add_peer(&self, address: String) -> Result<(), AppError> {
        let address = address.trim().to_string();
        if address.is_empty() {
            return Err(failed("Which peer? Enter its ticket or node id."));
        }
        let addr = net::parse_addr(&address)?;
        if addr.id == self.shared.node.node_id {
            return Err(failed("That's this device."));
        }
        let ticket = (address != addr.id.to_string()).then_some(address.clone());
        lock(&self.shared.book).add(addr.id, ticket)?;
        self.shared.cmd(net::Cmd::Connect { peer: address })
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
        self.shared.cmd(net::Cmd::Sync { ledger: None })
    }
}

impl RigatonnApp {
    fn program(&self, id: &str) -> Result<Arc<Ledger>, AppError> {
        self.shared
            .library
            .get(&parse_program(id)?)
            .ok_or_else(|| failed("That ledger isn't here anymore."))
    }

    /// A ledger, and the program of it whose UI runs if it's selected.
    fn ledger_view(&self, program: &Ledger, run: Option<ProgramId>) -> LedgerView {
        let config = program.config();
        let modules = program.modules();
        let (programs, entries) = {
            let env = program.env();
            let programs = config
                .programs
                .iter()
                .map(|p| ProgramView {
                    id: p.id.to_hex(),
                    name: p.name.clone(),
                    module: p.module.short(),
                    size: modules.get(&p.module).map_or(0, |w| w.len() as u64),
                    has_ui: env.has_ui(&p.id),
                    selected: run == Some(p.id),
                })
                .collect();
            (
                programs,
                env.entries(Query::ALL).map_or(0, |e| e.len() as u64),
            )
        };
        let me = self.shared.node.node_id;
        // the leader, even where the config doesn't list it as a member too
        let leader_too = config.name_of(&config.leader).is_none().then(|| Member {
            key: config.leader,
            name: String::new(),
        });
        let mut members: Vec<MemberView> = config
            .members
            .iter()
            .chain(leader_too.as_ref())
            .filter_map(|m| {
                let key = PublicKey::from_bytes(&m.key).ok()?;
                let name = match m.name.as_str() {
                    "" if key == me => self.name(),
                    "" => self.shared.name_of_peer(&key).unwrap_or_default(),
                    name => name.to_string(),
                };
                Some(MemberView {
                    id: key.to_string(),
                    short: key.fmt_short().to_string(),
                    name,
                    leader: m.key == config.leader,
                    offered: config.offered_to == Some(m.key),
                    is_me: key == me,
                })
            })
            .collect();
        members.sort_by_key(|m| !m.leader);
        let called = |m: &MemberView| {
            if m.name.is_empty() {
                m.short.clone()
            } else {
                m.name.clone()
            }
        };
        let leader = members
            .iter()
            .find(|m| m.leader)
            .map(called)
            .unwrap_or_default();
        let offered_to = members.iter().find(|m| m.offered).map(called);
        LedgerView {
            id: program.id.to_hex(),
            short: program.id.short(),
            name: program.name(),
            programs,
            size: modules.values().map(|w| w.len() as u64).sum(),
            selected: run.is_some(),
            entries,
            version: config.version,
            leads: config.leader == *me.as_bytes(),
            leader,
            offered_to,
            offered_to_me: config.offered_to == Some(*me.as_bytes()),
            rule: config.rule.clone(),
            members,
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
            key: rigatonn_common::entry::to_hex(&entry.version_key()),
            number,
            published_text: local_time(entry.version.secs()),
            values: values_json(&entry.values),
            kind: entry.kind,
            deleted: entry.void,
            author: entry.author.to_hex(),
            author_name: self.shared.name_of_prefix(&entry.author),
            author_is_me: entry.author == me,
            from: from.to_hex(),
            from_name: self.shared.name_of_prefix(&from),
            from_is_me: from == me,
            stored_text: local_time(stored_at),
            current,
        }
    }
}

/// Keeps the peer book, redraws when entries arrive, and installs downloaded programs.
fn handle_node_events(events: mpsc::Receiver<net::Event>, shared: &Arc<Shared>) {
    let book = || lock(&shared.book);
    for event in events {
        match event {
            net::Event::Synced {
                peer,
                ledger: program,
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
            net::Event::Catalog { peer, catalog } => {
                // a peer lists the ledgers this device is a member of: those a leader made it a
                // member of are joined right away
                for ledger in &catalog.ledgers {
                    if !shared.library.contains(&ledger.id)
                        && lock(&shared.joining).insert(ledger.id)
                    {
                        let ledger = ledger.id;
                        if let Err(err) = shared.cmd(net::Cmd::Fetch { peer, ledger }) {
                            book().note(err.to_string());
                        }
                    }
                }
                let mut book = book();
                book.catalogs.insert(peer, catalog.ledgers);
                if let Err(err) = book.named(peer, &catalog.name) {
                    book.note(format!("couldn't save peers: {err:#}"));
                }
            }
            net::Event::Discovered {
                peer,
                source,
                name,
                ledgers: programs,
            } => {
                let mut book = book();
                let found = book.nearby.entry(peer).or_default();
                found.sources.insert(source.into());
                if source == net::Source::Mdns {
                    found.programs = programs;
                }
                if let Err(err) = book.named(peer, &name) {
                    book.note(format!("couldn't save peers: {err:#}"));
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
            net::Event::Followed {
                peer,
                ledger,
                report,
            } => {
                let name = name_of(shared, &ledger);
                book().note(format!(
                    "{name} has a new config from its leader, via {}{}",
                    peer.fmt_short(),
                    match report.failed.len() {
                        0 => String::new(),
                        n => format!(": {n} entries aren't in effect under it"),
                    }
                ));
                shared.reconfigured(&ledger);
            }
            net::Event::Fetched {
                peer,
                ledger,
                result,
            } => {
                let name = book()
                    .catalogs
                    .get(&peer)
                    .and_then(|c| c.iter().find(|l| l.id == ledger))
                    .map(|l| l.name.clone())
                    .unwrap_or_else(|| ledger.short());
                lock(&shared.joining).remove(&ledger);
                match result {
                    Ok(()) => {
                        if shared.current().is_none() {
                            shared.select(shared.library.get(&ledger), None);
                        }
                        shared.set_status(format!("Got {name}."));
                    }
                    Err(err) => shared.set_status(format!("Couldn't get {name}: {err}")),
                }
            }
            net::Event::Error(msg) => book().note(msg),
        }
        shared.listener.changed();
    }
}

/// Where the provider dictation uses is kept, in the data directory.
const ASSISTANT_FILE: &str = "assistant.json";

/// Runs `make`'s future on a thread of its own, with a runtime for it (the app's UI has its own
/// executor, which isn't tokio's).
fn in_background<M, F, T>(make: M) -> impl Future<Output = Result<T, AppError>>
where
    M: FnOnce() -> F + Send + 'static,
    F: Future<Output = T>,
    T: Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    let spawned = thread::Builder::new()
        .name("background".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            match runtime {
                Ok(runtime) => {
                    let _ = tx.send(Ok(runtime.block_on(make())));
                }
                Err(err) => {
                    let _ = tx.send(Err(failed(format!("Couldn't start: {err}"))));
                }
            }
        });
    async move {
        spawned.map_err(|e| failed(format!("Couldn't start: {e}")))?;
        rx.await.map_err(|_| failed("It stopped halfway."))?
    }
}

fn name_of(shared: &Shared, program: &LedgerId) -> String {
    shared
        .library
        .get(program)
        .map(|p| p.name())
        .unwrap_or_else(|| program.short())
}

/// What a ledger is called, or a few characters of its id if it has no name.
fn ledger_name(config: &rigatonn::Config) -> String {
    if config.name.trim().is_empty() {
        config.ledger.short()
    } else {
        config.name.clone()
    }
}

fn parse_program(id: &str) -> Result<LedgerId, AppError> {
    id.parse().map_err(|_| failed("That's not a ledger."))
}

fn parse_program_id(id: &str) -> Result<ProgramId, AppError> {
    id.parse().map_err(|_| failed("That's not a program."))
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
        .join("rigatonn")
}
