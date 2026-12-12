//! What the user spent, by month, and the most they'll spend in one.

use crate::{Problem, api, dollars, quantity, shell::Shell};
use leptos::{prelude::*, task::spawn_local};
use serde_json::{Value, json};

#[component]
pub fn Usage() -> impl IntoView {
    let month = RwSignal::new(String::new());
    let reload = RwSignal::new(0u32);
    let bill = LocalResource::new(move || {
        reload.track();
        let month = month.get();
        async move {
            let url = if month.is_empty() {
                "/app/api/usage".to_string()
            } else {
                format!("/app/api/usage?month={month}")
            };
            api::get::<api::Bill>(&url).await
        }
    });
    let limit = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let note = RwSignal::new(None::<String>);
    Effect::new(move |_| {
        if let Some(Ok(bill)) = bill.get()
            && limit.get_untracked().is_empty()
        {
            limit.set(format!("{:.2}", bill.limit));
        }
    });
    let save_limit = move |e: leptos::ev::SubmitEvent| {
        e.prevent_default();
        error.set(None);
        note.set(None);
        let Ok(dollars) = limit
            .get_untracked()
            .trim()
            .trim_start_matches('$')
            .parse::<f64>()
        else {
            error.set(Some("A limit is a number of dollars.".into()));
            return;
        };
        spawn_local(async move {
            match api::put::<Value>("/app/api/limit", &json!({ "limit": dollars })).await {
                Ok(_) => {
                    note.set(Some("Saved.".into()));
                    reload.update(|n| *n += 1);
                }
                Err(err) => error.set(Some(err)),
            }
        });
    };
    view! {
        <Shell>
            <h1>"Usage"</h1>
            {move || match bill.get() {
                None => view! { <p class="muted">"Loading…"</p> }.into_any(),
                Some(Err(err)) => view! { <p class="error">{err}</p> }.into_any(),
                Some(Ok(bill)) => {
                    let inv = bill.invoice.clone();
                    let used = if bill.limit > 0.0 { (inv.due / bill.limit * 100.0).min(100.0) } else { 100.0 };
                    view! {
                        <div class="row">
                            <label>"Month"
                                <select on:change=move |e| month.set(event_target_value(&e))>
                                    {bill.months.iter().chain((!bill.months.contains(&inv.month)).then_some(&inv.month)).map(|m| {
                                        let selected = *m == inv.month;
                                        view! { <option value=m.clone() selected=selected>{m.clone()}</option> }
                                    }).collect_view()}
                                </select>
                            </label>
                        </div>
                        <section class="panel">
                            <div class="meter"><div style=format!("width: {used:.1}%")></div></div>
                            <p><strong class="big">{dollars(inv.due)}</strong>" due of your "{dollars(bill.limit)}" limit"</p>
                            <table class="invoice">
                                <thead><tr><th>"What"</th><th class="num">"Used"</th><th class="num">"Price"</th><th class="num">"Amount"</th></tr></thead>
                                <tbody>
                                    {inv.lines.into_iter().map(|l| view! {
                                        <tr class:idle=l.quantity == 0.0>
                                            <td>{l.what}</td>
                                            <td class="num">{quantity(l.quantity)}" "<span class="muted">{l.unit.clone()}</span></td>
                                            <td class="num">{dollars(l.price)}" / "{l.unit}</td>
                                            <td class="num">{dollars(l.amount)}</td>
                                        </tr>
                                    }).collect_view()}
                                </tbody>
                                <tfoot>
                                    <tr><td colspan="3">"Total"</td><td class="num">{dollars(inv.total)}</td></tr>
                                    <tr><td colspan="3">"Free this month"</td><td class="num">"−"{dollars(inv.credit)}</td></tr>
                                    <tr class="due"><td colspan="3">"Due"</td><td class="num">{dollars(inv.due)}</td></tr>
                                </tfoot>
                            </table>
                        </section>
                        <section class="panel">
                            <h2>"By ledger"</h2>
                            {if bill.by_ledger.is_empty() {
                                view! { <p class="muted">"Nothing yet."</p> }.into_any()
                            } else {
                                view! {
                                    <table>
                                        <tbody>
                                            {bill.by_ledger.into_iter().map(|(id, l)| {
                                                let name = if id.is_empty() { "Compiling and models".to_string() } else if l.name.is_empty() { crate::short(&id) } else { l.name };
                                                view! { <tr><td>{name}</td><td class="num">{dollars(l.total)}</td></tr> }
                                            }).collect_view()}
                                        </tbody>
                                    </table>
                                    <p class="muted small">"Before the free credit."</p>
                                }.into_any()
                            }}
                        </section>
                    }.into_any()
                }
            }}
            <section class="panel">
                <h2>"Monthly limit"</h2>
                <p class="muted">"Past it, entries, new state modules, compiling, models and your views wait until the month ends or you raise it. Reading your ledgers is always free."</p>
                <form class="row" on:submit=save_limit>
                    <span class="prefixed"><span class="muted">"$"</span>
                        <input class="short" prop:value=move || limit.get() on:input=move |e| limit.set(event_target_value(&e))/>
                    </span>
                    <button type="submit">"Save"</button>
                </form>
                {move || note.get().map(|n| view! { <p class="success">{n}</p> })}
                <Problem error=error/>
            </section>
        </Shell>
    }
}
