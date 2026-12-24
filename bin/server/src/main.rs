//! A Almanac peer that runs as a server: the same as the apps' (it holds the ledgers it's made a
//! member of, and syncs them with their other members over iroh), without their UI. Ledgers are
//! founded and set up from the admin app. On top:
//!
//! - an HTTP API (see `api`), for other programs, with the API keys its admins make;
//! - reports (see `reports`): pages at `/r/<report>` that publish what the ledgers hold, open to
//!   anyone or to some users, built in or wasm modules;
//! - a dashboard (see `dashboard`), a hyperb app where its admins set all that up, kept in
//!   `<data dir>/server.json` (see `settings`);
//! - backups of all of it in a bucket (see `almanac_backup`), which `almanac_server restore` puts
//!   in an empty data dir.

use axum::{
    Router,
    routing::{get, post},
};
use almanac::MdbxStore;
use almanac_backup::{Backups, Which, text};
use almanac_node::{Library, net};
use serde::Deserialize;
use std::{net::SocketAddr, path::PathBuf, sync::Arc};

mod api;
mod assets;
mod dashboard;
mod reports;
mod settings;
mod web;

#[derive(Deserialize)]
struct Settings {
    #[serde(default = "default_data_dir")]
    data_dir: PathBuf,
    #[serde(default = "default_host")]
    host: String,
    #[serde(default = "default_port")]
    port: u16,
    /// find peers on the local network, as the apps do
    #[serde(default = "default_mdns")]
    mdns: bool,
    /// what the server goes by among peers; the host's name if it's not given
    #[serde(default = "default_name")]
    name: String,
    /// where the dashboard answers over HTTP, on the same host
    #[serde(default = "default_admin_port")]
    admin_port: u16,
    /// serve the dashboard over iroh too
    #[serde(default = "default_admin_iroh")]
    admin_iroh: bool,
    /// keys let in to the dashboard on top of its admins, comma-separated
    #[serde(default)]
    admins: String,
    /// where the server is reached from outside, for the links it shows
    #[serde(default)]
    public_url: Option<String>,
}

fn default_admin_port() -> u16 {
    7334
}

fn default_admin_iroh() -> bool {
    true
}

fn default_data_dir() -> PathBuf {
    PathBuf::from("./data")
}

fn default_host() -> String {
    "127.0.0.1".to_string()
}

fn default_port() -> u16 {
    7333
}

fn default_mdns() -> bool {
    true
}

fn default_name() -> String {
    almanac_common::default_name(&gethostname::gethostname().to_string_lossy(), "server")
}

/// What backups have of the data dir besides the ledgers.
const BACKED_UP: &[&str] = &["server.json", "reports"];

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // reads ALMANAC_DATA_DIR, ALMANAC_HOST, ALMANAC_PORT, ALMANAC_MDNS, ALMANAC_NAME,
    // ALMANAC_ADMIN_PORT, ALMANAC_ADMIN_IROH, ALMANAC_ADMINS and ALMANAC_PUBLIC_URL, and for
    // backups, ALMANAC_BACKUP_* (see `almanac_backup::Config`)
    let settings: Settings = envy::prefixed("ALMANAC_").from_env()?;
    let data_dir = settings.data_dir;
    std::fs::create_dir_all(&data_dir)?;
    let addr: SocketAddr = format!("{}:{}", settings.host, settings.port).parse()?;

    let secret = net::load_or_create_secret(&data_dir)?;
    let (library, problems) =
        Library::<MdbxStore>::open(&data_dir.join("ledgers"), net::author_of(&secret))?;
    for problem in problems {
        eprintln!("{problem}");
    }
    let library = Arc::new(library);
    let backups = almanac_backup::Config::from_env("ALMANAC_BACKUP_")?
        .map(|config| Backups::new(&config, &library.author().public()))
        .transpose()?;
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        None => {}
        Some("restore") => {
            let backups = backups.ok_or_else(|| anyhow::anyhow!("no ALMANAC_BACKUP_BUCKET"))?;
            let found = backups.find(&Which::parse(args)?).await?;
            text::restore_files(&data_dir, &found.node().await?)?;
            return found.ledgers(&library, |_| true).await;
        }
        Some(other) => anyhow::bail!("unknown command {other}: there's only `restore`"),
    }
    let options = net::Options {
        name: settings.name.clone(),
        mdns: settings.mdns,
        ble: false,
    };
    let (node, events) = net::spawn(library.clone(), secret, options);
    {
        let (library, cmd_tx) = (library.clone(), node.cmd_tx.clone());
        std::thread::spawn(move || handle_events(events, &library, &cmd_tx));
    }

    let state = Arc::new(api::AppState {
        settings: Arc::new(settings::Store::open(&data_dir)?),
        reports: Arc::new(almanac_serve::reports::Reports::new(
            &data_dir.join("reports"),
        )?),
        admin_port: settings.admin_port,
        peer: almanac_serve::ledgers::Peer {
            library,
            node,
            name: settings.name,
        },
        data_dir,
    });
    if let Some(backups) = backups {
        let data_dir = state.data_dir.clone();
        let node = move || text::files(&data_dir, BACKED_UP);
        backups.spawn(state.peer.library.clone(), node);
    }
    let settings_store = state.settings.clone();
    for key in settings
        .admins
        .split(',')
        .map(str::trim)
        .filter(|k| !k.is_empty())
    {
        key.parse::<hyperserve::PublicKey>()
            .map_err(|e| anyhow::anyhow!("ALMANAC_ADMINS: {key}: {e}"))?;
        settings_store
            .change(|s| {
                if !s.admins.iter().any(|a| a.key == key) {
                    s.admins.push(settings::Admin {
                        key: key.to_string(),
                        name: String::new(),
                    });
                }
                Ok(())
            })
            .map_err(anyhow::Error::msg)?;
    }
    let pairing = dashboard::Pairing::default();
    if settings_store.read().admins.is_empty() {
        let code = settings::random_hex(4).to_uppercase();
        println!("no admins yet: open the dashboard and enter the setup code {code}");
        *pairing.setup.lock().unwrap() = Some(code);
    }
    let admin_addr: SocketAddr = format!("{}:{}", settings.host, settings.admin_port).parse()?;
    let identity = dashboard::identity(&state.data_dir)?;
    let shared = Arc::new(dashboard::Shared {
        state: state.clone(),
        pairing,
        http: format!("hyperb://{admin_addr}"),
        iroh: settings
            .admin_iroh
            .then(|| format!("hyperb://{}", identity.public())),
        public: settings
            .public_url
            .clone()
            .map(|u| u.trim_end_matches('/').to_string())
            .unwrap_or_else(|| format!("http://{addr}")),
    });
    let listener = std::net::TcpListener::bind(admin_addr)?;
    tokio::spawn(dashboard::serve_http(listener, shared.clone()));
    if settings.admin_iroh {
        tokio::spawn(dashboard::serve_iroh(identity, shared.clone()));
    }

    println!("iroh node id: {}", state.peer.node.node_id);

    let app = Router::new()
        .route("/", get(web::index))
        .route("/admin", get(web::admin))
        .route("/admin/", get(web::admin))
        .route("/admin/{*path}", get(web::admin_asset))
        .route("/api/ledgers", get(api::ledgers))
        .route("/api/node", get(api::node))
        .route("/api/join", post(api::join))
        .route("/api/{ledger}/invite", post(api::invite))
        .route("/api/{ledger}/entry", post(api::entry))
        .route("/api/{ledger}/state", get(api::state))
        .route("/api/{ledger}/entries", get(api::entries))
        .route("/r/{id}", get(reports::root))
        .route("/r/{id}/", get(reports::root))
        .route("/r/{id}/{*path}", get(reports::under))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(addr).await?;
    println!("listening on http://{}", addr);
    axum::serve(listener, app).await?;
    Ok(())
}

/// Logs what the node does, and joins the ledgers peers share with the server: it holds every
/// ledger it's made a member of.
fn handle_events(
    events: std::sync::mpsc::Receiver<net::Event>,
    library: &Library<MdbxStore>,
    cmd_tx: &tokio::sync::mpsc::UnboundedSender<net::Cmd>,
) {
    for event in events {
        match event {
            net::Event::Catalog { peer, catalog } => {
                let from = &catalog.name;
                for ledger in catalog.ledgers.iter().filter(|l| !library.contains(&l.id)) {
                    println!(
                        "joining {} ({}) from {from} ({peer})",
                        ledger.name,
                        ledger.id.short()
                    );
                    let ledger = ledger.id;
                    cmd_tx.send(net::Cmd::Fetch { peer, ledger }).ok();
                }
            }
            net::Event::PeerConnected(peer) => println!("peer connected: {peer}"),
            net::Event::PeerDisconnected(peer) => println!("peer disconnected: {peer}"),
            net::Event::Synced {
                peer,
                ledger,
                received,
                sent,
                report,
            } => {
                println!(
                    "synced {} with {peer}: {received} in, {sent} out",
                    ledger.short()
                );
                for (id, err) in report.failed {
                    println!("  entry {id} isn't in effect: {err}");
                }
            }
            net::Event::Followed { peer, ledger, .. } => {
                println!("{} has a new config, via {peer}", ledger.short())
            }
            net::Event::Fetched {
                peer,
                ledger,
                result,
            } => match result {
                Ok(()) => println!("joined {} from {peer}", ledger.short()),
                Err(err) => eprintln!("joining {} from {peer}: {err}", ledger.short()),
            },
            net::Event::Unreachable { peer, error } => eprintln!("{peer} unreachable: {error}"),
            net::Event::Error(err) => eprintln!("sync: {err}"),
            _ => {}
        }
    }
}
