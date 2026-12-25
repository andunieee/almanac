//! The user's ledgers, and what they spend this month.

use crate::{api, dollars, shell::Shell, short};
use leptos::prelude::*;
use leptos_router::hooks::use_navigate;

#[component]
pub fn Ledgers() -> impl IntoView {
    // back from signing in with Google, on the way to making a ledger from a setup
    let navigate = use_navigate();
    Effect::new(move |_| {
        if crate::setup::remembered().is_some() {
            navigate("/app/new", Default::default());
        }
    });
    let ledgers = LocalResource::new(|| api::get::<Vec<api::Ledger>>("/api/ledgers"));
    let bill = LocalResource::new(|| api::get::<api::Bill>("/app/api/usage"));
    view! {
        <Shell>
            <div class="heading">
                <h1>"Ledgers"</h1>
                <a class="button" href="/app/new">"New ledger"</a>
            </div>
            {move || bill.get().and_then(Result::ok).map(|bill| view! {
                <p class="muted">
                    "This month: "{dollars(bill.invoice.due)}" due, of your "
                    {dollars(bill.limit)}" limit. "<a href="/app/usage">"Usage"</a>
                </p>
            })}
            {move || match ledgers.get() {
                None => view! { <p class="muted">"Loading…"</p> }.into_any(),
                Some(Err(err)) => view! { <p class="error">{err}</p> }.into_any(),
                Some(Ok(ledgers)) if ledgers.is_empty() => view! {
                    <section class="empty">
                        <p>"You have no ledgers yet."</p>
                        <a class="button" href="/app/new">"Make your first"</a>
                    </section>
                }.into_any(),
                Some(Ok(ledgers)) => view! {
                    <div class="cards">
                        {ledgers.into_iter().map(|l| {
                            view! {
                                <a class="card link" href=format!("/app/ledgers/{}", l.id)>
                                    <h3>{l.name}</h3>
                                    <p class="mono small muted">"state module "{short(&l.state)}</p>
                                    <p class="mono small muted">{short(&l.id)}" · v"{l.version}" · "{l.members.len()}" members"</p>
                                </a>
                            }
                        }).collect_view()}
                    </div>
                }.into_any(),
            }}
        </Shell>
    }
}
