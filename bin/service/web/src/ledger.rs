//! One ledger: its state module (and changing it), its entries (and adding some), its state, its
//! settings, and how to reach it over HTTP.

use crate::{Problem, api, encode, job::JobProgress, shell::Shell, short, when};
use leptos::{prelude::*, task::spawn_local};
use leptos_router::hooks::{use_navigate, use_params_map};
use serde_json::{Map, Value, json};

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    StateModule,
    Entries,
    State,
    Settings,
    Api,
}

#[component]
pub fn Ledger() -> impl IntoView {
    let params = use_params_map();
    let id = Memo::new(move |_| params.read().get("id").unwrap_or_default());
    let reload = RwSignal::new(0u32);
    let detail = LocalResource::new(move || {
        reload.track();
        let id = id.get();
        async move { api::get::<api::LedgerDetail>(&format!("/app/api/ledgers/{id}")).await }
    });
    let tab = RwSignal::new(Tab::Entries);
    let tab_button = move |which: Tab, label: &'static str| {
        view! {
            <button class:on=move || tab.get() == which on:click=move |_| tab.set(which)>{label}</button>
        }
    };
    view! {
        <Shell>
            {move || match detail.get() {
                None => view! { <p class="muted">"Loading…"</p> }.into_any(),
                Some(Err(err)) => view! { <p class="error">{err}</p> }.into_any(),
                Some(Ok(detail)) => {
                    let detail = StoredValue::new(detail);
                    let ledger = detail.with_value(|d| d.ledger.clone());
                    view! {
                        <div class="heading">
                            <h1>{ledger.name.clone()}</h1>
                            <span class="mono muted small" title=ledger.id.clone()>{short(&ledger.id)}" · v"{ledger.version}</span>
                        </div>
                        {detail.with_value(|d| d.halted.clone()).map(|(entry, why)| view! {
                            <p class="error">"The state module is halted right before entry "{entry}": "{why}". Fix the entry or the state module."</p>
                        })}
                        <nav class="tabs">
                            {tab_button(Tab::Entries, "Entries")}
                            {tab_button(Tab::State, "State")}
                            {tab_button(Tab::StateModule, "State module")}
                            {tab_button(Tab::Settings, "Settings")}
                            {tab_button(Tab::Api, "API")}
                        </nav>
                        {move || match tab.get() {
                            Tab::Entries => view! { <Entries detail=detail.get_value()/> }.into_any(),
                            Tab::State => view! { <State ledger=detail.with_value(|d| d.ledger.clone())/> }.into_any(),
                            Tab::StateModule => view! { <StateModule detail=detail.get_value() reload=reload/> }.into_any(),
                            Tab::Settings => view! { <Settings ledger=detail.with_value(|d| d.ledger.clone()) reload=reload/> }.into_any(),
                            Tab::Api => view! { <Api detail=detail.get_value()/> }.into_any(),
                        }}
                    }.into_any()
                }
            }}
        </Shell>
    }
}

/// A value as typed: a number, a boolean or JSON if it reads as one, text otherwise.
fn typed(text: &str) -> Value {
    let trimmed = text.trim();
    match serde_json::from_str::<Value>(trimmed) {
        Ok(value @ (Value::Number(_) | Value::Bool(_) | Value::Array(_) | Value::Object(_))) => {
            value
        }
        _ => Value::String(text.to_string()),
    }
}

fn show(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

#[component]
fn Entries(detail: api::LedgerDetail) -> impl IntoView {
    let id = detail.ledger.id.clone();
    let added = RwSignal::new(0u32);
    let form = LocalResource::new({
        let id = id.clone();
        move || {
            let id = id.clone();
            async move { api::get::<Option<api::FormSchema>>(&format!("/api/{id}/form")).await }
        }
    });
    let entries = LocalResource::new({
        let id = id.clone();
        move || {
            added.track();
            let id = id.clone();
            async move { api::get::<Vec<api::Entry>>(&format!("/api/{id}/entries?last=50")).await }
        }
    });
    let kind = RwSignal::new(String::new());
    let values = RwSignal::new(Vec::<(String, String)>::new());
    let at = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);

    let schema = move || {
        form.get()
            .and_then(Result::ok)
            .flatten()
            .unwrap_or_default()
    };
    // the first kind, and its keys, once the form is known
    Effect::new(move |_| {
        let schema = schema();
        if let Some(first) = schema.kinds.first()
            && schema.kind_named(&kind.get_untracked()).is_none()
        {
            kind.set(first.name.clone());
        }
    });
    Effect::new(move |_| {
        let keys = schema()
            .kind_named(&kind.get())
            .map(|k| {
                k.keys
                    .iter()
                    .map(|k| (k.name.clone(), String::new()))
                    .collect()
            })
            .unwrap_or_default();
        values.set(keys);
    });

    let add = {
        let id = id.clone();
        move |e: leptos::ev::SubmitEvent| {
            e.prevent_default();
            error.set(None);
            let mut data = Map::new();
            for (key, text) in values.get_untracked() {
                if !key.trim().is_empty() && !text.trim().is_empty() {
                    data.insert(key.trim().to_string(), typed(&text));
                }
            }
            let mut body = json!({ "kind": kind.get_untracked(), "data": data });
            let at_text = at.get_untracked();
            if !at_text.is_empty() {
                let ms = js_sys::Date::new(&wasm_bindgen::JsValue::from_str(&at_text)).get_time();
                if !ms.is_nan() {
                    body["when"] = json!((ms / 1000.) as u64);
                }
            }
            busy.set(true);
            let url = format!("/api/{id}/entry");
            spawn_local(async move {
                match api::post::<Value>(&url, &body).await {
                    Ok(made) => {
                        let rejected = made["rejected"].as_array().map_or(0, Vec::len);
                        if rejected > 0 {
                            error.set(Some(format!(
                                "Added, and {rejected} entries after it aren't in effect anymore."
                            )));
                        }
                        values.update(|vs| vs.iter_mut().for_each(|(_, v)| v.clear()));
                        added.update(|n| *n += 1);
                    }
                    Err(err) => error.set(Some(err)),
                }
                busy.set(false);
            });
        }
    };

    view! {
        <section class="panel">
            <h2>"Add an entry"</h2>
            <form class="stack" on:submit=add>
                <div class="row">
                    <label>"Kind"
                        {move || {
                            let kinds = schema().kinds;
                            if kinds.is_empty() {
                                view! { <input prop:value=move || kind.get() on:input=move |e| kind.set(event_target_value(&e))/> }.into_any()
                            } else {
                                view! {
                                    <select on:change=move |e| kind.set(event_target_value(&e))>
                                        {kinds.into_iter().map(|k| {
                                            let selected = k.name == kind.get_untracked();
                                            let value = k.name.clone();
                                            view! { <option value=value selected=selected>{k.name}</option> }
                                        }).collect_view()}
                                    </select>
                                }.into_any()
                            }
                        }}
                    </label>
                    <label>"When"
                        <input type="datetime-local" prop:value=move || at.get() on:input=move |e| at.set(event_target_value(&e))/>
                    </label>
                </div>
                <div class="values">
                    {move || {
                        let schema = schema();
                        let keys = schema.kind_named(&kind.get()).cloned();
                        values.get().into_iter().enumerate().map(|(n, (key, value))| {
                            let form = keys.as_ref().and_then(|k| k.keys.iter().find(|f| f.name == key).cloned());
                            let required = form.as_ref().is_some_and(|f| f.required);
                            let choices = form.and_then(|f| f.choices).unwrap_or_default();
                            let set = move |text: String| values.update(|vs| vs[n].1 = text);
                            let input = if choices.is_empty() {
                                view! { <input prop:value=value on:input=move |e| set(event_target_value(&e))/> }.into_any()
                            } else {
                                view! {
                                    <select on:change=move |e| set(event_target_value(&e))>
                                        <option value="">"—"</option>
                                        {choices.iter().map(|c| { let (value, label) = (show(c), show(c)); view! { <option value=value>{label}</option> } }).collect_view()}
                                    </select>
                                }.into_any()
                            };
                            view! {
                                <label>{key}{required.then_some(" *")}{input}</label>
                            }
                        }).collect_view()
                    }}
                    <button type="button" class="plain small" on:click=move |_| values.update(|vs| vs.push((String::new(), String::new())))>"+ value"</button>
                </div>
                {move || {
                    let extra: Vec<usize> = values.get().iter().enumerate().filter(|(_, (k, _))| k.is_empty()).map(|(n, _)| n).collect();
                    (!extra.is_empty()).then(|| view! {
                        <p class="muted small">"Name the values you add: "
                            {extra.into_iter().map(|n| view! {
                                <input class="short" placeholder="name" on:change=move |e| values.update(|vs| vs[n].0 = event_target_value(&e))/>
                            }).collect_view()}
                        </p>
                    })
                }}
                <p class="muted small">"Numbers, true and false, and JSON are taken as such; anything else is text. Money is usually in cents."</p>
                <Problem error=error/>
                <button type="submit" disabled=move || busy.get()>"Add it"</button>
            </form>
        </section>
        <section class="panel">
            <h2>"Latest entries"</h2>
            {move || match entries.get() {
                None => view! { <p class="muted">"Loading…"</p> }.into_any(),
                Some(Err(err)) => view! { <p class="error">{err}</p> }.into_any(),
                Some(Ok(entries)) if entries.is_empty() => view! { <p class="muted">"None yet."</p> }.into_any(),
                Some(Ok(entries)) => view! {
                    <table class="entries">
                        <thead><tr><th>"When"</th><th>"Kind"</th><th>"Values"</th></tr></thead>
                        <tbody>
                            {entries.into_iter().rev().map(|e| view! {
                                <tr title=e.id.clone()>
                                    <td class="nowrap">{when(e.when)}</td>
                                    <td><strong>{e.kind}</strong></td>
                                    <td>{e.values.into_iter().map(|v| view! {
                                        <span class="pair"><span class="key">{v.key}</span>"="{show(&v.value)}</span>
                                    }).collect_view()}</td>
                                </tr>
                            }).collect_view()}
                        </tbody>
                    </table>
                }.into_any(),
            }}
        </section>
    }
}

impl api::FormSchema {
    fn kind_named(&self, name: &str) -> Option<&api::KindForm> {
        self.kinds.iter().find(|k| k.name == name)
    }
}

#[component]
fn State(ledger: api::Ledger) -> impl IntoView {
    let id = ledger.id.clone();
    let path = RwSignal::new(String::new());
    let asked = RwSignal::new(0u32);
    let state = LocalResource::new(move || {
        asked.track();
        let url = format!("/api/{id}/state?path={}", encode(&path.get_untracked()));
        async move { api::get::<Value>(&url).await }
    });
    view! {
        <section class="panel">
            <form class="row" on:submit=move |e| { e.prevent_default(); asked.update(|n| *n += 1); }>
                <label class="grow">"Path"
                    <input placeholder="the whole state, or e.g. balances.ana" prop:value=move || path.get() on:input=move |e| path.set(event_target_value(&e))/>
                </label>
                <button type="submit">"Read"</button>
            </form>
            {move || match state.get() {
                None => view! { <p class="muted">"Reading…"</p> }.into_any(),
                Some(Err(err)) => view! { <p class="error">{err}</p> }.into_any(),
                Some(Ok(Value::Null)) => view! { <p class="muted">"Nothing there yet."</p> }.into_any(),
                Some(Ok(value)) => view! { <pre class="json">{serde_json::to_string_pretty(&value).unwrap_or_default()}</pre> }.into_any(),
            }}
        </section>
    }
}

/// What's being done to the state module.
#[derive(Clone, Copy, PartialEq)]
enum Doing {
    Nothing,
    Source,
    Ask,
    Template,
}

#[component]
fn StateModule(detail: api::LedgerDetail, reload: RwSignal<u32>) -> impl IntoView {
    let info = LocalResource::new(|| api::get::<api::Info>("/app/api/info"));
    let templates = move || {
        info.get()
            .and_then(Result::ok)
            .map(|i| i.templates)
            .unwrap_or_default()
    };
    let models = move || info.get().and_then(Result::ok).is_some_and(|i| i.models);
    let ledger = detail.ledger.clone();
    let id = StoredValue::new(ledger.id.clone());
    let doing = RwSignal::new(Doing::Nothing);
    let source = RwSignal::new(String::new());
    let ask = RwSignal::new(String::new());
    let template = RwSignal::new("counter".to_string());
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let job = RwSignal::new(None::<String>);
    let has_source = detail.source;

    let edit = move |_| {
        error.set(None);
        spawn_local(async move {
            let url = format!("/app/api/ledgers/{}/modules/state/source", id.get_value());
            match api::get_text(&url).await {
                Ok(text) => {
                    source.set(text);
                    doing.set(Doing::Source);
                }
                Err(err) => error.set(Some(err)),
            }
        });
    };
    // runs another build of the state module, from what `from` says
    let rebuild = move |from: Value| {
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let url = format!("/app/api/ledgers/{}/modules/state", id.get_value());
            match api::put::<Value>(&url, &json!({ "from": from })).await {
                Ok(_) => {
                    doing.set(Doing::Nothing);
                    reload.update(|n| *n += 1);
                }
                Err(err) => error.set(Some(err)),
            }
            busy.set(false);
        });
    };
    let start_job = move |_| {
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let ledger = id.get_value();
            let from = if has_source {
                json!({ "ledger": ledger })
            } else {
                Value::Null
            };
            let body = json!({
                "kind": "state",
                "ask": ask.get_untracked(),
                "from": from,
                "target": { "state": ledger },
            });
            match api::post::<Value>("/app/api/jobs", &body).await {
                Ok(started) => job.set(started["id"].as_str().map(String::from)),
                Err(err) => error.set(Some(err)),
            }
            busy.set(false);
        });
    };

    let actions = move || {
        match doing.get() {
        Doing::Nothing => ().into_any(),
        Doing::Source => view! {
            <textarea class="code" rows="24" spellcheck="false" prop:value=move || source.get() on:input=move |e| source.set(event_target_value(&e))></textarea>
            <p><button disabled=move || busy.get() on:click=move |_| rebuild(json!({ "source": source.get_untracked() }))>"Compile and run it"</button></p>
        }.into_any(),
        Doing::Ask => view! {
            <label>"What should change?"
                <textarea rows="4" prop:value=move || ask.get() on:input=move |e| ask.set(event_target_value(&e))></textarea>
            </label>
            <p><button disabled=move || busy.get() || job.get().is_some() on:click=start_job>"Write it"</button></p>
        }.into_any(),
        Doing::Template => view! {
            <div class="row">
                <select on:change=move |e| template.set(event_target_value(&e))>
                    {templates().into_iter().map(|t| view! { <option value=t.id>{t.name}</option> }).collect_view()}
                </select>
                <button disabled=move || busy.get() on:click=move |_| rebuild(json!({ "template": template.get_untracked() }))>"Run it"</button>
            </div>
        }.into_any(),
    }
    };

    view! {
        <section class="panel">
            <p class="muted small">"A new build of the state module rebuilds the state from every entry. Entries it now skips are reported."</p>
            <article class="module">
                <header>
                    <h3>"Its state module"</h3>
                    <span class="mono muted small" title=ledger.state.clone()>"module "{short(&ledger.state)}</span>
                </header>
                <div class="row">
                    {has_source.then(|| view! { <button class="plain" on:click=edit>"Edit its source"</button> })}
                    <Show when=models>
                        <button class="plain" on:click=move |_| doing.set(Doing::Ask)>"Change it with a model"</button>
                    </Show>
                    <button class="plain" on:click=move |_| doing.set(Doing::Template)>"Replace with a template"</button>
                </div>
                {actions}
            </article>
            <Problem error=error/>
            <JobProgress id=job done=Callback::new(move |_| { job.set(None); doing.set(Doing::Nothing); reload.update(|n| *n += 1); })/>
        </section>
    }
}

fn confirm(question: &str) -> bool {
    web_sys::window()
        .and_then(|w| w.confirm_with_message(question).ok())
        .unwrap_or(false)
}

#[component]
fn Settings(ledger: api::Ledger, reload: RwSignal<u32>) -> impl IntoView {
    let id = StoredValue::new(ledger.id.clone());
    let name = RwSignal::new(ledger.name.clone());
    let rule = RwSignal::new(ledger.rule.clone());
    let members = RwSignal::new(ledger.members.clone());
    let error = RwSignal::new(None::<String>);
    let note = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let navigate = use_navigate();

    let save = move |e: leptos::ev::SubmitEvent| {
        e.prevent_default();
        busy.set(true);
        error.set(None);
        note.set(None);
        spawn_local(async move {
            let body = json!({
                "name": name.get_untracked(),
                "rule": rule.get_untracked(),
                "members": members.get_untracked(),
            });
            match api::put::<Value>(&format!("/api/{}/config", id.get_value()), &body).await {
                Ok(done) => {
                    let rejected = done["rejected"].as_array().map_or(0, Vec::len);
                    note.set(Some(match rejected {
                        0 => "Saved.".to_string(),
                        n => format!("Saved: {n} entries aren't in effect under it."),
                    }));
                    reload.update(|n| *n += 1);
                }
                Err(err) => error.set(Some(err)),
            }
            busy.set(false);
        });
    };
    let remove = move |_| {
        if !confirm(
            "Delete this ledger, its entries, states and views? Its other members keep their copies.",
        ) {
            return;
        }
        let navigate = navigate.clone();
        spawn_local(async move {
            match api::delete(&format!("/api/{}", id.get_value())).await {
                Ok(()) => navigate("/app", Default::default()),
                Err(err) => error.set(Some(err)),
            }
        });
    };
    view! {
        <section class="panel">
            <form class="stack" on:submit=save>
                <label>"Name"<input prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/></label>
                <label>"Rule"
                    <input class="mono" prop:value=move || rule.get() on:input=move |e| rule.set(event_target_value(&e))/>
                    <small class="muted">"A CEL expression saying who may write what; "<code>"true"</code>" lets members write anything."</small>
                </label>
                <fieldset>
                    <legend>"Members"</legend>
                    <p class="muted small">"Peers that hold the ledger and may write to it: the Rigatonn apps, other servers. Add one by its node id, which the app shows."</p>
                    {move || members.get().into_iter().enumerate().map(|(n, m)| {
                        let leader = m.key == ledger.leader;
                        view! {
                            <div class="row">
                                <input class="mono grow" placeholder="node id" prop:value=m.key.clone() disabled=leader
                                    on:change=move |e| members.update(|ms| ms[n].key = event_target_value(&e))/>
                                <input placeholder="name" prop:value=m.name.clone()
                                    on:change=move |e| members.update(|ms| ms[n].name = event_target_value(&e))/>
                                {if leader {
                                    view! { <span class="muted small">"this service, which leads it"</span> }.into_any()
                                } else {
                                    view! { <button type="button" class="plain danger" on:click=move |_| members.update(|ms| { ms.remove(n); })>"Remove"</button> }.into_any()
                                }}
                            </div>
                        }
                    }).collect_view()}
                    <button type="button" class="plain" on:click=move |_| members.update(|ms| ms.push(api::Member { key: String::new(), name: String::new() }))>"+ member"</button>
                </fieldset>
                {move || note.get().map(|n| view! { <p class="success">{n}</p> })}
                <Problem error=error/>
                <button type="submit" disabled=move || busy.get()>"Save"</button>
            </form>
        </section>
        <section class="panel danger-zone">
            <h2>"Delete the ledger"</h2>
            <p class="muted">"It goes from this service, with its views. Its other members keep their copies."</p>
            <button class="danger" on:click=remove>"Delete it"</button>
        </section>
    }
}

#[component]
fn Api(detail: api::LedgerDetail) -> impl IntoView {
    let url = detail.api.clone();
    let snippets = format!(
        "# its state (at a path: optional)\n\
         curl -H \"Authorization: Bearer $KEY\" '{url}/state?path='\n\n\
         # its latest entries\n\
         curl -H \"Authorization: Bearer $KEY\" '{url}/entries?last=20'\n\n\
         # an entry, which its state module must take\n\
         curl -H \"Authorization: Bearer $KEY\" -H 'Content-Type: application/json' \\\n  \
         -d '{{\"kind\": \"...\", \"data\": {{}}}}' '{url}/entry'\n\n\
         # another build of its state module (its wasm)\n\
         curl -X PUT -H \"Authorization: Bearer $KEY\" --data-binary @state.wasm '{url}/modules/state'"
    );
    let usage = detail.usage.clone();
    let fuel = usage.get("fuel").copied().unwrap_or(0);
    let view_fuel = usage.get("view_fuel").copied().unwrap_or(0);
    view! {
        <section class="panel">
            <p class="muted">"Make a key in "<a href="/app/keys">"API keys"</a>", then:"</p>
            <pre>{snippets}</pre>
        </section>
        <section class="panel">
            <h2>"This month"</h2>
            <p class="muted">
                {format!("{:.3}", fuel as f64 / 1e9)}" billion fuel burned by its state module, "
                {format!("{:.3}", view_fuel as f64 / 1e9)}" by its views. "
                <a href="/app/usage">"What it costs"</a>
            </p>
        </section>
    }
}
