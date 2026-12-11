//! API keys: what programs reach the user's ledgers with, over HTTP.

use crate::{Problem, api, copy, shell::Shell, when};
use leptos::{prelude::*, task::spawn_local};
use serde_json::{Value, json};

#[component]
pub fn Keys() -> impl IntoView {
    let reload = RwSignal::new(0u32);
    let keys = LocalResource::new(move || {
        reload.track();
        api::get::<Vec<api::ApiKey>>("/app/api/keys")
    });
    let ledgers = LocalResource::new(|| api::get::<Vec<api::Ledger>>("/api/ledgers"));
    let name = RwSignal::new(String::new());
    let write = RwSignal::new(false);
    // the ledgers it reaches; empty is all of them
    let reaches = RwSignal::new(Vec::<String>::new());
    let made = RwSignal::new(None::<String>);
    let error = RwSignal::new(None::<String>);

    let create = move |e: leptos::ev::SubmitEvent| {
        e.prevent_default();
        error.set(None);
        spawn_local(async move {
            let picked = reaches.get_untracked();
            let body = json!({
                "name": name.get_untracked(),
                "write": write.get_untracked(),
                "ledgers": (!picked.is_empty()).then_some(picked),
            });
            match api::post::<Value>("/app/api/keys", &body).await {
                Ok(answer) => {
                    made.set(answer["key"].as_str().map(String::from));
                    name.set(String::new());
                    reload.update(|n| *n += 1);
                }
                Err(err) => error.set(Some(err)),
            }
        });
    };
    let remove = move |id: i64| {
        spawn_local(async move {
            match api::delete(&format!("/app/api/keys/{id}")).await {
                Ok(()) => reload.update(|n| *n += 1),
                Err(err) => error.set(Some(err)),
            }
        });
    };
    view! {
        <Shell>
            <h1>"API keys"</h1>
            <p class="muted">"Programs send one as "<code>"Authorization: Bearer <key>"</code>". A key reaches your ledgers, or only some, to read them or to change them too."</p>
            {move || made.get().map(|key| {
                let copied = key.clone();
                view! {
                    <section class="panel notice">
                        <p><strong>"Your new key. "</strong>"It's only shown now: keep it somewhere safe."</p>
                        <p class="row"><code class="mono">{key}</code><button class="plain" on:click=move |_| copy(&copied)>"Copy"</button></p>
                    </section>
                }
            })}
            {move || match keys.get() {
                None => view! { <p class="muted">"Loading…"</p> }.into_any(),
                Some(Err(err)) => view! { <p class="error">{err}</p> }.into_any(),
                Some(Ok(keys)) if keys.is_empty() => view! { <p class="muted">"No keys yet."</p> }.into_any(),
                Some(Ok(keys)) => view! {
                    <table>
                        <thead><tr><th>"Name"</th><th>"Key"</th><th>"Reaches"</th><th>"Made"</th><th></th></tr></thead>
                        <tbody>
                            {keys.into_iter().map(|k| {
                                let reaches = match &k.ledgers {
                                    None => "all your ledgers".to_string(),
                                    Some(ls) => format!("{} ledger{}", ls.len(), if ls.len() == 1 { "" } else { "s" }),
                                };
                                view! {
                                    <tr>
                                        <td>{k.name}</td>
                                        <td class="mono">{k.prefix}"…"</td>
                                        <td>{reaches}{if k.write { ", to change" } else { ", to read" }}</td>
                                        <td class="nowrap">{when(k.created)}</td>
                                        <td><button class="plain danger" on:click=move |_| remove(k.id)>"Delete"</button></td>
                                    </tr>
                                }
                            }).collect_view()}
                        </tbody>
                    </table>
                }.into_any(),
            }}
            <section class="panel">
                <h2>"New key"</h2>
                <form class="stack" on:submit=create>
                    <label>"Name"<input placeholder="the sync script" prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/></label>
                    <label class="check"><input type="checkbox" prop:checked=move || write.get() on:change=move |e| write.set(event_target_checked(&e))/>"It may add entries and change ledgers"</label>
                    <fieldset>
                        <legend>"It reaches"</legend>
                        <p class="muted small">"Every ledger of yours, unless you pick some. Only a key that reaches all of them and may change them can make new ledgers."</p>
                        {move || ledgers.get().and_then(Result::ok).unwrap_or_default().into_iter().map(|l| {
                            let id = l.id.clone();
                            let checked = reaches.get_untracked().contains(&l.id);
                            view! {
                                <label class="check">
                                    <input type="checkbox" prop:checked=checked on:change=move |e| {
                                        let on = event_target_checked(&e);
                                        reaches.update(|r| { r.retain(|x| *x != id); if on { r.push(id.clone()); } });
                                    }/>
                                    {l.name}
                                </label>
                            }
                        }).collect_view()}
                    </fieldset>
                    <Problem error=error/>
                    <button type="submit">"Make it"</button>
                </form>
            </section>
        </Shell>
    }
}
