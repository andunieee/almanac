//! Where an invite's link leads (`/join#alm…`), on the phone that opens it: the app to download,
//! and the invite to open in it. The invite is after the `#`, so it's never sent to the service.

use crate::{api, copy};
use leptos::prelude::*;

/// The link to an invite, which phones open and the apps read as they do invites.
pub fn link(invite: &str) -> String {
    format!("{}/join#{invite}", crate::origin())
}

#[component]
pub fn Join() -> impl IntoView {
    let info = LocalResource::new(|| api::get::<api::Info>("/app/api/info"));
    let apk = move || info.get().and_then(Result::ok).and_then(|i| i.apk);
    let hash = web_sys::window().and_then(|w| w.location().hash().ok());
    let invite: String = hash
        .unwrap_or_default()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    let there = invite.starts_with("alm");
    let open = format!("almanac://join/{invite}");
    let copied = invite.clone();
    view! {
        <main class="narrow account">
            <a class="brand" href="/">"almanac"<span>" hosted"</span></a>
            <h1>"You're invited to a ledger"</h1>
            {if there {
                view! {
                    <section class="panel stack">
                        <h2>"1. Get the app"</h2>
                        {move || match apk() {
                            Some(apk) => view! {
                                <p>"On an Android phone, download it and open the file. Android asks once to allow \
                                    installing apps from your browser."</p>
                                <a class="button plain" rel="external" href=apk download="almanac.apk">"Download for Android"</a>
                            }.into_any(),
                            None => view! {
                                <p class="muted">"This service doesn't have the app to download."</p>
                            }.into_any(),
                        }}
                    </section>
                    <section class="panel stack">
                        <h2>"2. Join"</h2>
                        <p>"Come back here once it's installed. The invite works once, for this phone."</p>
                        <a class="button" rel="external" href=open>"Open in Almanac"</a>
                        <p class="muted small">"Nothing opens? Copy the invite, and press Paste in the app."</p>
                        <button class="plain" on:click=move |_| copy(&copied)>"Copy the invite"</button>
                    </section>
                }.into_any()
            } else {
                view! { <p class="error">"This link has no invite in it. Ask for another."</p> }.into_any()
            }}
        </main>
    }
}
