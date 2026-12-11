//! The HTTP API, for what has no UI to go through: every request carries one of the API keys
//! the dashboard makes as `Authorization: Bearer <key>`, which reaches every ledger or one, and
//! may only read or write too. It acts as the server's peer does:
//! entries made through it are the server's, signed with its key, and only the ledgers it leads
//! can have their configs changed.

use crate::settings::{self, ApiKey};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State as AxumState},
    http::{HeaderMap, header::AUTHORIZATION},
};
use rigatonn_common::entry::EntryOutput;
use rigatonn_serve::{
    ApiError,
    ledgers::{
        ConfigRequest, ConfigResponse, EntriesParams, EntryRequest, EntryResponse, LedgerOutput,
        Peer, ProgramResponse, ledger_output,
    },
};
use serde::Deserialize;
use std::{path::PathBuf, sync::Arc};

pub(crate) struct AppState {
    pub(crate) data_dir: PathBuf,
    pub(crate) settings: Arc<settings::Store>,
    pub(crate) views: Arc<rigatonn_serve::views::Views>,
    /// the conversations of the `ask` views
    pub(crate) asks: crate::ask::Asks,
    /// talks to the providers of models
    pub(crate) llm: Arc<crate::ai::llm::Client>,
    /// where the dashboard answers over HTTP, on the same host
    pub(crate) admin_port: u16,
    /// the ledgers it holds, and its node
    pub(crate) peer: Peer,
    /// the peers to keep connected to, one ticket or node id per line
    pub(crate) peers_path: PathBuf,
}

impl AppState {
    pub(crate) fn saved_peers(&self) -> Vec<String> {
        std::fs::read_to_string(&self.peers_path)
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect()
    }
}

/// The server's node id, and a ticket peers can dial it with.
pub(crate) async fn node(
    AxumState(state): AxumState<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    authorize(&headers, &state, None, false)?;
    Ok(Json(state.peer.node_info()))
}

pub(crate) async fn ledgers(
    AxumState(state): AxumState<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<LedgerOutput>>, ApiError> {
    let key = authorize(&headers, &state, None, false)?;
    Ok(Json(
        state
            .peer
            .library
            .list()
            .iter()
            .filter(|l| {
                let id = l.id.to_hex();
                key.ledgers.as_ref().is_none_or(|ls| ls.contains(&id))
            })
            .map(|l| ledger_output(l))
            .collect(),
    ))
}

#[derive(Deserialize)]
pub struct FoundQuery {
    name: Option<String>,
    /// what its program is called; the ledger's name if it's not given
    program: Option<String>,
}

/// Founds a ledger the server leads, running the program in the body.
pub(crate) async fn found(
    AxumState(state): AxumState<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<FoundQuery>,
    wasm: Bytes,
) -> Result<Json<LedgerOutput>, ApiError> {
    authorize(&headers, &state, None, true)?;
    let name = query.name.unwrap_or_default();
    Ok(Json(
        state.peer.found(name, query.program, wasm.to_vec()).await?,
    ))
}

#[derive(Deserialize)]
pub struct PeerRequest {
    /// a ticket or a node id
    peer: String,
}

/// Connects to a peer and keeps connected to it, now and after restarts.
pub(crate) async fn add_peer(
    AxumState(state): AxumState<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<PeerRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    authorize(&headers, &state, None, true)?;
    let peer = request.peer.trim().to_string();
    state.peer.connect(&peer)?;
    let mut peers = state.saved_peers();
    if !peers.contains(&peer) {
        peers.push(peer);
        std::fs::write(&state.peers_path, peers.join("\n"))
            .map_err(|e| ApiError::internal(format!("saving the peers: {e}")))?;
    }
    Ok(Json(serde_json::json!({})))
}

#[derive(Deserialize)]
pub struct JoinRequest {
    /// the node id of a connected member that has it
    peer: String,
}

/// Joins a ledger a connected peer shares with the server. It's here once the node says so.
pub(crate) async fn join(
    AxumState(state): AxumState<Arc<AppState>>,
    Path(ledger): Path<String>,
    headers: HeaderMap,
    Json(request): Json<JoinRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    authorize(&headers, &state, None, true)?;
    state.peer.join(&ledger, &request.peer)?;
    Ok(Json(serde_json::json!({})))
}

/// Changes a ledger's config, which only works if the server leads it, or takes it over.
pub(crate) async fn configure(
    AxumState(state): AxumState<Arc<AppState>>,
    Path(ledger): Path<String>,
    headers: HeaderMap,
    Json(request): Json<ConfigRequest>,
) -> Result<Json<ConfigResponse>, ApiError> {
    authorize(&headers, &state, Some(&ledger), true)?;
    Ok(Json(state.peer.configure(&ledger, request).await?))
}

#[derive(Deserialize)]
pub struct AddProgramQuery {
    name: String,
}

/// Adds the program in the body to a ledger the server leads: every member runs it from then
/// on, and it builds its own state from the entries.
pub(crate) async fn add_program(
    AxumState(state): AxumState<Arc<AppState>>,
    Path(ledger): Path<String>,
    headers: HeaderMap,
    Query(query): Query<AddProgramQuery>,
    wasm: Bytes,
) -> Result<Json<ProgramResponse>, ApiError> {
    authorize(&headers, &state, Some(&ledger), true)?;
    Ok(Json(
        state
            .peer
            .add_program(&ledger, query.name, wasm.to_vec())
            .await?,
    ))
}

/// Runs another build of one of the ledger's programs (the body), which only works if the
/// server leads it: every member runs it from then on.
pub(crate) async fn update_program(
    AxumState(state): AxumState<Arc<AppState>>,
    Path((ledger, program)): Path<(String, String)>,
    headers: HeaderMap,
    wasm: Bytes,
) -> Result<Json<ProgramResponse>, ApiError> {
    authorize(&headers, &state, Some(&ledger), true)?;
    Ok(Json(
        state
            .peer
            .update_program(&ledger, &program, wasm.to_vec())
            .await?,
    ))
}

/// Takes one of the ledger's programs out, with its state, which only works if the server
/// leads it.
pub(crate) async fn remove_program(
    AxumState(state): AxumState<Arc<AppState>>,
    Path((ledger, program)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    authorize(&headers, &state, Some(&ledger), true)?;
    let version = state.peer.remove_program(&ledger, &program).await?;
    Ok(Json(serde_json::json!({ "version": version })))
}

#[derive(Deserialize)]
pub struct ProgramQuery {
    /// one of the ledger's programs, by id or name; its first one if it's not given
    program: Option<String>,
}

/// Adds an entry through one of the ledger's programs, which must accept it.
pub(crate) async fn entry(
    AxumState(state): AxumState<Arc<AppState>>,
    Path(ledger): Path<String>,
    headers: HeaderMap,
    Query(query): Query<ProgramQuery>,
    Json(payload): Json<EntryRequest>,
) -> Result<Json<EntryResponse>, ApiError> {
    authorize(&headers, &state, Some(&ledger), true)?;
    Ok(Json(
        state
            .peer
            .add_entry(&ledger, query.program.as_deref(), payload)
            .await?,
    ))
}

#[derive(Deserialize)]
pub struct StateQuery {
    path: Option<String>,
    /// one of the ledger's programs, by id or name; its first one if it's not given
    program: Option<String>,
}

pub(crate) async fn state(
    AxumState(state): AxumState<Arc<AppState>>,
    Path(ledger): Path<String>,
    headers: HeaderMap,
    Query(query): Query<StateQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    authorize(&headers, &state, Some(&ledger), false)?;
    let path = query.path.unwrap_or_default();
    Ok(Json(
        state
            .peer
            .state(&ledger, query.program.as_deref(), path)
            .await?,
    ))
}

pub(crate) async fn entries(
    AxumState(state): AxumState<Arc<AppState>>,
    Path(ledger): Path<String>,
    headers: HeaderMap,
    Query(query): Query<EntriesParams>,
) -> Result<Json<Vec<EntryOutput>>, ApiError> {
    authorize(&headers, &state, Some(&ledger), false)?;
    Ok(Json(state.peer.entries(&ledger, query).await?))
}

/// Checks the request's API key reaches `ledger` (every ledger when it's `None` and `write`,
/// any when it's `None` otherwise), and may change things if it's to `write`.
fn authorize(
    headers: &HeaderMap,
    state: &AppState,
    ledger: Option<&str>,
    write: bool,
) -> Result<ApiKey, ApiError> {
    let token = bearer_token(headers)
        .ok_or_else(|| ApiError::unauthorized("missing Authorization header"))?;
    let key = state
        .settings
        .read()
        .api_keys
        .iter()
        .find(|k| rigatonn_serve::same(token.as_bytes(), k.key.as_bytes()))
        .cloned()
        .ok_or_else(|| ApiError::unauthorized("invalid api key"))?;
    if write && !key.write {
        return Err(ApiError::forbidden("this API key can only read"));
    }
    let reaches = match (ledger, &key.ledgers) {
        (_, None) => true,
        (None, Some(_)) => !write,
        (Some(ledger), Some(ledgers)) => ledgers.iter().any(|l| l == ledger),
    };
    if !reaches {
        return Err(ApiError::forbidden("this API key doesn't reach that"));
    }
    Ok(key)
}

fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let header = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let value = header.strip_prefix("Bearer ")?;
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}
