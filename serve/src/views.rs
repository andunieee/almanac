//! Views: wasm modules that answer HTTP requests from what a ledger holds (see
//! `rigatonn::ViewHost`), served at an address of a server's choosing, and the built-in query
//! view's JSON. Who may open a view is the server's business; the helpers below are what it
//! needs to tell: signed cookies, HTTP's basic authentication, and links that carry a token
//! after their `#`.

use base64::Engine as _;
use hmac::{Hmac, Mac};
use rigatonn::{
    LedgerId, MdbxStore, ProgramId, Query as EntriesQuery, Row, ViewHost, ViewModule, ViewSource,
};
use rigatonn_common::{
    entry::{Entry, entry_to_json},
    view::{EntriesQuery as ViewEntries, ViewRequest, ViewResponse},
};
use rigatonn_node::{Ledger, Library};
use sha2::Sha256;
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};

/// The most a view's request body may be.
pub const MAX_BODY: usize = 16 * 1024 * 1024;

/// Runs the wasm views, keeping their modules in a directory, by hash, and compiled.
pub struct Views {
    host: ViewHost,
    dir: PathBuf,
    compiled: Mutex<HashMap<String, ViewModule>>,
}

impl Views {
    /// Views whose modules are in `dir`.
    pub fn new(dir: &Path) -> anyhow::Result<Self> {
        std::fs::create_dir_all(dir)?;
        Ok(Views {
            host: ViewHost::new()?,
            dir: dir.to_path_buf(),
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
    ) -> Result<ViewResponse, String> {
        let module = self.host.compile(wasm).map_err(|e| e.to_string())?;
        self.host
            .run(&module, LedgerSource { ledger, program }, request)
            .map_err(|e| e.to_string())
    }

    /// Answers `request` with the view whose module is `hash`, reading `ledger`. Blocks while
    /// it runs. Says too how much fuel it burned, answering or not.
    pub fn run(
        &self,
        hash: &str,
        ledger: Arc<Ledger<MdbxStore>>,
        program: Option<ProgramId>,
        request: &ViewRequest,
    ) -> (Result<ViewResponse, String>, u64) {
        let module = match self.module(hash) {
            Ok(module) => module,
            Err(err) => return (Err(err), 0),
        };
        let (response, spent) =
            self.host
                .run_metered(&module, LedgerSource { ledger, program }, request);
        (response.map_err(|e| e.to_string()), spent)
    }

    /// Deletes the modules not in `used` (their hashes), and their sources.
    pub fn keep<'a>(&self, used: impl IntoIterator<Item = &'a str>) {
        let used: Vec<String> = used.into_iter().map(|h| format!("{h}.wasm")).collect();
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
pub fn entries(ledger: &Ledger<MdbxStore>, query: &ViewEntries) -> anyhow::Result<Vec<Entry>> {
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

pub fn ledger_of(library: &Library<MdbxStore>, id: &str) -> Option<Arc<Ledger<MdbxStore>>> {
    library.get(&id.parse::<LedgerId>().ok()?)
}

/// The program a view reads: its own if it names one the ledger has (by id), the ledger's
/// first otherwise.
pub fn program_of(ledger: &Ledger<MdbxStore>, program: Option<&str>) -> Option<ProgramId> {
    let config = ledger.config();
    program
        .and_then(|p| config.programs.iter().find(|c| c.id.to_hex() == p))
        .or(config.programs.first())
        .map(|p| p.id)
}

/// The request a view at `base` gets, `path` under it: what was asked, without the
/// credentials, which are the server's business.
#[allow(clippy::too_many_arguments)]
pub fn request(
    method: &Method,
    path: &str,
    uri: &Uri,
    headers: &HeaderMap,
    body: Bytes,
    params: BTreeMap<String, String>,
    user: Option<String>,
    base: String,
) -> ViewRequest {
    ViewRequest {
        method: method.to_string(),
        path: format!("/{path}"),
        query: uri.query().map(url_decode_pairs).unwrap_or_default(),
        headers: headers
            .iter()
            .filter(|(name, _)| {
                !matches!(
                    name.as_str(),
                    "authorization" | "cookie" | "proxy-authorization"
                )
            })
            .filter_map(|(name, value)| Some((name.to_string(), value.to_str().ok()?.to_string())))
            .collect(),
        body: body.to_vec(),
        params,
        user,
        base,
    }
}

/// What a view answered, as HTTP.
pub fn response(answer: Result<ViewResponse, String>) -> Response {
    match answer {
        Ok(response) => {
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
        Err(err) => failed(&err),
    }
}

pub fn failed(err: &str) -> Response {
    eprintln!("view failed: {err}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("This view failed: {err}"),
    )
        .into_response()
}

/// For a view open to anyone with its link, `<base>#<link>`: whether they came with it.
/// Browsers don't send what's after the `#`, so a page without the cookie gets one that keeps
/// the link's token in it (for the view's path only) and reloads.
pub fn with_link(
    id: &str,
    base: &str,
    title: &str,
    link: &str,
    days: u32,
    headers: &HeaderMap,
) -> Result<(), Response> {
    let name = link_cookie(id);
    if cookie(headers, &name).is_some_and(|token| crate::same(token.as_bytes(), link.as_bytes())) {
        return Ok(());
    }
    let page = LINK_PAGE
        .replace("{title}", &escape_html(title))
        .replace("{cookie}", &name)
        .replace("{base}", base)
        .replace("{age}", &(u64::from(days.max(1)) * 86_400).to_string());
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

/// What a view's link keeps its token in: the view's id must be made of what cookies' names
/// may have.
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
    document.cookie = cookie + "; Path={base}; Max-Age={age}; SameSite=Lax";
    location.reload();
  } else if (token) {
    document.getElementById("why").textContent =
      "This link doesn't open this view anymore: ask for a new one.";
  }
</script>
"#;

pub fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The value of the cookie called `name`.
pub fn cookie<'h>(headers: &'h HeaderMap, name: &str) -> Option<&'h str> {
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

/// What a cookie keeping `user` signed in until `until` (unix seconds) holds:
/// `<user in base64>.<until>.<signature>`.
pub fn sign_cookie(user: &str, until: u64, secret: &str) -> String {
    let user = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(user);
    let payload = format!("{user}.{until}");
    format!("{payload}.{}", mac(&payload, secret))
}

/// Who the cookie called `name` keeps signed in, if it's signed with `secret` and still good.
pub fn cookie_user(headers: &HeaderMap, name: &str, secret: &str) -> Option<String> {
    let (payload, signature) = cookie(headers, name)?.rsplit_once('.')?;
    if !crate::same(mac(payload, secret).as_bytes(), signature.as_bytes()) {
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

/// The name and password of HTTP's basic authentication.
pub fn basic_auth(headers: &HeaderMap) -> Option<(String, String)> {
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
pub fn url_decode_pairs(query: &str) -> Vec<(String, String)> {
    url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}

/// The JSON the built-in query view's page reads, under its address: `api/ledgers` (those
/// `allowed`), `api/<ledger>/state?program=&path=` and `api/<ledger>/entries?since=&until=&
/// limit=&kind=`. `parts` is the path after the view's address, split at its slashes.
pub async fn query_api(
    library: &Library<MdbxStore>,
    allowed: impl Fn(&str) -> bool,
    title: &str,
    kind: &str,
    parts: &[&str],
    query: Option<&str>,
) -> Response {
    let params: BTreeMap<String, String> = query
        .map(url_decode_pairs)
        .unwrap_or_default()
        .into_iter()
        .collect();
    match parts {
        ["api", "ledgers"] => {
            let ledgers: Vec<_> = library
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
                "title": title,
                "kind": kind,
                "ledgers": ledgers,
            }))
            .into_response()
        }
        ["api", ledger, what @ ("state" | "entries")] if allowed(ledger) => {
            let Some(ledger) = ledger_of(library, ledger) else {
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
        _ => (StatusCode::NOT_FOUND, "Not found").into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies_are_signed_and_expire() {
        let name = "session";
        let cookie = sign_cookie("ana", rigatonn::now_secs() + 60, "secret");
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            format!("other=1; {name}={cookie}").parse().unwrap(),
        );
        assert_eq!(
            cookie_user(&headers, name, "secret").as_deref(),
            Some("ana")
        );
        assert_eq!(cookie_user(&headers, name, "another secret"), None);
        let stale = sign_cookie("ana", rigatonn::now_secs() - 1, "secret");
        headers.insert(header::COOKIE, format!("{name}={stale}").parse().unwrap());
        assert_eq!(cookie_user(&headers, name, "secret"), None);
    }

    #[tokio::test]
    async fn links_open_views_once_their_token_is_kept() {
        let with = |cookie: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::COOKIE, cookie.parse().unwrap());
            with_link("sales", "/v/sales", "Sales", "c0ffee", 7, &headers)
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
