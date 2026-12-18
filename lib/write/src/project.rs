//! A ledger as the files of a directory, to edit by hand and push to a ledger, founding it the
//! first time, without the admin app; or to take a ledger elsewhere (out of a service, home):
//!
//! - `ledger.toml`: its name, its members (by their keys, in hex, with their roles: devices
//!   become members with invites, so it only names, or leaves out, those that are), and once it's
//!   founded (or exported), its `id` and the version of its config, which only says;
//! - `rule.cel`: the CEL expression that says who may write what (see [`almanac::Rule`]);
//! - `providers.toml`: the models of providers it lends the apps, for inference and speech;
//! - its programs, by file name (see [`Program`]): `state`, `schema`, `view_<name>` and
//!   `report_<name>`, each either `.rs`, its source, compiled when it's pushed, or `.wasm`, built
//!   elsewhere.
//!
//! The files are kept in memory, by name ([`Dir`]): the CLI reads and writes them in a
//! directory, a service hands them out to download.

use crate::{
    LedgerStore,
    programs::{self, Files, Program},
};
use almanac::{
    ApplyReport, Config, DEFAULT_RULE, LedgerId, Member, MemberRole, ModuleHash, Modules, Rule,
};
use almanac_common::{
    ai::{Account, Wire},
    entry::{from_hex, to_hex},
};
use almanac_node::{Ledger, Library};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

/// A ledger's directory, as its files, by name.
pub type Dir = BTreeMap<String, Vec<u8>>;

pub const LEDGER_FILE: &str = "ledger.toml";
pub const RULE_FILE: &str = "rule.cel";
pub const PROVIDERS_FILE: &str = "providers.toml";

const LEDGER_HEADER: &str = "\
# The ledger this directory is of. `alm apply` founds it the first time, and writes its id here;
# from then on it updates it, as one of its leaders. Members are by their keys (node ids), in hex:
# devices become members with invites (`alm invite`), and here they're renamed, given roles or
# taken out. A `leader` changes anything, an `admin` only takes out (and invites) members, and a
# `member` nothing. The version only says what the ledger's config is: changing it changes nothing.
";

const PROVIDERS_HEADER: &str = "\
# The models the ledger lends its members' apps, from accounts with their providers. Their keys go
# to every member, who may keep them. Each kind may have several: the apps use the first, and a
# member may pick another of `inference`.
";

const PROVIDERS_EXAMPLE: &str = "\
#
# [[inference]]                 # asked to put what's said into a view, and about the ledger
# provider = \"openai\"
# base_url = \"https://api.openai.com/v1\"
# wire = \"openai\"               # or \"anthropic\"
# api_key = \"...\"
# model = \"...\"
#
# [[speech]]                    # turns what's said into text; without one, dictation is typed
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<u64>,
    name: String,
    #[serde(default)]
    members: Vec<MemberFile>,
}

#[derive(Serialize, Deserialize)]
struct MemberFile {
    /// its key, its node id, in hex
    key: String,
    #[serde(default)]
    name: String,
    /// `leader`, `admin` or `member`
    #[serde(default = "member")]
    role: String,
}

fn member() -> String {
    MemberRole::Member.as_str().into()
}

/// What `providers.toml` says.
#[derive(Default, Serialize, Deserialize)]
struct ProvidersFile {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    inference: Vec<AccountFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    speech: Vec<AccountFile>,
}

#[derive(Serialize, Deserialize)]
struct AccountFile {
    /// the preset it's of
    #[serde(default, skip_serializing_if = "String::is_empty")]
    provider: String,
    base_url: String,
    wire: Wire,
    api_key: String,
    model: String,
}

impl AccountFile {
    fn of(account: &Account) -> Self {
        AccountFile {
            provider: account.preset.clone(),
            base_url: account.base_url.clone(),
            wire: account.wire,
            api_key: account.api_key.clone(),
            model: account.model.clone(),
        }
    }

    fn account(self) -> Account {
        Account {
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
    inference: Vec<Account>,
    speech: Vec<Account>,
    /// the programs' sources
    files: Files,
    /// the programs built elsewhere, by the file their source would have
    prebuilt: BTreeMap<String, Vec<u8>>,
}

/// The files of a new ledger called `name`: its programs from templates, the default rule, and
/// no providers.
pub fn starting(name: &str) -> Dir {
    let mut dir: Dir = (programs::starting_files().into_iter())
        .map(|(file, text)| (file, text.into_bytes()))
        .collect();
    let meta = Meta {
        name: name.trim().to_string(),
        ..Meta::default()
    };
    dir.insert(LEDGER_FILE.into(), meta_file(&meta));
    dir.insert(RULE_FILE.into(), format!("{DEFAULT_RULE}\n").into_bytes());
    dir.insert(PROVIDERS_FILE.into(), providers_file(&[], &[]));
    dir
}

/// The files of what `ledger` is made of, to edit and push: its config, and its programs, as
/// their sources where its config keeps them, or else as they're built. Also the programs it
/// couldn't have, which this peer hasn't fetched yet.
pub fn export<S: LedgerStore>(ledger: &Ledger<S>) -> (Dir, Vec<String>) {
    let (config, modules) = (ledger.config(), ledger.modules());
    let sources = programs::published(&config, &modules);
    let mut dir = Dir::new();
    let mut missing = Vec::new();
    let mut running = vec![(Program::State, config.state)];
    running.extend(config.schema.map(|hash| (Program::Schema, hash)));
    running.extend((config.views.iter()).map(|m| (Program::View(m.name.clone()), m.module)));
    running.extend((config.reports.iter()).map(|m| (Program::Report(m.name.clone()), m.module)));
    for (program, hash) in running {
        let file = program.file();
        if sources.contains_key(&file) {
            continue;
        }
        let built = file.replace(".rs", ".wasm");
        match modules.get(&hash) {
            Some(wasm) => {
                dir.insert(built, wasm.clone());
            }
            None => missing.push(built),
        }
    }
    for (file, text) in sources {
        dir.insert(file, text.into_bytes());
    }
    let members = (config.members.iter())
        .map(|m| MemberFile {
            key: to_hex(&m.key),
            name: m.name.clone(),
            role: m.role.as_str().into(),
        })
        .collect();
    let meta = Meta {
        id: Some(ledger.id.to_string()),
        version: Some(config.version),
        name: config.name.clone(),
        members,
    };
    dir.insert(LEDGER_FILE.into(), meta_file(&meta));
    let rule = format!("{}\n", config.rule.trim_end());
    dir.insert(RULE_FILE.into(), rule.into_bytes());
    let providers = providers_file(&config.inference, &config.speech);
    dir.insert(PROVIDERS_FILE.into(), providers);
    (dir, missing)
}

/// What came of pushing a directory.
pub enum Pushed {
    /// a ledger founded with it, and its `ledger.toml` as it is now, with its id
    Founded(LedgerId, Vec<u8>),
    Updated(ApplyReport),
    Unchanged,
}

/// Makes the ledger `dir` is of what it says, compiling its sources with the wasm SDK in `sdk`:
/// founds it, which `me` leads, if its `ledger.toml` has no id yet, or else updates it, which
/// this peer must lead, or be an admin of, changing only its members.
pub async fn push<S: LedgerStore>(
    library: &Library<S>,
    me: &str,
    dir: &Dir,
    sdk: &Path,
) -> Result<Pushed, String> {
    let project = read(dir)?;
    if project.meta.name.trim().is_empty() {
        return Err(format!("{LEDGER_FILE} gives the ledger no name"));
    }
    if !project.files.is_empty() && !crate::compile::available(sdk) {
        return Err(format!(
            "there's no wasm SDK to compile the sources with in {}: build one with `just \
             wasm-sdk`, say where it is, or give the programs built, as .wasm",
            sdk.display()
        ));
    }
    let publish = async |config: &Config, built: &Modules| {
        programs::publish_with(&project.files, &project.prebuilt, config, built, sdk).await
    };
    let fail = |e: anyhow::Error| format!("{e:#}");
    let Some(id) = &project.meta.id else {
        // as it'd be founded by anybody, with no programs yet, which they're all compiled for
        let nobody = Member {
            key: [0; 32],
            name: String::new(),
            role: MemberRole::Leader,
        };
        let first = Config::first(nobody, &project.meta.name, ModuleHash::of(b""));
        let founder = Member {
            key: library.author().public(),
            name: me.to_string(),
            role: MemberRole::Leader,
        };
        let founded = members(&project.meta, &Config::first(founder, "", first.state))?;
        let publication = (publish(&first, &Modules::new()).await?)
            .ok_or("there are no programs to found it with")?;
        let mut modules = publication.modules;
        let published = publication.config;
        let state = (modules.remove(&published.state)).ok_or("the state module wasn't built")?;
        let ledger = library
            .found_with(&project.meta.name, me, state, modules, |c| {
                c.views = published.views;
                c.reports = published.reports;
                c.schema = published.schema;
                c.sources = published.sources;
                c.rule = project.rule.clone();
                c.inference = project.inference.clone();
                c.speech = project.speech.clone();
                c.members = founded;
            })
            .map_err(fail)?;
        let mut meta = project.meta;
        meta.id = Some(ledger.id.to_string());
        return Ok(Pushed::Founded(ledger.id, meta_file(&meta)));
    };
    let id: LedgerId =
        (id.parse()).map_err(|_| format!("{LEDGER_FILE} has an id that isn't a ledger's: {id}"))?;
    let ledger = library.get(&id).ok_or_else(|| {
        format!(
            "ledger {id} isn't here: join it, or take its id out of {LEDGER_FILE} to found \
             another"
        )
    })?;
    let config = ledger.config();
    let role = ledger.env().role();
    if role == Some(MemberRole::Admin) {
        let (exported, _) = export(&ledger);
        let names = dir.keys().chain(exported.keys());
        let renamed = project.meta.name.trim() != config.name;
        let mut changed = names
            .filter(|n| n.as_str() != LEDGER_FILE && dir.get(*n) != exported.get(*n))
            .cloned()
            .chain(renamed.then(|| LEDGER_FILE.to_string()));
        if let Some(file) = changed.next() {
            return Err(format!(
                "{file} isn't as the ledger has it: an admin only changes who's a member, in \
                 {LEDGER_FILE}"
            ));
        }
        let mut next = config.clone();
        next.members = members(&project.meta, &config)?;
        if next == config {
            return Ok(Pushed::Unchanged);
        }
        let report = library
            .reconfigure(&id, move |c| *c = next, Modules::new())
            .map_err(fail)?;
        return Ok(Pushed::Updated(report));
    }
    if role != Some(MemberRole::Leader) {
        return Err(format!(
            "this peer doesn't lead ledger {id}: only its leaders change it"
        ));
    }
    let (mut next, modules) = match publish(&config, &ledger.modules()).await? {
        Some(publication) => (publication.config, publication.modules),
        None => (config.clone(), Modules::new()),
    };
    next.name = project.meta.name.trim().to_string();
    next.rule = project.rule.clone();
    next.inference = project.inference.clone();
    next.speech = project.speech.clone();
    next.members = members(&project.meta, &next)?;
    if next == config {
        return Ok(Pushed::Unchanged);
    }
    // the version is the next one's, whatever this says
    let report = library
        .reconfigure(&id, move |c| *c = next, modules)
        .map_err(fail)?;
    Ok(Pushed::Updated(report))
}

/// The members `meta` names, with their roles, which `config` must have already; those of
/// `config` if it names none.
fn members(meta: &Meta, config: &Config) -> Result<Vec<Member>, String> {
    if meta.members.is_empty() {
        return Ok(config.members.clone());
    }
    let mut members = Vec::new();
    for member in &meta.members {
        let key = parse_key(&member.key).ok_or_else(|| format!("{} isn't a key", member.key))?;
        if !config.is_member(&key) {
            return Err(format!(
                "{LEDGER_FILE} names {}, which isn't a member: devices become members with \
                 invites (`alm invite`)",
                member.key
            ));
        }
        let role = MemberRole::parse(&member.role).ok_or_else(|| {
            format!(
                "{LEDGER_FILE} gives {} the role {}: it's leader, admin or member",
                member.key, member.role
            )
        })?;
        members.push(Member {
            key,
            name: member.name.trim().to_string(),
            role,
        });
    }
    Ok(members)
}

fn read(dir: &Dir) -> Result<Project, String> {
    let text = |file: &str| -> Result<Option<String>, String> {
        (dir.get(file))
            .map(|bytes| String::from_utf8(bytes.clone()).map_err(|_| format!("{file} isn't text")))
            .transpose()
    };
    let meta = text(LEDGER_FILE)?.ok_or(format!("there's no {LEDGER_FILE}"))?;
    let meta: Meta =
        toml::from_str(&meta).map_err(|e| format!("{LEDGER_FILE} isn't as it should be: {e}"))?;
    if let Some(member) = meta.members.iter().find(|m| parse_key(&m.key).is_none()) {
        return Err(format!(
            "{LEDGER_FILE} has a member whose key isn't one: {}",
            member.key
        ));
    }
    let rule = text(RULE_FILE)?.map_or(DEFAULT_RULE.to_string(), |r| r.trim().to_string());
    Rule::check(&rule).map_err(|e| format!("{RULE_FILE} doesn't compile: {e}"))?;
    let providers: ProvidersFile = match text(PROVIDERS_FILE)? {
        None => ProvidersFile::default(),
        Some(text) => toml::from_str(&text)
            .map_err(|e| format!("{PROVIDERS_FILE} isn't as it should be: {e}"))?,
    };
    let (mut files, mut prebuilt) = (Files::new(), BTreeMap::new());
    for (name, bytes) in dir {
        if name.ends_with(".rs") {
            Program::of_file(name)?;
            files.insert(name.clone(), text(name)?.unwrap_or_default());
        } else if let Some(stem) = name.strip_suffix(".wasm") {
            let file = format!("{stem}.rs");
            Program::of_file(&file).map_err(|e| format!("{name}: {e}"))?;
            prebuilt.insert(file, bytes.clone());
        }
    }
    Ok(Project {
        meta,
        rule,
        inference: providers.inference.into_iter().map(AccountFile::account).collect(),
        speech: providers.speech.into_iter().map(AccountFile::account).collect(),
        files,
        prebuilt,
    })
}

fn providers_file(inference: &[Account], speech: &[Account]) -> Vec<u8> {
    if inference.is_empty() && speech.is_empty() {
        return format!("{PROVIDERS_HEADER}{PROVIDERS_EXAMPLE}").into_bytes();
    }
    let file = ProvidersFile {
        inference: inference.iter().map(AccountFile::of).collect(),
        speech: speech.iter().map(AccountFile::of).collect(),
    };
    let toml = toml::to_string_pretty(&file).unwrap_or_default();
    format!("{PROVIDERS_HEADER}\n{toml}").into_bytes()
}

fn meta_file(meta: &Meta) -> Vec<u8> {
    let toml = toml::to_string_pretty(meta).unwrap_or_default();
    format!("{LEDGER_HEADER}\n{toml}").into_bytes()
}

fn parse_key(hex: &str) -> Option<[u8; 32]> {
    from_hex(hex.trim())?.try_into().ok()
}

/// Whether a file is one of those a ledger's directory is made of.
pub fn is_ours(name: &str) -> bool {
    [LEDGER_FILE, RULE_FILE, PROVIDERS_FILE].contains(&name)
        || name.ends_with(".rs")
        || name.ends_with(".wasm")
}

/// Reads the files of a ledger's directory: those it's made of, by their names.
pub fn read_dir(path: &Path) -> std::io::Result<Dir> {
    let mut dir = Dir::new();
    for entry in std::fs::read_dir(path)? {
        let path = entry?.path();
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        if is_ours(&name) && path.is_file() {
            dir.insert(name, std::fs::read(&path)?);
        }
    }
    Ok(dir)
}
