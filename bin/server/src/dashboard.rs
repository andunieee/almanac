//! The admin dashboard: a [hyperb](https://github.com/hypereffect/hyperb) app to see the
//! ledgers, choose and set up the views the server publishes and who may open them, and manage
//! the users, the API keys and the admins. It answers over HTTP (`hyperb://<host>:<admin
//! port>`, which `/admin` opens in a web renderer for browsers) and over iroh
//! (`hyperb://<endpoint id>`).
//!
//! Every renderer proves a key, and only the admins' get in. Any other gets a pairing code,
//! which an admin approves in the dashboard. While there are no admins, the code the server
//! prints when it starts makes the first one.

use crate::{
    ai::{
        llm::{self, Account, PRESETS, Use, Wire},
        writer,
    },
    api::AppState,
    settings::{self, Admin, ApiKey, BUILTIN_VIEWS, User, View, ViewKind},
    views,
};
use hypereffect::{
    Action, App, FileInfo, Files, Handler, Map, Outbox, RendererMessage, Value, cel, json,
    vtree::{self, Node},
};
use hyperserve::{Identity, PublicKey, Session};
use rigatonn_common::entry::to_hex;
use rigatonn_serve::agent;
use rigatonn_serve::write::ledger::{self, Sources, What, Writing};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::{Instant, interval_at};

/// How often a session looks for changes made elsewhere.
const WATCH_MS: u32 = 1500;
/// How long a pairing request waits for an admin, in seconds.
const PAIRING_TTL: u64 = 3600;
const MAX_WASM: u64 = 64 * 1024 * 1024;

/// What every dashboard session works on.
pub struct Shared {
    pub state: Arc<AppState>,
    pub pairing: Pairing,
    /// `hyperb://<host>:<admin port>`
    pub http: String,
    /// `hyperb://<endpoint id>`, when iroh is on
    pub iroh: Option<String>,
    /// where the API and the views are reached from outside, `http://<host>:<port>`
    pub public: String,
    pub llm: Arc<llm::Client>,
    /// what views are compiled with (see `crate::compile`)
    pub sdk: std::path::PathBuf,
}

/// What work done away from a session tells it when it's done.
enum Done {
    /// what an account listed, to save it (`save`) or to know its models
    Models {
        account: Account,
        save: bool,
        result: Result<Vec<String>, String>,
    },
    /// a ledger shares an account, or stops
    Shared {
        ledger: String,
        result: Result<(), String>,
    },
    Writer(agent::Event),
}

/// Renderers waiting to be let in.
#[derive(Default)]
pub struct Pairing {
    /// makes the first admin, while there's none
    pub setup: Mutex<Option<String>>,
    requests: Mutex<Vec<Request>>,
}

#[derive(Clone)]
struct Request {
    key: String,
    code: String,
    at: u64,
}

impl Pairing {
    /// A code for `key` to show, which an admin sees beside it.
    fn request(&self, key: &str) -> String {
        let now = rigatonn::now_secs();
        let mut requests = self.requests.lock().unwrap();
        requests.retain(|r| now.saturating_sub(r.at) < PAIRING_TTL);
        if let Some(request) = requests.iter().find(|r| r.key == key) {
            return request.code.clone();
        }
        let code = settings::random_hex(3).to_uppercase();
        let code = format!("{}-{}", &code[..3], &code[3..]);
        requests.push(Request {
            key: key.to_string(),
            code: code.clone(),
            at: now,
        });
        code
    }

    fn take(&self, key: &str) -> Option<Request> {
        let mut requests = self.requests.lock().unwrap();
        let at = requests.iter().position(|r| r.key == key)?;
        Some(requests.remove(at))
    }

    fn list(&self) -> Vec<Request> {
        let now = rigatonn::now_secs();
        let mut requests = self.requests.lock().unwrap();
        requests.retain(|r| now.saturating_sub(r.at) < PAIRING_TTL);
        requests.clone()
    }
}

/// The dashboard's iroh key, kept in `admin.key`, made up the first time.
pub fn identity(data_dir: &Path) -> anyhow::Result<Identity> {
    let path = data_dir.join("admin.key");
    if let Ok(bytes) = std::fs::read(&path)
        && let Ok(secret) = <[u8; 32]>::try_from(bytes.as_slice())
    {
        return Ok(Identity::from_secret(secret));
    }
    let identity = Identity::generate();
    std::fs::write(&path, identity.secret())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(identity)
}

pub async fn serve_http(listener: std::net::TcpListener, shared: Arc<Shared>) {
    let result = hyperserve::http::serve_on("rigatonn dashboard", listener, &Default::default(), {
        move |session: Session| {
            let shared = shared.clone();
            async move { run(session, shared).await }
        }
    })
    .await;
    if let Err(err) = result {
        eprintln!("the dashboard over http stopped: {err}");
    }
}

pub async fn serve_iroh(identity: Identity, shared: Arc<Shared>) {
    let result = hyperserve::iroh::serve("rigatonn dashboard", identity, move |session| {
        let shared = shared.clone();
        async move { run(session, shared).await }
    })
    .await;
    if let Err(err) = result {
        eprintln!("the dashboard over iroh stopped: {err}");
    }
}

/// Drives a dashboard over a session until the caller hangs up, as `hyperserve::run_app` does
/// with an older hypereffect: this one has files, to upload views with.
async fn run(mut session: Session, shared: Arc<Shared>) {
    let (done, mut finished) = tokio::sync::mpsc::unbounded_channel();
    let mut app = Dashboard::new(shared, session.key, done);
    let mut out = Outbox::new();
    let mut started = false;
    let every = Duration::from_millis(WATCH_MS.into());
    let mut ticker = interval_at(Instant::now() + every, every);
    loop {
        let chunk = out.take();
        if !chunk.is_empty() && session.output.send(chunk).is_err() {
            break;
        }
        tokio::select! {
            line = session.input.recv() => match line.as_deref().map(RendererMessage::parse) {
                None => break,
                Some(Ok(RendererMessage::Hello(hello))) if !started => {
                    started = true;
                    app.hello(&mut out, &hello);
                }
                Some(Ok(RendererMessage::Action(action))) if started => {
                    app.action(&mut out, &action)
                }
                Some(Ok(RendererMessage::File(chunk))) if started => {
                    app.files.receive(chunk);
                }
                Some(_) => {}
            },
            _ = ticker.tick(), if started => app.tick(&mut out, now_ms()),
            Some(done) = finished.recv() => app.finished(&mut out, done),
        }
    }
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
        * 1000.0
}

/// One session of the dashboard.
struct Dashboard {
    shared: Arc<Shared>,
    key: PublicKey,
    files: Files,
    /// what the renderer shows
    shown: Option<Node>,
    /// whether the caller was an admin when it was last drawn
    admitted: bool,
    /// the settings and ledgers it was drawn from, to tell when they change
    seen: (u64, usize, u64),
    /// the views whose fields were filled in, so what's typed there isn't overwritten
    loaded: Vec<String>,
    /// where work done away from the session reports
    done: tokio::sync::mpsc::UnboundedSender<Done>,
    /// what a model writing a view or a ledger's module went through, while it does and after;
    /// whether it's still at it, and whether it writes a ledger's module (or a view)
    writing: Vec<(bool, String)>,
    busy: bool,
    modules: bool,
}

/// A signal as trimmed text.
fn text(action: &Action, path: &str) -> String {
    match action.signal(path) {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn flag(action: &Action, path: &str) -> bool {
    matches!(action.signal(path), Some(Value::Bool(true)))
}

fn feedback(kind: &str, text: impl Into<String>) -> Value {
    json!({ "kind": kind, "text": text.into() })
}

/// A notice showing what `at` says, when it says something.
fn notice(id: &str, at: &str) -> Node {
    // `has()` fails when what's before the last field is missing: each level is checked
    let mut levels = Vec::new();
    let mut path = String::from("s");
    for part in at.split('.').chain(["text"]) {
        path = format!("{path}.{part}");
        levels.push(format!("has({path})"));
    }
    let said = levels.join(" && ");
    vtree::notice(id)
        .variant(cel(format!(
            "{said} && has(s.{at}.kind) ? s.{at}.kind : 'info'"
        )))
        .text(cel(format!("{said} ? s.{at}.text : ''")))
        .visible(cel(format!("{said} && s.{at}.text != ''")))
}

/// Where a view's fields are, under `views`: signal paths have no dashes, and view ids no
/// underscores.
fn view_key(id: &str) -> String {
    format!("v_{}", id.replace('-', "_"))
}

/// Where something named `name` is in a signal path: any name, as hex.
fn name_key(name: &str) -> String {
    format!("n{}", to_hex(name.as_bytes()))
}

fn short(key: &str) -> &str {
    &key[..key.len().min(12)]
}

impl Dashboard {
    fn new(
        shared: Arc<Shared>,
        key: PublicKey,
        done: tokio::sync::mpsc::UnboundedSender<Done>,
    ) -> Self {
        Dashboard {
            done,
            writing: Vec::new(),
            busy: false,
            modules: false,
            shared,
            key,
            files: Files::new(),
            shown: None,
            admitted: false,
            seen: (u64::MAX, 0, 0),
            loaded: Vec::new(),
        }
    }

    fn is_admin(&self) -> bool {
        let key = self.key.to_string();
        self.shared
            .state
            .settings
            .read()
            .admins
            .iter()
            .any(|a| a.key == key)
    }

    fn seen_now(&self) -> (u64, usize, u64) {
        let ledgers = self.shared.state.peer.library.list();
        (
            self.shared.state.settings.generation(),
            ledgers.len(),
            // a new config may share accounts, or stop
            ledgers.iter().map(|l| l.config().version).sum(),
        )
    }

    /// Draws what the caller may see now, sending only what changed.
    fn draw(&mut self, out: &mut Outbox) {
        self.admitted = self.is_admin();
        self.seen = self.seen_now();
        let tree = if self.admitted {
            self.fill_fields(out);
            self.fill_ai_fields(out);
            self.dashboard()
        } else {
            self.pairing()
        };
        let messages = match &self.shown {
            Some(shown) => vtree::diff(shown, &tree),
            None => vtree::render(&tree),
        };
        for message in messages {
            out.send(message);
        }
        self.shown = Some(tree);
    }

    // The pairing screen

    fn pairing(&self) -> Node {
        let key = self.key.to_string();
        let code = self.shared.pairing.request(&key);
        let setup = self.shared.pairing.setup.lock().unwrap().is_some();
        vtree::column("main").children([
            vtree::text("title").variant("h1").text("rigatonn server"),
            vtree::text("pair-about").text(
                "This device isn't an admin of this server yet. An admin lets it in from the \
                 dashboard's Admins tab, where this code shows:",
            ),
            vtree::text("pair-code").variant("h2").text(code),
            vtree::text("pair-key")
                .variant("caption")
                .text(format!("This device's key: {key}")),
            vtree::card("pair-setup")
                .title("First admin")
                .visible(setup)
                .children([
                    vtree::text("pair-setup-about").variant("caption").text(
                        "The server has no admins yet. Enter the setup code it printed when it \
                         started to be the first.",
                    ),
                    vtree::input("pair-setup-code")
                        .label("Setup code")
                        .bind("pair.setup"),
                    vtree::button("pair-setup-go")
                        .label("Become an admin")
                        .variant("primary")
                        .on_press(Handler::action("setup")),
                ]),
            notice("pair-result", "pair.result"),
        ])
    }

    fn setup(&mut self, out: &mut Outbox, action: &Action) {
        let entered = text(action, "pair.setup").to_uppercase();
        let mut setup = self.shared.pairing.setup.lock().unwrap();
        let matches = setup.as_ref().is_some_and(|code| *code == entered);
        if !matches {
            out.signal(
                json!({ "pair": { "result": feedback("failure", "That's not the setup code.") } }),
            );
            return;
        }
        let key = self.key.to_string();
        let added = self.shared.state.settings.change(|s| {
            s.admins.push(Admin {
                key,
                name: "first admin".into(),
            });
            Ok(())
        });
        match added {
            Ok(()) => {
                *setup = None;
                drop(setup);
                self.shared.pairing.take(&self.key.to_string());
                self.draw(out);
            }
            Err(err) => out.signal(json!({ "pair": { "result": feedback("failure", err) } })),
        }
    }

    // The dashboard

    fn dashboard(&self) -> Node {
        let settings = self.shared.state.settings.get();
        vtree::column("main").children([
            vtree::text("title").variant("h1").text("rigatonn server"),
            vtree::text("subtitle").variant("caption").text(format!(
                "{} · node {}",
                self.shared.state.peer.name, self.shared.state.peer.node.node_id
            )),
            vtree::tabs("tabs").bind("tab").children([
                vtree::tab("tab-server")
                    .label("Server")
                    .children(self.server_tab()),
                vtree::tab("tab-views")
                    .label("Views")
                    .children(self.views_tab(&settings)),
                vtree::tab("tab-users")
                    .label("Users")
                    .children(self.users_tab(&settings)),
                vtree::tab("tab-keys")
                    .label("API keys")
                    .children(self.keys_tab(&settings)),
                vtree::tab("tab-admins")
                    .label("Admins")
                    .children(self.admins_tab(&settings)),
                vtree::tab("tab-ai")
                    .label("AI")
                    .children(self.ai_tab(&settings)),
            ]),
        ])
    }

    fn server_tab(&self) -> Vec<Node> {
        let state = &self.shared.state;
        let mut nodes = vec![
            vtree::text("server-api").text(format!(
                "The API is at {}/api, and the views at {}/v/<view>.",
                self.shared.public, self.shared.public
            )),
            vtree::text("server-dashboard").variant("caption").text(match &self.shared.iroh {
                Some(iroh) => format!(
                    "This dashboard is at {}, at {iroh} over iroh, and at {}/admin in a web browser.",
                    self.shared.http, self.shared.public
                ),
                None => format!(
                    "This dashboard is at {}, and at {}/admin in a web browser.",
                    self.shared.http, self.shared.public
                ),
            }),
            vtree::text("server-ticket-label").text("Its ticket, for peers to add it:"),
            vtree::text("server-ticket")
                .variant("code")
                .text(state.peer.node.ticket()),
            vtree::text("ledgers-title").variant("h2").text("Ledgers"),
        ];
        let ledgers = state.peer.library.list();
        if ledgers.is_empty() {
            nodes.push(vtree::text("ledgers-none").text(
                "None yet. Found one through the API, or make the server a member of one: it \
                 joins the ledgers peers share with it.",
            ));
        }
        for ledger in ledgers {
            let config = ledger.config();
            let id = ledger.id.to_hex();
            let leads = config.leader == *state.peer.node.node_id.as_bytes();
            nodes.push(
                vtree::card(format!("ledger-{id}"))
                    .title(config.name.clone())
                    .children([
                        vtree::text(format!("ledger-{id}-state"))
                            .text(format!("Runs the state module {}", config.state.short())),
                        vtree::text(format!("ledger-{id}-members"))
                            .variant("caption")
                            .text(format!(
                                "{}{}",
                                match config.members.len() {
                                    1 => "1 member".to_string(),
                                    n => format!("{n} members"),
                                },
                                if leads { ", led by this server" } else { "" }
                            )),
                        vtree::text(format!("ledger-{id}-id"))
                            .variant("code")
                            .text(id.clone()),
                    ]),
            );
        }
        nodes.push(self.modules_card());
        nodes
    }

    /// The log of the work of a model writing, if it's writing (or wrote last) what `modules`
    /// says.
    fn writing_log(&self, modules: bool, id: &str) -> Node {
        let lines = self
            .writing
            .iter()
            .filter(|_| self.modules == modules)
            .enumerate()
            .map(|(i, (step, line))| {
                vtree::text(format!("{id}-{i}"))
                    .variant(if *step { "caption" } else { "body" })
                    .text(line.clone())
            });
        vtree::list(id).children(lines)
    }

    /// Has a model write a new ledger, or a module of one the server leads.
    fn modules_card(&self) -> Node {
        let settings = self.shared.state.settings.read();
        let shared = self.shared.state.peer.shared_accounts();
        let models: Map<String, Value> = [
            ("ledger", Use::States),
            ("state", Use::States),
            ("ui", Use::Uis),
            ("forms", Use::Uis),
            ("view", Use::Views),
        ]
        .into_iter()
        .map(|(what, uses)| {
            let model = match settings.ai.provider(&shared, uses) {
                Some(p) => format!("{} on {} writes it.", p.model, p.name()),
                None => format!(
                    "Pick a model for {} in the AI tab first.",
                    uses.label().to_lowercase()
                ),
            };
            (what.to_string(), Value::String(model))
        })
        .collect();
        drop(settings);
        let mut led = vec![json!({ "value": "", "label": "Pick a ledger the server leads" })];
        for ledger in self.shared.state.peer.library.list() {
            if ledger.env().leads() {
                led.push(json!({ "value": ledger.id.to_hex(), "label": ledger.name() }));
            }
        }
        let what = "(has(s.modules.what) ? s.modules.what : 'ledger')";
        let is = |whats: &[&str]| {
            let any: Vec<String> = whats.iter().map(|w| format!("{what} == '{w}'")).collect();
            cel(any.join(" || "))
        };
        let sdk_missing = !rigatonn_serve::compile::available(&self.shared.sdk);
        vtree::card("modules")
            .title("Have a model write a ledger's modules")
            .children([
                vtree::text("modules-model")
                    .variant("caption")
                    .text(if sdk_missing {
                        Value::String(format!(
                            "Modules can't be compiled here yet: this binary has no wasm SDK \
                         embedded, and there's none in {}: build one with `just wasm-sdk` and \
                         give the server its path in RIGATONN_WASM_SDK, or rebuild it to embed \
                         one.",
                            self.shared.sdk.display()
                        ))
                    } else {
                        cel(format!("{}[{what}]", Value::Object(models)))
                    }),
                vtree::select("modules-what")
                    .label("What to write")
                    .options(json!([
                        { "value": "ledger", "label": "A new ledger: its state module" },
                        { "value": "state", "label": "A change to a ledger's state module" },
                        { "value": "ui", "label": "A UI of a ledger, or a change to one" },
                        { "value": "forms", "label": "A ledger's forms" },
                        { "value": "view", "label": "A view a ledger's config names" },
                    ]))
                    .bind("modules.what"),
                vtree::select("modules-ledger")
                    .label("The ledger")
                    .options(Value::Array(led))
                    .visible(cel(format!("{what} != 'ledger'")))
                    .bind("modules.ledger"),
                vtree::input("modules-name")
                    .label(cel(format!(
                        "{what} == 'ledger' ? 'Its name' : 'Its name (one it has, to change it)'"
                    )))
                    .visible(is(&["ledger", "ui", "view"]))
                    .bind("modules.name"),
                vtree::input("modules-ask")
                    .label("What it's to do")
                    .variant("multiline")
                    .placeholder("Keep the expenses of a shared flat, by month and by who paid…")
                    .bind("modules.ask"),
                vtree::button("modules-go")
                    .label("Write it")
                    .variant("primary")
                    .disabled(self.busy || sdk_missing)
                    .on_press(Handler::action("write_module")),
                vtree::progress("modules-busy")
                    .variant("spinner")
                    .label("Writing it")
                    .visible(self.busy && self.modules),
                self.writing_log(true, "modules-log"),
                notice("modules-result", "modules.result"),
            ])
    }

    fn write_module(&mut self, out: &mut Outbox, action: &Action) {
        if self.busy {
            return;
        }
        let name = text(action, "modules.name");
        let what = match text(action, "modules.what").as_str() {
            "" | "ledger" => What::Ledger(name),
            "state" => What::State,
            "ui" => What::Ui(name),
            "forms" => What::Forms,
            "view" => What::View(name),
            _ => return,
        };
        let ledger = text(action, "modules.ledger").parse().ok();
        let state = self.shared.state.clone();
        let provider = state
            .settings
            .read()
            .ai
            .provider(&state.peer.shared_accounts(), what.uses());
        let Some(provider) = provider else {
            let err = format!(
                "Pick a model for {} in the AI tab first.",
                what.uses().label().to_lowercase()
            );
            return out.signal(json!({ "modules": { "result": feedback("failure", err) } }));
        };
        self.busy = true;
        self.modules = true;
        self.writing.clear();
        out.signal(json!({ "modules": { "result": feedback("info", "") } }));
        let writing = Writing {
            library: state.peer.library.clone(),
            me: state.peer.name.clone(),
            sources: Sources(state.data_dir.join("sources")),
            provider,
            client: self.shared.llm.clone(),
            sdk: self.shared.sdk.clone(),
        };
        let (peer, done) = (state.peer.clone(), self.done.clone());
        tokio::spawn(ledger::write(
            writing,
            ledger,
            what,
            text(action, "modules.ask"),
            move |_| peer.changed(),
            move |event| {
                let _ = done.send(Done::Writer(event));
            },
        ));
        self.draw(out);
    }

    /// Every view of every ledger, as options of a select: `<ledger id>/<the view's name>`.
    fn ledger_views(&self) -> Value {
        let mut views = vec![json!({ "value": "", "label": "None: the module above" })];
        for ledger in self.shared.state.peer.library.list() {
            let config = ledger.config();
            for view in &config.views {
                views.push(json!({
                    "value": format!("{}/{}", ledger.id.to_hex(), view.name),
                    "label": format!("{} › {}", config.name, view.name),
                }));
            }
        }
        Value::Array(views)
    }

    /// Every ledger, as options of the selects of a view.
    fn ledger_options(&self, any: &str) -> Value {
        let mut ledgers = vec![json!({ "value": "", "label": any })];
        for ledger in self.shared.state.peer.library.list() {
            let config = ledger.config();
            ledgers.push(json!({ "value": ledger.id.to_hex(), "label": config.name }));
        }
        Value::Array(ledgers)
    }

    fn views_tab(&self, settings: &settings::Settings) -> Vec<Node> {
        let mut nodes = vec![vtree::text("views-about").variant("caption").text(
            "What the server publishes, each at its own address. Built-in views can be turned \
             off; the others are wasm modules, which answer requests from a ledger's state and \
             entries.",
        )];
        for view in &settings.views {
            nodes.push(self.view_card(view, settings));
        }
        nodes.push(self.writer_card(settings));
        nodes.push(
            vtree::card("view-new").title("New view").children([
                vtree::input("view-new-id")
                    .label("Its address, /v/…")
                    .placeholder("lowercase letters, digits and dashes")
                    .bind("view_new.id"),
                vtree::input("view-new-title")
                    .label("Title")
                    .bind("view_new.title"),
                vtree::file("view-new-module")
                    .label("Its module (.wasm)")
                    .set("accept", ".wasm,application/wasm")
                    .bind("view_new.module"),
                vtree::select("view-new-ledger-view")
                    .label("Or one of a ledger's views, which its leader keeps")
                    .options(self.ledger_views())
                    .bind("view_new.ledger_view"),
                vtree::button("view-new-add")
                    .label("Add view")
                    .variant("primary")
                    .on_press(Handler::action("add_view").indicator("_adding_view")),
                notice("view-new-result", "view_new.result"),
            ]),
        );
        nodes
    }

    fn view_card(&self, view: &View, settings: &settings::Settings) -> Node {
        let k = view_key(&view.id);
        let at = format!("views.{k}");
        let el = |name: &str| format!("view-{}-{name}", view.id);
        let on = |name: &str| Handler::action(name).payload(view.id.as_str());
        let url = format!("{}/v/{}", self.shared.public, view.id);
        let (kind, deletable) = match &view.kind {
            ViewKind::Builtin(id) => (
                BUILTIN_VIEWS
                    .iter()
                    .find(|(b, _)| b == id)
                    .map_or("Built in".to_string(), |(_, about)| {
                        format!("Built in: {about}")
                    }),
                false,
            ),
            ViewKind::Wasm(hash) => (
                format!(
                    "Module {} · {} KiB",
                    short(hash),
                    self.shared.state.views.size(hash) / 1024
                ),
                true,
            ),
            ViewKind::Ledger(name) => (format!("Its ledger's view {name}"), true),
        };
        let ledgers = self.ledger_options(if deletable {
            "Pick its ledger"
        } else {
            "Every ledger"
        });
        let mut children = vec![
            vtree::text(el("kind")).variant("caption").text(kind),
            vtree::row(el("links")).wrap(true).children([
                vtree::badge(el("state"))
                    .variant(if view.enabled { "success" } else { "neutral" })
                    .text(if view.enabled { "On" } else { "Off" }),
                vtree::button(el("open"))
                    .label("Open")
                    .variant("plain")
                    .visible(view.enabled)
                    .on_press(Handler::open(url.clone())),
                vtree::text(el("url")).variant("code").text(url),
            ]),
            vtree::checkbox(el("enabled"))
                .label("Published")
                .bind(format!("{at}.enabled")),
            vtree::input(el("title"))
                .label("Title")
                .bind(format!("{at}.title")),
            vtree::select(el("ledger"))
                .label("Ledger")
                .options(ledgers)
                .bind(format!("{at}.ledger")),
        ];
        if deletable {
            children.push(
                vtree::input(el("params"))
                    .label("Its settings, a name = value a line")
                    .variant("multiline")
                    .bind(format!("{at}.params")),
            );
        }
        if view.builtin() == Some("ask") {
            children.push(
                vtree::select(el("model"))
                    .label("The model that answers")
                    .options(self.model_options(settings))
                    .bind(format!("{at}.model")),
            );
            children.push(
                vtree::input(el("about"))
                    .label("What it should know about the ledger")
                    .variant("multiline")
                    .placeholder("What the entries mean, how amounts are written…")
                    .bind(format!("{at}.about")),
            );
        }
        children.push(
            vtree::select(el("access"))
                .label("Who may open it")
                .options(json!([
                    { "value": "anyone", "label": "Anyone" },
                    { "value": "link", "label": "Anyone with the link" },
                    { "value": "users", "label": "Some users" },
                ]))
                .bind(format!("{at}.access")),
        );
        if let Some(link) = &view.link {
            let link = format!("{}/v/{}#{link}", self.shared.public, view.id);
            let shown = cel(format!("s.{at}.access == 'link'"));
            children.push(
                vtree::text(el("link-about"))
                    .variant("caption")
                    .visible(shown.clone())
                    .text(
                        "Anyone with this link may open it. A new one stops this one from working.",
                    ),
            );
            children.push(
                vtree::row(el("link")).wrap(true).visible(shown).children([
                    vtree::text(el("link-url"))
                        .variant("code")
                        .text(link.clone()),
                    vtree::button(el("link-open"))
                        .label("Open")
                        .variant("plain")
                        .visible(view.enabled)
                        .on_press(Handler::open(link)),
                    vtree::button(el("link-new"))
                        .label("New link")
                        .variant("plain")
                        .on_press(on("new_link")),
                ]),
            );
        }
        let only = cel(format!("s.{at}.access == 'users'"));
        if settings.users.is_empty() {
            children.push(
                vtree::text(el("no-users"))
                    .variant("caption")
                    .visible(only.clone())
                    .text("Add users in the Users tab to open it to them."),
            );
        }
        for user in &settings.users {
            children.push(
                vtree::checkbox(el(&format!("user-{}", name_key(&user.name))))
                    .label(user.name.clone())
                    .visible(only.clone())
                    .bind(format!("{at}.users.{}", name_key(&user.name))),
            );
        }
        children.push(
            vtree::input(el("days"))
                .label("Days a sign-in, or a visit with the link, lasts")
                .variant("number")
                .visible(cel(format!("s.{at}.access != 'anyone'")))
                .bind(format!("{at}.days")),
        );
        if deletable {
            children.push(
                vtree::file(el("module"))
                    .label("Replace its module (.wasm)")
                    .set("accept", ".wasm,application/wasm")
                    .bind(format!("{at}.module")),
            );
        }
        children.push(
            vtree::row(el("actions")).wrap(true).children([
                vtree::button(el("save"))
                    .label("Save")
                    .variant("primary")
                    .on_press(on("save_view")),
                vtree::button(el("delete"))
                    .label("Delete")
                    .variant("failure")
                    .visible(deletable)
                    .on_press(Handler::patch(
                        json!({ "views": { &k: { "confirm": true } } }),
                    )),
            ]),
        );
        children.push(
            vtree::row(el("confirm"))
                .wrap(true)
                .visible(cel(format!("has(s.{at}.confirm) && s.{at}.confirm")))
                .children([
                    vtree::text(el("confirm-text")).text(format!("Delete {}?", view.id)),
                    vtree::button(el("confirm-yes"))
                        .label("Delete for good")
                        .variant("failure")
                        .on_press(on("delete_view")),
                    vtree::button(el("confirm-no"))
                        .label("Keep it")
                        .on_press(Handler::patch(
                            json!({ "views": { &k: { "confirm": false } } }),
                        )),
                ]),
        );
        children.push(notice(&el("result"), &format!("{at}.result")));
        vtree::card(el("card"))
            .title(format!("{} (/v/{})", view.title(), view.id))
            .children(children)
    }

    /// What the fields of the views not filled in yet start with: what they are now.
    fn fill_fields(&mut self, out: &mut Outbox) {
        let settings = self.shared.state.settings.get();
        let mut fields = Map::new();
        for view in &settings.views {
            if self.loaded.contains(&view.id) {
                continue;
            }
            self.loaded.push(view.id.clone());
            fields.insert(view_key(&view.id), view_fields(view, &settings.users));
        }
        if !fields.is_empty() {
            out.signal(json!({ "views": fields }));
        }
    }

    fn add_view(&mut self, out: &mut Outbox, action: &Action) {
        let result = (|| {
            let id = text(action, "view_new.id");
            if !settings::valid_view_id(&id) {
                return Err("Its address needs lowercase letters, digits and dashes.".to_string());
            }
            // `<ledger id>/<its view's name>`
            let ledger_view = text(action, "view_new.ledger_view");
            let (kind, ledger) = match ledger_view.split_once('/') {
                Some((ledger, name)) => (ViewKind::Ledger(name.into()), Some(ledger.to_string())),
                None => {
                    let wasm = self.picked(action, "view_new.module")?;
                    (ViewKind::Wasm(self.shared.state.views.add(&wasm)?), None)
                }
            };
            let title = text(action, "view_new.title");
            self.shared.state.settings.change(|s| {
                if s.views.iter().any(|v| v.id == id) {
                    return Err(format!("There's a view at /v/{id} already."));
                }
                s.views.push(View {
                    id: id.clone(),
                    kind,
                    enabled: false,
                    title,
                    ledger,
                    params: BTreeMap::new(),
                    users: Some(Vec::new()),
                    link: None,
                    session_days: 7,
                });
                Ok(id)
            })
        })();
        match result {
            Ok(id) => {
                out.signal(json!({
                    "view_new": { "id": "", "title": "", "module": [], "ledger_view": "", "result": feedback("success", format!("Added /v/{id}: set it up, then publish it.")) },
                }));
                self.draw(out);
            }
            Err(err) => out.signal(json!({ "view_new": { "result": feedback("failure", err) } })),
        }
    }

    /// The content of the one file picked in the file control bound to `path`.
    fn picked(&mut self, action: &Action, path: &str) -> Result<Vec<u8>, String> {
        let picked = FileInfo::list(action.signal(path).unwrap_or(&Value::Null));
        let info = picked.first().ok_or("Pick its module first.")?;
        if info.size > MAX_WASM {
            return Err("That module is too large.".into());
        }
        self.files
            .take(info)
            .ok_or_else(|| "The module didn't arrive: pick it again.".to_string())
    }

    fn save_view(&mut self, out: &mut Outbox, action: &Action) {
        let Some(id) = action
            .payload
            .as_ref()
            .and_then(Value::as_str)
            .map(String::from)
        else {
            return;
        };
        let at = format!("views.{}", view_key(&id));
        let replaced = match FileInfo::list(
            action
                .signal(&format!("{at}.module"))
                .unwrap_or(&Value::Null),
        )
        .is_empty()
        {
            true => None,
            false => match self
                .picked(action, &format!("{at}.module"))
                .and_then(|wasm| self.shared.state.views.add(&wasm))
            {
                Ok(hash) => Some(hash),
                Err(err) => {
                    return out.signal(json!({ "views": { view_key(&id): { "result": feedback("failure", err) } } }));
                }
            },
        };
        let field = |name: &str| text(action, &format!("{at}.{name}"));
        let optional = |name: &str| Some(field(name)).filter(|v| !v.is_empty());
        let result = self.shared.state.settings.change(|s| {
            let users: Vec<String> = s
                .users
                .iter()
                .filter(|u| flag(action, &format!("{at}.users.{}", name_key(&u.name))))
                .map(|u| u.name.clone())
                .collect();
            let view = s
                .views
                .iter_mut()
                .find(|v| v.id == id)
                .ok_or("That view is gone.")?;
            view.enabled = flag(action, &format!("{at}.enabled"));
            view.title = field("title");
            view.ledger = optional("ledger");
            if view.builtin().is_none() {
                view.params = field("params")
                    .lines()
                    .filter_map(|line| line.split_once('='))
                    .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
                    .filter(|(name, _)| !name.is_empty())
                    .collect();
                if view.enabled && view.ledger.is_none() {
                    return Err("Pick its ledger before publishing it.".to_string());
                }
            }
            if view.builtin() == Some("ask") {
                view.params = [("model", field("model")), ("about", field("about"))]
                    .into_iter()
                    .filter(|(_, value)| !value.is_empty())
                    .map(|(name, value)| (name.to_string(), value))
                    .collect();
            }
            let access = field("access");
            view.users = (access == "users").then_some(users);
            view.link = match access.as_str() {
                "link" => view.link.take().or_else(|| Some(settings::random_hex(16))),
                _ => None,
            };
            view.session_days = field("days").parse().unwrap_or(7).clamp(1, 366);
            if let Some(hash) = &replaced {
                view.kind = ViewKind::Wasm(hash.clone());
            }
            Ok(())
        });
        let k = view_key(&id);
        match result {
            Ok(()) => {
                views::keep_used(&self.shared.state);
                out.signal(json!({ "views": { &k: { "module": [], "result": feedback("success", "Saved.") } } }));
                self.draw(out);
            }
            Err(err) => {
                out.signal(json!({ "views": { &k: { "result": feedback("failure", err) } } }))
            }
        }
    }

    /// Gives a view open to anyone with its link another one, which the old one stops working
    /// for.
    fn new_link(&mut self, out: &mut Outbox, action: &Action) {
        let Some(id) = action
            .payload
            .as_ref()
            .and_then(Value::as_str)
            .map(String::from)
        else {
            return;
        };
        let result = self.shared.state.settings.change(|s| {
            let view = s
                .views
                .iter_mut()
                .find(|v| v.id == id && v.link.is_some())
                .ok_or("That view isn't open to anyone with its link.")?;
            view.link = Some(settings::random_hex(16));
            Ok(())
        });
        let k = view_key(&id);
        match result {
            Ok(()) => {
                out.signal(json!({ "views": { &k: { "result": feedback("success", "The old link doesn't work anymore.") } } }));
                self.draw(out);
            }
            Err(err) => {
                out.signal(json!({ "views": { &k: { "result": feedback("failure", err) } } }))
            }
        }
    }

    fn delete_view(&mut self, out: &mut Outbox, action: &Action) {
        let Some(id) = action
            .payload
            .as_ref()
            .and_then(Value::as_str)
            .map(String::from)
        else {
            return;
        };
        let result = self.shared.state.settings.change(|s| {
            let at = s
                .views
                .iter()
                .position(|v| v.id == id && v.builtin().is_none())
                .ok_or("That view can't be deleted.")?;
            s.views.remove(at);
            Ok(())
        });
        match result {
            Ok(()) => {
                views::keep_used(&self.shared.state);
                self.loaded.retain(|v| *v != id);
                self.draw(out);
            }
            Err(err) => out.signal(
                json!({ "views": { view_key(&id): { "result": feedback("failure", err) } } }),
            ),
        }
    }

    fn users_tab(&self, settings: &settings::Settings) -> Vec<Node> {
        let mut nodes = vec![vtree::text("users-about").variant("caption").text(
            "People who may open the views that aren't open to anyone, signing in with their \
             name and password.",
        )];
        if settings.users.is_empty() {
            nodes.push(vtree::text("users-none").text("No users yet."));
        }
        for user in &settings.users {
            let k = name_key(&user.name);
            let el = |name: &str| format!("user-{k}-{name}");
            let on = |name: &str| Handler::action(name).payload(user.name.as_str());
            let views: Vec<&str> = settings
                .views
                .iter()
                .filter(|v| v.users.as_ref().is_some_and(|u| u.contains(&user.name)))
                .map(|v| v.id.as_str())
                .collect();
            nodes.push(
                vtree::card(el("card")).title(user.name.clone()).children([
                    vtree::text(el("views"))
                        .variant("caption")
                        .text(if views.is_empty() {
                            "Opens no views yet: pick them in the Views tab.".to_string()
                        } else {
                            format!("Opens {}", views.join(", "))
                        }),
                    vtree::row(el("password-row"))
                        .wrap(true)
                        .align("end")
                        .children([
                            vtree::input(el("password"))
                                .label("New password")
                                .variant("password")
                                .bind(format!("users.{k}.password")),
                            vtree::button(el("set"))
                                .label("Set password")
                                .on_press(on("set_password")),
                            vtree::button(el("remove"))
                                .label("Remove")
                                .variant("failure")
                                .on_press(on("remove_user")),
                        ]),
                    notice(&el("result"), &format!("users.{k}.result")),
                ]),
            );
        }
        nodes.push(
            vtree::card("user-new").title("New user").children([
                vtree::input("user-new-name")
                    .label("Name")
                    .bind("user_new.name"),
                vtree::input("user-new-password")
                    .label("Password")
                    .variant("password")
                    .bind("user_new.password"),
                vtree::button("user-new-add")
                    .label("Add user")
                    .variant("primary")
                    .on_press(Handler::action("add_user")),
                notice("user-new-result", "user_new.result"),
            ]),
        );
        nodes
    }

    fn add_user(&mut self, out: &mut Outbox, action: &Action) {
        let name = text(action, "user_new.name");
        let password = text(action, "user_new.password");
        let result = (|| {
            if name.is_empty() || name.contains(':') || name.len() > 60 {
                return Err("A name, without colons.".to_string());
            }
            if password.len() < 8 {
                return Err("The password needs 8 characters or more.".to_string());
            }
            let hash = settings::hash_password(&password)?;
            self.shared.state.settings.change(|s| {
                if s.users.iter().any(|u| u.name == name) {
                    return Err(format!("There's a user called {name} already."));
                }
                s.users.push(User {
                    name: name.clone(),
                    password: hash,
                });
                Ok(())
            })
        })();
        match result {
            Ok(()) => {
                out.signal(json!({ "user_new": { "name": "", "password": "", "result": feedback("success", format!("Added {name}.")) } }));
                self.draw(out);
            }
            Err(err) => out.signal(json!({ "user_new": { "result": feedback("failure", err) } })),
        }
    }

    fn set_password(&mut self, out: &mut Outbox, action: &Action) {
        let Some(name) = action
            .payload
            .as_ref()
            .and_then(Value::as_str)
            .map(String::from)
        else {
            return;
        };
        let k = name_key(&name);
        let password = text(action, &format!("users.{k}.password"));
        let result = (|| {
            if password.len() < 8 {
                return Err("The password needs 8 characters or more.".to_string());
            }
            let hash = settings::hash_password(&password)?;
            self.shared.state.settings.change(|s| {
                let user = s
                    .users
                    .iter_mut()
                    .find(|u| u.name == name)
                    .ok_or("That user is gone.")?;
                user.password = hash;
                Ok(())
            })
        })();
        out.signal(match result {
            Ok(()) => json!({ "users": { &k: { "password": "", "result": feedback("success", "Changed.") } } }),
            Err(err) => json!({ "users": { &k: { "result": feedback("failure", err) } } }),
        });
    }

    fn remove_user(&mut self, out: &mut Outbox, action: &Action) {
        let Some(name) = action
            .payload
            .as_ref()
            .and_then(Value::as_str)
            .map(String::from)
        else {
            return;
        };
        let result = self.shared.state.settings.change(|s| {
            s.users.retain(|u| u.name != name);
            for view in &mut s.views {
                if let Some(users) = &mut view.users {
                    users.retain(|u| *u != name);
                }
            }
            Ok(())
        });
        if result.is_ok() {
            self.draw(out);
        }
    }

    fn keys_tab(&self, settings: &settings::Settings) -> Vec<Node> {
        let mut nodes = vec![vtree::text("keys-about").variant("caption").text(format!(
            "Programs reach the API at {}/api with one of these keys, sent as `Authorization: \
             Bearer <key>`. A key reaches every ledger or one, and only reads unless it may \
             write.",
            self.shared.public
        ))];
        let names = self.ledger_names();
        for (i, key) in settings.api_keys.iter().enumerate() {
            let el = |name: &str| format!("key-{i}-{name}");
            let reach = match &key.ledgers {
                None => "every ledger".to_string(),
                Some(ledgers) => ledgers
                    .iter()
                    .map(|l| {
                        names
                            .get(l)
                            .cloned()
                            .unwrap_or_else(|| short(l).to_string())
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
            };
            nodes.push(
                vtree::card(el("card")).title(key.name.clone()).children([
                    vtree::text(el("scope")).variant("caption").text(format!(
                        "{} {reach}",
                        if key.write {
                            "Reads and writes"
                        } else {
                            "Reads"
                        }
                    )),
                    vtree::text(el("key")).variant("code").text(key.key.clone()),
                    vtree::button(el("remove"))
                        .label("Remove")
                        .variant("failure")
                        .on_press(Handler::action("remove_key").payload(key.key.as_str())),
                ]),
            );
        }
        let ledgers = self.ledger_options("Every ledger");
        nodes.push(
            vtree::card("key-new").title("New API key").children([
                vtree::input("key-new-name")
                    .label("What it's for")
                    .bind("key_new.name"),
                vtree::select("key-new-ledger")
                    .label("It reaches")
                    .options(ledgers)
                    .bind("key_new.ledger"),
                vtree::checkbox("key-new-write")
                    .label("It may write: add entries, change ledgers")
                    .bind("key_new.write"),
                vtree::button("key-new-add")
                    .label("Make key")
                    .variant("primary")
                    .on_press(Handler::action("add_key")),
                notice("key-new-result", "key_new.result"),
            ]),
        );
        nodes
    }

    fn ledger_names(&self) -> BTreeMap<String, String> {
        self.shared
            .state
            .peer
            .library
            .list()
            .iter()
            .map(|l| (l.id.to_hex(), l.config().name))
            .collect()
    }

    fn add_key(&mut self, out: &mut Outbox, action: &Action) {
        let name = text(action, "key_new.name");
        if name.is_empty() {
            return out.signal(
                json!({ "key_new": { "result": feedback("failure", "Say what it's for.") } }),
            );
        }
        let ledger = text(action, "key_new.ledger");
        let key = ApiKey {
            name: name.clone(),
            key: settings::random_hex(32),
            ledgers: (!ledger.is_empty()).then(|| vec![ledger]),
            write: flag(action, "key_new.write"),
            created: rigatonn::now_secs(),
        };
        let result = self.shared.state.settings.change(|s| {
            s.api_keys.push(key);
            Ok(())
        });
        match result {
            Ok(()) => {
                out.signal(json!({ "key_new": { "name": "", "write": false, "result": feedback("success", format!("Made {name}'s key.")) } }));
                self.draw(out);
            }
            Err(err) => out.signal(json!({ "key_new": { "result": feedback("failure", err) } })),
        }
    }

    fn remove_key(&mut self, out: &mut Outbox, action: &Action) {
        let Some(key) = action
            .payload
            .as_ref()
            .and_then(Value::as_str)
            .map(String::from)
        else {
            return;
        };
        if self
            .shared
            .state
            .settings
            .change(|s| {
                s.api_keys.retain(|k| k.key != key);
                Ok(())
            })
            .is_ok()
        {
            self.draw(out);
        }
    }

    fn admins_tab(&self, settings: &settings::Settings) -> Vec<Node> {
        let me = self.key.to_string();
        let mut nodes = vec![vtree::text("admins-about").variant("caption").text(
            "The keys of the renderers that may use this dashboard: a hyperb app, or a web \
             browser at /admin, which keeps its key.",
        )];
        let requests = self.shared.pairing.list();
        if !requests.is_empty() {
            nodes.push(
                vtree::text("pairing-title")
                    .variant("h2")
                    .text("Waiting to be let in"),
            );
        }
        for request in requests {
            let el = |name: &str| format!("pairing-{}-{name}", request.key);
            nodes.push(
                vtree::card(el("card"))
                    .title(request.code.clone())
                    .children([
                        vtree::text(el("key"))
                            .variant("code")
                            .text(request.key.clone()),
                        vtree::row(el("actions")).wrap(true).children([
                            vtree::button(el("approve"))
                                .label("Let it in")
                                .variant("primary")
                                .on_press(Handler::action("approve").payload(request.key.as_str())),
                            vtree::button(el("deny"))
                                .label("Turn it away")
                                .on_press(Handler::action("deny").payload(request.key.as_str())),
                        ]),
                    ]),
            );
        }
        nodes.push(vtree::text("admins-title").variant("h2").text("Admins"));
        for admin in &settings.admins {
            let el = |name: &str| format!("admin-{}-{name}", admin.key);
            let you = admin.key == me;
            nodes.push(
                vtree::row(el("row"))
                    .wrap(true)
                    .justify("between")
                    .children([
                        vtree::text(el("name")).text(format!(
                            "{}{} · {}",
                            if admin.name.is_empty() {
                                "unnamed"
                            } else {
                                &admin.name
                            },
                            if you { " (you)" } else { "" },
                            short(&admin.key)
                        )),
                        vtree::button(el("remove"))
                            .label("Remove")
                            .variant("failure")
                            .visible(!you)
                            .on_press(Handler::action("remove_admin").payload(admin.key.as_str())),
                    ]),
            );
        }
        nodes.push(
            vtree::card("admin-new")
                .title("Add an admin by key")
                .children([
                    vtree::input("admin-new-key")
                        .label("Key")
                        .placeholder("64 hex characters")
                        .bind("admin_new.key"),
                    vtree::input("admin-new-name")
                        .label("Name")
                        .bind("admin_new.name"),
                    vtree::button("admin-new-add")
                        .label("Add")
                        .on_press(Handler::action("add_admin")),
                    notice("admin-new-result", "admin_new.result"),
                ]),
        );
        nodes
    }

    fn admit(&mut self, out: &mut Outbox, key: &str, name: &str) -> Result<(), String> {
        key.parse::<PublicKey>()
            .map_err(|_| "That's not a key: 64 hex characters.".to_string())?;
        self.shared.state.settings.change(|s| {
            if !s.admins.iter().any(|a| a.key == key) {
                s.admins.push(Admin {
                    key: key.to_string(),
                    name: name.to_string(),
                });
            }
            Ok(())
        })?;
        self.shared.pairing.take(key);
        self.draw(out);
        Ok(())
    }
}

/// What a view's fields start with.
fn view_fields(view: &View, users: &[User]) -> Value {
    let checked: Map<String, Value> = users
        .iter()
        .map(|u| {
            let on = view.users.as_ref().is_some_and(|v| v.contains(&u.name));
            (name_key(&u.name), Value::Bool(on))
        })
        .collect();
    json!({
        "enabled": view.enabled,
        "title": view.title,
        "ledger": view.ledger.clone().unwrap_or_default(),
        "params": view.params.iter().map(|(k, v)| format!("{k} = {v}")).collect::<Vec<_>>().join("\n"),
        "access": match (&view.link, &view.users) {
            (Some(_), _) => "link",
            (None, Some(_)) => "users",
            (None, None) => "anyone",
        },
        "users": checked,
        "days": view.session_days,
        "model": view.params.get("model").cloned().unwrap_or_default(),
        "about": view.params.get("about").cloned().unwrap_or_default(),
        "module": [],
        "confirm": false,
    })
}

impl App for Dashboard {
    fn hello(&mut self, out: &mut Outbox, _hello: &Map<String, Value>) {
        out.metadata(hypereffect::Metadata {
            name: Some("rigatonn server".into()),
            ..Default::default()
        });
        out.signal(json!({ "tab": "tab-server", "view_new": {}, "user_new": {}, "key_new": { "ledger": "", "write": false }, "admin_new": {}, "pair": {}, "ai_form": { "id": "", "preset": "anthropic", "wire": "openai" }, "writer": { "target": "", "ledger": "" } }));
        self.draw(out);
    }

    fn action(&mut self, out: &mut Outbox, action: &Action) {
        if !self.is_admin() {
            return match action.name.as_str() {
                "setup" => self.setup(out, action),
                _ => self.draw(out),
            };
        }
        if !self.admitted {
            // let in since it was last drawn: show it the dashboard first
            return self.draw(out);
        }
        match action.name.as_str() {
            "add_view" => self.add_view(out, action),
            "save_view" => self.save_view(out, action),
            "delete_view" => self.delete_view(out, action),
            "new_link" => self.new_link(out, action),
            "add_user" => self.add_user(out, action),
            "set_password" => self.set_password(out, action),
            "remove_user" => self.remove_user(out, action),
            "add_key" => self.add_key(out, action),
            "remove_key" => self.remove_key(out, action),
            "approve" => {
                if let Some(key) = action.payload.as_ref().and_then(Value::as_str) {
                    let _ = self.admit(out, &key.to_string(), "");
                }
            }
            "deny" => {
                if let Some(key) = action.payload.as_ref().and_then(Value::as_str) {
                    self.shared.pairing.take(key);
                    self.draw(out);
                }
            }
            "add_admin" => {
                let (key, name) = (
                    text(action, "admin_new.key"),
                    text(action, "admin_new.name"),
                );
                match self.admit(out, &key.to_lowercase(), &name) {
                    Ok(()) => out.signal(json!({ "admin_new": { "key": "", "name": "", "result": feedback("success", "Added.") } })),
                    Err(err) => out.signal(json!({ "admin_new": { "result": feedback("failure", err) } })),
                }
            }
            "new_account" => self.new_account(out),
            "edit_account" => self.edit_account(out, action),
            "save_account" => self.save_account(out, action),
            "list_models" => self.list_models_again(action),
            "remove_account" => self.remove_account(out, action),
            "pick_model" => self.pick_model(out, action),
            "share_account" => self.share_account(out, action),
            "write_view" => self.write_view(out, action),
            "write_module" => self.write_module(out, action),
            "remove_admin" => {
                if let Some(key) = action.payload.as_ref().and_then(Value::as_str) {
                    let me = self.key.to_string();
                    let _ = self.shared.state.settings.change(|s| {
                        s.admins.retain(|a| a.key != key || a.key == me);
                        Ok(())
                    });
                    self.draw(out);
                }
            }
            _ => {}
        }
    }

    fn tick(&mut self, out: &mut Outbox, _now_ms: f64) {
        // let in or turned away elsewhere, or something changed
        let pending = !self.admitted
            && self
                .shared
                .pairing
                .list()
                .iter()
                .all(|r| r.key != self.key.to_string());
        if self.is_admin() != self.admitted || self.seen_now() != self.seen || pending {
            self.draw(out);
        }
    }
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        // a renderer that leaves stops waiting to be let in
        if !self.admitted {
            self.shared.pairing.take(&self.key.to_string());
        }
    }
}

/// The models: accounts with providers of them (the server's own, and those the leaders of its
/// ledgers share with it), the model each use takes, and which accounts the ledgers it leads
/// share. The app has the same settings.
impl Dashboard {
    fn ai_tab(&self, settings: &settings::Settings) -> Vec<Node> {
        let shared = self.shared.state.peer.shared_accounts();
        let pool = settings.ai.pool(&shared);
        let mut nodes = vec![vtree::text("ai-about").variant("caption").text(
            "Accounts with providers of models: the server's own, and those the leaders of its \
             ledgers share with it. What a model is asked goes to its provider.",
        )];
        for listed in &pool {
            let account = &listed.account;
            let k = name_key(&account.id);
            let el = |name: &str| format!("ai-{k}-{name}");
            let on = |name: &str| Handler::action(name).payload(account.id.as_str());
            let own = listed.shared_by.is_empty();
            let mut actions = vec![
                vtree::button(el("refresh"))
                    .label("List its models again")
                    .on_press(on("list_models")),
            ];
            if own {
                actions.insert(
                    0,
                    vtree::button(el("edit"))
                        .label("Change")
                        .on_press(on("edit_account")),
                );
                actions.push(
                    vtree::button(el("remove"))
                        .label("Remove")
                        .variant("failure")
                        .on_press(on("remove_account")),
                );
            }
            nodes.push(
                vtree::card(el("card")).title(listed.label()).children([
                    vtree::text(el("url")).variant("caption").text(format!(
                        "{} · {}",
                        llm::provider_name(&account.preset, &account.base_url),
                        account.base_url
                    )),
                    vtree::text(el("whose")).variant("caption").text(if own {
                        "The server's own.".to_string()
                    } else {
                        format!("Shared by the leader of {}.", listed.shared_by.join(", "))
                    }),
                    vtree::text(el("models"))
                        .variant("caption")
                        .text(if listed.listed {
                            format!("{} models to pick from.", listed.suggestions.len())
                        } else {
                            "It didn't list its models: type the one to use.".to_string()
                        }),
                    vtree::row(el("actions")).wrap(true).children(actions),
                    notice(&el("result"), &format!("account.{k}.result")),
                ]),
            );
        }
        nodes.push(self.account_form());
        nodes.push(
            vtree::text("uses-title")
                .variant("h2")
                .text("What each use takes"),
        );
        for what in settings::USES {
            nodes.push(self.use_card(what, &pool));
        }
        nodes.extend(self.sharing_cards(settings));
        nodes
    }

    fn account_form(&self) -> Node {
        let presets: Vec<Value> = PRESETS
            .iter()
            .map(|p| json!({ "value": p.id, "label": p.name }))
            .collect();
        let hints: Map<String, Value> = PRESETS
            .iter()
            .map(|p| (p.id.to_string(), Value::String(p.hint.to_string())))
            .collect();
        let mut known = vec![json!({ "value": "", "label": "Known addresses" })];
        known.extend(
            llm::COMPATIBLE
                .iter()
                .map(|(name, url)| json!({ "value": url, "label": format!("{name}: {url}") })),
        );
        let custom = cel("has(s.ai_form.preset) && s.ai_form.preset == 'custom'");
        let editing = cel("has(s.ai_form.id) && s.ai_form.id != ''");
        vtree::card("ai-form")
            .title("Add or change an account")
            .children([
                vtree::text("ai-form-editing")
                    .variant("caption")
                    .text("Changing an account: an empty key keeps the one it has.")
                    .visible(editing.clone()),
                vtree::select("ai-form-preset")
                    .label("Provider")
                    .options(Value::Array(presets))
                    .bind("ai_form.preset"),
                vtree::text("ai-form-hint")
                    .variant("caption")
                    .text(cel(format!(
                        "has(s.ai_form.preset) ? {}[s.ai_form.preset] : ''",
                        Value::Object(hints)
                    ))),
                vtree::input("ai-form-name")
                    .label("What to call it")
                    .placeholder("work, personal…")
                    .bind("ai_form.name"),
                vtree::input("ai-form-url")
                    .label("Its address")
                    .placeholder("https://…/v1")
                    .visible(custom.clone())
                    .bind("ai_form.base_url"),
                // picking one fills the address in, which can be typed over
                vtree::select("ai-form-known")
                    .label("Or one known to speak OpenAI's API")
                    .options(Value::Array(known))
                    .visible(custom.clone())
                    .bind("ai_form.base_url"),
                vtree::select("ai-form-wire")
                    .label("It speaks")
                    .options(json!([
                        { "value": "openai", "label": "OpenAI's chat completions" },
                        { "value": "anthropic", "label": "Anthropic's messages" },
                    ]))
                    .visible(custom)
                    .bind("ai_form.wire"),
                vtree::input("ai-form-key")
                    .label("API key")
                    .variant("password")
                    .bind("ai_form.key"),
                vtree::row("ai-form-actions").wrap(true).children([
                    vtree::button("ai-form-save")
                        .label("Save")
                        .variant("primary")
                        .on_press(Handler::action("save_account").indicator("_saving")),
                    vtree::button("ai-form-new")
                        .label("Add another instead")
                        .visible(editing)
                        .on_press(Handler::action("new_account")),
                ]),
                vtree::progress("ai-form-busy")
                    .variant("spinner")
                    .label("Asking it for its models")
                    .visible(cel("has(s._saving) && s._saving")),
                notice("ai-form-result", "ai_form.result"),
            ])
    }

    /// A use, and the model it takes: an account's, picked or typed.
    fn use_card(&self, what: Use, pool: &[llm::Listed]) -> Node {
        let at = format!("uses.{}", what.as_str());
        let el = |name: &str| format!("use-{}-{name}", what.as_str());
        let mut accounts = vec![json!({ "value": "", "label": "Pick an account" })];
        accounts.extend(
            pool.iter()
                .map(|l| json!({ "value": l.account.id, "label": l.label() })),
        );
        let mut children = vec![
            vtree::text(el("about"))
                .variant("caption")
                .text(what.about()),
            vtree::select(el("account"))
                .label("Account")
                .options(Value::Array(accounts))
                .bind(format!("{at}.account")),
            vtree::input(el("model"))
                .label("Model")
                .placeholder("its name, as the provider calls it")
                .bind(format!("{at}.model")),
        ];
        // the suggestions of the account picked, which fill the model in
        for listed in pool.iter().filter(|l| !l.suggestions.is_empty()) {
            let mut options = vec![json!({ "value": "", "label": "Last used, then listed" })];
            options.extend(
                listed
                    .suggestions
                    .iter()
                    .map(|m| json!({ "value": m, "label": m })),
            );
            children.push(
                vtree::select(el(&format!("suggest-{}", name_key(&listed.account.id))))
                    .label("Its models")
                    .options(Value::Array(options))
                    .visible(cel(format!(
                        "has(s.{at}.account) && s.{at}.account == {}",
                        Value::String(listed.account.id.clone())
                    )))
                    .bind(format!("{at}.model")),
            );
        }
        children.push(
            vtree::button(el("use"))
                .label("Use it")
                .variant("primary")
                .on_press(Handler::action("pick_model").payload(what.as_str())),
        );
        children.push(notice(&el("result"), &format!("{at}.result")));
        vtree::card(el("card"))
            .title(what.label())
            .children(children)
    }

    /// For each ledger the server leads, which of its own accounts it shares with the members.
    fn sharing_cards(&self, settings: &settings::Settings) -> Vec<Node> {
        let led: Vec<_> = self
            .shared
            .state
            .peer
            .library
            .list()
            .into_iter()
            .filter(|l| l.env().leads())
            .collect();
        if led.is_empty() {
            return Vec::new();
        }
        let mut nodes = vec![
            vtree::text("share-title")
                .variant("h2")
                .text("Shared with members"),
            vtree::text("share-about").variant("caption").text(
                "The ledgers the server leads may share its accounts with their members, keys \
                 and all, which they keep: to take one back from them, revoke its key with its \
                 provider.",
            ),
        ];
        for ledger in led {
            let config = ledger.config();
            let k = name_key(&ledger.id.to_hex());
            let rows = settings.ai.accounts.iter().map(|account| {
                let shared = config.ai.iter().any(|a| a.id == account.id);
                vtree::row(format!("share-{k}-{}", name_key(&account.id)))
                    .wrap(true)
                    .children([
                        vtree::text(format!("share-{k}-{}-name", name_key(&account.id))).text(
                            format!(
                                "{}{}",
                                llm::pool::label(account),
                                if shared { " (shared)" } else { "" }
                            ),
                        ),
                        vtree::button(format!("share-{k}-{}-go", name_key(&account.id)))
                            .label(if shared { "Stop sharing" } else { "Share" })
                            .on_press(Handler::action("share_account").payload(json!({
                                "ledger": ledger.id.to_hex(),
                                "account": account.id,
                                "share": !shared,
                            }))),
                    ])
            });
            let mut children: Vec<Node> = rows.collect();
            if children.is_empty() {
                children.push(
                    vtree::text(format!("share-{k}-none"))
                        .variant("caption")
                        .text("The server has no accounts of its own to share."),
                );
            }
            children.push(notice(
                &format!("share-{k}-result"),
                &format!("share.{k}.result"),
            ));
            nodes.push(
                vtree::card(format!("share-{k}"))
                    .title(config.name.clone())
                    .children(children),
            );
        }
        nodes
    }

    fn new_account(&mut self, out: &mut Outbox) {
        out.signal(json!({ "ai_form": { "id": "", "preset": "anthropic", "name": "", "base_url": "", "wire": "openai", "key": "", "result": null } }));
    }

    fn edit_account(&mut self, out: &mut Outbox, action: &Action) {
        let id = action.payload.as_ref().and_then(Value::as_str);
        let settings = self.shared.state.settings.read();
        if let Some(account) = settings
            .ai
            .accounts
            .iter()
            .find(|a| Some(a.id.as_str()) == id)
        {
            out.signal(json!({ "ai_form": {
                "id": account.id,
                "preset": account.preset,
                "name": account.name,
                "base_url": account.base_url,
                "wire": account.wire.as_str(),
                "key": "",
                "result": null,
            } }));
        }
    }

    fn save_account(&mut self, out: &mut Outbox, action: &Action) {
        let failure = |out: &mut Outbox, err: &str| {
            out.signal(
                json!({ "ai_form": { "result": feedback("failure", err) }, "_saving": false }),
            )
        };
        let Some(preset) = llm::preset(&text(action, "ai_form.preset")) else {
            return failure(out, "Pick a provider.");
        };
        let (base_url, wire) = if preset.id == "custom" {
            let wire = Wire::parse(&text(action, "ai_form.wire")).unwrap_or(Wire::OpenAi);
            (text(action, "ai_form.base_url"), wire)
        } else {
            (preset.base_url.to_string(), preset.wire)
        };
        let base_url = llm::normalized(&base_url);
        if base_url.is_empty() {
            return failure(out, "Its address, please.");
        }
        let id = text(action, "ai_form.id");
        let had = {
            let settings = self.shared.state.settings.read();
            settings.ai.accounts.iter().find(|a| a.id == id).cloned()
        };
        if !id.is_empty() && had.is_none() {
            return failure(out, "That account is gone.");
        }
        let api_key = match text(action, "ai_form.key") {
            key if key.is_empty() => had.map(|h| h.api_key).unwrap_or_default(),
            key => key,
        };
        let account = Account {
            id,
            name: text(action, "ai_form.name"),
            preset: preset.id.to_string(),
            base_url,
            wire,
            api_key,
            model: String::new(),
        };
        self.list_models(account, true);
    }

    /// Asks an account for its models, reporting to the session.
    fn list_models(&self, account: Account, save: bool) {
        let (llm, done) = (self.shared.llm.clone(), self.done.clone());
        tokio::spawn(async move {
            let result = llm
                .models(&account.base_url, account.wire, &account.api_key)
                .await;
            let _ = done.send(Done::Models {
                account,
                save,
                result,
            });
        });
    }

    fn list_models_again(&mut self, action: &Action) {
        let id = action
            .payload
            .as_ref()
            .and_then(Value::as_str)
            .unwrap_or("");
        let shared = self.shared.state.peer.shared_accounts();
        let account = self.shared.state.settings.read().ai.account(&shared, id);
        if let Some(account) = account {
            self.list_models(account, false);
        }
    }

    /// What an account listed: saved with it, if it's being saved, even if it listed none.
    fn models_listed(
        &mut self,
        out: &mut Outbox,
        account: Account,
        save: bool,
        result: Result<Vec<String>, String>,
    ) {
        if !save {
            let k = name_key(&account.id);
            let models = match result {
                Ok(models) => models,
                Err(err) => {
                    return out.signal(
                        json!({ "account": { &k: { "result": feedback("failure", err) } } }),
                    );
                }
            };
            let count = models.len();
            let changed = self.shared.state.settings.change(|s| {
                s.ai.models.insert(account.id.clone(), models);
                Ok(())
            });
            out.signal(match changed {
                Ok(()) => json!({ "account": { &k: { "result": feedback("success", format!("It has {count} models.")) } } }),
                Err(err) => json!({ "account": { &k: { "result": feedback("failure", err) } } }),
            });
            return self.draw(out);
        }
        let (models, note) = match result {
            Ok(models) if !models.is_empty() => {
                let note = format!(
                    "Saved {}: it has {} models.",
                    llm::pool::label(&account),
                    models.len()
                );
                (Some(models), note)
            }
            Ok(_) => (
                None,
                "Saved: it listed no models, so type the one to use.".into(),
            ),
            Err(err) => (
                None,
                format!("Saved, but it didn't list its models ({err}): type the one to use."),
            ),
        };
        let first = models
            .as_ref()
            .and_then(|m| m.first().cloned())
            .unwrap_or_default();
        let saved = self
            .shared
            .state
            .settings
            .change(|s| Ok(s.ai.save(account, models, &first, &settings::USES)));
        match saved {
            Ok(id) => {
                // the uses it took start over, with what they are now
                self.loaded.retain(|l| !l.starts_with("use:"));
                out.signal(json!({
                    "ai_form": { "id": id, "key": "", "result": feedback("success", note) },
                    "_saving": false,
                }));
            }
            Err(err) => out.signal(
                json!({ "ai_form": { "result": feedback("failure", err) }, "_saving": false }),
            ),
        }
        self.draw(out);
    }

    fn remove_account(&mut self, out: &mut Outbox, action: &Action) {
        let Some(id) = action
            .payload
            .as_ref()
            .and_then(Value::as_str)
            .map(String::from)
        else {
            return;
        };
        // the ledgers it leads stop sharing it
        let peer = self.shared.state.peer.clone();
        let led: Vec<String> = peer
            .library
            .list()
            .into_iter()
            .filter(|l| l.env().leads() && l.config().ai.iter().any(|a| a.id == id))
            .map(|l| l.id.to_hex())
            .collect();
        let account = self
            .shared
            .state
            .settings
            .read()
            .ai
            .accounts
            .iter()
            .find(|a| a.id == id)
            .cloned();
        let _ = self.shared.state.settings.change(|s| {
            s.ai.remove(&id);
            Ok(())
        });
        self.loaded.retain(|l| !l.starts_with("use:"));
        if let Some(account) = account {
            tokio::spawn(async move {
                for ledger in led {
                    if let Err(err) = peer.share_account(&ledger, account.clone(), false).await {
                        eprintln!("couldn't stop {ledger} sharing a removed account: {err}");
                    }
                }
            });
        }
        self.draw(out);
    }

    fn pick_model(&mut self, out: &mut Outbox, action: &Action) {
        let Some(what) = action
            .payload
            .as_ref()
            .and_then(Value::as_str)
            .and_then(Use::parse)
            .filter(|what| settings::USES.contains(what))
        else {
            return;
        };
        let at = format!("uses.{}", what.as_str());
        let (account, model) = (
            text(action, &format!("{at}.account")),
            text(action, &format!("{at}.model")),
        );
        let shared = self.shared.state.peer.shared_accounts();
        let result = self
            .shared
            .state
            .settings
            .change(|s| s.ai.pick(&shared, what, &account, &model));
        out.signal(json!({ "uses": { what.as_str(): { "result": match result {
            Ok(()) => feedback("success", format!("{} takes {model} from now on.", what.label())),
            Err(err) => feedback("failure", err),
        } } } }));
        self.draw(out);
    }

    fn share_account(&mut self, out: &mut Outbox, action: &Action) {
        let Some(payload) = action.payload.clone() else {
            return;
        };
        let ledger = payload["ledger"].as_str().unwrap_or_default().to_string();
        let share = payload["share"].as_bool().unwrap_or(false);
        let account = {
            let settings = self.shared.state.settings.read();
            let id = payload["account"].as_str();
            settings
                .ai
                .accounts
                .iter()
                .find(|a| Some(a.id.as_str()) == id)
                .cloned()
        };
        let k = name_key(&ledger);
        let Some(mut account) = account else {
            return out.signal(json!({ "share": { &k: { "result": feedback("failure", "Only the server's own accounts can be shared.") } } }));
        };
        // with the model the server used last with it
        account.model = self
            .shared
            .state
            .settings
            .read()
            .ai
            .recent
            .get(&account.id)
            .and_then(|r| r.first().cloned())
            .unwrap_or_default();
        let (peer, done) = (self.shared.state.peer.clone(), self.done.clone());
        tokio::spawn(async move {
            let result = peer.share_account(&ledger, account, share).await;
            let _ = done.send(Done::Shared {
                ledger,
                result: result.map_err(|e| e.to_string()),
            });
        });
    }

    /// The uses' picks, for those whose fields aren't filled in yet.
    fn fill_ai_fields(&mut self, out: &mut Outbox) {
        let settings = self.shared.state.settings.read();
        let mut fields = Map::new();
        for what in settings::USES {
            let loaded = format!("use:{}", what.as_str());
            if !self.loaded.contains(&loaded) {
                self.loaded.push(loaded);
                let pick = settings.ai.picks.get(&what);
                fields.insert(
                    what.as_str().to_string(),
                    json!({
                        "account": pick.map(|p| p.account.as_str()).unwrap_or(""),
                        "model": pick.map(|p| p.model.as_str()).unwrap_or(""),
                    }),
                );
            }
        }
        drop(settings);
        if !fields.is_empty() {
            out.signal(json!({ "uses": fields }));
        }
    }

    /// The model `what` takes, of the server's accounts or those shared with it.
    fn provider_for(&self, settings: &settings::Settings, what: Use) -> Option<llm::Provider> {
        settings
            .ai
            .provider(&self.shared.state.peer.shared_accounts(), what)
    }

    fn writer_card(&self, settings: &settings::Settings) -> Node {
        let provider = self.provider_for(settings, Use::Views);
        let model = match &provider {
            _ if !rigatonn_serve::compile::available(&self.shared.sdk) => format!(
                "Views can't be compiled here yet: this binary has no wasm SDK embedded, and \
                 there's none in {}: build one with `just wasm-sdk` and give the server its path \
                 in RIGATONN_WASM_SDK, or rebuild it to embed one.",
                self.shared.sdk.display()
            ),
            Some(p) => format!("{} on {} writes it", p.model, p.name()),
            None => "Pick a model for writing views in the AI tab first.".to_string(),
        };
        let mut targets = vec![json!({ "value": "", "label": "A new view" })];
        for view in &settings.views {
            if let ViewKind::Wasm(hash) = &view.kind
                && self.shared.state.views.source(hash).is_some()
            {
                targets.push(
                    json!({ "value": view.id, "label": format!("A change to /v/{}", view.id) }),
                );
            }
        }
        let ledgers = self.ledger_options("Pick its ledger");
        let new = cel("!has(s.writer.target) || s.writer.target == ''");
        vtree::card("writer")
            .title("Have a model write a view")
            .children([
                vtree::text("writer-model").variant("caption").text(model),
                vtree::select("writer-target")
                    .label("What to write")
                    .options(Value::Array(targets))
                    .bind("writer.target"),
                vtree::input("writer-id")
                    .label("Its address, /v/…")
                    .placeholder("lowercase letters, digits and dashes")
                    .visible(new.clone())
                    .bind("writer.id"),
                vtree::select("writer-ledger")
                    .label("The ledger it reads")
                    .options(ledgers)
                    .visible(new.clone())
                    .bind("writer.ledger"),
                vtree::input("writer-ask")
                    .label("What it shows")
                    .variant("multiline")
                    .placeholder("A page for each month, with a chart of the spending by category…")
                    .bind("writer.ask"),
                vtree::button("writer-go")
                    .label("Write it")
                    .variant("primary")
                    .disabled(self.busy || provider.is_none())
                    .on_press(Handler::action("write_view")),
                vtree::progress("writer-busy")
                    .variant("spinner")
                    .label("Writing it")
                    .visible(self.busy && !self.modules),
                self.writing_log(false, "writer-log"),
                notice("writer-result", "writer.result"),
            ])
    }

    /// Every model of every provider, for a view to answer with: `<provider URL> <model>`.
    fn model_options(&self, settings: &settings::Settings) -> Value {
        let mut options = vec![json!({ "value": "", "label": "The one views are written with" })];
        for listed in settings.ai.pool(&self.shared.state.peer.shared_accounts()) {
            for model in &listed.suggestions {
                options.push(json!({
                    "value": format!("{} {model}", listed.account.id),
                    "label": format!("{} › {model}", listed.label()),
                }));
            }
        }
        Value::Array(options)
    }

    fn write_view(&mut self, out: &mut Outbox, action: &Action) {
        if self.busy {
            return;
        }
        let state = self.shared.state.clone();
        let job = (|| {
            let settings = state.settings.get();
            let provider = settings
                .ai
                .provider(&state.peer.shared_accounts(), Use::Views)
                .ok_or("Pick a model for writing views in the AI tab first.")?;
            let ask = text(action, "writer.ask");
            if ask.is_empty() {
                return Err("Say what it shows.".to_string());
            }
            let target = text(action, "writer.target");
            let (id, ledger, revise) = if target.is_empty() {
                let id = text(action, "writer.id");
                if !settings::valid_view_id(&id) {
                    return Err("Its address needs lowercase letters, digits and dashes.".into());
                }
                if settings.views.iter().any(|v| v.id == id) {
                    return Err(format!("There's a view at /v/{id} already."));
                }
                (id, text(action, "writer.ledger"), None)
            } else {
                let view = settings
                    .views
                    .iter()
                    .find(|v| v.id == target)
                    .ok_or("That view is gone.")?;
                let ViewKind::Wasm(hash) = &view.kind else {
                    return Err("Built-in views can't be changed.".into());
                };
                let source = state
                    .views
                    .source(hash)
                    .ok_or("That view's source isn't here.")?;
                let ledger = view
                    .ledger
                    .clone()
                    .ok_or("Pick that view's ledger first.")?;
                (view.id.clone(), ledger, Some((view.id.clone(), source)))
            };
            let ledger =
                views::ledger_of(&state.peer.library, &ledger).ok_or("Pick its ledger.")?;
            Ok((
                provider,
                writer::Job {
                    ask,
                    ledger,
                    revise,
                    id,
                },
            ))
        })();
        let (provider, job) = match job {
            Ok(job) => job,
            Err(err) => {
                return out.signal(json!({ "writer": { "result": feedback("failure", err) } }));
            }
        };
        self.busy = true;
        self.modules = false;
        self.writing.clear();
        out.signal(json!({ "writer": { "result": feedback("info", "") } }));
        let (llm, done, sdk) = (
            self.shared.llm.clone(),
            self.done.clone(),
            self.shared.sdk.clone(),
        );
        let save = {
            let state = state.clone();
            move |saved: writer::Saved| save_written(&state, saved)
        };
        tokio::spawn(writer::run(job, provider, llm, sdk, save, move |event| {
            let _ = done.send(Done::Writer(event));
        }));
        self.draw(out);
    }

    /// What work done away from the session came to.
    fn finished(&mut self, out: &mut Outbox, done: Done) {
        if !self.admitted {
            return;
        }
        match done {
            Done::Models {
                account,
                save,
                result,
            } => self.models_listed(out, account, save, result),
            Done::Shared { ledger, result } => {
                if let Err(err) = result {
                    let k = name_key(&ledger);
                    out.signal(json!({ "share": { &k: { "result": feedback("failure", err) } } }));
                }
                self.draw(out);
            }
            Done::Writer(agent::Event::Used(_)) => {}
            Done::Writer(agent::Event::Said(text)) => {
                self.writing.push((false, text));
                self.draw(out);
            }
            Done::Writer(agent::Event::Step(text)) => {
                self.writing.push((true, text));
                self.draw(out);
            }
            Done::Writer(agent::Event::Done(result)) if self.modules => {
                self.busy = false;
                out.signal(match result {
                    Ok(made) => json!({ "modules": { "ask": "", "result": feedback("success", format!("Saved {made}.")) } }),
                    Err(err) => json!({ "modules": { "result": feedback("failure", err) } }),
                });
                self.draw(out);
            }
            Done::Writer(agent::Event::Done(result)) => {
                self.busy = false;
                out.signal(match &result {
                    Ok(id) => {
                        // its fields start over, with what it is now
                        self.loaded.retain(|v| v != id);
                        json!({ "writer": { "ask": "", "id": "", "result": feedback("success", format!("Saved /v/{id}. Set it up and publish it above.")) } })
                    }
                    Err(err) => json!({ "writer": { "result": feedback("failure", err.clone()) } }),
                });
                self.draw(out);
            }
        }
    }
}

/// Keeps a view the model wrote: a new one, for the users the admin picks until they say
/// otherwise, or a new module for the one it revised.
fn save_written(state: &AppState, saved: writer::Saved) -> Result<(), String> {
    let hash = state.views.add(&saved.wasm)?;
    state.views.save_source(&hash, &saved.source)?;
    state.settings.change(|s| {
        match s.views.iter_mut().find(|v| v.id == saved.id) {
            Some(view) => {
                view.kind = ViewKind::Wasm(hash.clone());
                if !saved.title.is_empty() {
                    view.title = saved.title.clone();
                }
                for (name, value) in &saved.params {
                    view.params.entry(name.clone()).or_insert(value.clone());
                }
            }
            None => s.views.push(View {
                id: saved.id.clone(),
                kind: ViewKind::Wasm(hash.clone()),
                enabled: false,
                title: saved.title.clone(),
                ledger: Some(saved.ledger.clone()),
                params: saved.params.clone(),
                users: Some(Vec::new()),
                link: None,
                session_days: 7,
            }),
        }
        Ok(())
    })?;
    views::keep_used(state);
    Ok(())
}
