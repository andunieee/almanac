//! Taking a ledger elsewhere: its files, to edit and push with the CLI, and handing it over to a
//! peer of the user's own (a computer at home), which keeps it running, with everything it holds,
//! for free, once it leads it and the service lets it go.

use crate::{Problem, api};
use leptos::{prelude::*, task::spawn_local};
use serde_json::{Value, json};

#[component]
pub fn Home(ledger: api::Ledger, reload: RwSignal<u32>) -> impl IntoView {
    let node = LocalResource::new(|| api::get::<Value>("/api/node"));
    let key = RwSignal::new(String::new());
    let name = RwSignal::new("home".to_string());
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let ledger = StoredValue::new(ledger);
    let id = ledger.with_value(|l| l.id.clone());
    let offered = ledger.with_value(|l| l.offered_to.clone());

    let offer = move |e: leptos::ev::SubmitEvent| {
        e.prevent_default();
        error.set(None);
        let key = key.get_untracked().trim().to_lowercase();
        if key.len() != 64 || !key.chars().all(|c| c.is_ascii_hexdigit()) {
            error.set(Some(
                "That isn't a peer id: `rig id` prints it, 64 characters.".into(),
            ));
            return;
        }
        let mut members = ledger.with_value(|l| l.members.clone());
        if !members.iter().any(|m| m.key == key) {
            members.push(api::Member {
                key: key.clone(),
                name: name.get_untracked().trim().to_string(),
            });
        }
        let body = json!({ "members": members, "leader": key });
        let url = format!("/api/{}/config", ledger.with_value(|l| l.id.clone()));
        busy.set(true);
        spawn_local(async move {
            match api::put::<Value>(&url, &body).await {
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
                <li>"On that computer, with the Rigatonn CLI, see its id: "<pre class="mono">"rig id"</pre></li>
                <li>
                    <form class="row" on:submit=offer>
                        <label class="grow">"Its id"
                            <input class="mono" placeholder="64 characters" prop:value=move || key.get() on:input=move |e| key.set(event_target_value(&e))/>
                        </label>
                        <label>"Its name"
                            <input prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/>
                        </label>
                        <button type="submit" disabled=move || busy.get() || !leads>"Make it a member, and offer it the lead"</button>
                    </form>
                    <Problem error=error/>
                    {offered.map(|to| view! { <p class="muted small">"Offered to "<span class="mono">{to}</span>"."</p> })}
                </li>
                <li>"On it, have the ledger, take the lead, and tell the service:"
                    <pre class="mono">{move || format!(
                        "rig join --peer {t}\nrig --ledger {id} take-over\nrig --ledger {id} sync --peer {t}",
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
