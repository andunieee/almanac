//! The built-in `ask` view: a chat with a model about a ledger, which answers in the chat and
//! draws on a canvas beside it, in hypereffect. It reads the ledger with tools, and draws with
//! one too (`ui`), whose lines the server checks against its own copy of the canvas before
//! the page gets them. What the user does on the canvas (a button with an action) goes back
//! to the model like a message.
//!
//! The page talks to its conversation under the view's address: `POST api/ask` starts one,
//! `GET api/ask/<id>/events` streams it (server-sent events: `ui` lines for the canvas, `chat`
//! messages, `busy`), `POST api/ask/<id>/say` says something and `POST api/ask/<id>/ui` sends
//! what the canvas sent (its actions).

use crate::{
    ai::llm::{Call, Client as Llm, Outcome, Provider, Tool, Turn},
    api::AppState,
    settings::View,
    views,
};
use axum::{
    Json,
    http::StatusCode,
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use hypereffect::{RendererMessage, client::Client as Canvas};
use rigatonn::{MdbxStore, ProgramId};
use rigatonn_common::view::EntriesQuery;
use rigatonn_node::Ledger;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::broadcast;

/// Replies of the model to one message, tools included, before it has to stop.
const MAX_REPLIES: usize = 12;
/// Most of a tool's answer the model gets back.
const MAX_RESULT: usize = 12_000;
/// Conversations unused this long are forgotten.
const IDLE: Duration = Duration::from_secs(2 * 3600);
/// The most conversations kept at once.
const MAX_CONVERSATIONS: usize = 200;
const MAX_MESSAGE: usize = 8_000;

const PROMPT: &str = include_str!("ai/ask_prompt.md");

/// Every conversation, by id.
#[derive(Default)]
pub struct Asks {
    conversations: Mutex<HashMap<String, Arc<Conversation>>>,
}

struct Conversation {
    view: String,
    /// who started it, when the view is only for some users
    user: Option<String>,
    ledger: Arc<Ledger<MdbxStore>>,
    provider: Provider,
    system: String,
    history: tokio::sync::Mutex<Vec<Turn>>,
    canvas: Mutex<Drawn>,
    /// what was said, to show a page that comes back
    chat: Mutex<Vec<Value>>,
    events: broadcast::Sender<Sent>,
    busy: std::sync::atomic::AtomicBool,
    used: Mutex<Instant>,
}

/// The canvas as the server keeps it: checked, and the lines that drew it, to draw it again
/// on a page that comes back.
struct Drawn {
    canvas: Canvas,
    lines: Vec<String>,
    /// the local signals that buttons set while the model works, set back after each answer
    indicators: BTreeSet<String>,
}

/// What the page gets.
#[derive(Clone, Debug)]
enum Sent {
    Reset,
    Ui(String),
    Chat(Value),
    Busy(bool),
}

impl Asks {
    fn get(&self, id: &str, view: &View, user: &Option<String>) -> Option<Arc<Conversation>> {
        let conversation = self.conversations.lock().unwrap().get(id).cloned()?;
        (conversation.view == view.id && conversation.user == *user).then(|| {
            *conversation.used.lock().unwrap() = Instant::now();
            conversation
        })
    }

    fn forget_idle(&self) {
        let mut conversations = self.conversations.lock().unwrap();
        conversations.retain(|_, c| c.used.lock().unwrap().elapsed() < IDLE);
        while conversations.len() >= MAX_CONVERSATIONS {
            let oldest = conversations
                .iter()
                .min_by_key(|(_, c)| *c.used.lock().unwrap())
                .map(|(id, _)| id.clone());
            match oldest {
                Some(id) => conversations.remove(&id),
                None => break,
            };
        }
    }
}

/// The model the view uses: the one its settings name (`<provider URL> <model>`), or the
/// one the dashboard uses.
fn provider_of(state: &AppState, view: &View) -> Option<Provider> {
    let settings = state.settings.read();
    if let Some((url, model)) = view.params.get("model").and_then(|m| m.split_once(' '))
        && let Some(provider) = settings.ai.providers.iter().find(|p| p.base_url == url)
    {
        let mut provider = provider.clone();
        provider.model = model.to_string();
        return Some(provider);
    }
    settings.ai.current().cloned()
}

fn failed(status: StatusCode, message: &str) -> Response {
    (status, message.to_string()).into_response()
}

/// Serves `api/ask/…` of an `ask` view: `parts` is the path after `api/ask`.
pub async fn serve(
    state: &Arc<AppState>,
    view: &View,
    user: &Option<String>,
    parts: &[&str],
    method: &axum::http::Method,
    body: &[u8],
) -> Response {
    let asks = &state.asks;
    match (method.as_str(), parts) {
        ("POST", []) => {
            let ledger = serde_json::from_slice::<Value>(body)
                .ok()
                .and_then(|b| b["ledger"].as_str().map(String::from))
                .unwrap_or_default();
            if view.ledger.as_ref().is_some_and(|l| *l != ledger) {
                return failed(StatusCode::FORBIDDEN, "This view isn't about that ledger.");
            }
            let Some(ledger) = views::ledger_of(&state.peer.library, &ledger) else {
                return failed(StatusCode::NOT_FOUND, "No such ledger.");
            };
            let Some(provider) = provider_of(state, view) else {
                return failed(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "No model is set up for this view yet.",
                );
            };
            asks.forget_idle();
            let id = crate::settings::random_hex(16);
            let config = ledger.config();
            let programs: Vec<String> = config
                .programs
                .iter()
                .map(|p| format!("\"{}\"", p.name))
                .collect();
            let system = PROMPT
                .replace("{{LEDGER}}", &config.name)
                .replace("{{PROGRAMS}}", &programs.join(", "))
                .replace(
                    "{{ABOUT}}",
                    view.params.get("about").map_or("", |a| a.as_str()),
                );
            let (events, _) = broadcast::channel(1024);
            let conversation = Conversation {
                view: view.id.clone(),
                user: user.clone(),
                ledger,
                provider,
                system,
                history: tokio::sync::Mutex::new(Vec::new()),
                canvas: Mutex::new(Drawn {
                    canvas: started_canvas(),
                    lines: Vec::new(),
                    indicators: BTreeSet::new(),
                }),
                chat: Mutex::new(Vec::new()),
                events,
                busy: false.into(),
                used: Mutex::new(Instant::now()),
            };
            asks.conversations
                .lock()
                .unwrap()
                .insert(id.clone(), Arc::new(conversation));
            Json(json!({ "id": id, "ledger": config.name })).into_response()
        }
        ("GET", [id, "events"]) => {
            let Some(conversation) = asks.get(id, view, user) else {
                return failed(StatusCode::NOT_FOUND, "That conversation is over.");
            };
            events(conversation)
        }
        ("POST", [id, what @ ("say" | "ui")]) => {
            let Some(conversation) = asks.get(id, view, user) else {
                return failed(StatusCode::NOT_FOUND, "That conversation is over.");
            };
            let message = if *what == "say" {
                let text = serde_json::from_slice::<Value>(body)
                    .ok()
                    .and_then(|b| b["text"].as_str().map(|t| t.trim().to_string()))
                    .unwrap_or_default();
                if text.is_empty() || text.len() > MAX_MESSAGE {
                    return failed(StatusCode::BAD_REQUEST, "Say something, not too long.");
                }
                conversation.say(json!({ "role": "user", "text": text }));
                text
            } else {
                // the canvas's lines: its hello, which says nothing, and its actions
                let line = String::from_utf8_lossy(body);
                match RendererMessage::parse(line.trim()) {
                    Ok(RendererMessage::Action(action)) => {
                        let event = json!({
                            "action": action.name,
                            "payload": action.payload,
                            "signals": action.signals,
                        });
                        format!("[ui event] {event}")
                    }
                    _ => return StatusCode::NO_CONTENT.into_response(),
                }
            };
            if conversation
                .busy
                .swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                return failed(StatusCode::CONFLICT, "Still answering the last message.");
            }
            let (state, llm) = (state.clone(), state.llm.clone());
            tokio::spawn(async move { conversation.answer(message, &state, &llm).await });
            StatusCode::ACCEPTED.into_response()
        }
        _ => failed(StatusCode::NOT_FOUND, "Not found"),
    }
}

/// A canvas that said hello, so it takes the model's messages.
fn started_canvas() -> Canvas {
    let mut canvas = Canvas::new();
    canvas.hello();
    canvas
}

/// The conversation as server-sent events: `reset` (a page that reconnects starts over), what
/// was drawn and said so far, then what comes. A page too slow to keep up is cut off, and gets
/// it all again when it reconnects.
fn events(conversation: Arc<Conversation>) -> Response {
    let receiver = conversation.events.subscribe();
    let mut past = vec![Sent::Reset];
    for line in &conversation.canvas.lock().unwrap().lines {
        past.push(Sent::Ui(line.clone()));
    }
    for said in conversation.chat.lock().unwrap().iter() {
        past.push(Sent::Chat(said.clone()));
    }
    past.push(Sent::Busy(
        conversation.busy.load(std::sync::atomic::Ordering::SeqCst),
    ));
    let live = futures_util::stream::unfold(receiver, |mut receiver| async move {
        let sent = receiver.recv().await.ok()?;
        Some((sent, receiver))
    });
    let stream = futures_util::stream::iter(past)
        .chain(live)
        .map(|sent| Ok::<_, std::convert::Infallible>(encode(sent)));
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

fn encode(sent: Sent) -> Event {
    match sent {
        // browsers drop events with no data
        Sent::Reset => Event::default().event("reset").data("reset"),
        Sent::Ui(line) => Event::default().event("ui").data(line),
        Sent::Chat(said) => Event::default().event("chat").data(said.to_string()),
        Sent::Busy(busy) => Event::default().event("busy").data(busy.to_string()),
    }
}

use futures_util::StreamExt;

impl Conversation {
    fn send(&self, sent: Sent) {
        let _ = self.events.send(sent);
    }

    fn say(&self, said: Value) {
        self.chat.lock().unwrap().push(said.clone());
        self.send(Sent::Chat(said));
    }

    /// Answers a message (or a press on the canvas), with as many replies of the model as it
    /// takes, and sets back the indicators.
    async fn answer(self: Arc<Self>, message: String, state: &Arc<AppState>, llm: &Llm) {
        self.send(Sent::Busy(true));
        let mut history = self.history.lock().await;
        history.push(Turn::User(message));
        let tools = tools();
        let mut done = false;
        for _ in 0..MAX_REPLIES {
            let reply = match llm
                .complete(&self.provider, &self.view, &self.system, &history, &tools)
                .await
            {
                Ok(reply) => reply,
                Err(err) => {
                    self.say(json!({ "role": "error", "text": err }));
                    done = true;
                    break;
                }
            };
            if !reply.text.trim().is_empty() {
                self.say(json!({ "role": "assistant", "text": reply.text.trim() }));
            }
            if reply.calls.is_empty() {
                history.push(Turn::Assistant {
                    text: reply.text,
                    calls: Vec::new(),
                });
                done = true;
                break;
            }
            let calls = reply.calls.clone();
            history.push(Turn::Assistant {
                text: reply.text,
                calls: reply.calls,
            });
            let mut outcomes = Vec::new();
            for call in calls {
                let (content, error) = match self.use_tool(&call, state).await {
                    Ok(content) => (content, false),
                    Err(err) => (err, true),
                };
                outcomes.push(Outcome {
                    id: call.id.clone(),
                    content: cut(&content),
                    error,
                });
            }
            history.push(Turn::Results(outcomes));
        }
        if !done {
            self.say(json!({ "role": "error", "text": "The model took too many steps to answer, and was stopped." }));
            // it must answer the next message from a reply of its own
            history.push(Turn::Assistant {
                text: "(stopped)".into(),
                calls: Vec::new(),
            });
        }
        drop(history);
        // the buttons that said they were working are done
        let reset: serde_json::Map<String, Value> = self
            .canvas
            .lock()
            .unwrap()
            .indicators
            .iter()
            .map(|i| (i.clone(), Value::Bool(false)))
            .collect();
        if !reset.is_empty() {
            self.draw_line(&format!("signal {}", Value::Object(reset)));
        }
        self.busy.store(false, std::sync::atomic::Ordering::SeqCst);
        self.send(Sent::Busy(false));
    }

    /// Puts a checked line on the canvas, and sends it to the page.
    fn draw_line(&self, line: &str) {
        let mut drawn = self.canvas.lock().unwrap();
        drawn.canvas.receive_line(line);
        drawn.canvas.take_diagnostics();
        drawn.lines.push(line.to_string());
        drop(drawn);
        self.send(Sent::Ui(line.to_string()));
    }

    async fn use_tool(&self, call: &Call, _state: &Arc<AppState>) -> Result<String, String> {
        let args = &call.arguments;
        match call.name.as_str() {
            "read_state" => {
                let ledger = self.ledger.clone();
                let program = self.program(args["program"].as_str())?;
                let path = args["path"].as_str().unwrap_or_default().to_string();
                blocking(move || {
                    ledger
                        .env()
                        .state_json(&program, &path)
                        .map(|v| serde_json::to_string_pretty(&v).unwrap_or_default())
                        .map_err(|e| e.to_string())
                })
                .await
            }
            "list_entries" => {
                let ledger = self.ledger.clone();
                let query = EntriesQuery {
                    since: args["since"].as_u64(),
                    until: args["until"].as_u64(),
                    limit: Some(args["limit"].as_u64().unwrap_or(50).min(500) as usize),
                    kinds: args["kinds"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|k| k.as_str().map(String::from))
                        .collect(),
                };
                blocking(move || {
                    let entries = views::entries(&ledger, &query).map_err(|e| e.to_string())?;
                    let json: Vec<_> = entries
                        .into_iter()
                        .map(rigatonn_common::entry::entry_to_json)
                        .collect();
                    Ok(serde_json::to_string_pretty(&json).unwrap_or_default())
                })
                .await
            }
            "ui" => Ok(self.ui(
                args["lines"].as_str().unwrap_or_default(),
                args["clear"].as_bool() == Some(true),
            )),
            other => Err(format!("There's no tool called {other}.")),
        }
    }

    /// The program called `name` (or with that id), the first one without a name.
    fn program(&self, name: Option<&str>) -> Result<ProgramId, String> {
        let config = self.ledger.config();
        let found = match name.filter(|n| !n.is_empty()) {
            None => config.programs.first(),
            Some(name) => config
                .programs
                .iter()
                .find(|p| p.name == name || p.id.to_hex() == name),
        };
        found
            .map(|p| p.id)
            .ok_or_else(|| format!("The ledger has no program called {}.", name.unwrap_or("")))
    }

    /// Draws the model's lines on the canvas: each is checked against the server's copy of it
    /// first, and only those it takes go to the page. Says what was refused.
    fn ui(&self, lines: &str, clear: bool) -> String {
        let mut drawn = self.canvas.lock().unwrap();
        let mut sent = Vec::new();
        let mut refused = Vec::new();
        if clear {
            for id in drawn.canvas.children(None).to_vec() {
                sent.push(format!("remove {}", json!({ "id": id })));
            }
            drawn.canvas = started_canvas();
            drawn.lines.clear();
        }
        for line in lines.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let tag = line.split_whitespace().next().unwrap_or_default();
            if !matches!(tag, "element" | "remove" | "signal") {
                refused.push(format!(
                    "{line}\n  only element, remove and signal lines draw"
                ));
                continue;
            }
            drawn.canvas.receive_line(line);
            let problems = drawn.canvas.take_diagnostics();
            if problems
                .iter()
                .any(|p| p.starts_with("ignored") || p.starts_with("rejected"))
            {
                refused.push(format!("{line}\n  {}", problems.join("; ")));
                continue;
            }
            if let Some(body) = line
                .split_once(' ')
                .and_then(|(_, b)| serde_json::from_str::<Value>(b).ok())
            {
                indicators(&body, &mut drawn.indicators);
            }
            // expressions that fail still draw (with their defaults): the model hears of them
            for problem in problems {
                refused.push(format!("{line}\n  (drawn, but) {problem}"));
            }
            drawn.lines.push(line.to_string());
            sent.push(line.to_string());
        }
        drop(drawn);
        let count = sent.len();
        for line in sent {
            self.send(Sent::Ui(line));
        }
        if refused.is_empty() {
            format!("Drawn ({count} messages).")
        } else {
            format!(
                "{count} messages drawn. These had problems:\n{}",
                refused.join("\n")
            )
        }
    }
}

/// The local signals the handlers in `value` set while an action is on its way.
fn indicators(value: &Value, found: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                if key == "indicator"
                    && let Some(path) = value.as_str()
                    && !path.contains('.')
                {
                    found.insert(path.to_string());
                }
                indicators(value, found);
            }
        }
        Value::Array(items) => items.iter().for_each(|v| indicators(v, found)),
        _ => {}
    }
}

fn tools() -> Vec<Tool> {
    vec![
        Tool {
            name: "read_state",
            description: "Reads the state a program of the ledger made of its entries, at a \
                dotted path (like `months.2026-12` or `items.3`), as JSON; the whole state with \
                an empty path. Long answers are cut.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "program": { "type": "string", "description": "the program's name; the ledger's first one if left out" },
                    "path": { "type": "string" },
                },
                "required": ["path"],
            }),
        },
        Tool {
            name: "list_entries",
            description: "Lists the ledger's entries that happened at since <= when < until \
                (unix seconds), of some kinds, oldest first, as JSON: their kind, values, when \
                they happened and who wrote them. With a limit (50 by default), the oldest ones \
                if `since` is given, the newest otherwise.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "kinds": { "type": "array", "items": { "type": "string" } },
                    "since": { "type": "integer" },
                    "until": { "type": "integer" },
                    "limit": { "type": "integer" },
                },
            }),
        },
        Tool {
            name: "ui",
            description: "Draws on the canvas beside the chat: hypereffect messages, one a line \
                (`element {…}`, `remove {…}`, `signal {…}`). Says which lines were refused, and \
                why. With `clear`, the canvas is emptied first.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "lines": { "type": "string" },
                    "clear": { "type": "boolean" },
                },
                "required": ["lines"],
            }),
        },
    ]
}

fn cut(text: &str) -> String {
    if text.len() <= MAX_RESULT {
        return text.to_string();
    }
    let mut end = MAX_RESULT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n… (cut: {} bytes in all)", &text[..end], text.len())
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_indicators_of_handlers() {
        let mut found = BTreeSet::new();
        let element: Value = serde_json::from_str(
            r#"{"id":"b","type":"button","onPress":{"action":"go","indicator":"_busy"},
                "children":[{"onChange":{"action":"x","indicator":"_other"}}],
                "deep":{"indicator":"not.local"}}"#,
        )
        .unwrap();
        indicators(&element, &mut found);
        assert_eq!(
            found.into_iter().collect::<Vec<_>>(),
            vec!["_busy".to_string(), "_other".to_string()]
        );
    }

    #[test]
    fn the_canvas_refuses_what_it_cant_draw() {
        let mut canvas = started_canvas();
        canvas.receive_line(r#"element {"id":"a","type":"card","title":"A"}"#);
        assert!(canvas.take_diagnostics().is_empty());
        canvas.receive_line(r#"element {"id":"b","type":"text","parent":"nowhere","text":"x"}"#);
        let problems = canvas.take_diagnostics();
        assert!(
            problems.iter().any(|p| p.starts_with("rejected")),
            "{problems:?}"
        );
    }
}
