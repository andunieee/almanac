//! Programs written as one file of Rust: trying one out on entries in a throwaway ledger, and a
//! model writing one (a new one, or a change to one), with tools to compile it, try it on made
//! up entries and on a ledger's real ones, and save it.

use crate::{
    agent::{self, Event, Tooled, blocking},
    llm::{Call, Client, Provider, Tool},
    writer::{compile_source, first_error},
};
use rigatonn::{
    Author, Config, MdbxStore, MemStore, Member, ModuleHash, Modules, Program, Query,
    RunEnvironment,
};
use rigatonn_common::{
    entry::{Entry, EntryId, PeerPrefix},
    rmp_json,
};
use rigatonn_node::Ledger;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

/// Replies before the model has to be done.
const MAX_TURNS: usize = 30;
/// The most entries a try runs.
const MAX_TRIED: usize = 500;

const PROMPT: &str = include_str!("program_prompt.md");
/// A program to start from, or to show models what one is like.
pub const EXAMPLE: &str = include_str!("program_example.rs");

/// An entry to try a program on.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TryEntry {
    pub kind: String,
    #[serde(default)]
    pub values: serde_json::Map<String, Value>,
    /// when it happened, unix seconds; a second after the one before if it's not given
    #[serde(default)]
    pub when: Option<u64>,
}

/// What came of trying a program on entries.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tried {
    /// the state they built
    pub state: Value,
    /// the entries it skipped (by their place in the list), and why
    pub skipped: Vec<(usize, String)>,
    /// the entry it halted at, and why: those after it weren't run
    pub halted: Option<(usize, String)>,
    /// the fuel it burned
    pub fuel: u64,
}

/// Runs `wasm` over `entries`, in a ledger of its own that's thrown away after. Blocks while
/// it runs.
pub fn try_entries(wasm: &[u8], entries: &[TryEntry]) -> Result<Tried, String> {
    let mut secret = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut secret);
    let author = Author::from_secret(secret);
    let first = Config::first(
        Member {
            key: author.public(),
            name: String::new(),
        },
        "Try",
        vec![Program::new("Try", wasm)],
    );
    let chain = vec![author.sign_config(first)];
    let ledger = chain[0].config.ledger;
    let modules = Modules::from([(ModuleHash::of(wasm), wasm.to_vec())]);
    let mut env =
        RunEnvironment::<MemStore>::join(std::path::Path::new(""), &modules, author.clone(), chain)
            .map_err(|e| e.to_string())?;
    let program = env.config().programs[0].id;
    let meter = env.fuel_meter();

    // signed as if they came from a peer, and applied all at once: that reports both the
    // entries skipped and the one the program halted at, which adding them here doesn't tell
    // apart. They happened a while ago, so none is in the future.
    let mut when = rigatonn::now_secs() - entries.len() as u64 - 1;
    let mut ids = Vec::new();
    let mut signed = Vec::new();
    for (at, entry) in entries.iter().take(MAX_TRIED).enumerate() {
        when = entry.when.unwrap_or(when + 1);
        let id = EntryId::new(when, at as u16, rand::random());
        let mut made = Entry {
            id,
            version: id,
            author: PeerPrefix::default(),
            kind: entry.kind.clone(),
            values: entry
                .values
                .iter()
                .map(|(k, v)| (k.clone(), rmp_json::json_value_to_rmp_value(v)))
                .collect(),
            void: false,
            signature: None,
            until: None,
        };
        author.sign(&mut made, &ledger);
        ids.push(id);
        signed.push(made);
    }
    let at = |id: &EntryId| ids.iter().position(|i| i == id).unwrap_or(usize::MAX);
    let peer = env.peer();
    env.store_log(signed, peer).map_err(|e| e.to_string())?;
    let report = env.catch_up().map_err(|e| e.to_string())?;
    let mut skipped: Vec<(usize, String)> = report
        .failed
        .iter()
        .map(|(id, why)| (at(id), why.clone()))
        .collect();
    skipped.sort();
    Ok(Tried {
        state: env.state_json(&program, "").map_err(|e| e.to_string())?,
        skipped,
        halted: report
            .halted
            .first()
            .map(|(_, id, why)| (at(id), why.clone())),
        fuel: meter.load(Ordering::Relaxed),
    })
}

/// The live entries of `ledger`, oldest first, to try a program on.
pub fn entries_of(ledger: &Ledger<MdbxStore>) -> Result<Vec<TryEntry>, String> {
    let entries = ledger
        .env()
        .entries(Query::ALL)
        .map_err(|e| e.to_string())?;
    Ok(entries
        .into_iter()
        .map(|e| TryEntry {
            when: Some(e.when()),
            values: e
                .values
                .iter()
                .map(|(k, v)| (k.clone(), rmp_json::rmp_value_to_json_value(v)))
                .collect(),
            kind: e.kind,
        })
        .collect())
}

/// What to write.
pub struct Job {
    /// what was asked for
    pub ask: String,
    /// the source to change; a new program otherwise
    pub revise: Option<String>,
    /// the ledger it's for, whose entries it's tried on, if it's for one already
    pub ledger: Option<Arc<Ledger<MdbxStore>>>,
    /// the fuel its tries burn, for the server to charge
    pub fuel: Arc<AtomicU64>,
}

/// A program the model saved.
pub struct Saved {
    pub name: String,
    pub source: String,
    pub wasm: Vec<u8>,
}

/// What the model has made so far.
struct Draft {
    source: String,
    wasm: Option<Vec<u8>>,
}

struct Writer<'a, F> {
    job: &'a Job,
    sdk: PathBuf,
    draft: Draft,
    save: F,
}

/// Has the model write the program `job` asks for, telling `events` how it goes. `save` does
/// what's to be done with it once the model saves it (founding a ledger with it, or changing
/// a ledger's program), and says what it made.
pub async fn run(
    job: Job,
    provider: Provider,
    client: Arc<Client>,
    sdk: PathBuf,
    save: impl Fn(Saved) -> Result<String, String> + Send,
    events: impl Fn(Event) + Send + Sync,
) {
    let system = PROMPT.replace("{{EXAMPLE}}", EXAMPLE);
    let mut task = format!("Write a program. What's wanted: {}", job.ask);
    if let Some(source) = &job.revise {
        task = format!(
            "Change this program. What's wanted: {}\n\nIts source is:\n\n```rust\n{source}\n```",
            job.ask
        );
    }
    if let Some(ledger) = &job.ledger {
        task.push_str(&format!(
            "\n\nIt's for the ledger \"{}\", which has entries: `try_ledger` runs it on them.",
            ledger.name()
        ));
    }
    let mut writer = Writer {
        job: &job,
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
            name: "compile",
            description: "Compiles the program's whole source, one Rust file. Says what rustc \
                said when it doesn't compile; when it does, it's what `try_entries`, \
                `try_ledger` and `save` use.",
            parameters: json!({
                "type": "object",
                "properties": { "source": { "type": "string" } },
                "required": ["source"],
            }),
        },
        Tool {
            name: "try_entries",
            description: "Runs the program compiled last over these entries, in order, in a \
                ledger of its own, and says the state they built, the entries it skipped (by \
                their place in the list, from 0) and why, and whether it halted.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "entries": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "kind": { "type": "string" },
                                "values": { "type": "object", "description": "the entry's values: strings, numbers, booleans" },
                                "when": { "type": "integer", "description": "unix seconds; a second after the one before if left out" },
                            },
                            "required": ["kind"],
                        },
                    },
                },
                "required": ["entries"],
            }),
        },
        Tool {
            name: "try_ledger",
            description: "Runs the program compiled last over the ledger's real entries, and \
                says the same as `try_entries`, with the entries it skipped.",
            parameters: json!({ "type": "object", "properties": {} }),
        },
        Tool {
            name: "save",
            description: "Saves the program compiled last, once it works, which ends your work.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "a short name for it, like `expenses`" },
                },
                "required": ["name"],
            }),
        },
    ]
}

impl<F: Fn(Saved) -> Result<String, String> + Send> agent::Tools for Writer<'_, F> {
    fn tools(&self) -> Vec<Tool> {
        tools()
    }

    async fn call(&mut self, call: &Call) -> Result<Tooled, String> {
        let args = &call.arguments;
        match call.name.as_str() {
            "compile" => {
                let source = args["source"].as_str().unwrap_or_default().to_string();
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
            "try_entries" | "try_ledger" => {
                let wasm = self
                    .draft
                    .wasm
                    .clone()
                    .ok_or("Nothing compiled yet: compile it first.")?;
                let entries = if call.name == "try_entries" {
                    serde_json::from_value::<Vec<TryEntry>>(args["entries"].clone())
                        .map_err(|e| format!("Those aren't entries: {e}"))?
                } else {
                    let ledger = self.job.ledger.clone().ok_or("There's no ledger yet.")?;
                    blocking(move || entries_of(&ledger)).await?
                };
                let fuel = self.job.fuel.clone();
                blocking(move || {
                    let tried = try_entries(&wasm, &entries)?;
                    fuel.fetch_add(tried.fuel, Ordering::Relaxed);
                    let mut said = format!(
                        "State:\n{}\n",
                        serde_json::to_string_pretty(&tried.state).unwrap_or_default()
                    );
                    if entries.len() > MAX_TRIED {
                        said.push_str(&format!("Only the first {MAX_TRIED} entries ran.\n"));
                    }
                    for (at, why) in &tried.skipped {
                        said.push_str(&format!("Skipped entry {at}: {why}\n"));
                    }
                    if let Some((at, why)) = &tried.halted {
                        said.push_str(&format!("Halted at entry {at}: {why}\n"));
                    }
                    Ok(Tooled::Said(said))
                })
                .await
            }
            "save" => {
                let wasm = self
                    .draft
                    .wasm
                    .clone()
                    .ok_or("Nothing compiled yet: compile it first.")?;
                let name = args["name"]
                    .as_str()
                    .unwrap_or("program")
                    .trim()
                    .to_string();
                let made = (self.save)(Saved {
                    name,
                    source: self.draft.source.clone(),
                    wasm,
                })?;
                Ok(Tooled::Done(made))
            }
            other => Err(format!("There's no tool called {other}.")),
        }
    }

    fn step(&self, call: &Call, content: &str, error: bool) -> String {
        match call.name.as_str() {
            "compile" if error => format!("Compiled: {}", first_error(content)),
            "compile" => "Compiled it".to_string(),
            "try_entries" | "try_ledger" if error => {
                format!("Tried it: {}", content.lines().next().unwrap_or_default())
            }
            "try_entries" => format!(
                "Tried it on {} entries",
                call.arguments["entries"].as_array().map_or(0, Vec::len)
            ),
            "try_ledger" => "Tried it on the ledger's entries".to_string(),
            "save" if error => format!("Saving: {}", content.lines().next().unwrap_or_default()),
            "save" => "Saved it".to_string(),
            other => format!("Used {other}"),
        }
    }

    fn unfinished(&self) -> String {
        if self.draft.wasm.is_some() {
            "The model stopped before saving the program.".to_string()
        } else {
            "The model stopped without writing a program that compiles.".to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compile::{self, Toolchain};

    /// What `just wasm-sdk` builds, if it was run.
    fn toolchain() -> Option<Toolchain> {
        let sdk = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/wasm-sdk");
        Toolchain::new(&sdk)
            .inspect_err(|err| eprintln!("skipped: {err}"))
            .ok()
    }

    #[test]
    fn the_example_compiles_and_counts() {
        let Some(toolchain) = toolchain() else {
            return;
        };
        let wasm = compile::module(EXAMPLE, &toolchain).unwrap();
        let entry = |kind: &str, values: Value| TryEntry {
            kind: kind.into(),
            values: values.as_object().unwrap().clone(),
            when: None,
        };
        let tried = try_entries(
            &wasm,
            &[
                entry("count", json!({"item": "apples", "n": 3})),
                entry("count", json!({"item": "pears"})),
                entry("count", json!({"n": 2})),
                entry("uncount", json!({"item": "apples", "n": 5})),
                entry("uncount", json!({"item": "apples"})),
            ],
        )
        .unwrap();
        assert_eq!(
            tried.state,
            json!({"items": {"apples": 2, "pears": 1}, "total": 3})
        );
        let skipped: Vec<usize> = tried.skipped.iter().map(|(at, _)| *at).collect();
        assert_eq!(skipped, vec![2, 3]);
        assert!(tried.halted.is_none() && tried.fuel > 0);
    }
}
