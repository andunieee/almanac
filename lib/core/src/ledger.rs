//! What a ledger's members agree on besides its log: its [`Config`], set by its leaders.
//!
//! Its leaders pick the state module everybody runs (which builds the ledger's state from its
//! entries) and the modules that show the state and ask for entries (views, reports and its
//! schema), who the members are (only they sync the ledger) and what they're called, and the rule
//! that says who may write what. Every peer enforces the rule on every version, so they all reach
//! the same state from the same log. It also names the sources the modules were written in, for
//! the members to read, and the providers of models it lends the members' apps.
//!
//! A ledger keeps every config it had, each signed by who made it and naming the one it was
//! made from: its [`Lineage`]. The first is its founder's (the ledger's id is made from its key),
//! and each after it is checked against the one before: a leader may change anything, and an
//! admin only add and take out members. Two leaders may change the same config at once: then
//! the change made first stands, by when they say they made it, and the other is dropped. Modules
//! and sources are named by their hashes, and fetched apart from it.
//!
//! A version is judged once, by the rule of the config in effect when it was made, and stored
//! only if that rule allows it. A config that changes how versions are judged (the rule, or the
//! members and roles it sees) carries a [`Cutoff`]: the fingerprint of the log of versions made
//! before it, as the peer that made it had them. That log stands as it is: each peer settles
//! its own against it before syncing anything else, and judges only what's made after it by
//! the new rule.

use crate::author::signed_by;
use crate::ids::{LedgerId, ModuleHash};
use almanac_common::ai::Account;
use almanac_common::entry::{Entry, EntryId, to_hex};
use almanac_common::rmp_json;
use serde::{Deserialize, Serialize};

/// The rule of a new ledger: anyone who has it may write.
pub const DEFAULT_RULE: &str = "true";

/// The [`Config::format`] configs are made in.
pub const CONFIG_FORMAT: u32 = 6;

/// The oldest [`Config::format`] a lineage may have, before [`Cutoff`]s: such configs judge
/// versions as the next ones do, and change the rule without one.
const FIRST_FORMAT: u32 = 5;

/// The log of versions made before `before` (a time, as ids have it: see [`EntryId`]) as the
/// peer that changed the rule had it, by its fingerprint (see [`crate::sync::fingerprint`]):
/// every peer's has to come to be it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cutoff {
    pub before: EntryId,
    #[serde(with = "serde_bytes")]
    pub fingerprint: [u8; 16],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    #[serde(with = "serde_bytes")]
    pub key: [u8; 32],
    pub name: String,
    pub role: MemberRole,
}

/// What a member may change in the config.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemberRole {
    /// anything
    Leader,
    /// only who's a member: it adds and takes out members, not leaders nor admins
    Admin,
    /// nothing
    #[default]
    Member,
}

impl MemberRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            MemberRole::Leader => "leader",
            MemberRole::Admin => "admin",
            MemberRole::Member => "member",
        }
    }

    pub fn parse(s: &str) -> Option<MemberRole> {
        match s.trim() {
            "leader" => Some(MemberRole::Leader),
            "admin" => Some(MemberRole::Admin),
            "member" => Some(MemberRole::Member),
            _ => None,
        }
    }
}

/// A module a ledger's config names besides its state module, by a name of its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Module {
    pub name: String,
    /// its WASM is fetched from any member that has it
    pub module: ModuleHash,
}

impl Module {
    /// A module called `name`, of `wasm`.
    pub fn new(name: &str, wasm: &[u8]) -> Module {
        Module {
            name: name.trim().to_string(),
            module: ModuleHash::of(wasm),
        }
    }
}

/// The source a module of the ledger was written in, for its members to read. It's only told:
/// what runs is the module the config names, which may have been built from anything.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    /// the module's file, by which the config's modules are told apart (`state.rs`, say)
    pub file: String,
    /// what it's written in: `rust`
    pub language: String,
    /// its text, which is fetched from any member that has it, as modules are
    pub text: ModuleHash,
}

/// Which of a config's modules besides its state module: a view or a report, by name, or its
/// schema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Role {
    View(String),
    Report(String),
    Schema,
}

/// Configs are signed as they're encoded, packed MessagePack, which has a struct's fields by
/// position: a field added later changes what every config signs, and needs a new
/// [`Config::format`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    pub ledger: LedgerId,
    /// what the ledger's id is made from, with its founder's key
    #[serde(with = "serde_bytes")]
    pub seed: [u8; 16],
    /// the rules it follows, which never go back (see [`CONFIG_FORMAT`])
    pub format: u32,
    /// from 1, one more with every change
    pub version: u64,
    /// the config it was made from (see [`SignedConfig::hash`]): none for the first
    #[serde(with = "serde_bytes")]
    pub parent: Option<[u8; 32]>,
    /// who made it, and signs it: a leader of the config it was made from, or an admin of it
    #[serde(with = "serde_bytes")]
    pub signer: [u8; 32],
    /// when it was made, in milliseconds since the unix epoch, as its signer says: of two made
    /// from the same config, the earlier stands
    pub made: u64,
    pub name: String,
    /// the build of the state module everybody runs over the entries, which builds the ledger's
    /// state from them: its WASM is fetched from any member that has it
    pub state: ModuleHash,
    /// [hypereffect](https://andunieee.github.io/hypereffect/) views of the state, which the apps
    /// show and which may ask for entries (see [`crate::ViewSession`])
    pub views: Vec<Module>,
    /// read-only reports of the state and the entries, which make files from them given some
    /// parameters (see [`crate::ReportHost`])
    pub reports: Vec<Module>,
    /// what describes the entries the state module takes and suggests values for them, for apps
    /// that edit entries themselves (see [`almanac_common::schema`])
    pub schema: Option<ModuleHash>,
    /// who syncs the ledger, its leaders and admins among them, by the names they were given
    pub members: Vec<Member>,
    /// a CEL expression: whether a version may be in effect (see [`Rule`])
    pub rule: String,
    /// the sources of its modules, as they were written, one file each
    pub sources: Vec<Source>,
    /// the models the members' apps ask (to put what's said into a view, say), each of an
    /// account with its provider: the first, unless a member picks another. Their keys go to
    /// every member, who may keep them: a key a member shouldn't have anymore is to be revoked
    /// with its provider.
    pub inference: Vec<Account>,
    /// the models the apps turn speech into text with, the same way: they use the first
    pub speech: Vec<Account>,
    /// the log that stands since the rule, or the members it sees, last changed: none until
    /// they do. Left out when there's none, as configs made before it were.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutoff: Option<Cutoff>,
}

impl Config {
    /// The first config of a new ledger, which `founder` leads, its only member.
    pub fn first(founder: Member, name: &str, state: ModuleHash) -> Config {
        let mut seed = [0; 16];
        getrandom::fill(&mut seed).expect("no randomness available");
        Config {
            ledger: LedgerId::founded(&founder.key, &seed),
            seed,
            format: CONFIG_FORMAT,
            version: 1,
            parent: None,
            signer: founder.key,
            made: now_millis(),
            name: name.trim().to_string(),
            state,
            views: Vec::new(),
            reports: Vec::new(),
            schema: None,
            members: vec![Member {
                role: MemberRole::Leader,
                ..founder
            }],
            rule: DEFAULT_RULE.into(),
            sources: Vec::new(),
            inference: Vec::new(),
            speech: Vec::new(),
            cutoff: None,
        }
    }

    /// What its signer signs, after a tag that keeps it from passing for anything else.
    pub(crate) fn signed_bytes(&self) -> Vec<u8> {
        rmp_serde::to_vec(&("almanac config", self)).expect("configs always encode")
    }

    /// Whether `key` syncs the ledger: it's a member, of any role.
    pub fn is_member(&self, key: &[u8; 32]) -> bool {
        self.members.iter().any(|m| m.key == *key)
    }

    /// The role of the member `key`, if it's one.
    pub fn role_of(&self, key: &[u8; 32]) -> Option<MemberRole> {
        self.members.iter().find(|m| m.key == *key).map(|m| m.role)
    }

    /// Whether `key` is one of its leaders.
    pub fn leads(&self, key: &[u8; 32]) -> bool {
        self.role_of(key) == Some(MemberRole::Leader)
    }

    pub fn leaders(&self) -> impl Iterator<Item = &Member> {
        self.members.iter().filter(|m| m.role == MemberRole::Leader)
    }

    /// Whether `key` may make `next` from it: a leader anything, and an admin only add or take
    /// out members that are neither leaders nor admins.
    pub fn allows(&self, key: &[u8; 32], next: &Config) -> bool {
        match self.role_of(key) {
            Some(MemberRole::Leader) => true,
            Some(MemberRole::Admin) => {
                let plain = |m: &&Member| m.role == MemberRole::Member;
                let kept = |a: &Config, b: &Config| {
                    (a.members.iter())
                        .filter(|m| !plain(m) || b.is_member(&m.key))
                        .all(|m| b.members.contains(m))
                };
                let but_members = |c: &Config| Config {
                    members: Vec::new(),
                    version: 0,
                    parent: None,
                    signer: [0; 32],
                    made: 0,
                    cutoff: None,
                    ..c.clone()
                };
                but_members(self) == but_members(next)
                    && kept(self, next)
                    && (next.members.iter())
                        .filter(|m| !self.is_member(&m.key))
                        .all(|m| plain(&m))
            }
            _ => false,
        }
    }

    /// What it names by hash, which its members fetch: its modules' WASM, and its sources.
    pub fn modules(&self) -> Vec<ModuleHash> {
        let mut modules = vec![self.state];
        modules.extend(self.views.iter().chain(&self.reports).map(|m| m.module));
        modules.extend(self.schema);
        modules.extend(self.sources.iter().map(|s| s.text));
        modules.sort();
        modules.dedup();
        modules
    }

    /// Names `module` for `role`, in place of what was there, or takes what's there out.
    pub fn set_module(&mut self, role: &Role, module: Option<ModuleHash>) {
        let (modules, name) = match role {
            Role::Schema => {
                self.schema = module;
                return;
            }
            Role::View(name) => (&mut self.views, name),
            Role::Report(name) => (&mut self.reports, name),
        };
        let name = name.trim();
        match (modules.iter_mut().find(|m| m.name == name), module) {
            (Some(found), Some(module)) => found.module = module,
            (None, Some(module)) => modules.push(Module {
                name: name.to_string(),
                module,
            }),
            (_, None) => modules.retain(|m| m.name != name),
        }
    }

    /// The view called `name`.
    pub fn view(&self, name: &str) -> Option<&Module> {
        self.views.iter().find(|m| m.name == name)
    }

    /// The report called `name`.
    pub fn report(&self, name: &str) -> Option<&Module> {
        self.reports.iter().find(|m| m.name == name)
    }

    /// Whether it builds the state as `other` does: the same state module, over the entries the
    /// same rule lets in, which may tell members and their roles apart. It may differ in
    /// anything else, like the modules that only read the state.
    pub fn same_state(&self, other: &Config) -> bool {
        self.state == other.state && self.judges_alike(other)
    }

    /// Whether it judges versions as `other` does: by the same rule, which sees the same
    /// members, by the same names and roles.
    pub fn judges_alike(&self, other: &Config) -> bool {
        self.rule == other.rule && self.members == other.members
    }

    /// Why the config can't be a ledger's next one, if it can't.
    pub fn check(&self) -> Result<(), String> {
        for (what, modules) in [("view", &self.views), ("report", &self.reports)] {
            for (i, module) in modules.iter().enumerate() {
                if module.name.trim().is_empty() {
                    return Err(format!("a {what} has no name"));
                }
                if modules[..i].iter().any(|m| m.name == module.name) {
                    return Err(format!("there are two {what}s called {}", module.name));
                }
            }
        }
        for (i, source) in self.sources.iter().enumerate() {
            if source.file.trim().is_empty() {
                return Err("a source has no file name".into());
            }
            if self.sources[..i].iter().any(|s| s.file == source.file) {
                return Err(format!("there are two sources called {}", source.file));
            }
        }
        for (what, accounts) in [("inference", &self.inference), ("speech", &self.speech)] {
            for (i, account) in accounts.iter().enumerate() {
                if account.base_url.trim().is_empty() || account.model.trim().is_empty() {
                    return Err(format!("a model for {what} has no address or no model"));
                }
                let same = |a: &Account| a.id() == account.id() && a.model == account.model;
                if accounts[..i].iter().any(same) {
                    return Err(format!("{} is twice a model for {what}", account.model));
                }
            }
        }
        if self.leaders().next().is_none() {
            return Err("it has no leader".into());
        }
        for (i, member) in self.members.iter().enumerate() {
            if self.members[..i].iter().any(|m| m.key == member.key) {
                return Err(format!("{} is a member twice", to_hex(&member.key)));
            }
        }
        Rule::check(&self.rule).map_err(|e| format!("the rule doesn't compile: {e}"))
    }

    /// The name a member was given, if `key` is one.
    pub fn name_of(&self, key: &[u8; 32]) -> Option<&str> {
        self.members
            .iter()
            .find(|m| m.key == *key)
            .map(|m| m.name.as_str())
    }

    /// What changed from `before` to this, said briefly: `made Ana an admin`, `changed view main`.
    pub fn changes(&self, before: &Config) -> Vec<String> {
        let mut changes = Vec::new();
        if self.name != before.name {
            changes.push(format!("renamed it {}", self.name));
        }
        let called = |m: &Member| match m.name.as_str() {
            "" => to_hex(&m.key)[..10].to_string(),
            name => name.to_string(),
        };
        for member in &self.members {
            let role = member.role.as_str();
            let article = if role == "admin" { "an" } else { "a" };
            match before.members.iter().find(|m| m.key == member.key) {
                None => changes.push(format!("added {} as {article} {role}", called(member))),
                Some(was) => {
                    if was.name != member.name {
                        changes.push(format!("renamed {} {}", called(was), called(member)));
                    }
                    if was.role != member.role {
                        changes.push(format!("made {} {article} {role}", called(member)));
                    }
                }
            }
        }
        for gone in (before.members.iter()).filter(|m| !self.is_member(&m.key)) {
            changes.push(format!("took out {}", called(gone)));
        }
        let programs = |c: &Config| {
            let mut programs = vec![("the state module".to_string(), c.state)];
            programs.extend(c.schema.map(|s| ("the schema".to_string(), s)));
            programs.extend(c.views.iter().map(|v| (format!("view {}", v.name), v.module)));
            programs.extend(c.reports.iter().map(|r| (format!("report {}", r.name), r.module)));
            programs
        };
        let was = programs(before);
        for (program, module) in programs(self) {
            match was.iter().find(|(p, _)| *p == program) {
                None => changes.push(format!("added {program}")),
                Some((_, m)) if *m != module => changes.push(format!("changed {program}")),
                _ => {}
            }
        }
        let now = programs(self);
        for (program, _) in was.iter().filter(|(p, _)| now.iter().all(|(n, _)| n != p)) {
            changes.push(format!("removed {program}"));
        }
        if self.rule != before.rule {
            changes.push("changed the rule".into());
        }
        if self.inference != before.inference || self.speech != before.speech {
            changes.push("changed the models lent".into());
        }
        changes
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedConfig {
    pub config: Config,
    #[serde(with = "serde_bytes")]
    pub signature: [u8; 64],
}

impl SignedConfig {
    /// What the configs made from it name it by.
    pub fn hash(&self) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&self.config.signed_bytes());
        hasher.update(&self.signature);
        *hasher.finalize().as_bytes()
    }

    /// Whether it was made before `other`, made from the same config: the earlier stands.
    fn first(&self, other: &SignedConfig) -> bool {
        (self.config.made, self.hash()) < (other.config.made, other.hash())
    }
}

/// Every config a ledger had, the first first, each made from the one before it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lineage {
    pub configs: Vec<SignedConfig>,
}

impl Lineage {
    /// A ledger's lineage, of its first config.
    pub fn founded(first: SignedConfig) -> Lineage {
        Lineage {
            configs: vec![first],
        }
    }

    pub fn latest(&self) -> &SignedConfig {
        self.configs.last().expect("a lineage has a config")
    }

    /// The config in effect.
    pub fn config(&self) -> &Config {
        &self.latest().config
    }

    /// The lineage with `next`, made from its latest config, after it.
    pub fn then(&self, next: SignedConfig) -> Lineage {
        let mut configs = self.configs.clone();
        configs.push(next);
        Lineage { configs }
    }
}

/// Why a lineage isn't a ledger's.
#[derive(thiserror::Error, Debug, PartialEq)]
pub enum InvalidConfig {
    #[error("there's no config")]
    Empty,
    #[error("config {0} isn't of this ledger")]
    OtherLedger(u64),
    #[error("config {0} wasn't made from the one before it")]
    Unlinked(u64),
    #[error("config {0} isn't signed by who made it, or they may not make it")]
    NotAllowed(u64),
    #[error("config {0} follows other rules than this peer's")]
    OtherFormat(u64),
    #[error("config {0} can't be a ledger's: {1}")]
    Wrong(u64, String),
}

/// Checks that `lineage` is a ledger's: its first config is its founder's (whose key the ledger's
/// id is made from), and each after it is made from the one before, by someone who may (see
/// [`Config::allows`]). Returns the config in effect.
pub fn verify_lineage(lineage: &Lineage) -> Result<&Config, InvalidConfig> {
    let first = &lineage.configs.first().ok_or(InvalidConfig::Empty)?.config;
    let (ledger, seed) = (first.ledger, first.seed);
    if LedgerId::founded(&first.signer, &seed) != ledger {
        return Err(InvalidConfig::OtherLedger(first.version));
    }
    let mut before: Option<&SignedConfig> = None;
    for signed in &lineage.configs {
        let config = &signed.config;
        if config.ledger != ledger || config.seed != seed {
            return Err(InvalidConfig::OtherLedger(config.version));
        }
        let older = before.is_some_and(|b| b.config.format > config.format);
        if !(FIRST_FORMAT..=CONFIG_FORMAT).contains(&config.format) || older {
            return Err(InvalidConfig::OtherFormat(config.version));
        }
        let (parent, version, by) = match before {
            Some(before) => (Some(before.hash()), before.config.version + 1, &before.config),
            None => (None, 1, config),
        };
        if config.parent != parent || config.version != version {
            return Err(InvalidConfig::Unlinked(config.version));
        }
        let signed_bytes = config.signed_bytes();
        if !by.allows(&config.signer, config)
            || !signed_by(&config.signer, &signed_bytes, &signed.signature)
        {
            return Err(InvalidConfig::NotAllowed(config.version));
        }
        let cutoff_right = match (before, config.cutoff) {
            (None, cutoff) => cutoff.is_none(),
            _ if config.format < 6 => config.cutoff.is_none(),
            (Some(_), _) if by.judges_alike(config) => config.cutoff == by.cutoff,
            (Some(_), None) => false,
            (Some(_), Some(cutoff)) => by.cutoff.is_none_or(|was| was.before <= cutoff.before),
        };
        if !cutoff_right {
            return Err(InvalidConfig::Wrong(
                config.version,
                "it changes how versions are judged without saying from when".into(),
            ));
        }
        config
            .check()
            .map_err(|e| InvalidConfig::Wrong(config.version, e))?;
        before = Some(signed);
    }
    Ok(lineage.config())
}

/// Checks that `newer` is a lineage of the same ledger as `known` (which is checked already),
/// and whether it's the one to keep: it goes on from `known`, or where they part, its config was
/// made first.
pub fn supersedes(known: &Lineage, newer: &Lineage) -> Result<bool, InvalidConfig> {
    let config = verify_lineage(newer)?;
    if config.ledger != known.config().ledger {
        return Err(InvalidConfig::OtherLedger(config.version));
    }
    let same = (known.configs.iter().zip(&newer.configs))
        .take_while(|(a, b)| a == b)
        .count();
    Ok(match (known.configs.get(same), newer.configs.get(same)) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some(ours), Some(theirs)) => theirs.first(ours),
    })
}

/// Milliseconds since the unix epoch.
pub fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// A config's rule, compiled. It's evaluated for every version of every entry, oldest first,
/// with:
///
/// - `entry`: the version, as `kind`, `values` (a map), `void`, `when` (when the event
///   happened) and `published` (seconds)
/// - `previous`: the version in effect before it, the same way, or `null` for a new entry
/// - `author`: who made it, as `key` (hex), `name` (the member's, or empty), `member`, `leader`
///   and `role` (`leader`, `admin` or `member`; null if it isn't one)
/// - `creator`: the key (hex) of who made the first version in effect
///
/// Versions it allows go into effect; the others are skipped. A rule that doesn't compile, or
/// doesn't give a bool, allows nothing.
pub struct Rule {
    program: Result<cel::Program, String>,
    /// it's `true`, which needs no evaluating
    always: bool,
}

impl Rule {
    pub fn compile(source: &str) -> Rule {
        Rule {
            program: cel::Program::compile(source).map_err(|e| e.to_string()),
            always: source.trim() == "true",
        }
    }

    /// Why `source` doesn't compile, if it doesn't.
    pub fn check(source: &str) -> Result<(), String> {
        Rule::compile(source).program.map(|_| ())
    }

    /// Whether `version` may go into effect after `previous`, which `creator` made, under
    /// `config`.
    pub fn allows(
        &self,
        config: &Config,
        version: &Entry,
        previous: Option<&Entry>,
        creator: Option<&[u8; 32]>,
    ) -> Result<(), String> {
        let program = self
            .program
            .as_ref()
            .map_err(|e| format!("the ledger's rule doesn't compile: {e}"))?;
        let key = version
            .signature
            .as_ref()
            .map(|s| s.key)
            .ok_or("it isn't signed")?;
        if self.always {
            return Ok(());
        }
        let author = serde_json::json!({
            "key": to_hex(&key),
            "name": config.name_of(&key).unwrap_or(""),
            "member": config.is_member(&key),
            "leader": config.leads(&key),
            "role": config.role_of(&key).map(|r| r.as_str()),
        });
        let creator = creator.or(previous.is_none().then_some(&key));
        let mut context = cel::Context::default();
        let bindings = [
            ("entry", version_json(version)),
            (
                "previous",
                previous.map_or(serde_json::Value::Null, version_json),
            ),
            ("author", author),
            ("creator", serde_json::json!(creator.map(|k| to_hex(k)))),
        ];
        for (name, value) in bindings {
            context
                .add_variable(name, value)
                .map_err(|e| format!("binding {name}: {e}"))?;
        }
        match program.execute(&context) {
            Ok(cel::Value::Bool(true)) => Ok(()),
            Ok(cel::Value::Bool(false)) => Err("the ledger's rule doesn't allow it".into()),
            Ok(other) => Err(format!(
                "the ledger's rule gives {other:?}, not true or false"
            )),
            Err(err) => Err(format!("the ledger's rule failed: {err}")),
        }
    }
}

fn version_json(version: &Entry) -> serde_json::Value {
    let values: serde_json::Map<String, serde_json::Value> = version
        .values
        .iter()
        .map(|(k, v)| (k.clone(), rmp_json::rmp_value_to_json_value(v)))
        .collect();
    serde_json::json!({
        "kind": version.kind,
        "values": values,
        "void": version.void,
        "when": version.when(),
        "published": version.version.secs(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Author;

    fn founded(leader: &Author) -> Lineage {
        let first = Config::first(member(leader, "Al", MemberRole::Leader), "L", ModuleHash([0; 32]));
        Lineage::founded(leader.sign_config(first))
    }

    /// The lineage with the next config, changed by `f`, made by `by` at `made`.
    fn next_at(lineage: &Lineage, by: &Author, made: u64, f: impl FnOnce(&mut Config)) -> Lineage {
        let mut config = lineage.config().clone();
        config.version += 1;
        config.parent = Some(lineage.latest().hash());
        config.signer = by.public();
        config.made = made;
        f(&mut config);
        if !lineage.config().judges_alike(&config) {
            config.cutoff = Some(Cutoff {
                before: EntryId::first_of(made / 1000),
                fingerprint: [0; 16],
            });
        }
        lineage.then(by.sign_config(config))
    }

    fn next(lineage: &Lineage, by: &Author, f: impl FnOnce(&mut Config)) -> Lineage {
        let made = lineage.config().made + 1;
        next_at(lineage, by, made, f)
    }

    fn member(author: &Author, name: &str, role: MemberRole) -> Member {
        Member {
            key: author.public(),
            name: name.into(),
            role,
        }
    }

    #[test]
    fn leaders_change_anything_and_admins_only_members() {
        let [a, b, cy, d] = [1, 2, 3, 4].map(|n| Author::from_secret([n; 32]));
        let first = founded(&a);
        assert!(verify_lineage(&first).is_ok());
        let joined = next(&first, &a, |c| c.members.push(member(&b, "Bea", MemberRole::Member)));
        assert_eq!(supersedes(&first, &joined), Ok(true));
        assert_eq!(supersedes(&joined, &first), Ok(false));

        // a member changes nothing, nor makes itself more
        let grabbed = next(&joined, &b, |c| c.members[1].role = MemberRole::Leader);
        assert_eq!(verify_lineage(&grabbed), Err(InvalidConfig::NotAllowed(3)));
        // nor can a config be another's than its signer's
        let mut forged = next(&joined, &a, |c| c.rule = "false".into());
        forged.configs[2].config.signer = b.public();
        assert_eq!(verify_lineage(&forged), Err(InvalidConfig::NotAllowed(3)));
        // nor be made from another than the one before
        let mut unlinked = next(&joined, &a, |_| {});
        unlinked.configs.remove(1);
        assert_eq!(verify_lineage(&unlinked), Err(InvalidConfig::Unlinked(3)));

        // a makes b an admin, who adds and takes out members, and nothing else
        let admin = next(&joined, &a, |c| c.members[1].role = MemberRole::Admin);
        let added = next(&admin, &b, |c| c.members.push(member(&cy, "Cy", MemberRole::Member)));
        assert!(verify_lineage(&added).is_ok());
        let out = next(&added, &b, |c| c.members.pop().map(|_| ()).unwrap());
        assert!(verify_lineage(&out).is_ok());
        let ruled = next(&admin, &b, |c| c.rule = "false".into());
        assert_eq!(verify_lineage(&ruled), Err(InvalidConfig::NotAllowed(4)));
        let made_admin = next(&admin, &b, |c| c.members.push(member(&d, "Di", MemberRole::Admin)));
        assert_eq!(verify_lineage(&made_admin), Err(InvalidConfig::NotAllowed(4)));
        let took_out_a = next(&admin, &b, |c| {
            c.members.remove(0);
        });
        assert_eq!(verify_lineage(&took_out_a), Err(InvalidConfig::NotAllowed(4)));

        // a makes c a leader too, which changes anything
        let two = next(&joined, &a, |c| c.members.push(member(&cy, "Cy", MemberRole::Leader)));
        let by_cy = next(&two, &cy, |c| c.rule = "false".into());
        assert!(verify_lineage(&by_cy).is_ok());
        // but a ledger keeps a leader
        let none = next(&joined, &a, |c| c.members[0].role = MemberRole::Member);
        assert!(matches!(verify_lineage(&none), Err(InvalidConfig::Wrong(3, _))));

        // nor can anyone make up a ledger with the same id
        let mut first = first.config().clone();
        first.signer = b.public();
        first.members[0].key = b.public();
        let made_up = Lineage::founded(b.sign_config(first));
        assert_eq!(verify_lineage(&made_up), Err(InvalidConfig::OtherLedger(1)));
    }

    #[test]
    fn of_two_changes_of_one_config_the_first_made_stands() {
        let (a, b) = (Author::from_secret([1; 32]), Author::from_secret([2; 32]));
        let two = next(&founded(&a), &a, |c| c.members.push(member(&b, "Bea", MemberRole::Leader)));
        let made = two.config().made;
        let by_a = next_at(&two, &a, made + 10, |c| c.rule = "false".into());
        let by_b = next_at(&two, &b, made + 5, |c| c.name = "M".into());
        assert_eq!(supersedes(&by_a, &by_b), Ok(true));
        assert_eq!(supersedes(&by_b, &by_a), Ok(false));
        // however much the other went on after
        let after_a = next(&by_a, &a, |c| c.name = "N".into());
        assert_eq!(supersedes(&by_b, &after_a), Ok(false));
        assert_eq!(supersedes(&after_a, &by_b), Ok(true));
        // and what was made from the one that stands goes on from it
        let after_b = next(&by_b, &a, |c| c.rule = "false".into());
        assert_eq!(supersedes(&by_b, &after_b), Ok(true));
        assert_eq!(supersedes(&after_a, &after_b), Ok(true));
    }

    #[test]
    fn configs_keep_sources_and_models() {
        let a = Author::from_secret([1; 32]);
        let account = Account {
            preset: "ppq".into(),
            base_url: "https://api.ppq.ai/v1".into(),
            wire: almanac_common::ai::Wire::OpenAi,
            api_key: "secret".into(),
            model: "claude".into(),
        };
        let source = Source {
            file: "state.rs".into(),
            language: "rust".into(),
            text: ModuleHash::of(b"state_app!(apply);"),
        };
        let lineage = next(&founded(&a), &a, |c| {
            c.inference.push(account);
            c.sources.push(source.clone());
        });
        // stored and sent as it's encoded, and read back the same
        let sent: Lineage = rmp_serde::from_slice(&rmp_serde::to_vec(&lineage).unwrap()).unwrap();
        assert_eq!(sent, lineage);
        let config = verify_lineage(&sent).unwrap();
        assert!(config.modules().contains(&source.text));

        let mut twice = config.clone();
        twice.sources.push(source);
        assert!(twice.check().unwrap_err().contains("two sources"));
    }

    #[test]
    fn rules_see_the_version_its_author_and_what_it_replaces() {
        let (a, b) = (Author::from_secret([1; 32]), Author::from_secret([2; 32]));
        let mut config = founded(&a).config().clone();
        config.members.push(member(&b, "Bea", MemberRole::Member));
        let version = |by: &Author, kind: &str| {
            let id = EntryId::new(1000, 0, 1);
            let mut entry = Entry {
                id,
                version: id,
                author: Default::default(),
                kind: kind.into(),
                values: vec![("n".into(), rmpv::Value::from(3))],
                void: false,
                signature: None,
                until: None,
            };
            by.sign(&mut entry, &config.ledger);
            entry
        };
        let (sale, b_sale) = (version(&a, "sale"), version(&b, "sale"));

        let rule = Rule::compile("entry.kind == 'sale' && entry.values.n > 2");
        assert!(rule.allows(&config, &sale, None, None).is_ok());
        assert!(rule.allows(&config, &version(&a, "x"), None, None).is_err());

        // only the creator, or the leader, edits
        let rule = Rule::compile("previous == null || creator == author.key || author.leader");
        let creator = b.public();
        assert!(
            rule.allows(&config, &sale, Some(&b_sale), Some(&creator))
                .is_ok()
        );
        let creator = a.public();
        assert!(
            rule.allows(&config, &b_sale, Some(&sale), Some(&creator))
                .is_err()
        );

        let rule = Rule::compile("author.name == 'Bea' && author.member && !author.leader");
        assert!(rule.allows(&config, &b_sale, None, None).is_ok());
        let rule = Rule::compile("author.name == 'Al' && author.leader");
        assert!(rule.allows(&config, &sale, None, None).is_ok());

        assert!(Rule::check("entry.kind ==").is_err());
        assert!(
            Rule::compile("entry.kind ==")
                .allows(&config, &sale, None, None)
                .is_err()
        );
        assert!(
            Rule::compile("1")
                .allows(&config, &sale, None, None)
                .is_err()
        );
    }
}
