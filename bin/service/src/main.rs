//! A hosted Almanac peer: it holds ledgers for many users, syncing them with their members
//! over iroh as any peer does. Its users make ledgers in a web dashboard (from templates, copies
//! of their state modules, or their own source), write their programs there with a model (see
//! `programs`), publish views of them, and reach them with the Almanac server's HTTP API, with
//! their own keys. They pay for what their state modules and views burn, what their ledgers keep,
//! and what models write for them (see `billing`), up to a limit they set.

use almanac::MdbxStore;
use almanac_node::{Library, net};
use almanac_serve::{ledgers::Peer, llm::Client, reports::Reports as Views, write::fetch::Fetch};
use axum::{
    Router,
    extract::DefaultBodyLimit,
    routing::{get, post, put},
};
use std::{net::SocketAddr, sync::Arc};

mod api;
mod auth;
mod backup;
mod billing;
mod buckets;
mod config;
mod db;
mod google;
mod meter;
mod modules;
mod programs;
mod state;
mod views;
mod web;

use state::AppState;

const MAX_WASM_SIZE: usize = 64 * 1024 * 1024;
/// the most source the dashboard sends
const MAX_JSON: usize = 2 * 1024 * 1024;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    almanac::limit_fuel();
    let config = config::Config::from_env()?;
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        None => {}
        Some("restore") => return backup::restore(&config, args).await,
        Some(other) => anyhow::bail!("unknown command {other}: there's only `restore`"),
    }
    let addr: SocketAddr = format!("{}:{}", config.host, config.port).parse()?;
    let state = start(config)?;
    meter::spawn(state.clone());
    backup::spawn(&state)?;
    buckets::spawn(state.clone());
    if state.config.provider().is_none() {
        println!(
            "no model set up (ALMANAC_SERVICE_LLM_PROVIDER): models won't write state modules or views"
        );
    }
    println!("iroh node id: {}", state.peer.node.node_id);

    let app = router(state);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    println!("listening on http://{addr}");
    axum::serve(listener, app).await?;
    Ok(())
}

/// Opens what's in the data dir, and starts the node.
fn start(config: config::Config) -> anyhow::Result<Arc<AppState>> {
    let data_dir = config.data_dir.clone();
    std::fs::create_dir_all(&data_dir)?;
    let modules_dir = data_dir.join("modules");
    std::fs::create_dir_all(&modules_dir)?;

    let secret = net::load_or_create_secret(&data_dir)?;
    let (library, problems) =
        Library::<MdbxStore>::open(&data_dir.join("ledgers"), net::author_of(&secret))?;
    for problem in problems {
        eprintln!("{problem}");
    }
    let library = Arc::new(library);
    let options = net::Options {
        name: config.name.clone(),
        mdns: config.mdns,
        ble: false,
    };
    let (node, events) = net::spawn(library.clone(), secret, options);

    let state = Arc::new(AppState {
        db: db::Db::open(&data_dir.join("service.db"))?,
        peer: Peer {
            library,
            node,
            name: config.name.clone(),
        },
        views: Arc::new(Views::new(&data_dir.join("views"))?),
        llm: Arc::new(Client::new("almanac-service")),
        fetch: Fetch::new("almanac-service", config.reach()?),
        http: google::http_client(),
        programs: programs::Programs::new(data_dir.join("drafts")),
        buckets: buckets::Buckets::default(),
        modules_dir,
        config,
    });
    {
        let state = state.clone();
        std::thread::spawn(move || handle_events(events, &state));
    }
    Ok(state)
}

fn router(state: Arc<AppState>) -> Router {
    let wasm = DefaultBodyLimit::max(MAX_WASM_SIZE);
    Router::new()
        // the pages
        .route("/", get(web::page))
        .route("/login", get(web::page))
        .route("/signup", get(web::page))
        .route("/join", get(web::page))
        .route("/app", get(web::page))
        .route(web::APK, get(web::apk))
        .route("/app/{*path}", get(web::app))
        // the ledger API
        .route(
            "/api/ledgers",
            get(api::ledgers).post(api::found).layer(wasm),
        )
        .route("/api/node", get(api::node))
        .route("/api/{ledger}", axum::routing::delete(api::remove_ledger))
        .route("/api/join", post(api::join))
        .route("/api/{ledger}/invite", post(api::invite))
        .route("/api/{ledger}/config", put(api::configure))
        .route(
            "/api/{ledger}/modules/state",
            put(api::update_state).layer(wasm),
        )
        .route("/api/{ledger}/entry", post(api::entry))
        .route("/api/{ledger}/state", get(api::state))
        .route("/api/{ledger}/entries", get(api::entries))
        .route("/api/{ledger}/form", get(api::form))
        .route("/api/{ledger}/labels", post(api::labels))
        .route("/api/{ledger}/suggest", post(api::suggest))
        .route("/api/usage", get(api::usage))
        // the dashboard's
        .route("/app/api/info", get(api::info))
        .route("/app/api/signup", post(auth::sign_up))
        .route("/app/api/login", post(auth::sign_in))
        .route("/app/api/logout", post(auth::sign_out))
        .route("/app/api/me", get(auth::me))
        .route("/app/api/secret", post(auth::new_secret_for))
        .route("/app/auth/google", get(google::start))
        .route("/app/auth/google/callback", get(google::callback))
        .route("/app/api/templates/{id}", get(api::template_source))
        .route("/app/api/ledgers", post(api::new_ledger))
        .route("/app/api/ledgers/{ledger}", get(api::ledger_detail))
        .route("/app/api/ledgers/{ledger}/export", get(api::export))
        .route("/app/api/compile", post(api::compile))
        .route(
            "/app/api/ledgers/{ledger}/programs",
            get(api::programs_view),
        )
        .route(
            "/app/api/ledgers/{ledger}/programs/files/{file}",
            put(api::write_file).delete(api::delete_file),
        )
        .route(
            "/app/api/ledgers/{ledger}/programs/discard",
            post(api::discard),
        )
        .route(
            "/app/api/ledgers/{ledger}/programs/publish",
            post(api::publish),
        )
        .route(
            "/app/api/ledgers/{ledger}/programs/chat",
            post(api::ask).delete(api::forget_chat),
        )
        .route(
            "/app/api/ledgers/{ledger}/programs/chat/stop",
            post(api::stop_chat),
        )
        .route("/app/api/views", get(api::list_views).put(api::put_view))
        .route(
            "/app/api/views/{id}",
            axum::routing::delete(api::remove_view),
        )
        .route("/app/api/views/{id}/link", post(api::new_link))
        .route("/app/api/keys", get(api::list_keys).post(api::new_key))
        .route("/app/api/keys/{id}", axum::routing::delete(api::remove_key))
        .route(
            "/app/api/bucket",
            get(buckets::show).put(buckets::set).delete(buckets::forget),
        )
        .route("/app/api/bucket/now", post(buckets::now))
        .route("/app/api/usage", get(api::usage))
        .route("/app/api/limit", put(api::set_limit))
        .layer(DefaultBodyLimit::max(MAX_JSON))
        // the views
        .route("/v/{id}", get(views::root))
        .route("/v/{id}/", get(views::root))
        .route("/v/{id}/{*path}", get(views::under))
        .with_state(state)
}

/// Logs what the node does. Unlike a server with one admin, it only joins the ledgers its
/// users asked it to (see `api::join`): what peers share with it is no one's to pay for.
fn handle_events(events: std::sync::mpsc::Receiver<net::Event>, state: &AppState) {
    for event in events {
        match event {
            net::Event::Catalog { peer, catalog } => {
                for ledger in &catalog.ledgers {
                    let wanted = state
                        .db
                        .ledger_owner(&ledger.id.to_hex())
                        .ok()
                        .flatten()
                        .is_some();
                    if wanted && !state.peer.library.contains(&ledger.id) {
                        println!(
                            "joining {} ({}) from {peer}",
                            ledger.name,
                            ledger.id.short()
                        );
                        let ledger = ledger.id;
                        state
                            .peer
                            .node
                            .cmd_tx
                            .send(net::Cmd::Fetch { peer, ledger })
                            .ok();
                    }
                }
            }
            net::Event::PeerConnected(peer) => println!("peer connected: {peer}"),
            net::Event::PeerDisconnected(peer) => println!("peer disconnected: {peer}"),
            net::Event::Synced {
                peer,
                ledger,
                received,
                sent,
                ..
            } => println!(
                "synced {} with {peer}: {received} in, {sent} out",
                ledger.short()
            ),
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

#[cfg(test)]
mod tests;
