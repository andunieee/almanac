//! A model writing a UI of a ledger: it reads the ledger's state and entries, writes the UI's
//! source, compiles it, tries it on the ledger's state (pressing its buttons and filling in its
//! fields, without adding the entries it asks for), and saves it.

use crate::{
    Draft, LedgerStore,
    agent::{self, Event, Tooled, blocking},
    compile_tool, first_error,
    llm::{Call, Client, Provider, Tool},
    read, read_step, reading_tools, text_ui,
};
use hypereffect::{Map, RendererMessage, client::Client as Renderer};
use rigatonn::{Role, UiOutput, UiSession};
use rigatonn_common::ui::{EntryOutcome, EntryRequest, EntryResult};
use rigatonn_node::Ledger;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

/// Replies before the model has to be done.
const MAX_TURNS: usize = 30;
/// The most steps one try takes.
const MAX_STEPS: usize = 40;

const PROMPT: &str = include_str!("ui_prompt.md");
const EXAMPLE: &str = include_str!("../../../wasm/uis/counter/src/lib.rs");

/// What to write.
pub struct Job<S: LedgerStore> {
    /// what was asked for
    pub ask: String,
    pub ledger: Arc<Ledger<S>>,
    /// the UI to revise, by its name, with its source; a new one otherwise
    pub revise: Option<(String, String)>,
}

/// A UI the model saved, for whoever asked for it to add to the ledger's config.
pub struct Saved {
    /// what it's called among the ledger's UIs
    pub name: String,
    pub source: String,
    pub wasm: Vec<u8>,
}

struct Writer<'a, S: LedgerStore, F> {
    job: &'a Job<S>,
    sdk: PathBuf,
    draft: Draft,
    save: F,
}

/// Has the model write the UI `job` asks for, telling `events` how it goes. `save` keeps it
/// (in the ledger's config, most likely), once the model saves it, and says what it made.
pub async fn run<S: LedgerStore>(
    job: Job<S>,
    provider: Provider,
    client: Arc<Client>,
    sdk: PathBuf,
    save: impl Fn(Saved) -> Result<String, String> + Send,
    events: impl Fn(Event) + Send + Sync,
) {
    let config = job.ledger.config();
    let system = PROMPT.replace("{{EXAMPLE}}", EXAMPLE);
    let mut task = format!(
        "Write a UI of the ledger \"{}\", which shows its state and asks for entries.\n\n\
         What's wanted: {}",
        config.name, job.ask
    );
    if !config.uis.is_empty() {
        let names: Vec<&str> = config.uis.iter().map(|m| m.name.as_str()).collect();
        task.push_str(&format!("\n\nIts UIs so far: {}.", names.join(", ")));
    }
    if let Some((name, source)) = &job.revise {
        task.push_str(&format!(
            "\n\nIt's a change to its UI {name}, whose source is:\n\n```rust\n{source}\n```"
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
            "Compiles the UI's whole source, one Rust file. Says what rustc said when it \
             doesn't compile; when it does, it's what `try_ui` and `save` use.",
        ),
        Tool {
            name: "try_ui",
            description: "Starts the UI compiled last on the ledger's state, as a renderer \
                would, does the steps given in order, and shows it as text afterwards: \
                `[Label] (#id)` for buttons, `Label: ⟨value⟩ (#id)` for controls. It says the \
                entries the UI asked for, which aren't added: the UI hears each was, and the \
                state stays as it is. And what went wrong: the UI's errors, and elements a \
                renderer can't draw.",
            parameters: json!({
                "type": "object",
                "properties": {
                    "steps": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "set": { "type": "string", "description": "the id of a control to give a value, as a user would" },
                                "value": { "description": "the value to give it" },
                                "press": { "type": "string", "description": "the id of a button to press" },
                                "submit": { "type": "string", "description": "the id of an input to confirm" },
                            },
                        },
                    },
                },
            }),
        },
        Tool {
            name: "save",
            description: "Saves the UI compiled last, once it works, under a name among the \
                ledger's UIs (the one it changes, if it changes one), which ends your work.",
            parameters: json!({
                "type": "object",
                "properties": { "name": { "type": "string", "description": "what it's called: Expenses, Sales…" } },
                "required": ["name"],
            }),
        },
    ]);
    tools
}

/// A step of a try.
#[derive(Deserialize)]
struct Step {
    set: Option<String>,
    #[serde(default)]
    value: Value,
    press: Option<String>,
    submit: Option<String>,
}

/// What a try came to.
#[derive(Default)]
struct Tried {
    entries: Vec<EntryRequest>,
    errors: Vec<String>,
}

impl Tried {
    /// Applies a handler's output: messages to the renderer, entries noted (and told they were
    /// added), until the UI asks for no more.
    fn settle<S: LedgerStore>(
        &mut self,
        session: &mut UiSession<S>,
        renderer: &mut Renderer,
        output: UiOutput,
    ) -> Result<(), String> {
        let mut output = output;
        loop {
            self.errors.extend(output.errors);
            for message in &output.messages {
                renderer.apply(message);
            }
            if output.entries.is_empty() {
                return Ok(());
            }
            let mut next = UiOutput::default();
            for request in output.entries {
                let answer = session
                    .entry(&EntryResult {
                        kind: request.kind.clone(),
                        outcome: EntryOutcome::Id("tried".into()),
                    })
                    .map_err(|e| e.to_string())?;
                self.entries.push(request);
                next.messages.extend(answer.messages);
                next.entries.extend(answer.entries);
                next.errors.extend(answer.errors);
            }
            output = next;
        }
    }
}

/// Runs `wasm` as a UI of `ledger`, doing `steps`: what it shows, the entries it asked for and
/// what went wrong. Blocks while it runs.
fn try_ui<S: LedgerStore>(
    ledger: &Ledger<S>,
    wasm: &[u8],
    steps: &[Step],
) -> Result<String, String> {
    let mut session = ledger
        .env()
        .try_session(wasm, &Role::Ui(String::new()))
        .map_err(|e| e.to_string())?;
    let mut renderer = Renderer::new();
    renderer.hello();
    let mut tried = Tried::default();
    let hello = session.hello(&Map::new()).map_err(|e| e.to_string())?;
    tried.settle(&mut session, &mut renderer, hello)?;
    let mut said = String::new();
    for (n, step) in steps.iter().take(MAX_STEPS).enumerate() {
        let (id, event) = match step {
            Step { set: Some(id), .. } => {
                let json = step.value.to_string();
                match text_ui::set(&mut renderer, id, &json) {
                    Ok(event) => (id, event),
                    Err(err) => {
                        said.push_str(&format!("Step {n}: {err}\n"));
                        continue;
                    }
                }
            }
            Step {
                press: Some(id), ..
            } => (id, "onPress"),
            Step {
                submit: Some(id), ..
            } => (id, "onSubmit"),
            _ => {
                said.push_str(&format!("Step {n} says neither set, press nor submit.\n"));
                continue;
            }
        };
        if !renderer.contains(id) {
            said.push_str(&format!("Step {n}: there's no element {id}.\n"));
            continue;
        }
        let Some(line) = renderer.trigger(id, event) else {
            continue;
        };
        let Ok(RendererMessage::Action(action)) = RendererMessage::parse(line.trim_end()) else {
            continue;
        };
        let output = session.action(&action).map_err(|e| e.to_string())?;
        tried.settle(&mut session, &mut renderer, output)?;
    }
    renderer.take_changes();
    said.push_str(&format!("It shows:\n{}", text_ui::render(&renderer)));
    for request in &tried.entries {
        said.push_str(&format!(
            "It asked for an entry: {}\n",
            serde_json::to_string(request).unwrap_or_default()
        ));
    }
    for error in tried.errors {
        said.push_str(&format!("The UI said: {error}\n"));
    }
    for diagnostic in renderer.take_diagnostics() {
        said.push_str(&format!("A renderer says: {diagnostic}\n"));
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
            "try_ui" => {
                let wasm = self.draft.wasm()?;
                let steps: Vec<Step> = match &args["steps"] {
                    Value::Null => Vec::new(),
                    steps => serde_json::from_value(steps.clone())
                        .map_err(|e| format!("Those aren't steps: {e}"))?,
                };
                let ledger = self.job.ledger.clone();
                blocking(move || try_ui(&ledger, &wasm, &steps).map(Tooled::Said)).await
            }
            "save" => {
                let name = args["name"].as_str().unwrap_or_default().trim().to_string();
                if name.is_empty() {
                    return Err("Give it a name.".into());
                }
                let made = (self.save)(Saved {
                    name,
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
            "compile" => "Compiled it".to_string(),
            "try_ui" if error => format!("Tried it: {first}"),
            "try_ui" => format!(
                "Tried it, with {} steps",
                call.arguments["steps"].as_array().map_or(0, Vec::len)
            ),
            "save" if error => format!("Saving: {first}"),
            "save" => "Saved it".to_string(),
            other => format!("Used {other}"),
        }
    }

    fn unfinished(&self) -> String {
        if self.draft.wasm.is_some() {
            "The model stopped before saving the UI.".to_string()
        } else {
            "The model stopped without writing a UI that compiles.".to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigatonn::Query;

    #[test]
    fn tries_a_ui_without_adding_its_entries() {
        let (ledger, _dir) =
            crate::testing::ledger("counter", &[("increase", json!({ "amount": 2 }))]);
        let wasm = rigatonn_node::testing::ui("counter");
        let steps: Vec<Step> = serde_json::from_value(json!([
            { "set": "amount", "value": 5 },
            { "press": "increase" },
            { "press": "nowhere" },
        ]))
        .unwrap();
        let said = try_ui(&ledger, &wasm, &steps).unwrap();
        assert!(said.contains("Count: 2"), "{said}");
        assert!(said.contains("[+ 5] (#increase)"), "{said}");
        assert!(
            said.contains(r#"It asked for an entry: {"kind":"increase","values":{"amount":5}}"#),
            "{said}"
        );
        assert!(
            said.contains("Step 2: there's no element nowhere."),
            "{said}"
        );
        // nothing was added
        assert_eq!(ledger.env().entries(Query::ALL).unwrap().len(), 1);

        // a state module isn't a UI
        let state = rigatonn_node::testing::state("counter");
        assert!(
            try_ui(&ledger, &state, &[])
                .unwrap_err()
                .contains("ui_hello")
        );
    }
}
