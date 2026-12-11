//! The user's ledgers, and what they spend this month.

use crate::{api, dollars, shell::Shell, short};
use leptos::prelude::*;

#[component]
pub fn Ledgers() -> impl IntoView {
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
                            let programs = l.programs.iter().map(|p| p.name.clone()).collect::<Vec<_>>().join(", ");
                            view! {
                                <a class="card link" href=format!("/app/ledgers/{}", l.id)>
                                    <h3>{l.name}</h3>
                                    <p class="muted">{programs}</p>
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
