//! What a ledger's members agree on besides its log: its [`Config`], set by its leader.
//!
//! The leader picks the state module everybody runs (which builds the ledger's state from its
//! entries) and the modules that show the state and ask for entries (views, reports and its
//! schema), who the members are (only they sync the ledger) and what they're called, and the rule
//! that says who may write what. Every peer enforces the rule on every version, so they all reach
//! the same state from the same log. It also names the sources the modules were written in, for
//! the members to read, and the providers of models it lends the members' apps.
//!
//! A ledger keeps only its latest config, signed by its leader, and what proves who that is: its
//! [`Lineage`]. The founder leads first (the ledger's id is made from its key), and leadership
//! only changes hands when the leader offers it to a member ([`Config::offered_to`]), who takes it
//! by signing that offer: a [`Handover`]. Each leadership is a term, and a config names the term
//! it's of, so its signer can be checked against the handovers alone, however many configs came
//! before it. Modules and sources are named by their hashes, and fetched apart from it.

use crate::author::signed_by;
use crate::ids::{LedgerId, ModuleHash};
use almanac_common::ai::Account;
use almanac_common::entry::{Entry, to_hex};
use almanac_common::rmp_json;
use serde::{Deserialize, Serialize};

/// The rule of a new ledger: anyone who has it may write.
pub const DEFAULT_RULE: &str = "true";

/// The [`Config::format`] configs are made in: a ledger keeps its latest config and the handovers
/// of its leadership, not every config it had.
pub const CONFIG_FORMAT: u32 = 3;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    #[serde(with = "serde_bytes")]
    pub key: [u8; 32],
    pub name: String,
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
    /// the leadership it's of: 0 for the founder's, one more with every handover
    pub term: u64,
    /// from 1, one more with every change, whoever leads
    pub version: u64,
    pub name: String,
    /// who leads it, and signs it: the founder, or who took it over last
    #[serde(with = "serde_bytes")]
    pub leader: [u8; 32],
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
    /// who syncs the ledger, the leader among them, by the names the leader gave them
    pub members: Vec<Member>,
    /// a CEL expression: whether a version may be in effect (see [`Rule`])
    pub rule: String,
    /// the member the leader offers to lead, which it does once it takes over (see
    /// [`take_over`])
    #[serde(with = "serde_bytes")]
    pub offered_to: Option<[u8; 32]>,
    /// the sources of its modules, as they were written, one file each
    pub sources: Vec<Source>,
    /// the models the members' apps ask (to put what's said into a view, say), each of an
    /// account with its provider: the first, unless a member picks another. Their keys go to
    /// every member, who may keep them: a key a member shouldn't have anymore is to be revoked
    /// with its provider.
    pub inference: Vec<Account>,
    /// the models the apps turn speech into text with, the same way: they use the first
    pub speech: Vec<Account>,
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
            term: 0,
            version: 1,
            name: name.trim().to_string(),
            leader: founder.key,
            state,
            views: Vec::new(),
            reports: Vec::new(),
            schema: None,
            members: vec![founder],
            rule: DEFAULT_RULE.into(),
            offered_to: None,
            sources: Vec::new(),
            inference: Vec::new(),
            speech: Vec::new(),
        }
    }

    /// What the leader signs, after a tag that keeps it from passing for anything else.
    pub(crate) fn signed_bytes(&self) -> Vec<u8> {
        rmp_serde::to_vec(&("almanac config", self)).expect("configs always encode")
    }

    /// Whether `key` syncs the ledger: it's the leader or a member.
    pub fn is_member(&self, key: &[u8; 32]) -> bool {
        self.leader == *key || self.members.iter().any(|m| m.key == *key)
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
    /// same rule lets in, which may tell members and the leader apart. It may differ in
    /// anything else, like the modules that only read the state.
    pub fn same_state(&self, other: &Config) -> bool {
        self.state == other.state
            && self.rule == other.rule
            && self.leader == other.leader
            && self.members == other.members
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
                let same = |a: &&Account| a.id == account.id && a.model == account.model;
                if accounts[..i].iter().any(|a| same(&a)) {
                    return Err(format!("{} is twice a model for {what}", account.model));
                }
            }
        }
        if let Some(key) = self.offered_to
            && (key == self.leader || self.name_of(&key).is_none())
        {
            return Err("only another member can be offered to lead".into());
        }
        Rule::check(&self.rule).map_err(|e| format!("the rule doesn't compile: {e}"))
    }

    /// The name the leader gave a member (or itself), if `key` is one.
    pub fn name_of(&self, key: &[u8; 32]) -> Option<&str> {
        self.members
            .iter()
            .find(|m| m.key == *key)
            .map(|m| m.name.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedConfig {
    pub config: Config,
    #[serde(with = "serde_bytes")]
    pub signature: [u8; 64],
}

/// A member taking the leadership a config offers it ([`Config::offered_to`]): the term after
/// that config's is the member's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handover {
    /// the config that offers it, signed by the leader that offers it
    pub offer: SignedConfig,
    /// the member's signature of the offer (see [`Handover::signed_bytes`])
    #[serde(with = "serde_bytes")]
    pub taken: [u8; 64],
}

impl Handover {
    /// What the member signs to take an offer, after a tag that keeps it from passing for
    /// anything else.
    pub(crate) fn signed_bytes(offer: &SignedConfig) -> Vec<u8> {
        rmp_serde::to_vec(&("almanac handover", offer)).expect("configs always encode")
    }
}

/// A ledger's latest config, and what proves it's its leader's: the handovers of its leadership,
/// from the founder's on, one per term.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lineage {
    pub handovers: Vec<Handover>,
    pub config: SignedConfig,
}

/// Why a lineage isn't a ledger's, or doesn't go on from the one known.
#[derive(thiserror::Error, Debug, PartialEq)]
pub enum InvalidConfig {
    #[error("config {0} isn't of this ledger")]
    OtherLedger(u64),
    #[error("config {0} is of another term than its handovers say")]
    OutOfOrder(u64),
    #[error("config {0} isn't signed by the leader")]
    NotTheLeader(u64),
    #[error("config {0} hands the ledger over to a member that didn't take it")]
    NotTaken(u64),
    #[error("config {0} follows other rules than this peer's")]
    OtherFormat(u64),
    #[error("config {0} differs from the one known here")]
    Forked(u64),
    #[error("config {0} was handed over by an offer the leader took back")]
    TakenBack(u64),
}

/// Checks that `lineage` is a ledger's: its first config is its founder's (whose key the ledger's
/// id is made from), each handover's offer is signed by the leader of its term and taken by the
/// member it offers it to, who leads the next term, and the config is signed by the leader of
/// the last term. Returns the config.
pub fn verify_lineage(lineage: &Lineage) -> Result<&Config, InvalidConfig> {
    let first = &lineage
        .handovers
        .first()
        .map_or(&lineage.config, |h| &h.offer)
        .config;
    let (ledger, seed) = (first.ledger, first.seed);
    if LedgerId::founded(&first.leader, &seed) != ledger {
        return Err(InvalidConfig::OtherLedger(first.version));
    }
    let mut leader = first.leader;
    let mut version = 0;
    let signed = |signed: &SignedConfig, term: usize, leader: &[u8; 32], after: u64| {
        let config = &signed.config;
        if config.ledger != ledger || config.seed != seed {
            return Err(InvalidConfig::OtherLedger(config.version));
        }
        if config.format != CONFIG_FORMAT {
            return Err(InvalidConfig::OtherFormat(config.version));
        }
        if config.term != term as u64 || config.version <= after {
            return Err(InvalidConfig::OutOfOrder(config.version));
        }
        if config.leader != *leader || !signed_by(leader, &config.signed_bytes(), &signed.signature)
        {
            return Err(InvalidConfig::NotTheLeader(config.version));
        }
        Ok(())
    };
    for (term, handover) in lineage.handovers.iter().enumerate() {
        signed(&handover.offer, term, &leader, version)?;
        let offer = &handover.offer.config;
        let to = offer
            .offered_to
            .ok_or(InvalidConfig::NotTaken(offer.version))?;
        let bytes = Handover::signed_bytes(&handover.offer);
        if !signed_by(&to, &bytes, &handover.taken) {
            return Err(InvalidConfig::NotTaken(offer.version));
        }
        (leader, version) = (to, offer.version);
    }
    signed(&lineage.config, lineage.handovers.len(), &leader, version)?;
    Ok(&lineage.config.config)
}

/// The config a member that's offered to lead takes over with: the next term's, which it leads.
/// `None` if `config` doesn't offer it to `key`.
pub fn take_over(config: &Config, key: &[u8; 32]) -> Option<Config> {
    if config.offered_to != Some(*key) {
        return None;
    }
    Some(Config {
        term: config.term + 1,
        version: config.version + 1,
        leader: *key,
        offered_to: None,
        ..config.clone()
    })
}

/// Checks that `newer` is a lineage of the same ledger as `known` (which is checked already)
/// that agrees with it: the same handovers as far as both go, and not one the leader of
/// `known`'s term took back. Returns whether it's newer: a later term, or a later version of
/// the same one.
pub fn supersedes(known: &Lineage, newer: &Lineage) -> Result<bool, InvalidConfig> {
    let config = verify_lineage(newer)?;
    let ours = &known.config.config;
    if config.ledger != ours.ledger {
        return Err(InvalidConfig::OtherLedger(config.version));
    }
    for (a, b) in known.handovers.iter().zip(&newer.handovers) {
        if a != b {
            return Err(InvalidConfig::Forked(b.offer.config.version));
        }
    }
    let (terms, newer_terms) = (known.handovers.len(), newer.handovers.len());
    if newer_terms < terms {
        return Ok(false);
    }
    if newer_terms > terms {
        // the leader here may have changed its config since it offered it: the offer stands
        // if it's still made
        let offer = &newer.handovers[terms].offer.config;
        if ours.version > offer.version && ours.offered_to != offer.offered_to {
            return Err(InvalidConfig::TakenBack(offer.version));
        }
        return Ok(true);
    }
    if config.version == ours.version && newer.config != known.config {
        return Err(InvalidConfig::Forked(config.version));
    }
    Ok(config.version > ours.version)
}

/// A config's rule, compiled. It's evaluated for every version of every entry, oldest first,
/// with:
///
/// - `entry`: the version, as `kind`, `values` (a map), `void`, `when` (when the event
///   happened) and `published` (seconds)
/// - `previous`: the version in effect before it, the same way, or `null` for a new entry
/// - `author`: who made it, as `key` (hex), `name` (the member's, or empty), `member` and
///   `leader`
/// - `creator`: the key (hex) of who made the first version in effect
///
/// Versions it allows go into effect; the others are skipped. A rule that doesn't compile, or
/// doesn't give a bool, allows nothing.
pub struct Rule {
    program: Result<cel::Program, String>,
}

impl Rule {
    pub fn compile(source: &str) -> Rule {
        Rule {
            program: cel::Program::compile(source).map_err(|e| e.to_string()),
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
        let author = serde_json::json!({
            "key": to_hex(&key),
            "name": config.name_of(&key).unwrap_or(""),
            "member": config.is_member(&key),
            "leader": config.leader == key,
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
    use almanac_common::entry::EntryId;

    fn founded(leader: &Author) -> Lineage {
        let founder = Member {
            key: leader.public(),
            name: "Al".into(),
        };
        let first = Config::first(founder, "L", ModuleHash([0; 32]));
        Lineage {
            handovers: Vec::new(),
            config: leader.sign_config(first),
        }
    }

    /// The lineage with the next version of its config, changed by `f`, signed by `by`.
    fn next(lineage: &Lineage, by: &Author, f: impl FnOnce(&mut Config)) -> Lineage {
        let mut config = lineage.config.config.clone();
        config.version += 1;
        f(&mut config);
        Lineage {
            handovers: lineage.handovers.clone(),
            config: by.sign_config(config),
        }
    }

    /// The lineage `by` leads, taking what it offers it.
    fn taken(lineage: &Lineage, by: &Author) -> Lineage {
        let config = take_over(&lineage.config.config, &by.public()).unwrap();
        let mut handovers = lineage.handovers.clone();
        handovers.push(by.take(lineage.config.clone()));
        Lineage {
            handovers,
            config: by.sign_config(config),
        }
    }

    fn member(author: &Author, name: &str) -> Member {
        Member {
            key: author.public(),
            name: name.into(),
        }
    }

    #[test]
    fn only_the_leader_signs_the_config() {
        let (a, b) = (Author::from_secret([1; 32]), Author::from_secret([2; 32]));
        let first = founded(&a);
        assert!(verify_lineage(&first).is_ok());
        let joined = next(&first, &a, |c| c.members.push(member(&b, "Bea")));
        assert_eq!(supersedes(&first, &joined), Ok(true));
        assert_eq!(supersedes(&joined, &first), Ok(false));

        // b can't make itself the leader, nor can a make b the leader without b taking it: in
        // the founder's term, the leader is who the ledger's id is made from
        let forged = next(&joined, &b, |c| c.leader = b.public());
        assert_eq!(verify_lineage(&forged), Err(InvalidConfig::OtherLedger(3)));
        let given = next(&joined, &a, |c| c.leader = b.public());
        assert_eq!(verify_lineage(&given), Err(InvalidConfig::OtherLedger(3)));
        let signed_by_b = next(&joined, &b, |_| {});
        assert_eq!(
            verify_lineage(&signed_by_b),
            Err(InvalidConfig::NotTheLeader(3))
        );
        // nor can b take what isn't offered to it
        assert!(take_over(&joined.config.config, &b.public()).is_none());
        let mut grabbed = next(&joined, &b, |c| {
            c.term = 1;
            c.leader = b.public();
        });
        grabbed.handovers.push(b.take(joined.config.clone()));
        assert_eq!(verify_lineage(&grabbed), Err(InvalidConfig::NotTaken(2)));

        // a offers it to b, who takes it, and signs from then on
        let offered = next(&joined, &a, |c| c.offered_to = Some(b.public()));
        let led = taken(&offered, &b);
        assert_eq!(verify_lineage(&led).unwrap().leader, b.public());
        assert_eq!(led.config.config.term, 1);
        assert_eq!(supersedes(&offered, &led), Ok(true));
        assert_eq!(supersedes(&joined, &led), Ok(true));
        assert_eq!(supersedes(&led, &offered), Ok(false));
        // a doesn't lead anymore
        let after = next(&led, &a, |c| c.rule = "false".into());
        assert_eq!(verify_lineage(&after), Err(InvalidConfig::NotTheLeader(5)));
        let ruled = next(&led, &b, |c| c.rule = "false".into());
        assert_eq!(supersedes(&led, &ruled), Ok(true));

        // nor can anyone make up a ledger with the same id
        let mut first = first.config.config.clone();
        first.leader = b.public();
        let made_up = Lineage {
            handovers: Vec::new(),
            config: b.sign_config(first),
        };
        assert_eq!(verify_lineage(&made_up), Err(InvalidConfig::OtherLedger(1)));
        // nor sign another config of a version known here
        let fork = next(&led, &b, |c| c.rule = "true || false".into());
        assert_eq!(supersedes(&ruled, &fork), Err(InvalidConfig::Forked(5)));
    }

    #[test]
    fn an_offer_taken_back_is_not_taken() {
        let (a, b) = (Author::from_secret([1; 32]), Author::from_secret([2; 32]));
        let joined = next(&founded(&a), &a, |c| c.members.push(member(&b, "Bea")));
        let offered = next(&joined, &a, |c| c.offered_to = Some(b.public()));
        let led = taken(&offered, &b);
        // a changes something else: the offer stands
        let renamed = next(&offered, &a, |c| c.name = "M".into());
        assert_eq!(supersedes(&renamed, &led), Ok(true));
        // a takes it back: b took it too late for a peer that knows
        let back = next(&offered, &a, |c| c.offered_to = None);
        assert_eq!(supersedes(&back, &led), Err(InvalidConfig::TakenBack(3)));
    }

    #[test]
    fn configs_keep_sources_and_models() {
        let a = Author::from_secret([1; 32]);
        let account = Account {
            id: "k1".into(),
            name: "team".into(),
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
        let mut config = founded(&a).config.config;
        config.members.push(Member {
            key: b.public(),
            name: "Bea".into(),
        });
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
