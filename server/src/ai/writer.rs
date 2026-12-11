//! A model writing a view: it reads the ledger's state and entries, writes the view's source,
//! compiles it, tries it on the real data, and saves it, with the tools below, until it's done
//! or out of turns.

use super::llm::{Call, Client, Outcome, Provider, Tool, Turn};
use crate::{
    api::AppState,
    compile,
    settings::{View, ViewKind},
    views,
};
use rigatonn::{MdbxStore, ProgramId};
use rigatonn_common::view::{EntriesQuery, ViewRequest};
use rigatonn_node::Ledger;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

/// Replies before the model has to be done.
const MAX_TURNS: usize = 24;
/// Most of a tool's answer the model gets back.
const MAX_RESULT: usize = 12_000;

const PROMPT: &str = include_str!("view_prompt.md");
const EXAMPLE: &str = include_str!("../../../views/expense_report/src/lib.rs");

/// What to write.
pub struct Job {
    /// what the admin asked for
    pub ask: String,
    pub ledger: Arc<Ledger<MdbxStore>>,
    /// the program whose state it reads
    pub program: Option<ProgramId>,
    /// the view to revise, with its source; a new one otherwise, at `id`
    pub revise: Option<(String, String)>,
    pub id: String,
}

/// What the writing went through, for the admin to follow.
pub enum Event {
    /// what the model said
    Said(String),
    /// a tool it used, and what came of it
    Step(String),
    /// it saved the view (its id), or gave up
    Done(Result<String, String>),
}

/// What the model has made so far.
struct Draft {
    source: String,
    wasm: Option<Vec<u8>>,
}

pub async fn run(
    job: Job,
    provider: Provider,
    client: Arc<Client>,
    state: Arc<AppState>,
    sdk: PathBuf,
    events: impl Fn(Event) + Send + 'static,
) {
    let result = write(&job, &provider, &client, &state, &sdk, &events).await;
    events(Event::Done(result));
}

fn tools() -> Vec<Tool> {
    vec![
        Tool {
            name: "read_state",
            description: "Reads the program's state at a dotted path (like `months.2026-12` or \
                `items.3`), as JSON; the whole state with an empty path. Long answers are cut.",
            parameters: json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"],
            }),
        },
        Tool {
            name: "list_entries",
            description: "Lists the ledger's newest entries, oldest first, as JSON: their kind, \
                values, and when they happened (unix seconds).",
            parameters: json!({
                "type": "object",
                "properties": {
                    "kinds": { "type": "array", "items": { "type": "string" }, "description": "only these kinds; any if empty" },
                    "limit": { "type": "integer", "description": "at most this many, 20 by default" },
                },
            }),
        },
        Tool {
            name: "compile",
            description: "Compiles the view's whole source, one Rust file. Says what rustc said \
                when it doesn't compile; when it does, it's what `try_view` and `save` use.",
            parameters: json!({
                "type": "object",
                "properties": { "source": { "type": "string" } },
                "required": ["source"],
            }),
        },
        Tool {
            name: "try_view",
            description: "Runs the view compiled last on the ledger's real data, as a GET of \
                `path` (under the view, starting with `/`), and says its status, headers and \
                body (cut when long).",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "query": { "type": "string", "description": "the query string, without `?`" },
                    "params": { "type": "object", "additionalProperties": { "type": "string" }, "description": "the view's settings to try it with" },
                },
                "required": ["path"],
            }),
        },
        Tool {
            name: "save",
            description: "Saves the view compiled last, once it works, which ends your work. \
                The admin publishes it from the dashboard.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "what the admin sees it as" },
                    "params": { "type": "object", "additionalProperties": { "type": "string" }, "description": "the settings it reads, with good values to start with" },
                },
                "required": ["title"],
            }),
        },
    ]
}

async fn write(
    job: &Job,
    provider: &Provider,
    client: &Client,
    state: &Arc<AppState>,
    sdk: &PathBuf,
    events: &impl Fn(Event),
) -> Result<String, String> {
    let config = job.ledger.config();
    let program = job
        .program
        .and_then(|id| config.programs.iter().find(|p| p.id == id))
        .map_or("none".to_string(), |p| p.name.clone());
    let system = PROMPT.replace("{{EXAMPLE}}", EXAMPLE);
    let mut first = format!(
        "Write a view of the ledger \"{}\", reading the state of its program \"{program}\".\n\n\
         What the admin wants: {}",
        config.name, job.ask
    );
    if let Some((id, source)) = &job.revise {
        first.push_str(&format!(
            "\n\nIt's a change to the view at /v/{id}, whose source is:\n\n```rust\n{source}\n```"
        ));
    }
    let mut history = vec![Turn::User(first)];
    let mut draft = Draft {
        source: String::new(),
        wasm: None,
    };
    let conversation = crate::settings::random_hex(8);
    let tools = tools();
    for _ in 0..MAX_TURNS {
        let reply = client
            .complete(provider, &conversation, &system, &history, &tools)
            .await?;
        if !reply.text.trim().is_empty() {
            events(Event::Said(reply.text.trim().to_string()));
        }
        if reply.calls.is_empty() {
            return Err(if draft.wasm.is_some() {
                "The model stopped before saving the view.".to_string()
            } else {
                "The model stopped without writing a view that compiles.".to_string()
            });
        }
        let calls = reply.calls.clone();
        history.push(Turn::Assistant {
            text: reply.text,
            calls: reply.calls,
        });
        let mut outcomes = Vec::new();
        let mut saved = None;
        for call in calls {
            let result = use_tool(&call, job, state, sdk, &mut draft).await;
            match &result {
                Ok(Tooled::Saved(id)) => saved = Some(id.clone()),
                Ok(Tooled::Said(_)) | Err(_) => {}
            }
            let (content, error) = match result {
                Ok(Tooled::Said(content)) => (content, false),
                Ok(Tooled::Saved(id)) => (format!("Saved, at /v/{id}."), false),
                Err(err) => (err, true),
            };
            events(Event::Step(step(&call, &content, error)));
            outcomes.push(Outcome {
                id: call.id.clone(),
                content: cut(&content),
                error,
            });
        }
        history.push(Turn::Results(outcomes));
        if let Some(id) = saved {
            // its last words, on what it made (with the tools: Anthropic wants them once
            // they were used)
            if let Ok(reply) = client
                .complete(provider, &conversation, &system, &history, &tools)
                .await
                && !reply.text.trim().is_empty()
            {
                events(Event::Said(reply.text.trim().to_string()));
            }
            return Ok(id);
        }
    }
    Err(format!(
        "The model didn't save a view in {MAX_TURNS} replies."
    ))
}

enum Tooled {
    Said(String),
    Saved(String),
}

/// A line for the admin about a tool the model used.
fn step(call: &Call, content: &str, error: bool) -> String {
    let what = match call.name.as_str() {
        "read_state" => format!(
            "Read the state at \"{}\"",
            call.arguments["path"].as_str().unwrap_or_default()
        ),
        "list_entries" => "Listed entries".to_string(),
        "compile" if error => format!(
            "Compiled: {}",
            content
                .lines()
                .find(|l| l.contains("error"))
                .unwrap_or("it failed")
        ),
        "compile" => "Compiled it".to_string(),
        "try_view" => format!(
            "Tried {}: {}",
            call.arguments["path"].as_str().unwrap_or("/"),
            content.lines().next().unwrap_or_default()
        ),
        "save" => "Saved it".to_string(),
        other => format!("Used {other}"),
    };
    if error && !matches!(call.name.as_str(), "compile" | "try_view") {
        format!("{what}: {}", content.lines().next().unwrap_or_default())
    } else {
        what
    }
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

async fn use_tool(
    call: &Call,
    job: &Job,
    state: &Arc<AppState>,
    sdk: &PathBuf,
    draft: &mut Draft,
) -> Result<Tooled, String> {
    let args = &call.arguments;
    let text = |name: &str| args[name].as_str().unwrap_or_default().to_string();
    match call.name.as_str() {
        "read_state" => {
            let (ledger, program, path) = (job.ledger.clone(), job.program, text("path"));
            let program = program.ok_or("The view reads no program's state.")?;
            blocking(move || {
                ledger
                    .env()
                    .state_json(&program, &path)
                    .map(|v| Tooled::Said(serde_json::to_string_pretty(&v).unwrap_or_default()))
                    .map_err(|e| e.to_string())
            })
            .await
        }
        "list_entries" => {
            let ledger = job.ledger.clone();
            let query = EntriesQuery {
                since: None,
                until: None,
                limit: Some(args["limit"].as_u64().unwrap_or(20).min(200) as usize),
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
                Ok(Tooled::Said(
                    serde_json::to_string_pretty(&json).unwrap_or_default(),
                ))
            })
            .await
        }
        "compile" => {
            let source = text("source");
            if source.trim().is_empty() {
                return Err("The source is empty.".into());
            }
            let sdk = sdk.clone();
            let compiled = {
                let source = source.clone();
                blocking(move || {
                    let toolchain = compile::Toolchain::new(&sdk).map_err(|e| e.to_string())?;
                    compile::view(&source, &toolchain).map_err(|e| e.to_string())
                })
                .await
            };
            draft.source = source;
            match compiled {
                Ok(wasm) => {
                    let size = wasm.len();
                    draft.wasm = Some(wasm);
                    Ok(Tooled::Said(format!("It compiled ({} KiB).", size / 1024)))
                }
                Err(err) => {
                    draft.wasm = None;
                    Err(err)
                }
            }
        }
        "try_view" => {
            let wasm = draft
                .wasm
                .clone()
                .ok_or("Nothing compiled yet: compile it first.")?;
            let mut path = text("path");
            if !path.starts_with('/') {
                path.insert(0, '/');
            }
            let request = ViewRequest {
                method: "GET".into(),
                path,
                query: url::form_urlencoded::parse(text("query").as_bytes())
                    .into_owned()
                    .collect(),
                headers: Vec::new(),
                body: Vec::new(),
                params: params(&args["params"]),
                user: None,
                base: format!("/v/{}", job.id),
            };
            let (state, ledger, program) = (state.clone(), job.ledger.clone(), job.program);
            blocking(move || {
                let response = state.views.try_run(&wasm, ledger, program, &request)?;
                let content_type = response
                    .headers
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case("content-type"))
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default();
                let headers: Vec<String> = response
                    .headers
                    .iter()
                    .map(|(n, v)| format!("{n}: {v}"))
                    .collect();
                let body = match String::from_utf8(response.body.clone()) {
                    Ok(text) => text,
                    Err(_) => format!("({} bytes of {content_type})", response.body.len()),
                };
                Ok(Tooled::Said(format!(
                    "{}\n{}\n\n{body}",
                    response.status,
                    headers.join("\n")
                )))
            })
            .await
        }
        "save" => {
            let wasm = draft
                .wasm
                .clone()
                .ok_or("Nothing compiled yet: compile it first.")?;
            let hash = state.views.add(&wasm)?;
            state.views.save_source(&hash, &draft.source)?;
            let title = text("title");
            let params = params(&args["params"]);
            let ledger = job.ledger.id.to_hex();
            let program = job.program.map(|p| p.to_hex());
            let id = job.id.clone();
            state.settings.change(|s| {
                match s.views.iter_mut().find(|v| v.id == id) {
                    Some(view) => {
                        view.kind = ViewKind::Wasm(hash.clone());
                        if !title.is_empty() {
                            view.title = title.clone();
                        }
                        for (name, value) in &params {
                            view.params.entry(name.clone()).or_insert(value.clone());
                        }
                    }
                    None => s.views.push(View {
                        id: id.clone(),
                        kind: ViewKind::Wasm(hash.clone()),
                        enabled: false,
                        title: title.clone(),
                        ledger: Some(ledger.clone()),
                        program: program.clone(),
                        params: params.clone(),
                        // only for the users the admin picks, until they say otherwise
                        users: Some(Vec::new()),
                        link: None,
                        session_days: 7,
                    }),
                }
                Ok(())
            })?;
            state.views.keep(&state.settings.get().views);
            Ok(Tooled::Saved(id))
        }
        other => Err(format!("There's no tool called {other}.")),
    }
}

fn params(value: &Value) -> BTreeMap<String, String> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| {
            (
                k.clone(),
                v.as_str()
                    .map(String::from)
                    .unwrap_or_else(|| v.to_string()),
            )
        })
        .collect()
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
}
