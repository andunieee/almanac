//! A Rigatonn peer that runs as a server: the same as the apps' (it holds ledgers, founds them or
//! joins them, and syncs them with their other members over iroh), without their UI. On top:
//!
//! - an HTTP API (see `api`), for other programs, with the API keys its admins make;
//! - views (see `views`): pages at `/v/<view>` that publish what the ledgers hold, open to
//!   anyone or to some users, built in or wasm modules;
//! - a dashboard (see `dashboard`), a hyperb app where its admins set all that up, kept in
//!   `<data dir>/server.json` (see `settings`).

use axum::{
    Router,
    extract::DefaultBodyLimit,
    routing::{any, get, post, put},
};
use rigatonn::MdbxStore;
use rigatonn_node::{Library, net};
use serde::Deserialize;
use std::{net::SocketAddr, path::PathBuf, sync::Arc};

mod ai;
mod api;
mod ask;
mod assets;
mod dashboard;
mod settings;
mod views;
mod web;

const MAX_WASM_SIZE: usize = 64 * 1024 * 1024;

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
    /// what the views models write are compiled with, if not the SDK this binary embeds: what
    /// `just wasm-sdk` builds
    #[serde(default)]
    wasm_sdk: Option<PathBuf>,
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
    gethostname::gethostname().to_string_lossy().into_owned()
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // reads RIGATONN_DATA_DIR, RIGATONN_HOST, RIGATONN_PORT, RIGATONN_MDNS, RIGATONN_NAME,
    // RIGATONN_ADMIN_PORT, RIGATONN_ADMIN_IROH, RIGATONN_ADMINS, RIGATONN_PUBLIC_URL and
    // RIGATONN_WASM_SDK
    let settings: Settings = envy::prefixed("RIGATONN_").from_env()?;
    let data_dir = settings.data_dir;
    std::fs::create_dir_all(&data_dir)?;
    // the SDK this binary embeds goes here unless there's one, or RIGATONN_WASM_SDK says where
    let wasm_sdk = settings
        .wasm_sdk
        .clone()
        .unwrap_or_else(|| data_dir.join("wasm-sdk"));
    if !rigatonn_serve::compile::available(&wasm_sdk) {
        anyhow::bail!(
            "this server needs a wasm SDK to compile views, and there's none in {}: build one \
             with `just wasm-sdk` and give it its path in RIGATONN_WASM_SDK, or build the server \
             to embed one",
            wasm_sdk.display()
        );
    }
    let addr: SocketAddr = format!("{}:{}", settings.host, settings.port).parse()?;

    let secret = net::load_or_create_secret(&data_dir)?;
    let (library, problems) =
        Library::<MdbxStore>::open(&data_dir.join("ledgers"), net::author_of(&secret))?;
    for problem in problems {
        eprintln!("{problem}");
    }
    let library = Arc::new(library);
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
        views: Arc::new(rigatonn_serve::views::Views::new(&data_dir.join("views"))?),
        asks: ask::Asks::default(),
        llm: Arc::new(ai::llm::Client::new("rigatonn-server")),
        admin_port: settings.admin_port,
        peer: rigatonn_serve::ledgers::Peer {
            library,
            node,
            name: settings.name,
        },
        peers_path: data_dir.join("peers"),
        data_dir,
    });
    let settings_store = state.settings.clone();
    for key in settings
        .admins
        .split(',')
        .map(str::trim)
        .filter(|k| !k.is_empty())
    {
        key.parse::<hyperserve::PublicKey>()
            .map_err(|e| anyhow::anyhow!("RIGATONN_ADMINS: {key}: {e}"))?;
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
        llm: state.llm.clone(),
        sdk: wasm_sdk,
    });
    let listener = std::net::TcpListener::bind(admin_addr)?;
    tokio::spawn(dashboard::serve_http(listener, shared.clone()));
    if settings.admin_iroh {
        tokio::spawn(dashboard::serve_iroh(identity, shared.clone()));
    }

    for peer in state.saved_peers() {
        state.peer.node.cmd_tx.send(net::Cmd::Connect { peer }).ok();
    }
    println!("iroh node id: {}", state.peer.node.node_id);

    let app = Router::new()
        .route("/", get(web::index))
        .route("/admin", get(web::admin))
        .route("/admin/", get(web::admin))
        .route("/admin/{*path}", get(web::admin_asset))
        .route(
            "/api/ledgers",
            get(api::ledgers)
                .post(api::found)
                .layer(DefaultBodyLimit::max(MAX_WASM_SIZE)),
        )
        .route("/api/node", get(api::node))
        .route("/api/peers", post(api::add_peer))
        .route("/api/{ledger}/join", post(api::join))
        .route("/api/{ledger}/config", put(api::configure))
        .route(
            "/api/{ledger}/modules/state",
            put(api::update_state).layer(DefaultBodyLimit::max(MAX_WASM_SIZE)),
        )
        .route("/api/{ledger}/entry", post(api::entry))
        .route("/api/{ledger}/state", get(api::state))
        .route("/api/{ledger}/entries", get(api::entries))
        .route(
            "/v/{id}",
            any(views::root).layer(DefaultBodyLimit::max(views::MAX_BODY)),
        )
        .route(
            "/v/{id}/",
            any(views::root).layer(DefaultBodyLimit::max(views::MAX_BODY)),
        )
        .route(
            "/v/{id}/{*path}",
            any(views::under).layer(DefaultBodyLimit::max(views::MAX_BODY)),
        )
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
