//! A model at work: what it says and does, until it's done.

use crate::api;
use gloo_timers::future::TimeoutFuture;
use leptos::{prelude::*, task::spawn_local};

/// Follows the job `id` (once there's one), and calls `done` with what it made.
#[component]
pub fn JobProgress(
    #[prop(into)] id: Signal<Option<String>>,
    #[prop(into)] done: Callback<String>,
) -> impl IntoView {
    let job = RwSignal::new(None::<api::Job>);
    let error = RwSignal::new(None::<String>);
    Effect::new(move |_| {
        let Some(id) = id.get() else {
            return;
        };
        job.set(None);
        error.set(None);
        spawn_local(async move {
            loop {
                match api::get::<api::Job>(&format!("/app/api/jobs/{id}")).await {
                    Ok(found) => {
                        let made = match &found.done {
                            Some(api::Outcome::Made(made)) => Some(made.clone()),
                            _ => None,
                        };
                        let finished = found.done.is_some();
                        job.set(Some(found));
                        if let Some(made) = made {
                            done.run(made);
                        }
                        if finished {
                            break;
                        }
                    }
                    Err(err) => {
                        error.set(Some(err));
                        break;
                    }
                }
                TimeoutFuture::new(1500).await;
            }
        });
    });
    view! {
        <crate::Problem error=error/>
        {move || job.get().map(|job| view! {
            <section class="job">
                <ol class="steps">
                    {job.events.into_iter().map(|step| view! {
                        <li class:said=step.said>{step.text}</li>
                    }).collect_view()}
                </ol>
                {match job.done {
                    None => view! { <p class="muted working">"The model is working…"</p> }.into_any(),
                    Some(api::Outcome::Made(_)) => view! { <p class="success">"Done."</p> }.into_any(),
                    Some(api::Outcome::Failed(why)) => view! { <p class="error">{why}</p> }.into_any(),
                }}
            </section>
        })}
    }
}
