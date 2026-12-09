//! A Ribolita peer that runs as a server: the same as the apps' (it holds ledgers, founds them or
//! joins them, and syncs them with their other members over iroh), without a UI, and with an
//! HTTP API on top (see `api`).

use axum::{
    Router,
    extract::DefaultBodyLimit,
    routing::{get, post, put},
};
use ribolita::MdbxStore;
use ribolita_node::{Library, net};
use serde::Deserialize;
use std::{net::SocketAddr, path::PathBuf, sync::Arc};

mod api;
mod errors;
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
    // reads RIBOLITA_DATA_DIR, RIBOLITA_HOST, RIBOLITA_PORT, RIBOLITA_MDNS and RIBOLITA_NAME
    let settings: Settings = envy::prefixed("RIBOLITA_").from_env()?;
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
        api_key: api::load_or_create_api_key(&data_dir)?,
        name: settings.name,
        peers_path: data_dir.join("peers"),
        data_dir,
        library,
        node,
    });
    for peer in state.saved_peers() {
        state.node.cmd_tx.send(net::Cmd::Connect { peer }).ok();
    }
    println!("iroh node id: {}", state.node.node_id);

    let app = Router::new()
        .route("/", get(web::index))
        .route(
            "/api/ledgers",
            get(api::ledgers)
                .post(api::found)
                .layer(DefaultBodyLimit::max(MAX_WASM_SIZE)),
        )
        .route("/api/node", get(api::node))
        .route("/api/peers", post(api::add_peer))
        .route("/api/:ledger/join", post(api::join))
        .route("/api/:ledger/config", put(api::configure))
        .route(
            "/api/:ledger/programs",
            post(api::add_program).layer(DefaultBodyLimit::max(MAX_WASM_SIZE)),
        )
        .route(
            "/api/:ledger/programs/:program",
            put(api::update_program)
                .delete(api::remove_program)
                .layer(DefaultBodyLimit::max(MAX_WASM_SIZE)),
        )
        .route("/api/:ledger/entry", post(api::entry))
        .route("/api/:ledger/state", get(api::state))
        .route("/api/:ledger/entries", get(api::entries))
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
