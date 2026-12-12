//! A model writing a ledger's forms, which describe the entries its state module takes for apps
//! that make entries themselves: it reads the ledger's state and entries, writes the forms'
//! source, compiles it, tries it (the schema it gives, and what it suggests), and saves it.

use crate::{
    Draft, LedgerStore,
    agent::{self, Event, Tooled, blocking},
    compile_tool, first_error,
    llm::{Call, Client, Provider, Tool},
    read, read_step, reading_tools,
};
use rigatonn::{Query, Role};
use rigatonn_common::form::SuggestRequest;
use rigatonn_node::Ledger;
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::PathBuf, sync::Arc};

/// Replies before the model has to be done.
const MAX_TURNS: usize = 24;

const PROMPT: &str = include_str!("forms_prompt.md");
const EXAMPLE: &str = include_str!("../../../wasm/forms/shop/src/lib.rs");

/// What to write.
pub struct Job<S: LedgerStore> {
    /// what was asked for
    pub ask: String,
    pub ledger: Arc<Ledger<S>>,
    /// the source of the forms to revise; new ones otherwise
    pub revise: Option<String>,
    /// the source of the ledger's state module, if it's known: what the forms describe
    pub state_source: Option<String>,
}

/// Forms the model saved, for whoever asked for them to add to the ledger's config.
pub struct Saved {
    pub source: String,
    pub wasm: Vec<u8>,
}

struct Writer<'a, S: LedgerStore, F> {
    job: &'a Job<S>,
    sdk: PathBuf,
    draft: Draft,
    save: F,
}

/// Has the model write the forms `job` asks for, telling `events` how it goes. `save` keeps
/// them (in the ledger's config, most likely), once the model saves them, and says what it made.
pub async fn run<S: LedgerStore>(
    job: Job<S>,
    provider: Provider,
    client: Arc<Client>,
    sdk: PathBuf,
    save: impl Fn(Saved) -> Result<String, String> + Send,
    events: impl Fn(Event) + Send + Sync,
) {
    let system = PROMPT.replace("{{EXAMPLE}}", EXAMPLE);
    let mut task = format!(
        "Write the forms of the ledger \"{}\": the kinds of entries its state module takes, and \
         what to suggest for their values.\n\nWhat's wanted: {}",
        job.ledger.config().name,
        job.ask
    );
    if let Some(source) = &job.state_source {
        task.push_str(&format!(
            "\n\nIts state module, which decides what it takes, is:\n\n```rust\n{source}\n```"
        ));
    }
    if let Some(source) = &job.revise {
        task.push_str(&format!(
            "\n\nIt's a change to its forms, whose source is:\n\n```rust\n{source}\n```"
        ));
    }
    let mut writer = Writer {
        job: &job,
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
            "Compiles the forms' whole source, one Rust file. Says what rustc said when it \
             doesn't compile; when it does, it's what `try_forms` and `save` use.",
        ),
        Tool {
            name: "try_forms",
            description: "Runs the forms compiled last on the ledger's state: says the schema \
                they give, the kinds of the ledger's entries the schema doesn't describe, and \
                what they suggest for each of the requests given.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "suggest": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "kind": { "type": "string" },
                                "key": { "type": "string" },
                                "prefix": { "type": "string", "description": "what's typed so far" },
                                "values": { "type": "array", "description": "the entry's values so far, as [key, value] pairs" },
                            },
                            "required": ["kind", "key"],
                        },
                    },
                },
            }),
        },
        Tool {
            name: "save",
            description: "Saves the forms compiled last, once they work, which ends your work.",
            parameters: json!({ "type": "object", "properties": {} }),
        },
    ]);
    tools
}

/// Runs `wasm` as the forms of `ledger`: its schema, the kinds of entries it leaves out, and
/// its suggestions for `requests`. Blocks while it runs.
fn try_forms<S: LedgerStore>(
    ledger: &Ledger<S>,
    wasm: &[u8],
    requests: &[SuggestRequest],
) -> Result<String, String> {
    let env = ledger.env();
    let mut session = env
        .try_session(wasm, &Role::Forms)
        .map_err(|e| e.to_string())?;
    let schema = session.form_schema().map_err(|e| e.to_string())?;
    let mut said = format!(
        "The schema:\n{}\n",
        serde_json::to_string_pretty(&schema).unwrap_or_default()
    );
    let kinds: BTreeSet<String> = env
        .entries(Query::ALL)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|e| e.kind)
        .collect();
    drop(env);
    let left_out: Vec<&str> = kinds
        .iter()
        .filter(|k| schema.kind(k).is_none())
        .map(String::as_str)
        .collect();
    if !left_out.is_empty() {
        said.push_str(&format!(
            "The ledger has entries of kinds it doesn't describe: {}\n",
            left_out.join(", ")
        ));
    }
    for request in requests {
        let suggestions = session.form_suggest(request).map_err(|e| e.to_string())?;
        said.push_str(&format!(
            "For {} of {} after {:?}: {}\n",
            request.key,
            request.kind,
            request.prefix,
            serde_json::to_string(&suggestions).unwrap_or_default()
        ));
    }
    Ok(said)
}

impl<S: LedgerStore, F: Fn(Saved) -> Result<String, String> + Send> agent::Tools
    for Writer<'_, S, F>
{
    fn tools(&self) -> Vec<Tool> {
        tools()
    }

    async fn call(&mut self, call: &Call) -> Result<Tooled, String> {
        let args = &call.arguments;
        if let Some(read) = read(&self.job.ledger, &call.name, args).await {
            return read;
        }
        match call.name.as_str() {
            "compile" => {
                let source = args["source"].as_str().unwrap_or_default().to_string();
                self.draft.compile(source, &self.sdk).await
            }
            "try_forms" => {
                let wasm = self.draft.wasm()?;
                let requests: Vec<SuggestRequest> = match &args["suggest"] {
                    Value::Null => Vec::new(),
                    requests => serde_json::from_value(requests.clone())
                        .map_err(|e| format!("Those aren't requests for suggestions: {e}"))?,
                };
                let ledger = self.job.ledger.clone();
                blocking(move || try_forms(&ledger, &wasm, &requests).map(Tooled::Said)).await
            }
            "save" => {
                let made = (self.save)(Saved {
                    source: self.draft.source.clone(),
                    wasm: self.draft.wasm()?,
                })?;
                Ok(Tooled::Done(made))
            }
            other => Err(format!("There's no tool called {other}.")),
        }
    }

    fn step(&self, call: &Call, content: &str, error: bool) -> String {
        if let Some(read) = read_step(&call.name, &call.arguments) {
            return read;
        }
        let first = content.lines().next().unwrap_or_default();
        match call.name.as_str() {
            "compile" if error => format!("Compiled: {}", first_error(content)),
            "compile" => "Compiled them".to_string(),
            "try_forms" if error => format!("Tried them: {first}"),
            "try_forms" => "Tried them".to_string(),
            "save" if error => format!("Saving: {first}"),
            "save" => "Saved them".to_string(),
            other => format!("Used {other}"),
        }
    }

    fn unfinished(&self) -> String {
        if self.draft.wasm.is_some() {
            "The model stopped before saving the forms.".to_string()
        } else {
            "The model stopped without writing forms that compile.".to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tries_forms_on_the_state() {
        let (ledger, _dir) = crate::testing::ledger(
            "shop",
            &[
                ("item", json!({ "name": "Tea", "price": 250 })),
                ("restock", json!({ "item": 0 })),
            ],
        );
        let wasm = rigatonn_node::testing::forms("shop");
        let requests: Vec<SuggestRequest> =
            serde_json::from_value(json!([{ "kind": "sale", "key": "item", "prefix": "te" }]))
                .unwrap();
        let said = try_forms(&ledger, &wasm, &requests).unwrap();
        assert!(said.contains(r#""name": "actual_paid""#), "{said}");
        assert!(said.contains("Tea $2.50"), "{said}");
        // whether the state module took it or not, the ledger has it
        assert!(
            said.contains("kinds it doesn't describe: restock"),
            "{said}"
        );
    }
}
