//! A setup someone's page sent here (`/app/new?setup=<address>`): the programs of a kind of
//! ledger, to make one from. The browser reads it, not the service, and remembers its address
//! while its user signs in.

use gloo_net::http::Request;
use leptos::prelude::*;
use serde_json::Value;

const KEY: &str = "setup";
/// the most the service takes
const MAX_SIZE: usize = 1024 * 1024;

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.session_storage().ok()?
}

pub fn remember(address: &str) {
    if let Some(storage) = storage() {
        let _ = storage.set_item(KEY, address);
    }
}

pub fn remembered() -> Option<String> {
    storage()?.get_item(KEY).ok()?.filter(|s| !s.is_empty())
}

pub fn forget() {
    if let Some(storage) = storage() {
        let _ = storage.remove_item(KEY);
    }
}

/// Where to go once signed in: on to making a ledger, for who came to make one.
pub fn or_else(page: &'static str) -> &'static str {
    match remembered() {
        Some(_) => "/app/new",
        None => page,
    }
}

/// Reads the setup at `address`.
pub async fn read(address: String) -> Result<Value, String> {
    let local = ["http://localhost", "http://127.0.0.1"];
    if !address.starts_with("https://") && !local.iter().any(|l| address.starts_with(l)) {
        return Err("That setup isn't at an https:// address.".into());
    }
    let failed = |why: String| format!("The setup couldn't be read from {address}: {why}");
    let response = (Request::get(&address).send().await).map_err(|e| failed(e.to_string()))?;
    if !response.ok() {
        return Err(failed(format!("it answered {}", response.status())));
    }
    let text = response.text().await.map_err(|e| failed(e.to_string()))?;
    if text.len() > MAX_SIZE {
        return Err("That's too big to be a setup.".into());
    }
    let setup: Value = serde_json::from_str(&text).map_err(|_| "That isn't a setup.")?;
    match setup["almanac_setup"].is_number() && setup["files"].is_object() {
        true => Ok(setup),
        false => Err("That isn't a setup.".into()),
    }
}

/// What a setup is, for who's about to make a ledger from it.
#[component]
pub fn About(setup: Value, address: String) -> impl IntoView {
    let said = |key: &str| setup[key].as_str().unwrap_or_default().to_string();
    let files: Vec<String> = setup["files"]
        .as_object()
        .map(|files| files.keys().cloned().collect())
        .unwrap_or_default();
    let host = address.split('/').nth(2).unwrap_or_default().to_string();
    view! {
        <section class="panel stack">
            <h2>{said("name")}</h2>
            <p>{said("description")}</p>
            <p class="muted small">"Programs from "<strong>{host}</strong>": "{files.join(", ")}
                ". You can read and change them afterwards."</p>
        </section>
    }
}
