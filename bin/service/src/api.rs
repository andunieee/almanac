//! The HTTP API. Under `/api`, what the Almanac server's API does, on the caller's own
//! ledgers only, with their API key (`Authorization: Bearer <key>`) or signed in; under
//! `/app/api`, what the dashboard does besides: accounts, ledgers from templates and models,
//! sources, views, keys and usage.
//!
//! Everything that makes the user spend is refused once they reach their month's limit (402).

use crate::{
    auth::{Caller, caller},
    billing::month_of,
    db::{Access, ApiKey, UserId, View, ViewKind},
    modules::{self, From},
    programs::{self, ProgramsView},
    state::AppState,
    views,
};
use almanac::Role;
use almanac_common::{
    entry::EntryOutput,
    schema::{EntrySchema, LabelRequest, StateLabelRequest, SuggestRequest, Suggestion},
};
use almanac_serve::{
    ApiError,
    ledgers::{
        ConfigRequest, ConfigResponse, EntriesParams, EntryRequest, EntryResponse, LedgerOutput,
        ModuleResponse, ledger_output,
    },
    write::setup::Setup,
};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, Method, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

type S = State<Arc<AppState>>;

fn internal(err: anyhow::Error) -> ApiError {
    ApiError::internal(format!("{err:#}"))
}

// the ledger API, as the Almanac server has it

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
}

/// Founds a ledger running the state module in the body.
pub async fn found(
    State(state): S,
    method: Method,
    headers: HeaderMap,
    Query(query): Query<FoundQuery>,
    wasm: Bytes,
) -> Result<Json<LedgerOutput>, ApiError> {
    let caller = caller(&state, &method, &headers)?;
    let name = query.name.unwrap_or_default();
    Ok(Json(found_for(&state, &caller, name, wasm.to_vec()).await?))
}

#[derive(Deserialize)]
pub struct JoinRequest {
    invite: String,
}

/// Becomes a member of the ledger an invite is to, and joins it, for the user: it's theirs from
/// now on, and here once the node fetched it.
pub async fn join(
    State(state): S,
    method: Method,
    headers: HeaderMap,
    Json(request): Json<JoinRequest>,
) -> Result<Json<Value>, ApiError> {
    let caller = caller(&state, &method, &headers)?;
    caller.may_add()?;
    caller.may_spend(&state)?;
    let invite: almanac_node::Invite = request
        .invite
        .parse()
        .map_err(|e: anyhow::Error| ApiError::bad_request(e.to_string()))?;
    claim(&state, caller.user.id, &invite.ledger.to_hex())?;
    let id = state.peer.join(&request.invite)?;
    Ok(Json(json!({ "ledger": id.to_hex() })))
}

/// An invite to a ledger the service leads, used once.
pub async fn invite(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let caller = caller(&state, &method, &headers)?;
    caller.reaches(&state, &ledger, true)?;
    Ok(Json(json!({ "invite": state.peer.invite(&ledger)? })))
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

/// Runs another build of the ledger's state module, the body.
pub async fn update_state(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
    wasm: Bytes,
) -> Result<Json<ModuleResponse>, ApiError> {
    let caller = caller(&state, &method, &headers)?;
    caller.reaches(&state, &ledger, true)?;
    caller.may_spend(&state)?;
    Ok(Json(state.peer.update_state(&ledger, wasm.to_vec()).await?))
}

pub async fn entry(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
    Json(request): Json<EntryRequest>,
) -> Result<Json<EntryResponse>, ApiError> {
    let caller = caller(&state, &method, &headers)?;
    caller.reaches(&state, &ledger, true)?;
    caller.may_spend(&state)?;
    Ok(Json(state.peer.add_entry(&ledger, request).await?))
}

#[derive(Deserialize)]
pub struct StateQuery {
    path: Option<String>,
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
    Ok(Json(state.peer.state(&ledger, path).await?))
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

/// What entries the ledger's state module takes, if it says.
pub async fn form(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<Option<EntrySchema>>, ApiError> {
    caller(&state, &method, &headers)?.reaches(&state, &ledger, false)?;
    let schema = state
        .peer
        .with_env(&ledger, move |env| {
            let Some(mut session) = env
                .schema_session()
                .map_err(almanac_serve::ledgers::run_error)?
            else {
                return Ok(None);
            };
            Ok(session.schema().ok())
        })
        .await?;
    Ok(Json(schema))
}

/// What the ledger's schema suggests for a value of an entry being made: nothing if it has none.
pub async fn suggest(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
    Json(request): Json<SuggestRequest>,
) -> Result<Json<Vec<Suggestion>>, ApiError> {
    caller(&state, &method, &headers)?.reaches(&state, &ledger, false)?;
    let suggestions = state
        .peer
        .with_env(&ledger, move |env| {
            let session = env
                .schema_session()
                .map_err(almanac_serve::ledgers::run_error)?;
            Ok(session
                .and_then(|mut session| session.suggest(&request).ok())
                .unwrap_or_default())
        })
        .await?;
    Ok(Json(suggestions))
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct LabelsRequest {
    entries: Vec<LabelRequest>,
    state: Vec<StateLabelRequest>,
}

/// What the ledger's schema calls references, in entries and in the state, each, all asked at
/// once: none for those it doesn't name, or if it has no schema.
#[derive(Serialize)]
pub struct LabelsResponse {
    entries: Vec<Option<String>>,
    state: Vec<Option<String>>,
}

pub async fn labels(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
    Json(request): Json<LabelsRequest>,
) -> Result<Json<LabelsResponse>, ApiError> {
    caller(&state, &method, &headers)?.reaches(&state, &ledger, false)?;
    let none = |n: usize| vec![None; n];
    let (entries, paths) = (request.entries.len(), request.state.len());
    let labels = state
        .peer
        .with_env(&ledger, move |env| {
            let session = env
                .schema_session()
                .map_err(almanac_serve::ledgers::run_error)?;
            let Some(mut session) = session else {
                return Ok(None);
            };
            // what it can't name stays unnamed
            let entries = (session.labels(&request.entries)).unwrap_or_else(|_| none(entries));
            let state = (session.state_labels(&request.state)).unwrap_or_else(|_| none(paths));
            Ok(Some(LabelsResponse { entries, state }))
        })
        .await?;
    Ok(Json(labels.unwrap_or_else(|| LabelsResponse {
        entries: none(entries),
        state: none(paths),
    })))
}

/// The ledger as the files of its directory (see `almanac_write::project`), packed in a
/// `.tar.gz`: to edit and push with the CLI, here or to a ledger of its own elsewhere.
pub async fn export(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    dashboard(&state, &method, &headers)?.reaches(&state, &ledger, false)?;
    let found = state.peer.ledger(&ledger)?;
    let (files, _) = almanac_serve::write::project::export(&found);
    let name: String = (found.name().to_lowercase().chars())
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let name = match name.trim_matches('-') {
        "" => "ledger".to_string(),
        name => name.to_string(),
    };
    let packed = tar_gz(&name, &files).map_err(internal)?;
    let disposition = format!("attachment; filename=\"{name}.tar.gz\"");
    Ok((
        [
            (header::CONTENT_TYPE, "application/gzip".to_string()),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        packed,
    )
        .into_response())
}

/// `files` in a directory called `dir`, as a `.tar.gz`.
fn tar_gz(dir: &str, files: &BTreeMap<String, Vec<u8>>) -> anyhow::Result<Vec<u8>> {
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut tar = tar::Builder::new(gz);
    for (name, contents) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(almanac::now_secs());
        tar.append_data(&mut header, format!("{dir}/{name}"), contents.as_slice())?;
    }
    Ok(tar.into_inner()?.finish()?)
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
    state.programs.forget(&ledger);
    state.peer.changed();
    views::keep_used(&state);
    Ok(Json(json!({})))
}

/// Founds a ledger for the user, running `wasm`.
async fn found_for(
    state: &AppState,
    caller: &Caller,
    name: String,
    wasm: Vec<u8>,
) -> Result<LedgerOutput, ApiError> {
    caller.may_add()?;
    caller.may_spend(state)?;
    let ledger = state.peer.found(name, wasm).await?;
    claim(state, caller.user.id, &ledger.id)?;
    Ok(ledger)
}

/// Makes `ledger` the user's.
fn claim(state: &AppState, user: UserId, ledger: &str) -> Result<(), ApiError> {
    if !state
        .db
        .claim_ledger(user, ledger)
        .map_err(ApiError::internal_anyhow)?
    {
        return Err(ApiError::forbidden("that ledger is someone else's"));
    }
    Ok(())
}

// the dashboard's

/// What the service is, for its pages: no one needs to be signed in.
pub async fn info(State(state): S) -> Json<Value> {
    Json(json!({
        "name": state.peer.name,
        "node": state.peer.node.node_id.to_string(),
        "public_url": state.config.public_url(),
        "prices": state.config.prices,
        "templates": modules::templates(),
        "models": state.config.provider().is_some(),
        "open_signup": state.config.open_signup,
        "google": state.config.google_client_id.is_some(),
        "apk": state.config.apk.is_some().then_some(crate::web::APK),
    }))
}

/// The caller, signed in to the dashboard.
pub fn dashboard(
    state: &AppState,
    method: &Method,
    headers: &HeaderMap,
) -> Result<Caller, ApiError> {
    let caller = caller(state, method, headers)?;
    caller.signed_in()?;
    Ok(caller)
}

pub async fn template_source(Path(id): Path<String>) -> Result<String, ApiError> {
    modules::template(&id)
        .map(|t| t.source.to_string())
        .ok_or_else(|| ApiError::not_found("no such template"))
}

#[derive(Deserialize)]
pub struct NewLedger {
    name: String,
    from: NewFrom,
}

/// What a ledger is made from: a state module, or a setup, with all of its programs.
#[derive(Deserialize)]
#[serde(untagged)]
pub enum NewFrom {
    Setup { setup: Setup },
    State(From),
}

/// Founds a ledger running a template, a copy of the state module of one of the user's ledgers,
/// or source.
pub async fn new_ledger(
    State(state): S,
    method: Method,
    headers: HeaderMap,
    Json(request): Json<NewLedger>,
) -> Result<Json<LedgerOutput>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    caller.may_spend(&state)?;
    let from = match request.from {
        NewFrom::Setup { setup } => {
            return found_from(&state, &caller, request.name, setup).await.map(Json);
        }
        NewFrom::State(from) => from,
    };
    let made = modules::make(&state, &caller, from).await?;
    let mut ledger = found_for(&state, &caller, request.name, made.wasm.clone()).await?;
    if let Some(source) = &made.source {
        modules::keep_source(&state, &caller, &made.wasm, source)?;
    }
    if let Some(forms) = made.forms {
        state
            .peer
            .set_module(&ledger.id, Role::Schema, Some(forms))
            .await?;
        ledger = ledger_output(&*state.peer.ledger(&ledger.id)?);
    }
    Ok(Json(ledger))
}

/// Founds a ledger for the user from a setup, compiling the programs that weren't before.
async fn found_from(
    state: &AppState,
    caller: &Caller,
    name: String,
    setup: Setup,
) -> Result<LedgerOutput, ApiError> {
    caller.may_add()?;
    setup.check().map_err(ApiError::bad_request)?;
    let mut built = BTreeMap::new();
    for (file, source) in &setup.files {
        built.insert(file.clone(), modules::compiled(state, caller, source).await?);
    }
    let (library, me) = (state.peer.library.clone(), state.peer.name.clone());
    let ledger = tokio::task::spawn_blocking(move || setup.found(&library, &me, &name, built))
        .await
        .map_err(ApiError::internal_anyhow)?
        .map_err(ApiError::bad_request)?;
    state.peer.changed();
    let ledger = ledger_output(&ledger);
    claim(state, caller.user.id, &ledger.id)?;
    Ok(ledger)
}

#[derive(Serialize)]
pub struct LedgerDetail {
    #[serde(flatten)]
    ledger: LedgerOutput,
    /// the entry its state module halted at, and why
    halted: Option<(String, String)>,
    /// this month, by metric
    usage: BTreeMap<String, i64>,
    /// how to reach it from outside
    api: String,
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
    let halted = found
        .env()
        .halted()
        .ok()
        .flatten()
        .map(|(entry, why)| (entry.to_string(), why));
    let month = month_of(almanac::now_secs());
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
        halted,
        usage,
        api: format!("{}/api/{ledger}", state.config.public_url()),
    }))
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
    let wasm = modules::compiled(&state, &caller, &request.source).await?;
    Ok(Json(json!({
        "module": almanac::ModuleHash::of(&wasm).to_hex(),
        "size": wasm.len(),
    })))
}

// programs

pub async fn programs_view(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<ProgramsView>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    Ok(Json(programs::view(&state, &caller, &ledger)?))
}

#[derive(Deserialize)]
pub struct FileText {
    /// what it has; its program's template for a new file if it's not given
    #[serde(default)]
    text: Option<String>,
}

pub async fn write_file(
    State(state): S,
    Path((ledger, file)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
    Json(request): Json<FileText>,
) -> Result<Json<Value>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    programs::write(&state, &caller, &ledger, &file, request.text)?;
    Ok(Json(json!({})))
}

pub async fn delete_file(
    State(state): S,
    Path((ledger, file)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    programs::delete(&state, &caller, &ledger, &file)?;
    Ok(Json(json!({})))
}

pub async fn discard(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    programs::discard(&state, &caller, &ledger)?;
    Ok(Json(json!({})))
}

pub async fn publish(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    let done = programs::publish(&state, &caller, &ledger).await?;
    Ok(Json(json!({ "done": done })))
}

#[derive(Deserialize)]
pub struct Said {
    said: String,
}

pub async fn ask(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
    Json(request): Json<Said>,
) -> Result<Json<Value>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    programs::ask(&state, &caller, &ledger, &request.said)?;
    Ok(Json(json!({})))
}

pub async fn stop_chat(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    programs::stop_chat(&state, &caller, &ledger)?;
    Ok(Json(json!({})))
}

pub async fn forget_chat(
    State(state): S,
    Path(ledger): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    programs::forget_chat(&state, &caller, &ledger)?;
    Ok(Json(json!({})))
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
pub struct ReportRequest {
    id: String,
    ledger: String,
    /// for a new view: one of the views its ledger's config names, by its name, rather than a
    /// query view
    #[serde(default)]
    ledger_view: Option<String>,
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

/// Makes a query view, or one of the views a ledger names, or changes any of the user's views:
/// its ledger, title, settings and who may open it. A view's link is made when it's first open
/// to anyone with it.
pub async fn put_view(
    State(state): S,
    method: Method,
    headers: HeaderMap,
    Json(request): Json<ReportRequest>,
) -> Result<Json<View>, ApiError> {
    let caller = dashboard(&state, &method, &headers)?;
    caller.reaches(&state, &request.ledger, false)?;
    let existing = state.db.view(&request.id).map_err(internal)?;
    let kind = match request.ledger_view.filter(|v| !v.is_empty()) {
        Some(name) => {
            if state
                .peer
                .ledger(&request.ledger)?
                .config()
                .report(&name)
                .is_none()
            {
                return Err(ApiError::not_found(format!(
                    "the ledger has no view called {name}"
                )));
            }
            ViewKind::Ledger(name)
        }
        None => ViewKind::Query,
    };
    let mut view = match existing {
        Some(view) if view.user == caller.user.id => view,
        Some(_) => return Err(ApiError::bad_request("that address is taken")),
        None if views::valid_id(&request.id) => View {
            id: request.id.clone(),
            user: caller.user.id,
            ledger: request.ledger.clone(),
            kind,
            title: String::new(),
            params: BTreeMap::new(),
            access: Access::Private,
            link: None,
            enabled: true,
            created: almanac::now_secs(),
        },
        None => {
            return Err(ApiError::bad_request(
                "a view's address is 2 to 40 lowercase letters, digits and dashes",
            ));
        }
    };
    view.ledger = request.ledger;
    view.title = request.title;
    if let Some(params) = request.params {
        view.params = params;
    }
    view.access = request.access;
    view.enabled = request.enabled;
    if view.access == Access::Link && view.link.is_none() {
        view.link = Some(almanac_serve::random_hex(16));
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
    view.link = Some(almanac_serve::random_hex(16));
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
    let key = format!("rs_{}", almanac_serve::random_hex(24));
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
    let month = query.month.unwrap_or_else(|| month_of(almanac::now_secs()));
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
