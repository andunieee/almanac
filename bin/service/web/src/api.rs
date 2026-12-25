//! The service's JSON API, and what it answers with.

use gloo_net::http::{Method, RequestBuilder, Response};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::collections::BTreeMap;

/// Asks the API; what changes things says so with the header the service wants from the
/// dashboard (the session cookie goes along by itself).
async fn send(method: Method, url: &str, body: Option<&Value>) -> Result<Response, String> {
    let builder = RequestBuilder::new(url)
        .method(method)
        .header("x-almanac", "1");
    let request = match body {
        Some(body) => builder.json(body).map_err(|e| e.to_string())?,
        None => builder.build().map_err(|e| e.to_string())?,
    };
    let response = request.send().await.map_err(|e| e.to_string())?;
    if response.ok() {
        return Ok(response);
    }
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    let said = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| v["error"].as_str().map(String::from))
        .unwrap_or(text);
    Err(match status {
        401 if said.is_empty() => "Sign in first.".into(),
        _ if said.is_empty() => format!("The service answered {status}"),
        _ => capitalized(&said),
    })
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub async fn get<T: DeserializeOwned>(url: &str) -> Result<T, String> {
    send(Method::GET, url, None)
        .await?
        .json()
        .await
        .map_err(|e| e.to_string())
}

pub async fn get_text(url: &str) -> Result<String, String> {
    send(Method::GET, url, None)
        .await?
        .text()
        .await
        .map_err(|e| e.to_string())
}

pub async fn post<T: DeserializeOwned>(url: &str, body: &Value) -> Result<T, String> {
    send(Method::POST, url, Some(body))
        .await?
        .json()
        .await
        .map_err(|e| e.to_string())
}

pub async fn put<T: DeserializeOwned>(url: &str, body: &Value) -> Result<T, String> {
    send(Method::PUT, url, Some(body))
        .await?
        .json()
        .await
        .map_err(|e| e.to_string())
}

pub async fn delete(url: &str) -> Result<(), String> {
    send(Method::DELETE, url, None).await.map(|_| ())
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Info {
    pub name: String,
    pub node: String,
    pub public_url: String,
    pub prices: Prices,
    pub templates: Vec<Template>,
    /// whether a model can write programs
    pub models: bool,
    pub open_signup: bool,
    /// whether one may sign in with Google
    pub google: bool,
    /// where the Android app is downloaded from
    #[serde(default)]
    pub apk: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Prices {
    pub compute: f64,
    pub state: f64,
    pub log: f64,
    pub compile: f64,
    pub llm_input: f64,
    pub llm_output: f64,
    pub free: f64,
    pub default_limit: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Template {
    pub id: String,
    pub name: String,
    pub description: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct User {
    pub id: i64,
    /// the Google account's email they sign in with too, if they linked one
    pub google: Option<String>,
    pub limit: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Ledger {
    pub id: String,
    pub name: String,
    pub version: u64,
    /// the hash of its state module
    pub state: String,
    /// the names of its views, which its config calls reports
    #[serde(default, rename = "reports")]
    pub views: Vec<String>,
    /// its leaders' keys
    pub leaders: Vec<String>,
    pub leads: bool,
    pub members: Vec<Member>,
    pub rule: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Member {
    pub key: String,
    pub name: String,
    /// `leader`, `admin` or `member`
    #[serde(default = "member")]
    pub role: String,
}

fn member() -> String {
    "member".into()
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct LedgerDetail {
    #[serde(flatten)]
    pub ledger: Ledger,
    /// the entry its state module halted at, and why
    pub halted: Option<(String, String)>,
    pub usage: BTreeMap<String, i64>,
    pub api: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Entry {
    pub id: String,
    pub when: u64,
    pub kind: String,
    pub values: Vec<EntryValue>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct EntryValue {
    pub key: String,
    pub value: Value,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct FormSchema {
    pub kinds: Vec<KindForm>,
    /// what's at some paths of the state
    #[serde(default)]
    pub state: Vec<PathForm>,
}

/// What's at the paths of the state its path matches: its keys, nil matching any.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct PathForm {
    pub path: Vec<Value>,
    #[serde(default)]
    pub reference: bool,
    /// `date` or `datetime`, for times
    #[serde(default)]
    pub time: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct KindForm {
    pub name: String,
    #[serde(default)]
    pub keys: Vec<KeyForm>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Suggestion {
    pub value: Value,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct KeyForm {
    pub name: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub choices: Option<Vec<Value>>,
    /// its values refer to something the schema names
    #[serde(default)]
    pub reference: bool,
    /// `date` or `datetime`, for times
    #[serde(default)]
    pub time: Option<String>,
}

/// A ledger's programs: their files as they're being written, and the conversation with the
/// model about them.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Programs {
    pub files: Vec<ProgramFile>,
    pub chat: Vec<ChatLine>,
    /// the model is answering
    pub busy: bool,
    pub publishing: bool,
    /// what came of publishing them last
    pub published: Option<Result<String, String>>,
    /// whether the service leads the ledger, which publishing needs
    pub leads: bool,
    pub note: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct ProgramFile {
    pub name: String,
    pub text: String,
    /// it's as it was published
    pub published: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct ChatLine {
    /// `user`, `model`, `step` or `error`
    pub kind: String,
    pub text: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct View {
    pub id: String,
    pub ledger: String,
    pub kind: ViewKind,
    pub title: String,
    pub access: String,
    #[serde(default)]
    pub link: Option<String>,
    pub enabled: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase", tag = "type", content = "module")]
pub enum ViewKind {
    Query,
    Wasm(String),
    /// one of the views its ledger names, by its name
    Ledger(String),
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct ApiKey {
    pub id: i64,
    pub name: String,
    pub prefix: String,
    pub ledgers: Option<Vec<String>>,
    pub write: bool,
    pub created: u64,
}

/// The user's own bucket, and how backing up there is going.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Bucket {
    /// there's one set
    pub on: bool,
    pub bucket: String,
    pub url: String,
    pub region: String,
    pub key_id: String,
    pub node: String,
    pub busy: bool,
    pub last: Option<u64>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Bill {
    pub invoice: Invoice,
    pub by_ledger: BTreeMap<String, LedgerBill>,
    pub months: Vec<String>,
    pub limit: f64,
    pub prices: Prices,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Invoice {
    pub month: String,
    pub lines: Vec<Line>,
    pub total: f64,
    pub credit: f64,
    pub due: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Line {
    pub what: String,
    pub quantity: f64,
    pub unit: String,
    pub price: f64,
    pub amount: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct LedgerBill {
    pub name: String,
    pub total: f64,
}
