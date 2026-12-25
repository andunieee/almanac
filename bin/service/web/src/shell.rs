//! What every page of the dashboard is in: its bar, with where to go and who's signed in.
//! Whoever isn't signed in is sent to sign in.

use crate::api;
use leptos::{prelude::*, task::spawn_local};
use leptos_router::hooks::{use_location, use_navigate};
use serde_json::json;

#[component]
pub fn Shell(children: Children) -> impl IntoView {
    let me = LocalResource::new(|| api::get::<api::User>("/app/api/me"));
    let navigate = use_navigate();
    Effect::new(move |_| {
        if let Some(Err(_)) = me.get() {
            // who comes with a setup is likely new here
            let page = match crate::setup::remembered() {
                Some(_) => "/signup",
                None => "/login",
            };
            navigate(page, Default::default());
        }
    });
    let location = use_location();
    let here = move |path: &'static str| {
        let at = location.pathname.get();
        if path == "/app" {
            at == "/app" || at.starts_with("/app/ledgers") || at == "/app/new"
        } else {
            at.starts_with(path)
        }
    };
    let sign_out = move |_| {
        spawn_local(async move {
            let _ = api::post::<serde_json::Value>("/app/api/logout", &json!({})).await;
            if let Some(window) = web_sys::window() {
                let _ = window.location().set_href("/");
            }
        });
    };
    view! {
        <header class="topbar">
            <a class="brand" href="/app">"almanac"<span>" hosted"</span></a>
            <nav>
                <a href="/app" class:on=move || here("/app")>"Ledgers"</a>
                <a href="/app/views" class:on=move || here("/app/views")>"Views"</a>
                <a href="/app/keys" class:on=move || here("/app/keys")>"API keys"</a>
                <a href="/app/backups" class:on=move || here("/app/backups")>"Backups"</a>
                <a href="/app/usage" class:on=move || here("/app/usage")>"Usage"</a>
                <a href="/app/account" class:on=move || here("/app/account")>"Account"</a>
                <span class="who">{move || me.get().and_then(Result::ok).and_then(|u| u.google)}</span>
                <button class="plain" on:click=sign_out>"Sign out"</button>
            </nav>
        </header>
        <main>{children()}</main>
    }
}
