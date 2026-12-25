//! The service's pages: the landing page, signing up and in, and the dashboard, where users
//! make ledgers and write their programs (with a model, if they like), add entries, read states,
//! publish views, make API keys and see what they spend. It talks to the service's JSON API, same origin.

use leptos::prelude::*;
use leptos_router::{
    components::{Route, Router, Routes},
    path,
};
use wasm_bindgen::prelude::wasm_bindgen;

mod account;
mod api;
mod backups;
mod home;
mod join;
mod keys;
mod landing;
mod ledger;
mod ledgers;
mod new_ledger;
mod phone;
mod programs;
mod setup;
mod shell;
mod shown;
mod usage;
mod views;

#[wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(App);
}

#[component]
fn App() -> impl IntoView {
    view! {
        <Router>
            <Routes fallback=|| view! { <main class="narrow"><h1>"Not found"</h1><p><a href="/">"Home"</a></p></main> }>
                <Route path=path!("/") view=landing::Landing/>
                <Route path=path!("/login") view=account::SignIn/>
                <Route path=path!("/signup") view=account::SignUp/>
                <Route path=path!("/join") view=join::Join/>
                <Route path=path!("/app") view=ledgers::Ledgers/>
                <Route path=path!("/app/new") view=new_ledger::NewLedger/>
                <Route path=path!("/app/ledgers/:id") view=ledger::Ledger/>
                <Route path=path!("/app/views") view=views::Views/>
                <Route path=path!("/app/keys") view=keys::Keys/>
                <Route path=path!("/app/backups") view=backups::Backups/>
                <Route path=path!("/app/usage") view=usage::Usage/>
                <Route path=path!("/app/account") view=account::Account/>
            </Routes>
        </Router>
    }
}

/// An error, or nothing when there's none.
#[component]
pub fn Problem(#[prop(into)] error: Signal<Option<String>>) -> impl IntoView {
    move || error.get().map(|e| view! { <p class="error">{e}</p> })
}

/// Dollars, as people write them: to the cent, or finer for what's tiny.
pub fn dollars(amount: f64) -> String {
    let amount = amount + 0.0; // no -0
    match amount.abs() {
        0.0 => "$0.00".into(),
        tiny if tiny < 0.0001 => "<$0.0001".into(),
        small if small < 0.01 => format!("${amount:.4}"),
        _ => format!("${amount:.2}"),
    }
}

/// A quantity, to as many places as it takes to show it's not nothing.
pub fn quantity(amount: f64) -> String {
    match amount.abs() {
        0.0 => "0".into(),
        tiny if tiny < 0.0001 => "<0.0001".into(),
        small if small < 1.0 => format!("{amount:.4}"),
        _ => format!("{amount:.2}").trim_end_matches(".00").to_string(),
    }
}

/// A unix time, in the browser's locale.
pub fn when(secs: u64) -> String {
    let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(secs as f64 * 1000.));
    String::from(date.to_locale_string("default", &wasm_bindgen::JsValue::UNDEFINED))
}

/// The first characters of an id, enough to tell it apart.
pub fn short(id: &str) -> String {
    id.chars().take(12).collect()
}

pub fn encode(value: &str) -> String {
    js_sys::encode_uri_component(value).into()
}

/// Where the page is, `https://host`.
pub fn origin() -> String {
    web_sys::window()
        .and_then(|w| w.location().origin().ok())
        .unwrap_or_default()
}

pub fn copy(text: &str) {
    if let Some(window) = web_sys::window() {
        let _ = window.navigator().clipboard().write_text(text);
    }
}
