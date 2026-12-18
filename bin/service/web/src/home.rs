//! Taking a ledger elsewhere: its files, to edit and apply with the CLI, and handing it over to a
//! peer of the user's own (a computer at home), which keeps it running, with everything it holds,
//! for free, once it's one of its leaders and the service lets it go.

use crate::{Problem, api};
use leptos::{prelude::*, task::spawn_local};
use serde_json::{Value, json};

#[component]
pub fn Home(ledger: api::Ledger, reload: RwSignal<u32>) -> impl IntoView {
    let node = LocalResource::new(|| api::get::<Value>("/api/node"));
    let invite = RwSignal::new(None::<String>);
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let ledger = StoredValue::new(ledger);
    let id = ledger.with_value(|l| l.id.clone());
    let others: Vec<api::Member> = ledger.with_value(|l| {
        l.members
            .iter()
            .filter(|m| m.role != "leader")
            .cloned()
            .collect()
    });

    let make_invite = move |_| {
        error.set(None);
        let url = format!("/api/{}/invite", ledger.with_value(|l| l.id.clone()));
        busy.set(true);
        spawn_local(async move {
            match api::post::<Value>(&url, &json!({})).await {
                Ok(made) => invite.set(made["invite"].as_str().map(String::from)),
                Err(err) => error.set(Some(err)),
            }
            busy.set(false);
        });
    };
    let make_leader = move |key: String| {
        error.set(None);
        let url = format!("/api/{}/config", ledger.with_value(|l| l.id.clone()));
        let mut members = ledger.with_value(|l| l.members.clone());
        members.iter_mut().filter(|m| m.key == key).for_each(|m| m.role = "leader".into());
        busy.set(true);
        spawn_local(async move {
            match api::put::<Value>(&url, &json!({ "members": members })).await {
                Ok(_) => reload.update(|n| *n += 1),
                Err(err) => error.set(Some(err)),
            }
            busy.set(false);
        });
    };

    let ticket = move || {
        node.get()
            .and_then(Result::ok)
            .and_then(|n| n["ticket"].as_str().map(String::from))
            .unwrap_or_else(|| "<the service's ticket>".into())
    };
    let leads = ledger.with_value(|l| l.leads);
    view! {
        <section class="panel">
            <h2>"Its files"</h2>
            <p>"Everything the ledger is made of, as a directory: its programs (their sources), "
                <code>"ledger.toml"</code>" (its name and members), "<code>"rule.cel"</code>
                " (who may write what) and "<code>"providers.toml"</code>". Edit them, and apply them with the \
                Almanac CLI, in their directory, as one of its leaders: "<code>"alm apply"</code>"."</p>
            <a class="button" href=format!("/app/api/ledgers/{id}/export") download="">"Download its files"</a>
        </section>
        <section class="panel">
            <h2>"Keep it running at home"</h2>
            <p>"A ledger runs on any of its members, and its leaders are who change it. A computer of yours \
                that leads it keeps it, with all its entries, at no cost: the service can let it go then, \
                and your apps sync with it instead."</p>
            {(!leads).then(|| view! {
                <p class="muted">"The service doesn't lead this ledger, so it can't hand it over."</p>
            })}
            <ol class="stack">
                <li>
                    "Make an invite, used once, and use it on that computer, with the Almanac CLI:"
                    <button type="button" on:click=make_invite disabled=move || busy.get() || !leads>"Make an invite"</button>
                    {move || invite.get().map(|code| view! {
                        <pre class="mono">{format!("alm join {code}")}</pre>
                    })}
                </li>
                <li>"Once it's a member, make it a leader:"
                    {if others.is_empty() {
                        view! { <p class="muted small">"No other member yet."</p> }.into_any()
                    } else {
                        view! {
                            <ul class="stack">
                                {others.into_iter().map(|member| {
                                    let key = member.key.clone();
                                    let label = if member.name.is_empty() {
                                        member.key[..12].to_string()
                                    } else {
                                        member.name.clone()
                                    };
                                    view! {
                                        <li class="row">
                                            <span class="grow">{label}</span>
                                            <button type="button" disabled=move || busy.get() || !leads
                                                on:click=move |_| make_leader(key.clone())>"Make it a leader"</button>
                                        </li>
                                    }
                                }).collect_view()}
                            </ul>
                        }.into_any()
                    }}
                    <Problem error=error/>
                </li>
                <li>"On it, sync with the service, to know it leads:"
                    <pre class="mono">{move || format!("alm peers add {t}\nalm sync", t = ticket())}</pre>
                </li>
                <li>"Once it leads, take the service out of the ledger's members there (in "<code>"ledger.toml"</code>
                    ", then "<code>"alm apply"</code>"), and delete the ledger here, in Settings: it stays on your \
                    computer, and on its other members' devices. From then on, change its files there, and "
                    <code>"alm apply"</code>" them."</li>
            </ol>
        </section>
    }
}
