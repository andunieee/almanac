//! Signing up and in, and the account: an account is a secret, which signs in to it, and maybe
//! a Google account, which signs in to it too.

use crate::{Problem, api, copy, shell::Shell};
use leptos::{prelude::*, task::spawn_local};
use leptos_router::hooks::{use_navigate, use_query_map};
use serde_json::{Value, json};

/// What the service said went wrong, when it sent the browser back here.
fn said_error() -> RwSignal<Option<String>> {
    let query = use_query_map();
    RwSignal::new(query.read_untracked().get("error"))
}

/// The way to Google, when the service lets one sign in with it.
#[component]
fn WithGoogle(#[prop(into)] label: String, #[prop(into)] href: Signal<String>) -> impl IntoView {
    let info = LocalResource::new(|| api::get::<api::Info>("/app/api/info"));
    let google = move || info.get().and_then(Result::ok).is_some_and(|i| i.google);
    view! {
        <Show when=google>
            <p class="or muted small">"or"</p>
            <a class="button plain google" rel="external" href=move || href.get()>{label.clone()}</a>
        </Show>
    }
}

/// A secret, shown the one time it can be.
#[component]
fn Secret(secret: String) -> impl IntoView {
    let copied = secret.clone();
    view! {
        <section class="panel notice">
            <p><strong>"Your secret. "</strong>"It signs in to your account, and it's only shown now: keep it somewhere safe, like a password manager."</p>
            <p class="row"><code class="mono">{secret}</code><button class="plain" on:click=move |_| copy(&copied)>"Copy"</button></p>
        </section>
    }
}

#[component]
pub fn SignIn() -> impl IntoView {
    let secret = RwSignal::new(String::new());
    let error = said_error();
    let busy = RwSignal::new(false);
    let navigate = use_navigate();
    let submit = move |e: leptos::ev::SubmitEvent| {
        e.prevent_default();
        busy.set(true);
        let navigate = navigate.clone();
        spawn_local(async move {
            let body = json!({ "secret": secret.get_untracked() });
            match api::post::<api::User>("/app/api/login", &body).await {
                Ok(_) => navigate(crate::setup::or_else("/app"), Default::default()),
                Err(err) => error.set(Some(err)),
            }
            busy.set(false);
        });
    };
    view! {
        <main class="narrow account">
            <a class="brand" href="/">"almanac"<span>" hosted"</span></a>
            <h1>"Sign in"</h1>
            <form on:submit=submit>
                <label>"Your secret"
                    <input type="password" autocomplete="current-password" placeholder="ra_…" prop:value=move || secret.get() on:input=move |e| secret.set(event_target_value(&e))/>
                </label>
                <Problem error=error/>
                <button type="submit" disabled=move || busy.get()>"Sign in"</button>
            </form>
            <WithGoogle label="Sign in with Google" href=Signal::derive(|| "/app/auth/google".to_string())/>
            <p class="muted">"New here? "<a href="/signup">"Make an account"</a></p>
        </main>
    }
}

#[component]
pub fn SignUp() -> impl IntoView {
    let info = LocalResource::new(|| api::get::<api::Info>("/app/api/info"));
    let invite = RwSignal::new(String::new());
    let error = said_error();
    let busy = RwSignal::new(false);
    let made = RwSignal::new(None::<String>);
    let submit = move |e: leptos::ev::SubmitEvent| {
        e.prevent_default();
        busy.set(true);
        spawn_local(async move {
            let body = json!({ "invite": invite.get_untracked() });
            match api::post::<Value>("/app/api/signup", &body).await {
                Ok(answer) => made.set(answer["secret"].as_str().map(String::from)),
                Err(err) => error.set(Some(err)),
            }
            busy.set(false);
        });
    };
    let invites_only = move || {
        info.get()
            .and_then(Result::ok)
            .is_some_and(|i| !i.open_signup)
    };
    let google =
        Signal::derive(move || format!("/app/auth/google?invite={}", crate::encode(&invite.get())));
    view! {
        <main class="narrow account">
            <a class="brand" href="/">"almanac"<span>" hosted"</span></a>
            <h1>"Make an account"</h1>
            {move || match made.get() {
                Some(secret) => view! {
                    <Secret secret/>
                    <a class="button" href="/app/new">"I kept it, go on"</a>
                }.into_any(),
                None => view! {
                    <p class="muted">"An account is a secret only you know, which you sign in with. There's no email or password to it."</p>
                    <form on:submit=submit>
                        <Show when=invites_only>
                            <label>"Invitation code"
                                <input prop:value=move || invite.get() on:input=move |e| invite.set(event_target_value(&e))/>
                            </label>
                        </Show>
                        <Problem error=error/>
                        <button type="submit" disabled=move || busy.get()>"Make my secret"</button>
                    </form>
                    <WithGoogle label="Sign up with Google" href=google/>
                    <p class="muted">"Have one? "<a href="/login">"Sign in"</a></p>
                }.into_any(),
            }}
        </main>
    }
}

/// The account: its secret, which can be made again, and the Google account linked to it.
#[component]
pub fn Account() -> impl IntoView {
    let me = LocalResource::new(|| api::get::<api::User>("/app/api/me"));
    let info = LocalResource::new(|| api::get::<api::Info>("/app/api/info"));
    let google = move || info.get().and_then(Result::ok).is_some_and(|i| i.google);
    let error = said_error();
    let busy = RwSignal::new(false);
    let made = RwSignal::new(None::<String>);
    let new_secret = move |_| {
        let sure = web_sys::window()
            .and_then(|w| {
                w.confirm_with_message(
                    "Make a new secret? The one you have stops working, and you're signed out everywhere else.",
                )
                .ok()
            })
            .unwrap_or(false);
        if !sure {
            return;
        }
        busy.set(true);
        spawn_local(async move {
            match api::post::<Value>("/app/api/secret", &json!({})).await {
                Ok(answer) => made.set(answer["secret"].as_str().map(String::from)),
                Err(err) => error.set(Some(err)),
            }
            busy.set(false);
        });
    };
    view! {
        <Shell>
            <h1>"Account"</h1>
            <Problem error=error/>
            <section class="panel stack">
                <h2>"Your secret"</h2>
                <p class="muted">"It signs in to this account. Only its hash is kept here, so it can't be shown again: if you lost it, or someone else may know it, make a new one."</p>
                {move || made.get().map(|secret| view! { <Secret secret/> })}
                <button class="plain" disabled=move || busy.get() on:click=new_secret>"Make a new secret"</button>
            </section>
            <Show when=google>
                <section class="panel stack">
                    <h2>"Google"</h2>
                    {move || match me.get().and_then(Result::ok).and_then(|u| u.google) {
                        Some(email) => view! {
                            <p>"You sign in with "<strong>{email}</strong>" too."</p>
                            <a class="button plain" rel="external" href="/app/auth/google?link=true">"Link another Google account"</a>
                        }.into_any(),
                        None => view! {
                            <p class="muted">"Link a Google account to sign in with it too, without your secret."</p>
                            <a class="button plain" rel="external" href="/app/auth/google?link=true">"Link a Google account"</a>
                        }.into_any(),
                    }}
                </section>
            </Show>
        </Shell>
    }
}
