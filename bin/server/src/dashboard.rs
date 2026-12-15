//! The admin dashboard: a [hyperb](https://github.com/hypereffect/hyperb) app to see the
//! ledgers, choose and set up the reports the server publishes and who may open them, and manage
//! the users, the API keys and the admins. It answers over HTTP (`hyperb://<host>:<admin
//! port>`, which `/admin` opens in a web renderer for browsers) and over iroh
//! (`hyperb://<endpoint id>`).
//!
//! Every renderer proves a key, and only the admins' get in. Any other gets a pairing code,
//! which an admin approves in the dashboard. While there are no admins, the code the server
//! prints when it starts makes the first one.

use crate::{
    api::AppState,
    reports,
    settings::{self, Admin, ApiKey, BUILTIN_REPORTS, Report, ReportKind, User},
};
use hypereffect::{
    Action, App, FileInfo, Files, Handler, Map, Outbox, RendererMessage, Value, cel, json,
    vtree::{self, Node},
};
use hyperserve::{Identity, PublicKey, Session};
use rigatonn_common::entry::to_hex;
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
    /// where the API and the reports are reached from outside, `http://<host>:<port>`
    pub public: String,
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
/// with an older hypereffect: this one has files, to upload reports with.
async fn run(mut session: Session, shared: Arc<Shared>) {
    let mut app = Dashboard::new(shared, session.key);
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
    /// the reports whose fields were filled in, so what's typed there isn't overwritten
    loaded: Vec<String>,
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

/// Where a report's fields are, under `reports`: signal paths have no dashes, and report ids no
/// underscores.
fn report_key(id: &str) -> String {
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
    fn new(shared: Arc<Shared>, key: PublicKey) -> Self {
        Dashboard {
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
            // a new config may name other reports
            ledgers.iter().map(|l| l.config().version).sum(),
        )
    }

    /// Draws what the caller may see now, sending only what changed.
    fn draw(&mut self, out: &mut Outbox) {
        self.admitted = self.is_admin();
        self.seen = self.seen_now();
        let tree = if self.admitted {
            self.fill_fields(out);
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
                vtree::tab("tab-reports")
                    .label("Reports")
                    .children(self.reports_tab(&settings)),
                vtree::tab("tab-users")
                    .label("Users")
                    .children(self.users_tab(&settings)),
                vtree::tab("tab-keys")
                    .label("API keys")
                    .children(self.keys_tab(&settings)),
                vtree::tab("tab-admins")
                    .label("Admins")
                    .children(self.admins_tab(&settings)),
            ]),
        ])
    }

    fn server_tab(&self) -> Vec<Node> {
        let state = &self.shared.state;
        let mut nodes = vec![
            vtree::text("server-api").text(format!(
                "The API is at {}/api, and the reports at {}/v/<report>.",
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
                "None yet. Make the server a member of one from the admin app: it joins the \
                 ledgers peers share with it.",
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
        nodes
    }

    /// Every report of every ledger, as options of a select: `<ledger id>/<the report's name>`.
    fn ledger_reports(&self) -> Value {
        let mut reports = vec![json!({ "value": "", "label": "None: the module above" })];
        for ledger in self.shared.state.peer.library.list() {
            let config = ledger.config();
            for report in &config.reports {
                reports.push(json!({
                    "value": format!("{}/{}", ledger.id.to_hex(), report.name),
                    "label": format!("{} › {}", config.name, report.name),
                }));
            }
        }
        Value::Array(reports)
    }

    /// Every ledger, as options of the selects of a report.
    fn ledger_options(&self, any: &str) -> Value {
        let mut ledgers = vec![json!({ "value": "", "label": any })];
        for ledger in self.shared.state.peer.library.list() {
            let config = ledger.config();
            ledgers.push(json!({ "value": ledger.id.to_hex(), "label": config.name }));
        }
        Value::Array(ledgers)
    }

    fn reports_tab(&self, settings: &settings::Settings) -> Vec<Node> {
        let mut nodes = vec![vtree::text("reports-about").variant("caption").text(
            "What the server publishes, each at its own address. Built-in reports can be turned \
             off; the others are wasm modules, which answer requests from a ledger's state and \
             entries.",
        )];
        for report in &settings.reports {
            nodes.push(self.report_card(report, settings));
        }
        nodes.push(
            vtree::card("report-new").title("New report").children([
                vtree::input("report-new-id")
                    .label("Its address, /v/…")
                    .placeholder("lowercase letters, digits and dashes")
                    .bind("report_new.id"),
                vtree::input("report-new-title")
                    .label("Title")
                    .bind("report_new.title"),
                vtree::file("report-new-module")
                    .label("Its module (.wasm)")
                    .set("accept", ".wasm,application/wasm")
                    .bind("report_new.module"),
                vtree::select("report-new-ledger-report")
                    .label("Or one of a ledger's reports, which its leader keeps")
                    .options(self.ledger_reports())
                    .bind("report_new.ledger_report"),
                vtree::button("report-new-add")
                    .label("Add report")
                    .variant("primary")
                    .on_press(Handler::action("add_report").indicator("_adding_report")),
                notice("report-new-result", "report_new.result"),
            ]),
        );
        nodes
    }

    fn report_card(&self, report: &Report, settings: &settings::Settings) -> Node {
        let k = report_key(&report.id);
        let at = format!("reports.{k}");
        let el = |name: &str| format!("report-{}-{name}", report.id);
        let on = |name: &str| Handler::action(name).payload(report.id.as_str());
        let url = format!("{}/v/{}", self.shared.public, report.id);
        let (kind, deletable) = match &report.kind {
            ReportKind::Builtin(id) => (
                BUILTIN_REPORTS
                    .iter()
                    .find(|(b, _)| b == id)
                    .map_or("Built in".to_string(), |(_, about)| {
                        format!("Built in: {about}")
                    }),
                false,
            ),
            ReportKind::Wasm(hash) => (
                format!(
                    "Module {} · {} KiB",
                    short(hash),
                    self.shared.state.reports.size(hash) / 1024
                ),
                true,
            ),
            ReportKind::Ledger(name) => (format!("Its ledger's report {name}"), true),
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
                    .variant(if report.enabled { "success" } else { "neutral" })
                    .text(if report.enabled { "On" } else { "Off" }),
                vtree::button(el("open"))
                    .label("Open")
                    .variant("plain")
                    .visible(report.enabled)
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
                    .label("Parameters it always has, a name = value a line")
                    .variant("multiline")
                    .bind(format!("{at}.params")),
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
        if let Some(link) = &report.link {
            let link = format!("{}/v/{}#{link}", self.shared.public, report.id);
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
                        .visible(report.enabled)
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
                    .on_press(on("save_report")),
                vtree::button(el("delete"))
                    .label("Delete")
                    .variant("failure")
                    .visible(deletable)
                    .on_press(Handler::patch(
                        json!({ "reports": { &k: { "confirm": true } } }),
                    )),
            ]),
        );
        children.push(
            vtree::row(el("confirm"))
                .wrap(true)
                .visible(cel(format!("has(s.{at}.confirm) && s.{at}.confirm")))
                .children([
                    vtree::text(el("confirm-text")).text(format!("Delete {}?", report.id)),
                    vtree::button(el("confirm-yes"))
                        .label("Delete for good")
                        .variant("failure")
                        .on_press(on("delete_report")),
                    vtree::button(el("confirm-no"))
                        .label("Keep it")
                        .on_press(Handler::patch(
                            json!({ "reports": { &k: { "confirm": false } } }),
                        )),
                ]),
        );
        children.push(notice(&el("result"), &format!("{at}.result")));
        vtree::card(el("card"))
            .title(format!("{} (/v/{})", report.title(), report.id))
            .children(children)
    }

    /// What the fields of the reports not filled in yet start with: what they are now.
    fn fill_fields(&mut self, out: &mut Outbox) {
        let settings = self.shared.state.settings.get();
        let mut fields = Map::new();
        for report in &settings.reports {
            if self.loaded.contains(&report.id) {
                continue;
            }
            self.loaded.push(report.id.clone());
            fields.insert(
                report_key(&report.id),
                report_fields(report, &settings.users),
            );
        }
        if !fields.is_empty() {
            out.signal(json!({ "reports": fields }));
        }
    }

    fn add_report(&mut self, out: &mut Outbox, action: &Action) {
        let result = (|| {
            let id = text(action, "report_new.id");
            if !settings::valid_report_id(&id) {
                return Err("Its address needs lowercase letters, digits and dashes.".to_string());
            }
            // `<ledger id>/<its report's name>`
            let ledger_report = text(action, "report_new.ledger_report");
            let (kind, ledger) = match ledger_report.split_once('/') {
                Some((ledger, name)) => (ReportKind::Ledger(name.into()), Some(ledger.to_string())),
                None => {
                    let wasm = self.picked(action, "report_new.module")?;
                    (
                        ReportKind::Wasm(self.shared.state.reports.add(&wasm)?),
                        None,
                    )
                }
            };
            let title = text(action, "report_new.title");
            self.shared.state.settings.change(|s| {
                if s.reports.iter().any(|v| v.id == id) {
                    return Err(format!("There's a report at /v/{id} already."));
                }
                s.reports.push(Report {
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
                    "report_new": { "id": "", "title": "", "module": [], "ledger_report": "", "result": feedback("success", format!("Added /v/{id}: set it up, then publish it.")) },
                }));
                self.draw(out);
            }
            Err(err) => out.signal(json!({ "report_new": { "result": feedback("failure", err) } })),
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

    fn save_report(&mut self, out: &mut Outbox, action: &Action) {
        let Some(id) = action
            .payload
            .as_ref()
            .and_then(Value::as_str)
            .map(String::from)
        else {
            return;
        };
        let at = format!("reports.{}", report_key(&id));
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
                .and_then(|wasm| self.shared.state.reports.add(&wasm))
            {
                Ok(hash) => Some(hash),
                Err(err) => {
                    return out.signal(json!({ "reports": { report_key(&id): { "result": feedback("failure", err) } } }));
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
            let report = s
                .reports
                .iter_mut()
                .find(|v| v.id == id)
                .ok_or("That report is gone.")?;
            report.enabled = flag(action, &format!("{at}.enabled"));
            report.title = field("title");
            report.ledger = optional("ledger");
            if report.builtin().is_none() {
                report.params = field("params")
                    .lines()
                    .filter_map(|line| line.split_once('='))
                    .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
                    .filter(|(name, _)| !name.is_empty())
                    .collect();
                if report.enabled && report.ledger.is_none() {
                    return Err("Pick its ledger before publishing it.".to_string());
                }
            }
            let access = field("access");
            report.users = (access == "users").then_some(users);
            report.link = match access.as_str() {
                "link" => report
                    .link
                    .take()
                    .or_else(|| Some(settings::random_hex(16))),
                _ => None,
            };
            report.session_days = field("days").parse().unwrap_or(7).clamp(1, 366);
            if let Some(hash) = &replaced {
                report.kind = ReportKind::Wasm(hash.clone());
            }
            Ok(())
        });
        let k = report_key(&id);
        match result {
            Ok(()) => {
                reports::keep_used(&self.shared.state);
                out.signal(json!({ "reports": { &k: { "module": [], "result": feedback("success", "Saved.") } } }));
                self.draw(out);
            }
            Err(err) => {
                out.signal(json!({ "reports": { &k: { "result": feedback("failure", err) } } }))
            }
        }
    }

    /// Gives a report open to anyone with its link another one, which the old one stops working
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
            let report = s
                .reports
                .iter_mut()
                .find(|v| v.id == id && v.link.is_some())
                .ok_or("That report isn't open to anyone with its link.")?;
            report.link = Some(settings::random_hex(16));
            Ok(())
        });
        let k = report_key(&id);
        match result {
            Ok(()) => {
                out.signal(json!({ "reports": { &k: { "result": feedback("success", "The old link doesn't work anymore.") } } }));
                self.draw(out);
            }
            Err(err) => {
                out.signal(json!({ "reports": { &k: { "result": feedback("failure", err) } } }))
            }
        }
    }

    fn delete_report(&mut self, out: &mut Outbox, action: &Action) {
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
                .reports
                .iter()
                .position(|v| v.id == id && v.builtin().is_none())
                .ok_or("That report can't be deleted.")?;
            s.reports.remove(at);
            Ok(())
        });
        match result {
            Ok(()) => {
                reports::keep_used(&self.shared.state);
                self.loaded.retain(|v| *v != id);
                self.draw(out);
            }
            Err(err) => out.signal(
                json!({ "reports": { report_key(&id): { "result": feedback("failure", err) } } }),
            ),
        }
    }

    fn users_tab(&self, settings: &settings::Settings) -> Vec<Node> {
        let mut nodes = vec![vtree::text("users-about").variant("caption").text(
            "People who may open the reports that aren't open to anyone, signing in with their \
             name and password.",
        )];
        if settings.users.is_empty() {
            nodes.push(vtree::text("users-none").text("No users yet."));
        }
        for user in &settings.users {
            let k = name_key(&user.name);
            let el = |name: &str| format!("user-{k}-{name}");
            let on = |name: &str| Handler::action(name).payload(user.name.as_str());
            let reports: Vec<&str> = settings
                .reports
                .iter()
                .filter(|v| v.users.as_ref().is_some_and(|u| u.contains(&user.name)))
                .map(|v| v.id.as_str())
                .collect();
            nodes.push(
                vtree::card(el("card")).title(user.name.clone()).children([
                    vtree::text(el("reports"))
                        .variant("caption")
                        .text(if reports.is_empty() {
                            "Opens no reports yet: pick them in the Reports tab.".to_string()
                        } else {
                            format!("Opens {}", reports.join(", "))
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
            for report in &mut s.reports {
                if let Some(users) = &mut report.users {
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

/// What a report's fields start with.
fn report_fields(report: &Report, users: &[User]) -> Value {
    let checked: Map<String, Value> = users
        .iter()
        .map(|u| {
            let on = report.users.as_ref().is_some_and(|v| v.contains(&u.name));
            (name_key(&u.name), Value::Bool(on))
        })
        .collect();
    json!({
        "enabled": report.enabled,
        "title": report.title,
        "ledger": report.ledger.clone().unwrap_or_default(),
        "params": report.params.iter().map(|(k, v)| format!("{k} = {v}")).collect::<Vec<_>>().join("\n"),
        "access": match (&report.link, &report.users) {
            (Some(_), _) => "link",
            (None, Some(_)) => "users",
            (None, None) => "anyone",
        },
        "users": checked,
        "days": report.session_days,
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
        out.signal(json!({ "tab": "tab-server", "report_new": {}, "user_new": {}, "key_new": { "ledger": "", "write": false }, "admin_new": {}, "pair": {} }));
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
            "add_report" => self.add_report(out, action),
            "save_report" => self.save_report(out, action),
            "delete_report" => self.delete_report(out, action),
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
