//! The public side: views, at `/v/<id>`, which the admins choose and set up in the dashboard.
//! Some are built in (they can be turned off, not deleted); the others are wasm modules that
//! answer HTTP requests from what a ledger holds (see `rigatonn::ViewHost`).
//!
//! A view is open to anyone, to anyone with its link (`/v/<id>#<token>`), or to some users
//! only: they sign in with HTTP's basic authentication, and get a cookie that keeps them signed
//! in for as many days as the view says.

use crate::{
    api::AppState,
    assets,
    settings::{self, View, ViewKind},
};
use axum::{
    body::{Body, Bytes},
    extract::{Path, State as AxumState},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use base64::Engine as _;
use hmac::{Hmac, Mac};
use rigatonn::{
    LedgerId, MdbxStore, ProgramId, Query as EntriesQuery, Row, ViewHost, ViewModule, ViewSource,
};
use rigatonn_common::{
    entry::{Entry, entry_to_json},
    view::{EntriesQuery as ViewEntries, ViewRequest},
};
use rigatonn_node::Ledger;
use sha2::Sha256;
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{Arc, Mutex},
};

const COOKIE: &str = "rigatonn_session";
/// The most a view's request body may be.
pub const MAX_BODY: usize = 16 * 1024 * 1024;

/// Runs the wasm views, keeping them compiled.
pub struct Views {
    host: ViewHost,
    dir: PathBuf,
    compiled: Mutex<HashMap<String, ViewModule>>,
}

impl Views {
    pub fn new(data_dir: &std::path::Path) -> anyhow::Result<Self> {
        let dir = data_dir.join("views");
        std::fs::create_dir_all(&dir)?;
        Ok(Views {
            host: ViewHost::new()?,
            dir,
            compiled: Mutex::default(),
        })
    }

    /// Checks `wasm` is a view, and keeps it. Returns its hash, which views name it by.
    pub fn add(&self, wasm: &[u8]) -> Result<String, String> {
        let module = self.host.compile(wasm).map_err(|e| e.to_string())?;
        let hash = rigatonn::ModuleHash::of(wasm).to_hex();
        std::fs::write(self.dir.join(format!("{hash}.wasm")), wasm).map_err(|e| e.to_string())?;
        self.compiled.lock().unwrap().insert(hash.clone(), module);
        Ok(hash)
    }

    /// Keeps the source a module was compiled from, to revise it later.
    pub fn save_source(&self, hash: &str, source: &str) -> Result<(), String> {
        std::fs::write(self.dir.join(format!("{hash}.rs")), source).map_err(|e| e.to_string())
    }

    /// The source of a module, if it was compiled here.
    pub fn source(&self, hash: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.join(format!("{hash}.rs"))).ok()
    }

    /// Answers `request` with `wasm`, a view that isn't kept, reading `ledger`.
    pub fn try_run(
        &self,
        wasm: &[u8],
        ledger: Arc<Ledger<MdbxStore>>,
        program: Option<ProgramId>,
        request: &ViewRequest,
    ) -> Result<rigatonn_common::view::ViewResponse, String> {
        let module = self.host.compile(wasm).map_err(|e| e.to_string())?;
        self.host
            .run(&module, LedgerSource { ledger, program }, request)
            .map_err(|e| e.to_string())
    }

    /// Deletes the modules no view runs anymore, and their sources.
    pub fn keep(&self, views: &[View]) {
        let used: Vec<String> = views
            .iter()
            .filter_map(|v| match &v.kind {
                ViewKind::Wasm(hash) => Some(format!("{hash}.wasm")),
                ViewKind::Builtin(_) => None,
            })
            .collect();
        let Ok(files) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for file in files.flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            let module = name.replace(".rs", ".wasm");
            if (name.ends_with(".wasm") || name.ends_with(".rs")) && !used.contains(&module) {
                let _ = std::fs::remove_file(file.path());
                self.compiled
                    .lock()
                    .unwrap()
                    .remove(module.trim_end_matches(".wasm"));
            }
        }
    }

    /// The size of a module, in bytes.
    pub fn size(&self, hash: &str) -> u64 {
        std::fs::metadata(self.dir.join(format!("{hash}.wasm")))
            .map(|m| m.len())
            .unwrap_or(0)
    }

    fn module(&self, hash: &str) -> Result<ViewModule, String> {
        if let Some(module) = self.compiled.lock().unwrap().get(hash) {
            return Ok(module.clone());
        }
        let wasm = std::fs::read(self.dir.join(format!("{hash}.wasm")))
            .map_err(|e| format!("its module is missing: {e}"))?;
        let module = self.host.compile(&wasm).map_err(|e| e.to_string())?;
        self.compiled
            .lock()
            .unwrap()
            .insert(hash.to_string(), module.clone());
        Ok(module)
    }
}

/// What a view reads: a ledger, and the state of one of its programs.
struct LedgerSource {
    ledger: Arc<Ledger<MdbxStore>>,
    program: Option<ProgramId>,
}

impl ViewSource for LedgerSource {
    fn state(&self, prefix: &[u8]) -> anyhow::Result<Vec<Row>> {
        match &self.program {
            Some(program) => self.ledger.env().state_rows(program, prefix),
            None => Ok(Vec::new()),
        }
    }

    fn entries(&self, query: &ViewEntries) -> anyhow::Result<Vec<Entry>> {
        entries(&self.ledger, query)
    }
}

/// The live entries `query` matches, without signatures.
pub(crate) fn entries(
    ledger: &Ledger<MdbxStore>,
    query: &ViewEntries,
) -> anyhow::Result<Vec<Entry>> {
    let mut entries: Vec<Entry> = ledger
        .env()
        .entries(EntriesQuery::ByTime {
            since: query.since,
            until: query.until,
            limit: None,
        })?
        .into_iter()
        .filter(|e| query.kinds.is_empty() || query.kinds.contains(&e.kind))
        .map(|mut e| {
            e.signature = None;
            e
        })
        .collect();
    if let Some(limit) = query.limit {
        if query.since.is_some() {
            entries.truncate(limit);
        } else {
            entries.drain(..entries.len().saturating_sub(limit));
        }
    }
    Ok(entries)
}

/// `/v/<id>`, without a path under it.
pub(crate) async fn root(
    state: AxumState<Arc<AppState>>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    serve(state, id, String::new(), method, uri, headers, body).await
}

/// `/v/<id>/<path>`
pub(crate) async fn under(
    state: AxumState<Arc<AppState>>,
    Path((id, path)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    serve(state, id, path, method, uri, headers, body).await
}

async fn serve(
    AxumState(state): AxumState<Arc<AppState>>,
    id: String,
    path: String,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(view) = state
        .settings
        .read()
        .views
        .iter()
        .find(|v| v.id == id && v.enabled)
        .cloned()
    else {
        return (StatusCode::NOT_FOUND, "No such view").into_response();
    };
    let (user, cookie) = match signed_in(&state, &view, &headers) {
        Ok(signed) => signed,
        Err(response) => return response,
    };
    let base = format!("/v/{}", view.id);
    let mut response = match view.kind.clone() {
        ViewKind::Builtin(builtin) => match builtin.as_str() {
            "query" | "ask" => {
                let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
                match parts.as_slice() {
                    ["api", "ask", rest @ ..] if builtin == "ask" => {
                        crate::ask::serve(&state, &view, &user, rest, &method, &body).await
                    }
                    _ => query_view(&state, &view, &base, &path, uri.query()).await,
                }
            }
            _ => (StatusCode::NOT_FOUND, "No such view").into_response(),
        },
        ViewKind::Wasm(hash) => {
            let request = ViewRequest {
                method: method.to_string(),
                path: format!("/{path}"),
                query: uri
                    .query()
                    .map(|q| {
                        url_decode_pairs(q)
                            .into_iter()
                            .collect::<Vec<(String, String)>>()
                    })
                    .unwrap_or_default(),
                headers: headers
                    .iter()
                    .filter(|(name, _)| {
                        !matches!(
                            name.as_str(),
                            "authorization" | "cookie" | "proxy-authorization"
                        )
                    })
                    .filter_map(|(name, value)| {
                        Some((name.to_string(), value.to_str().ok()?.to_string()))
                    })
                    .collect(),
                body: body.to_vec(),
                params: view.params.clone(),
                user: user.clone(),
                base: base.clone(),
            };
            wasm_view(state.clone(), view, hash, request).await
        }
    };
    if let Some(cookie) = cookie
        && let Ok(value) = HeaderValue::from_str(&cookie)
    {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

/// Who's asking, for views only some users may open, and the cookie to keep them signed in
/// when they just did. A response asking them to sign in otherwise.
fn signed_in(
    state: &AppState,
    view: &View,
    headers: &HeaderMap,
) -> Result<(Option<String>, Option<String>), Response> {
    if let Some(link) = &view.link {
        return with_link(view, link, headers);
    }
    let Some(allowed) = &view.users else {
        return Ok((None, None));
    };
    let secret = state.settings.read().secret.clone();
    // a cookie of a user who may still open the view
    if let Some(user) = cookie_user(headers, &secret)
        && allowed.contains(&user)
        && state.settings.read().users.iter().any(|u| u.name == user)
    {
        return Ok((Some(user), None));
    }
    if let Some((name, password)) = basic_auth(headers) {
        let hash = state
            .settings
            .read()
            .users
            .iter()
            .find(|u| u.name == name)
            .map(|u| u.password.clone());
        if allowed.contains(&name)
            && hash.is_some_and(|hash| settings::verify_password(&hash, &password))
        {
            let days = view.session_days.max(1);
            let until = rigatonn::now_secs() + u64::from(days) * 86_400;
            let cookie = format!(
                "{COOKIE}={}; Path=/; Max-Age={}; HttpOnly; SameSite=Lax",
                sign_cookie(&name, until, &secret),
                u64::from(days) * 86_400
            );
            return Ok((Some(name), Some(cookie)));
        }
    }
    let realm = view.title().replace('"', "");
    Err((
        StatusCode::UNAUTHORIZED,
        [(
            header::WWW_AUTHENTICATE,
            format!("Basic realm=\"{realm}\", charset=\"UTF-8\""),
        )],
        "Sign in to see this view",
    )
        .into_response())
}

/// For a view open to anyone with its link: whether they came with it. Browsers don't send
/// what's after the `#`, so a page without the cookie gets one that keeps the link's token in
/// it (for the view's path only) and reloads.
fn with_link(
    view: &View,
    link: &str,
    headers: &HeaderMap,
) -> Result<(Option<String>, Option<String>), Response> {
    let name = link_cookie(&view.id);
    if cookie(headers, &name).is_some_and(|token| same(token, link)) {
        return Ok((None, None));
    }
    let page = LINK_PAGE
        .replace("{title}", &escape_html(view.title()))
        .replace("{cookie}", &name)
        .replace("{id}", &view.id)
        .replace(
            "{age}",
            &(u64::from(view.session_days.max(1)) * 86_400).to_string(),
        );
    Err((
        StatusCode::UNAUTHORIZED,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        page,
    )
        .into_response())
}

/// What a view's link keeps its token in: views' ids are made of what cookies' names may have.
fn link_cookie(view: &str) -> String {
    format!("rigatonn_link_{view}")
}

const LINK_PAGE: &str = r#"<!doctype html>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title}</title>
<p id="why">This view opens with its link.</p>
<script>
  const token = location.hash.slice(1);
  const cookie = "{cookie}=" + token;
  if (/^[0-9a-f]{1,128}$/.test(token) && !document.cookie.split("; ").includes(cookie)) {
    document.cookie = cookie + "; Path=/v/{id}; Max-Age={age}; SameSite=Lax";
    location.reload();
  } else if (token) {
    document.getElementById("why").textContent =
      "This link doesn't open this view anymore: ask for a new one.";
  }
</script>
"#;

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Whether `a` and `b` are the same, taking as long whatever they share.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0, |acc, (a, b)| acc | (a ^ b))
            == 0
}

/// The value of the cookie called `name`.
fn cookie<'h>(headers: &'h HeaderMap, name: &str) -> Option<&'h str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix(name)?.strip_prefix('='))
}

type HmacSha256 = Hmac<Sha256>;

fn mac(payload: &str, secret: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("any key length works");
    mac.update(payload.as_bytes());
    rigatonn_common::entry::to_hex(&mac.finalize().into_bytes())
}

/// `<user in base64>.<until>.<signature>`
fn sign_cookie(user: &str, until: u64, secret: &str) -> String {
    let user = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(user);
    let payload = format!("{user}.{until}");
    format!("{payload}.{}", mac(&payload, secret))
}

fn cookie_user(headers: &HeaderMap, secret: &str) -> Option<String> {
    let (payload, signature) = cookie(headers, COOKIE)?.rsplit_once('.')?;
    if !same(&mac(payload, secret), signature) {
        return None;
    }
    let (user, until) = payload.split_once('.')?;
    if until.parse::<u64>().ok()? < rigatonn::now_secs() {
        return None;
    }
    let user = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(user)
        .ok()?;
    String::from_utf8(user).ok()
}

fn basic_auth(headers: &HeaderMap) -> Option<(String, String)> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let encoded = value.strip_prefix("Basic ")?;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .ok()?;
    let decoded = String::from_utf8(decoded).ok()?;
    let (name, password) = decoded.split_once(':')?;
    Some((name.to_string(), password.to_string()))
}

/// The pairs of a query string, decoded.
fn url_decode_pairs(query: &str) -> Vec<(String, String)> {
    url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}

pub(crate) fn ledger_of(state: &AppState, id: &str) -> Option<Arc<Ledger<MdbxStore>>> {
    state.library.get(&id.parse::<LedgerId>().ok()?)
}

/// The program `view` reads: its own if it names one the ledger has, the ledger's first
/// otherwise.
pub(crate) fn program_of(ledger: &Ledger<MdbxStore>, program: Option<&str>) -> Option<ProgramId> {
    let config = ledger.config();
    program
        .and_then(|p| config.programs.iter().find(|c| c.id.to_hex() == p))
        .or(config.programs.first())
        .map(|p| p.id)
}

async fn wasm_view(
    state: Arc<AppState>,
    view: View,
    hash: String,
    request: ViewRequest,
) -> Response {
    let run = tokio::task::spawn_blocking(move || {
        let module = state.views.module(&hash)?;
        let ledger = match &view.ledger {
            Some(id) => ledger_of(&state, id).ok_or("its ledger isn't here")?,
            None => return Err("it isn't set up with a ledger".to_string()),
        };
        let program = program_of(&ledger, view.program.as_deref());
        state
            .views
            .host
            .run(&module, LedgerSource { ledger, program }, &request)
            .map_err(|e| e.to_string())
    })
    .await;
    match run {
        Ok(Ok(response)) => {
            let mut builder = Response::builder()
                .status(StatusCode::from_u16(response.status).unwrap_or(StatusCode::OK));
            for (name, value) in &response.headers {
                // what views can't set: who's signed in is the server's business
                if name.eq_ignore_ascii_case("set-cookie") {
                    continue;
                }
                builder = builder.header(name.as_str(), value.as_str());
            }
            builder
                .body(Body::from(response.body))
                .unwrap_or_else(|e| failed(&e.to_string()))
        }
        Ok(Err(err)) => failed(&err),
        Err(err) => failed(&err.to_string()),
    }
}

fn failed(err: &str) -> Response {
    eprintln!("view failed: {err}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("This view failed: {err}"),
    )
        .into_response()
}

// The built-in query view: a page (a leptos app, built into `web/query`) and the JSON it reads

async fn query_view(
    state: &Arc<AppState>,
    view: &View,
    base: &str,
    path: &str,
    query: Option<&str>,
) -> Response {
    let allowed = |id: &str| view.ledger.as_deref().is_none_or(|l| l == id);
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let params: BTreeMap<String, String> = query
        .map(url_decode_pairs)
        .unwrap_or_default()
        .into_iter()
        .collect();
    match parts.as_slice() {
        ["api", "ledgers"] => {
            let ledgers: Vec<_> = state
                .library
                .list()
                .iter()
                .filter(|l| allowed(&l.id.to_hex()))
                .map(|l| {
                    let config = l.config();
                    serde_json::json!({
                        "id": l.id.to_hex(),
                        "name": config.name,
                        "programs": config.programs.iter().map(|p| serde_json::json!({
                            "id": p.id.to_hex(),
                            "name": p.name,
                        })).collect::<Vec<_>>(),
                    })
                })
                .collect();
            axum::Json(serde_json::json!({
                "title": view.title(),
                "kind": view.builtin().unwrap_or("query"),
                "ledgers": ledgers,
            }))
            .into_response()
        }
        ["api", ledger, what @ ("state" | "entries")] if allowed(ledger) => {
            let Some(ledger) = ledger_of(state, ledger) else {
                return (StatusCode::NOT_FOUND, "No such ledger").into_response();
            };
            let what = what.to_string();
            let result =
                tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
                    if what == "state" {
                        let program =
                            program_of(&ledger, params.get("program").map(String::as_str))
                                .ok_or("the ledger has no programs")?;
                        ledger
                            .env()
                            .state_json(&program, params.get("path").map_or("", |p| p.as_str()))
                            .map_err(|e| e.to_string())
                    } else {
                        let number = |name: &str| params.get(name).and_then(|v| v.parse().ok());
                        let query = ViewEntries {
                            since: number("since"),
                            until: number("until"),
                            limit: Some(number("limit").unwrap_or(100).min(1000) as usize),
                            kinds: params
                                .get("kind")
                                .map(|k| {
                                    k.split(',')
                                        .map(str::trim)
                                        .filter(|k| !k.is_empty())
                                        .map(String::from)
                                        .collect()
                                })
                                .unwrap_or_default(),
                        };
                        let entries = entries(&ledger, &query).map_err(|e| e.to_string())?;
                        Ok(serde_json::to_value(
                            entries.into_iter().map(entry_to_json).collect::<Vec<_>>(),
                        )
                        .unwrap_or_default())
                    }
                })
                .await;
            match result {
                Ok(Ok(json)) => axum::Json(json).into_response(),
                Ok(Err(err)) => (StatusCode::BAD_REQUEST, err).into_response(),
                Err(err) => failed(&err.to_string()),
            }
        }
        ["api", ..] => (StatusCode::NOT_FOUND, "Not found").into_response(),
        _ => assets::serve("query", path, base),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies_are_signed_and_expire() {
        let cookie = sign_cookie("ana", rigatonn::now_secs() + 60, "secret");
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            format!("other=1; {COOKIE}={cookie}").parse().unwrap(),
        );
        assert_eq!(cookie_user(&headers, "secret").as_deref(), Some("ana"));
        assert_eq!(cookie_user(&headers, "another secret"), None);
        let stale = sign_cookie("ana", rigatonn::now_secs() - 1, "secret");
        headers.insert(header::COOKIE, format!("{COOKIE}={stale}").parse().unwrap());
        assert_eq!(cookie_user(&headers, "secret"), None);
    }

    #[tokio::test]
    async fn links_open_views_once_their_token_is_kept() {
        let view: View = serde_json::from_value(serde_json::json!({
            "id": "sales",
            "kind": { "wasm": "00" },
            "link": "c0ffee",
        }))
        .unwrap();
        let with = |cookie: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::COOKIE, cookie.parse().unwrap());
            with_link(&view, "c0ffee", &headers)
        };
        // the page that keeps the token from the link, for this view
        let Err(page) = with("other=1") else {
            panic!("opened without the link");
        };
        assert_eq!(page.status(), StatusCode::UNAUTHORIZED);
        let page = axum::body::to_bytes(page.into_body(), 1 << 20).await;
        let page = String::from_utf8(page.unwrap().to_vec()).unwrap();
        assert!(page.contains("\"rigatonn_link_sales=\" + token"));
        assert!(page.contains("Path=/v/sales; Max-Age=604800"));

        assert!(with("other=1; rigatonn_link_sales=c0ffee").is_ok());
        assert!(with("rigatonn_link_sales=c0ffef").is_err());
        assert!(with("rigatonn_link_sales2=c0ffee").is_err());
        assert!(with("rigatonn_link_salesrigatonn=c0ffee").is_err());
    }
}
