//! The HTTP API, for what has no UI to go through: every request carries one of the API keys
//! the dashboard makes as `Authorization: Bearer <key>`, which reaches every ledger or one, and
//! may only read or write too. It acts as the server's peer does: entries made through it are the
//! server's, signed with its key. Ledgers are founded and set up from the admin app, not here.

use crate::settings::{self, ApiKey};
use axum::{
    Json,
    extract::{Path, Query, State as AxumState},
    http::{HeaderMap, header::AUTHORIZATION},
};
use rigatonn_common::entry::EntryOutput;
use rigatonn_serve::{
    ApiError,
    ledgers::{EntriesParams, EntryRequest, EntryResponse, LedgerOutput, Peer, ledger_output},
};
use serde::Deserialize;
use std::{path::PathBuf, sync::Arc};

pub(crate) struct AppState {
    pub(crate) data_dir: PathBuf,
    pub(crate) settings: Arc<settings::Store>,
    pub(crate) reports: Arc<rigatonn_serve::reports::Reports>,
    /// where the dashboard answers over HTTP, on the same host
    pub(crate) admin_port: u16,
    /// the ledgers it holds, and its node
    pub(crate) peer: Peer,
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
pub struct JoinRequest {
    invite: String,
}

/// Becomes a member of the ledger an invite is to, and joins it. It's here once the node says
/// so.
pub(crate) async fn join(
    AxumState(state): AxumState<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<JoinRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    authorize(&headers, &state, None, true)?;
    let ledger = state.peer.join(&request.invite)?;
    Ok(Json(serde_json::json!({ "ledger": ledger.to_hex() })))
}

/// An invite to a ledger the server leads, used once.
pub(crate) async fn invite(
    AxumState(state): AxumState<Arc<AppState>>,
    Path(ledger): Path<String>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    authorize(&headers, &state, Some(&ledger), true)?;
    let invite = state.peer.invite(&ledger)?;
    Ok(Json(serde_json::json!({ "invite": invite })))
}

/// Adds an entry, which the ledger's state module must accept.
pub(crate) async fn entry(
    AxumState(state): AxumState<Arc<AppState>>,
    Path(ledger): Path<String>,
    headers: HeaderMap,
    Json(payload): Json<EntryRequest>,
) -> Result<Json<EntryResponse>, ApiError> {
    authorize(&headers, &state, Some(&ledger), true)?;
    Ok(Json(state.peer.add_entry(&ledger, payload).await?))
}

#[derive(Deserialize)]
pub struct StateQuery {
    path: Option<String>,
}

pub(crate) async fn state(
    AxumState(state): AxumState<Arc<AppState>>,
    Path(ledger): Path<String>,
    headers: HeaderMap,
    Query(query): Query<StateQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    authorize(&headers, &state, Some(&ledger), false)?;
    let path = query.path.unwrap_or_default();
    Ok(Json(state.peer.state(&ledger, path).await?))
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
