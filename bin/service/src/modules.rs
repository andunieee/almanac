//! Where the state modules of new ledgers (and new builds of state modules) come from, with their
//! forms when they have some: a template, the state module of one of the user's ledgers, or source
//! they wrote, compiled here (see `rigatonn_serve::compile`). Compiled modules are kept by the hash
//! of their source, so a source is only ever compiled once; the sources are kept by module, for
//! their user to change them later.

use crate::{auth::Caller, billing::Metric, state::AppState};
use rigatonn::ModuleHash;
use rigatonn_serve::{ApiError, compile};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// A state module to start from.
#[derive(Clone, Debug, Serialize)]
pub struct Template {
    pub id: &'static str,
    pub name: &'static str,
    /// what it does: the first sentence of its doc comment
    pub description: String,
    #[serde(skip)]
    pub source: &'static str,
    /// the source of its forms, which describe the entries it takes
    #[serde(skip)]
    pub forms: &'static str,
}

const SOURCES: &[(&str, &str, &str, &str)] = &[
    (
        "counter",
        "Counter",
        include_str!("../templates/counter.rs"),
        include_str!("../templates/counter_forms.rs"),
    ),
    (
        "expenses",
        "Shared expenses",
        include_str!("../templates/expenses.rs"),
        include_str!("../templates/expenses_forms.rs"),
    ),
    (
        "todo",
        "To-do list",
        include_str!("../templates/todo.rs"),
        include_str!("../templates/todo_forms.rs"),
    ),
    (
        "inventory",
        "Inventory",
        include_str!("../templates/inventory.rs"),
        include_str!("../templates/inventory_forms.rs"),
    ),
    (
        "habits",
        "Habits",
        include_str!("../templates/habits.rs"),
        include_str!("../templates/habits_forms.rs"),
    ),
];

pub fn templates() -> Vec<Template> {
    SOURCES
        .iter()
        .map(|(id, name, source, forms)| Template {
            id,
            name,
            description: description(source),
            source,
            forms,
        })
        .collect()
}

pub fn template(id: &str) -> Option<Template> {
    templates().into_iter().find(|t| t.id == id)
}

/// The first sentence of a source's `//!` comment, after its title.
fn description(source: &str) -> String {
    let doc: Vec<&str> = source
        .lines()
        .map_while(|l| l.strip_prefix("//!"))
        .map(str::trim)
        .take_while(|l| !l.is_empty())
        .collect();
    let doc = doc.join(" ").replace('`', "");
    let rest = doc.split_once(": ").map_or(doc.as_str(), |(_, rest)| rest);
    let rest = rest.split_inclusive(". ").next().unwrap_or(rest).trim_end();
    let mut chars = rest.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Where a state module comes from.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum From {
    Template(String),
    /// the state module of one of the user's ledgers, by its id
    Ledger(String),
    Source(String),
}

/// A state module, ready to run.
pub struct Made {
    pub wasm: Vec<u8>,
    /// its source, if it's known
    pub source: Option<String>,
    /// the forms that go with it, which describe the entries it takes, if it has some
    pub forms: Option<Vec<u8>>,
}

/// The state module `from` says, compiled if it must be.
pub async fn make(state: &AppState, caller: &Caller, from: From) -> Result<Made, ApiError> {
    match from {
        From::Template(id) => {
            let template = template(&id).ok_or_else(|| ApiError::not_found("no such template"))?;
            Ok(Made {
                wasm: compiled(state, caller, template.source).await?,
                source: Some(template.source.to_string()),
                forms: Some(compiled(state, caller, template.forms).await?),
            })
        }
        From::Ledger(ledger) => {
            caller.reaches(state, &ledger, false)?;
            let found = state.peer.ledger(&ledger)?;
            let config = found.config();
            let module = config.state;
            let modules = found.modules();
            let wasm = modules
                .get(&module)
                .cloned()
                .ok_or_else(|| ApiError::internal("the state module is missing"))?;
            let forms = config.schema.and_then(|forms| modules.get(&forms).cloned());
            let source = state
                .db
                .source(caller.user.id, &module.to_hex())
                .map_err(ApiError::internal_anyhow)?;
            Ok(Made {
                wasm,
                source,
                forms,
            })
        }
        From::Source(source) => Ok(Made {
            wasm: compiled(state, caller, &source).await?,
            source: Some(source),
            forms: None,
        }),
    }
}

/// The source `from` says, if it's known.
pub fn source_of(state: &AppState, caller: &Caller, from: &From) -> Result<String, ApiError> {
    match from {
        From::Template(id) => template(id)
            .map(|t| t.source.to_string())
            .ok_or_else(|| ApiError::not_found("no such template")),
        From::Ledger(ledger) => {
            caller.reaches(state, ledger, false)?;
            let module = state.peer.ledger(ledger)?.config().state;
            state
                .db
                .source(caller.user.id, &module.to_hex())
                .map_err(ApiError::internal_anyhow)?
                .ok_or_else(|| {
                    ApiError::not_found(
                        "that state module wasn't compiled here: its source isn't known",
                    )
                })
        }
        From::Source(source) => Ok(source.clone()),
    }
}

/// `source`, compiled: from the ones compiled before if it was, by rustc otherwise (which is
/// charged). Its source is kept for the user, by its module.
pub async fn compiled(
    state: &AppState,
    caller: &Caller,
    source: &str,
) -> Result<Vec<u8>, ApiError> {
    let digest = rigatonn_common::entry::to_hex(&Sha256::digest(source.as_bytes()));
    let cached = state.modules_dir.join(format!("{digest}.wasm"));
    let wasm = match std::fs::read(&cached) {
        Ok(wasm) => wasm,
        Err(_) => {
            caller.may_spend(state)?;
            let (sdk, code) = (state.config.sdk.clone(), source.to_string());
            let compiled = tokio::task::spawn_blocking(move || {
                let toolchain = compile::Toolchain::new(&sdk)?;
                compile::module(&code, &toolchain)
            })
            .await
            .map_err(ApiError::internal_anyhow)?;
            state
                .db
                .add_usage(caller.user.id, "", Metric::Compiles, 1)
                .map_err(ApiError::internal_anyhow)?;
            let wasm = compiled.map_err(|failed| ApiError::bad_request(failed.to_string()))?;
            std::fs::write(&cached, &wasm).map_err(ApiError::internal_anyhow)?;
            wasm
        }
    };
    keep_source(state, caller, &wasm, source)?;
    Ok(wasm)
}

/// Keeps `source` as `wasm`'s, for the user.
pub fn keep_source(
    state: &AppState,
    caller: &Caller,
    wasm: &[u8],
    source: &str,
) -> Result<(), ApiError> {
    state
        .db
        .save_source(caller.user.id, &ModuleHash::of(wasm).to_hex(), source)
        .map_err(ApiError::internal_anyhow)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigatonn_serve::states::{TryEntry, try_entries};
    use serde_json::{Value, json};

    #[test]
    fn templates_say_what_they_do() {
        let templates = templates();
        assert_eq!(templates.len(), SOURCES.len());
        let counter = &templates[0];
        assert_eq!(counter.description, "One number that goes up and down.");
    }

    fn entry(kind: &str, values: Value) -> TryEntry {
        TryEntry {
            kind: kind.into(),
            values: values.as_object().unwrap().clone(),
            when: None,
        }
    }

    /// Compiles every template, and tries each on entries, if the SDK was built.
    #[test]
    fn templates_compile_and_work() {
        let sdk = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/wasm-sdk");
        let Ok(toolchain) = compile::Toolchain::new(&sdk) else {
            eprintln!("skipped: no SDK in {}", sdk.display());
            return;
        };
        let tries: Vec<(&str, Vec<TryEntry>, Value, Vec<usize>)> = vec![
            (
                "counter",
                vec![
                    entry("increase", json!({"amount": 5})),
                    entry("decrease", json!({})),
                    entry("increase", json!({"amount": "lots"})),
                ],
                json!({"counter": 4}),
                vec![2],
            ),
            (
                "expenses",
                vec![
                    entry(
                        "expense",
                        json!({"amount": 900, "paid_by": "Ana", "split": "ana,bo,cy", "category": "food"}),
                    ),
                    entry("expense", json!({"amount": 100, "paid_by": "bo"})),
                    entry(
                        "transfer",
                        json!({"amount": 200, "from": "cy", "to": "ana"}),
                    ),
                    entry("expense", json!({"amount": -5, "paid_by": "bo"})),
                ],
                json!({
                    "balances": {"ana": 366, "bo": -233, "cy": -133},
                    "categories": {"food": 900, "other": 100},
                    "months": {(crate::billing::month_of(rigatonn::now_secs())): 1000},
                    "paid": {"ana": 900, "bo": 100},
                    "people": ["ana", "bo", "cy"],
                    "total": 1000,
                }),
                vec![3],
            ),
            (
                "todo",
                vec![
                    entry(
                        "task",
                        json!({"id": "1", "title": "bread", "due": "2026-12-24"}),
                    ),
                    entry("task", json!({"id": "2", "title": "milk"})),
                    entry("done", json!({"id": "1"})),
                    entry("done", json!({"id": "1"})),
                    entry("drop", json!({"id": "2"})),
                    entry("task", json!({"id": "3", "title": "x", "due": "soon"})),
                ],
                json!({"done": 1, "open": 0, "tasks": {"1": {"title": "bread", "due": "2026-12-24", "done": true}}}),
                vec![3, 5],
            ),
            (
                "inventory",
                vec![
                    entry("item", json!({"sku": "a", "name": "Apple", "price": 50})),
                    entry("stock", json!({"sku": "a", "n": 10})),
                    entry("sale", json!({"sku": "a", "n": 3})),
                    entry("sale", json!({"sku": "a", "n": 30})),
                    entry("sale", json!({"sku": "b"})),
                ],
                json!({"items": {"a": {"name": "Apple", "price": 50, "stock": 7, "sold": 3}}, "sales": {"total": 150, "count": 1}}),
                vec![3, 4],
            ),
            (
                "habits",
                vec![
                    TryEntry {
                        when: Some(86_400 * 10),
                        ..entry("check", json!({"habit": "run"}))
                    },
                    TryEntry {
                        when: Some(86_400 * 10 + 60),
                        ..entry("check", json!({"habit": "run"}))
                    },
                    TryEntry {
                        when: Some(86_400 * 11),
                        ..entry("check", json!({"habit": "run"}))
                    },
                    TryEntry {
                        when: Some(86_400 * 13),
                        ..entry("check", json!({"habit": "run"}))
                    },
                ],
                json!({"habits": {"run": {"days": 3, "streak": 1, "best": 2, "last": 13}}}),
                vec![1],
            ),
        ];
        for (id, entries, expected, skipped) in tries {
            let template = template(id).unwrap();
            let wasm = compile::module(template.source, &toolchain)
                .unwrap_or_else(|e| panic!("{id}: {e}"));
            compile::module(template.forms, &toolchain)
                .unwrap_or_else(|e| panic!("{id}'s forms: {e}"));
            let tried = try_entries(&wasm, &entries).unwrap();
            assert!(tried.halted.is_none(), "{id}: {:?}", tried.halted);
            let at: Vec<usize> = tried.skipped.iter().map(|(at, _)| *at).collect();
            assert_eq!(at, skipped, "{id}: {:?}", tried.skipped);
            assert_contains(&tried.state, &expected, id);
        }
    }

    /// Whether `state` has what `expected` has (it may have more: times, say).
    fn assert_contains(state: &Value, expected: &Value, id: &str) {
        match (state, expected) {
            (Value::Object(state), Value::Object(expected)) => {
                for (key, value) in expected {
                    let found = state
                        .get(key)
                        .unwrap_or_else(|| panic!("{id}: no {key} in {state:?}"));
                    assert_contains(found, value, id);
                }
            }
            _ => assert_eq!(state, expected, "{id}"),
        }
    }
}
