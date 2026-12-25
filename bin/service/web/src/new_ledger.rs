//! A new ledger: what it's for, which the agent then writes its programs from; or the state module
//! it runs: a template, a copy of the one of another of the
//! user's ledgers, or Rust they write; or a setup another page sent them with.

use crate::{Problem, api, setup, shell::Shell};
use leptos::{prelude::*, task::spawn_local};
use leptos_router::hooks::{use_navigate, use_query_map};
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq)]
enum From {
    Setup,
    Agent,
    Template,
    Copy,
    Source,
}

#[component]
pub fn NewLedger() -> impl IntoView {
    let info = LocalResource::new(|| api::get::<api::Info>("/app/api/info"));
    let ledgers = LocalResource::new(|| api::get::<Vec<api::Ledger>>("/api/ledgers"));
    let name = RwSignal::new(String::new());
    let from = RwSignal::new(From::Template);
    let template = RwSignal::new("counter".to_string());
    // the ledger whose state module to copy, or to start from
    let picked = RwSignal::new(String::new());
    let source = RwSignal::new(String::new());
    let wanted = RwSignal::new(String::new());
    // the address of the setup it's made from, and the setup
    let address = use_query_map().read_untracked().get("setup").filter(|s| !s.is_empty());
    let address = address.or_else(setup::remembered);
    let sent = StoredValue::new(address.clone().unwrap_or_default());
    let ready = RwSignal::new(None::<Value>);
    let models = move || info.get().and_then(Result::ok).is_some_and(|i| i.models);
    Effect::new(move |_| {
        if models() && from.get_untracked() != From::Setup {
            from.set(From::Agent);
        }
    });
    let error = RwSignal::new(None::<String>);
    let note = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let navigate = use_navigate();
    if let Some(address) = address {
        from.set(From::Setup);
        setup::remember(&address);
        spawn_local(async move {
            if api::get::<api::User>("/app/api/me").await.is_err() {
                return;
            }
            setup::forget();
            let read = setup::read(address).await;
            // they may have left the page meanwhile
            let Some(named) = name.try_get_untracked() else {
                return;
            };
            match read {
                Ok(read) => {
                    if named.is_empty() {
                        name.set(read["name"].as_str().unwrap_or_default().to_string());
                    }
                    ready.set(Some(read));
                }
                Err(err) => error.set(Some(err)),
            }
        });
    }

    let templates = move || {
        info.get()
            .and_then(Result::ok)
            .map(|i| i.templates)
            .unwrap_or_default()
    };
    let options = move || {
        ledgers
            .get()
            .and_then(Result::ok)
            .unwrap_or_default()
            .into_iter()
            .map(|l| (l.id, l.name))
            .collect::<Vec<_>>()
    };
    let picked_ledger = move || {
        let picked = picked.get();
        (!picked.is_empty()).then(|| json!({ "ledger": picked }))
    };

    // the source box starts from the template picked
    let load_template = move |id: String| {
        spawn_local(async move {
            if let Ok(text) = api::get_text(&format!("/app/api/templates/{id}")).await {
                source.set(text);
            }
        });
    };
    Effect::new(move |_| {
        if from.get() == From::Source && source.get_untracked().is_empty() {
            load_template(template.get_untracked());
        }
    });

    let compile = move |_| {
        busy.set(true);
        error.set(None);
        note.set(None);
        spawn_local(async move {
            let body = json!({ "source": source.get_untracked() });
            match api::post::<Value>("/app/api/compile", &body).await {
                Ok(made) => note.set(Some(format!(
                    "It compiles: {} KiB.",
                    made["size"].as_u64().unwrap_or(0) / 1024
                ))),
                Err(err) => error.set(Some(err)),
            }
            busy.set(false);
        });
    };

    let create = {
        move |e: leptos::ev::SubmitEvent| {
            e.prevent_default();
            error.set(None);
            note.set(None);
            let name_now = name.get_untracked();
            if name_now.trim().is_empty() {
                error.set(Some("Name it first.".into()));
                return;
            }
            let said = match from.get_untracked() {
                From::Agent => Some(wanted.get_untracked()),
                _ => None,
            };
            if said.as_ref().is_some_and(|s| s.trim().is_empty()) {
                error.set(Some("Say what it's for.".into()));
                return;
            }
            let of_setup = from.get_untracked() == From::Setup;
            let state_from = match from.get_untracked() {
                From::Setup => match ready.get_untracked() {
                    Some(setup) => json!({ "setup": setup }),
                    None => {
                        error.set(Some("The setup isn't here yet.".into()));
                        return;
                    }
                },
                From::Agent => json!({ "template": "counter" }),
                From::Template => json!({ "template": template.get_untracked() }),
                From::Copy => match picked_ledger() {
                    Some(p) => p,
                    None => {
                        error.set(Some("Pick a ledger whose state module to copy.".into()));
                        return;
                    }
                },
                From::Source => json!({ "source": source.get_untracked() }),
            };
            busy.set(true);
            let navigate = navigate.clone();
            spawn_local(async move {
                let body = json!({ "name": name_now, "from": state_from });
                match api::post::<api::Ledger>("/app/api/ledgers", &body).await {
                    Ok(ledger) => {
                        let mut page = format!("/app/ledgers/{}", ledger.id);
                        if let Some(said) = said {
                            let chat =
                                format!("{page}/programs/chat").replace("/app/", "/app/api/");
                            // why it didn't start shows when it's asked again there
                            let _ = api::post::<Value>(&chat, &json!({ "said": said })).await;
                            page += "?tab=programs";
                        }
                        if of_setup {
                            page += "?tab=phone";
                        }
                        navigate(&page, Default::default())
                    }
                    Err(err) => error.set(Some(err)),
                }
                busy.set(false);
            });
        }
    };

    let tab = move |which: From, label: &'static str| {
        view! {
            <button type="button" class:on=move || from.get() == which on:click=move |_| from.set(which)>{label}</button>
        }
    };

    view! {
        <Shell>
            <h1>"New ledger"</h1>
            <form class="stack" on:submit=create>
                <label>"Name"
                    <input placeholder="Trip to Lisbon" prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/>
                </label>
                <Show when=move || from.get() == From::Setup>
                    {move || ready.get().map(|read| view! { <setup::About setup=read address=sent.get_value()/> })}
                    <p><button type="button" class="plain" on:click=move |_| {
                        error.set(None);
                        from.set(From::Template);
                    }>"Start from something else"</button></p>
                </Show>
                <Show when=move || busy.get() && from.get() == From::Setup>
                    <p class="muted">"Compiling its programs. The first time takes a minute."</p>
                </Show>
                <fieldset style:display=move || if from.get() == From::Setup { "none" } else { "" }>
                    <legend>"What it does"</legend>
                    <nav class="tabs">
                        {move || models().then(|| tab(From::Agent, "Describe it"))}
                        {tab(From::Template, "A template")}
                        {tab(From::Copy, "Copy one of my ledgers'")}
                        {tab(From::Source, "Write Rust")}
                    </nav>
                    {move || match from.get() {
                        From::Setup => ().into_any(),
                        From::Agent => view! {
                            <textarea rows="6"
                                placeholder="I keep houseplants. I want to record when I water each one, and see which are due…"
                                prop:value=move || wanted.get_untracked()
                                on:input=move |e| wanted.set(event_target_value(&e))></textarea>
                            <p class="muted small">"An agent writes its app from this: what's recorded, how it's entered \
                                and what's shown. It takes some minutes; then you publish it, and ask for changes \
                                whenever you like."</p>
                        }.into_any(),
                        From::Template => view! {
                            <div class="cards pick">
                                {templates().into_iter().map(|t| {
                                    let id = t.id.clone();
                                    let on = t.id.clone();
                                    view! {
                                        <button type="button" class="card" class:on=move || template.get() == on
                                            on:click=move |_| template.set(id.clone())>
                                            <h3>{t.name}</h3>
                                            <p class="muted">{t.description}</p>
                                        </button>
                                    }
                                }).collect_view()}
                            </div>
                        }.into_any(),
                        From::Copy => view! {
                            <LedgerPicker ledgers=Signal::derive(options) picked=picked/>
                            <p class="muted small">"The new ledger runs the same module, from no entries."</p>
                        }.into_any(),
                        From::Source => view! {
                            <label>"Start from"
                                <select on:change=move |e| load_template(event_target_value(&e))>
                                    {templates().into_iter().map(|t| view! { <option value=t.id>{t.name}</option> }).collect_view()}
                                </select>
                            </label>
                            <textarea class="code" rows="24" spellcheck="false"
                                prop:value=move || source.get()
                                on:input=move |e| source.set(event_target_value(&e))></textarea>
                            <p><button type="button" class="plain" disabled=move || busy.get() on:click=compile>"Compile"</button></p>
                        }.into_any(),
                    }}
                </fieldset>
                {move || note.get().map(|n| view! { <p class="success">{n}</p> })}
                <Problem error=error/>
                <button type="submit" disabled=move || busy.get()>"Make the ledger"</button>
            </form>
        </Shell>
    }
}

/// One of the user's ledgers, whose state module to copy, by its id.
#[component]
pub fn LedgerPicker(
    ledgers: Signal<Vec<(String, String)>>,
    picked: RwSignal<String>,
) -> impl IntoView {
    view! {
        <select on:change=move |e| picked.set(event_target_value(&e))>
            <option value="">"Pick a ledger"</option>
            {move || ledgers.get().into_iter().map(|(value, label)| {
                let selected = value == picked.get_untracked();
                view! { <option value=value selected=selected>{label}</option> }
            }).collect_view()}
        </select>
    }
}
