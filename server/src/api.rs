//! The HTTP API, for what has no UI to go through: every request carries the server's API key
//! (`<data dir>/api.key`) as `Authorization: Bearer <key>`. It acts as the server's peer does:
//! entries made through it are the server's, signed with its key, and only the ledgers it leads
//! can have their configs changed.

use crate::errors::ApiError;
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State as AxumState},
    http::{HeaderMap, header::AUTHORIZATION},
};
use rand::{RngCore, rngs::OsRng};
use ribolita::{
    ApplyReport, LedgerId, MdbxStore, Member, Query as EntriesQuery, Rule, RunEnvironment, RunError,
};
use ribolita_common::{
    entry::{EntryId, EntryOutput, entry_to_json, from_hex, to_hex},
    rmp_json,
};
use ribolita_node::{Ledger, Library, net};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path as FsPath, PathBuf},
    sync::Arc,
};

type Env = RunEnvironment<MdbxStore>;

pub(crate) struct AppState {
    pub(crate) data_dir: PathBuf,
    pub(crate) api_key: String,
    /// what the server goes by among peers
    pub(crate) name: String,
    pub(crate) library: Arc<Library<MdbxStore>>,
    pub(crate) node: net::Handle,
    /// the peers to keep connected to, one ticket or node id per line
    pub(crate) peers_path: PathBuf,
}

impl AppState {
    /// Pushes a ledger's changes to its members.
    fn sync(&self, ledger: LedgerId) {
        let ledger = Some(ledger);
        self.node.cmd_tx.send(net::Cmd::Sync { ledger }).ok();
    }

    pub(crate) fn saved_peers(&self) -> Vec<String> {
        std::fs::read_to_string(&self.peers_path)
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect()
    }

    fn ledger(&self, id: &str) -> Result<Arc<Ledger<MdbxStore>>, ApiError> {
        let id: LedgerId = id
            .parse()
            .map_err(|_| ApiError::not_found("ledger not found"))?;
        self.library
            .get(&id)
            .ok_or_else(|| ApiError::not_found("ledger not found"))
    }
}

/// The server's API key, made up the first time.
pub(crate) fn load_or_create_api_key(data_dir: &FsPath) -> anyhow::Result<String> {
    let path = data_dir.join("api.key");
    if let Ok(key) = std::fs::read_to_string(&path)
        && !key.trim().is_empty()
    {
        return Ok(key.trim().to_string());
    }
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    let key = to_hex(&bytes);
    std::fs::write(&path, &key)?;
    println!("made an API key, in {}", path.display());
    Ok(key)
}

/// Runs blocking work (wasm, database access) on a ledger's environment off the async runtime.
async fn with_env<T: Send + 'static>(
    state: Arc<AppState>,
    ledger: String,
    f: impl FnOnce(&mut Env) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(move || {
        let ledger = state.ledger(&ledger)?;
        let mut env = ledger.env();
        f(&mut env)
    })
    .await
    .map_err(ApiError::internal_anyhow)?
}

/// Failures caused by the program, the rule or the request are the client's problem, not the
/// server's.
fn run_error(err: RunError) -> ApiError {
    match err {
        RunError::Rejected(_) | RunError::Wasm(_) | RunError::BadWasm(_) => {
            ApiError::bad_request(err.to_string())
        }
        RunError::NotFound(_) => ApiError::not_found(err.to_string()),
        _ => ApiError::internal(err.to_string()),
    }
}

fn library_error(err: anyhow::Error) -> ApiError {
    match err.downcast::<RunError>() {
        Ok(err) => run_error(err),
        Err(err) => ApiError::bad_request(format!("{err:#}")),
    }
}

#[derive(Serialize)]
pub struct LedgerOutput {
    id: String,
    name: String,
    version: u64,
    /// the hash of the module it runs
    program: String,
    /// the leader's key
    leader: String,
    /// whether the server leads it
    leads: bool,
    members: Vec<MemberOutput>,
    rule: String,
}

#[derive(Serialize, Deserialize)]
pub struct MemberOutput {
    key: String,
    name: String,
}

fn ledger_output(ledger: &Ledger<MdbxStore>) -> LedgerOutput {
    let name = ledger.name();
    let env = ledger.env();
    let config = env.config();
    LedgerOutput {
        id: ledger.id.to_hex(),
        name,
        version: config.version,
        program: config.program.to_hex(),
        leader: to_hex(&config.leader),
        leads: env.leads(),
        members: config
            .members
            .iter()
            .map(|m| MemberOutput {
                key: to_hex(&m.key),
                name: m.name.clone(),
            })
            .collect(),
        rule: config.rule.clone(),
    }
}

/// The server's node id, and a ticket peers can dial it with.
pub(crate) async fn node(
    AxumState(state): AxumState<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    authorize(&headers, &state)?;
    Ok(Json(serde_json::json!({
        "id": state.node.node_id.to_string(),
        "name": state.name,
        "ticket": state.node.ticket(),
    })))
}

pub(crate) async fn ledgers(
    AxumState(state): AxumState<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<LedgerOutput>>, ApiError> {
    authorize(&headers, &state)?;
    Ok(Json(
        state
            .library
            .list()
            .iter()
            .map(|l| ledger_output(l))
            .collect(),
    ))
}

#[derive(Deserialize)]
pub struct FoundQuery {
    name: Option<String>,
}

/// Founds a ledger the server leads, running the program in the body.
pub(crate) async fn found(
    AxumState(state): AxumState<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<FoundQuery>,
    wasm: Bytes,
) -> Result<Json<LedgerOutput>, ApiError> {
    authorize(&headers, &state)?;
    let library = state.library.clone();
    let name = query.name.unwrap_or_default();
    let me = state.name.clone();
    let ledger = tokio::task::spawn_blocking(move || library.found(&name, &me, wasm.to_vec()))
        .await
        .map_err(ApiError::internal_anyhow)?
        .map_err(library_error)?;
    state.node.cmd_tx.send(net::Cmd::LedgersChanged).ok();
    Ok(Json(ledger_output(&ledger)))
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
    authorize(&headers, &state)?;
    let peer = request.peer.trim().to_string();
    net::parse_addr(&peer).map_err(|e| ApiError::bad_request(e.to_string()))?;
    let mut peers = state.saved_peers();
    if !peers.contains(&peer) {
        peers.push(peer.clone());
        std::fs::write(&state.peers_path, peers.join("\n"))
            .map_err(|e| ApiError::internal(format!("saving the peers: {e}")))?;
    }
    state.node.cmd_tx.send(net::Cmd::Connect { peer }).ok();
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
    authorize(&headers, &state)?;
    let ledger: LedgerId = ledger
        .parse()
        .map_err(|_| ApiError::bad_request("not a ledger id"))?;
    let peer = request
        .peer
        .trim()
        .parse()
        .map_err(|_| ApiError::bad_request("not a node id"))?;
    state
        .node
        .cmd_tx
        .send(net::Cmd::Fetch { peer, ledger })
        .ok();
    Ok(Json(serde_json::json!({})))
}

/// Changes to a ledger's config; what's left out stays as it is.
#[derive(Deserialize)]
pub struct ConfigRequest {
    name: Option<String>,
    rule: Option<String>,
    members: Option<Vec<MemberOutput>>,
    /// a member's key, which leads it from then on
    leader: Option<String>,
}

#[derive(Serialize)]
pub struct ConfigResponse {
    version: u64,
    /// entries that aren't in effect under the new config
    rejected: Vec<RejectedEntry>,
}

fn key(hex: &str) -> Result<[u8; 32], ApiError> {
    from_hex(hex.trim())
        .and_then(|k| k.try_into().ok())
        .ok_or_else(|| ApiError::bad_request(format!("not a key: {hex}")))
}

/// Changes a ledger's config, which only works if the server leads it.
pub(crate) async fn configure(
    AxumState(state): AxumState<Arc<AppState>>,
    Path(ledger): Path<String>,
    headers: HeaderMap,
    Json(request): Json<ConfigRequest>,
) -> Result<Json<ConfigResponse>, ApiError> {
    authorize(&headers, &state)?;
    if let Some(rule) = &request.rule {
        Rule::check(rule).map_err(|e| ApiError::bad_request(format!("the rule: {e}")))?;
    }
    let members = request
        .members
        .map(|members| {
            members
                .into_iter()
                .map(|m| {
                    Ok(Member {
                        key: key(&m.key)?,
                        name: m.name,
                    })
                })
                .collect::<Result<Vec<_>, ApiError>>()
        })
        .transpose()?;
    let leader = request.leader.as_deref().map(key).transpose()?;
    let id = state.ledger(&ledger)?.id;
    let library = state.library.clone();
    let report = tokio::task::spawn_blocking(move || {
        library.reconfigure(
            &id,
            |c| {
                if let Some(name) = request.name {
                    c.name = name;
                }
                if let Some(rule) = request.rule {
                    c.rule = rule;
                }
                if let Some(members) = members {
                    c.members = members;
                }
                if let Some(leader) = leader {
                    // the leader steps down to a member
                    c.leader = leader;
                }
                // the leader is always a member
                if !c.members.iter().any(|m| m.key == c.leader) {
                    c.members.push(Member {
                        key: c.leader,
                        name: String::new(),
                    });
                }
            },
            None,
        )
    })
    .await
    .map_err(ApiError::internal_anyhow)?
    .map_err(library_error)?;
    state.node.cmd_tx.send(net::Cmd::LedgersChanged).ok();
    let version = state.ledger(&ledger)?.env().config().version;
    Ok(Json(ConfigResponse {
        version,
        rejected: rejected(report),
    }))
}

/// Runs the ledger with the program in the body, which only works if the server leads it:
/// every member runs it from then on.
pub(crate) async fn update_program(
    AxumState(state): AxumState<Arc<AppState>>,
    Path(ledger): Path<String>,
    headers: HeaderMap,
    wasm: Bytes,
) -> Result<Json<ConfigResponse>, ApiError> {
    authorize(&headers, &state)?;
    let id = state.ledger(&ledger)?.id;
    let library = state.library.clone();
    let report =
        tokio::task::spawn_blocking(move || library.reconfigure(&id, |_| {}, Some(wasm.to_vec())))
            .await
            .map_err(ApiError::internal_anyhow)?
            .map_err(library_error)?;
    state.node.cmd_tx.send(net::Cmd::LedgersChanged).ok();
    let version = state.ledger(&ledger)?.env().config().version;
    Ok(Json(ConfigResponse {
        version,
        rejected: rejected(report),
    }))
}

#[derive(Deserialize)]
pub struct EntryRequest {
    /// when the event happened, in seconds since the unix epoch; defaults to now
    when: Option<u64>,
    kind: String,
    #[serde(default)]
    data: BTreeMap<String, serde_json::Value>,
}

#[derive(Serialize)]
pub struct EntryResponse {
    id: String,
    /// existing entries the program rejects after this one was inserted before them
    rejected: Vec<RejectedEntry>,
}

#[derive(Serialize)]
pub struct RejectedEntry {
    id: String,
    error: String,
}

fn rejected(report: ApplyReport) -> Vec<RejectedEntry> {
    report
        .failed
        .into_iter()
        .map(|(id, error)| RejectedEntry {
            id: id.to_string(),
            error,
        })
        .collect()
}

pub(crate) async fn entry(
    AxumState(state): AxumState<Arc<AppState>>,
    Path(ledger): Path<String>,
    headers: HeaderMap,
    Json(payload): Json<EntryRequest>,
) -> Result<Json<EntryResponse>, ApiError> {
    authorize(&headers, &state)?;
    let id = state.ledger(&ledger)?.id;
    let values = payload
        .data
        .into_iter()
        .map(|(k, v)| (k, rmp_json::json_value_to_rmp_value(&v)))
        .collect();
    let (entry, report) = with_env(state.clone(), ledger, move |env| {
        env.add_with_report(payload.kind, values, payload.when)
            .map_err(run_error)
    })
    .await?;
    state.sync(id);
    Ok(Json(EntryResponse {
        id: entry.id.to_string(),
        rejected: rejected(report),
    }))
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
    authorize(&headers, &state)?;
    let path = query.path.unwrap_or_default();
    let json_value = with_env(state, ledger, move |env| {
        env.state_json(&path).map_err(ApiError::internal_anyhow)
    })
    .await?;
    Ok(Json(json_value))
}

#[derive(Deserialize)]
pub struct EntriesQueryParams {
    /// comma-separated entry ids
    id: Option<String>,
    /// seconds since the unix epoch
    since: Option<u64>,
    last: Option<usize>,
}

pub(crate) async fn entries(
    AxumState(state): AxumState<Arc<AppState>>,
    Path(ledger): Path<String>,
    headers: HeaderMap,
    Query(query): Query<EntriesQueryParams>,
) -> Result<Json<Vec<EntryOutput>>, ApiError> {
    authorize(&headers, &state)?;
    let query = if let Some(ids) = query.id {
        let ids = ids
            .split(',')
            .map(|id| id.trim().parse::<EntryId>())
            .collect::<Result<_, _>>()
            .map_err(|e| ApiError::bad_request(e.to_string()))?;
        EntriesQuery::ByIds(ids)
    } else {
        EntriesQuery::ByTime {
            since: query.since,
            until: None,
            limit: query.last,
        }
    };
    let entries = with_env(state, ledger, move |env| {
        env.entries(query).map_err(run_error)
    })
    .await?;
    Ok(Json(entries.into_iter().map(entry_to_json).collect()))
}

fn authorize(headers: &HeaderMap, state: &AppState) -> Result<(), ApiError> {
    let token = bearer_token(headers)
        .ok_or_else(|| ApiError::unauthorized("missing Authorization header"))?;
    if !constant_time_eq(token.as_bytes(), state.api_key.as_bytes()) {
        return Err(ApiError::unauthorized("invalid api key"));
    }
    Ok(())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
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
