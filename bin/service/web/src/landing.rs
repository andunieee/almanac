//! The landing page: what the service is, how it works, the state modules to start from, and
//! what it costs.

use crate::{api, dollars};
use leptos::prelude::*;

#[component]
pub fn Landing() -> impl IntoView {
    let info = LocalResource::new(|| api::get::<api::Info>("/app/api/info"));
    let signed_in =
        LocalResource::new(|| async { api::get::<api::User>("/app/api/me").await.is_ok() });
    let info = move || info.get().and_then(Result::ok);
    view! {
        <header class="topbar">
            <a class="brand" href="/">"rigatonn"<span>" hosted"</span></a>
            <nav>
                <a href="#how">"How it works"</a>
                <a href="#pricing">"Pricing"</a>
                <a href="#api">"API"</a>
                {move || if signed_in.get().unwrap_or(false) {
                    view! { <a class="button" href="/app">"Dashboard"</a> }.into_any()
                } else {
                    view! {
                        <a href="/login">"Sign in"</a>
                        <a class="button" href="/signup">"Get started"</a>
                    }.into_any()
                }}
            </nav>
        </header>
        <main class="landing">
            <section class="hero">
                <h1>"Ledgers that compute, kept for you."</h1>
                <p class="lead">
                    "A Rigatonn ledger is a log of signed entries its members share, and "
                    "state modules that turn them into a state everyone agrees on. This service is "
                    "a peer that holds your ledgers, runs their state modules and syncs them with your "
                    "apps, around the clock."
                </p>
                <p class="actions">
                    <a class="button big" href="/signup">"Make a ledger"</a>
                    <a class="button big plain" href="#how">"See how"</a>
                </p>
            </section>

            <section class="features">
                <article>
                    <h3>"State modules in Rust"</h3>
                    <p>
                        "Start from a template or paste your own source, then write its views "
                        "and reports with a model that edits the files beside you and compiles "
                        "them before you publish."
                    </p>
                </article>
                <article>
                    <h3>"A peer, not a silo"</h3>
                    <p>
                        "Every member keeps a full copy and checks every signature. The service is "
                        "one more member: always on, so your apps sync even when they're apart."
                    </p>
                </article>
                <article>
                    <h3>"Views and an API"</h3>
                    <p>
                        "Publish what a ledger holds as pages anyone (or anyone with the link) "
                        "can open, and reach your ledgers over HTTP with keys you scope."
                    </p>
                </article>
            </section>

            <section id="how" class="how">
                <h2>"How it works"</h2>
                <ol>
                    <li>
                        <strong>"Make a ledger."</strong>
                        " Pick the state module it runs: every entry goes through it, in the order "
                        "events happened, and builds its state."
                    </li>
                    <li>
                        <strong>"Add entries."</strong>
                        " From the dashboard, the API, or the Rigatonn apps once you make them "
                        "members. A state module skips what's wrong, so the state stays right."
                    </li>
                    <li>
                        <strong>"Read the state."</strong>
                        " Browse it here, query it over HTTP, or publish a view of it."
                    </li>
                </ol>
            </section>

            <section class="templates">
                <h2>"State modules to start from"</h2>
                <div class="cards">
                    {move || info().map(|info| info.templates.into_iter().map(|t| view! {
                        <article class="card">
                            <h3>{t.name}</h3>
                            <p class="muted">{t.description}</p>
                        </article>
                    }).collect_view())}
                </div>
            </section>

            <section id="pricing" class="pricing">
                <h2>"Pricing"</h2>
                <p class="muted">
                    "Pay for what your ledgers use, by the month. You set the most you'll spend; "
                    "past it, what costs more waits until you raise it."
                </p>
                {move || info().map(|info| {
                    let p = info.prices;
                    view! {
                        <table class="prices">
                            <tbody>
                                <tr><td>"Compute (state modules and views)"</td><td>{dollars(p.compute)}" per billion fuel"</td></tr>
                                <tr><td>"States kept"</td><td>{dollars(p.state)}" per GB-month"</td></tr>
                                <tr><td>"Entries kept"</td><td>{dollars(p.log)}" per GB-month"</td></tr>
                                <tr><td>"Compiling a state module or view"</td><td>{dollars(p.compile)}" each"</td></tr>
                                <tr><td>"Models writing for you"</td><td>{dollars(p.llm_input)}" / "{dollars(p.llm_output)}" per million tokens in / out"</td></tr>
                                <tr class="free"><td>"Every month"</td><td>{dollars(p.free)}" free"</td></tr>
                            </tbody>
                        </table>
                        <p class="muted small">
                            "Fuel is what a module burns running: about one unit per wasm "
                            "instruction. A typical entry takes a few thousand."
                        </p>
                    }
                })}
            </section>

            <section id="api" class="api">
                <h2>"The API"</h2>
                <p class="muted">"Everything the dashboard does with a ledger, over HTTP, with a key from it:"</p>
                <pre>{move || {
                    let url = info().map(|i| i.public_url).unwrap_or_default();
                    format!(
                        "curl -H 'Authorization: Bearer <key>' {url}/api/ledgers\n\
                         curl -H 'Authorization: Bearer <key>' {url}/api/<ledger>/state?path=total\n\
                         curl -H 'Authorization: Bearer <key>' -H 'Content-Type: application/json' \\\n  \
                         -d '{{\"kind\": \"expense\", \"data\": {{\"amount\": 1200, \"paid_by\": \"ana\"}}}}' \\\n  \
                         {url}/api/<ledger>/entry"
                    )
                }}</pre>
            </section>
        </main>
    }
}
