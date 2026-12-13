//! What the admin app does, behind its UI: it's a peer like the others (it holds ledgers and syncs
//! them with their members over iroh), which founds ledgers and leads them. For each it keeps the
//! files of its programs as they're being written (see [`rigatonn_write::programs`]), which a
//! model edits too, in a conversation, until they're published: compiled, and named in a new
//! config with their sources. Its own accounts with providers of models are in `ai.json`, and a
//! ledger's leader lends its members one of them for dictation, in the ledger's config.
//!
//! Its data is under `DATA_DIR`, or `rigatonn-admin` in the platform's data directory:
//! `ledgers/`, `iroh.key`, `ai.json`, `peers` (the tickets of peers it keeps connected to), and
//! `drafts/<ledger>/`, the files of each ledger's programs as they're being written.

use futures_channel::oneshot;
use rigatonn::{Config, LedgerId, Member, ModuleHash, Modules, RedbStore, Source};
use rigatonn_common::{ai::Account, entry::to_hex};
use rigatonn_llm::{self as llm, Ai, Client, Turn, Wire};
use rigatonn_node::{
    Ledger, Library,
    library::lock,
    net::{self, Handle},
};
use rigatonn_write::{
    agent::{self, Event},
    programs::{self, Bench, Files, LANGUAGE, Program},
};
use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// Replies the model may take to answer one message.
const MAX_TURNS: usize = 40;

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
    /// this device leads it: it changes its config
    pub leads: bool,
    /// who does, by name or a few characters of its key
    pub leader: String,
    /// the member the leader offers to lead, by name, if it offers it to one
    pub offered_to: Option<String>,
    /// that's this device, which can take over
    pub offered_to_me: bool,
    pub rule: String,
    pub members: Vec<MemberView>,
    /// the peers connected that aren't members, which its leader can add
    pub newcomers: Vec<Newcomer>,
    /// the models it lends for dictation and speech, if any
    pub dictation: Option<Lent>,
    pub speech: Option<Lent>,
    /// the files of its programs, as they're being written, in their order
    pub files: Vec<FileView>,
    /// a file differs from what's published
    pub unpublished: bool,
    pub chat: ChatView,
    /// what came of publishing last, or of the work publishing does now
    pub publishing: Publishing,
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
    pub leader: bool,
    pub offered: bool,
    pub me: bool,
}

/// A peer connected that isn't a member of the ledger.
#[derive(Clone, Debug, PartialEq)]
pub struct Newcomer {
    /// its key, hex
    pub key: String,
    /// what it calls itself, or a few characters of its key
    pub name: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileView {
    pub name: String,
    pub text: String,
    /// goes up when it's changed other than by typing (the model, a reset), for an editor to
    /// take what it has now
    pub revision: u64,
    /// it's as it was published; new and changed files aren't
    pub published: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChatView {
    pub lines: Vec<ChatLine>,
    /// the model is answering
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
    /// what the model said
    Model,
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
    pub id: String,
    /// what it's called: its name, or its provider's
    pub label: String,
    pub name: String,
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
    pub ticket: String,
    /// the peers connected, by name where it's known
    pub connected: Vec<String>,
    /// what went wrong lately with peers, if anything
    pub note: String,
}

/// What the admin works on for a ledger: the files of its programs, the conversation about them,
/// and publishing them.
struct Workspace {
    files: Arc<Mutex<Files>>,
    revisions: Mutex<HashMap<String, u64>>,
    chat: Mutex<Chat>,
    publishing: Mutex<Publishing>,
}

#[derive(Default)]
struct Chat {
    lines: Vec<ChatLine>,
    /// what the model was told and answered, for it to follow
    history: Vec<Turn>,
    /// told to the provider with every request of the conversation
    id: String,
    busy: bool,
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
    note: Mutex<String>,
    runtime: tokio::runtime::Runtime,
    listener: Listener,
}

fn short(key: &[u8; 32]) -> String {
    to_hex(key)[..12].to_string()
}

impl Admin {
    /// Opens the admin's data in `data_dir` (made if it's not there), its node going by `name`.
    /// `listener` hears whenever anything changed.
    pub fn open(data_dir: PathBuf, name: String, listener: Listener) -> Result<Arc<Admin>, String> {
        let fail = |e: anyhow::Error| format!("{e:#}");
        std::fs::create_dir_all(&data_dir).map_err(|e| e.to_string())?;
        let sdk = std::env::var_os("RIGATONN_WASM_SDK")
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join("wasm-sdk"));
        if !rigatonn_write::compile::available(&sdk) {
            return Err(format!(
                "There's no wasm SDK to compile programs with in {}: build one with `just \
                 wasm-sdk`, or say where it is in RIGATONN_WASM_SDK.",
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
        let ai = std::fs::read(data_dir.join("ai.json"))
            .ok()
            .and_then(|json| serde_json::from_slice(&json).ok())
            .unwrap_or_default();
        let admin = Arc::new(Admin {
            library,
            node,
            name,
            sdk,
            ai: Mutex::new(ai),
            llm: Arc::new(Client::new("rigatonn-admin")),
            workspaces: Mutex::default(),
            names: Mutex::default(),
            note: Mutex::new(problems.join("\n")),
            runtime,
            listener,
            data_dir,
        });
        for peer in admin.saved_peers() {
            admin.node.cmd_tx.send(net::Cmd::Connect { peer }).ok();
        }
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
            return Err("Only its leader changes a ledger.".into());
        }
        Ok(ledger)
    }

    /// Changes the config of a ledger it leads, and tells its peers.
    fn reconfigure(
        &self,
        id: &str,
        change: impl FnOnce(&mut Config),
        modules: Modules,
    ) -> Result<rigatonn::ApplyReport, String> {
        let ledger = self.led(id)?;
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
                .replace(&admin.data_dir, &ledger.id, files);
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
        let mut members: Vec<MemberView> = config
            .members
            .iter()
            .map(|m| MemberView {
                key: to_hex(&m.key),
                short: short(&m.key),
                name: m.name.clone(),
                leader: m.key == config.leader,
                offered: config.offered_to == Some(m.key),
                me: m.key == me,
            })
            .collect();
        members.sort_by_key(|m| !m.leader);
        let mut newcomers: Vec<Newcomer> = self
            .node
            .connected()
            .keys()
            .filter(|peer| !config.is_member(peer.as_bytes()))
            .map(|peer| Newcomer {
                key: to_hex(peer.as_bytes()),
                name: names
                    .get(&peer.to_string())
                    .cloned()
                    .unwrap_or_else(|| short(peer.as_bytes())),
            })
            .collect();
        newcomers.sort_by(|a, b| a.name.cmp(&b.name));
        let lent = |account: &Account| Lent {
            account: account.id.clone(),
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
        let chat = lock(&work.chat);
        Some(LedgerView {
            id: ledger.id.to_hex(),
            name: config.name.clone(),
            version: config.version,
            leads: config.leader == me,
            leader: called(&config.leader),
            offered_to: config.offered_to.as_ref().map(called),
            offered_to_me: config.offered_to == Some(me),
            rule: config.rule.clone(),
            members,
            newcomers,
            dictation: config.dictation.as_ref().map(|d| lent(&d.chat)),
            speech: config
                .dictation
                .as_ref()
                .and_then(|d| d.speech.as_ref())
                .map(lent),
            files,
            unpublished,
            chat: ChatView {
                lines: chat.lines.clone(),
                busy: chat.busy,
            },
            publishing: lock(&work.publishing).clone(),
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

    /// Makes the peer whose key (or ticket) is `key` a member, called `name`.
    pub fn add_member(&self, id: &str, key: &str, name: &str) -> Result<(), String> {
        let key = key.trim();
        let key = net::parse_addr(key)
            .map_err(|_| "That's not a peer's key or ticket.".to_string())?
            .id;
        let key = *key.as_bytes();
        if self.ledger(id)?.config().is_member(&key) {
            return Err("It's a member already.".into());
        }
        let name = name.trim().to_string();
        self.reconfigure(id, |c| c.members.push(Member { key, name }), Modules::new())
            .map(|_| ())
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
        let config = self.ledger(id)?.config();
        if to_hex(&config.leader) == key {
            return Err("The leader can't be taken out: offer it to another member first.".into());
        }
        self.reconfigure(
            id,
            |c| {
                c.members.retain(|m| to_hex(&m.key) != key);
                if c.offered_to.is_some_and(|k| to_hex(&k) == key) {
                    c.offered_to = None;
                }
            },
            Modules::new(),
        )
        .map(|_| ())
    }

    /// Offers the member `key` (hex) to lead the ledger, which it does once it takes over; or,
    /// without one, takes the offer back.
    pub fn offer_lead(&self, id: &str, key: Option<&str>) -> Result<(), String> {
        let config = self.ledger(id)?.config();
        let to = match key {
            Some(key) => Some(
                config
                    .members
                    .iter()
                    .find(|m| to_hex(&m.key) == key)
                    .ok_or("That's not a member.")?
                    .key,
            ),
            None => None,
        };
        self.reconfigure(id, |c| c.offered_to = to, Modules::new())
            .map(|_| ())
    }

    /// Leads a ledger whose leader offers this device to lead it.
    pub fn take_over(&self, id: &str) -> Result<(), String> {
        let ledger = self.ledger(id)?;
        self.library
            .take_over(&ledger.id)
            .map_err(|e| format!("{e:#}"))?;
        self.spread(&ledger.id);
        self.changed();
        Ok(())
    }

    /// Lends the members a model for dictation, `model` of the account `account`, and one for
    /// speech, or none (an empty account): their keys go to every member, and stay in the
    /// configs that had them.
    pub fn set_dictation(
        &self,
        id: &str,
        chat: (&str, &str),
        speech: (&str, &str),
    ) -> Result<(), String> {
        let ai = lock(&self.ai).clone();
        let lend = |(account, model): (&str, &str)| match account {
            "" => Ok(None),
            account => ai.lent(account, model).map(Some),
        };
        let dictation = match (lend(chat)?, lend(speech)?) {
            (Some(chat), speech) => Some(rigatonn::Dictation { chat, speech }),
            (None, None) => None,
            (None, Some(_)) => return Err("Speech is only for dictation: pick its model.".into()),
        };
        self.reconfigure(id, |c| c.dictation = dictation, Modules::new())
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
        let dir = self.drafts(&ledger.id);
        let kept: Files = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                let text = std::fs::read_to_string(entry.path()).ok()?;
                Some((name, text))
            })
            .collect();
        let published = published(ledger);
        let files = match () {
            _ if !kept.is_empty() => kept,
            _ if !published.is_empty() => published,
            _ => programs::starting_files(),
        };
        let work = Arc::new(Workspace {
            files: Arc::new(Mutex::new(files)),
            revisions: Mutex::default(),
            chat: Mutex::new(Chat {
                id: rigatonn_write::random_hex(8),
                ..Chat::default()
            }),
            publishing: Mutex::default(),
        });
        workspaces.insert(ledger.id, work.clone());
        work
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
            .replace(&self.data_dir, &ledger.id, files);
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
        let files = lock(&work.files).clone();
        let config = ledger.config();
        let built = ledger.modules();
        if !files.contains_key(&Program::State.file()) {
            return Err("A ledger needs its state module, state.rs.".into());
        }
        let published = published(ledger);
        // what each program runs now, if it was published as it is
        let running = |program: &Program| match program {
            Program::State => Some(config.state),
            Program::Schema => config.schema,
            Program::View(name) => config.view(name).map(|m| m.module),
            Program::Report(name) => config.report(name).map(|m| m.module),
        };
        let mut modules = Modules::new();
        let mut hashes: Vec<(Program, ModuleHash)> = Vec::new();
        let mut failed = Vec::new();
        let mut compiled = 0;
        for name in programs::ordered(&files) {
            let program = Program::of_file(&name)?;
            let text = &files[&name];
            let kept = running(&program)
                .filter(|hash| published.get(&name) == Some(text) && built.contains_key(hash));
            if let Some(hash) = kept {
                hashes.push((program, hash));
                continue;
            }
            match programs::compile(&name, text, &self.sdk).await {
                Ok(wasm) => {
                    let hash = ModuleHash::of(&wasm);
                    modules.insert(hash, wasm);
                    hashes.push((program, hash));
                    compiled += 1;
                }
                Err(err) => failed.push(format!("{name}: {err}")),
            }
        }
        if !failed.is_empty() {
            return Err(failed.join("\n\n"));
        }
        let mut sources = Vec::new();
        for file in programs::ordered(&files) {
            let text = files[&file].clone().into_bytes();
            let hash = ModuleHash::of(&text);
            if !built.contains_key(&hash) {
                modules.insert(hash, text);
            }
            sources.push(Source {
                file,
                language: LANGUAGE.into(),
                text: hash,
            });
        }
        let mut next = config.clone();
        next.views.clear();
        next.reports.clear();
        next.schema = None;
        for (program, hash) in &hashes {
            match program {
                Program::State => next.state = *hash,
                Program::Schema => next.schema = Some(*hash),
                Program::View(name) => next.views.push(rigatonn::Module {
                    name: name.clone(),
                    module: *hash,
                }),
                Program::Report(name) => next.reports.push(rigatonn::Module {
                    name: name.clone(),
                    module: *hash,
                }),
            }
        }
        next.sources = sources;
        if next == config {
            return Ok("It's published as it is already.".into());
        }
        let id = ledger.id.to_hex();
        // the version is the next one's, whatever the change says
        let report = self.reconfigure(&id, move |c| *c = next, modules)?;
        Ok(match (compiled, report.rejected.len()) {
            (0, 0) => "Published.".to_string(),
            (n, 0) => format!("Compiled {n} and published."),
            (_, n) => format!("Published, but {n} of the entries aren't in effect under it."),
        })
    }

    // the agent

    /// Has the model answer `said` about a ledger's programs, editing their files as it goes.
    pub fn ask(self: &Arc<Self>, id: &str, said: &str) -> Result<(), String> {
        let said = said.trim().to_string();
        if said.is_empty() {
            return Err("Say what it's to do.".into());
        }
        let provider = lock(&self.ai)
            .provider()
            .ok_or("Pick a model for the agent in Models first.")?;
        let ledger = self.ledger(id)?;
        let work = self.workspace(&ledger);
        let (mut history, conversation) = {
            let mut chat = lock(&work.chat);
            if chat.busy {
                return Err("It's still answering.".into());
            }
            chat.busy = true;
            chat.lines.push(ChatLine {
                kind: LineKind::User,
                text: said.clone(),
            });
            chat.history.push(Turn::User(said));
            (chat.history.clone(), chat.id.clone())
        };
        self.changed();
        let system = format!(
            "{}\n\n## This ledger\n\nIt's called {}. Its leader publishes the files.",
            programs::PROMPT,
            ledger.name()
        );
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
        let mut tools = Bench {
            files: work.files.clone(),
            ledger: Some(ledger),
            sdk: self.sdk.clone(),
            changed,
        };
        let (admin, llm) = (self.clone(), self.llm.clone());
        let job = async move {
            let heard = |event: Event| {
                let line = match event {
                    Event::Said(text) => ChatLine {
                        kind: LineKind::Model,
                        text,
                    },
                    Event::Step(text) => ChatLine {
                        kind: LineKind::Step,
                        text,
                    },
                    Event::Used(_) | Event::Done(_) => return,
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

    /// Starts the conversation about a ledger's programs over.
    pub fn forget_chat(&self, id: &str) -> Result<(), String> {
        let ledger = self.ledger(id)?;
        let work = self.workspace(&ledger);
        let mut chat = lock(&work.chat);
        if chat.busy {
            return Err("It's still answering.".into());
        }
        *chat = Chat {
            id: rigatonn_write::random_hex(8),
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
                id: listed.account.id.clone(),
                label: listed.label(),
                name: listed.account.name.clone(),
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
        name: String,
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
            Ok(Account {
                id,
                name: name.trim().to_string(),
                preset: preset.id.to_string(),
                base_url,
                wire,
                api_key,
                model: String::new(),
            })
        })();
        let admin = self.clone();
        async move {
            let account = account?;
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
            admin.change_ai(|ai| Ok(ai.save(account, models, &first)))?;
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

    fn saved_peers(&self) -> Vec<String> {
        std::fs::read_to_string(self.data_dir.join("peers"))
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect()
    }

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
        PeersView {
            node_id: self.node.node_id.to_string(),
            ticket: self.node.ticket(),
            connected,
            note: lock(&self.note).clone(),
        }
    }

    /// Connects to a peer (its ticket or key), now and whenever the admin opens.
    pub fn connect(&self, peer: &str) -> Result<(), String> {
        let peer = peer.trim().to_string();
        if peer.is_empty() {
            return Err("Which peer? Enter its ticket or key.".into());
        }
        self.node
            .cmd_tx
            .send(net::Cmd::Connect { peer: peer.clone() })
            .map_err(|_| "The node stopped.".to_string())?;
        let mut peers = self.saved_peers();
        if !peers.contains(&peer) {
            peers.push(peer);
            std::fs::write(self.data_dir.join("peers"), peers.join("\n"))
                .map_err(|e| format!("Couldn't keep it: {e}"))?;
        }
        self.changed();
        Ok(())
    }
}

impl Workspace {
    /// Puts `files` in place of what's being written, keeping them, for editors to show.
    fn replace(&self, data_dir: &Path, id: &LedgerId, files: Files) {
        let dir = data_dir.join("drafts").join(id.to_hex());
        std::fs::remove_dir_all(&dir).ok();
        let mut revisions = lock(&self.revisions);
        for (name, text) in &files {
            write_draft(&dir, name, Some(text)).ok();
            *revisions.entry(name.clone()).or_default() += 1;
        }
        *lock(&self.files) = files;
    }
}

/// The files of a ledger's programs as they're published: the sources its config names, those
/// that are here. A member that's still fetching one has the others.
fn published(ledger: &Ledger<RedbStore>) -> Files {
    let texts = ledger.modules();
    ledger
        .config()
        .sources
        .into_iter()
        .filter_map(|source| {
            let text = texts.get(&source.text)?;
            Some((source.file, String::from_utf8_lossy(text).into_owned()))
        })
        .collect()
}

/// Keeps a file being written in `dir`, or forgets it.
fn write_draft(dir: &Path, file: &str, text: Option<&str>) -> Result<(), String> {
    // only a program's name, never a path
    Program::of_file(file)?;
    let path = dir.join(file);
    let done = match text {
        Some(text) => std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&path, text)),
        None => match std::fs::remove_file(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        },
    };
    done.map_err(|e| format!("Couldn't keep {file}: {e}"))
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
