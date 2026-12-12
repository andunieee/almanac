//! Models writing a ledger's modules, each one file of Rust, with tools to read the ledger, to
//! compile what they write and to try it on the ledger's data, until it works:
//!
//! - [`states`]: state modules, for a new ledger or a change to one's;
//! - [`uis`]: UIs, which show the state and ask for entries, and [`forms`], which describe the
//!   entries a state module takes;
//! - [`views`]: views, which answer HTTP with what the ledger holds (pages, reports, files).
//!
//! [`compile`] turns the one file into a wasm module, in a sandbox, and [`agent`] has the model
//! work with the tools until it's done. [`ledger`] runs the right one for a module of a ledger,
//! and puts what it wrote in place. Servers and the desktop app run them, each with its own
//! store of ledgers.

pub mod agent;
pub mod compile;
pub mod forms;
pub mod ledger;
#[cfg(target_os = "linux")]
mod sandbox;
pub mod states;
pub mod text_ui;
pub mod uis;
pub mod views;

pub use rigatonn_llm as llm;

use agent::{Tooled, blocking};
use llm::Tool;
use rigatonn::Store;
use rigatonn_common::view::EntriesQuery;
use rigatonn_node::Ledger;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, sync::Arc};

/// A store of ledgers the writers can work on, from the threads they work on.
pub trait LedgerStore: Store + Send + Sync + 'static {}

impl<S: Store + Send + Sync + 'static> LedgerStore for S {}

pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut buf);
    rigatonn_common::entry::to_hex(&buf)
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

/// What the model has written so far: the source it compiled last, and what it compiled to.
#[derive(Default)]
pub(crate) struct Draft {
    pub source: String,
    pub wasm: Option<Vec<u8>>,
}

impl Draft {
    /// Compiles `source`, keeping it, and what it compiled to if it did.
    pub async fn compile(&mut self, source: String, sdk: &Path) -> Result<Tooled, String> {
        let compiled = compile_source(&source, sdk).await;
        self.source = source;
        match compiled {
            Ok(wasm) => {
                let size = wasm.len();
                self.wasm = Some(wasm);
                Ok(Tooled::Said(format!("It compiled ({} KiB).", size / 1024)))
            }
            Err(err) => {
                self.wasm = None;
                Err(err)
            }
        }
    }

    /// What it compiled to last.
    pub fn wasm(&self) -> Result<Vec<u8>, String> {
        self.wasm
            .clone()
            .ok_or_else(|| "Nothing compiled yet: compile it first.".into())
    }
}

/// The tool that compiles the draft, described as `description` says.
pub(crate) fn compile_tool(description: &'static str) -> Tool {
    Tool {
        name: "compile",
        description,
        parameters: json!({
            "type": "object",
            "properties": { "source": { "type": "string" } },
            "required": ["source"],
        }),
    }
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
    name: &str,
    args: &Value,
) -> Option<Result<Tooled, String>> {
    let ledger = ledger.clone();
    Some(match name {
        "read_state" => {
            let path = args["path"].as_str().unwrap_or_default().to_string();
            blocking(move || {
                ledger
                    .env()
                    .state_json(&path)
                    .map(|v| Tooled::Said(serde_json::to_string_pretty(&v).unwrap_or_default()))
                    .map_err(|e| e.to_string())
            })
            .await
        }
        "list_entries" => {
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
                let entries =
                    rigatonn_node::views::entries(&ledger, &query).map_err(|e| e.to_string())?;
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
        _ => return None,
    })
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

/// A JSON object of settings, as strings.
pub(crate) fn params(value: &Value) -> BTreeMap<String, String> {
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

#[cfg(test)]
pub(crate) mod testing {
    use rigatonn::{Author, MdbxStore};
    use rigatonn_node::{Ledger, Library};
    use std::sync::Arc;

    /// A ledger running the example state module `state`, with `entries` (kinds and values as
    /// JSON) added, and the directory it's kept in.
    pub fn ledger(
        state: &str,
        entries: &[(&str, serde_json::Value)],
    ) -> (Arc<Ledger<MdbxStore>>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let (library, _) =
            Library::<MdbxStore>::open(dir.path(), Author::from_secret([7; 32])).unwrap();
        let ledger = library
            .found("Try", "", rigatonn_node::testing::state(state))
            .unwrap();
        for (kind, values) in entries {
            let values = values
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        rigatonn_common::rmp_json::json_value_to_rmp_value(v),
                    )
                })
                .collect();
            ledger.env().add(kind.to_string(), values, None).unwrap();
        }
        (ledger, dir)
    }
}
