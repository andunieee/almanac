//! Reports: wasm modules that make files from what a ledger holds, given some parameters (see
//! `rigatonn::ReportHost`), served at an address of a server's choosing: the parameters come
//! from the query string (those its admin set are fixed), a form asks for those that are
//! required and missing, and the file is the response. Also the built-in query report's JSON.
//! Who may open a report is the server's business; the helpers below are what it needs to tell:
//! signed cookies, HTTP's basic authentication, and links that carry a token after their `#`.

use base64::Engine as _;
use hmac::{Hmac, Mac};
use rigatonn::{LedgerId, MdbxStore, ReportError, ReportHost, ReportModule};
use rigatonn_common::{
    entry::entry_to_json,
    report::{EntriesQuery as ReportEntries, Params, ReportFile, form_page},
};
use rigatonn_node::reports::LedgerSource;
pub use rigatonn_node::reports::entries;
use rigatonn_node::{Ledger, Library};
use sha2::Sha256;
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use axum::{
    body::Body,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};

/// Where a report's module is.
pub enum Module {
    /// kept by the server, by its hash
    Here(String),
    /// named by its ledger's config, which this is the name of
    Ledgers(String),
}

/// Runs the wasm reports, keeping their modules in a directory, by hash, and compiled.
pub struct Reports {
    host: ReportHost,
    dir: PathBuf,
    compiled: Mutex<HashMap<String, ReportModule>>,
}

impl Reports {
    /// Reports whose modules are in `dir`.
    pub fn new(dir: &Path) -> anyhow::Result<Self> {
        std::fs::create_dir_all(dir)?;
        Ok(Reports {
            host: ReportHost::new()?,
            dir: dir.to_path_buf(),
            compiled: Mutex::default(),
        })
    }

    /// Checks `wasm` is a report, and keeps it. Returns its hash, which reports name it by.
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

    /// Answers a request for the report in `module`, reading `ledger`, headed `title` where it
    /// asks for its parameters: `query` is the request's query string, and `fixed` the values
    /// the report's admin set, which it can't change. Blocks while it runs. Says too how much
    /// fuel it burned, answering or not.
    pub fn serve(
        &self,
        module: &Module,
        ledger: Arc<Ledger<MdbxStore>>,
        title: &str,
        query: Option<&str>,
        fixed: &BTreeMap<String, String>,
    ) -> (Response, u64) {
        let report = match self.module_of(module, &ledger) {
            Ok(report) => report,
            Err(err) => return (failed(&err), 0),
        };
        let mut params = Params::from_query(query.unwrap_or_default());
        for (name, value) in fixed {
            params.set(name, value.clone());
        }
        let (wanted, asked) = self
            .host
            .params_metered(&report, LedgerSource(ledger.clone()));
        let wanted = match wanted {
            Ok(wanted) => wanted,
            Err(err) => return (failed(&err.to_string()), asked),
        };
        if !params.missing(&wanted).is_empty() {
            let open: Vec<_> = wanted
                .into_iter()
                .filter(|p| !fixed.contains_key(&p.name))
                .collect();
            let page = form_page(title, &open, &params);
            let response =
                ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], page).into_response();
            return (response, asked);
        }
        let (made, spent) = self
            .host
            .run_metered(&report, LedgerSource(ledger), &params);
        (response(made), asked + spent)
    }

    /// The file `wasm`, a report that isn't kept, makes from `params`, reading `ledger`.
    pub fn try_run(
        &self,
        wasm: &[u8],
        ledger: Arc<Ledger<MdbxStore>>,
        params: &Params,
    ) -> Result<ReportFile, String> {
        let module = self.host.compile(wasm).map_err(|e| e.to_string())?;
        self.host
            .run(&module, LedgerSource(ledger), params)
            .map_err(|e| e.to_string())
    }

    fn module_of(
        &self,
        module: &Module,
        ledger: &Ledger<MdbxStore>,
    ) -> Result<ReportModule, String> {
        let hash = match module {
            Module::Here(hash) => hash.clone(),
            Module::Ledgers(name) => ledger
                .config()
                .report(name)
                .ok_or_else(|| format!("its ledger has no report called {name} anymore"))?
                .module
                .to_hex(),
        };
        if let Some(module) = self.compiled.lock().unwrap().get(&hash) {
            return Ok(module.clone());
        }
        let wasm = match module {
            Module::Here(_) => std::fs::read(self.dir.join(format!("{hash}.wasm")))
                .map_err(|e| format!("its module is missing: {e}"))?,
            Module::Ledgers(_) => ledger
                .modules()
                .get(&hash.parse().map_err(|_| "its module isn't here yet")?)
                .cloned()
                .ok_or("its module isn't here yet")?,
        };
        let compiled = self.host.compile(&wasm).map_err(|e| e.to_string())?;
        self.compiled.lock().unwrap().insert(hash, compiled.clone());
        Ok(compiled)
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
}

pub fn ledger_of(library: &Library<MdbxStore>, id: &str) -> Option<Arc<Ledger<MdbxStore>>> {
    library.get(&id.parse::<LedgerId>().ok()?)
}

/// The file a report made, as HTTP: shown by the browser where it can be, under its name
/// otherwise. What it refused to make from the values given is a bad request.
pub fn response(made: Result<ReportFile, ReportError>) -> Response {
    match made {
        Ok(file) => Response::builder()
            .header(header::CONTENT_TYPE, file.content_type.as_str())
            .header(
                header::CONTENT_DISPOSITION,
                format!("inline; filename=\"{}\"", file.safe_name()),
            )
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::from(file.body))
            .unwrap_or_else(|e| failed(&e.to_string())),
        Err(ReportError::Refused(why)) => (StatusCode::BAD_REQUEST, why).into_response(),
        Err(err) => failed(&err.to_string()),
    }
}

pub fn failed(err: &str) -> Response {
    eprintln!("report failed: {err}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("This report failed: {err}"),
    )
        .into_response()
}

/// For a report open to anyone with its link, `<base>#<link>`: whether they came with it.
/// Browsers don't send what's after the `#`, so a page without the cookie gets one that keeps
/// the link's token in it (for the report's path only) and reloads.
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

/// What a report's link keeps its token in: the report's id must be made of what cookies' names
/// may have.
fn link_cookie(report: &str) -> String {
    format!("rigatonn_link_{report}")
}

const LINK_PAGE: &str = r#"<!doctype html>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title}</title>
<p id="why">This report opens with its link.</p>
<script>
  const token = location.hash.slice(1);
  const cookie = "{cookie}=" + token;
  if (/^[0-9a-f]{1,128}$/.test(token) && !document.cookie.split("; ").includes(cookie)) {
    document.cookie = cookie + "; Path={base}; Max-Age={age}; SameSite=Lax";
    location.reload();
  } else if (token) {
    document.getElementById("why").textContent =
      "This link doesn't open this report anymore: ask for a new one.";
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
    rigatonn_common::report::query_pairs(query)
}

/// The JSON the built-in query report's page reads, under its address: `api/ledgers` (those
/// `allowed`), `api/<ledger>/state?path=` and `api/<ledger>/entries?since=&until=&
/// limit=&kind=`. `parts` is the path after the report's address, split at its slashes.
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
                        ledger
                            .env()
                            .state_json(params.get("path").map_or("", |p| p.as_str()))
                            .map_err(|e| e.to_string())
                    } else {
                        let number = |name: &str| params.get(name).and_then(|v| v.parse().ok());
                        let query = ReportEntries {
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
    async fn links_open_reports_once_their_token_is_kept() {
        let with = |cookie: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::COOKIE, cookie.parse().unwrap());
            with_link("sales", "/v/sales", "Sales", "c0ffee", 7, &headers)
        };
        // the page that keeps the token from the link, for this report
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
