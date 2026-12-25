//! The landing page: what the service is for, what it does, what people build with it, how it
//! works, and what it costs.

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
            <a class="brand" href="/">"almanac"<span>" hosted"</span></a>
            <nav>
                <a href="#uses">"Use cases"</a>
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
                <h1>"Build a system you can't find software for."</h1>
                <p class="tagline">"Build the database that builds your business."</p>
                <p class="lead">
                    "Your records are kept as they happened, and you decide what they mean: "
                    "how they're processed, how they're entered and how they're shown. When your "
                    "business changes, the system changes with it, and nothing you've recorded is lost."
                </p>
                <p class="actions">
                    <a class="button big" href="/signup">"Start building"</a>
                    <a class="button big plain" href="#uses">"See what people build"</a>
                    {move || info().and_then(|i| i.apk).map(|apk| view! {
                        <a class="button big plain" rel="external" href=apk download="almanac.apk">"Get the Android app"</a>
                    })}
                </p>
            </section>

            <section class="features">
                <article>
                    <h3>"Customizable"</h3>
                    <p>
                        "Full control over how your data is processed and displayed. Describe what "
                        "you need, and a model writes it with you, to run exactly your way."
                    </p>
                </article>
                <article>
                    <h3>"Never lose your data"</h3>
                    <p>
                        "Everything you record is saved forever. What changes is how it's "
                        "interpreted: fix a rule or add a report, and your whole history follows."
                    </p>
                </article>
                <article>
                    <h3>"Data entry made easy"</h3>
                    <p>
                        "Forms that know your fields, dates and records, on the computer or on the "
                        "phone, typed or dictated."
                    </p>
                </article>
                <article>
                    <h3>"See it any way you want"</h3>
                    <p>
                        "Tables, summaries, reports and pages to share: as many views of the same "
                        "data as you need, made when you need them."
                    </p>
                </article>
                <article>
                    <h3>"Local, cloud, or both"</h3>
                    <p>
                        "Run it on your own computers, here in the cloud, or both at once, kept in "
                        "sync. Take it home any time, and keep it running there at no cost."
                    </p>
                </article>
                <article>
                    <h3>"Future-proof data"</h3>
                    <p>
                        "Your records and your programs are yours, in open files you can export, "
                        "keep and run anywhere, long after you started."
                    </p>
                </article>
            </section>

            <section id="uses" class="uses">
                <h2>"Real-world enterprise applications"</h2>
                <p class="muted">"Systems that start from a template and grow into exactly what a business needs:"</p>
                <div class="cards">
                    <article class="card">
                        <h3>"Tenant control"</h3>
                        <p class="muted">"Buildings, units, leases, tenants, rents and repairs, for real-estate management."</p>
                    </article>
                    <article class="card">
                        <h3>"Cattle ranching"</h3>
                        <p class="muted">"Every animal's events, from birth to sale, with the products and the profits they bring."</p>
                    </article>
                    <article class="card">
                        <h3>"Veterinary clinics"</h3>
                        <p class="muted">"Customers and their animals: what has this dog been through, and what's due next."</p>
                    </article>
                    <article class="card">
                        <h3>"Agencies"</h3>
                        <p class="muted">"Many projects at once: the time spent and the work done on each, by whom, and what each one earns."</p>
                    </article>
                    <article class="card">
                        <h3>"Custom jewelry"</h3>
                        <p class="muted">"Each piece as a project, from the first sketch to delivery, and every customer's history with you."</p>
                    </article>
                    <article class="card">
                        <h3>"Dental clinics"</h3>
                        <p class="muted">"Patients, dentists, treatments, sessions and payments, each linked to all the others."</p>
                    </article>
                </div>
            </section>

            <section id="how" class="how">
                <h2>"How it works"</h2>
                <ol>
                    <li>
                        <strong>"Start from a template."</strong>
                        " Or describe your business, and build its system with a model that writes "
                        "the programs beside you."
                    </li>
                    <li>
                        <strong>"Record what happens."</strong>
                        " From the dashboard, the apps, or the API. Every record is kept, signed, "
                        "on every computer that shares it."
                    </li>
                    <li>
                        <strong>"See what it means."</strong>
                        " Browse it, report on it, publish views of it, and change how it's read "
                        "whenever you need to."
                    </li>
                </ol>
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
