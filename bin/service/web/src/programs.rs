//! A ledger's programs, as the admin app has them: the files of its state module, schema, views
//! and reports on one side, the one picked in an editor, and the conversation with the agent
//! that edits them all beside them. What's typed is kept as it's typed; publishing compiles what
//! changed and has every member run it.

use crate::{Problem, api};
use gloo_timers::future::TimeoutFuture;
use leptos::{prelude::*, task::spawn_local};
use serde_json::{Value, json};

/// How long typing pauses before what's typed is kept.
const KEEP_AFTER_MS: u32 = 700;
/// How often the conversation is asked after while the agent answers.
const FOLLOW_MS: u32 = 1500;

#[component]
pub fn Programs(ledger: api::Ledger, reload: RwSignal<u32>) -> impl IntoView {
    let info = LocalResource::new(|| api::get::<api::Info>("/app/api/info"));
    let models = move || info.get().and_then(Result::ok).is_some_and(|i| i.models);
    let base = StoredValue::new(format!("/app/api/ledgers/{}/programs", ledger.id));
    let programs = RwSignal::new(None::<api::Programs>);
    let picked = RwSignal::new("state.rs".to_string());
    // what the editor shows, which is kept a moment after typing stops
    let typed = RwSignal::new(String::new());
    let typing = RwSignal::new(0u32);
    let said = RwSignal::new(String::new());
    let new_kind = RwSignal::new("view".to_string());
    let new_name = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);

    // the files as the service has them; the editor takes the picked one's when `refresh`
    let load = move |refresh: bool| {
        spawn_local(async move {
            match api::get::<api::Programs>(&base.get_value()).await {
                Ok(found) => {
                    let names: Vec<String> = found.files.iter().map(|f| f.name.clone()).collect();
                    if !names.contains(&picked.get_untracked())
                        && let Some(first) = names.first()
                    {
                        picked.set(first.clone());
                    }
                    if refresh {
                        let text = found
                            .files
                            .iter()
                            .find(|f| f.name == picked.get_untracked())
                            .map(|f| f.text.clone())
                            .unwrap_or_default();
                        typed.set(text);
                    }
                    programs.set(Some(found));
                }
                Err(err) => error.set(Some(err)),
            }
        });
    };
    // asks after the agent until it's done, the editor following what it writes
    let follow = move || {
        spawn_local(async move {
            loop {
                TimeoutFuture::new(FOLLOW_MS).await;
                let Ok(found) = api::get::<api::Programs>(&base.get_value()).await else {
                    break;
                };
                let answering = found.busy;
                if let Some(file) = found
                    .files
                    .iter()
                    .find(|f| f.name == picked.get_untracked())
                {
                    typed.set(file.text.clone());
                }
                programs.set(Some(found));
                if !answering {
                    break;
                }
            }
        });
    };
    load(true);
    Effect::new(move |followed: Option<bool>| {
        let answering = programs.with(|p| p.as_ref().is_some_and(|p| p.busy));
        if answering && followed != Some(true) {
            follow();
        }
        answering
    });

    let file_url = move |file: &str| format!("{}/files/{}", base.get_value(), crate::encode(file));
    // keeps what's typed in the picked file now
    let keep = move || async move {
        let file = picked.get_untracked();
        let text = typed.get_untracked();
        let unchanged = programs.with_untracked(|p| {
            p.as_ref()
                .and_then(|p| p.files.iter().find(|f| f.name == file))
                .is_some_and(|f| f.text == text)
        });
        if unchanged {
            return Ok(());
        }
        api::put::<Value>(&file_url(&file), &json!({ "text": text })).await?;
        programs.update(|p| {
            if let Some(f) = p
                .as_mut()
                .and_then(|p| p.files.iter_mut().find(|f| f.name == file))
            {
                f.text = text;
                f.published = false;
            }
        });
        Ok::<_, String>(())
    };
    let on_type = move |text: String| {
        typed.set(text);
        typing.update(|n| *n += 1);
        let now = typing.get_untracked();
        spawn_local(async move {
            TimeoutFuture::new(KEEP_AFTER_MS).await;
            if typing.get_untracked() == now
                && let Err(err) = keep().await
            {
                error.set(Some(err));
            }
        });
    };
    let pick = move |file: String| {
        spawn_local(async move {
            if let Err(err) = keep().await {
                error.set(Some(err));
                return;
            }
            let text = programs.with_untracked(|p| {
                p.as_ref()
                    .and_then(|p| p.files.iter().find(|f| f.name == file))
                    .map(|f| f.text.clone())
                    .unwrap_or_default()
            });
            picked.set(file);
            typed.set(text);
        });
    };
    // does `act` once what's typed is kept, then takes the files again
    let then = move |act: &'static str| {
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let done = match keep().await {
                Err(err) => Err(err),
                Ok(()) => match act {
                    "publish" => {
                        api::post::<Value>(&format!("{}/publish", base.get_value()), &json!({}))
                            .await
                            .map(|_| reload.update(|n| *n += 1))
                    }
                    "discard" => {
                        api::post::<Value>(&format!("{}/discard", base.get_value()), &json!({}))
                            .await
                            .map(|_| ())
                    }
                    "delete" => api::delete(&file_url(&picked.get_untracked())).await,
                    _ => {
                        let body = json!({ "said": said.get_untracked() });
                        api::post::<Value>(&format!("{}/chat", base.get_value()), &body)
                            .await
                            .map(|_| said.set(String::new()))
                    }
                },
            };
            if let Err(err) = done {
                error.set(Some(err));
            }
            busy.set(false);
            load(true);
        });
    };
    let add = move |e: leptos::ev::SubmitEvent| {
        e.prevent_default();
        let name = new_name
            .get_untracked()
            .trim()
            .to_lowercase()
            .replace([' ', '-'], "_");
        let file = match new_kind.get_untracked().as_str() {
            "schema" => "schema.rs".to_string(),
            kind => format!("{kind}_{name}.rs"),
        };
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            match keep().await {
                Err(err) => error.set(Some(err)),
                Ok(()) => match api::put::<Value>(&file_url(&file), &json!({})).await {
                    Ok(_) => {
                        new_name.set(String::new());
                        picked.set(file);
                        load(true);
                    }
                    Err(err) => error.set(Some(err)),
                },
            }
            busy.set(false);
        });
    };
    let forget = move |_| {
        spawn_local(async move {
            match api::delete(&format!("{}/chat", base.get_value())).await {
                Ok(()) => load(false),
                Err(err) => error.set(Some(err)),
            }
        });
    };

    let stop = move |_| {
        spawn_local(async move {
            if let Err(err) =
                api::post::<Value>(&format!("{}/chat/stop", base.get_value()), &json!({})).await
            {
                error.set(Some(err));
            }
        });
    };

    let answering = move || programs.with(|p| p.as_ref().is_some_and(|p| p.busy));
    let leads = move || programs.with(|p| p.as_ref().is_some_and(|p| p.leads));
    let files = move || programs.with(|p| p.as_ref().map(|p| p.files.clone()).unwrap_or_default());

    view! {
        <section class="programs">
            <aside class="files panel">
                <ul>
                    {move || files().into_iter().map(|file| {
                        let name = file.name.clone();
                        let on = file.name.clone();
                        view! {
                            <li>
                                <button class="plain mono" class:on=move || picked.get() == on
                                    on:click=move |_| pick(name.clone())>
                                    {file.name.clone()}
                                    {(!file.published).then(|| view! { <span class="changed" title="not published as it is">" •"</span> })}
                                </button>
                            </li>
                        }
                    }).collect_view()}
                </ul>
                <form class="stack" on:submit=add>
                    <select on:change=move |e| new_kind.set(event_target_value(&e))>
                        <option value="view">"A view"</option>
                        <option value="report">"A report"</option>
                        <option value="schema">"The schema"</option>
                    </select>
                    <Show when=move || new_kind.get() != "schema">
                        <input placeholder="its name" prop:value=move || new_name.get() on:input=move |e| new_name.set(event_target_value(&e))/>
                    </Show>
                    <button type="submit" class="plain" disabled=move || busy.get()>"Add it"</button>
                </form>
            </aside>
            <div class="editor">
                {move || programs.with(|p| p.as_ref().and_then(|p| p.note.clone())).map(|n| view! { <p class="muted small">{n}</p> })}
                <textarea class="code" rows="30" spellcheck="false"
                    prop:readonly=move || answering() || !leads()
                    prop:value=move || typed.get()
                    on:input=move |e| on_type(event_target_value(&e))></textarea>
                <div class="row">
                    <button disabled=move || busy.get() || answering() || !leads() on:click=move |_| then("publish")>
                        {move || if programs.with(|p| p.as_ref().is_some_and(|p| p.publishing)) { "Publishing…" } else { "Publish" }}
                    </button>
                    <button class="plain" disabled=move || busy.get() || answering()
                        on:click=move |_| if crate::ledger::confirm("Put every file back as it's published?") { then("discard") }>"Discard changes"</button>
                    <Show when=move || picked.get() != "state.rs">
                        <button class="plain" disabled=move || busy.get() || answering()
                            on:click=move |_| if crate::ledger::confirm(&format!("Delete {}?", picked.get_untracked())) { then("delete") }>"Delete this file"</button>
                    </Show>
                </div>
                <Show when=move || !leads()>
                    <p class="muted small">"This service doesn't lead the ledger: its leader publishes its programs."</p>
                </Show>
                {move || programs.with(|p| p.as_ref().and_then(|p| p.published.clone())).map(|done| match done {
                    Ok(done) => view! { <p class="success">{done}" To use it on a phone, see the Phone tab."</p> }.into_any(),
                    Err(why) => view! { <pre class="error">{why}</pre> }.into_any(),
                })}
                <Problem error=error/>
            </div>
            <aside class="chat panel">
                <h3>"Agent"</h3>
                <Show when=models fallback=|| view! { <p class="muted small">"This service has no agent: it has no model to work with."</p> }>
                    <p class="muted small">"It reads and edits the ledger's files, and compiles them; you publish them. It's charged by the token."</p>
                </Show>
                <ol class="steps">
                    {move || programs.with(|p| p.as_ref().map(|p| p.chat.clone()).unwrap_or_default()).into_iter().map(|line| {
                        view! { <li class=line.kind>{line.text}</li> }
                    }).collect_view()}
                </ol>
                <Show when=answering>
                    <p class="muted working">"It's working…"</p>
                </Show>
                <textarea rows="4" placeholder="Keep the expenses of a shared flat, by month and by who paid…"
                    prop:disabled=move || answering() || !leads()
                    prop:value=move || said.get() on:input=move |e| said.set(event_target_value(&e))></textarea>
                <div class="row">
                    <button disabled=move || busy.get() || answering() || !leads() || !models() on:click=move |_| then("ask")>"Send"</button>
                    <Show when=answering>
                        <button class="plain" on:click=stop>"Stop"</button>
                    </Show>
                    <Show when=move || programs.with(|p| p.as_ref().is_some_and(|p| !p.chat.is_empty()))>
                        <button class="plain" disabled=answering on:click=forget>"Start over"</button>
                    </Show>
                </div>
            </aside>
        </section>
    }
}
