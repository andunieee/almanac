//! The HTTP API, for what has no UI to go through: every request carries one of the API keys
//! the dashboard makes as `Authorization: Bearer <key>`, which reaches every ledger or one, and
//! may only read or write too. It acts as the server's peer does:
//! entries made through it are the server's, signed with its key, and only the ledgers it leads
//! can have their configs changed.

use crate::{
    errors::ApiError,
    settings::{self, ApiKey},
};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State as AxumState},
    http::{HeaderMap, header::AUTHORIZATION},
};
use rigatonn::{
    ApplyReport, Config, LedgerId, MdbxStore, Member, Modules, ProgramId, Query as EntriesQuery,
    Rule, RunEnvironment, RunError,
};
use rigatonn_common::{
    entry::{EntryId, EntryOutput, entry_to_json, from_hex, to_hex},
    rmp_json,
};
use rigatonn_node::{Ledger, Library, net};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

type Env = RunEnvironment<MdbxStore>;

pub(crate) struct AppState {
    pub(crate) data_dir: PathBuf,
    pub(crate) settings: Arc<settings::Store>,
    pub(crate) views: crate::views::Views,
    /// the conversations of the `ask` views
    pub(crate) asks: crate::ask::Asks,
    /// talks to the providers of models
    pub(crate) llm: Arc<crate::ai::llm::Client>,
    /// where the dashboard answers over HTTP, on the same host
    pub(crate) admin_port: u16,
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
        RunError::Rejected(_)
        | RunError::Wasm(_)
        | RunError::BadWasm(_)
        | RunError::EndsBeforeItStarts { .. }
        | RunError::Halted { .. } => ApiError::bad_request(err.to_string()),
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
    /// what it runs over its entries, each building its own state
    programs: Vec<ProgramOutput>,
    /// the leader's key
    leader: String,
    /// whether the server leads it
    leads: bool,
    /// the member the leader offers to lead, if it offers it to one
    offered_to: Option<String>,
    members: Vec<MemberOutput>,
    rule: String,
}

#[derive(Serialize)]
pub struct ProgramOutput {
    id: String,
    name: String,
    /// the hash of the module it runs
    module: String,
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
        programs: config
            .programs
            .iter()
            .map(|p| ProgramOutput {
                id: p.id.to_hex(),
                name: p.name.clone(),
                module: p.module.to_hex(),
            })
            .collect(),
        leader: to_hex(&config.leader),
        leads: env.leads(),
        offered_to: config.offered_to.map(|k| to_hex(&k)),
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
    authorize(&headers, &state, None, false)?;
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
    let key = authorize(&headers, &state, None, false)?;
    Ok(Json(
        state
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

/// One of a ledger's programs, by its id or its name; its first one if none is given.
fn program_of(config: &Config, program: Option<&str>) -> Result<ProgramId, ApiError> {
    let found = match program {
        None => config.programs.first(),
        Some(program) => config
            .programs
            .iter()
            .find(|p| p.id.to_hex() == program || p.name == program),
    };
    found
        .map(|p| p.id)
        .ok_or_else(|| ApiError::not_found("the ledger has no such program"))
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
    let library = state.library.clone();
    let name = query.name.unwrap_or_default();
    let program = query
        .program
        .filter(|p| !p.trim().is_empty())
        .unwrap_or_else(|| match name.trim() {
            "" => "Program".into(),
            name => name.into(),
        });
    let me = state.name.clone();
    let programs = vec![(program, wasm.to_vec())];
    let ledger = tokio::task::spawn_blocking(move || library.found(&name, &me, programs))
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
    authorize(&headers, &state, None, true)?;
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
    authorize(&headers, &state, None, true)?;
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
    /// a member's key, offered to lead it: it leads once it takes over; empty takes the offer
    /// back
    leader: Option<String>,
    /// take over the ledger, which its leader offers this server to lead, before the rest
    #[serde(default)]
    take_over: bool,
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

/// Changes a ledger's config, which only works if the server leads it, or takes it over.
pub(crate) async fn configure(
    AxumState(state): AxumState<Arc<AppState>>,
    Path(ledger): Path<String>,
    headers: HeaderMap,
    Json(request): Json<ConfigRequest>,
) -> Result<Json<ConfigResponse>, ApiError> {
    authorize(&headers, &state, Some(&ledger), true)?;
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
    let offer = match request.leader.as_deref().map(str::trim) {
        None => None,
        Some("") => Some(None),
        Some(hex) => Some(Some(key(hex)?)),
    };
    let id = state.ledger(&ledger)?.id;
    let library = state.library.clone();
    let report = tokio::task::spawn_blocking(move || {
        if request.take_over {
            library.take_over(&id)?;
        }
        let changes = request.name.is_some()
            || request.rule.is_some()
            || members.is_some()
            || offer.is_some();
        if !changes {
            return Ok(ApplyReport::default());
        }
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
                if let Some(offer) = offer {
                    c.offered_to = offer;
                }
                // whoever it's offered to is a member, as the leader always is
                for key in [Some(c.leader), c.offered_to].into_iter().flatten() {
                    if !c.members.iter().any(|m| m.key == key) {
                        c.members.push(Member {
                            key,
                            name: String::new(),
                        });
                    }
                }
            },
            Modules::new(),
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

#[derive(Deserialize)]
pub struct AddProgramQuery {
    name: String,
}

#[derive(Serialize)]
pub struct ProgramResponse {
    /// the program's id
    id: String,
    /// the version of the config that runs it
    version: u64,
    /// entries it rejects
    rejected: Vec<RejectedEntry>,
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
    let id = state.ledger(&ledger)?.id;
    let library = state.library.clone();
    let (program, report) =
        tokio::task::spawn_blocking(move || library.add_program(&id, &query.name, wasm.to_vec()))
            .await
            .map_err(ApiError::internal_anyhow)?
            .map_err(library_error)?;
    state.node.cmd_tx.send(net::Cmd::LedgersChanged).ok();
    Ok(Json(ProgramResponse {
        id: program.to_hex(),
        version: state.ledger(&ledger)?.env().config().version,
        rejected: rejected_by(report, &program),
    }))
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
    let found = state.ledger(&ledger)?;
    let (id, program) = (found.id, program_of(&found.config(), Some(&program))?);
    let library = state.library.clone();
    let report =
        tokio::task::spawn_blocking(move || library.update_program(&id, &program, wasm.to_vec()))
            .await
            .map_err(ApiError::internal_anyhow)?
            .map_err(library_error)?;
    state.node.cmd_tx.send(net::Cmd::LedgersChanged).ok();
    Ok(Json(ProgramResponse {
        id: program.to_hex(),
        version: state.ledger(&ledger)?.env().config().version,
        rejected: rejected_by(report, &program),
    }))
}

/// Takes one of the ledger's programs out, with its state, which only works if the server
/// leads it.
pub(crate) async fn remove_program(
    AxumState(state): AxumState<Arc<AppState>>,
    Path((ledger, program)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    authorize(&headers, &state, Some(&ledger), true)?;
    let found = state.ledger(&ledger)?;
    let (id, program) = (found.id, program_of(&found.config(), Some(&program))?);
    let library = state.library.clone();
    tokio::task::spawn_blocking(move || library.remove_program(&id, &program))
        .await
        .map_err(ApiError::internal_anyhow)?
        .map_err(library_error)?;
    state.node.cmd_tx.send(net::Cmd::LedgersChanged).ok();
    let version = state.ledger(&ledger)?.env().config().version;
    Ok(Json(serde_json::json!({ "version": version })))
}

#[derive(Deserialize)]
pub struct EntryRequest {
    /// when the event happened, in seconds since the unix epoch; defaults to now
    when: Option<u64>,
    /// when it happened by, if it isn't known to the second: sometime from `when` until this
    until: Option<u64>,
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

/// The entries `program` rejects, of those in `report`.
fn rejected_by(report: ApplyReport, program: &ProgramId) -> Vec<RejectedEntry> {
    let mut rejected = Vec::new();
    for (by, id) in &report.rejected {
        if by == program
            && let Some((_, error)) = report.failed.iter().find(|(failed, _)| failed == id)
        {
            rejected.push(RejectedEntry {
                id: id.to_string(),
                error: error.clone(),
            });
        }
    }
    rejected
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
    let found = state.ledger(&ledger)?;
    let (id, program) = (
        found.id,
        program_of(&found.config(), query.program.as_deref())?,
    );
    let values = payload
        .data
        .into_iter()
        .map(|(k, v)| (k, rmp_json::json_value_to_rmp_value(&v)))
        .collect();
    let (entry, report) = with_env(state.clone(), ledger, move |env| {
        env.add_with_report(&program, payload.kind, values, payload.when, payload.until)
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
    let program = program_of(&state.ledger(&ledger)?.config(), query.program.as_deref())?;
    let json_value = with_env(state, ledger, move |env| {
        env.state_json(&program, &path)
            .map_err(ApiError::internal_anyhow)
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
    authorize(&headers, &state, Some(&ledger), false)?;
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
        .find(|k| constant_time_eq(token.as_bytes(), k.key.as_bytes()))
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
