//! A model writing a report: it reads the ledger's state and entries, writes the report's source,
//! compiles it, tries it on the real data, and saves it, with the tools below, until it's done
//! or out of turns.

use crate::{
    Draft, LedgerStore,
    agent::{self, Event, Tooled, blocking},
    compile_tool, first_error,
    llm::{Call, Client, Provider, Tool},
    params, read, read_step, reading_tools,
};
use rigatonn::ReportHost;
use rigatonn_common::report::{ReportRequest, ReportResponse};
use rigatonn_node::{Ledger, reports::LedgerSource};
use serde_json::json;
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

/// Replies before the model has to be done.
const MAX_TURNS: usize = 24;

const PROMPT: &str = include_str!("report_prompt.md");
const EXAMPLE: &str = include_str!("../../../wasm/reports/expense_report/src/lib.rs");

/// What to write.
pub struct Job<S: LedgerStore> {
    /// what was asked for
    pub ask: String,
    pub ledger: Arc<Ledger<S>>,
    /// the report to revise, with its source; a new one otherwise, at `id`
    pub revise: Option<(String, String)>,
    pub id: String,
}

/// A report the model saved, for whoever asked for it to keep.
pub struct Saved {
    pub id: String,
    pub source: String,
    pub wasm: Vec<u8>,
    pub title: String,
    /// the settings it reads, with values to start with
    pub params: BTreeMap<String, String>,
    pub ledger: String,
}

struct Writer<'a, S: LedgerStore, F> {
    job: &'a Job<S>,
    host: ReportHost,
    sdk: PathBuf,
    draft: Draft,
    save: F,
}

/// Has the model write the report `job` asks for, telling `events` how it goes. `save` keeps
/// it, once the model saves it.
pub async fn run<S: LedgerStore>(
    job: Job<S>,
    provider: Provider,
    client: Arc<Client>,
    sdk: PathBuf,
    save: impl Fn(Saved) -> Result<(), String> + Send,
    events: impl Fn(Event) + Send + Sync,
) {
    let config = job.ledger.config();
    let system = PROMPT.replace("{{EXAMPLE}}", EXAMPLE);
    let mut task = format!(
        "Write a report of the ledger \"{}\", reading its state.\n\nWhat's wanted: {}",
        config.name, job.ask
    );
    if let Some((id, source)) = &job.revise {
        task.push_str(&format!(
            "\n\nIt's a change to the report {id}, whose source is:\n\n```rust\n{source}\n```"
        ));
    }
    let host = match ReportHost::new() {
        Ok(host) => host,
        Err(err) => return events(Event::Done(Err(format!("Reports can't run here: {err}")))),
    };
    let mut writer = Writer {
        job: &job,
        host,
        sdk,
        draft: Draft::default(),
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
    let mut tools = reading_tools();
    tools.extend([
        compile_tool(
            "Compiles the report's whole source, one Rust file. Says what rustc said when it \
             doesn't compile; when it does, it's what `try_report` and `save` use.",
        ),
        Tool {
            name: "try_report",
            description: "Runs the report compiled last on the ledger's real data, as a GET of \
                `path` (under the report, starting with `/`), and says its status, headers and \
                body (cut when long).",
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "query": { "type": "string", "description": "the query string, without `?`" },
                    "params": { "type": "object", "additionalProperties": { "type": "string" }, "description": "the report's settings to try it with" },
                },
                "required": ["path"],
            }),
        },
        Tool {
            name: "save",
            description: "Saves the report compiled last, once it works, which ends your work. \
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
    ]);
    tools
}

impl<S: LedgerStore, F: Fn(Saved) -> Result<(), String> + Send> agent::Tools for Writer<'_, S, F> {
    fn tools(&self) -> Vec<Tool> {
        tools()
    }

    async fn call(&mut self, call: &Call) -> Result<Tooled, String> {
        let args = &call.arguments;
        let text = |name: &str| args[name].as_str().unwrap_or_default().to_string();
        let job = self.job;
        if let Some(read) = read(&job.ledger, &call.name, args).await {
            return read;
        }
        match call.name.as_str() {
            "compile" => self.draft.compile(text("source"), &self.sdk).await,
            "try_report" => {
                let wasm = self.draft.wasm()?;
                let mut path = text("path");
                if !path.starts_with('/') {
                    path.insert(0, '/');
                }
                let request = ReportRequest {
                    method: "GET".into(),
                    path,
                    query: url_decode_pairs(&text("query")),
                    headers: Vec::new(),
                    body: Vec::new(),
                    params: params(&args["params"]),
                    user: None,
                    base: format!("/v/{}", job.id),
                };
                let (host, ledger) = (self.host.clone(), job.ledger.clone());
                blocking(move || {
                    let module = host.compile(&wasm).map_err(|e| e.to_string())?;
                    let response = host
                        .run(&module, LedgerSource(ledger), &request)
                        .map_err(|e| e.to_string())?;
                    Ok(Tooled::Said(describe(&response)))
                })
                .await
            }
            "save" => {
                (self.save)(Saved {
                    id: job.id.clone(),
                    source: self.draft.source.clone(),
                    wasm: self.draft.wasm()?,
                    title: text("title"),
                    params: params(&args["params"]),
                    ledger: job.ledger.id.to_hex(),
                })?;
                Ok(Tooled::Done(job.id.clone()))
            }
            other => Err(format!("There's no tool called {other}.")),
        }
    }

    fn step(&self, call: &Call, content: &str, error: bool) -> String {
        let what = match call.name.as_str() {
            name if read_step(name, &call.arguments).is_some() => {
                read_step(name, &call.arguments).unwrap_or_default()
            }
            "compile" if error => format!("Compiled: {}", first_error(content)),
            "compile" => "Compiled it".to_string(),
            "try_report" => format!(
                "Tried {}: {}",
                call.arguments["path"].as_str().unwrap_or("/"),
                content.lines().next().unwrap_or_default()
            ),
            "save" => "Saved it".to_string(),
            other => format!("Used {other}"),
        };
        if error && !matches!(call.name.as_str(), "compile" | "try_report") {
            format!("{what}: {}", content.lines().next().unwrap_or_default())
        } else {
            what
        }
    }

    fn unfinished(&self) -> String {
        if self.draft.wasm.is_some() {
            "The model stopped before saving the report.".to_string()
        } else {
            "The model stopped without writing a report that compiles.".to_string()
        }
    }
}

/// A report's answer, as the model reads it: status, headers and body.
fn describe(response: &ReportResponse) -> String {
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

fn url_decode_pairs(query: &str) -> Vec<(String, String)> {
    url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}
