//! A ledger's programs as the files of Rust its config keeps the sources of (see
//! [`almanac::Source`]): `state.rs`, `schema.rs`, `view_<name>.rs` and `report_<name>.rs`. A new
//! ledger starts from templates of them, and a model edits them all at once, in a conversation
//! with whoever leads the ledger, with tools to read, write, compile and try them ([`Bench`]). Kept
//! aside while they're written ([`write_draft`]), they're published as a new config
//! ([`publish`]).

use crate::{
    LedgerStore, blocking, compile_source,
    fetch::Fetch,
    first_error,
    llm::{
        Call, Tool,
        agent::{self, arguments},
    },
    read, read_step, reading_tools,
    simulation::{Programs, ReadBy, Simulation, TryEntry},
};
use almanac::{Config, ModuleHash, Modules, ReportError, ReportHost, Role, Source};
use almanac_common::report::{Param, Params, ReportFile};
use almanac_node::Ledger;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
};

/// What `try_view` says it does, and what its scripts can do.
const TRY_VIEW: &str = "Tries a view out as it is in the files now, on a simulation of the \
    ledger as it is (or one with only `entries`), running the files' state.rs, schema.rs and the \
    view, all compiled: a state.rs other than the published one runs over all of the ledger's \
    entries first. Nothing done there reaches the ledger. A JavaScript `script` then \
    uses the view as a person would, and says what it printed, with `·` lines for what happened \
    along the way: the entries the view asked for, added or skipped, what the view reported, and \
    the expressions the renderer couldn't evaluate. Every helper does what it does at once: \
    `printTree()` (the signals, then one line per element: type, id, what it shows, \
    `[bound.signal = value]`, its handlers), `print(...)`, `signals()`, `signal(path)`, \
    `element(id)` and `query(filter)` / `queryOne(filter)` (elements as `{id, type, parent, \
    children, attrs, value, handlers}`; a filter is a function or an object like `{type: \
    \"button\", action: \"add\"}`, other keys matching attributes), `press(id)`, `input(id, \
    value)` (writes the bound signal and runs onChange), `trigger(id, event)`, `write(path, \
    value)`, `action(name, payload?, signals?)`, `state(path?)`, `entries(limit?)` (the newest, \
    20 unless `limit` says), `addEntry(kind, \
    values?, when?)` (as another member would) and `assert(condition, message?)`.";

/// The most of a file `try_report` shows.
const MAX_SHOWN: usize = 24 * 1024;
/// The most of a parameter's choices `try_report` lists.
const MAX_CHOICES: usize = 12;

/// What `try_report` says it does.
const TRY_REPORT: &str = "Tries a report out as it is in the files now, on a simulation of the \
    ledger as it is (or one with only `entries`), with the files' state.rs, compiled: a state.rs \
    other than the published one runs over all of the ledger's entries first. It says what the \
    report's params() asks for, then runs report() with `params` (and the defaults of those not \
    given), as the apps and servers would, and says what came of it: the file's name, type and \
    size, and what's in it if it's text (a page's HTML, a CSV), or why the report refused or \
    failed. Nothing done there reaches the ledger.";

/// What the sources are written in, as configs tag them.
pub const LANGUAGE: &str = "rust";

/// Where the skill that says how to write the programs is (`skills/almanac-programs` in the
/// repository), with the files it points to: the model reads it with the `fetch` tool, which
/// answers with the files this was built with.
pub const SKILL: &str =
    "https://raw.githubusercontent.com/almanac/almanac/master/skills/almanac-programs/";

macro_rules! skill {
    ($($file:literal),*) => {
        &[
            ("example_view.rs", include_str!("../../../wasm/views/shop/src/lib.rs")),
            $(($file, include_str!(concat!("../../../skills/almanac-programs/", $file)))),*
        ]
    };
}
const SKILL_FILES: &[(&str, &str)] = skill![
    "SKILL.md",
    "cli.md",
    "reports.md",
    "schema.md",
    "state.md",
    "views.md"
];

/// What the file of the skill at `url` has.
pub fn skill_file(url: &almanac_llm::reqwest::Url) -> Option<&'static str> {
    let name = url.as_str().strip_prefix(SKILL)?;
    let (_, text) = SKILL_FILES.iter().find(|(file, _)| *file == name)?;
    Some(text)
}

/// What the model is told in a conversation about the programs of the ledger called `name`.
pub fn system(name: &str) -> String {
    format!(
        "You help the leader of a Almanac ledger write its programs: its state module, schema, \
         views and reports, each a wasm module compiled from one file of Rust.\n\n\
         How to write them, and how to work with your tools, is in a skill. Before anything \
         else, read {SKILL}SKILL.md with `fetch`, and follow it. The files it links to are \
         beside it, under {SKILL}: read each before you work on what it's about.\n\n\
         ## This ledger\n\nIt's called {name}. Its leader publishes the files."
    )
}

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
pub async fn compile(file: &str, source: &str, sdk: &Path) -> Result<Vec<u8>, String> {
    Program::of_file(file)?;
    compile_source(source, sdk).await
}

/// The files of a ledger's programs as they're published: the sources `config` names, those
/// that are among `modules`. A member that's still fetching one has the others.
pub fn published(config: &Config, modules: &Modules) -> Files {
    config
        .sources
        .iter()
        .filter_map(|source| {
            let text = modules.get(&source.text)?;
            Some((
                source.file.clone(),
                String::from_utf8_lossy(text).into_owned(),
            ))
        })
        .collect()
}

/// What publishing files comes to: the config that names what they compiled to, with their
/// sources, and the modules it needs that the ledger doesn't have.
pub struct Publication {
    pub config: Config,
    pub modules: Modules,
    /// how many programs were compiled, those that changed
    pub compiled: usize,
}

/// Compiles what changed of `files`, the programs of a ledger whose config is `config` and which
/// has `built`, for a new config to name them, with their sources. `None` if it would be
/// `config` as it is.
pub async fn publish(
    files: &Files,
    config: &Config,
    built: &Modules,
    sdk: &Path,
) -> Result<Option<Publication>, String> {
    publish_with(files, &BTreeMap::new(), config, built, sdk).await
}

/// Publishes as [`publish`] does, with programs given as WASM too, built elsewhere: `prebuilt`,
/// by the file their source would have (`view_main.rs` for a view called main), which they're
/// published without. A program can't be both.
pub async fn publish_with(
    files: &Files,
    prebuilt: &BTreeMap<String, Vec<u8>>,
    config: &Config,
    built: &Modules,
    sdk: &Path,
) -> Result<Option<Publication>, String> {
    let state = Program::State.file();
    if !files.contains_key(&state) && !prebuilt.contains_key(&state) {
        return Err("A ledger needs its state module, state.rs.".into());
    }
    if let Some(both) = prebuilt.keys().find(|file| files.contains_key(*file)) {
        return Err(format!("{both} is given both as its source and built."));
    }
    let published = published(config, built);
    // what each program runs now, if it was published as it is
    let running = |program: &Program| match program {
        Program::State => Some(config.state),
        Program::Schema => config.schema,
        Program::View(name) => config.view(name).map(|m| m.module),
        Program::Report(name) => config.report(name).map(|m| m.module),
    };
    let mut modules = Modules::new();
    let mut hashes: Vec<(Program, ModuleHash)> = Vec::new();
    let mut failed = Vec::new();
    let mut compiled = 0;
    for (name, wasm) in prebuilt {
        let program = Program::of_file(name)?;
        let hash = ModuleHash::of(wasm);
        if !built.contains_key(&hash) {
            modules.insert(hash, wasm.clone());
        }
        hashes.push((program, hash));
    }
    for name in ordered(files) {
        let program = Program::of_file(&name)?;
        let text = &files[&name];
        let kept = running(&program)
            .filter(|hash| published.get(&name) == Some(text) && built.contains_key(hash));
        if let Some(hash) = kept {
            hashes.push((program, hash));
            continue;
        }
        match compile(&name, text, sdk).await {
            Ok(wasm) => {
                let hash = ModuleHash::of(&wasm);
                modules.insert(hash, wasm);
                hashes.push((program, hash));
                compiled += 1;
            }
            Err(err) => failed.push(format!("{name}: {err}")),
        }
    }
    if !failed.is_empty() {
        return Err(failed.join("\n\n"));
    }
    let mut sources = Vec::new();
    for file in ordered(files) {
        let text = files[&file].clone().into_bytes();
        let hash = ModuleHash::of(&text);
        if !built.contains_key(&hash) {
            modules.insert(hash, text);
        }
        sources.push(Source {
            file,
            language: LANGUAGE.into(),
            text: hash,
        });
    }
    // the built ones among the others, as they're listed, but with the views and reports the
    // ledger has already in the order it has them, so that publishing them again changes nothing
    let had = |program: &Program| match program {
        Program::View(name) => config.views.iter().position(|m| &m.name == name),
        Program::Report(name) => config.reports.iter().position(|m| &m.name == name),
        Program::State | Program::Schema => None,
    };
    hashes.sort_by_key(|(program, _)| {
        let (kind, name) = program.rank();
        (kind, had(program).unwrap_or(usize::MAX), name)
    });
    let mut next = config.clone();
    next.views.clear();
    next.reports.clear();
    next.schema = None;
    for (program, hash) in &hashes {
        match program {
            Program::State => next.state = *hash,
            Program::Schema => next.schema = Some(*hash),
            Program::View(name) => next.views.push(almanac::Module {
                name: name.clone(),
                module: *hash,
            }),
            Program::Report(name) => next.reports.push(almanac::Module {
                name: name.clone(),
                module: *hash,
            }),
        }
    }
    next.sources = sources;
    Ok((next != *config).then_some(Publication {
        config: next,
        modules,
        compiled,
    }))
}

/// What a publication came to, for whoever published it: `rejected` entries aren't in effect
/// under it.
pub fn published_note(compiled: usize, rejected: usize) -> String {
    match (compiled, rejected) {
        (0, 0) => "Published.".to_string(),
        (n, 0) => format!("Compiled {n} and published."),
        (_, n) => format!("Published, but {n} of the entries aren't in effect under it."),
    }
}

/// `ours`, written from `base`, with what changed from it to `theirs`, published since. Returns
/// the files, and those changed both ways, which have both changes between conflict marks.
pub fn rebase(base: &Files, ours: &Files, theirs: &Files) -> (Files, Vec<String>) {
    let mut names: Vec<&String> = base
        .keys()
        .chain(ours.keys())
        .chain(theirs.keys())
        .collect();
    names.sort();
    names.dedup();
    let mut files = Files::new();
    let mut conflicts = Vec::new();
    for name in names {
        let (b, o, t) = (base.get(name), ours.get(name), theirs.get(name));
        let kept = match (b, o, t) {
            _ if o == b || o == t => t.cloned(),
            _ if t == b => o.cloned(),
            (_, Some(o), Some(t)) => {
                let merged = crate::merge::merge(b.map_or("", |b| b), o, t);
                if merged.is_err() {
                    conflicts.push(name.clone());
                }
                Some(merged.unwrap_or_else(|marked| marked))
            }
            (_, o, t) => o.or(t).cloned(),
        };
        if let Some(text) = kept {
            files.insert(name.clone(), text);
        }
    }
    (files, conflicts)
}

/// The files being written that are kept in `dir`.
pub fn drafts(dir: &Path) -> Files {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            Program::of_file(&name).ok()?;
            let text = std::fs::read_to_string(entry.path()).ok()?;
            Some((name, text))
        })
        .collect()
}

/// Keeps a file being written in `dir`, or forgets it.
pub fn write_draft(dir: &Path, file: &str, text: Option<&str>) -> Result<(), String> {
    // only a program's name, never a path
    Program::of_file(file)?;
    let path = dir.join(file);
    let done = match text {
        Some(text) => std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&path, text)),
        None => match std::fs::remove_file(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        },
    };
    done.map_err(|e| format!("Couldn't keep {file}: {e}"))
}

/// What a model works on: a ledger's files (shared with whoever shows them), and the ledger, to
/// read its state and entries, and to try what it writes on a [`Simulation`] of. `changed` hears
/// of every file it writes or deletes.
pub struct Bench<S: LedgerStore> {
    pub files: Arc<Mutex<Files>>,
    pub ledger: Option<Arc<Ledger<S>>>,
    /// the wasm SDK programs are compiled with
    pub sdk: PathBuf,
    pub changed: Arc<dyn Fn(&str) + Send + Sync>,
    /// hears of every program rustc compiles, for whoever pays for it
    compiled: Option<Arc<dyn Fn() + Send + Sync>>,
    /// hears of the fuel simulations burn
    burned: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    /// what sources compiled to, by their hash, so trying a file compiles only what changed
    built: HashMap<ModuleHash, Vec<u8>>,
    /// the web, as far as the model may reach it
    fetch: Option<Fetch>,
}

impl<S: LedgerStore> Bench<S> {
    pub fn new(
        files: Arc<Mutex<Files>>,
        ledger: Option<Arc<Ledger<S>>>,
        sdk: PathBuf,
        changed: Arc<dyn Fn(&str) + Send + Sync>,
    ) -> Bench<S> {
        Bench {
            files,
            ledger,
            sdk,
            changed,
            compiled: None,
            burned: None,
            built: HashMap::new(),
            fetch: None,
        }
    }

    /// Lets the model reach the web with `fetch`, as far as it lets it.
    pub fn fetching(mut self, fetch: Fetch) -> Self {
        self.fetch = Some(fetch);
        self
    }

    /// Has `compiled` hear of every program rustc compiles.
    pub fn counting_compiles(mut self, compiled: impl Fn() + Send + Sync + 'static) -> Self {
        self.compiled = Some(Arc::new(compiled));
        self
    }

    /// Has `burned` hear of the fuel the simulations it tries programs on burn.
    pub fn counting_fuel(mut self, burned: impl Fn(u64) + Send + Sync + 'static) -> Self {
        self.burned = Some(Arc::new(burned));
        self
    }

    /// `file` compiled from what it has now, by rustc unless it was already.
    async fn build(&mut self, file: &str) -> Result<Vec<u8>, String> {
        let source = self.source(file)?;
        let key = ModuleHash::of(source.as_bytes());
        if let Some(wasm) = self.built.get(&key) {
            return Ok(wasm.clone());
        }
        let wasm = compile(file, &source, &self.sdk).await?;
        if let Some(compiled) = &self.compiled {
            compiled();
        }
        self.built.insert(key, wasm.clone());
        Ok(wasm)
    }

    /// The files' state module and schema, compiled, with `views`' files.
    async fn programs(&mut self, views: &[String]) -> Result<Programs, String> {
        let failing = |file: &str, err: String| format!("{file} doesn't compile:\n{err}");
        let state = self
            .build("state.rs")
            .await
            .map_err(|e| failing("state.rs", e))?;
        let has_schema = self.files().contains_key("schema.rs");
        let schema = match has_schema {
            true => Some(
                self.build("schema.rs")
                    .await
                    .map_err(|e| failing("schema.rs", e))?,
            ),
            false => None,
        };
        let mut built = Vec::new();
        for name in views {
            let file = Program::View(name.clone()).file();
            let wasm = self.build(&file).await.map_err(|e| failing(&file, e))?;
            built.push((name.clone(), wasm));
        }
        Ok(Programs {
            state,
            schema,
            views: built,
        })
    }

    /// Runs `script` against the view `view` of a simulation of the ledger, with what its files
    /// have now: on `entries` if they're given, on the ledger's otherwise (none if there's no
    /// ledger yet).
    async fn try_view(
        &mut self,
        view: &str,
        script: &str,
        entries: Option<Vec<TryEntry>>,
    ) -> Result<String, String> {
        let name = named_as(view, "view_");
        let programs = self.programs(std::slice::from_ref(&name)).await?;
        let script = match script.trim() {
            "" => "printTree();".to_string(),
            script => script.to_string(),
        };
        let ledger = self.ledger.clone();
        let burned = self.burned.clone();
        blocking(move || {
            let (mut simulation, mut report) = simulate(&programs, entries, ledger.as_deref())?;
            report.push('\n');
            let opened = simulation.open_view(&name, &serde_json::Map::new());
            let ran = opened.map(|view| crate::script::run(simulation, view, &script));
            let fuel = match &ran {
                Ok(ran) => ran.simulation.fuel(),
                Err(_) => 0,
            };
            if let Some(burned) = burned {
                burned(fuel);
            }
            let ran = ran.map_err(|err| format!("{report}The view didn't open: {err}"))?;
            report.push_str(&ran.report());
            match ran.error {
                Some(_) => Err(report),
                None => Ok(report),
            }
        })
        .await
    }

    /// Makes the file the report `report` makes from `given` (with the defaults of those not
    /// given) on a simulation of the ledger, with what its files have now: on `entries` if
    /// they're given, on the ledger's otherwise.
    async fn try_report(
        &mut self,
        report: &str,
        given: Params,
        entries: Option<Vec<TryEntry>>,
    ) -> Result<String, String> {
        let name = named_as(report, "report_");
        let file = Program::Report(name).file();
        self.source(&file)?;
        let programs = self.programs(&[]).await?;
        let wasm = self
            .build(&file)
            .await
            .map_err(|e| format!("{file} doesn't compile:\n{e}"))?;
        let ledger = self.ledger.clone();
        let burned = self.burned.clone();
        blocking(move || {
            let host = ReportHost::new().map_err(|e| e.to_string())?;
            let module = host.compile(&wasm).map_err(|e| format!("{file} is {e}"))?;
            let (simulation, mut said) = simulate(&programs, entries, ledger.as_deref())?;
            said.push('\n');
            let simulation = ReadBy(Rc::new(simulation));
            let mut fuel = simulation.0.fuel();
            let made = (|| {
                let (wanted, spent) = host.params_metered(&module, simulation.clone());
                fuel += spent;
                let wanted = wanted.map_err(|e| format!("params() failed: {e}"))?;
                said.push_str(&described(&wanted));
                let params = given.with_defaults(&wanted);
                let missing: Vec<&str> = params
                    .missing(&wanted)
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect();
                if !missing.is_empty() {
                    return Err(format!(
                        "It wasn't run: give {}, required and without a default.",
                        missing.join(", ")
                    ));
                }
                said.push_str(&format!("Run with {}.\n", given_as(&params)));
                let (file, spent) = host.run_metered(&module, simulation.clone(), &params);
                fuel += spent;
                match file {
                    Ok(file) => Ok(shown(&file)),
                    Err(ReportError::Refused(why)) => Err(format!(
                        "It refused, saying (to whoever gave the values): {why}"
                    )),
                    Err(err) => Err(format!("report() failed: {err}")),
                }
            })();
            if let Some(burned) = burned {
                burned(fuel);
            }
            match made {
                Ok(file) => Ok(format!("{said}{file}")),
                Err(err) => Err(format!("{said}{err}")),
            }
        })
        .await
    }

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
            Tool {
                name: "try_view",
                description: TRY_VIEW,
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "view": { "type": "string", "description": "its name, like main for view_main.rs" },
                        "script": { "type": "string", "description": "JavaScript; printTree() if empty" },
                        "entries": {
                            "type": "array",
                            "description": "the entries to start from, oldest first, in place of the ledger's",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "kind": { "type": "string" },
                                    "values": { "type": "object" },
                                    "when": { "type": "integer", "description": "unix seconds; a second after the one before if left out" },
                                },
                                "required": ["kind"],
                            },
                        },
                    },
                    "required": ["view", "script"],
                }),
            },
            Tool {
                name: "try_report",
                description: TRY_REPORT,
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "report": { "type": "string", "description": "its name, like main for report_main.rs" },
                        "params": {
                            "type": "object",
                            "description": "the parameters' values, by name, as people would type or pick them",
                            "additionalProperties": { "type": "string" },
                        },
                        "entries": {
                            "type": "array",
                            "description": "the entries to start from, oldest first, in place of the ledger's",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "kind": { "type": "string" },
                                    "values": { "type": "object" },
                                    "when": { "type": "integer", "description": "unix seconds; a second after the one before if left out" },
                                },
                                "required": ["kind"],
                            },
                        },
                    },
                    "required": ["report"],
                }),
            },
        ];
        if self.ledger.is_some() {
            tools.extend(reading_tools());
        }
        if let Some(fetch) = &self.fetch {
            tools.push(fetch.tool());
        }
        tools
    }

    async fn call(&mut self, call: &Call) -> Result<String, String> {
        let file = || arguments::<OnFile>(call).map(|a| a.file.trim().to_string());
        match call.name.as_str() {
            "list_files" => {
                let files = self.files();
                let list: Vec<String> = ordered(&files)
                    .into_iter()
                    .map(|f| format!("{f} ({} lines)", files[&f].lines().count()))
                    .collect();
                Ok(match list.is_empty() {
                    true => "There are no files.".into(),
                    false => list.join("\n"),
                })
            }
            "read_file" => {
                let source = self.source(&file()?)?;
                let numbered: Vec<String> = source
                    .lines()
                    .enumerate()
                    .map(|(i, line)| format!("{:>4}  {line}", i + 1))
                    .collect();
                Ok(numbered.join("\n"))
            }
            "write_file" => {
                let WriteFile { file, text } = arguments(call)?;
                let file = file.trim();
                self.write(file, text)?;
                Ok(format!("Wrote {file}."))
            }
            "edit_file" => {
                let EditFile { file, old, new } = arguments(call)?;
                let (file, old, new) = (file.trim(), old.as_str(), new.as_str());
                let source = self.source(file)?;
                match source.matches(old).count() {
                    _ if old.is_empty() => Err("Say what to change: `old` is empty.".into()),
                    0 => Err(format!(
                        "{file} doesn't have that: read it again, and copy it as it is."
                    )),
                    1 => {
                        self.write(file, source.replacen(old, new, 1))?;
                        Ok(format!("Changed {file}."))
                    }
                    n => Err(format!(
                        "{file} has that {n} times: give more of it, for it to be there once."
                    )),
                }
            }
            "delete_file" => {
                let file = &file()?;
                if Program::of_file(file)? == Program::State {
                    return Err("The ledger always has its state module.".into());
                }
                self.files()
                    .remove(file)
                    .ok_or_else(|| format!("There's no {file}."))?;
                (self.changed)(file);
                Ok(format!("Deleted {file}."))
            }
            "compile" => {
                let file = &file()?;
                let wasm = self.build(file).await?;
                Ok(format!("{file} compiled ({} KiB).", wasm.len() / 1024))
            }
            "try_view" => {
                let TryView {
                    view,
                    script,
                    entries,
                } = arguments(call)?;
                self.try_view(view.trim(), &script, entries).await
            }
            "try_report" => {
                let TryReport {
                    report,
                    params: given,
                    entries,
                } = arguments(call)?;
                let mut params = Params::default();
                for (name, value) in given.into_iter().flatten() {
                    match value {
                        Value::Null => {}
                        Value::String(value) => params.set(&name, value.as_str()),
                        value => params.set(&name, value.to_string()),
                    }
                }
                self.try_report(report.trim(), params, entries).await
            }
            "fetch" => match &self.fetch {
                Some(fetch) => fetch.call(call).await,
                None => Err("There's no tool called fetch.".into()),
            },
            name => match &self.ledger {
                Some(ledger) => match read(ledger, call).await {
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
            _ if error && call.name == "try_view" => format!(
                "Tried view_{}.rs: {}",
                named_as(call.arguments["view"].as_str().unwrap_or_default(), "view_"),
                content
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or_default()
            ),
            _ if error && call.name == "try_report" => format!(
                "Tried report_{}.rs: {}",
                named_as(
                    call.arguments["report"].as_str().unwrap_or_default(),
                    "report_"
                ),
                content
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or_default()
            ),
            "fetch" => Fetch::step(call, content, error),
            _ if error => format!("{}: {line}", call.name),
            "list_files" => "Listed the files".into(),
            "read_file" => format!("Read {file}"),
            "write_file" => format!("Wrote {file}"),
            "edit_file" => format!("Changed {file}"),
            "delete_file" => format!("Deleted {file}"),
            "compile" => format!("Compiled {file}"),
            "try_view" => format!(
                "Tried view_{}.rs",
                named_as(call.arguments["view"].as_str().unwrap_or_default(), "view_")
            ),
            "try_report" => format!(
                "Tried report_{}.rs",
                named_as(
                    call.arguments["report"].as_str().unwrap_or_default(),
                    "report_"
                )
            ),
            name => read_step(name, &call.arguments).unwrap_or_else(|| format!("Used {name}")),
        }
    }
}

/// `given` without `prefix` (`view_`, `report_`) or `.rs`: a view's or a report's name.
fn named_as(given: &str, prefix: &str) -> String {
    given
        .strip_prefix(prefix)
        .unwrap_or(given)
        .trim_end_matches(".rs")
        .to_string()
}

/// A simulation of `ledger` running `programs`, or of `entries` if they're given, and what it
/// says of how it came to be.
fn simulate<S: LedgerStore>(
    programs: &Programs,
    entries: Option<Vec<TryEntry>>,
    ledger: Option<&Ledger<S>>,
) -> Result<(Simulation, String), String> {
    match (entries, ledger) {
        (Some(entries), _) => made_up(programs, &entries),
        (None, Some(ledger)) => {
            let (simulation, replayed) = Simulation::of_ledger(programs, ledger)?;
            let said = match replayed {
                None => "A simulation of the ledger as it is, with its state.".to_string(),
                Some(replayed) => format!(
                    "A simulation of the ledger, the files' state.rs run over its {} entries{}.",
                    replayed.applied,
                    skips(
                        replayed.failed.len(),
                        replayed.failed.first().map(|(_, why)| why.as_str()),
                        replayed
                            .halted
                            .as_ref()
                            .map(|(id, why)| (id.to_string(), why)),
                    )
                ),
            };
            Ok((simulation, said))
        }
        (None, None) => made_up(programs, &[]),
    }
}

/// The entries a `try_` tool was given to start from, if it was.
#[derive(Deserialize)]
struct OnFile {
    file: String,
}

#[derive(Deserialize)]
struct WriteFile {
    file: String,
    text: String,
}

#[derive(Deserialize)]
struct EditFile {
    file: String,
    old: String,
    new: String,
}

#[derive(Deserialize)]
struct TryView {
    view: String,
    #[serde(default)]
    script: String,
    entries: Option<Vec<TryEntry>>,
}

#[derive(Deserialize)]
struct TryReport {
    report: String,
    params: Option<Map<String, Value>>,
    entries: Option<Vec<TryEntry>>,
}

/// What a report says it takes, a line each.
fn described(params: &[Param]) -> String {
    if params.is_empty() {
        return "It takes no parameters.\n".into();
    }
    let mut said = "It takes:\n".to_string();
    for param in params {
        let kind = format!("{:?}", param.kind).to_lowercase();
        said.push_str(&format!("- {} ({kind}", param.name));
        if !param.label.is_empty() {
            said.push_str(&format!(", asked as \"{}\"", param.label));
        }
        if param.required {
            said.push_str(", required");
        }
        if let Some(default) = &param.default {
            said.push_str(&format!(", {default} by default"));
        }
        if !param.choices.is_empty() {
            let choices: Vec<String> = param
                .choices
                .iter()
                .take(MAX_CHOICES)
                .map(|c| match c.label.is_empty() {
                    true => c.value.clone(),
                    false => format!("{} ({})", c.value, c.label),
                })
                .collect();
            let more = param.choices.len().saturating_sub(MAX_CHOICES);
            said.push_str(&format!(", one of {}", choices.join(", ")));
            if more > 0 {
                said.push_str(&format!(" and {more} more"));
            }
        }
        said.push_str(")\n");
    }
    said
}

/// Parameters as they were given.
fn given_as(params: &Params) -> String {
    let given: Vec<String> = params
        .0
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(n, v)| format!("{n} = {v}"))
        .collect();
    match given.is_empty() {
        true => "nothing".into(),
        false => given.join(", "),
    }
}

/// A file a report made: what it is, and what's in it if it's text, up to [`MAX_SHOWN`] bytes.
fn shown(file: &ReportFile) -> String {
    let mut said = format!(
        "It made {} ({}, {} bytes)",
        file.name,
        file.content_type,
        file.body.len()
    );
    let Ok(text) = std::str::from_utf8(&file.body) else {
        let pdf = file.body.starts_with(b"%PDF-");
        return match (file.content_type.starts_with("application/pdf"), pdf) {
            (true, false) => format!("{said}, which isn't a PDF: it doesn't start with %PDF-."),
            _ => format!("{said}, which isn't text."),
        };
    };
    if text.len() <= MAX_SHOWN {
        return format!("{said}:\n{text}");
    }
    let mut end = MAX_SHOWN;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    said.push_str(&format!(", the first {end} of them:\n{}", &text[..end]));
    said
}

/// A simulation with only `entries`, and what it says of them.
fn made_up(programs: &Programs, entries: &[TryEntry]) -> Result<(Simulation, String), String> {
    let (simulation, seeded) = Simulation::new(programs, entries)?;
    let report = format!(
        "A simulation with {} entries{}.",
        entries.len().min(crate::simulation::MAX_SEEDED),
        skips(
            seeded.skipped.len(),
            seeded.skipped.first().map(|(_, why)| why.as_str()),
            seeded
                .halted
                .as_ref()
                .map(|(at, why)| (format!("number {at}"), why)),
        )
    );
    Ok((simulation, report))
}

/// What the state module made of the entries a simulation started with, if they weren't all
/// fine.
fn skips(skipped: usize, first: Option<&str>, halted: Option<(String, &String)>) -> String {
    let mut said = String::new();
    if let Some(first) = first {
        said.push_str(&format!(
            " (the state module skipped {skipped} of them, the first because: {first})"
        ));
    }
    if let Some((at, why)) = halted {
        said.push_str(&format!(" (the state module halted at entry {at}: {why})"));
    }
    said
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebase_brings_in_what_was_published() {
        let files = |pairs: &[(&str, &str)]| -> Files {
            (pairs.iter())
                .map(|(n, t)| (n.to_string(), t.to_string()))
                .collect()
        };
        let base = files(&[("state.rs", "a\n-\nb\n"), ("view_main.rs", "v\n")]);
        let ours = files(&[
            ("state.rs", "A\n-\nb\n"),
            ("view_main.rs", "v\n"),
            ("schema.rs", "s\n"),
        ]);
        let theirs = files(&[("state.rs", "a\n-\nB\n"), ("report_r.rs", "r\n")]);
        let (merged, conflicts) = rebase(&base, &ours, &theirs);
        assert!(conflicts.is_empty());
        let expected = [
            ("state.rs", "A\n-\nB\n"),
            ("schema.rs", "s\n"),
            ("report_r.rs", "r\n"),
        ];
        assert_eq!(merged, files(&expected));
    }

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
