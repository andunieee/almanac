//! The built-in `ask` view's page: a chat with a model about a ledger, and the canvas it draws
//! on beside it. The canvas is drawn by hypereffect-vanilla (a plain-JS renderer the page loads
//! as `window.hypereffectVanilla`); the conversation comes from the server as server-sent
//! events, and what's said and pressed goes back to it in POSTs.

use crate::{LedgerInfo, base};
use gloo_net::http::Request;
use leptos::{html::Div, prelude::*};
use serde::Deserialize;
use std::{cell::RefCell, rc::Rc};
use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};

#[wasm_bindgen]
extern "C" {
    /// A hypereffect-vanilla surface.
    type Surface;

    #[wasm_bindgen(js_namespace = hypereffectVanilla, js_name = mount)]
    fn mount(root: &web_sys::HtmlElement, options: &js_sys::Object) -> Surface;

    #[wasm_bindgen(method)]
    fn start(this: &Surface);

    #[wasm_bindgen(method)]
    fn receive(this: &Surface, text: &str);

    #[wasm_bindgen(method)]
    fn destroy(this: &Surface);
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct Said {
    role: String,
    text: String,
}

#[derive(Deserialize)]
struct Started {
    id: String,
}

/// What keeps a conversation going: the event source, the canvas, and the callbacks they call.
struct Live {
    source: web_sys::EventSource,
    surface: Rc<RefCell<Option<Surface>>>,
    _callbacks: Vec<Closure<dyn FnMut(web_sys::MessageEvent)>>,
    _send: Closure<dyn FnMut(String)>,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.source.close();
        if let Some(surface) = self.surface.borrow_mut().take() {
            surface.destroy();
        }
    }
}

async fn post(url: &str, body: String, json: bool) -> Result<(), String> {
    let request = Request::post(url).header(
        "content-type",
        if json { "application/json" } else { "text/plain" },
    );
    let response = request
        .body(body)
        .map_err(|e| e.to_string())?
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if response.ok() {
        Ok(())
    } else {
        Err(response
            .text()
            .await
            .unwrap_or_else(|_| format!("The server answered {}", response.status())))
    }
}

#[component]
pub fn Ask(ledgers: Vec<LedgerInfo>) -> impl IntoView {
    let ledger = RwSignal::new(ledgers.first().map(|l| l.id.clone()).unwrap_or_default());
    let conversation = RwSignal::new(None::<String>);
    let chat = RwSignal::new(Vec::<Said>::new());
    let busy = RwSignal::new(false);
    let problem = RwSignal::new(None::<String>);
    let draft = RwSignal::new(String::new());
    let canvas = NodeRef::<Div>::new();
    let live = StoredValue::new_local(None::<Live>);

    // a conversation for the ledger picked
    Effect::new(move |_| {
        let ledger = ledger.get();
        live.set_value(None);
        conversation.set(None);
        chat.set(Vec::new());
        leptos::task::spawn_local(async move {
            let url = format!("{}/api/ask", base());
            let body = serde_json::json!({ "ledger": ledger }).to_string();
            let started = async {
                let response = Request::post(&url)
                    .header("content-type", "application/json")
                    .body(body)
                    .map_err(|e| e.to_string())?
                    .send()
                    .await
                    .map_err(|e| e.to_string())?;
                if !response.ok() {
                    return Err(response.text().await.unwrap_or_default());
                }
                response.json::<Started>().await.map_err(|e| e.to_string())
            };
            match started.await {
                Ok(started) => {
                    problem.set(None);
                    conversation.set(Some(started.id));
                }
                Err(err) => problem.set(Some(err)),
            }
        });
    });

    // its events, onto the canvas and into the chat
    Effect::new(move |_| {
        let (Some(id), Some(root)) = (conversation.get(), canvas.get()) else {
            return;
        };
        let at = format!("{}/api/ask/{id}", base());
        let Ok(source) = web_sys::EventSource::new(&format!("{at}/events")) else {
            problem.set(Some("This browser can't follow the conversation.".into()));
            return;
        };
        let surface: Rc<RefCell<Option<Surface>>> = Rc::default();
        let send = {
            let at = at.clone();
            Closure::<dyn FnMut(String)>::new(move |line: String| {
                let url = format!("{at}/ui");
                leptos::task::spawn_local(async move {
                    if let Err(err) = post(&url, line, false).await {
                        problem.set(Some(err));
                    }
                });
            })
        };
        let options = js_sys::Object::new();
        let _ = js_sys::Reflect::set(&options, &"send".into(), send.as_ref());
        let _ = js_sys::Reflect::set(&options, &"transitions".into(), &JsValue::TRUE);
        let root: web_sys::HtmlElement = (*root).clone().unchecked_into();

        let mut callbacks = Vec::new();
        let mut on = |event: &str, f: Box<dyn FnMut(web_sys::MessageEvent)>| {
            let callback = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(f);
            let _ = source.add_event_listener_with_callback(event, callback.as_ref().unchecked_ref());
            callbacks.push(callback);
        };
        {
            // the stream starts over: a canvas and a chat anew
            let (surface, root, options) = (surface.clone(), root.clone(), options.clone());
            on(
                "reset",
                Box::new(move |_| {
                    if let Some(old) = surface.borrow_mut().take() {
                        old.destroy();
                    }
                    let fresh = mount(&root, &options);
                    fresh.start();
                    *surface.borrow_mut() = Some(fresh);
                    chat.set(Vec::new());
                }),
            );
        }
        {
            let surface = surface.clone();
            on(
                "ui",
                Box::new(move |e| {
                    if let (Some(surface), Some(line)) = (&*surface.borrow(), e.data().as_string()) {
                        surface.receive(&format!("{line}\n"));
                    }
                }),
            );
        }
        on(
            "chat",
            Box::new(move |e| {
                if let Some(said) = e
                    .data()
                    .as_string()
                    .and_then(|d| serde_json::from_str::<Said>(&d).ok())
                {
                    chat.update(|c| c.push(said));
                    scroll_chat();
                }
            }),
        );
        on(
            "busy",
            Box::new(move |e| busy.set(e.data().as_string().as_deref() == Some("true"))),
        );
        live.set_value(Some(Live {
            source,
            surface,
            _callbacks: callbacks,
            _send: send,
        }));
    });

    let say = move || {
        let text = draft.get_untracked().trim().to_string();
        let Some(id) = conversation.get_untracked() else {
            return;
        };
        if text.is_empty() || busy.get_untracked() {
            return;
        }
        draft.set(String::new());
        leptos::task::spawn_local(async move {
            let url = format!("{}/api/ask/{id}/say", base());
            let body = serde_json::json!({ "text": text }).to_string();
            if let Err(err) = post(&url, body, true).await {
                problem.set(Some(err));
            }
        });
    };

    let several = ledgers.len() > 1;
    view! {
        <Show when=move || several>
            <div class="pickers">
                <label>
                    "Ledger"
                    <select on:change=move |e| ledger.set(event_target_value(&e))>
                        {ledgers.iter().map(|l| {
                            view! { <option value=l.id.clone()>{l.name.clone()}</option> }
                        }).collect_view()}
                    </select>
                </label>
            </div>
        </Show>
        <div class="ask">
            <section class="canvas">
                <div node_ref=canvas></div>
                <Show when=move || chat.with(|c| c.is_empty())>
                    <p class="muted hint">"Ask something about the ledger: the answer shows here."</p>
                </Show>
            </section>
            <aside class="chat">
                <div class="said" id="said">
                    <For
                        each=move || chat.get().into_iter().enumerate()
                        key=|(i, _)| *i
                        children=|(_, said)| view! { <p class=format!("said {}", said.role)>{said.text}</p> }
                    />
                    <Show when=move || busy.get()>
                        <p class="said thinking muted">"Thinking…"</p>
                    </Show>
                </div>
                {move || problem.get().map(|p| view! { <p class="error">{p}</p> })}
                <form on:submit=move |e| {
                    e.prevent_default();
                    say();
                }>
                    <textarea
                        rows="3"
                        placeholder="Ask about the ledger…"
                        prop:value=move || draft.get()
                        on:input=move |e| draft.set(event_target_value(&e))
                        on:keydown=move |e: web_sys::KeyboardEvent| {
                            if e.key() == "Enter" && !e.shift_key() {
                                e.prevent_default();
                                say();
                            }
                        }
                    ></textarea>
                    <button type="submit" disabled=move || busy.get() || conversation.get().is_none()>
                        "Ask"
                    </button>
                </form>
            </aside>
        </div>
    }
}

/// Keeps the latest message in view.
fn scroll_chat() {
    let Some(said) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id("said"))
    else {
        return;
    };
    // after the new message is drawn
    let callback = Closure::once_into_js(move || said.set_scroll_top(said.scroll_height()));
    if let Some(window) = web_sys::window() {
        let _ = window.request_animation_frame(callback.unchecked_ref());
    }
}
