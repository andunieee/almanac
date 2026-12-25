//! A ledger on a phone: the Android app, and an invite for it to scan or paste.

use crate::{Problem, api, copy, join::link};
use leptos::{prelude::*, task::spawn_local};
use leptos_router::hooks::use_query_map;
use qrcode::{QrCode, render::svg};
use serde_json::{Value, json};

/// `text` as a QR code, an SVG.
fn code(text: &str) -> Option<String> {
    let code = QrCode::new(text).ok()?;
    Some(code.render::<svg::Color>().min_dimensions(240, 240).build())
}

#[component]
pub fn Phone(ledger: api::Ledger) -> impl IntoView {
    let info = LocalResource::new(|| api::get::<api::Info>("/app/api/info"));
    let apk = move || info.get().and_then(Result::ok).and_then(|i| i.apk);
    let invite = RwSignal::new(None::<String>);
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let leads = ledger.leads;
    let url = StoredValue::new(format!("/api/{}/invite", ledger.id));
    let make = move || {
        error.set(None);
        busy.set(true);
        spawn_local(async move {
            match api::post::<Value>(&url.get_value(), &json!({})).await {
                Ok(made) => invite.set(made["invite"].as_str().map(String::from)),
                Err(err) => error.set(Some(err)),
            }
            busy.set(false);
        });
    };
    // it was just made, to be used on a phone
    if leads && use_query_map().read_untracked().get("tab").as_deref() == Some("phone") {
        make();
    }
    view! {
        <section class="panel stack">
            <h2>"1. Get the app"</h2>
            {move || match apk() {
                Some(apk) => view! {
                    <p>"Open this page on an Android phone, download the app and open the file. Android \
                        asks once to allow installing apps from your browser."</p>
                    <a class="button" rel="external" href=apk download="almanac.apk">"Download for Android"</a>
                }.into_any(),
                None => view! {
                    <p class="muted">"This service doesn't have the app to download."</p>
                }.into_any(),
            }}
        </section>
        <section class="panel stack">
            <h2>"2. Bring this ledger to it"</h2>
            <p>"Scan the invite with the phone's camera, or in the app, or send its link to whoever it's for. \
                The phone becomes a member, and gets the ledger with its views. Each invite is used once."</p>
            {(!leads).then(|| view! {
                <p class="muted">"The service doesn't lead this ledger: ask who does for an invite."</p>
            })}
            <button on:click=move |_| make() disabled=move || busy.get() || !leads>
                {move || if invite.get().is_some() { "Make another" } else { "Make an invite" }}
            </button>
            <Problem error=error/>
            {move || invite.get().map(|made| {
                let made = link(&made);
                let copied = made.clone();
                view! {
                    {code(&made).map(|svg| view! { <div class="qr" inner_html=svg></div> })}
                    <p class="mono small">{made.clone()}</p>
                    <p class="row">
                        <button class="plain" on:click=move |_| copy(&copied)>"Copy the link"</button>
                        <a class="button plain" rel="external" href=made>"I'm on the phone"</a>
                    </p>
                }
            })}
        </section>
    }
}
