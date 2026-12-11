//! A model writing a view: it reads the ledger's state and entries, writes the view's source,
//! compiles it, tries it on the real data, and saves it, with the tools below, until it's done
//! or out of turns.

use crate::{
    agent::{self, Event, Tooled, blocking},
    compile,
    llm::{Call, Client, Provider, Tool},
    views::{self, Views},
};
use rigatonn::{MdbxStore, ProgramId};
use rigatonn_common::view::{EntriesQuery, ViewRequest};
use rigatonn_node::Ledger;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

/// Replies before the model has to be done.
const MAX_TURNS: usize = 24;

const PROMPT: &str = include_str!("view_prompt.md");
const EXAMPLE: &str = include_str!("../../../wasm/views/expense_report/src/lib.rs");

/// What to write.
pub struct Job {
    /// what was asked for
    pub ask: String,
    pub ledger: Arc<Ledger<MdbxStore>>,
    /// the program whose state it reads
    pub program: Option<ProgramId>,
    /// the view to revise, with its source; a new one otherwise, at `id`
    pub revise: Option<(String, String)>,
    pub id: String,
}

/// A view the model saved: its module is kept in the [`Views`] (with its source), and the
/// server keeps the rest.
pub struct Saved {
    pub id: String,
    /// its module's
    pub hash: String,
    pub title: String,
    /// the settings it reads, with values to start with
    pub params: BTreeMap<String, String>,
    pub ledger: String,
    pub program: Option<String>,
}

/// What the model has made so far.
struct Draft {
    source: String,
    wasm: Option<Vec<u8>>,
}

struct Writer<'a, F> {
    job: &'a Job,
    views: Arc<Views>,
    sdk: PathBuf,
    draft: Draft,
    save: F,
}

/// Has the model write the view `job` asks for, telling `events` how it goes. `save` keeps
/// it, once the model saves it.
pub async fn run(
    job: Job,
    provider: Provider,
    client: Arc<Client>,
    views: Arc<Views>,
    sdk: PathBuf,
    save: impl Fn(Saved) -> Result<(), String> + Send,
    events: impl Fn(Event) + Send + Sync,
) {
    let config = job.ledger.config();
    let program = job
        .program
        .and_then(|id| config.programs.iter().find(|p| p.id == id))
        .map_or("none".to_string(), |p| p.name.clone());
    let system = PROMPT.replace("{{EXAMPLE}}", EXAMPLE);
    let mut task = format!(
        "Write a view of the ledger \"{}\", reading the state of its program \"{program}\".\n\n\
         What's wanted: {}",
        config.name, job.ask
    );
    if let Some((id, source)) = &job.revise {
        task.push_str(&format!(
            "\n\nIt's a change to the view {id}, whose source is:\n\n```rust\n{source}\n```"
        ));
    }
    let mut writer = Writer {
        job: &job,
        views,
        sdk,
        draft: Draft {
            source: String::new(),
            wasm: None,
        },
        save,
    };
    let _ = agent::run(
        &client,
        &provider,
        &system,
        task,
        &mut writer,
        MAX_TURNS,
        &events,
    )
    .await;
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
                It is published from the dashboard.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "what it is called in the dashboard" },
                    "params": { "type": "object", "additionalProperties": { "type": "string" }, "description": "the settings it reads, with good values to start with" },
                },
                "required": ["title"],
            }),
        },
    ]
}

impl<F: Fn(Saved) -> Result<(), String> + Send> agent::Tools for Writer<'_, F> {
    fn tools(&self) -> Vec<Tool> {
        tools()
    }

    async fn call(&mut self, call: &Call) -> Result<Tooled, String> {
        let args = &call.arguments;
        let text = |name: &str| args[name].as_str().unwrap_or_default().to_string();
        let job = self.job;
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
                let compiled = compile_source(&source, &self.sdk).await;
                self.draft.source = source;
                match compiled {
                    Ok(wasm) => {
                        let size = wasm.len();
                        self.draft.wasm = Some(wasm);
                        Ok(Tooled::Said(format!("It compiled ({} KiB).", size / 1024)))
                    }
                    Err(err) => {
                        self.draft.wasm = None;
                        Err(err)
                    }
                }
            }
            "try_view" => {
                let wasm = self
                    .draft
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
                    query: views::url_decode_pairs(&text("query")),
                    headers: Vec::new(),
                    body: Vec::new(),
                    params: params(&args["params"]),
                    user: None,
                    base: format!("/v/{}", job.id),
                };
                let (views, ledger, program) =
                    (self.views.clone(), job.ledger.clone(), job.program);
                blocking(move || {
                    let response = views.try_run(&wasm, ledger, program, &request)?;
                    Ok(Tooled::Said(describe(&response)))
                })
                .await
            }
            "save" => {
                let wasm = self
                    .draft
                    .wasm
                    .clone()
                    .ok_or("Nothing compiled yet: compile it first.")?;
                let hash = self.views.add(&wasm)?;
                self.views.save_source(&hash, &self.draft.source)?;
                (self.save)(Saved {
                    id: job.id.clone(),
                    hash,
                    title: text("title"),
                    params: params(&args["params"]),
                    ledger: job.ledger.id.to_hex(),
                    program: job.program.map(|p| p.to_hex()),
                })?;
                Ok(Tooled::Done(job.id.clone()))
            }
            other => Err(format!("There's no tool called {other}.")),
        }
    }

    fn step(&self, call: &Call, content: &str, error: bool) -> String {
        let what = match call.name.as_str() {
            "read_state" => format!(
                "Read the state at \"{}\"",
                call.arguments["path"].as_str().unwrap_or_default()
            ),
            "list_entries" => "Listed entries".to_string(),
            "compile" if error => format!("Compiled: {}", first_error(content)),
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

    fn unfinished(&self) -> String {
        if self.draft.wasm.is_some() {
            "The model stopped before saving the view.".to_string()
        } else {
            "The model stopped without writing a view that compiles.".to_string()
        }
    }
}

/// The line of what rustc said that says what's wrong.
pub(crate) fn first_error(diagnostics: &str) -> &str {
    diagnostics
        .lines()
        .find(|l| l.contains("error"))
        .unwrap_or("it failed")
}

/// Compiles a whole source with the SDK in `sdk`.
pub(crate) async fn compile_source(source: &str, sdk: &std::path::Path) -> Result<Vec<u8>, String> {
    if source.trim().is_empty() {
        return Err("The source is empty.".into());
    }
    let (source, sdk) = (source.to_string(), sdk.to_path_buf());
    blocking(move || {
        let toolchain = compile::Toolchain::new(&sdk).map_err(|e| e.to_string())?;
        compile::module(&source, &toolchain).map_err(|e| e.to_string())
    })
    .await
}

/// A view's answer, as the model reads it: status, headers and body.
fn describe(response: &rigatonn_common::view::ViewResponse) -> String {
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
    format!("{}\n{}\n\n{body}", response.status, headers.join("\n"))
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
