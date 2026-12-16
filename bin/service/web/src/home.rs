//! Taking a ledger elsewhere: its files, to edit and push with the CLI, and handing it over to a
//! peer of the user's own (a computer at home), which keeps it running, with everything it holds,
//! for free, once it leads it and the service lets it go.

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
    let offered = ledger.with_value(|l| l.offered_to.clone());
    let others: Vec<api::Member> = ledger.with_value(|l| {
        l.members
            .iter()
            .filter(|m| m.key != l.leader)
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
    let offer = move |key: String| {
        error.set(None);
        let url = format!("/api/{}/config", ledger.with_value(|l| l.id.clone()));
        busy.set(true);
        spawn_local(async move {
            match api::put::<Value>(&url, &json!({ "leader": key })).await {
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
                " (who may write what) and "<code>"dictation.toml"</code>". Edit them, and push them back with the \
                Rigatonn CLI, as the leader: "<code>"rig push"</code>"."</p>
            <a class="button" href=format!("/app/api/ledgers/{id}/export") download="">"Download its files"</a>
        </section>
        <section class="panel">
            <h2>"Keep it running at home"</h2>
            <p>"A ledger runs on any of its members, and its leader is who changes it. A computer of yours that \
                leads it keeps it, with all its entries, at no cost: the service can let it go then, \
                and your apps sync with it instead."</p>
            {(!leads).then(|| view! {
                <p class="muted">"The service doesn't lead this ledger, so it can't hand it over."</p>
            })}
            <ol class="stack">
                <li>
                    "Make an invite, used once, and use it on that computer, with the Rigatonn CLI:"
                    <button type="button" on:click=make_invite disabled=move || busy.get() || !leads>"Make an invite"</button>
                    {move || invite.get().map(|code| view! {
                        <pre class="mono">{format!("rig join {code}")}</pre>
                    })}
                </li>
                <li>"Once it's a member, offer it the lead:"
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
                                                on:click=move |_| offer(key.clone())>"Offer it the lead"</button>
                                        </li>
                                    }
                                }).collect_view()}
                            </ul>
                        }.into_any()
                    }}
                    <Problem error=error/>
                    {offered.map(|to| view! { <p class="muted small">"Offered to "<span class="mono">{to}</span>"."</p> })}
                </li>
                <li>"On it, take the lead, and tell the service:"
                    <pre class="mono">{move || format!(
                        "rig --ledger {id} take-over\nrig --ledger {id} sync --peer {t}",
                        t = ticket(),
                        id = ledger.with_value(|l| l.id.clone()),
                    )}</pre>
                </li>
                <li>"Once it leads, delete the ledger here, in Settings: it stays on your computer, and on its other \
                    members' devices. From then on, run "<code>"rig export"</code>" and "<code>"rig push"</code>
                    " there to change it."</li>
            </ol>
        </section>
    }
}
