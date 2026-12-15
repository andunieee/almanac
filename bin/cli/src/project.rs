//! A ledger as a directory of files, to edit by hand and push to a ledger, founding it the first
//! time, without the admin app:
//!
//! - `ledger.toml`: its name, its members, and once it's founded (or exported), its `id`;
//! - `rule.cel`: the CEL expression that says who may write what (see [`rigatonn::Rule`]);
//! - `dictation.toml`: the models of providers the apps take dictation with, if they do;
//! - its programs, by file name (see [`Program`]): `state`, `schema`, `view_<name>` and
//!   `report_<name>`, each either `.rs`, its source, compiled when it's pushed, or `.wasm`, built
//!   elsewhere.

use anyhow::{Context, anyhow, ensure};
use rigatonn::{
    ApplyReport, Config, DEFAULT_RULE, Dictation, LedgerId, MdbxStore, Member, ModuleHash, Modules,
    Rule,
};
use rigatonn_common::ai::{Account, Wire};
use rigatonn_node::{Ledger, Library};
use rigatonn_write::programs::{self, Files, Program};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

const LEDGER_FILE: &str = "ledger.toml";
const RULE_FILE: &str = "rule.cel";
const DICTATION_FILE: &str = "dictation.toml";

const LEDGER_HEADER: &str = "\
# The ledger this directory is of. `rigatonn push` founds it the first time, and writes its id
# here; from then on it updates it, as its leader. Members are by their node id.
";

const DICTATION_TEMPLATE: &str = "\
# The models the apps take dictation with, from accounts with their providers. Their keys go to
# every member of the ledger, who may keep them. Leave this file without tables for none.
#
# [chat]                        # puts what's said into a view
# provider = \"openai\"
# base_url = \"https://api.openai.com/v1\"
# wire = \"openai\"               # or \"anthropic\"
# api_key = \"...\"
# model = \"...\"
#
# [speech]                      # turns what's said into text; without it, dictation is typed
# provider = \"openai\"
# base_url = \"https://api.openai.com/v1\"
# wire = \"openai\"
# api_key = \"...\"
# model = \"...\"
";

/// What `ledger.toml` says.
#[derive(Default, Serialize, Deserialize)]
struct Meta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    name: String,
    #[serde(default)]
    members: Vec<MemberFile>,
}

#[derive(Serialize, Deserialize)]
struct MemberFile {
    /// its node id
    key: String,
    #[serde(default)]
    name: String,
}

/// What `dictation.toml` says.
#[derive(Serialize, Deserialize)]
struct DictationFile {
    chat: AccountFile,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    speech: Option<AccountFile>,
}

#[derive(Serialize, Deserialize)]
struct AccountFile {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    name: String,
    /// the preset it's of
    #[serde(default)]
    provider: String,
    base_url: String,
    wire: Wire,
    api_key: String,
    model: String,
}

impl AccountFile {
    fn of(account: &Account) -> Self {
        AccountFile {
            name: account.name.clone(),
            provider: account.preset.clone(),
            base_url: account.base_url.clone(),
            wire: account.wire,
            api_key: account.api_key.clone(),
            model: account.model.clone(),
        }
    }

    fn account(self) -> Account {
        Account {
            id: String::new(),
            name: self.name,
            preset: self.provider,
            base_url: self.base_url,
            wire: self.wire,
            api_key: self.api_key,
            model: self.model,
        }
    }
}

/// A ledger's directory, as it's read.
struct Project {
    meta: Meta,
    rule: String,
    dictation: Option<Dictation>,
    /// the programs' sources
    files: Files,
    /// the programs built elsewhere, by the file their source would have
    prebuilt: BTreeMap<String, Vec<u8>>,
}

/// Makes `dir` a new ledger's directory: its programs from templates, the default rule, and no
/// dictation.
pub fn init(dir: &Path, name: &str) -> anyhow::Result<()> {
    fresh(dir)?;
    for (file, text) in programs::starting_files() {
        write(dir, &file, text)?;
    }
    let meta = Meta {
        name: name.trim().to_string(),
        ..Meta::default()
    };
    write_meta(dir, &meta)?;
    write(dir, RULE_FILE, format!("{DEFAULT_RULE}\n"))?;
    write(dir, DICTATION_FILE, DICTATION_TEMPLATE)
}

/// Writes what `ledger` is made of in `dir`, to edit and push: its config, and its programs, as
/// their sources where its config keeps them, or else as they're built. Returns the programs
/// that it couldn't, which this peer hasn't fetched yet.
pub fn export(ledger: &Ledger<MdbxStore>, dir: &Path) -> anyhow::Result<Vec<String>> {
    fresh(dir)?;
    let (config, modules) = (ledger.config(), ledger.modules());
    let sources = programs::published(&config, &modules);
    let mut missing = Vec::new();
    let mut running = vec![(Program::State, config.state)];
    running.extend(config.schema.map(|hash| (Program::Schema, hash)));
    running.extend(
        config
            .views
            .iter()
            .map(|m| (Program::View(m.name.clone()), m.module)),
    );
    running.extend((config.reports.iter()).map(|m| (Program::Report(m.name.clone()), m.module)));
    for (program, hash) in running {
        let file = program.file();
        if sources.contains_key(&file) {
            continue;
        }
        let built = file.replace(".rs", ".wasm");
        match modules.get(&hash) {
            Some(wasm) => write(dir, &built, wasm)?,
            None => missing.push(built),
        }
    }
    for (file, text) in &sources {
        write(dir, file, text)?;
    }
    let members = (config.members.iter())
        .map(|m| MemberFile {
            key: node_id(&m.key),
            name: m.name.clone(),
        })
        .collect();
    let meta = Meta {
        id: Some(ledger.id.to_string()),
        name: config.name.clone(),
        members,
    };
    write_meta(dir, &meta)?;
    write(dir, RULE_FILE, format!("{}\n", config.rule.trim_end()))?;
    match &config.dictation {
        Some(dictation) => {
            let file = DictationFile {
                chat: AccountFile::of(&dictation.chat),
                speech: dictation.speech.as_ref().map(AccountFile::of),
            };
            write(dir, DICTATION_FILE, toml::to_string_pretty(&file)?)?;
        }
        None => write(dir, DICTATION_FILE, DICTATION_TEMPLATE)?,
    }
    Ok(missing)
}

/// What came of pushing a directory.
pub enum Pushed {
    Founded(LedgerId),
    Updated(ApplyReport),
    Unchanged,
}

/// Makes the ledger `dir` is of what it says, compiling its sources with the wasm SDK in `sdk`:
/// founds it, which `me` leads, if `ledger.toml` has no id yet, and writes its id there, or
/// else updates it, which this peer must lead.
pub fn push(
    library: &Library<MdbxStore>,
    me: &str,
    dir: &Path,
    sdk: &Path,
) -> anyhow::Result<Pushed> {
    let project = read(dir)?;
    ensure!(
        !project.meta.name.trim().is_empty(),
        "{LEDGER_FILE} gives the ledger no name"
    );
    if !project.files.is_empty() {
        ensure!(
            rigatonn_write::compile::available(sdk),
            "there's no wasm SDK to compile the sources with in {}: build one with `just \
             wasm-sdk`, say where it is with --sdk or RIGATONN_WASM_SDK, or give the programs \
             built, as .wasm",
            sdk.display()
        );
    }
    let runtime = tokio::runtime::Runtime::new()?;
    let publish = |config: &Config, built: &Modules| {
        let job = programs::publish_with(&project.files, &project.prebuilt, config, built, sdk);
        runtime.block_on(job).map_err(anyhow::Error::msg)
    };
    let Some(id) = &project.meta.id else {
        // as it'd be founded by anybody, with no programs yet, which they're all compiled for
        let nobody = Member {
            key: [0; 32],
            name: String::new(),
        };
        let first = Config::first(nobody, &project.meta.name, ModuleHash::of(b""));
        let publication =
            publish(&first, &Modules::new())?.context("there are no programs to found it with")?;
        let mut modules = publication.modules;
        let published = publication.config;
        let state = modules
            .remove(&published.state)
            .context("the state module wasn't built")?;
        let ledger = library.found_with(&project.meta.name, me, state, modules, |c| {
            c.views = published.views;
            c.reports = published.reports;
            c.schema = published.schema;
            c.sources = published.sources;
            c.rule = project.rule.clone();
            c.dictation = project.dictation.clone();
            c.members = project_members(&project.meta, c);
        })?;
        let mut meta = project.meta;
        meta.id = Some(ledger.id.to_string());
        write_meta(dir, &meta)?;
        return Ok(Pushed::Founded(ledger.id));
    };
    let id: LedgerId = id
        .parse()
        .map_err(|_| anyhow!("{LEDGER_FILE} has an id that isn't a ledger's: {id}"))?;
    let ledger = library.get(&id).ok_or_else(|| {
        anyhow!(
            "ledger {id} isn't here: join it, or take its id out of {LEDGER_FILE} to found \
             another"
        )
    })?;
    ensure!(
        ledger.env().leads(),
        "this peer doesn't lead ledger {id}: only its leader changes it"
    );
    let config = ledger.config();
    let (mut next, modules) = match publish(&config, &ledger.modules())? {
        Some(publication) => (publication.config, publication.modules),
        None => (config.clone(), Modules::new()),
    };
    next.name = project.meta.name.trim().to_string();
    next.rule = project.rule.clone();
    next.dictation = project.dictation.clone();
    next.members = project_members(&project.meta, &next);
    if next == config {
        return Ok(Pushed::Unchanged);
    }
    // the version is the next one's, whatever this says
    let report = library.reconfigure(&id, move |c| *c = next, modules)?;
    Ok(Pushed::Updated(report))
}

/// The members `meta` names (whose keys were checked as it was read), and the leader of
/// `config` first if it doesn't name it.
fn project_members(meta: &Meta, config: &Config) -> Vec<Member> {
    let mut members: Vec<Member> = (meta.members.iter())
        .filter_map(|m| {
            Some(Member {
                key: parse_node_id(&m.key).ok()?,
                name: m.name.trim().to_string(),
            })
        })
        .collect();
    if !members.iter().any(|m| m.key == config.leader) {
        let leader = (config.members.iter())
            .find(|m| m.key == config.leader)
            .cloned()
            .unwrap_or(Member {
                key: config.leader,
                name: String::new(),
            });
        members.insert(0, leader);
    }
    members
}

fn read(dir: &Path) -> anyhow::Result<Project> {
    let text = |file: &str| -> anyhow::Result<Option<String>> {
        match std::fs::read_to_string(dir.join(file)) {
            Ok(text) => Ok(Some(text)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err).with_context(|| format!("couldn't read {file}")),
        }
    };
    let meta: Meta = toml::from_str(
        &text(LEDGER_FILE)?.with_context(|| format!("{} has no {LEDGER_FILE}", dir.display()))?,
    )
    .with_context(|| format!("{LEDGER_FILE} isn't as it should be"))?;
    for member in &meta.members {
        parse_node_id(&member.key)
            .with_context(|| format!("{LEDGER_FILE} has a member whose key isn't a node id"))?;
    }
    let rule = text(RULE_FILE)?.map_or(DEFAULT_RULE.to_string(), |r| r.trim().to_string());
    Rule::check(&rule).map_err(|e| anyhow!("{RULE_FILE} doesn't compile: {e}"))?;
    let dictation = match text(DICTATION_FILE)? {
        None => None,
        Some(text) => {
            let table: toml::Table = toml::from_str(&text)
                .with_context(|| format!("{DICTATION_FILE} isn't as it should be"))?;
            if table.is_empty() {
                None
            } else {
                let file: DictationFile = table
                    .try_into()
                    .with_context(|| format!("{DICTATION_FILE} isn't as it should be"))?;
                Some(Dictation {
                    chat: file.chat.account(),
                    speech: file.speech.map(AccountFile::account),
                })
            }
        }
    };
    let (mut files, mut prebuilt) = (Files::new(), BTreeMap::new());
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        if name.ends_with(".rs") {
            Program::of_file(&name).map_err(anyhow::Error::msg)?;
            files.insert(name, std::fs::read_to_string(&path)?);
        } else if let Some(stem) = name.strip_suffix(".wasm") {
            let file = format!("{stem}.rs");
            Program::of_file(&file).map_err(|e| anyhow!("{name}: {e}"))?;
            prebuilt.insert(file, std::fs::read(&path)?);
        }
    }
    Ok(Project {
        meta,
        rule,
        dictation,
        files,
        prebuilt,
    })
}

/// Makes sure `dir` is there and empty, not to mix what's written with what was there.
fn fresh(dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    ensure!(
        std::fs::read_dir(dir)?.next().is_none(),
        "{} isn't empty",
        dir.display()
    );
    Ok(())
}

fn write_meta(dir: &Path, meta: &Meta) -> anyhow::Result<()> {
    write(
        dir,
        LEDGER_FILE,
        format!("{LEDGER_HEADER}\n{}", toml::to_string_pretty(meta)?),
    )
}

fn write(dir: &Path, file: &str, contents: impl AsRef<[u8]>) -> anyhow::Result<()> {
    let path: PathBuf = dir.join(file);
    std::fs::write(&path, contents).with_context(|| format!("couldn't write {}", path.display()))
}

fn node_id(key: &[u8; 32]) -> String {
    iroh::PublicKey::from_bytes(key)
        .map_or_else(|_| rigatonn_common::entry::to_hex(key), |k| k.to_string())
}

fn parse_node_id(text: &str) -> anyhow::Result<[u8; 32]> {
    let key: iroh::PublicKey = text.trim().parse()?;
    Ok(*key.as_bytes())
}
