//! The server's built-in query view: pick a ledger, then read a program's state at a path, or
//! the entries, filtered by kind and time. It reads the JSON the server serves under the view's
//! own address (`<view>/api/…`), and shows it as a tree to unfold.

use gloo_net::http::Request;
use leptos::prelude::*;
use serde::Deserialize;
use serde_json::Value;
use wasm_bindgen::prelude::wasm_bindgen;

mod ask;

#[wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(App);
}

#[derive(Clone, Debug, Default, Deserialize)]
struct Catalog {
    title: String,
    /// which built-in view this is: `query` or `ask`
    #[serde(default)]
    kind: String,
    ledgers: Vec<LedgerInfo>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct LedgerInfo {
    pub(crate) id: String,
    pub(crate) name: String,
    programs: Vec<ProgramInfo>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct ProgramInfo {
    id: String,
    name: String,
}

/// Where the view is served, `/v/<id>`, which its API is under.
pub(crate) fn base() -> String {
    let path = web_sys::window()
        .and_then(|w| w.location().pathname().ok())
        .unwrap_or_default();
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).take(2).collect();
    format!("/{}", parts.join("/"))
}

async fn get_json<T: for<'de> Deserialize<'de>>(url: &str) -> Result<T, String> {
    let response = Request::get(url).send().await.map_err(|e| e.to_string())?;
    if !response.ok() {
        let text = response.text().await.unwrap_or_default();
        return Err(if text.is_empty() {
            format!("The server answered {}", response.status())
        } else {
            text
        });
    }
    response.json().await.map_err(|e| e.to_string())
}

fn encode(value: &str) -> String {
    js_sys::encode_uri_component(value).into()
}

#[component]
fn App() -> impl IntoView {
    let catalog = LocalResource::new(|| async {
        get_json::<Catalog>(&format!("{}/api/ledgers", base())).await
    });
    let ledger = RwSignal::new(String::new());
    let program = RwSignal::new(String::new());
    let tab = RwSignal::new("state");

    // the first ledger, once they're known
    Effect::new(move |_| {
        if let Some(Ok(catalog)) = catalog.get()
            && ledger.get_untracked().is_empty()
            && let Some(first) = catalog.ledgers.first()
        {
            ledger.set(first.id.clone());
        }
    });
    let ledgers = move || {
        catalog
            .get()
            .and_then(Result::ok)
            .map(|c| c.ledgers)
            .unwrap_or_default()
    };
    let programs = move || {
        ledgers()
            .into_iter()
            .find(|l| l.id == ledger.get())
            .map(|l| l.programs)
            .unwrap_or_default()
    };
    let title = move || {
        catalog
            .get()
            .and_then(Result::ok)
            .map(|c| c.title)
            .unwrap_or_else(|| "Query".into())
    };
    Effect::new(move |_| {
        let title = title();
        if let Some(document) = web_sys::window().and_then(|w| w.document()) {
            document.set_title(&title);
        }
    });

    let asking = move || {
        catalog
            .get()
            .and_then(Result::ok)
            .is_some_and(|c| c.kind == "ask")
    };

    view! {
        <main class:wide=asking>
            <h1>{title}</h1>
            {move || match catalog.get() {
                None => view! { <p class="muted">"Loading…"</p> }.into_any(),
                Some(Err(err)) => view! { <p class="error">{err}</p> }.into_any(),
                Some(Ok(catalog)) if catalog.ledgers.is_empty() => {
                    view! { <p class="muted">"There are no ledgers to query here."</p> }.into_any()
                }
                Some(Ok(catalog)) if catalog.kind == "ask" => {
                    view! { <ask::Ask ledgers=catalog.ledgers/> }.into_any()
                }
                Some(Ok(_)) => view! {
                    <div class="pickers">
                        <label>
                            "Ledger"
                            <select on:change=move |e| {
                                ledger.set(event_target_value(&e));
                                program.set(String::new());
                            }>
                                {move || ledgers().into_iter().map(|l| {
                                    let selected = l.id == ledger.get();
                                    view! { <option value=l.id.clone() selected=selected>{l.name}</option> }
                                }).collect_view()}
                            </select>
                        </label>
                        <label>
                            "Program"
                            <select on:change=move |e| program.set(event_target_value(&e))>
                                {move || programs().into_iter().map(|p| {
                                    let selected = p.id == program.get();
                                    view! { <option value=p.id.clone() selected=selected>{p.name}</option> }
                                }).collect_view()}
                            </select>
                        </label>
                    </div>
                    <nav class="tabs">
                        <button class:on=move || tab.get() == "state" on:click=move |_| tab.set("state")>"State"</button>
                        <button class:on=move || tab.get() == "entries" on:click=move |_| tab.set("entries")>"Entries"</button>
                    </nav>
                    <Show when=move || tab.get() == "state" fallback=move || view! { <Entries ledger=ledger/> }>
                        <State ledger=ledger program=program/>
                    </Show>
                }.into_any(),
            }}
        </main>
    }
}

/// A program's state at a dotted path.
#[component]
fn State(ledger: RwSignal<String>, program: RwSignal<String>) -> impl IntoView {
    let path = RwSignal::new(String::new());
    let asked = RwSignal::new(0u32);
    let result = LocalResource::new(move || {
        asked.track();
        let (ledger, program, path) = (ledger.get(), program.get(), path.get_untracked());
        async move {
            if ledger.is_empty() {
                return Ok(Value::Null);
            }
            let mut url = format!("{}/api/{ledger}/state?path={}", base(), encode(&path));
            if !program.is_empty() {
                url.push_str(&format!("&program={program}"));
            }
            get_json::<Value>(&url).await
        }
    });
    view! {
        <form class="query" on:submit=move |e| {
            e.prevent_default();
            asked.update(|n| *n += 1);
        }>
            <label class="grow">
                "Path"
                <input
                    placeholder="the whole state, or e.g. months.2026-12"
                    prop:value=move || path.get()
                    on:input=move |e| path.set(event_target_value(&e))
                />
            </label>
            <button type="submit">"Read"</button>
        </form>
        <section class="result">
            {move || match result.get() {
                None => view! { <p class="muted">"Reading…"</p> }.into_any(),
                Some(Err(err)) => view! { <p class="error">{err}</p> }.into_any(),
                Some(Ok(Value::Null)) => view! { <p class="muted">"Nothing there."</p> }.into_any(),
                Some(Ok(value)) => view! { <Tree value=value name=None depth=0/> }.into_any(),
            }}
        </section>
    }
}

/// Seconds since the unix epoch of a `yyyy-mm-dd` date, at midnight UTC.
fn date_secs(date: &str) -> Option<u64> {
    if date.is_empty() {
        return None;
    }
    let ms = js_sys::Date::parse(date);
    (!ms.is_nan()).then(|| (ms / 1000.) as u64)
}

fn when(secs: u64) -> String {
    let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(secs as f64 * 1000.));
    String::from(date.to_locale_string("default", &wasm_bindgen::JsValue::UNDEFINED))
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct EntryOutput {
    id: String,
    when: u64,
    author: String,
    kind: String,
    values: Vec<EntryValue>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct EntryValue {
    key: String,
    value: Value,
}

/// The entries, newest last, filtered by kind and time.
#[component]
fn Entries(ledger: RwSignal<String>) -> impl IntoView {
    let kind = RwSignal::new(String::new());
    let since = RwSignal::new(String::new());
    let until = RwSignal::new(String::new());
    let limit = RwSignal::new("50".to_string());
    let asked = RwSignal::new(0u32);
    let result = LocalResource::new(move || {
        asked.track();
        let ledger = ledger.get();
        let mut url = format!(
            "{}/api/{ledger}/entries?limit={}",
            base(),
            encode(&limit.get_untracked())
        );
        if !kind.get_untracked().trim().is_empty() {
            url.push_str(&format!("&kind={}", encode(kind.get_untracked().trim())));
        }
        if let Some(since) = date_secs(&since.get_untracked()) {
            url.push_str(&format!("&since={since}"));
        }
        // the whole day of `until`
        if let Some(until) = date_secs(&until.get_untracked()) {
            url.push_str(&format!("&until={}", until + 86_400));
        }
        async move {
            if ledger.is_empty() {
                return Ok(Vec::new());
            }
            get_json::<Vec<EntryOutput>>(&url).await
        }
    });
    view! {
        <form class="query" on:submit=move |e| {
            e.prevent_default();
            asked.update(|n| *n += 1);
        }>
            <label class="grow">
                "Kinds"
                <input placeholder="any, or e.g. expense, refund" prop:value=move || kind.get()
                    on:input=move |e| kind.set(event_target_value(&e))/>
            </label>
            <label>
                "From"
                <input type="date" prop:value=move || since.get() on:input=move |e| since.set(event_target_value(&e))/>
            </label>
            <label>
                "To"
                <input type="date" prop:value=move || until.get() on:input=move |e| until.set(event_target_value(&e))/>
            </label>
            <label>
                "At most"
                <input type="number" min="1" max="1000" class="short" prop:value=move || limit.get()
                    on:input=move |e| limit.set(event_target_value(&e))/>
            </label>
            <button type="submit">"Find"</button>
        </form>
        <section class="result">
            {move || match result.get() {
                None => view! { <p class="muted">"Reading…"</p> }.into_any(),
                Some(Err(err)) => view! { <p class="error">{err}</p> }.into_any(),
                Some(Ok(entries)) if entries.is_empty() => {
                    view! { <p class="muted">"No entries match."</p> }.into_any()
                }
                Some(Ok(entries)) => {
                    let count = entries.len();
                    view! {
                        <p class="muted">{format!("{count} entries, oldest first")}</p>
                        {entries.into_iter().map(|entry| {
                            let values: serde_json::Map<String, Value> = entry
                                .values
                                .into_iter()
                                .map(|v| (v.key, v.value))
                                .collect();
                            view! {
                                <article class="entry">
                                    <header>
                                        <strong>{entry.kind}</strong>
                                        <span class="muted">{when(entry.when)}</span>
                                    </header>
                                    <Tree value=Value::Object(values) name=None depth=1/>
                                    <footer class="muted mono">{format!("{} · by {}", entry.id, &entry.author[..entry.author.len().min(16)])}</footer>
                                </article>
                            }
                        }).collect_view()}
                    }
                    .into_any()
                }
            }}
        </section>
    }
}

/// A JSON value, its objects and arrays folded past the first levels.
#[component]
fn Tree(value: Value, name: Option<String>, depth: usize) -> impl IntoView {
    let label = name.map(|n| view! { <span class="key">{n}</span>": " });
    match value {
        Value::Object(map) => {
            let summary = format!("{} fields", map.len());
            let children = map
                .into_iter()
                .map(|(k, v)| view! { <li><Tree value=v name=Some(k) depth=depth + 1/></li> })
                .collect_view();
            view! {
                <details open=depth < 2>
                    <summary>{label}<span class="muted">{summary}</span></summary>
                    <ul>{children}</ul>
                </details>
            }
            .into_any()
        }
        Value::Array(items) => {
            let summary = format!("{} items", items.len());
            let children = items
                .into_iter()
                .enumerate()
                .map(|(i, v)| view! { <li><Tree value=v name=Some(i.to_string()) depth=depth + 1/></li> })
                .collect_view();
            view! {
                <details open=depth < 2>
                    <summary>{label}<span class="muted">{summary}</span></summary>
                    <ul>{children}</ul>
                </details>
            }
            .into_any()
        }
        Value::String(s) => view! { <span class="leaf">{label}<span class="string">{s}</span></span> }.into_any(),
        other => view! { <span class="leaf">{label}<span class="scalar">{other.to_string()}</span></span> }.into_any(),
    }
}
