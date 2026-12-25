//! Ledgers' modules written as one file of Rust each: [`compile`] turns one into a wasm module, in
//! a sandbox, and a model works with tools to write them ([`llm::agent`]). [`programs`] are all
//! of a ledger's programs as files, which its config keeps the sources of, and which a model
//! edits with whoever leads the ledger, in the admin app and on the hosted service, with tools
//! to read the ledger, compile what it writes and try it out. [`simulation`] is where programs
//! are tried: a throwaway ledger running them, whose views can be used as the apps use them,
//! by hand or by [`script`]s. [`states`] tries a state module out on entries.

pub mod compile;
pub mod fetch;
pub mod merge;
pub mod programs;
pub mod project;
#[cfg(target_os = "linux")]
mod sandbox;
pub mod script;
pub mod setup;
pub mod simulation;
pub mod states;

pub use almanac_llm as llm;

use llm::{Call, Tool, agent::arguments};
use almanac::Store;
use almanac_common::report::EntriesQuery;
use almanac_node::Ledger;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

/// A store of ledgers the writers can work on, from the threads they work on.
pub trait LedgerStore: Store + Send + Sync + 'static {}

impl<S: Store + Send + Sync + 'static> LedgerStore for S {}

/// Runs blocking work (wasm, rustc, the database) off the async runtime.
pub async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
}

pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut buf);
    almanac_common::entry::to_hex(&buf)
}

/// The line of what rustc said that says what's wrong.
pub(crate) fn first_error(diagnostics: &str) -> &str {
    diagnostics
        .lines()
        .find(|l| l.contains("error"))
        .unwrap_or("it failed")
}

/// Compiles a whole source with the SDK in `sdk`.
pub async fn compile_source(source: &str, sdk: &Path) -> Result<Vec<u8>, String> {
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

/// The tools that read the ledger: its state, and its entries.
pub(crate) fn reading_tools() -> Vec<Tool> {
    vec![
        Tool {
            name: "read_state",
            description: "Reads the ledger's state at a dotted path (like `months.2026-12` or \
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
    ]
}

/// Uses one of the [`reading_tools`], if `call` is one of them.
pub(crate) async fn read<S: LedgerStore>(
    ledger: &Arc<Ledger<S>>,
    call: &Call,
) -> Option<Result<String, String>> {
    let ledger = ledger.clone();
    Some(match call.name.as_str() {
        "read_state" => {
            let ReadState { path } = match arguments(call) {
                Ok(args) => args,
                Err(err) => return Some(Err(err)),
            };
            blocking(move || {
                ledger
                    .env()
                    .state_json(&path)
                    .map(|v| serde_json::to_string_pretty(&v).unwrap_or_default())
                    .map_err(|e| e.to_string())
            })
            .await
        }
        "list_entries" => {
            let ListEntries { limit, kinds } = match arguments(call) {
                Ok(args) => args,
                Err(err) => return Some(Err(err)),
            };
            let query = EntriesQuery {
                since: None,
                until: None,
                limit: Some(limit.unwrap_or(20).min(200) as usize),
                kinds: kinds.unwrap_or_default(),
            };
            blocking(move || {
                let entries =
                    almanac_node::reports::entries(&ledger, &query).map_err(|e| e.to_string())?;
                let json: Vec<_> = entries
                    .into_iter()
                    .map(almanac_common::entry::entry_to_json)
                    .collect();
                Ok(serde_json::to_string_pretty(&json).unwrap_or_default())
            })
            .await
        }
        _ => return None,
    })
}

#[derive(Deserialize)]
struct ReadState {
    #[serde(default)]
    path: String,
}

#[derive(Deserialize)]
struct ListEntries {
    limit: Option<u64>,
    kinds: Option<Vec<String>>,
}

/// What a step that read the ledger was, for whoever follows the work.
pub(crate) fn read_step(name: &str, args: &Value) -> Option<String> {
    match name {
        "read_state" => Some(format!(
            "Read the state at \"{}\"",
            args["path"].as_str().unwrap_or_default()
        )),
        "list_entries" => Some("Listed entries".to_string()),
        _ => None,
    }
}
