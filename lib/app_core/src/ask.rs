//! Asking a model about a ledger, as the server's `ask` view did: it answers in a chat, and draws
//! on a canvas above it, in hypereffect. It reads the ledger with tools, and draws with one too
//! (`ui`), whose lines are checked against the canvas before they're drawn. What the user does on
//! the canvas (a button with an action) goes back to the model like a message. The model is the
//! one the ledger's leader lends for dictation.

use crate::{AppListener, Ledger};
use hypereffect::{
    Log, RendererMessage, Value,
    client::{Client as Canvas, ResolvedTree},
};
use rigatonn_common::{entry::entry_to_json, report::EntriesQuery};
use rigatonn_llm::{Call, Client, Outcome, Provider, Tool, Turn};
use serde_json::json;
use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
};

/// Replies of the model to one message, tools included, before it has to stop.
const MAX_REPLIES: usize = 12;
/// Most of a tool's answer the model gets back.
const MAX_RESULT: usize = 12_000;
const MAX_MESSAGE: usize = 8_000;

const PROMPT: &str = include_str!("ask_prompt.md");

/// Conversations started so far: each counts its canvas's revisions from its own place, so two
/// never share one.
static ASKS: AtomicU64 = AtomicU64::new(0);

/// Who said something in the chat.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Speaker {
    User,
    Model,
    /// what went wrong, said by the app
    Failure,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Said {
    pub by: Speaker,
    pub text: String,
}

/// A conversation with a model about a ledger.
pub struct Ask {
    ledger: Arc<Ledger>,
    provider: Provider,
    llm: Arc<Client>,
    system: String,
    /// what the model is told it's in, to tell conversations apart
    id: String,
    history: tokio::sync::Mutex<Vec<Turn>>,
    canvas: Mutex<Drawn>,
    chat: Mutex<Vec<Said>>,
    busy: AtomicBool,
    /// goes up whenever the canvas changed
    revision: AtomicU64,
    listener: Arc<dyn AppListener>,
}

/// The canvas, and the local signals that buttons set while the model works, set back after
/// each answer.
struct Drawn {
    canvas: Canvas,
    indicators: BTreeSet<String>,
}

impl Ask {
    pub(crate) fn start(
        ledger: Arc<Ledger>,
        provider: Provider,
        llm: Arc<Client>,
        listener: Arc<dyn AppListener>,
    ) -> Arc<Self> {
        let now = chrono::Local::now().format("%A %Y-%m-%d %H:%M %:z");
        let system = PROMPT
            .replace("{{LEDGER}}", &ledger.name())
            .replace("{{NOW}}", &now.to_string());
        let number = ASKS.fetch_add(1, Ordering::Relaxed);
        Arc::new(Ask {
            id: format!("ask-{}-{number}", rigatonn::now_secs()),
            ledger,
            provider,
            llm,
            system,
            history: tokio::sync::Mutex::new(Vec::new()),
            canvas: Mutex::new(Drawn {
                canvas: started_canvas(),
                indicators: BTreeSet::new(),
            }),
            chat: Mutex::new(Vec::new()),
            busy: AtomicBool::new(false),
            revision: AtomicU64::new(number << 32),
            listener,
        })
    }

    /// The ledger it's about.
    pub fn ledger(&self) -> &Arc<Ledger> {
        &self.ledger
    }

    /// What was said so far.
    pub fn chat(&self) -> Vec<Said> {
        lock(&self.chat).clone()
    }

    /// The model is answering.
    pub fn busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    /// Changes whenever the canvas did; no other conversation's ever is the same.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }

    /// The model drew something.
    pub fn drawn(&self) -> bool {
        !lock(&self.canvas).canvas.children(None).is_empty()
    }

    /// Says `text` to the model, which answers in the background.
    pub fn say(self: &Arc<Self>, text: &str) -> Result<(), String> {
        let text = text.trim();
        if text.is_empty() || text.len() > MAX_MESSAGE {
            return Err("Say something, not too long.".into());
        }
        if self.busy.swap(true, Ordering::SeqCst) {
            return Err("Still answering the last message.".into());
        }
        self.tell(Speaker::User, text);
        self.answer_in_background(text.to_string());
        Ok(())
    }

    // the canvas, for the UI to draw and work

    /// The canvas's whole tree, resolved, to draw as it is.
    pub fn tree(&self) -> Vec<ResolvedTree> {
        lock(&self.canvas).canvas.tree()
    }

    /// The signal at `path`.
    pub fn signal(&self, path: &str) -> Option<Value> {
        lock(&self.canvas).canvas.value(path).cloned()
    }

    /// Writes the signal at `path`, as the user editing a bound control does.
    pub fn write(&self, path: &str, value: Value) {
        lock(&self.canvas).canvas.write(path, value);
    }

    /// Runs the handler of element `id` for `event`: the action it fires, if any, goes to the
    /// model, unless it's still answering.
    pub fn act(self: &Arc<Self>, id: &str, event: &str) {
        let line = lock(&self.canvas).canvas.trigger(id, event);
        let Some(Ok(RendererMessage::Action(action))) =
            line.map(|line| RendererMessage::parse(line.trim_end()))
        else {
            return;
        };
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let event = json!({
            "action": action.name,
            "payload": action.payload,
            "signals": action.signals,
        });
        self.answer_in_background(format!("[ui event] {event}"));
    }

    /// What the canvas logged, since the last call.
    pub fn take_logs(&self) -> Vec<Log> {
        lock(&self.canvas).canvas.take_logs()
    }

    fn changed(&self) {
        self.listener.changed();
    }

    fn tell(&self, by: Speaker, text: &str) {
        lock(&self.chat).push(Said {
            by,
            text: text.to_string(),
        });
        self.changed();
    }

    /// Answers `message` on a thread of its own; `busy` is set already.
    fn answer_in_background(self: &Arc<Self>, message: String) {
        self.changed();
        let ask = self.clone();
        let spawned = thread::Builder::new().name("ask".into()).spawn(move || {
            match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime.block_on(ask.answer(message)),
                Err(err) => {
                    ask.tell(Speaker::Failure, &format!("Couldn't start: {err}"));
                    ask.done();
                }
            }
        });
        if let Err(err) = spawned {
            self.tell(Speaker::Failure, &format!("Couldn't start: {err}"));
            self.done();
        }
    }

    /// Answers a message (or a press on the canvas), with as many replies of the model as it
    /// takes, and sets back the indicators.
    async fn answer(&self, message: String) {
        let mut history = self.history.lock().await;
        history.push(Turn::User(message));
        let tools = tools();
        let mut done = false;
        for _ in 0..MAX_REPLIES {
            let reply = match self
                .llm
                .complete(&self.provider, &self.id, &self.system, &history, &tools)
                .await
            {
                Ok(reply) => reply,
                Err(err) => {
                    self.tell(Speaker::Failure, &err);
                    done = true;
                    break;
                }
            };
            if !reply.text.trim().is_empty() {
                self.tell(Speaker::Model, reply.text.trim());
            }
            if reply.calls.is_empty() {
                history.push(Turn::Assistant {
                    text: reply.text,
                    calls: Vec::new(),
                });
                done = true;
                break;
            }
            let outcomes = reply
                .calls
                .iter()
                .map(|call| {
                    let (content, error) = match self.use_tool(call) {
                        Ok(content) => (content, false),
                        Err(err) => (err, true),
                    };
                    Outcome {
                        id: call.id.clone(),
                        content: cut(&content),
                        error,
                    }
                })
                .collect();
            history.push(Turn::Assistant {
                text: reply.text,
                calls: reply.calls,
            });
            history.push(Turn::Results(outcomes));
        }
        if !done {
            self.tell(
                Speaker::Failure,
                "The model took too many steps to answer, and was stopped.",
            );
            // it must answer the next message from a reply of its own
            history.push(Turn::Assistant {
                text: "(stopped)".into(),
                calls: Vec::new(),
            });
        }
        drop(history);
        self.done();
    }

    /// The answer is over: the buttons that said they were working are done.
    fn done(&self) {
        {
            let mut drawn = lock(&self.canvas);
            let reset: serde_json::Map<String, Value> = drawn
                .indicators
                .iter()
                .map(|i| (i.clone(), Value::Bool(false)))
                .collect();
            if !reset.is_empty() {
                drawn
                    .canvas
                    .receive_line(&format!("signal {}", Value::Object(reset)));
                drawn.canvas.take_diagnostics();
                self.revision.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.busy.store(false, Ordering::SeqCst);
        self.changed();
    }

    fn use_tool(&self, call: &Call) -> Result<String, String> {
        let args = &call.arguments;
        match call.name.as_str() {
            "read_state" => self
                .ledger
                .env()
                .state_json(args["path"].as_str().unwrap_or_default())
                .map(|v| serde_json::to_string_pretty(&v).unwrap_or_default())
                .map_err(|e| e.to_string()),
            "list_entries" => {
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
                let entries = rigatonn_node::reports::entries(&self.ledger, &query)
                    .map_err(|e| e.to_string())?;
                let json: Vec<_> = entries.into_iter().map(entry_to_json).collect();
                Ok(serde_json::to_string_pretty(&json).unwrap_or_default())
            }
            "ui" => Ok(self.ui(
                args["lines"].as_str().unwrap_or_default(),
                args["clear"].as_bool() == Some(true),
            )),
            other => Err(format!("There's no tool called {other}.")),
        }
    }

    /// Draws the model's lines on the canvas, each checked first: only those it takes are
    /// drawn. Says what was refused.
    fn ui(&self, lines: &str, clear: bool) -> String {
        let mut drawn = lock(&self.canvas);
        let mut count = 0;
        let mut refused = Vec::new();
        if clear {
            drawn.canvas = started_canvas();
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
            count += 1;
        }
        drop(drawn);
        if clear || count > 0 {
            self.revision.fetch_add(1, Ordering::Relaxed);
            self.changed();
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

/// A canvas that said hello, so it takes the model's messages.
fn started_canvas() -> Canvas {
    let mut canvas = Canvas::new();
    canvas.hello();
    canvas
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
            description: "Reads the state the ledger's state module made of its entries, at a \
                dotted path (like `months.2026-12` or `items.3`), as JSON; the whole state with \
                an empty path. Long answers are cut.",
            parameters: json!({
                "type": "object",
                "properties": {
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
            description: "Draws on the canvas above the chat: hypereffect messages, one a line \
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

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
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
