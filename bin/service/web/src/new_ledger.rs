//! A new ledger, and the program it runs: a template, a copy of one of the user's programs,
//! Rust they write, or what a model writes from what they describe.

use crate::{Problem, api, job::JobProgress, shell::Shell};
use leptos::{prelude::*, task::spawn_local};
use leptos_router::hooks::use_navigate;
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq)]
enum From {
    Template,
    Copy,
    Source,
    Prompt,
}

#[component]
pub fn NewLedger() -> impl IntoView {
    let info = LocalResource::new(|| api::get::<api::Info>("/app/api/info"));
    let ledgers = LocalResource::new(|| api::get::<Vec<api::Ledger>>("/api/ledgers"));
    let name = RwSignal::new(String::new());
    let from = RwSignal::new(From::Template);
    let template = RwSignal::new("counter".to_string());
    // a program to copy, or to start from: `<ledger>/<program id>`
    let program = RwSignal::new(String::new());
    let source = RwSignal::new(String::new());
    let ask = RwSignal::new(String::new());
    // what the model starts from: nothing, the template or the program picked
    let base = RwSignal::new("nothing".to_string());
    let error = RwSignal::new(None::<String>);
    let note = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let job = RwSignal::new(None::<String>);
    let navigate = use_navigate();

    let templates = move || {
        info.get()
            .and_then(Result::ok)
            .map(|i| i.templates)
            .unwrap_or_default()
    };
    let programs = move || {
        ledgers
            .get()
            .and_then(Result::ok)
            .unwrap_or_default()
            .into_iter()
            .flat_map(|l| {
                l.programs.into_iter().map(move |p| {
                    (
                        format!("{}/{}", l.id, p.id),
                        format!("{} · {}", l.name, p.name),
                    )
                })
            })
            .collect::<Vec<_>>()
    };
    let picked_program = move || {
        let picked = program.get();
        let (ledger, program) = picked.split_once('/')?;
        Some(json!({ "program": { "ledger": ledger, "program": program } }))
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
        let navigate = navigate.clone();
        move |e: leptos::ev::SubmitEvent| {
            e.prevent_default();
            error.set(None);
            note.set(None);
            let name_now = name.get_untracked();
            if name_now.trim().is_empty() {
                error.set(Some("Name it first.".into()));
                return;
            }
            let program_from = match from.get_untracked() {
                From::Template => Some(json!({ "template": template.get_untracked() })),
                From::Copy => match picked_program() {
                    Some(p) => Some(p),
                    None => {
                        error.set(Some("Pick a program to copy.".into()));
                        return;
                    }
                },
                From::Source => Some(json!({ "source": source.get_untracked() })),
                From::Prompt => None,
            };
            busy.set(true);
            let navigate = navigate.clone();
            spawn_local(async move {
                match program_from {
                    Some(program_from) => {
                        let body = json!({ "name": name_now, "from": program_from });
                        match api::post::<api::Ledger>("/app/api/ledgers", &body).await {
                            Ok(ledger) => {
                                navigate(&format!("/app/ledgers/{}", ledger.id), Default::default())
                            }
                            Err(err) => error.set(Some(err)),
                        }
                    }
                    None => {
                        let start_from = match base.get_untracked().as_str() {
                            "template" => json!({ "template": template.get_untracked() }),
                            "program" => picked_program().unwrap_or(Value::Null),
                            _ => Value::Null,
                        };
                        let body = json!({
                            "kind": "program",
                            "ask": ask.get_untracked(),
                            "from": start_from,
                            "target": { "new_ledger": name_now },
                        });
                        match api::post::<Value>("/app/api/jobs", &body).await {
                            Ok(started) => job.set(started["id"].as_str().map(String::from)),
                            Err(err) => error.set(Some(err)),
                        }
                    }
                }
                busy.set(false);
            });
        }
    };
    let made = Callback::new(move |ledger: String| {
        navigate(&format!("/app/ledgers/{ledger}"), Default::default());
    });
    let models = move || info.get().and_then(Result::ok).is_some_and(|i| i.models);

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
                <fieldset>
                    <legend>"The program it runs"</legend>
                    <nav class="tabs">
                        {tab(From::Template, "A template")}
                        {tab(From::Copy, "Copy one of mine")}
                        {tab(From::Source, "Write Rust")}
                        {tab(From::Prompt, "Describe it")}
                    </nav>
                    {move || match from.get() {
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
                            <ProgramPicker programs=Signal::derive(programs) picked=program/>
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
                        From::Prompt => view! {
                            <Show when=models fallback=|| view! { <p class="muted">"This service has no model to write programs."</p> }>
                                <label>"What should it keep track of?"
                                    <textarea rows="5" placeholder="Our band's gigs: who played, what we were paid, and what each of us is owed."
                                        prop:value=move || ask.get()
                                        on:input=move |e| ask.set(event_target_value(&e))></textarea>
                                </label>
                                <label>"Start from"
                                    <select on:change=move |e| base.set(event_target_value(&e))>
                                        <option value="nothing">"Nothing: a new program"</option>
                                        <option value="template">"The template picked"</option>
                                        <option value="program">"The program picked"</option>
                                    </select>
                                </label>
                                <Show when=move || base.get() == "template">
                                    <select on:change=move |e| template.set(event_target_value(&e))>
                                        {templates().into_iter().map(|t| view! { <option value=t.id>{t.name}</option> }).collect_view()}
                                    </select>
                                </Show>
                                <Show when=move || base.get() == "program">
                                    <ProgramPicker programs=Signal::derive(programs) picked=program/>
                                </Show>
                                <p class="muted small">"Models are charged by the token. It compiles and tries what it writes, then founds the ledger."</p>
                            </Show>
                        }.into_any(),
                    }}
                </fieldset>
                {move || note.get().map(|n| view! { <p class="success">{n}</p> })}
                <Problem error=error/>
                <button type="submit" disabled=move || busy.get() || job.get().is_some()>
                    {move || if from.get() == From::Prompt { "Write it" } else { "Make the ledger" }}
                </button>
            </form>
            <JobProgress id=job done=made/>
        </Shell>
    }
}

/// One of the user's ledgers' programs, as `<ledger>/<program id>`.
#[component]
pub fn ProgramPicker(
    programs: Signal<Vec<(String, String)>>,
    picked: RwSignal<String>,
) -> impl IntoView {
    view! {
        <select on:change=move |e| picked.set(event_target_value(&e))>
            <option value="">"Pick a program"</option>
            {move || programs.get().into_iter().map(|(value, label)| {
                let selected = value == picked.get_untracked();
                view! { <option value=value selected=selected>{label}</option> }
            }).collect_view()}
        </select>
    }
}
