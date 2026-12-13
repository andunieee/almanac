//! A ledger's programs as the files of Rust its config keeps the sources of (see
//! [`rigatonn::Source`]): `state.rs`, `schema.rs`, `view_<name>.rs` and `report_<name>.rs`. A new
//! ledger starts from templates of them, and a model edits them all at once, in a conversation
//! with whoever leads the ledger, with tools to read, write and compile them ([`Bench`]).

use crate::{
    LedgerStore,
    agent::{self, Tooled},
    compile_source, first_error,
    llm::{Call, Tool},
    read, read_step, reading_tools,
};
use rigatonn::Role;
use rigatonn_node::Ledger;
use serde_json::json;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

/// What the sources are written in, as configs tag them.
pub const LANGUAGE: &str = "rust";

/// What the model is told about the programs, and its tools.
pub const PROMPT: &str = include_str!("programs_prompt.md");

/// The files of a ledger's programs, by name, with their sources.
pub type Files = BTreeMap<String, String>;

/// One of a ledger's programs, as its file names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Program {
    State,
    Schema,
    View(String),
    Report(String),
}

impl Program {
    /// The program `file` is the source of: `state.rs`, `schema.rs`, `view_<name>.rs` or
    /// `report_<name>.rs`, names being lowercase letters, digits and `_`.
    pub fn of_file(file: &str) -> Result<Program, String> {
        let stem = file
            .strip_suffix(".rs")
            .ok_or_else(|| format!("{file} isn't a file of Rust (.rs)."))?;
        let named = |name: &str| -> Result<String, String> {
            let fine = !name.is_empty()
                && name.len() <= 40
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
            if fine {
                Ok(name.to_string())
            } else {
                Err(format!(
                    "{file}: a name is lowercase letters, digits and _, like view_main.rs."
                ))
            }
        };
        match stem {
            "state" => Ok(Program::State),
            "schema" => Ok(Program::Schema),
            _ => match (stem.strip_prefix("view_"), stem.strip_prefix("report_")) {
                (Some(name), _) => Ok(Program::View(named(name)?)),
                (_, Some(name)) => Ok(Program::Report(named(name)?)),
                _ => Err(format!(
                    "{file} isn't a program: they're state.rs, schema.rs, view_<name>.rs and \
                     report_<name>.rs."
                )),
            },
        }
    }

    pub fn file(&self) -> String {
        match self {
            Program::State => "state.rs".into(),
            Program::Schema => "schema.rs".into(),
            Program::View(name) => format!("view_{name}.rs"),
            Program::Report(name) => format!("report_{name}.rs"),
        }
    }

    /// Where the config names it; the state module has a place of its own.
    pub fn role(&self) -> Option<Role> {
        match self {
            Program::State => None,
            Program::Schema => Some(Role::Schema),
            Program::View(name) => Some(Role::View(name.clone())),
            Program::Report(name) => Some(Role::Report(name.clone())),
        }
    }

    /// What it starts as: a program that compiles and does little.
    pub fn template(&self) -> String {
        match self {
            Program::State => include_str!("templates/state.rs").to_string(),
            Program::Schema => include_str!("templates/schema.rs").to_string(),
            Program::View(name) => include_str!("templates/view.rs").replace("{{NAME}}", name),
            Program::Report(name) => include_str!("templates/report.rs").replace("{{NAME}}", name),
        }
    }

    /// Where it's listed among the others: the state module, the schema, the views, the
    /// reports.
    fn rank(&self) -> (u8, String) {
        match self {
            Program::State => (0, String::new()),
            Program::Schema => (1, String::new()),
            Program::View(name) => (2, name.clone()),
            Program::Report(name) => (3, name.clone()),
        }
    }
}

/// The files a new ledger starts with: its state module, its schema, a view and a report.
pub fn starting_files() -> Files {
    [
        Program::State,
        Program::Schema,
        Program::View("main".into()),
        Program::Report("main".into()),
    ]
    .into_iter()
    .map(|p| (p.file(), p.template()))
    .collect()
}

/// The names of `files`, as they're listed: the state module, the schema, the views, the
/// reports, and then what isn't a program.
pub fn ordered(files: &Files) -> Vec<String> {
    let mut names: Vec<String> = files.keys().cloned().collect();
    names.sort_by_key(|f| match Program::of_file(f) {
        Ok(program) => (program.rank(), String::new()),
        Err(_) => ((4, String::new()), f.clone()),
    });
    names
}

/// Compiles the program `file`, which must be one, from `source`.
pub async fn compile(file: &str, source: &str, sdk: &std::path::Path) -> Result<Vec<u8>, String> {
    Program::of_file(file)?;
    compile_source(source, sdk).await
}

/// What a model works on: a ledger's files (shared with whoever shows them), and the ledger, to
/// read its state and entries. `changed` hears of every file it writes or deletes.
pub struct Bench<S: LedgerStore> {
    pub files: Arc<Mutex<Files>>,
    pub ledger: Option<Arc<Ledger<S>>>,
    /// the wasm SDK programs are compiled with
    pub sdk: PathBuf,
    pub changed: Arc<dyn Fn(&str) + Send + Sync>,
}

impl<S: LedgerStore> Bench<S> {
    fn files(&self) -> std::sync::MutexGuard<'_, Files> {
        self.files.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn source(&self, file: &str) -> Result<String, String> {
        self.files()
            .get(file)
            .cloned()
            .ok_or_else(|| format!("There's no {file}: list_files says what there is."))
    }

    fn write(&self, file: &str, text: String) -> Result<(), String> {
        Program::of_file(file)?;
        self.files().insert(file.to_string(), text);
        (self.changed)(file);
        Ok(())
    }
}

fn file_tool(name: &'static str, description: &'static str) -> Tool {
    Tool {
        name,
        description,
        parameters: json!({
            "type": "object",
            "properties": { "file": { "type": "string" } },
            "required": ["file"],
        }),
    }
}

impl<S: LedgerStore> agent::Tools for Bench<S> {
    fn tools(&self) -> Vec<Tool> {
        let mut tools = vec![
            Tool {
                name: "list_files",
                description: "Lists the ledger's files, with how many lines each has.",
                parameters: json!({ "type": "object", "properties": {} }),
            },
            file_tool("read_file", "Reads a file, with its lines numbered."),
            Tool {
                name: "write_file",
                description: "Writes a whole file, a new one or in place of what it had.",
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "file": { "type": "string", "description": "like view_main.rs" },
                        "text": { "type": "string" },
                    },
                    "required": ["file", "text"],
                }),
            },
            Tool {
                name: "edit_file",
                description: "Changes a file: `old`, exactly as it is in the file (where it's \
                    there once), becomes `new`.",
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "file": { "type": "string" },
                        "old": { "type": "string" },
                        "new": { "type": "string" },
                    },
                    "required": ["file", "old", "new"],
                }),
            },
            file_tool(
                "delete_file",
                "Deletes a view's, a report's or the schema's file: the ledger won't have it.",
            ),
            file_tool(
                "compile",
                "Compiles a file to wasm, saying what rustc says if it doesn't compile.",
            ),
        ];
        if self.ledger.is_some() {
            tools.extend(reading_tools());
        }
        tools
    }

    async fn call(&mut self, call: &Call) -> Result<Tooled, String> {
        let args = &call.arguments;
        let file = args["file"].as_str().unwrap_or_default().trim();
        match call.name.as_str() {
            "list_files" => {
                let files = self.files();
                let list: Vec<String> = ordered(&files)
                    .into_iter()
                    .map(|f| format!("{f} ({} lines)", files[&f].lines().count()))
                    .collect();
                Ok(Tooled::Said(match list.is_empty() {
                    true => "There are no files.".into(),
                    false => list.join("\n"),
                }))
            }
            "read_file" => {
                let source = self.source(file)?;
                let numbered: Vec<String> = source
                    .lines()
                    .enumerate()
                    .map(|(i, line)| format!("{:>4}  {line}", i + 1))
                    .collect();
                Ok(Tooled::Said(numbered.join("\n")))
            }
            "write_file" => {
                let text = args["text"].as_str().ok_or("Give the file's text.")?;
                self.write(file, text.to_string())?;
                Ok(Tooled::Said(format!("Wrote {file}.")))
            }
            "edit_file" => {
                let (old, new) = (
                    args["old"].as_str().unwrap_or_default(),
                    args["new"].as_str().unwrap_or_default(),
                );
                let source = self.source(file)?;
                match source.matches(old).count() {
                    _ if old.is_empty() => Err("Say what to change: `old` is empty.".into()),
                    0 => Err(format!(
                        "{file} doesn't have that: read it again, and copy it as it is."
                    )),
                    1 => {
                        self.write(file, source.replacen(old, new, 1))?;
                        Ok(Tooled::Said(format!("Changed {file}.")))
                    }
                    n => Err(format!(
                        "{file} has that {n} times: give more of it, for it to be there once."
                    )),
                }
            }
            "delete_file" => {
                if Program::of_file(file)? == Program::State {
                    return Err("The ledger always has its state module.".into());
                }
                self.files()
                    .remove(file)
                    .ok_or_else(|| format!("There's no {file}."))?;
                (self.changed)(file);
                Ok(Tooled::Said(format!("Deleted {file}.")))
            }
            "compile" => {
                let source = self.source(file)?;
                let wasm = compile(file, &source, &self.sdk).await?;
                Ok(Tooled::Said(format!(
                    "{file} compiled ({} KiB).",
                    wasm.len() / 1024
                )))
            }
            name => match &self.ledger {
                Some(ledger) => match read(ledger, name, args).await {
                    Some(result) => result,
                    None => Err(format!("There's no tool called {name}.")),
                },
                None => Err(format!("There's no tool called {name}.")),
            },
        }
    }

    fn step(&self, call: &Call, content: &str, error: bool) -> String {
        let file = call.arguments["file"].as_str().unwrap_or_default();
        let line = content.lines().next().unwrap_or_default();
        match call.name.as_str() {
            _ if error && call.name == "compile" => {
                format!("Compiled {file}: {}", first_error(content))
            }
            _ if error => format!("{}: {line}", call.name),
            "list_files" => "Listed the files".into(),
            "read_file" => format!("Read {file}"),
            "write_file" => format!("Wrote {file}"),
            "edit_file" => format!("Changed {file}"),
            "delete_file" => format!("Deleted {file}"),
            "compile" => format!("Compiled {file}"),
            name => read_step(name, &call.arguments).unwrap_or_else(|| format!("Used {name}")),
        }
    }

    fn unfinished(&self) -> String {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_name_programs() {
        for file in [
            "state.rs",
            "schema.rs",
            "view_main.rs",
            "report_by_month2.rs",
        ] {
            assert_eq!(Program::of_file(file).unwrap().file(), file);
        }
        assert_eq!(
            Program::of_file("view_shop.rs").unwrap().role(),
            Some(Role::View("shop".into()))
        );
        for file in ["state", "view_.rs", "view_Shop.rs", "report-x.rs", "lib.rs"] {
            assert!(Program::of_file(file).is_err(), "{file}");
        }
        let files = starting_files();
        assert_eq!(
            ordered(&files),
            ["state.rs", "schema.rs", "view_main.rs", "report_main.rs"]
        );
        assert!(files["report_main.rs"].contains("<h1>main</h1>"));
    }
}
