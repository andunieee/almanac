//! Everything the Almanac app does, behind the interface its UI calls. It holds any number of
//! ledgers (logs their members share, which the state module each one runs builds its state from),
//! joined from a member, which brings the WASM of the modules it names along: they're founded in
//! the admin app. It runs one of the selected ledger's views, resolving the hypereffect elements
//! it sends into widgets for the app to draw, keeps every ledger in sync with its other members,
//! and changes some of the configs of those this device leads: their names, modules, members
//! added and their roles. The admin app changes the rest. The UI draws [`AppView`]s and the other
//! views, and reports what the user does
//! with [`AlmanacApp::input`] and the rest. What the user says can be put into the state module's
//! view by a model, with [`AlmanacApp::dictate`], when the ledger's leader lends one for it, and
//! that model answers questions about the ledger, with [`AlmanacApp::ask`]. Its state and entries
//! can be queried too, with [`AlmanacApp::state_at`] and [`AlmanacApp::find_entries`].

pub mod ask;
pub mod dictate;
mod engine;
mod peers;
pub mod reports;
#[doc(hidden)]
pub mod testing;
pub mod time;
pub mod view;

pub use ask::{Said, Speaker};
pub use dictate::Mode as DictateMode;
pub use engine::Engine;
pub use hypereffect;
pub use almanac::Role;
pub use almanac_common::report::{Choice, Param, ParamKind, Params, ReportFile};
pub use almanac_llm as llm;
pub use view::{Input, ViewTree, Widget};

use iroh::PublicKey;
use peers::{PeerBook, SourceKind};
use almanac::{
    LedgerId, MemberRole, ModuleHash, Modules, Opening, Query, RedbStore, RunError, ViewError,
    ViewSession, entry_values, now_secs,
};
use almanac_common::entry::{EntryId, PeerPrefix, StoredEntry};
pub use almanac_common::schema::PathKey;
use almanac_common::schema::{
    EntrySchema, LabelRequest, PathSchema, StateLabelRequest, parse_path,
};
use almanac_common::{rmp_json, view::EntryValues};
use almanac_node::{
    library::lock,
    net::{self, Host},
};

pub type Library = almanac_node::Library<RedbStore>;
pub type Ledger = almanac_node::Ledger<RedbStore>;
/// The view of a state module the app runs.
pub type LedgerEngine = Engine<RedbStore>;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    future::Future,
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    thread,
};

/// The models this device picked of those the ledgers lend for inference, in its data.
const INFERENCE: &str = "inference.json";

/// The paths of the ledgers' states this device left unfolded, in its data.
const UNFOLDED: &str = "unfolded.json";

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

pub(crate) fn failed(msg: impl Into<String>) -> AppError {
    AppError::Failed(msg.into())
}

/// Told when the app's views changed on their own: the state changed, peers came and went, a
/// state module arrived. It should fetch the views again soon, on its UI thread; it's called from
/// others.
pub trait AppListener: Send + Sync {
    fn changed(&self);
}

impl<F: Fn() + Send + Sync> AppListener for F {
    fn changed(&self) {
        self()
    }
}

/// What the state module screen draws.
#[derive(Clone, Debug, PartialEq)]
pub struct AppView {
    /// the selected ledger's name and id, if there's any
    pub ledger: Option<String>,
    pub ledger_id: Option<String>,
    /// the view of it that runs, by name, if it has any
    pub view_name: Option<String>,
    /// its views, to switch between
    pub views: Vec<String>,
    /// why the state module halted, if it did: its state stops right before an entry it can't apply
    pub halted: Option<String>,
    /// the state module's elements
    pub tree: ViewTree,
    /// what went wrong lately, if anything
    pub status: String,
    /// its leader lends a model for inference, to take dictation with
    pub dictation: bool,
    /// and one to turn speech into text
    pub speech: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LedgerView {
    pub id: String,
    /// the first 16 hex digits of the id
    pub short: String,
    pub name: String,
    /// the first 16 hex digits of the hash of the state module members run over its
    /// entries, which builds its state
    pub state: String,
    /// its views, by name
    pub views: Vec<String>,
    /// its reports, by name, which make files from its state (see [`reports`])
    pub reports: Vec<String>,
    /// it has a schema, which describes its entries for apps that edit them themselves
    pub schema: bool,
    /// bytes of WASM of its modules
    pub size: u64,
    pub selected: bool,
    /// live entries
    pub entries: u64,
    /// the version of its config
    pub version: u64,
    /// this device is one of its leaders: it changes its config
    pub leads: bool,
    /// this device's role in it: `leader`, `admin` (which adds and takes out members) or
    /// `member`
    pub role: String,
    /// who leads it, by name or a few characters of their ids
    pub leaders: Vec<String>,
    /// the CEL expression that says who may write what
    pub rule: String,
    /// who syncs it, its leaders first, then its admins
    pub members: Vec<MemberView>,
    /// the models its leader lends for inference, as `<account> · <model>`
    pub inference: Vec<String>,
    /// which of them this device uses
    pub inference_used: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MemberView {
    pub id: String,
    pub short: String,
    /// the name a leader gave it, or else what it calls itself; empty if neither is known
    pub name: String,
    /// `leader`, `admin` or `member`
    pub role: String,
    pub is_me: bool,
}

/// An entry as the raw log shows it: its newest version.
#[derive(Clone, Debug, PartialEq)]
pub struct EntryView {
    pub id: String,
    /// when the event happened, in seconds since the unix epoch
    pub when: u64,
    /// when it happened by, if it isn't known to the second (see
    /// [`Entry::until`](almanac_common::entry::Entry::until))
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
    /// why the state module rejected it, in which case it has no effect on the state
    pub failure: Option<String>,
    /// who made the newest version (a peer's key prefix), its name if it's known, and whether
    /// that's this device
    pub author: String,
    pub author_name: String,
    pub author_is_me: bool,
}

/// An entry a query finds: live, its version in effect.
#[derive(Clone, Debug, PartialEq)]
pub struct FoundEntry {
    pub id: String,
    /// it's deleted: its kind and values are those it had before
    pub deleted: bool,
    pub kind: String,
    /// when it happened, as people say it in local time (see [`time::label`])
    pub when_text: String,
    /// who made it: its name if it's known, or else its key prefix
    pub author: String,
    /// an object, or a list of `[key, value]` pairs when keys repeat
    pub values: serde_json::Value,
    /// how some of `values` show, as the ledger's schema says (see [`StateRead::shown`]): by
    /// their path in `values`, the key or else the pair's index and 1
    pub shown: HashMap<Vec<PathKey>, String>,
}

/// The state at a path, and how some of its values show.
#[derive(Clone, Debug, PartialEq)]
pub struct StateRead {
    pub value: serde_json::Value,
    /// how the values at some paths (their keys from the state's root) show instead of as they
    /// are, as the ledger's schema says: the names of what references refer to, and times as
    /// dates
    pub shown: HashMap<Vec<PathKey>, String>,
}

/// The conversation with a model about the selected ledger.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AskView {
    /// its leader lends a model to ask
    pub model: bool,
    pub chat: Vec<Said>,
    /// the model is answering
    pub busy: bool,
    /// the model drew something on the canvas
    pub drawn: bool,
    /// changes whenever the canvas did
    pub revision: u64,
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
    pub node_id: String,
    /// this device leads the selected ledger, so it invites devices to it
    pub can_invite: bool,
    pub known: Vec<PeerView>,
    /// peers around that aren't known
    pub nearby: Vec<NearbyView>,
    pub bluetooth: bool,
    /// what happened lately, newest first
    pub log: Vec<String>,
}

/// An invite to a ledger, which makes the device that reads it a member.
#[derive(Clone, Debug, PartialEq)]
pub struct InviteView {
    pub code: String,
    pub qr: QrView,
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
    /// this device leads the selected ledger, which it's a member of, so it names it
    pub nameable: bool,
    pub connected: bool,
    /// how the connection goes: "direct", "relay", "bluetooth", or "" when unknown
    pub via: String,
    /// where it was seen around: "local network", "bluetooth"
    pub around: Vec<String>,
    /// the selected ledger's name, if it's a member of it
    pub shared: Vec<String>,
    /// the ledgers it shares with this device that this device doesn't have yet
    pub offers: Vec<OfferView>,
    /// kept connected (the user added it, or it's a member of the selected ledger)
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
    /// the names of the state modules it advertises that this device has too
    pub shared: Vec<String>,
    /// how many others it advertises
    pub others: u32,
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

/// The selected ledger, and one of its views running.
struct Current {
    ledger: Arc<Ledger>,
    /// the view that runs, if it has any
    view: Option<String>,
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
    joining: Mutex<HashMap<LedgerId, PublicKey>>,
    /// asks the models dictation and questions use
    llm: Arc<almanac_llm::Client>,
    /// the conversation with a model about a ledger, if one started
    ask: Mutex<Option<Arc<ask::Ask>>>,
    /// the selected ledger's schema, running, once it's been asked something
    schema: Mutex<Option<SchemaSession>>,
    reports: Arc<reports::Reports>,
    listener: Arc<dyn AppListener>,
}

/// A ledger's schema, running: one session, kept while the ledger and its schema stay the same.
/// It reads the ledger's state as it is whenever it's asked, so what it says stays current.
struct SchemaSession {
    ledger: LedgerId,
    module: ModuleHash,
    schema: EntrySchema,
    session: ViewSession<RedbStore>,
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
            .map(|c| (c.ledger.clone(), c.engine.clone()))
    }

    /// What `ask` makes of `ledger`'s schema, as it describes the ledger, and of its session; none
    /// if the ledger has no schema, or it failed.
    fn with_schema<T>(
        &self,
        ledger: &Ledger,
        ask: impl FnOnce(&EntrySchema, &mut ViewSession<RedbStore>) -> Result<T, ViewError>,
    ) -> Option<T> {
        let module = ledger.config().schema?;
        let mut cached = lock(&self.schema);
        if cached
            .as_ref()
            .is_none_or(|c| c.ledger != ledger.id || c.module != module)
        {
            *cached = None;
            let mut session = ledger.env().schema_session().ok().flatten()?;
            let schema = session.schema().ok()?;
            *cached = Some(SchemaSession {
                ledger: ledger.id,
                module,
                schema,
                session,
            });
        }
        let running = cached.as_mut()?;
        match ask(&running.schema, &mut running.session) {
            Ok(answer) => Some(answer),
            // it may have crashed, which leaves the session dead: start another next time
            Err(_) => {
                *cached = None;
                None
            }
        }
    }

    /// The model of those `ledger` lends for inference this device picked, or else the first.
    fn inference(&self, ledger: &Ledger) -> Option<almanac_common::ai::Account> {
        let config = ledger.config();
        let picked = self.picks().remove(&ledger.id.to_hex());
        let index = picked
            .and_then(|(account, model)| {
                (config.inference.iter()).position(|a| a.id() == account && a.model == model)
            })
            .unwrap_or(0);
        config.inference.into_iter().nth(index)
    }

    /// The models of their inference this device picked, by the ledgers' ids: the account's
    /// id, and the model.
    fn picks(&self) -> BTreeMap<String, (String, String)> {
        std::fs::read(self.data_dir.join(INFERENCE))
            .ok()
            .and_then(|json| serde_json::from_slice(&json).ok())
            .unwrap_or_default()
    }

    fn unfolded(&self) -> BTreeMap<String, Vec<String>> {
        std::fs::read(self.data_dir.join(UNFOLDED))
            .ok()
            .and_then(|json| serde_json::from_slice(&json).ok())
            .unwrap_or_default()
    }

    fn current_ledger(&self) -> Result<Arc<Ledger>, AppError> {
        self.current()
            .map(|(ledger, _)| ledger)
            .ok_or_else(|| failed("There's no ledger."))
    }

    /// Runs a ledger's view called `view` (or else its first), dropping the one running, or
    /// nothing.
    fn select(self: &Arc<Self>, ledger: Option<Arc<Ledger>>, view: Option<String>) {
        let current = ledger.map(|ledger| {
            let id = ledger.id;
            let config = ledger.config();
            let view = view
                .filter(|view| config.view(view).is_some())
                .or_else(|| config.views.first().map(|view| view.name.clone()));
            let node = self.node.cmd_tx.clone();
            let listener = self.listener.clone();
            let engine = Engine::start(
                ledger.env.clone(),
                view.clone(),
                move || {
                    node.send(net::Cmd::Sync { ledger: Some(id) }).ok();
                },
                move || listener.changed(),
            );
            let selected = match &view {
                Some(view) => format!("{}\n{view}", id.to_hex()),
                None => id.to_hex(),
            };
            std::fs::write(self.data_dir.join("selected"), selected).ok();
            Current {
                ledger,
                view,
                engine,
            }
        });
        *lock(&self.current) = current;
        self.set_status("");
    }

    /// The state of `state module` changed besides through its view: it redraws, and peers hear.
    fn changed_entries(&self, ledger: &LedgerId, local: bool) {
        if let Some((current, engine)) = self.current()
            && current.id == *ledger
        {
            engine.state_changed();
        }
        if local {
            self.cmd(net::Cmd::Sync {
                ledger: Some(*ledger),
            })
            .ok();
        }
    }

    /// Founds a ledger, `name`, running the state module `wasm`, which this device leads, and
    /// opens it.
    /// Changes the config of a ledger this device leads (`modules` has the WASM of the modules
    /// it names that aren't here), and tells the peers. Returns how many entries are rejected
    /// under it.
    fn reconfigure(
        self: &Arc<Self>,
        id: &LedgerId,
        change: impl FnOnce(&mut almanac::Config),
        modules: Modules,
    ) -> Result<usize, AppError> {
        let report = self.library.reconfigure(id, change, modules)?;
        self.changed_config(id);
        Ok(report.failed.len())
    }

    /// The config of a ledger this device leads changed: peers hear, and its view restarts.
    fn changed_config(self: &Arc<Self>, id: &LedgerId) {
        self.cmd(net::Cmd::LedgersChanged).ok();
        self.reconfigured(id);
    }

    /// What `peer` goes by here: the name a leader gave it (in the open ledger first), or
    /// else what it calls itself.
    /// What a peer is called, or a few characters of its id.
    fn peer_called(&self, peer: &PublicKey) -> String {
        (self.name_of_peer(peer)).unwrap_or_else(|| peer.fmt_short().to_string())
    }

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

    /// A ledger's config changed: its view may run another module, or another rule.
    fn reconfigured(self: &Arc<Self>, id: &LedgerId) {
        let current = lock(&self.current)
            .as_ref()
            .map(|c| (c.ledger.clone(), c.view.clone()));
        if let Some((current, view)) = current
            && current.id == *id
        {
            self.select(Some(current), view);
        }
    }
}

pub struct AlmanacApp {
    shared: Arc<Shared>,
}

impl AlmanacApp {
    /// Opens the app's data (under `data_dir`, or the platform's place for it), and starts the
    /// view of the selected ledger's state module and the sync node. The device goes by `device_name`
    /// until it's renamed.
    /// With `bluetooth`, peers nearby are reached over Bluetooth too, when the build has it
    /// (on Android, blew must have the JVM, with the permissions granted).
    pub fn open(
        data_dir: Option<String>,
        device_name: String,
        bluetooth: bool,
        listener: Arc<dyn AppListener>,
    ) -> Result<Arc<Self>, AppError> {
        Self::open_saying(data_dir, device_name, bluetooth, listener, &|_| {})
    }

    /// Opens the app as [`Self::open`] does, telling `said` what it's doing, as the app says
    /// it: opening its ledgers takes a while.
    pub fn open_saying(
        data_dir: Option<String>,
        device_name: String,
        bluetooth: bool,
        listener: Arc<dyn AppListener>,
        said: &dyn Fn(String),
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
        let opening = |name: &str, step| {
            said(match step {
                Opening::Compiling => format!("Opening {name}: compiling its programs…"),
                Opening::Applying => {
                    format!("Opening {name}: running its entries through its state module…")
                }
            })
        };
        let (library, problems) =
            Library::open_saying(&ledgers, net::author_of(&secret), &opening)?;
        said("Starting its view, and syncing…".into());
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
            llm: Arc::new(almanac_llm::Client::new("almanac-app")),
            ask: Mutex::new(None),
            schema: Mutex::new(None),
            reports: Arc::new(reports::Reports::new(library.clone())?),
            listener,
        });
        // on the desktop, each ledger's reports are served for the browser to open
        if !cfg!(target_os = "android") {
            shared.reports.serve_all();
        }

        // the ledger's id, and the view's name on the next line
        let selected = std::fs::read_to_string(data_dir.join("selected")).unwrap_or_default();
        let mut selected = selected.lines();
        let ledger = selected
            .next()
            .and_then(|s| s.trim().parse::<LedgerId>().ok())
            .and_then(|id| library.get(&id));
        let view = selected.next().map(String::from);
        match ledger {
            Some(ledger) => shared.select(Some(ledger), view),
            None => shared.select(library.list().into_iter().next(), None),
        }

        for peer in lock(&book).saved.iter().filter(|p| p.dial && !p.blocked) {
            shared.cmd(net::Cmd::Connect {
                peer: peer.id.to_string(),
            })?;
        }
        {
            let shared = shared.clone();
            thread::Builder::new()
                .name("node-events".into())
                .spawn(move || handle_node_events(events, &shared))
                .map_err(anyhow::Error::from)?;
        }
        Ok(Arc::new(AlmanacApp { shared }))
    }

    pub fn view(&self) -> AppView {
        let current = lock(&self.shared.current)
            .as_ref()
            .map(|c| (c.ledger.clone(), c.view.clone(), c.engine.clone()));
        let own = lock(&self.shared.status).clone();
        match current {
            Some((ledger, view_name, engine)) => {
                let (tree, status) = engine.view();
                let halted = ledger.env().halted().ok().flatten().map(|(id, why)| {
                    format!(
                        "It's halted at the entry of {}, and shows its state from right before \
                         it, until that entry changes or the ledger does: {why}",
                        time::label(id.secs(), None)
                    )
                });
                let config = ledger.config();
                AppView {
                    ledger: Some(ledger.name()),
                    ledger_id: Some(ledger.id.to_hex()),
                    view_name,
                    views: ledger.env().views(),
                    halted,
                    tree,
                    status: if own.is_empty() { status } else { own },
                    speech: !config.speech.is_empty(),
                    dictation: !config.inference.is_empty(),
                }
            }
            None => AppView {
                ledger: None,
                ledger_id: None,
                view_name: None,
                views: Vec::new(),
                halted: None,
                tree: ViewTree {
                    root: Vec::new(),
                    elements: Default::default(),
                },
                // while one is joined, how that goes
                status: match own.is_empty() {
                    true => "There's no ledger yet: get one from a peer, or found one in the \
                             admin app."
                        .into(),
                    false => own,
                },
                dictation: false,
                speech: false,
            },
        }
    }

    /// The view of the selected ledger that runs, to draw as it is.
    pub fn view_engine(&self) -> Option<Arc<LedgerEngine>> {
        self.shared.current().map(|(_, engine)| engine)
    }

    // ledgers

    pub fn ledgers(&self) -> Vec<LedgerView> {
        let current = self.shared.current().map(|(ledger, _)| ledger.id);
        self.shared
            .library
            .list()
            .iter()
            .map(|l| self.ledger_view(l, current == Some(l.id)))
            .collect()
    }

    /// Opens a ledger, with its first view.
    pub fn select_ledger(&self, id: String) -> Result<(), AppError> {
        let ledger = self.ledger(&id)?;
        self.shared.select(Some(ledger), None);
        Ok(())
    }

    /// Opens a ledger with its view called `view`.
    pub fn select_view(&self, id: String, view: String) -> Result<(), AppError> {
        let ledger = self.ledger(&id)?;
        if ledger.config().view(&view).is_none() {
            return Err(failed(format!("The ledger has no view called {view}.")));
        }
        self.shared.select(Some(ledger), Some(view));
        Ok(())
    }

    /// Runs another build of a ledger's state module (e.g. a file the user picked), as its leader:
    /// every member runs it from then on. Returns how many of its entries it rejects.
    pub fn update_state(&self, id: String, wasm: Vec<u8>) -> Result<u32, AppError> {
        let id = parse_ledger(&id)?;
        let report = self
            .shared
            .library
            .update_state(&id, wasm)
            .map_err(|e| failed(format!("Couldn't run it: {e:#}")))?;
        self.shared.changed_config(&id);
        Ok(report.rejected.len() as u32)
    }

    /// Names the module `wasm` (e.g. a file the user picked) for `role` in a ledger, as its
    /// leader, in place of what was there, or takes what's there out: every member runs it from
    /// then on, or keeps it, a view.
    pub fn set_module(
        &self,
        id: String,
        role: Role,
        wasm: Option<Vec<u8>>,
    ) -> Result<(), AppError> {
        let id = parse_ledger(&id)?;
        if let Role::View(name) | Role::Report(name) = &role
            && name.trim().is_empty()
        {
            return Err(failed("It needs a name."));
        }
        self.shared
            .library
            .set_module(&id, &role, wasm)
            .map_err(|e| failed(format!("Couldn't run it: {e:#}")))?;
        self.shared.changed_config(&id);
        Ok(())
    }

    /// Has this device use the model `index` of those `ledger` lends for inference.
    pub fn choose_inference(&self, ledger: String, index: u32) -> Result<(), AppError> {
        let ledger = self.ledger(&ledger)?;
        let config = ledger.config();
        let account = (config.inference.get(index as usize))
            .ok_or_else(|| failed("The ledger doesn't lend that model anymore."))?;
        let mut picks = self.shared.picks();
        picks.insert(ledger.id.to_hex(), (account.id(), account.model.clone()));
        let path = self.shared.data_dir.join(INFERENCE);
        let json = serde_json::to_vec(&picks).map_err(|e| failed(e.to_string()))?;
        std::fs::write(&path, json).map_err(|e| failed(e.to_string()))?;
        // a conversation goes on with the model it started with
        lock(&self.shared.ask).take_if(|ask| ask.ledger().id == ledger.id);
        self.shared.listener.changed();
        Ok(())
    }

    /// The paths of the selected ledger's state this device left unfolded.
    pub fn unfolded(&self) -> Vec<String> {
        let Ok(ledger) = self.selected() else {
            return Vec::new();
        };
        self.shared.unfolded().remove(&ledger.id.to_hex()).unwrap_or_default()
    }

    /// Remembers the paths of the selected ledger's state left unfolded.
    pub fn set_unfolded(&self, paths: Vec<String>) -> Result<(), AppError> {
        let ledger = self.selected()?;
        let mut unfolded = self.shared.unfolded();
        unfolded.insert(ledger.id.to_hex(), paths);
        let json = serde_json::to_vec(&unfolded).map_err(|e| failed(e.to_string()))?;
        std::fs::write(self.shared.data_dir.join(UNFOLDED), json)
            .map_err(|e| failed(e.to_string()))
    }

    /// Renames a ledger, as its leader.
    pub fn rename_ledger(&self, id: String, name: String) -> Result<(), AppError> {
        if name.trim().is_empty() {
            return Err(failed("The name can't be empty."));
        }
        self.shared
            .reconfigure(&parse_ledger(&id)?, |c| c.name = name, Modules::new())?;
        Ok(())
    }

    /// An invite to the selected ledger, which this device leads: the device that reads it
    /// becomes a member.
    pub fn invite(&self) -> Result<InviteView, AppError> {
        let ledger = self.shared.current_ledger()?;
        let nonce = self
            .shared
            .library
            .invite(&ledger.id)
            .map_err(|e| failed(format!("{e:#}")))?;
        let code = self.shared.node.invite(ledger.id, nonce).to_string();
        Ok(InviteView {
            qr: qr(&code),
            code,
        })
    }

    /// The ledgers being joined, until they first synced: their ids.
    pub fn joining(&self) -> Vec<String> {
        lock(&self.shared.joining)
            .keys()
            .map(|id| id.to_hex())
            .collect()
    }

    /// Becomes a member of the ledger an invite is to, and joins it.
    pub fn join(&self, code: String) -> Result<(), AppError> {
        let invite: almanac_node::Invite = code.parse()?;
        if invite.leader == self.shared.node.node_id {
            return Err(failed("That's this device's own invite."));
        }
        if self.shared.library.contains(&invite.ledger) {
            return Err(failed("That ledger is here already."));
        }
        lock(&self.shared.book).add(invite.leader, invite.ledger)?;
        lock(&self.shared.joining).insert(invite.ledger, invite.leader);
        let inviter = self.shared.peer_called(&invite.leader);
        self.shared
            .set_status(format!("Asking {inviter} to let this device in…"));
        self.shared.cmd(net::Cmd::Join { invite })
    }

    /// Gives a member of a ledger this device leads the role `role`: `leader`, `admin` or
    /// `member`.
    pub fn set_role(&self, id: String, peer: String, role: String) -> Result<(), AppError> {
        let ledger = self.ledger(&id)?;
        let key = *parse_peer(&peer)?.as_bytes();
        let role = MemberRole::parse(&role).ok_or_else(|| failed("That isn't a role."))?;
        if !ledger.config().is_member(&key) {
            return Err(failed("Only a member has a role."));
        }
        self.shared.reconfigure(
            &ledger.id,
            |c| c.members.iter_mut().filter(|m| m.key == key).for_each(|m| m.role = role),
            Modules::new(),
        )?;
        Ok(())
    }

    /// Takes a member out of a ledger this device leads, or is an admin of (which takes out
    /// only members that are neither leaders nor admins).
    pub fn remove_member(&self, id: String, peer: String) -> Result<(), AppError> {
        let ledger = self.ledger(&id)?;
        let key = *parse_peer(&peer)?.as_bytes();
        self.shared
            .reconfigure(&ledger.id, |c| c.members.retain(|m| m.key != key), Modules::new())?;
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
                config.leads(&me) && config.is_member(&key)
            })
            .collect::<Vec<_>>();
        if led.is_empty() {
            return Err(failed(
                "Only a leader of a ledger it's a member of names it.",
            ));
        }
        for ledger in led {
            if ledger.config().name_of(&key) == Some(name.as_str()) {
                continue;
            }
            self.shared.reconfigure(
                &ledger.id,
                |c| {
                    (c.members.iter_mut())
                        .filter(|m| m.key == key)
                        .for_each(|m| m.name = name.clone())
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
            .any(|l| l.config().leads(self.shared.node.node_id.as_bytes()))
        {
            self.name_peer(me, name)?;
        }
        Ok(())
    }

    /// Drops a ledger, with its entries and states, here: they stay on the peers that have
    /// them. The peers that were only here for it are forgotten.
    pub fn remove_ledger(&self, id: String) -> Result<(), AppError> {
        let id = parse_ledger(&id)?;
        let removed = self.ledger(&id.to_hex())?.config();
        let was_current = self.shared.current().is_some_and(|(p, _)| p.id == id);
        if was_current {
            self.shared.select(None, None);
        }
        self.shared.library.remove(&id)?;
        let others: Vec<almanac::Config> = self
            .shared
            .library
            .list()
            .iter()
            .map(|l| l.config())
            .collect();
        let elsewhere = |peer: &PublicKey| others.iter().any(|c| c.is_member(peer.as_bytes()));
        let gone = {
            let mut book = lock(&self.shared.book);
            let mut gone = book.drop_ledger(&id)?;
            for member in &removed.members {
                let Ok(peer) = PublicKey::from_bytes(&member.key) else {
                    continue;
                };
                let met = book.get(&peer).is_some_and(|p| !p.dial && !p.blocked);
                if met && !elsewhere(&peer) && book.forget(&peer, None)? {
                    gone.push(peer);
                }
            }
            gone
        };
        for peer in gone.into_iter().filter(|peer| !elsewhere(peer)) {
            self.shared.cmd(net::Cmd::Disconnect { peer })?;
        }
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
            ledger: parse_ledger(&id)?,
        })
    }

    // entries of the selected ledger

    /// The newest `limit` entries, newest first, deleted ones included.
    pub fn entries(&self, limit: u32) -> Result<Vec<EntryView>, AppError> {
        let ledger = self.shared.current_ledger()?;
        let raw = ledger.env().raw_entries(Query::ByTime {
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
                    until: entry.until,
                    when_text: time::label(entry.when(), entry.until),
                    values: values_json(&entry.values),
                    kind: entry.kind,
                    published_text: local_time(entry.version.secs()),
                    versions: raw.versions as u32,
                    deleted: entry.void,
                    failure: raw.failure,
                    author: entry.author.to_hex(),
                    author_name: self.shared.name_of_prefix(&entry.author),
                    author_is_me: entry.author == self.shared.me,
                }
            })
            .collect())
    }

    /// Every version of an entry, newest first.
    pub fn history(&self, id: String) -> Result<Vec<VersionView>, AppError> {
        let ledger = self.shared.current_ledger()?;
        let versions = ledger.env().history(parse_id(&id)?)?;
        let newest = versions.len().saturating_sub(1);
        Ok(versions
            .into_iter()
            .enumerate()
            .map(|(i, stored)| self.version_view(stored, i as u32, i == newest))
            .rev()
            .collect())
    }

    /// Changes an entry of the selected ledger (by adding a version of it). `values` are JSON,
    /// as [`EntryView`] has them; its time stays as it is. Fails if the state module rejects the
    /// change.
    pub fn edit_entry(&self, id: String, kind: String, values: String) -> Result<(), AppError> {
        let ledger = self.shared.current_ledger()?;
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
            let mut env = ledger.env();
            let until = env.get_entry(id)?.and_then(|e| e.until);
            env.edit(id, until, kind, entry_values(&values))?;
        }
        self.shared.changed_entries(&ledger.id, true);
        Ok(())
    }

    /// Deletes an entry (by adding a void version of it).
    pub fn delete_entry(&self, id: String) -> Result<(), AppError> {
        let ledger = self.shared.current_ledger()?;
        ledger.env().delete(parse_id(&id)?)?;
        self.shared.changed_entries(&ledger.id, true);
        Ok(())
    }

    /// Makes an older version the entry again (by adding a version with its contents).
    pub fn revert_entry(&self, id: String, version: String) -> Result<(), AppError> {
        let ledger = self.shared.current_ledger()?;
        let key = almanac_common::entry::from_hex(&version)
            .ok_or_else(|| failed("That's not a version."))?;
        ledger.env().revert(parse_id(&id)?, &key)?;
        self.shared.changed_entries(&ledger.id, true);
        Ok(())
    }

    // queries of the selected ledger

    /// Its state at a dotted path (like `months.2026-12`), the whole of it with an empty one.
    pub fn state_at(&self, path: String) -> Result<StateRead, AppError> {
        let ledger = self.shared.current_ledger()?;
        let path = path.trim();
        let value = ledger.env().state_json(path)?;
        let shown = self.shared.with_schema(&ledger, |schema, session| {
            let mut shown = HashMap::new();
            // the values the schema says something about, by their keys from the root
            let mut found = Vec::new();
            let mut keys = parse_path(path);
            described(schema, &value, &mut keys, &mut found);
            let mut requests = Vec::new();
            for (keys, value, about) in found {
                let at = keys.clone();
                if let Some(time) = about.time {
                    if let Some(text) = value.as_u64().map(|secs| time::shown(secs, time)) {
                        shown.insert(at, text);
                    }
                } else if about.reference {
                    let value = rmp_json::json_value_to_rmp_value(value);
                    requests.push((at, StateLabelRequest { path: keys, value }));
                }
            }
            // all of them at once
            let asked: Vec<StateLabelRequest> = requests.iter().map(|(_, r)| r.clone()).collect();
            let labels = session.state_labels(&asked)?;
            for ((at, _), label) in requests.into_iter().zip(labels) {
                if let Some(label) = label {
                    shown.insert(at, label);
                }
            }
            Ok(shown)
        });
        Ok(StateRead {
            value,
            shown: shown.unwrap_or_default(),
        })
    }

    /// The kinds of its newest entries, the most common first.
    pub fn entry_kinds(&self) -> Vec<String> {
        let Ok(ledger) = self.shared.current_ledger() else {
            return Vec::new();
        };
        let query = almanac_common::report::EntriesQuery {
            limit: Some(500),
            ..Default::default()
        };
        let mut counts: HashMap<String, usize> = HashMap::new();
        for (entry, _) in ledger.env().find(&query, true, false, 0).unwrap_or_default() {
            *counts.entry(entry.kind).or_default() += 1;
        }
        let mut kinds: Vec<(String, usize)> = counts.into_iter().collect();
        kinds.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        kinds.into_iter().map(|(kind, _)| kind).collect()
    }

    /// Its live entries of `kinds` (separated by commas; any, if there's none) that happened
    /// from the day `from` through the day `to` (`yyyy-mm-dd`, local; either may be empty): the
    /// newest `limit` of them past the newest `skip`, newest first, or the oldest, oldest first.
    /// `deleted` ones too, as they were before.
    pub fn find_entries(
        &self,
        kinds: String,
        from: String,
        to: String,
        limit: u32,
        newest_first: bool,
        deleted: bool,
        skip: u32,
    ) -> Result<Vec<FoundEntry>, AppError> {
        let ledger = self.shared.current_ledger()?;
        let day = |date: &str| -> Result<Option<u64>, AppError> {
            let date = date.trim();
            if date.is_empty() {
                return Ok(None);
            }
            time::day_start(date)
                .map(Some)
                .ok_or_else(|| failed(format!("{date} isn't a date like 2026-12-31.")))
        };
        let query = almanac_common::report::EntriesQuery {
            since: day(&from)?,
            // the whole day of `to`
            until: day(&to)?.map(|until| until + 86_400),
            limit: Some(limit.clamp(1, 1001) as usize),
            kinds: kinds
                .split(',')
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .map(String::from)
                .collect(),
        };
        let found = ledger.env().find(&query, newest_first, deleted, skip as usize)?;
        let (entries, deleted): (Vec<_>, Vec<_>) = found.into_iter().unzip();
        let mut shown = entries_shown(&self.shared, &ledger, &entries).into_iter();
        Ok(entries
            .into_iter()
            .zip(deleted)
            .map(|(entry, deleted)| {
                let name = self.shared.name_of_prefix(&entry.author);
                FoundEntry {
                    id: entry.id.to_string(),
                    deleted,
                    when_text: time::label(entry.when(), entry.until),
                    author: if entry.author == self.shared.me {
                        "this device".into()
                    } else if name.is_empty() {
                        entry.author.to_hex().chars().take(8).collect()
                    } else {
                        name
                    },
                    values: values_value(&entry.values),
                    shown: shown.next().unwrap_or_default(),
                    kind: entry.kind,
                }
            })
            .collect())
    }

    // asking a model about the selected ledger

    /// The conversation about the selected ledger, if one started.
    pub fn asking(&self) -> Option<Arc<ask::Ask>> {
        let current = self.shared.current_ledger().ok()?;
        lock(&self.shared.ask)
            .clone()
            .filter(|ask| ask.ledger().id == current.id)
    }

    pub fn ask_view(&self) -> AskView {
        let model = self
            .shared
            .current_ledger()
            .is_ok_and(|ledger| !ledger.config().inference.is_empty());
        match self.asking() {
            Some(ask) => AskView {
                model,
                chat: ask.chat(),
                busy: ask.busy(),
                drawn: ask.drawn(),
                revision: ask.revision(),
            },
            None => AskView {
                model,
                ..AskView::default()
            },
        }
    }

    /// Asks the model the selected ledger's leader lends about it, carrying on the conversation
    /// about it if there's one. It answers in the background, in [`Self::ask_view`].
    pub fn ask(&self, said: String) -> Result<(), AppError> {
        let ask = match self.asking() {
            Some(ask) => ask,
            None => {
                let ledger = self.shared.current_ledger()?;
                let provider = (self.shared.inference(&ledger))
                    .map(|a| almanac_llm::pool::provider(&a, &a.model))
                    .ok_or_else(|| failed("This ledger's leader lends no model to ask."))?;
                let ask = ask::Ask::start(
                    ledger,
                    provider,
                    self.shared.llm.clone(),
                    self.shared.listener.clone(),
                );
                *lock(&self.shared.ask) = Some(ask.clone());
                ask
            }
        };
        ask.say(&said).map_err(failed)
    }

    /// Stops the model answering about the selected ledger.
    pub fn stop_ask(&self) {
        if let Some(ask) = self.asking() {
            ask.stop();
        }
    }

    /// Forgets the conversation, to start another.
    pub fn new_ask(&self) {
        *lock(&self.shared.ask) = None;
    }

    // dictation

    /// Has the model put what the user said into the view that runs: filled in
    /// for them to check and submit, or added, as `mode` says. The view changes as it goes. Returns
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
            let (ledger, engine) = shared
                .current()
                .ok_or_else(|| failed("There's no ledger."))?;
            let provider = (shared.inference(&ledger))
                .map(|a| almanac_llm::pool::provider(&a, &a.model))
                .ok_or_else(|| failed("This ledger's leader lends no model for dictation."))?;
            Ok((said, provider, engine, ledger.name()))
        })();
        async move {
            let (said, provider, engine, ledger) = started?;
            let llm = shared.llm.clone();
            let listener = shared.listener.clone();
            in_background(move || async move {
                dictate::dictate(&llm, &provider, &engine, &ledger, &said, mode, &|| {
                    listener.changed()
                })
                .await
            })
            .await?
            .map_err(failed)
        }
    }

    /// What was said in `audio`, a recording in the format `file`'s extension says (e.g.
    /// `said.wav`), as the model the selected ledger's leader lends for speech hears it.
    pub fn transcribe(
        &self,
        audio: Vec<u8>,
        file: String,
    ) -> impl Future<Output = Result<String, AppError>> + use<> {
        let shared = self.shared.clone();
        let provider = shared
            .current()
            .and_then(|(ledger, _)| ledger.config().speech.into_iter().next())
            .map(|speech| almanac_llm::pool::provider(&speech, &speech.model))
            .ok_or_else(|| failed("This ledger's leader lends no model for speech."));
        async move {
            let provider = provider?;
            let llm = shared.llm.clone();
            in_background(move || async move { llm.transcribe(&provider, audio, &file).await })
                .await?
                .map_err(failed)
        }
    }

    // peers

    pub fn peers(&self) -> PeersView {
        let shared = &self.shared;
        let connected = shared.node.connected();
        let names = |shorts: &[String]| -> (Vec<String>, u32) {
            let ledgers = shared.library.list();
            let mut shared_names = Vec::new();
            let mut others = 0;
            for short in shorts {
                match ledgers.iter().find(|p| p.id.short() == *short) {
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

        let me = shared.node.node_id;
        let config = shared.current().map(|(ledger, _)| ledger.config());
        let current = config.as_ref().map(|c| c.ledger);
        let mut ids: Vec<PublicKey> = book
            .saved
            .iter()
            .map(|p| p.id)
            .filter(|id| book.shown_in(id, current.as_ref()))
            .collect();
        for member in config.iter().flat_map(|c| &c.members) {
            if let Ok(key) = PublicKey::from_bytes(&member.key)
                && key != me
                && !ids.contains(&key)
            {
                ids.push(key);
            }
        }
        let calls_itself = |id: &PublicKey| book.name_of(id).unwrap_or_default().to_string();
        let mut known: Vec<PeerView> = ids
            .iter()
            .map(|&id| {
                let saved = book.get(&id);
                let key = id.as_bytes();
                let via = connected.get(&id);
                let member_of = config.as_ref().filter(|c| c.is_member(key));
                let leads = config.as_ref().filter(|c| c.leads(me.as_bytes()));
                let given = member_of.and_then(|c| c.name_of(key).filter(|n| !n.is_empty()));
                PeerView {
                    id: id.to_string(),
                    short: id.fmt_short().to_string(),
                    name: given.map_or_else(|| calls_itself(&id), str::to_string),
                    calls_itself: calls_itself(&id),
                    nameable: member_of.is_some() && leads.is_some(),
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
                    offers: book
                        .offers(&id, |offer| shared.library.contains(&offer.id))
                        .into_iter()
                        .map(|p| OfferView {
                            id: p.id.to_hex(),
                            name: p.name,
                            size: p.size,
                        })
                        .collect(),
                    kept: saved.is_some_and(|p| p.dial) || member_of.is_some(),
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
            .filter(|(id, _)| !ids.contains(id))
            .map(|(id, found)| {
                let (shared_names, others) = names(&found.ledgers);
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
            can_invite: config.as_ref().is_some_and(|c| {
                matches!(
                    c.role_of(me.as_bytes()),
                    Some(MemberRole::Leader | MemberRole::Admin)
                )
            }),
            known,
            nearby,
            bluetooth: shared.bluetooth,
            log: book.log.iter().cloned().collect(),
        }
    }

    /// Forgets a peer for the selected ledger, dropping the connection to it if it's there for
    /// no other. It can connect again (block it to keep it away).
    pub fn forget_peer(&self, id: String) -> Result<(), AppError> {
        let peer = parse_peer(&id)?;
        let ledger = self.shared.current().map(|(ledger, _)| ledger.id);
        if lock(&self.shared.book).forget(&peer, ledger.as_ref())? {
            self.shared.cmd(net::Cmd::Disconnect { peer })?;
        }
        Ok(())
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

    /// Syncs every state module with every peer now, redialing those that are gone.
    pub fn sync_now(&self) -> Result<(), AppError> {
        self.shared.cmd(net::Cmd::Sync { ledger: None })
    }
}

impl AlmanacApp {
    fn ledger(&self, id: &str) -> Result<Arc<Ledger>, AppError> {
        self.shared
            .library
            .get(&parse_ledger(id)?)
            .ok_or_else(|| failed("That ledger isn't here anymore."))
    }

    /// A ledger, which is `selected` or not.
    fn ledger_view(&self, ledger: &Ledger, selected: bool) -> LedgerView {
        let config = ledger.config();
        let modules = ledger.modules();
        let entries = ledger.env().count().map_or(0, |n| n as u64);
        let names = |modules: &[almanac::Module]| modules.iter().map(|m| m.name.clone()).collect();
        let me = self.shared.node.node_id;
        let mut members: Vec<MemberView> = config
            .members
            .iter()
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
                    role: m.role.as_str().into(),
                    is_me: key == me,
                })
            })
            .collect();
        let rank = |role: &str| ["leader", "admin"].iter().position(|r| *r == role).unwrap_or(2);
        members.sort_by_key(|m| rank(&m.role));
        let called = |m: &MemberView| {
            if m.name.is_empty() {
                m.short.clone()
            } else {
                m.name.clone()
            }
        };
        let leaders = (members.iter()).filter(|m| m.role == "leader").map(called).collect();
        let used = self.shared.inference(ledger);
        let inference_used = (config.inference.iter())
            .position(|a| used.as_ref().is_some_and(|u| u.id() == a.id() && u.model == a.model))
            .map(|i| i as u32);
        LedgerView {
            id: ledger.id.to_hex(),
            short: ledger.id.short(),
            name: ledger.name(),
            state: config.state.short(),
            views: names(&config.views),
            reports: names(&config.reports),
            schema: config.schema.is_some(),
            size: modules.values().map(|w| w.len() as u64).sum(),
            selected,
            entries,
            version: config.version,
            leads: config.leads(me.as_bytes()),
            role: (config.role_of(me.as_bytes())).map_or("", |r| r.as_str()).into(),
            leaders,
            rule: config.rule.clone(),
            members,
            inference: (config.inference.iter())
                .map(|a| format!("{} · {}", almanac_llm::pool::label(a), a.model))
                .collect(),
            inference_used,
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
            key: almanac_common::entry::to_hex(&entry.version_key()),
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

/// Keeps the peer book, redraws when entries arrive, and installs downloaded ledgers.
fn handle_node_events(events: mpsc::Receiver<net::Event>, shared: &Arc<Shared>) {
    let book = || lock(&shared.book);
    for event in events {
        match event {
            net::Event::Synced {
                peer,
                ledger,
                received,
                sent,
                report,
            } => {
                let mut book = book();
                book.last_sync.insert(peer, now_secs());
                if received > 0 || sent > 0 {
                    book.note(format!(
                        "synced {}: {received} in, {sent} out with {}",
                        name_of(shared, &ledger),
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
                if lock(&shared.joining).remove(&ledger).is_some() {
                    shared.select(shared.library.get(&ledger), None);
                }
                if received > 0 {
                    shared.changed_entries(&ledger, false);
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
                lock(&shared.joining).retain(|_, from| *from != peer);
            }
            net::Event::Unreachable { peer, error } => {
                book().problems.insert(peer, error);
                lock(&shared.joining).retain(|_, from| *from != peer);
            }
            net::Event::Catalog { peer, catalog } => {
                // only an invite makes this device a member, so what it's offered is joined
                for ledger in &catalog.ledgers {
                    if !shared.library.contains(&ledger.id)
                        && lock(&shared.joining).insert(ledger.id, peer).is_none()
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
                ledgers,
            } => {
                let mut book = book();
                let found = book.nearby.entry(peer).or_default();
                found.sources.insert(source.into());
                if source == net::Source::Mdns {
                    found.ledgers = ledgers;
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
                match result {
                    Ok(()) => shared.set_status(format!(
                        "Joined {name}: getting its entries from {}…",
                        shared.peer_called(&peer)
                    )),
                    Err(err) => {
                        lock(&shared.joining).remove(&ledger);
                        shared.set_status(format!("Couldn't get {name}: {err}"))
                    }
                }
            }
            net::Event::Receiving {
                peer,
                ledger,
                received,
            } => {
                if lock(&shared.joining).contains_key(&ledger) {
                    shared.set_status(format!(
                        "Getting {}'s entries from {}: {received} so far…",
                        name_of(shared, &ledger),
                        shared.peer_called(&peer)
                    ));
                }
            }
            net::Event::Applying {
                ledger, received, ..
            } => {
                if lock(&shared.joining).contains_key(&ledger) {
                    shared.set_status(format!(
                        "Running {}'s {received} entries through its state module…",
                        name_of(shared, &ledger)
                    ));
                }
            }
            net::Event::Settled {
                peer,
                ledger,
                settled,
            } => {
                let (name, from) = (name_of(shared, &ledger), shared.peer_called(&peer));
                if !settled {
                    book().note(format!("{name}'s log doesn't stand yet, after {from}'s"));
                } else if lock(&shared.joining).contains_key(&ledger) {
                    shared.set_status(format!("Got {name}'s log from {from}: syncing the rest…"));
                }
            }
            net::Event::Error(msg) => book().note(msg),
        }
        shared.listener.changed();
    }
}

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

/// The selected ledger's reports (see [`reports`]).
impl AlmanacApp {
    /// The names of the selected ledger's reports.
    pub fn reports(&self) -> Vec<String> {
        self.shared
            .current()
            .map(|(ledger, _)| reports::Reports::names(&ledger))
            .unwrap_or_default()
    }

    fn selected(&self) -> Result<Arc<Ledger>, AppError> {
        self.shared
            .current()
            .map(|(ledger, _)| ledger)
            .ok_or_else(|| failed("There's no ledger."))
    }

    /// The parameters the selected ledger's report called `name` takes, which may come from its
    /// state.
    pub fn report_params(
        &self,
        name: String,
    ) -> impl Future<Output = Result<Vec<Param>, AppError>> + use<> {
        let (ledger, reports) = (self.selected(), self.shared.reports.clone());
        async move {
            let ledger = ledger?;
            in_background(move || async move { reports.params(&ledger, &name) }).await?
        }
    }

    /// The file the selected ledger's report called `name` makes from `params`.
    pub fn make_report(
        &self,
        name: String,
        params: Params,
    ) -> impl Future<Output = Result<ReportFile, AppError>> + use<> {
        let (ledger, reports) = (self.selected(), self.shared.reports.clone());
        async move {
            let ledger = ledger?;
            in_background(move || async move { reports.make(&ledger, &name, &params) }).await?
        }
    }

    /// Where the selected ledger's report called `name` is served with `params`, for a browser
    /// on this device to open (on the desktop).
    pub fn report_address(&self, name: &str, params: &Params) -> Result<String, AppError> {
        self.shared
            .reports
            .address(&*self.selected()?, name, params)
    }
}

fn name_of(shared: &Shared, ledger: &LedgerId) -> String {
    shared
        .library
        .get(ledger)
        .map(|p| p.name())
        .unwrap_or_else(|| ledger.short())
}

/// What a ledger is called, or a few characters of its id if it has no name.
fn ledger_name(config: &almanac::Config) -> String {
    if config.name.trim().is_empty() {
        config.ledger.short()
    } else {
        config.name.clone()
    }
}

fn parse_ledger(id: &str) -> Result<LedgerId, AppError> {
    id.parse().map_err(|_| failed("That's not a ledger."))
}

fn parse_id(id: &str) -> Result<EntryId, AppError> {
    id.parse().map_err(|_| failed("That's not an entry."))
}

fn parse_peer(id: &str) -> Result<PublicKey, AppError> {
    id.trim().parse().map_err(|_| failed("That's not a peer."))
}

fn values_json(values: &[(String, rmpv::Value)]) -> String {
    serde_json::to_string(&entry_values_json(values)).unwrap_or_default()
}

/// How the values of each of `entries` show, as the ledger's schema says (see
/// [`FoundEntry::shown`]): times as dates, and references by the names of what they refer to,
/// asked for all at once.
fn entries_shown(
    shared: &Shared,
    ledger: &Ledger,
    entries: &[almanac_common::entry::Entry],
) -> Vec<HashMap<Vec<PathKey>, String>> {
    let none = || vec![HashMap::new(); entries.len()];
    shared
        .with_schema(ledger, |schema, session| {
            entries_shown_by(schema, session, entries)
        })
        .unwrap_or_else(none)
}

fn entries_shown_by(
    schema: &EntrySchema,
    session: &mut ViewSession<RedbStore>,
    entries: &[almanac_common::entry::Entry],
) -> Result<Vec<HashMap<Vec<PathKey>, String>>, ViewError> {
    let mut shown = vec![HashMap::new(); entries.len()];
    let mut requests = Vec::new();
    for (n, entry) in entries.iter().enumerate() {
        // as `values_value` writes them: an object, unless keys repeat
        let unique = entry
            .values
            .iter()
            .map(|(k, _)| k)
            .collect::<HashSet<_>>()
            .len()
            == entry.values.len();
        for (i, (key, value)) in entry.values.iter().enumerate() {
            let Some(about) = schema.key(&entry.kind, key) else {
                continue;
            };
            let at = if unique {
                vec![PathKey::Key(key.clone())]
            } else {
                vec![PathKey::Index(i as u64), PathKey::Index(1)]
            };
            if let Some(time) = about.time {
                if let Some(secs) = value.as_u64() {
                    shown[n].insert(at, time::shown(secs, time));
                }
            } else if about.reference && !value.is_nil() {
                let request = LabelRequest {
                    kind: entry.kind.clone(),
                    entry: Some(entry.id),
                    key: key.clone(),
                    value: value.clone(),
                };
                requests.push(((n, at), request));
            }
        }
    }
    // all of them at once
    let asked: Vec<LabelRequest> = requests.iter().map(|(_, r)| r.clone()).collect();
    let labels = session.labels(&asked)?;
    for (((n, at), _), label) in requests.into_iter().zip(labels) {
        if let Some(label) = label {
            shown[n].insert(at, label);
        }
    }
    Ok(shown)
}

/// The values in `value` (at `keys` in the state) that `schema` says something about, and what.
fn described<'v>(
    schema: &'v EntrySchema,
    value: &'v serde_json::Value,
    keys: &mut Vec<PathKey>,
    found: &mut Vec<(Vec<PathKey>, &'v serde_json::Value, &'v PathSchema)>,
) {
    if let Some(about) = schema.state_path(keys) {
        found.push((keys.clone(), value, about));
        return;
    }
    let mut visit = |key: PathKey, value: &'v serde_json::Value| {
        keys.push(key);
        described(schema, value, keys, found);
        keys.pop();
    };
    match value {
        serde_json::Value::Object(map) => {
            (map.iter()).for_each(|(k, v)| visit(PathKey::Key(k.clone()), v))
        }
        serde_json::Value::Array(items) => {
            (items.iter().enumerate()).for_each(|(i, v)| visit(PathKey::Index(i as u64), v))
        }
        _ => {}
    }
}

fn values_value(values: &[(String, rmpv::Value)]) -> serde_json::Value {
    serde_json::to_value(entry_values_json(values)).unwrap_or_default()
}

fn entry_values_json(values: &[(String, rmpv::Value)]) -> EntryValues {
    EntryValues(
        values
            .iter()
            .map(|(k, v)| (k.clone(), rmp_json::rmp_value_to_json_value(v)))
            .collect(),
    )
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
        .join("almanac")
}
