//! What the admin app does, behind its UI: it's a peer like the others (it holds ledgers and syncs
//! them with their members over iroh), which founds ledgers and leads them. For each it keeps the
//! files of its programs as they're being written (see [`almanac_write::programs`]), which a
//! agent edits too, in a conversation, until they're published: compiled, and named in a new
//! config with their sources. Its own accounts with providers of models are in `ai.json`, and a
//! ledger's leader lends its members models of them, for inference and speech, in its config.
//!
//! Its data is under `DATA_DIR`, or `almanac-admin` in the platform's data directory:
//! `ledgers/`, `iroh.key`, `ai.json`, `backup.json` (see [`crate::backup`]), `drafts/<ledger>/`, the files of each ledger's programs
//! as they're being written (and in `.base/`, as they were published when they started being),
//! `synced.json`, when each peer last synced each ledger, and `peers.json`, the tickets of peers
//! added by hand.

use futures_channel::oneshot;
use almanac::{Config, LedgerId, ModuleHash, Modules, RedbStore, Source, now_secs};
use almanac_common::{ai::Account, entry::to_hex};
use almanac_llm::{
    self as llm, Ai, Client, Turn, Wire,
    agent::{self, Event, Stop},
};
use almanac_node::{
    Ledger, Library,
    library::lock,
    net::{self, Handle},
};
use almanac_write::{
    fetch::{Fetch, Reach},
    programs::{self, Bench, Files, LANGUAGE, Program, write_draft},
    setup::{self, Setup},
};
use crate::backup::Keeper;
use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// Replies the agent may take to answer one message.
const MAX_TURNS: usize = 80;
/// How long reading a setup may take.
const SETUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// What the UI hears when anything changed, from any thread.
pub type Listener = Arc<dyn Fn() + Send + Sync>;

/// A ledger, as the list of them shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct LedgerItem {
    pub id: String,
    pub name: String,
    pub leads: bool,
}

/// What the admin knows of a ledger, and can change in it.
#[derive(Clone, Debug, PartialEq)]
pub struct LedgerView {
    pub id: String,
    pub name: String,
    pub version: u64,
    /// this device is one of its leaders: it changes its config
    pub leads: bool,
    /// this device's role in it: `leader`, `admin` (which adds and takes out members) or
    /// `member`
    pub role: String,
    /// who leads it, by name or a few characters of their keys
    pub leaders: Vec<String>,
    pub rule: String,
    pub members: Vec<MemberView>,
    /// the models it lends for inference and for speech, the first of each the one apps use
    pub inference: Vec<Lent>,
    pub speech: Vec<Lent>,
    /// the files of its programs, as they're being written, in their order
    pub files: Vec<FileView>,
    /// a file differs from what's published
    pub unpublished: bool,
    pub chat: ChatView,
    /// what came of publishing last, or of the work publishing does now
    pub publishing: Publishing,
    /// its configs, the latest first
    pub history: Vec<ConfigView>,
    /// the entry the state module halted at, and why: the state stops right before it
    pub halted: Option<String>,
    /// what came of rebuilding the state last, or of rebuilding it now
    pub replaying: Publishing,
}

/// One of a ledger's configs.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigView {
    pub version: u64,
    /// who made it, by name or a few characters of its key
    pub by: String,
    /// when, as `3h ago`
    pub made: String,
    pub changes: Vec<String>,
}

/// What a model a ledger lends is for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Lending {
    /// asked, to put what's said into a view, say
    Inference,
    /// turning speech into text
    Speech,
}

/// A model a ledger lends its members, of one of the accounts.
#[derive(Clone, Debug, PartialEq)]
pub struct Lent {
    /// the account's id
    pub account: String,
    pub model: String,
    /// `<the account's label> · <model>`
    pub label: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MemberView {
    /// its key, hex
    pub key: String,
    pub short: String,
    pub name: String,
    /// `leader`, `admin` or `member`
    pub role: String,
    pub me: bool,
    pub connected: bool,
    /// when it last synced the ledger with this device, as `3h ago`
    pub synced: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileView {
    pub name: String,
    pub text: String,
    /// goes up when it's changed other than by typing (the agent, a reset), for an editor to
    /// take what it has now
    pub revision: u64,
    /// it's as it was published; new and changed files aren't
    pub published: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChatView {
    pub lines: Vec<ChatLine>,
    /// the agent is answering
    pub busy: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChatLine {
    pub kind: LineKind,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineKind {
    /// what the leader said
    User,
    /// what the agent said
    Agent,
    /// a tool it used
    Step,
    Error,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Publishing {
    #[default]
    Idle,
    /// compiling and publishing
    Busy,
    Done(Result<String, String>),
}

/// An account with a provider, as the settings show it.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountView {
    /// its API's host, and the start of its key's hash
    pub id: String,
    pub label: String,
    /// the preset it was made from (see [`llm::PRESETS`])
    pub preset: String,
    /// the preset's name, or the API's host
    pub provider: String,
    pub base_url: String,
    /// `openai` or `anthropic`
    pub wire: String,
    pub has_key: bool,
    /// the models to suggest, the last used first
    pub suggestions: Vec<String>,
    /// it listed its models when asked; otherwise they're typed
    pub listed: bool,
}

/// The accounts, and the model the agent works with.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AiView {
    pub accounts: Vec<AccountView>,
    /// the account and model the agent works with
    pub agent: Option<(String, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PeersView {
    pub node_id: String,
    /// the peers connected, by name where it's known
    pub connected: Vec<String>,
    /// the peers added by their tickets: their keys, and whether they're connected
    pub added: Vec<(String, bool)>,
    /// what went wrong lately with peers, if anything
    pub note: String,
}

/// What the admin works on for a ledger: the files of its programs, the conversation about them,
/// and publishing them.
struct Workspace {
    files: Arc<Mutex<Files>>,
    /// the files as they were published when these started being written
    base: Mutex<Files>,
    revisions: Mutex<HashMap<String, u64>>,
    chat: Mutex<Chat>,
    publishing: Mutex<Publishing>,
    replaying: Mutex<Publishing>,
}

#[derive(Default)]
struct Chat {
    lines: Vec<ChatLine>,
    /// what the agent was told and answered, for it to follow
    history: Vec<Turn>,
    /// told to the provider with every request of the conversation
    id: String,
    busy: bool,
    stop: Arc<Stop>,
}

pub struct Admin {
    data_dir: PathBuf,
    library: Arc<Library<RedbStore>>,
    node: Handle,
    /// what this device goes by among the members of the ledgers it founds
    name: String,
    /// the wasm SDK programs are compiled with
    sdk: PathBuf,
    ai: Mutex<Ai>,
    llm: Arc<Client>,
    workspaces: Mutex<HashMap<LedgerId, Arc<Workspace>>>,
    /// the names peers go by
    names: Mutex<HashMap<String, String>>,
    /// when each peer last synced each ledger, in seconds, by their hex
    synced: Mutex<HashMap<String, HashMap<String, u64>>>,
    /// the tickets of the peers added by hand
    tickets: Mutex<Vec<String>>,
    note: Mutex<String>,
    pub backups: Arc<Keeper>,
    runtime: tokio::runtime::Runtime,
    listener: Listener,
}

fn short(key: &[u8; 32]) -> String {
    to_hex(key)[..12].to_string()
}

pub(crate) fn ago(secs: u64) -> String {
    let elapsed = almanac::now_secs().saturating_sub(secs);
    match elapsed {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", elapsed / 60),
        3600..86400 => format!("{}h ago", elapsed / 3600),
        _ => format!("{}d ago", elapsed / 86400),
    }
}

/// What's in the JSON file `name` of `data_dir`, or the default if it isn't there or readable.
pub(crate) fn read_json<T: serde::de::DeserializeOwned + Default>(data_dir: &Path, name: &str) -> T {
    std::fs::read(data_dir.join(name))
        .ok()
        .and_then(|json| serde_json::from_slice(&json).ok())
        .unwrap_or_default()
}

pub(crate) fn write_json(
    data_dir: &Path,
    name: &str,
    value: &impl serde::Serialize,
) -> Result<(), String> {
    let path = data_dir.join(name);
    let partial = path.with_extension("partial");
    let json = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    std::fs::write(&partial, json)
        .and_then(|()| std::fs::rename(&partial, &path))
        .map_err(|e| format!("Couldn't save {name}: {e}"))
}

impl Admin {
    /// Opens the admin's data in `data_dir` (made if it's not there), its node going by `name`.
    /// `listener` hears whenever anything changed.
    pub fn open(data_dir: PathBuf, name: String, listener: Listener) -> Result<Arc<Admin>, String> {
        let fail = |e: anyhow::Error| format!("{e:#}");
        std::fs::create_dir_all(&data_dir).map_err(|e| e.to_string())?;
        let sdk = std::env::var_os("ALMANAC_WASM_SDK")
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join("wasm-sdk"));
        if !almanac_write::compile::available(&sdk) {
            return Err(format!(
                "There's no wasm SDK to compile programs with in {}: build one with `just \
                 wasm-sdk`, or say where it is in ALMANAC_WASM_SDK.",
                sdk.display()
            ));
        }
        let secret = net::load_or_create_secret(&data_dir).map_err(fail)?;
        let (library, problems) =
            Library::open(&data_dir.join("ledgers"), net::author_of(&secret)).map_err(fail)?;
        let library = Arc::new(library);
        let options = net::Options {
            name: name.clone(),
            mdns: true,
            ble: false,
        };
        let (node, events) = net::spawn(library.clone(), secret, options);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let ai = read_json(&data_dir, "ai.json");
        let tickets: Vec<String> = read_json(&data_dir, "peers.json");
        for ticket in &tickets {
            let peer = ticket.clone();
            node.cmd_tx.send(net::Cmd::Connect { peer }).ok();
        }
        let backups = Arc::new(Keeper::new(&data_dir, library.clone(), listener.clone()));
        runtime.spawn(backups.clone().run());
        let admin = Arc::new(Admin {
            backups,
            library,
            node,
            name,
            sdk,
            ai: Mutex::new(ai),
            llm: Arc::new(Client::new("almanac-admin")),
            workspaces: Mutex::default(),
            names: Mutex::default(),
            synced: Mutex::new(read_json(&data_dir, "synced.json")),
            tickets: Mutex::new(tickets),
            note: Mutex::new(problems.join("\n")),
            runtime,
            listener,
            data_dir,
        });
        let weak = Arc::downgrade(&admin);
        std::thread::Builder::new()
            .name("node events".into())
            .spawn(move || {
                for event in events {
                    let Some(admin) = weak.upgrade() else { break };
                    admin.heard(event);
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(admin)
    }

    fn changed(&self) {
        (self.listener)();
    }

    /// Runs `work` on the admin's runtime, away from the UI's thread.
    fn background<T, F>(&self, work: F) -> impl Future<Output = Result<T, String>> + use<T, F>
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        self.runtime.spawn(async move {
            let _ = tx.send(work.await);
        });
        async move { rx.await.map_err(|_| "It stopped halfway.".to_string()) }
    }

    /// What the node says: it joins the ledgers peers make it a member of, as servers do.
    fn heard(&self, event: net::Event) {
        match event {
            net::Event::Catalog { peer, catalog } => {
                lock(&self.names).insert(peer.to_string(), catalog.name.clone());
                for ledger in catalog
                    .ledgers
                    .iter()
                    .filter(|l| !self.library.contains(&l.id))
                {
                    let ledger = ledger.id;
                    self.node.cmd_tx.send(net::Cmd::Fetch { peer, ledger }).ok();
                }
            }
            net::Event::Fetched {
                ledger,
                result: Err(err),
                ..
            } => *lock(&self.note) = format!("Couldn't get {}: {err}", ledger.short()),
            net::Event::Unreachable { peer, error } => {
                *lock(&self.note) = format!("{} is unreachable: {error}", peer.fmt_short())
            }
            net::Event::Synced { peer, ledger, .. } => {
                let mut synced = lock(&self.synced);
                (synced.entry(ledger.to_hex()).or_default()).insert(peer.to_string(), now_secs());
                if let Err(err) = write_json(&self.data_dir, "synced.json", &*synced) {
                    *lock(&self.note) = err;
                }
            }
            net::Event::Followed { ledger, .. } => {
                if let Some(ledger) = self.library.get(&ledger) {
                    self.catch_up(&ledger);
                }
            }
            net::Event::Error(err) => *lock(&self.note) = err,
            _ => {}
        }
        self.changed();
    }

    /// Tells peers the ledger changed, and syncs it with them.
    fn spread(&self, id: &LedgerId) {
        self.node.cmd_tx.send(net::Cmd::LedgersChanged).ok();
        self.node
            .cmd_tx
            .send(net::Cmd::Sync { ledger: Some(*id) })
            .ok();
    }

    fn ledger(&self, id: &str) -> Result<Arc<Ledger<RedbStore>>, String> {
        let id: LedgerId = id.parse().map_err(|_| "That's not a ledger.".to_string())?;
        self.library
            .get(&id)
            .ok_or_else(|| "That ledger isn't here.".to_string())
    }

    fn led(&self, id: &str) -> Result<Arc<Ledger<RedbStore>>, String> {
        let ledger = self.ledger(id)?;
        if !ledger.env().leads() {
            return Err("Only its leaders change a ledger.".into());
        }
        Ok(ledger)
    }

    /// Changes the config of a ledger it leads (or is an admin of, adding and taking out
    /// members), and tells its peers.
    fn reconfigure(
        &self,
        id: &str,
        change: impl FnOnce(&mut Config),
        modules: Modules,
    ) -> Result<almanac::ApplyReport, String> {
        let ledger = self.ledger(id)?;
        let report = self
            .library
            .reconfigure(&ledger.id, change, modules)
            .map_err(|e| format!("{e:#}"))?;
        self.spread(&ledger.id);
        self.changed();
        Ok(report)
    }

    // ledgers

    /// The ledgers it holds, by name.
    pub fn ledgers(&self) -> Vec<LedgerItem> {
        let mut ledgers: Vec<LedgerItem> = self
            .library
            .list()
            .iter()
            .map(|l| LedgerItem {
                id: l.id.to_hex(),
                name: l.name(),
                leads: l.env().leads(),
            })
            .collect();
        ledgers.sort_by_key(|l| l.name.to_lowercase());
        ledgers
    }

    /// Reads the setup `from` names: a file, or the address of one or of the page that offers it.
    pub fn setup(&self, from: String) -> impl Future<Output = Result<Setup, String>> + use<> {
        let job = async move {
            let from = from.trim();
            if from.is_empty() {
                return Err("Give the setup's address, or its file.".to_string());
            }
            if let Ok(json) = std::fs::read(from) {
                return Setup::parse(&json);
            }
            let url = setup::address(from);
            let failed = |e: llm::reqwest::Error| format!("It couldn't be read from {url}: {e}");
            let http = (llm::http_builder("almanac-admin").timeout(SETUP_TIMEOUT).build())
                .map_err(failed)?;
            let mut response = (http.get(&url).send().await)
                .and_then(|r| r.error_for_status())
                .map_err(failed)?;
            let mut json = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(failed)? {
                json.extend_from_slice(&chunk);
                if json.len() > setup::MAX_SIZE {
                    break;
                }
            }
            Setup::parse(&json)
        };
        let ran = self.background(job);
        async move { ran.await? }
    }

    /// Founds a ledger called `name` from a setup, whose programs are compiled here.
    pub fn found_from(
        self: &Arc<Self>,
        name: String,
        setup: Setup,
    ) -> impl Future<Output = Result<String, String>> + use<> {
        let admin = self.clone();
        let job = async move {
            let name = name.trim();
            if name.is_empty() {
                return Err("Give the ledger a name.".to_string());
            }
            let mut built = std::collections::BTreeMap::new();
            for (file, source) in &setup.files {
                let wasm = programs::compile(file, source, &admin.sdk)
                    .await
                    .map_err(|e| format!("{file} didn't compile: {e}"))?;
                built.insert(file.clone(), wasm);
            }
            let ledger = setup.found(&admin.library, &admin.name, name, built)?;
            admin.node.cmd_tx.send(net::Cmd::LedgersChanged).ok();
            admin.changed();
            Ok(ledger.id.to_hex())
        };
        let ran = self.background(job);
        async move { ran.await? }
    }

    /// Founds a ledger called `name`, which this device leads, with the files of a new ledger:
    /// its state module, which runs from the start, and a schema, a view and a report to
    /// publish once they're written. Returns its id.
    pub fn found(self: &Arc<Self>, name: String) -> impl Future<Output = Result<String, String>> {
        let admin = self.clone();
        let job = async move {
            let name = name.trim().to_string();
            if name.is_empty() {
                return Err("Give the ledger a name.".to_string());
            }
            let files = programs::starting_files();
            let state = Program::State.file();
            let wasm = programs::compile(&state, &files[&state], &admin.sdk)
                .await
                .map_err(|e| format!("The state module didn't compile: {e}"))?;
            let text = files[&state].clone().into_bytes();
            let source = Source {
                file: state.clone(),
                language: LANGUAGE.into(),
                text: ModuleHash::of(&text),
            };
            let texts = Modules::from([(source.text, text)]);
            let ledger = admin
                .library
                .found_with(&name, &admin.name, wasm, texts, |c| {
                    c.sources = vec![source]
                })
                .map_err(|e| format!("{e:#}"))?;
            admin
                .workspace(&ledger)
                .replace(&admin.data_dir, &ledger.id, files, published(&ledger));
            admin.node.cmd_tx.send(net::Cmd::LedgersChanged).ok();
            admin.changed();
            Ok(ledger.id.to_hex())
        };
        let ran = self.background(job);
        async move { ran.await? }
    }

    /// Takes a ledger and its files off this device. Its other members keep it.
    pub fn remove(&self, id: &str) -> Result<(), String> {
        let ledger = self.ledger(id)?;
        self.library
            .remove(&ledger.id)
            .map_err(|e| format!("{e:#}"))?;
        lock(&self.workspaces).remove(&ledger.id);
        std::fs::remove_dir_all(self.drafts(&ledger.id)).ok();
        self.node.cmd_tx.send(net::Cmd::LedgersChanged).ok();
        self.changed();
        Ok(())
    }

    /// The ledger `id`, and what's written of its programs.
    pub fn ledger_view(&self, id: &str) -> Option<LedgerView> {
        let ledger = self.ledger(id).ok()?;
        let config = ledger.config();
        let me = *self.node.node_id.as_bytes();
        let names = lock(&self.names).clone();
        let called = |key: &[u8; 32]| match config.name_of(key) {
            Some(name) if !name.is_empty() => name.to_string(),
            _ => names
                .get(&to_hex(key))
                .cloned()
                .unwrap_or_else(|| short(key)),
        };
        let connected = self.node.connected();
        let synced = lock(&self.synced).get(&ledger.id.to_hex()).cloned().unwrap_or_default();
        let mut members: Vec<MemberView> = config
            .members
            .iter()
            .map(|m| MemberView {
                key: to_hex(&m.key),
                short: short(&m.key),
                name: m.name.clone(),
                role: m.role.as_str().into(),
                me: m.key == me,
                connected: connected.keys().any(|peer| peer.as_bytes() == &m.key),
                synced: synced.get(&to_hex(&m.key)).map(|at| ago(*at)),
            })
            .collect();
        members.sort_by_key(|m| ["leader", "admin", "member"].iter().position(|r| *r == m.role));
        let lent = |account: &Account| Lent {
            account: account.id(),
            model: account.model.clone(),
            label: format!("{} · {}", llm::pool::label(account), account.model),
        };
        let work = self.workspace(&ledger);
        let published = published(&ledger);
        let files = lock(&work.files).clone();
        let revisions = lock(&work.revisions).clone();
        let files: Vec<FileView> = programs::ordered(&files)
            .into_iter()
            .map(|name| FileView {
                published: published.get(&name) == Some(&files[&name]),
                revision: revisions.get(&name).copied().unwrap_or_default(),
                text: files[&name].clone(),
                name,
            })
            .collect();
        let unpublished = files.iter().any(|f| !f.published) || published.len() != files.len();
        let lineage = ledger.lineage();
        let history = (lineage.configs.iter().enumerate().rev())
            .map(|(i, signed)| {
                let made = &signed.config;
                let changes = match i {
                    0 => vec!["founded it".to_string()],
                    _ => made.changes(&lineage.configs[i - 1].config),
                };
                ConfigView {
                    version: made.version,
                    by: called(&made.signer),
                    made: ago(made.made / 1000),
                    changes,
                }
            })
            .collect();
        let halted = ledger.env().halted().ok().flatten();
        let chat = lock(&work.chat);
        Some(LedgerView {
            id: ledger.id.to_hex(),
            name: config.name.clone(),
            version: config.version,
            leads: config.leads(&me),
            role: config.role_of(&me).map_or("", |r| r.as_str()).into(),
            leaders: config.leaders().map(|m| called(&m.key)).collect(),
            rule: config.rule.clone(),
            members,
            inference: config.inference.iter().map(lent).collect(),
            speech: config.speech.iter().map(lent).collect(),
            files,
            unpublished,
            chat: ChatView {
                lines: chat.lines.clone(),
                busy: chat.busy,
            },
            publishing: lock(&work.publishing).clone(),
            history,
            halted: halted.map(|(entry, why)| format!("at entry {entry}: {why}")),
            replaying: lock(&work.replaying).clone(),
        })
    }

    pub fn rename(&self, id: &str, name: &str) -> Result<(), String> {
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err("Give it a name.".into());
        }
        self.reconfigure(id, |c| c.name = name, Modules::new())
            .map(|_| ())
    }

    /// Changes the CEL expression that says who may write what. Returns how many entries
    /// aren't in effect under it.
    pub fn set_rule(&self, id: &str, rule: &str) -> Result<usize, String> {
        let rule = rule.trim().to_string();
        self.reconfigure(id, |c| c.rule = rule, Modules::new())
            .map(|report| report.rejected.len())
    }

    // members

    /// An invite to a ledger this device leads, or is an admin of, used once: the device that
    /// uses it becomes a member.
    pub fn invite(&self, id: &str) -> Result<String, String> {
        let ledger = self.ledger(id)?;
        let nonce = self
            .library
            .invite(&ledger.id)
            .map_err(|e| format!("{e:#}"))?;
        Ok(self.node.invite(ledger.id, nonce).to_string())
    }

    #[doc(hidden)]
    pub fn library(&self) -> &Library<RedbStore> {
        &self.library
    }

    /// Calls the member `key` (hex) `name`.
    pub fn rename_member(&self, id: &str, key: &str, name: &str) -> Result<(), String> {
        let (key, name) = (key.to_string(), name.trim().to_string());
        self.reconfigure(
            id,
            |c| {
                if let Some(m) = c.members.iter_mut().find(|m| to_hex(&m.key) == key) {
                    m.name = name;
                }
            },
            Modules::new(),
        )
        .map(|_| ())
    }

    /// Takes the member `key` (hex) out. It stops syncing the ledger.
    pub fn remove_member(&self, id: &str, key: &str) -> Result<(), String> {
        let key = key.to_string();
        self.reconfigure(id, |c| c.members.retain(|m| to_hex(&m.key) != key), Modules::new())
            .map(|_| ())
    }

    /// Gives the member `key` (hex) the role `role`: `leader`, `admin` or `member`.
    pub fn set_role(&self, id: &str, key: &str, role: &str) -> Result<(), String> {
        let role = almanac::MemberRole::parse(role).ok_or("That isn't a role.")?;
        let key = key.to_string();
        self.reconfigure(
            id,
            |c| {
                (c.members.iter_mut())
                    .filter(|m| to_hex(&m.key) == key)
                    .for_each(|m| m.role = role)
            },
            Modules::new(),
        )
        .map(|_| ())
    }

    /// Lends the members `model` of the account `account` for `what`, after those lent: its key
    /// goes to every member, and stays in the configs that had it.
    pub fn lend(&self, id: &str, what: Lending, account: &str, model: &str) -> Result<(), String> {
        let lent = lock(&self.ai).lent(account, model)?;
        self.change_lent(id, what, |models| {
            if models.iter().any(|a| a.id() == lent.id() && a.model == lent.model) {
                return Err("It's lent already.".into());
            }
            models.push(lent);
            Ok(())
        })
    }

    /// Stops lending the model `index` of those lent for `what`.
    pub fn stop_lending(&self, id: &str, what: Lending, index: usize) -> Result<(), String> {
        self.change_lent(id, what, |models| {
            (index < models.len())
                .then(|| models.remove(index))
                .map(|_| ())
                .ok_or_else(|| "It isn't lent anymore.".into())
        })
    }

    /// Makes the model `index` of those lent for `what` the first, which apps use.
    pub fn lend_first(&self, id: &str, what: Lending, index: usize) -> Result<(), String> {
        self.change_lent(id, what, |models| {
            (index < models.len())
                .then(|| models[..=index].rotate_right(1))
                .ok_or_else(|| "It isn't lent anymore.".into())
        })
    }

    fn change_lent(
        &self,
        id: &str,
        what: Lending,
        change: impl FnOnce(&mut Vec<Account>) -> Result<(), String>,
    ) -> Result<(), String> {
        let ledger = self.ledger(id)?;
        let mut config = ledger.config();
        let models = match what {
            Lending::Inference => &mut config.inference,
            Lending::Speech => &mut config.speech,
        };
        change(models)?;
        let (inference, speech) = (config.inference, config.speech);
        self.reconfigure(
            id,
            |c| {
                c.inference = inference;
                c.speech = speech;
            },
            Modules::new(),
        )
        .map(|_| ())
    }

    // programs

    fn drafts(&self, id: &LedgerId) -> PathBuf {
        self.data_dir.join("drafts").join(id.to_hex())
    }

    /// What it works on for `ledger`: what's kept of its files, or else what's published, or
    /// else the files of a new ledger.
    fn workspace(&self, ledger: &Ledger<RedbStore>) -> Arc<Workspace> {
        let mut workspaces = lock(&self.workspaces);
        if let Some(work) = workspaces.get(&ledger.id) {
            return work.clone();
        }
        let kept = programs::drafts(&self.drafts(&ledger.id));
        let base = programs::drafts(&self.drafts(&ledger.id).join(BASE));
        let published = published(ledger);
        let (files, base) = match () {
            _ if !kept.is_empty() && !base.is_empty() => (kept, base),
            _ if !kept.is_empty() => (kept, published),
            _ if !published.is_empty() => (published.clone(), published),
            _ => (programs::starting_files(), published),
        };
        let work = Arc::new(Workspace {
            files: Arc::new(Mutex::new(files)),
            base: Mutex::new(base),
            revisions: Mutex::default(),
            chat: Mutex::new(Chat {
                id: almanac_write::random_hex(8),
                ..Chat::default()
            }),
            publishing: Mutex::default(),
            replaying: Mutex::default(),
        });
        workspaces.insert(ledger.id, work.clone());
        work
    }

    /// Brings what changed in the programs another leader published into what's written of
    /// them here, which conflict marks show where both changed the same lines. Returns whether
    /// anything written here was merged with it.
    fn catch_up(&self, ledger: &Ledger<RedbStore>) -> bool {
        let work = self.workspace(ledger);
        let theirs = published(ledger);
        let mut base = lock(&work.base);
        if *base == theirs {
            return false;
        }
        let mut files = lock(&work.files);
        let written = *files != *base;
        let (merged, conflicts) = programs::rebase(&base, &files, &theirs);
        let dir = self.drafts(&ledger.id);
        let mut revisions = lock(&work.revisions);
        for name in files.keys().chain(merged.keys()) {
            if files.get(name) != merged.get(name) {
                *revisions.entry(name.clone()).or_default() += 1;
                write_draft(&dir, name, merged.get(name).map(|t| t.as_str())).ok();
            }
        }
        keep_base(&dir, &theirs);
        (*files, *base) = (merged, theirs);
        drop((files, base, revisions));
        if written {
            let version = ledger.config().version;
            *lock(&work.publishing) = Publishing::Done(match conflicts.as_slice() {
                [] => Ok(format!(
                    "Another leader published v{version}: what it changed is merged into the \
                     files here."
                )),
                _ => Err(format!(
                    "Another leader published v{version}, changing what was changed here too: \
                     {} have both changes, between <<<<<<< and >>>>>>>. Keep what should stay.",
                    conflicts.join(", ")
                )),
            });
        }
        written
    }

    /// Changes a file of a ledger's programs, as typed.
    pub fn edit(&self, id: &str, file: &str, text: String) -> Result<(), String> {
        let ledger = self.ledger(id)?;
        let work = self.workspace(&ledger);
        lock(&work.files).insert(file.to_string(), text.clone());
        write_draft(&self.drafts(&ledger.id), file, Some(&text))?;
        self.changed();
        Ok(())
    }

    /// Adds a program's file, from its template: `view` or `report` with a name, or the
    /// schema. Returns its name.
    pub fn add_file(&self, id: &str, kind: &str, name: &str) -> Result<String, String> {
        let name = name.trim().to_lowercase().replace([' ', '-'], "_");
        let program = match kind {
            "schema" => Program::Schema,
            "view" => Program::of_file(&format!("view_{name}.rs"))?,
            _ => Program::of_file(&format!("report_{name}.rs"))?,
        };
        let ledger = self.ledger(id)?;
        let work = self.workspace(&ledger);
        let file = program.file();
        if lock(&work.files).contains_key(&file) {
            return Err(format!("There's a {file} already."));
        }
        let text = program.template();
        lock(&work.files).insert(file.clone(), text.clone());
        write_draft(&self.drafts(&ledger.id), &file, Some(&text))?;
        self.changed();
        Ok(file)
    }

    /// Deletes a file of a ledger's programs: its program goes once it's published.
    pub fn delete_file(&self, id: &str, file: &str) -> Result<(), String> {
        if Program::of_file(file) == Ok(Program::State) {
            return Err("A ledger always has its state module.".into());
        }
        let ledger = self.ledger(id)?;
        lock(&self.workspace(&ledger).files).remove(file);
        write_draft(&self.drafts(&ledger.id), file, None)?;
        self.changed();
        Ok(())
    }

    /// Puts the files back as they were published.
    pub fn discard(&self, id: &str) -> Result<(), String> {
        let ledger = self.ledger(id)?;
        let files = published(&ledger);
        if files.is_empty() {
            return Err("Nothing of it was published from here yet.".into());
        }
        self.workspace(&ledger)
            .replace(&self.data_dir, &ledger.id, files.clone(), files);
        self.changed();
        Ok(())
    }

    /// Compiles what changed of a ledger's files, and has a new config name what they compiled
    /// to, with their sources. Returns what came of it.
    pub fn publish(self: &Arc<Self>, id: &str) -> impl Future<Output = ()> + use<> {
        let admin = self.clone();
        let started = self.led(id).map(|ledger| {
            let work = self.workspace(&ledger);
            *lock(&work.publishing) = Publishing::Busy;
            self.changed();
            (ledger, work)
        });
        let job = async move {
            let (ledger, work) = started?;
            let result = admin.compile_and_publish(&ledger, &work).await;
            *lock(&work.publishing) = Publishing::Done(result);
            admin.changed();
            Ok::<_, String>(())
        };
        let ran = self.background(job);
        let listener = self.listener.clone();
        async move {
            if let Ok(Err(_)) | Err(_) = ran.await {
                listener();
            }
        }
    }

    async fn compile_and_publish(
        &self,
        ledger: &Ledger<RedbStore>,
        work: &Workspace,
    ) -> Result<String, String> {
        if self.catch_up(ledger) {
            return Err("Another leader published while these were written: what it changed is \
                        merged into them now. Look them over, and publish again."
                .into());
        }
        let files = lock(&work.files).clone();
        if let Some(file) = files.iter().find(|(_, text)| text.contains("<<<<<<< here")) {
            return Err(format!("{} still has conflict marks.", file.0));
        }
        let config = ledger.config();
        let Some(publication) =
            programs::publish(&files, &config, &ledger.modules(), &self.sdk).await?
        else {
            return Ok("It's published as it is already.".into());
        };
        if ledger.config().version != config.version {
            return Err("Another leader published while these compiled: publish again.".into());
        }
        let (next, compiled) = (publication.config, publication.compiled);
        let report = self.reconfigure(
            &ledger.id.to_hex(),
            move |c| {
                (c.state, c.views, c.reports) = (next.state, next.views, next.reports);
                (c.schema, c.sources) = (next.schema, next.sources);
            },
            publication.modules,
        )?;
        let published = published(ledger);
        keep_base(&self.drafts(&ledger.id), &published);
        *lock(&work.base) = published;
        Ok(programs::published_note(compiled, report.rejected.len()))
    }

    /// Runs the entries through the state module again: all of them, rebuilding the state, or
    /// only those it doesn't reflect yet (after it halted, say).
    pub fn replay(self: &Arc<Self>, id: &str, all: bool) -> impl Future<Output = ()> + use<> {
        let admin = self.clone();
        let started = self.ledger(id).map(|ledger| {
            let work = self.workspace(&ledger);
            *lock(&work.replaying) = Publishing::Busy;
            self.changed();
            (ledger, work)
        });
        let job = async move {
            let (ledger, work) = started?;
            let report = tokio::task::spawn_blocking(move || {
                let mut env = ledger.env();
                if all { env.replay() } else { env.catch_up() }
            })
            .await;
            let result = match report {
                Ok(Ok(report)) => Ok(match (&report.halted, report.rejected.len()) {
                    (Some((entry, why)), _) => format!("It halted at entry {entry}: {why}"),
                    (None, 0) => "Every entry went through.".to_string(),
                    (None, n) => format!("Done: {n} of the entries aren't in effect."),
                }),
                Ok(Err(err)) => Err(format!("{err:#}")),
                Err(err) => Err(err.to_string()),
            };
            *lock(&work.replaying) = Publishing::Done(result);
            admin.changed();
            Ok::<_, String>(())
        };
        let ran = self.background(job);
        let listener = self.listener.clone();
        async move {
            if let Ok(Err(_)) | Err(_) = ran.await {
                listener();
            }
        }
    }

    /// Puts ledgers back from their backups (see [`Keeper::restore`]).
    pub fn restore(self: &Arc<Self>, which: String) -> impl Future<Output = Result<String, String>> + use<> {
        let (backups, node) = (self.backups.clone(), self.node.cmd_tx.clone());
        let ran = self.background(async move {
            let result = backups.restore(&which).await;
            node.send(net::Cmd::LedgersChanged).ok();
            result
        });
        async move { ran.await? }
    }

    // the agent

    /// Has the agent answer `said` about a ledger's programs, editing their files as it goes.
    pub fn ask(self: &Arc<Self>, id: &str, said: &str) -> Result<(), String> {
        let said = said.trim().to_string();
        if said.is_empty() {
            return Err("Say what it's to do.".into());
        }
        let provider = lock(&self.ai)
            .provider()
            .ok_or("Pick the model the agent works with first.")?;
        let ledger = self.ledger(id)?;
        let work = self.workspace(&ledger);
        let (mut history, conversation, stop) = {
            let mut chat = lock(&work.chat);
            if chat.busy {
                return Err("It's still answering.".into());
            }
            chat.busy = true;
            chat.stop.reset();
            chat.lines.push(ChatLine {
                kind: LineKind::User,
                text: said.clone(),
            });
            chat.history.push(Turn::User(said));
            (chat.history.clone(), chat.id.clone(), chat.stop.clone())
        };
        self.changed();
        let system = programs::system(&ledger.name());
        let changed = {
            let (work, admin, id) = (work.clone(), Arc::downgrade(self), ledger.id);
            Arc::new(move |file: &str| {
                *lock(&work.revisions).entry(file.to_string()).or_default() += 1;
                let Some(admin) = admin.upgrade() else { return };
                let text = lock(&work.files).get(file).cloned();
                if let Err(err) = write_draft(&admin.drafts(&id), file, text.as_deref()) {
                    *lock(&admin.note) = err;
                }
                admin.changed();
            })
        };
        // it's the user's own computer: the model reaches anything they could
        let mut tools = Bench::new(work.files.clone(), Some(ledger), self.sdk.clone(), changed)
            .fetching(Fetch::new("almanac-admin", Reach::Anywhere));
        let (admin, llm) = (self.clone(), self.llm.clone());
        let job = async move {
            let heard = |event: Event| {
                let line = match event {
                    Event::Said(text) => ChatLine {
                        kind: LineKind::Agent,
                        text,
                    },
                    Event::Step(text) => ChatLine {
                        kind: LineKind::Step,
                        text,
                    },
                    Event::Used(_) => return,
                };
                lock(&work.chat).lines.push(line);
                admin.changed();
            };
            let result = agent::converse(
                &llm,
                &provider,
                &conversation,
                &system,
                &mut history,
                &mut tools,
                MAX_TURNS,
                &heard,
                &stop,
            )
            .await;
            let mut chat = lock(&work.chat);
            chat.history = history;
            chat.busy = false;
            if let Err(err) = result {
                chat.lines.push(ChatLine {
                    kind: LineKind::Error,
                    text: err,
                });
            }
            drop(chat);
            admin.changed();
        };
        self.runtime.spawn(job);
        Ok(())
    }

    /// Stops the agent answering about a ledger's programs, before it uses another tool.
    pub fn stop_chat(&self, id: &str) -> Result<(), String> {
        let ledger = self.ledger(id)?;
        lock(&self.workspace(&ledger).chat).stop.stop();
        Ok(())
    }

    /// Starts the conversation about a ledger's programs over.
    pub fn forget_chat(&self, id: &str) -> Result<(), String> {
        let ledger = self.ledger(id)?;
        let work = self.workspace(&ledger);
        let mut chat = lock(&work.chat);
        if chat.busy {
            return Err("It's still answering.".into());
        }
        *chat = Chat {
            id: almanac_write::random_hex(8),
            ..Chat::default()
        };
        drop(chat);
        self.changed();
        Ok(())
    }

    // models

    pub fn ai(&self) -> AiView {
        let ai = lock(&self.ai);
        let accounts = ai
            .pool()
            .into_iter()
            .map(|listed| AccountView {
                id: listed.account.id(),
                label: listed.label(),
                provider: llm::provider_name(&listed.account.preset, &listed.account.base_url),
                preset: listed.account.preset.clone(),
                base_url: listed.account.base_url.clone(),
                wire: listed.account.wire.as_str().into(),
                has_key: !listed.account.api_key.is_empty(),
                suggestions: listed.suggestions,
                listed: listed.listed,
            })
            .collect();
        AiView {
            accounts,
            agent: ai
                .pick
                .as_ref()
                .map(|p| (p.account.clone(), p.model.clone())),
        }
    }

    /// Changes the accounts and saves them, unless `change` fails: then nothing changes.
    fn change_ai<T>(&self, change: impl FnOnce(&mut Ai) -> Result<T, String>) -> Result<T, String> {
        let mut ai = lock(&self.ai);
        let mut changed = ai.clone();
        let result = change(&mut changed)?;
        save_ai(&self.data_dir, &changed)
            .map_err(|e| format!("Couldn't save the accounts: {e:#}"))?;
        *ai = changed;
        drop(ai);
        self.changed();
        Ok(result)
    }

    /// Adds an account (`id` empty) or changes one: one of [`llm::PRESETS`] by its id, at its
    /// URL (or at `base_url`, speaking `wire`, for `custom`), with `api_key` (or the one it has,
    /// if it's empty). It's asked for its models; if it doesn't list them it's saved all the
    /// same, for its models to be typed. Returns what came of asking.
    pub fn save_account(
        self: &Arc<Self>,
        id: String,
        preset: String,
        base_url: String,
        wire: String,
        api_key: String,
    ) -> impl Future<Output = Result<String, String>> + use<> {
        let account = (|| {
            let preset = llm::preset(&preset).ok_or("Pick a provider.")?;
            let (base_url, wire) = if preset.id == "custom" {
                (base_url, Wire::parse(&wire).unwrap_or(Wire::OpenAi))
            } else {
                (preset.base_url.to_string(), preset.wire)
            };
            let base_url = llm::normalized(&base_url);
            if base_url.is_empty() {
                return Err("Its address, please.".to_string());
            }
            let had = lock(&self.ai).account(&id).cloned();
            if !id.is_empty() && had.is_none() {
                return Err("That account is gone.".into());
            }
            let api_key = match api_key.trim() {
                "" => had.map(|h| h.api_key).unwrap_or_default(),
                key => key.to_string(),
            };
            let account = Account {
                preset: preset.id.to_string(),
                base_url,
                wire,
                api_key,
                model: String::new(),
            };
            Ok((id, account))
        })();
        let admin = self.clone();
        async move {
            let (id, account) = account?;
            let listed = admin.list(&account).await?;
            let (models, note) = match listed {
                Ok(models) if !models.is_empty() => {
                    let note = format!("It has {} models.", models.len());
                    (Some(models), note)
                }
                Ok(_) => (None, "It listed no models: type the one to use.".into()),
                Err(err) => (
                    None,
                    format!("It didn't list its models ({err}): type the one to use."),
                ),
            };
            let first = models
                .as_ref()
                .and_then(|m| m.first().cloned())
                .unwrap_or_default();
            admin.change_ai(|ai| Ok(ai.save(&id, account, models, &first)))?;
            Ok(note)
        }
    }

    /// Asks an account for its models again.
    pub fn list_models(
        self: &Arc<Self>,
        id: String,
    ) -> impl Future<Output = Result<String, String>> + use<> {
        let admin = self.clone();
        let account = lock(&self.ai).account(&id).cloned();
        async move {
            let account = account.ok_or("That account is gone.")?;
            let models = admin
                .list(&account)
                .await?
                .map_err(|e| format!("Couldn't get its models: {e}"))?;
            let note = format!("It has {} models.", models.len());
            admin.change_ai(|ai| {
                ai.models.insert(id, models);
                Ok(())
            })?;
            Ok(note)
        }
    }

    /// What `account` lists as its models, asked away from the UI's thread.
    fn list(
        &self,
        account: &Account,
    ) -> impl Future<Output = Result<Result<Vec<String>, String>, String>> + use<> {
        let (llm, account) = (self.llm.clone(), account.clone());
        self.background(async move {
            llm.models(&account.base_url, account.wire, &account.api_key)
                .await
        })
    }

    /// Forgets an account, with its key. Ledgers that lend it keep it until it's changed there.
    pub fn remove_account(&self, id: &str) -> Result<(), String> {
        self.change_ai(|ai| {
            ai.remove(id);
            Ok(())
        })
    }

    /// Has the agent work with `model` of the account `account`.
    pub fn choose_model(&self, account: &str, model: &str) -> Result<(), String> {
        self.change_ai(|ai| ai.choose(account, model))
    }

    // peers

    pub fn peers(&self) -> PeersView {
        let names = lock(&self.names).clone();
        let mut connected: Vec<String> = self
            .node
            .connected()
            .keys()
            .map(|peer| {
                let id = peer.to_string();
                names
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| peer.fmt_short().to_string())
            })
            .collect();
        connected.sort();
        let reached = self.node.connected();
        let added = lock(&self.tickets)
            .iter()
            .filter_map(|ticket| net::parse_addr(ticket).ok())
            .map(|addr| (addr.id.to_string(), reached.contains_key(&addr.id)))
            .collect();
        PeersView {
            node_id: self.node.node_id.to_string(),
            connected,
            added,
            note: lock(&self.note).clone(),
        }
    }

    /// Keeps connected to the peer a ticket reaches, which isn't found by its key alone.
    pub fn add_peer(&self, ticket: &str) -> Result<(), String> {
        let ticket = ticket.trim().to_string();
        let key = net::parse_addr(&ticket).map_err(|e| format!("That's not a ticket: {e}"))?.id;
        let mut tickets = lock(&self.tickets);
        tickets.retain(|t| net::parse_addr(t).is_ok_and(|addr| addr.id != key));
        tickets.push(ticket.clone());
        write_json(&self.data_dir, "peers.json", &*tickets)?;
        drop(tickets);
        self.node.cmd_tx.send(net::Cmd::Connect { peer: ticket }).ok();
        self.changed();
        Ok(())
    }

    /// Stops keeping the peer `key` added by its ticket.
    pub fn remove_peer(&self, key: &str) -> Result<(), String> {
        let peer = net::parse_addr(key).map_err(|_| "That's not a peer.".to_string())?.id;
        let mut tickets = lock(&self.tickets);
        tickets.retain(|t| net::parse_addr(t).is_ok_and(|addr| addr.id != peer));
        write_json(&self.data_dir, "peers.json", &*tickets)?;
        drop(tickets);
        self.node.cmd_tx.send(net::Cmd::Disconnect { peer }).ok();
        self.changed();
        Ok(())
    }

    /// Becomes a member of the ledger an invite is to, and joins it.
    pub fn join(&self, code: &str) -> Result<(), String> {
        let invite: almanac_node::Invite = code.parse().map_err(|e| format!("{e}"))?;
        if self.library.contains(&invite.ledger) {
            return Err("That ledger is here already.".into());
        }
        self.node
            .cmd_tx
            .send(net::Cmd::Join { invite })
            .map_err(|_| "The node stopped.".to_string())
    }
}

impl Workspace {
    /// Puts `files` in place of what's being written, keeping them, for editors to show, as
    /// written from `base`, what was published.
    fn replace(&self, data_dir: &Path, id: &LedgerId, files: Files, base: Files) {
        let dir = data_dir.join("drafts").join(id.to_hex());
        std::fs::remove_dir_all(&dir).ok();
        let (mut from, mut written) = (lock(&self.base), lock(&self.files));
        let mut revisions = lock(&self.revisions);
        for (name, text) in &files {
            write_draft(&dir, name, Some(text)).ok();
            *revisions.entry(name.clone()).or_default() += 1;
        }
        keep_base(&dir, &base);
        (*written, *from) = (files, base);
    }
}

/// Where the files being written in `drafts/<ledger>/` keep what they were written from.
const BASE: &str = ".base";

fn keep_base(drafts: &Path, base: &Files) {
    let dir = drafts.join(BASE);
    std::fs::remove_dir_all(&dir).ok();
    for (name, text) in base {
        write_draft(&dir, name, Some(text)).ok();
    }
}

/// The files of a ledger's programs as they're published.
fn published(ledger: &Ledger<RedbStore>) -> Files {
    programs::published(&ledger.config(), &ledger.modules())
}

/// Written aside and renamed, readable only by its owner, as it has the keys.
fn save_ai(data_dir: &Path, ai: &Ai) -> anyhow::Result<()> {
    let path = data_dir.join("ai.json");
    let partial = path.with_extension("json.partial");
    std::fs::write(&partial, serde_json::to_vec_pretty(ai)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&partial, &path)?;
    Ok(())
}
