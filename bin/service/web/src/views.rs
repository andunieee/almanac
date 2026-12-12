//! The user's views: pages at `/v/<id>` publishing what a ledger holds. The query view browses
//! its state and entries; a ledger may name views of its own, which its leader keeps; a model
//! writes others from what the user describes.

use crate::{Problem, api, copy, job::JobProgress, origin, shell::Shell};
use leptos::{prelude::*, task::spawn_local};
use serde_json::{Value, json};

#[component]
pub fn Views() -> impl IntoView {
    let reload = RwSignal::new(0u32);
    let views = LocalResource::new(move || {
        reload.track();
        api::get::<Vec<api::View>>("/app/api/views")
    });
    let ledgers = LocalResource::new(|| api::get::<Vec<api::Ledger>>("/api/ledgers"));
    let info = LocalResource::new(|| api::get::<api::Info>("/app/api/info"));
    let models = move || info.get().and_then(Result::ok).is_some_and(|i| i.models);
    let ledger_name = move |id: &str| {
        ledgers
            .get()
            .and_then(Result::ok)
            .and_then(|ls| ls.into_iter().find(|l| l.id == id).map(|l| l.name))
            .unwrap_or_else(|| crate::short(id))
    };

    let address = RwSignal::new(String::new());
    let ledger = RwSignal::new(String::new());
    let ask = RwSignal::new(String::new());
    let kind = RwSignal::new("query".to_string());
    // one of the ledger's views, for a view of that kind
    let ledger_view = RwSignal::new(String::new());
    let ledger_views = move || {
        ledgers
            .get()
            .and_then(Result::ok)
            .and_then(|ls| ls.into_iter().find(|l| l.id == ledger.get()))
            .map(|l| l.views)
            .unwrap_or_default()
    };
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let job = RwSignal::new(None::<String>);
    Effect::new(move |_| {
        if let Some(Ok(ledgers)) = ledgers.get()
            && ledger.get_untracked().is_empty()
            && let Some(first) = ledgers.first()
        {
            ledger.set(first.id.clone());
        }
    });

    let create = move |e: leptos::ev::SubmitEvent| {
        e.prevent_default();
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let result = if kind.get_untracked() != "model" {
                let of_ledger = (kind.get_untracked() == "ledger").then(|| ledger_view.get_untracked());
                let body = json!({
                    "id": address.get_untracked(),
                    "ledger": ledger.get_untracked(),
                    "ledger_view": of_ledger,
                    "access": "private",
                });
                api::put::<Value>("/app/api/views", &body)
                    .await
                    .map(|_| reload.update(|n| *n += 1))
            } else {
                let body = json!({
                    "kind": "view",
                    "ask": ask.get_untracked(),
                    "ledger": ledger.get_untracked(),
                    "view": address.get_untracked(),
                });
                api::post::<Value>("/app/api/jobs", &body)
                    .await
                    .map(|started| job.set(started["id"].as_str().map(String::from)))
            };
            if let Err(err) = result {
                error.set(Some(err));
            }
            busy.set(false);
        });
    };

    let change = move |view: api::View, access: Option<String>, enabled: Option<bool>| {
        spawn_local(async move {
            let body = json!({
                "id": view.id,
                "ledger": view.ledger,
                "title": view.title,
                "access": access.unwrap_or(view.access),
                "enabled": enabled.unwrap_or(view.enabled),
            });
            match api::put::<Value>("/app/api/views", &body).await {
                Ok(_) => reload.update(|n| *n += 1),
                Err(err) => error.set(Some(err)),
            }
        });
    };
    let new_link = move |id: String| {
        spawn_local(async move {
            match api::post::<Value>(&format!("/app/api/views/{id}/link"), &json!({})).await {
                Ok(_) => reload.update(|n| *n += 1),
                Err(err) => error.set(Some(err)),
            }
        });
    };
    let remove = move |id: String| {
        spawn_local(async move {
            match api::delete(&format!("/app/api/views/{id}")).await {
                Ok(()) => reload.update(|n| *n += 1),
                Err(err) => error.set(Some(err)),
            }
        });
    };

    view! {
        <Shell>
            <h1>"Views"</h1>
            <p class="muted">"Pages that publish what a ledger holds, at their own address: to you only, to anyone with their link, or to anyone. What they burn answering is on your bill."</p>
            {move || match views.get() {
                None => view! { <p class="muted">"Loading…"</p> }.into_any(),
                Some(Err(err)) => view! { <p class="error">{err}</p> }.into_any(),
                Some(Ok(views)) if views.is_empty() => view! { <p class="muted">"You have no views yet."</p> }.into_any(),
                Some(Ok(views)) => view! {
                    <div class="list">
                        {views.into_iter().map(|v| {
                            let page = match (&v.access[..], &v.link) {
                                ("link", Some(link)) => format!("{}/v/{}#{link}", origin(), v.id),
                                _ => format!("{}/v/{}", origin(), v.id),
                            };
                            let (v1, v2) = (v.clone(), v.clone());
                            let (id1, id2) = (v.id.clone(), v.id.clone());
                            let link = v.access == "link";
                            let copied = page.clone();
                            view! {
                                <article class="item">
                                    <header>
                                        <h3><a href=page.clone() target="_blank">"/v/"{v.id.clone()}</a></h3>
                                        <span class="muted small">
                                            {match &v.kind {
                                                api::ViewKind::Query => "query view".to_string(),
                                                api::ViewKind::Wasm(_) => "written by a model".to_string(),
                                                api::ViewKind::Ledger(name) => format!("its view {name}"),
                                            }}
                                            " of "{ledger_name(&v.ledger)}
                                        </span>
                                    </header>
                                    <div class="row">
                                        <label>"Open to"
                                            <select on:change=move |e| change(v1.clone(), Some(event_target_value(&e)), None)>
                                                {["private", "link", "public"].into_iter().map(|a| view! {
                                                    <option value=a selected=a == v.access>{match a { "private" => "only me", "link" => "anyone with the link", _ => "anyone" }}</option>
                                                }).collect_view()}
                                            </select>
                                        </label>
                                        <label class="check">
                                            <input type="checkbox" prop:checked=v.enabled on:change=move |e| change(v2.clone(), None, Some(event_target_checked(&e)))/>
                                            "Published"
                                        </label>
                                        <button class="plain" on:click=move |_| copy(&copied)>"Copy its link"</button>
                                        {link.then(|| view! { <button class="plain" on:click=move |_| new_link(id1.clone())>"New link"</button> })}
                                        <button class="plain danger" on:click=move |_| remove(id2.clone())>"Delete"</button>
                                    </div>
                                </article>
                            }
                        }).collect_view()}
                    </div>
                }.into_any(),
            }}
            <section class="panel">
                <h2>"New view"</h2>
                <form class="stack" on:submit=create>
                    <div class="row">
                        <label class="grow">"Address"
                            <span class="prefixed"><span class="muted">"/v/"</span>
                                <input placeholder="trip-costs" prop:value=move || address.get() on:input=move |e| address.set(event_target_value(&e))/>
                            </span>
                        </label>
                        <label>"Of the ledger"
                            <select on:change=move |e| ledger.set(event_target_value(&e))>
                                {move || ledgers.get().and_then(Result::ok).unwrap_or_default().into_iter().map(|l| {
                                    let selected = l.id == ledger.get_untracked();
                                    view! { <option value=l.id selected=selected>{l.name}</option> }
                                }).collect_view()}
                            </select>
                        </label>
                    </div>
                    <div class="row">
                        <label class="check"><input type="radio" name="kind" checked on:change=move |_| kind.set("query".into())/>"A query view: its state and entries, to browse"</label>
                        <Show when=move || !ledger_views().is_empty()>
                            <label class="check"><input type="radio" name="kind" on:change=move |_| kind.set("ledger".into())/>"One of the ledger's own views"</label>
                        </Show>
                        <Show when=models>
                            <label class="check"><input type="radio" name="kind" on:change=move |_| kind.set("model".into())/>"One a model writes"</label>
                        </Show>
                    </div>
                    <Show when=move || kind.get() == "ledger">
                        <label>"Which"
                            <select on:change=move |e| ledger_view.set(event_target_value(&e))>
                                <option value="">"Pick one"</option>
                                {move || ledger_views().into_iter().map(|name| {
                                    let selected = name == ledger_view.get_untracked();
                                    let label = name.clone();
                                    view! { <option value=name selected=selected>{label}</option> }
                                }).collect_view()}
                            </select>
                        </label>
                    </Show>
                    <Show when=move || kind.get() == "model">
                        <label>"What should it show?"
                            <textarea rows="4" placeholder="A monthly report of what each of us spent, by category, as a table and a bar chart."
                                prop:value=move || ask.get() on:input=move |e| ask.set(event_target_value(&e))></textarea>
                        </label>
                    </Show>
                    <Problem error=error/>
                    <button type="submit" disabled=move || busy.get() || job.get().is_some()>"Make it"</button>
                    <p class="muted small">"New views are open to you only, until you say otherwise."</p>
                </form>
                <JobProgress id=job done=Callback::new(move |_| { job.set(None); reload.update(|n| *n += 1); })/>
            </section>
        </Shell>
    }
}
