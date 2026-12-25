//! The user's own bucket, where their ledgers are backed up.

use crate::{Problem, api, shell::Shell, when};
use leptos::{prelude::*, task::spawn_local};
use serde_json::json;
use std::time::Duration;

const URL: &str = "/app/api/bucket";

#[component]
pub fn Backups() -> impl IntoView {
    let shown = RwSignal::new(None::<api::Bucket>);
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let [bucket, url, region, key_id, secret] = [(); 5].map(|()| RwSignal::new(String::new()));

    let fill = move |b: api::Bucket| {
        bucket.set(b.bucket.clone());
        url.set(b.url.clone());
        region.set(b.region.clone());
        key_id.set(b.key_id.clone());
        secret.set(String::new());
        shown.set(Some(b));
    };
    spawn_local(async move {
        match api::get(URL).await {
            Ok(b) => fill(b),
            Err(err) => error.set(Some(err)),
        }
        // how it's going, while the page is open
        loop {
            gloo_timers::future::sleep(Duration::from_secs(2)).await;
            let Some(going) = shown.try_get_untracked() else {
                return;
            };
            if going.is_some_and(|b| b.busy)
                && let Ok(b) = api::get(URL).await
            {
                shown.try_set(Some(b));
            }
        }
    });
    let save = move |e: leptos::ev::SubmitEvent| {
        e.prevent_default();
        error.set(None);
        busy.set(true);
        spawn_local(async move {
            let body = json!({
                "bucket": bucket.get_untracked(),
                "url": url.get_untracked(),
                "region": region.get_untracked(),
                "key_id": key_id.get_untracked(),
                "secret": secret.get_untracked(),
            });
            match api::put(URL, &body).await {
                Ok(b) => fill(b),
                Err(err) => error.set(Some(err)),
            }
            busy.set(false);
        });
    };
    let now = move |_| {
        error.set(None);
        spawn_local(async move {
            match api::post(&format!("{URL}/now"), &json!({})).await {
                Ok(b) => shown.set(Some(b)),
                Err(err) => error.set(Some(err)),
            }
        });
    };
    let stop = move |_| {
        error.set(None);
        spawn_local(async move {
            let stopped = match api::delete(URL).await {
                Ok(()) => api::get(URL).await,
                Err(err) => Err(err),
            };
            match stopped {
                Ok(b) => fill(b),
                Err(err) => error.set(Some(err)),
            }
        });
    };
    let on = move || shown.get().is_some_and(|b| b.on);
    let field = move |label: &'static str, placeholder: &'static str, value: RwSignal<String>| {
        view! {
            <label>{label}
                <input placeholder=placeholder prop:value=move || value.get() on:input=move |e| value.set(event_target_value(&e))/>
            </label>
        }
    };
    view! {
        <Shell>
            <h1>"Backups"</h1>
            <p class="muted">"Your ledgers, kept as text you can read in a bucket of your own: Amazon S3, \
                Backblaze B2, Cloudflare R2, or anything that speaks S3's protocol. They're backed up \
                every hour if they changed, and only what changed is sent."</p>
            {move || shown.get().filter(|b| b.on).map(|b| view! {
                <section class="panel stack">
                    {if b.busy {
                        view! { <p class="muted">"Backing up…"</p> }.into_any()
                    } else if let Some(err) = b.error.clone() {
                        view! { <p class="error">{err}</p> }.into_any()
                    } else {
                        view! { <p class="success">"Everything is backed up."</p> }.into_any()
                    }}
                    {b.last.map(|last| view! { <p class="muted small">"Last backed up "{when(last)}</p> })}
                    <div class="row">
                        <button on:click=now disabled=b.busy>"Back up now"</button>
                        <button class="plain danger" on:click=stop>"Stop"</button>
                    </div>
                    <p class="muted small">"To have a ledger back on a computer of yours, with the Almanac CLI:"</p>
                    <pre class="mono">{format!("alm restore --node {}", b.node)}</pre>
                </section>
            })}
            <section class="panel">
                <h2>"Your bucket"</h2>
                <form class="stack" on:submit=save>
                    {field("Bucket", "my-almanac", bucket)}
                    {field("Address (Amazon's if it's empty)", "https://s3.us-west-004.backblazeb2.com", url)}
                    {field("Region", "us-east-1", region)}
                    {field("API key's id", "", key_id)}
                    <label>"API key's secret"
                        <input type="password" autocomplete="off"
                            placeholder=move || if on() { "unchanged" } else { "" }
                            prop:value=move || secret.get() on:input=move |e| secret.set(event_target_value(&e))/>
                    </label>
                    <p class="muted small">"The key has to list, read, write and delete objects: make one for this \
                        bucket only. The service keeps it to back up while you're away. Keep the bucket \
                        private: it has everything in your ledgers."</p>
                    <Problem error=error/>
                    <button type="submit" disabled=move || busy.get()>"Save and back up"</button>
                </form>
            </section>
        </Shell>
    }
}
