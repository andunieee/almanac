//! The HTTP API. Under `/api`, what the Rigatonn server's API does, on the caller's own
//! ledgers only, with their API key (`Authorization: Bearer <key>`) or signed in; under
//! `/app/api`, what the dashboard does besides: accounts, ledgers from templates and models,
//! sources, views, keys and usage.
//!
//! Everything that makes the user spend is refused once they reach their month's limit (402).

use crate::{
    auth::{Caller, caller},
    billing::month_of,
    db::{Access, ApiKey, View, ViewKind},
    jobs::{self, Job, Target},
    programs::{self, From},
    state::AppState,
    views,
};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, Method},
};
use rigatonn_common::{entry::EntryOutput, form::FormSchema};
use rigatonn_serve::{
    ApiError,
    ledgers::{
        ConfigRequest, ConfigResponse, EntriesParams, EntryRequest, EntryResponse, LedgerOutput,
        ProgramResponse, ledger_output, program_of,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

type S = State<Arc<AppState>>;

fn internal(err: anyhow::Error) -> ApiError {
    ApiError::internal(format!("{err:#}"))
}

// the ledger API, as the Rigatonn server has it

pub async fn node(
    State(state): S,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    caller(&state, &method, &headers)?;
    Ok(Json(state.peer.node_info()))
}

pub async fn ledgers(
    State(state): S,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<Vec<LedgerOutput>>, ApiError> {
    let caller = caller(&state, &method, &headers)?;
    let ids = state.db.ledgers_of(caller.user.id).map_err(internal)?;
    Ok(Json(
        ids.iter()
            .filter(|id| caller.reaches(&state, id, false).is_ok())
            .filter_map(|id| state.peer.ledger(id).ok())
            .map(|l| ledger_output(&l))
            .collect(),
    ))
}

#[derive(Deserialize)]
pub struct FoundQuery {
    name: Option<String>,
    /// what its program is called; the ledger's name if it's not given
    program: Option<String>,
}

/// Founds a ledger running the program in the body.
pub async fn found(
    State(state): S,
    method: Method,
    headers: HeaderMap,
    Query(query): Query<FoundQuery>,
    wasm: Bytes,
) -> Result<Json<LedgerOutput>, ApiError> {
    let caller = caller(&state, &method, &headers)?;
    let name = query.name.unwrap_or_default();
    Ok(Json(
        jobs::found(&state, &caller, name, query.program, wasm.to_vec()).await?,
    ))
}

#[derive(Deserialize)]
pub struct PeerRequest {
    /// a ticket or a node id
    peer: String,
}

/// Connects to a peer, and keeps connected to it.
pub async fn add_peer(
    State(state): S,
    method: Method,
    headers: HeaderMap,
    Json(request): Json<PeerRequest>,
) -> Result<Json<Value>, ApiError> {
    caller(&state, &method, &headers)?.may_add()?;
    let peer = request.peer.trim().to_string();
    state.peer.connect(&peer)?;
    let mut peers: Vec<String> = std::fs::read_to_string(&state.peers_path)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect();
    if !peers.contains(&peer) {
        peers.push(peer);
        std::fs::write(&state.peers_path, peers.join("\n")).map_err(ApiError::internal_anyhow)?;
    }
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
pub struct JoinRequest {
    /// the node id of a connected member that has it
    peer: String,
}

/// Joins a ledger a connected peer shares with the service, for the user: it's theirs from
/// now on, and here once the node fetched it.
pub async fn join(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
    Json(request): Json<JoinRequest>,
) -> Result<Json<Value>, ApiError> {
    let caller = caller(&state, &method, &headers)?;
    caller.may_add()?;
    caller.may_spend(&state)?;
    let id = state.peer.join(&ledger, &request.peer)?;
    jobs::claim(&state, caller.user.id, &id.to_hex())?;
    Ok(Json(json!({})))
}

pub async fn configure(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
    Json(request): Json<ConfigRequest>,
) -> Result<Json<ConfigResponse>, ApiError> {
    let caller = caller(&state, &method, &headers)?;
    caller.reaches(&state, &ledger, true)?;
    caller.may_spend(&state)?;
    Ok(Json(state.peer.configure(&ledger, request).await?))
}

#[derive(Deserialize)]
pub struct AddProgramQuery {
    name: String,
}

pub async fn add_program(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
    Query(query): Query<AddProgramQuery>,
    wasm: Bytes,
) -> Result<Json<ProgramResponse>, ApiError> {
    let caller = caller(&state, &method, &headers)?;
    caller.reaches(&state, &ledger, true)?;
    caller.may_spend(&state)?;
    Ok(Json(
        state
            .peer
            .add_program(&ledger, query.name, wasm.to_vec())
            .await?,
    ))
}

pub async fn update_program(
    State(state): S,
    Path((ledger, program)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
    wasm: Bytes,
) -> Result<Json<ProgramResponse>, ApiError> {
    let caller = caller(&state, &method, &headers)?;
    caller.reaches(&state, &ledger, true)?;
    caller.may_spend(&state)?;
    Ok(Json(
        state
            .peer
            .update_program(&ledger, &program, wasm.to_vec())
            .await?,
    ))
}

pub async fn remove_program(
    State(state): S,
    Path((ledger, program)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let caller = caller(&state, &method, &headers)?;
    caller.reaches(&state, &ledger, true)?;
    let version = state.peer.remove_program(&ledger, &program).await?;
    Ok(Json(json!({ "version": version })))
}

#[derive(Deserialize)]
pub struct ProgramQuery {
    /// one of the ledger's programs, by id or name; its first one if it's not given
    program: Option<String>,
}

pub async fn entry(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
    Query(query): Query<ProgramQuery>,
    Json(request): Json<EntryRequest>,
) -> Result<Json<EntryResponse>, ApiError> {
    let caller = caller(&state, &method, &headers)?;
    caller.reaches(&state, &ledger, true)?;
    caller.may_spend(&state)?;
    Ok(Json(
        state
            .peer
            .add_entry(&ledger, query.program.as_deref(), request)
            .await?,
    ))
}

#[derive(Deserialize)]
pub struct StateQuery {
    path: Option<String>,
    program: Option<String>,
}

pub async fn state(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
    Query(query): Query<StateQuery>,
) -> Result<Json<Value>, ApiError> {
    caller(&state, &method, &headers)?.reaches(&state, &ledger, false)?;
    let path = query.path.unwrap_or_default();
    Ok(Json(
        state
            .peer
            .state(&ledger, query.program.as_deref(), path)
            .await?,
    ))
}

pub async fn entries(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
    Query(query): Query<EntriesParams>,
) -> Result<Json<Vec<EntryOutput>>, ApiError> {
    caller(&state, &method, &headers)?.reaches(&state, &ledger, false)?;
    Ok(Json(state.peer.entries(&ledger, query).await?))
}

/// What entries a program takes, if it says.
pub async fn form(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
    Query(query): Query<ProgramQuery>,
) -> Result<Json<Option<FormSchema>>, ApiError> {
    caller(&state, &method, &headers)?.reaches(&state, &ledger, false)?;
    let program = program_of(
        &state.peer.ledger(&ledger)?.config(),
        query.program.as_deref(),
    )?;
    let schema = state
        .peer
        .with_env(&ledger, move |env| {
            let Some(mut session) = env
                .form_session(&program)
                .map_err(rigatonn_serve::ledgers::run_error)?
            else {
                return Ok(None);
            };
            Ok(session.form_schema().ok())
        })
        .await?;
    Ok(Json(schema))
}

/// Takes a ledger out, with everything it holds, and its views.
pub async fn remove_ledger(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let caller = caller(&state, &method, &headers)?;
    caller.signed_in()?;
    caller.reaches(&state, &ledger, true)?;
    let id = state.peer.ledger(&ledger)?.id;
    let library = state.peer.library.clone();
    tokio::task::spawn_blocking(move || library.remove(&id))
        .await
        .map_err(ApiError::internal_anyhow)?
        .map_err(internal)?;
    state.db.remove_ledger(&ledger).map_err(internal)?;
    state.peer.changed();
    views::keep_used(&state);
    Ok(Json(json!({})))
}

// the dashboard's

/// What the service is, for its pages: no one needs to be signed in.
pub async fn info(State(state): S) -> Json<Value> {
    Json(json!({
        "name": state.peer.name,
        "node": state.peer.node.node_id.to_string(),
        "public_url": state.config.public_url(),
        "prices": state.config.prices,
        "templates": programs::templates(),
        "models": state.config.provider().is_some(),
        "open_signup": state.config.open_signup,
        "google": state.config.google_client_id.is_some(),
    }))
}

/// The caller, signed in to the dashboard.
fn dashboard(state: &AppState, method: &Method, headers: &HeaderMap) -> Result<Caller, ApiError> {
    let caller = caller(state, method, headers)?;
    caller.signed_in()?;
    Ok(caller)
}

pub async fn template_source(Path(id): Path<String>) -> Result<String, ApiError> {
    programs::template(&id)
        .map(|t| t.source.to_string())
        .ok_or_else(|| ApiError::not_found("no such template"))
}

#[derive(Deserialize)]
pub struct NewLedger {
    name: String,
    from: From,
    /// what its program is called; where it came from says, if it's not given
    #[serde(default)]
    program: Option<String>,
}

/// Founds a ledger running a template, a copy of one of the user's programs, or source.
pub async fn new_ledger(
    State(state): S,
    method: Method,
    headers: HeaderMap,
    Json(request): Json<NewLedger>,
) -> Result<Json<LedgerOutput>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    caller.may_spend(&state)?;
    let made = programs::make(&state, &caller, request.from).await?;
    let program = request
        .program
        .filter(|p| !p.trim().is_empty())
        .or(made.name);
    let ledger = jobs::found(&state, &caller, request.name, program, made.wasm.clone()).await?;
    if let Some(source) = &made.source {
        programs::keep_source(&state, &caller, &made.wasm, source)?;
    }
    Ok(Json(ledger))
}

#[derive(Serialize)]
pub struct LedgerDetail {
    #[serde(flatten)]
    ledger: LedgerOutput,
    programs_detail: Vec<ProgramDetail>,
    /// this month, by metric
    usage: BTreeMap<String, i64>,
    /// how to reach it from outside
    api: String,
}

#[derive(Serialize)]
pub struct ProgramDetail {
    id: String,
    /// whether its source is known, to change it
    source: bool,
    /// the entry it halted at, and why
    halted: Option<(String, String)>,
}

pub async fn ledger_detail(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<LedgerDetail>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    caller.reaches(&state, &ledger, false)?;
    let found = state.peer.ledger(&ledger)?;
    let output = ledger_output(&found);
    let config = found.config();
    let mut programs_detail = Vec::new();
    for program in &config.programs {
        let halted = found
            .env()
            .halted(&program.id)
            .ok()
            .flatten()
            .map(|(entry, why)| (entry.to_string(), why));
        programs_detail.push(ProgramDetail {
            id: program.id.to_hex(),
            source: state
                .db
                .source(caller.user.id, &program.module.to_hex())
                .map_err(internal)?
                .is_some(),
            halted,
        });
    }
    let month = month_of(rigatonn::now_secs());
    let usage = state
        .db
        .usage_by_ledger(caller.user.id, &month)
        .map_err(internal)?
        .remove(&ledger)
        .unwrap_or_default()
        .into_iter()
        .map(|(m, n)| (m.name().to_string(), n))
        .collect();
    Ok(Json(LedgerDetail {
        ledger: output,
        programs_detail,
        usage,
        api: format!("{}/api/{ledger}", state.config.public_url()),
    }))
}

pub async fn program_source(
    State(state): S,
    Path((ledger, program)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
) -> Result<String, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    programs::source_of(&state, &caller, &From::Program { ledger, program })
}

#[derive(Deserialize)]
pub struct ProgramChange {
    from: From,
    /// for a new program: what it's called
    #[serde(default)]
    name: Option<String>,
}

/// Runs another build of one of a ledger's programs, from a template, another program or
/// source.
pub async fn change_program(
    State(state): S,
    Path((ledger, program)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
    Json(request): Json<ProgramChange>,
) -> Result<Json<ProgramResponse>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    caller.reaches(&state, &ledger, true)?;
    caller.may_spend(&state)?;
    let made = programs::make(&state, &caller, request.from).await?;
    Ok(Json(
        state
            .peer
            .update_program(&ledger, &program, made.wasm)
            .await?,
    ))
}

/// Adds a program to a ledger, from a template, another program or source.
pub async fn new_program(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
    Json(request): Json<ProgramChange>,
) -> Result<Json<ProgramResponse>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    caller.reaches(&state, &ledger, true)?;
    caller.may_spend(&state)?;
    let made = programs::make(&state, &caller, request.from).await?;
    let name = request
        .name
        .filter(|n| !n.trim().is_empty())
        .or(made.name)
        .unwrap_or_else(|| "program".into());
    Ok(Json(
        state.peer.add_program(&ledger, name, made.wasm).await?,
    ))
}

#[derive(Deserialize)]
pub struct CompileRequest {
    source: String,
}

/// Compiles source, to see whether it does.
pub async fn compile(
    State(state): S,
    method: Method,
    headers: HeaderMap,
    Json(request): Json<CompileRequest>,
) -> Result<Json<Value>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    let wasm = programs::compiled(&state, &caller, &request.source).await?;
    Ok(Json(json!({
        "module": rigatonn::ModuleHash::of(&wasm).to_hex(),
        "size": wasm.len(),
    })))
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum JobRequest {
    /// a model writes a program for `target`, changing `from` if it's given
    Program {
        ask: String,
        #[serde(default)]
        from: Option<From>,
        target: Target,
    },
    /// a model writes a view of `ledger`, at `/v/<view>`
    View {
        ask: String,
        ledger: String,
        #[serde(default)]
        program: Option<String>,
        view: String,
    },
}

pub async fn start_job(
    State(state): S,
    method: Method,
    headers: HeaderMap,
    Json(request): Json<JobRequest>,
) -> Result<Json<Value>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    let id = match request {
        JobRequest::Program { ask, from, target } => {
            jobs::start_program(&state, &caller, ask, from, target)?
        }
        JobRequest::View {
            ask,
            ledger,
            program,
            view,
        } => jobs::start_view(&state, &caller, ask, ledger, program, view)?,
    };
    Ok(Json(json!({ "id": id })))
}

pub async fn job(
    State(state): S,
    Path(id): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<Job>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    state
        .jobs
        .get(caller.user.id, &id)
        .map(Json)
        .ok_or_else(|| ApiError::not_found("no such job"))
}

// views

pub async fn list_views(
    State(state): S,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<Vec<View>>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    Ok(Json(state.db.views_of(caller.user.id).map_err(internal)?))
}

#[derive(Deserialize)]
pub struct ViewRequest {
    id: String,
    ledger: String,
    #[serde(default)]
    program: Option<String>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    params: Option<BTreeMap<String, String>>,
    access: Access,
    #[serde(default = "enabled")]
    enabled: bool,
}

fn enabled() -> bool {
    true
}

/// Makes a query view, or changes any of the user's views: its ledger, title, settings and
/// who may open it. A view's link is made when it's first open to anyone with it.
pub async fn put_view(
    State(state): S,
    method: Method,
    headers: HeaderMap,
    Json(request): Json<ViewRequest>,
) -> Result<Json<View>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    caller.reaches(&state, &request.ledger, false)?;
    let existing = state.db.view(&request.id).map_err(internal)?;
    let mut view = match existing {
        Some(view) if view.user == caller.user.id => view,
        Some(_) => return Err(ApiError::bad_request("that address is taken")),
        None if views::valid_id(&request.id) => View {
            id: request.id.clone(),
            user: caller.user.id,
            ledger: request.ledger.clone(),
            program: None,
            kind: ViewKind::Query,
            title: String::new(),
            params: BTreeMap::new(),
            access: Access::Private,
            link: None,
            enabled: true,
            created: rigatonn::now_secs(),
        },
        None => {
            return Err(ApiError::bad_request(
                "a view's address is 2 to 40 lowercase letters, digits and dashes",
            ));
        }
    };
    view.ledger = request.ledger;
    view.program = request.program.filter(|p| !p.is_empty());
    view.title = request.title;
    if let Some(params) = request.params {
        view.params = params;
    }
    view.access = request.access;
    view.enabled = request.enabled;
    if view.access == Access::Link && view.link.is_none() {
        view.link = Some(rigatonn_serve::random_hex(16));
    }
    state.db.put_view(&view).map_err(internal)?;
    Ok(Json(view))
}

/// Gives a view a new link: the old one doesn't open it anymore.
pub async fn new_link(
    State(state): S,
    Path(id): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<View>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    let mut view = state
        .db
        .view(&id)
        .map_err(internal)?
        .filter(|v| v.user == caller.user.id)
        .ok_or_else(|| ApiError::not_found("no such view"))?;
    view.link = Some(rigatonn_serve::random_hex(16));
    state.db.put_view(&view).map_err(internal)?;
    Ok(Json(view))
}

pub async fn remove_view(
    State(state): S,
    Path(id): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    if !state
        .db
        .remove_view(caller.user.id, &id)
        .map_err(internal)?
    {
        return Err(ApiError::not_found("no such view"));
    }
    views::keep_used(&state);
    Ok(Json(json!({})))
}

// API keys

pub async fn list_keys(
    State(state): S,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<Vec<ApiKey>>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    Ok(Json(state.db.api_keys(caller.user.id).map_err(internal)?))
}

#[derive(Deserialize)]
pub struct KeyRequest {
    name: String,
    /// the ledgers it reaches; all the user's if it's not given
    #[serde(default)]
    ledgers: Option<Vec<String>>,
    #[serde(default)]
    write: bool,
}

/// Makes an API key. The key is only ever said here.
pub async fn new_key(
    State(state): S,
    method: Method,
    headers: HeaderMap,
    Json(request): Json<KeyRequest>,
) -> Result<Json<Value>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    if let Some(ledgers) = &request.ledgers {
        for ledger in ledgers {
            caller.reaches(&state, ledger, false)?;
        }
    }
    let key = format!("rs_{}", rigatonn_serve::random_hex(24));
    let made = state
        .db
        .add_api_key(
            caller.user.id,
            request.name.trim(),
            &key,
            request.ledgers.as_deref(),
            request.write,
        )
        .map_err(internal)?;
    Ok(Json(json!({ "key": key, "made": made })))
}

pub async fn remove_key(
    State(state): S,
    Path(id): Path<i64>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    if !state
        .db
        .remove_api_key(caller.user.id, id)
        .map_err(internal)?
    {
        return Err(ApiError::not_found("no such key"));
    }
    Ok(Json(json!({})))
}

// usage

#[derive(Deserialize)]
pub struct UsageQuery {
    /// `YYYY-MM`; this month if it's not given
    month: Option<String>,
}

/// A month's invoice, its usage by ledger, the months there's usage in, and the user's limit.
pub async fn usage(
    State(state): S,
    method: Method,
    headers: HeaderMap,
    Query(query): Query<UsageQuery>,
) -> Result<Json<Value>, ApiError> {
    let caller = caller(&state, &method, &headers)?;
    let user = caller.user.id;
    let month = query
        .month
        .unwrap_or_else(|| month_of(rigatonn::now_secs()));
    let usage = state.db.usage(user, &month).map_err(internal)?;
    let invoice = state.config.prices.invoice(&month, &usage);
    let by_ledger: BTreeMap<String, Value> = state
        .db
        .usage_by_ledger(user, &month)
        .map_err(internal)?
        .into_iter()
        .map(|(ledger, usage)| {
            let total = state.config.prices.invoice(&month, &usage).total;
            let name = state
                .peer
                .ledger(&ledger)
                .map(|l| l.name())
                .unwrap_or_default();
            (ledger, json!({ "name": name, "total": total }))
        })
        .collect();
    Ok(Json(json!({
        "invoice": invoice,
        "by_ledger": by_ledger,
        "months": state.db.months(user).map_err(internal)?,
        "limit": caller.user.limit,
        "prices": state.config.prices,
    })))
}

#[derive(Deserialize)]
pub struct LimitRequest {
    /// in US dollars a month
    limit: f64,
}

pub async fn set_limit(
    State(state): S,
    method: Method,
    headers: HeaderMap,
    Json(request): Json<LimitRequest>,
) -> Result<Json<Value>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    if !request.limit.is_finite() || request.limit < 0.0 {
        return Err(ApiError::bad_request("a limit is a number of dollars"));
    }
    state
        .db
        .set_limit(caller.user.id, request.limit)
        .map_err(internal)?;
    Ok(Json(json!({ "limit": request.limit })))
}
