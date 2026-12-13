//! What a ledger's members agree on besides its log: its [`Config`], set by its leader.
//!
//! Each version of the config is signed by the leader of the one before it (the first, by the
//! founder, whose key the ledger's id is made from), so a chain of them proves itself: anyone
//! holding it can check that the config is the leader's, and follow it. The leader picks the state
//! module everybody runs (which builds the ledger's state from its entries) and the modules that
//! show the state and ask for entries (views, reports and its schema), who the members are (only they sync
//! the ledger) and what they're called, and the rule that says who may write what. Every peer
//! enforces the rule on every version, so they all reach the same state from the same log. It
//! also has the Rust the modules were written in, for the members to read, and the models the
//! apps take dictation with.
//!
//! Nobody is made to lead: the leader offers it to a member ([`Config::offered_to`]), who leads
//! once it takes it, by signing the next version itself. Until then the leader may take the offer
//! back. (Configs from before this, [`Config::format`] 0, could hand it over directly.)

use crate::author::signed_by;
use crate::ids::{LedgerId, ModuleHash};
use rigatonn_common::ai::Account;
use rigatonn_common::entry::{Entry, to_hex};
use rigatonn_common::rmp_json;
use serde::{Deserialize, Serialize, Serializer, ser::SerializeStruct};

/// The rule of a new ledger: anyone who has it may write.
pub const DEFAULT_RULE: &str = "true";

/// The [`Config::format`] configs are made in: leadership is only taken, never given.
pub const CONFIG_FORMAT: u32 = 1;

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
    pub text: String,
}

/// The models the apps take dictation with, which the leader lends the members: their keys go
/// to every member.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dictation {
    /// what puts what's said into a view, with the account's `model`
    pub chat: Account,
    /// what turns what's said into text, with the account's `model`; without one, dictation is
    /// only typed
    pub speech: Option<Account>,
}

/// Which of a config's modules besides its state module: a view or a report, by name, or its
/// schema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Role {
    View(String),
    Report(String),
    Schema,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Config {
    pub ledger: LedgerId,
    /// what the ledger's id is made from, with its founder's key
    #[serde(with = "serde_bytes")]
    pub seed: [u8; 16],
    /// from 1, one more with every change
    pub version: u64,
    pub name: String,
    /// who signs the next version
    #[serde(with = "serde_bytes")]
    pub leader: [u8; 32],
    /// the build of the state module everybody runs over the entries, which builds the ledger's
    /// state from them: its WASM is fetched from any member that has it
    pub state: ModuleHash,
    /// [hypereffect](https://andunieee.github.io/hypereffect/) views of the state, which the apps
    /// show and which may ask for entries (see [`crate::ViewSession`])
    pub views: Vec<Module>,
    /// read-only reports of the state and the entries, which answer HTTP requests (see
    /// [`crate::ReportHost`])
    pub reports: Vec<Module>,
    /// what describes the entries the state module takes and suggests values for them, for apps
    /// that edit entries themselves (see [`rigatonn_common::schema`])
    pub schema: Option<ModuleHash>,
    /// who syncs the ledger, the leader among them, by the names the leader gave them
    pub members: Vec<Member>,
    /// a CEL expression: whether a version may be in effect (see [`Rule`])
    pub rule: String,
    /// The rules it follows, which never go back: from 1, the leader can't make another member
    /// the leader, only offer it to one. Left out when 0, as configs from before it were.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub format: u32,
    /// the member the leader offers to lead, which it does once it takes over (see
    /// [`take_over`])
    #[serde(default, with = "serde_bytes")]
    pub offered_to: Option<[u8; 32]>,
    /// the sources of its modules, as they were written, one file each
    #[serde(default)]
    pub sources: Vec<Source>,
    /// the models the apps take dictation with, if they do. The keys stay in the configs before
    /// one that drops them: a key a member shouldn't have anymore is to be revoked with its
    /// provider.
    #[serde(default)]
    pub dictation: Option<Dictation>,
}

impl Serialize for Config {
    /// Configs are signed as they're encoded, and packed MessagePack has a struct's fields by
    /// position, so the fields added later are only left out from the end (one left out in the
    /// middle would put the next in its place): each is there when it or any after it isn't
    /// empty. A config with none of them is encoded as it was before they were.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let later = if self.dictation.is_some() {
            4
        } else if !self.sources.is_empty() {
            3
        } else if self.offered_to.is_some() {
            2
        } else if self.format != 0 {
            1
        } else {
            0
        };
        let mut s = serializer.serialize_struct("Config", 11 + later)?;
        s.serialize_field("ledger", &self.ledger)?;
        s.serialize_field("seed", serde_bytes::Bytes::new(&self.seed))?;
        s.serialize_field("version", &self.version)?;
        s.serialize_field("name", &self.name)?;
        s.serialize_field("leader", serde_bytes::Bytes::new(&self.leader))?;
        s.serialize_field("state", &self.state)?;
        s.serialize_field("views", &self.views)?;
        s.serialize_field("reports", &self.reports)?;
        s.serialize_field("schema", &self.schema)?;
        s.serialize_field("members", &self.members)?;
        s.serialize_field("rule", &self.rule)?;
        match later {
            0 => s.skip_field("format")?,
            _ => s.serialize_field("format", &self.format)?,
        }
        match later {
            0 | 1 => s.skip_field("offered_to")?,
            _ => s.serialize_field(
                "offered_to",
                &self.offered_to.as_ref().map(|k| serde_bytes::Bytes::new(k)),
            )?,
        }
        match later {
            0..=2 => s.skip_field("sources")?,
            _ => s.serialize_field("sources", &self.sources)?,
        }
        match later {
            4 => s.serialize_field("dictation", &self.dictation)?,
            _ => s.skip_field("dictation")?,
        }
        s.end()
    }
}

impl Config {
    /// The first config of a new ledger, which `founder` leads, its only member.
    pub fn first(founder: Member, name: &str, state: ModuleHash) -> Config {
        let mut seed = [0; 16];
        getrandom::fill(&mut seed).expect("no randomness available");
        Config {
            ledger: LedgerId::founded(&founder.key, &seed),
            seed,
            version: 1,
            name: name.trim().to_string(),
            leader: founder.key,
            state,
            views: Vec::new(),
            reports: Vec::new(),
            schema: None,
            members: vec![founder],
            rule: DEFAULT_RULE.into(),
            format: CONFIG_FORMAT,
            offered_to: None,
            sources: Vec::new(),
            dictation: None,
        }
    }

    /// What the leader signs, after a tag that keeps it from passing for anything else.
    pub(crate) fn signed_bytes(&self) -> Vec<u8> {
        rmp_serde::to_vec(&("rigatonn config", self)).expect("configs always encode")
    }

    /// Whether `key` syncs the ledger: it's the leader or a member.
    pub fn is_member(&self, key: &[u8; 32]) -> bool {
        self.leader == *key || self.members.iter().any(|m| m.key == *key)
    }

    /// The modules it names, which its members need the WASM of.
    pub fn modules(&self) -> Vec<ModuleHash> {
        let mut modules = vec![self.state];
        modules.extend(self.views.iter().chain(&self.reports).map(|m| m.module));
        modules.extend(self.schema);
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
        if let Some(dictation) = &self.dictation {
            for account in std::iter::once(&dictation.chat).chain(&dictation.speech) {
                if account.base_url.trim().is_empty() || account.model.trim().is_empty() {
                    return Err("a dictation model has no address or no model".into());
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

/// Why a chain of configs isn't a ledger's.
#[derive(thiserror::Error, Debug, PartialEq)]
pub enum InvalidConfig {
    #[error("there's no config")]
    Empty,
    #[error("config {0} isn't of this ledger")]
    OtherLedger(u64),
    #[error("config {0} doesn't follow the one before it")]
    OutOfOrder(u64),
    #[error("config {0} isn't signed by the leader")]
    NotTheLeader(u64),
    #[error("config {0} makes a member the leader, which it didn't take")]
    NotTaken(u64),
    #[error("config {0} goes back to older rules")]
    OlderFormat(u64),
    #[error("config {0} differs from the one known here")]
    Forked(u64),
}

/// Checks that `chain` is a ledger's configs, from the first one on, each signed by the leader
/// of the one before it, or by the member it offered to lead, taking over. Returns the newest.
pub fn verify_chain(chain: &[SignedConfig]) -> Result<&Config, InvalidConfig> {
    let first = &chain.first().ok_or(InvalidConfig::Empty)?.config;
    let ledger = first.ledger;
    if LedgerId::founded(&first.leader, &first.seed) != ledger {
        return Err(InvalidConfig::OtherLedger(first.version));
    }
    if !signed_by(&first.leader, &first.signed_bytes(), &chain[0].signature) {
        return Err(InvalidConfig::NotTheLeader(1));
    }
    for (i, signed) in chain.iter().enumerate() {
        let config = &signed.config;
        if config.ledger != ledger || config.seed != first.seed {
            return Err(InvalidConfig::OtherLedger(config.version));
        }
        if config.version != i as u64 + 1 {
            return Err(InvalidConfig::OutOfOrder(config.version));
        }
        // an offer is only written in the format that has them
        if config.format == 0 && config.offered_to.is_some() {
            return Err(InvalidConfig::OlderFormat(config.version));
        }
        let Some(before) = i.checked_sub(1).map(|i| &chain[i].config) else {
            continue;
        };
        if config.format < before.format {
            return Err(InvalidConfig::OlderFormat(config.version));
        }
        let bytes = config.signed_bytes();
        if signed_by(&before.leader, &bytes, &signed.signature) {
            // the leader goes on, or, in the old format, hands it over
            if config.leader != before.leader && config.format > 0 {
                return Err(InvalidConfig::NotTaken(config.version));
            }
        } else {
            // or the member it offered it to takes it
            let taken = before.offered_to.is_some_and(|key| {
                key == config.leader && signed_by(&key, &bytes, &signed.signature)
            });
            if !taken {
                return Err(InvalidConfig::NotTheLeader(config.version));
            }
        }
    }
    Ok(&chain.last().unwrap().config)
}

/// The next config of `config`, by the member it offers to lead, which leads with it. `None`
/// if it isn't offered to `key`.
pub fn take_over(config: &Config, key: &[u8; 32]) -> Option<Config> {
    if config.offered_to != Some(*key) {
        return None;
    }
    Some(Config {
        version: config.version + 1,
        leader: *key,
        offered_to: None,
        format: CONFIG_FORMAT,
        ..config.clone()
    })
}

/// Checks that `newer` is a chain of the same ledger as `known` that goes on from it. Returns
/// whether it's longer.
pub fn extends(known: &[SignedConfig], newer: &[SignedConfig]) -> Result<bool, InvalidConfig> {
    verify_chain(newer)?;
    for (ours, theirs) in known.iter().zip(newer) {
        if ours != theirs {
            return Err(InvalidConfig::Forked(ours.config.version));
        }
    }
    Ok(newer.len() > known.len())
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
    use rigatonn_common::entry::EntryId;

    fn chain(leader: &Author) -> Vec<SignedConfig> {
        let founder = Member {
            key: leader.public(),
            name: "Al".into(),
        };
        vec![leader.sign_config(Config::first(founder, "L", ModuleHash([0; 32])))]
    }

    fn next(chain: &[SignedConfig], by: &Author, f: impl FnOnce(&mut Config)) -> SignedConfig {
        let mut config = chain.last().unwrap().config.clone();
        config.version += 1;
        f(&mut config);
        by.sign_config(config)
    }

    fn member(author: &Author, name: &str) -> Member {
        Member {
            key: author.public(),
            name: name.into(),
        }
    }

    #[test]
    fn only_the_leader_signs_the_next_config() {
        let (a, b) = (Author::from_secret([1; 32]), Author::from_secret([2; 32]));
        let mut configs = chain(&a);
        assert!(verify_chain(&configs).is_ok());
        configs.push(next(&configs, &a, |c| c.members.push(member(&b, "Bea"))));

        // b can't make itself the leader
        let mut forged = configs.clone();
        forged.push(next(&configs, &b, |c| c.leader = b.public()));
        assert_eq!(verify_chain(&forged), Err(InvalidConfig::NotTheLeader(3)));

        // nor can a make b the leader without b taking it
        let mut given = configs.clone();
        given.push(next(&configs, &a, |c| c.leader = b.public()));
        assert_eq!(verify_chain(&given), Err(InvalidConfig::NotTaken(3)));

        // a offers it to b, who takes it, and signs from then on
        configs.push(next(&configs, &a, |c| c.offered_to = Some(b.public())));
        assert!(verify_chain(&configs).is_ok());
        let taken = take_over(&configs.last().unwrap().config, &b.public()).unwrap();
        assert!(take_over(&configs.last().unwrap().config, &a.public()).is_none());
        configs.push(b.sign_config(taken));
        assert_eq!(verify_chain(&configs).unwrap().leader, b.public());
        assert_eq!(verify_chain(&configs).unwrap().offered_to, None);
        // a doesn't lead anymore
        let mut after = configs.clone();
        after.push(next(&configs, &a, |c| c.rule = "false".into()));
        assert_eq!(verify_chain(&after), Err(InvalidConfig::NotTheLeader(5)));
        configs.push(next(&configs, &b, |c| c.rule = "false".into()));
        assert_eq!(verify_chain(&configs).unwrap().rule, "false");
        assert_eq!(extends(&configs[..1], &configs), Ok(true));

        // nor can anyone make up a ledger with the same id
        let mut first = configs[0].config.clone();
        first.leader = b.public();
        assert_eq!(
            verify_chain(&[b.sign_config(first)]),
            Err(InvalidConfig::OtherLedger(1))
        );
        // nor rewrite its past
        let mut fork = configs[..4].to_vec();
        fork.push(next(&fork, &b, |c| c.rule = "true || false".into()));
        assert_eq!(extends(&configs, &fork), Err(InvalidConfig::Forked(5)));
    }

    #[test]
    fn configs_from_before_offers_still_hold() {
        let (a, b) = (Author::from_secret([1; 32]), Author::from_secret([2; 32]));
        let old = |mut c: Config| {
            c.format = 0;
            c
        };
        let mut configs = vec![a.sign_config(old(chain(&a)[0].config.clone()))];
        // they're signed as they were made then: without the new fields
        let bytes = configs[0].config.signed_bytes();
        let mut with_format = configs[0].config.clone();
        with_format.format = 1;
        assert!(bytes.len() < with_format.signed_bytes().len());

        // the leader could hand it over then
        let hand = |c: &mut Config| {
            c.members.push(member(&b, "Bea"));
            c.leader = b.public();
            c.format = 0;
        };
        configs.push(next(&configs, &a, hand));
        assert_eq!(verify_chain(&configs).unwrap().leader, b.public());

        // and once a config has the new rules, they stay
        configs.push(next(&configs, &b, |c| c.format = CONFIG_FORMAT));
        let mut back = configs.clone();
        back.push(next(&configs, &b, |c| c.format = 0));
        assert_eq!(verify_chain(&back), Err(InvalidConfig::OlderFormat(4)));
        let mut given = configs.clone();
        given.push(next(&configs, &b, |c| c.leader = a.public()));
        assert_eq!(verify_chain(&given), Err(InvalidConfig::NotTaken(4)));
    }

    /// Configs as they were encoded before they had sources.
    #[derive(Serialize)]
    struct Before<'a> {
        ledger: LedgerId,
        #[serde(with = "serde_bytes")]
        seed: [u8; 16],
        version: u64,
        name: &'a str,
        #[serde(with = "serde_bytes")]
        leader: [u8; 32],
        state: ModuleHash,
        views: &'a [Module],
        reports: &'a [Module],
        schema: Option<ModuleHash>,
        members: &'a [Member],
        rule: &'a str,
        #[serde(skip_serializing_if = "is_zero")]
        format: u32,
        #[serde(skip_serializing_if = "Option::is_none", with = "serde_bytes")]
        offered_to: Option<[u8; 32]>,
    }

    fn is_zero(n: &u32) -> bool {
        *n == 0
    }

    fn before(c: &Config) -> Vec<u8> {
        let before = Before {
            ledger: c.ledger,
            seed: c.seed,
            version: c.version,
            name: &c.name,
            leader: c.leader,
            state: c.state,
            views: &c.views,
            reports: &c.reports,
            schema: c.schema,
            members: &c.members,
            rule: &c.rule,
            format: c.format,
            offered_to: c.offered_to,
        };
        rmp_serde::to_vec(&("rigatonn config", before)).unwrap()
    }

    #[test]
    fn sources_and_dictation_keep_older_configs_signed() {
        let (a, b) = (Author::from_secret([1; 32]), Author::from_secret([2; 32]));
        let mut configs = chain(&a);
        let mut old = configs[0].config.clone();
        old.format = 0;
        assert_eq!(old.signed_bytes(), before(&old));
        assert_eq!(configs[0].config.signed_bytes(), before(&configs[0].config));

        let account = Account {
            id: "k1".into(),
            name: "team".into(),
            preset: "ppq".into(),
            base_url: "https://api.ppq.ai/v1".into(),
            wire: rigatonn_common::ai::Wire::OpenAi,
            api_key: "secret".into(),
            model: "claude".into(),
        };
        let source = Source {
            file: "state.rs".into(),
            language: "rust".into(),
            text: "state_app!(apply);".into(),
        };
        let dictation = Dictation {
            chat: account,
            speech: None,
        };
        configs.push(next(&configs, &a, |c| c.members.push(member(&b, "Bea"))));
        configs.push(next(&configs, &a, |c| {
            c.dictation = Some(dictation.clone())
        }));
        configs.push(next(&configs, &a, |c| c.sources.push(source.clone())));
        configs.push(next(&configs, &a, |c| c.offered_to = Some(b.public())));
        configs.push(next(&configs, &a, |c| {
            c.dictation = None;
            c.sources.clear();
        }));
        assert_eq!(configs[5].config.signed_bytes(), before(&configs[5].config));
        // stored and sent as they're encoded, and read back the same
        let sent: Vec<SignedConfig> =
            rmp_serde::from_slice(&rmp_serde::to_vec(&configs).unwrap()).unwrap();
        assert_eq!(sent, configs);
        assert_eq!(sent[2].config.dictation, Some(dictation));
        assert_eq!(sent[3].config.sources, vec![source.clone()]);
        assert_eq!(sent[2].config.offered_to, None);
        assert!(verify_chain(&sent).unwrap().sources.is_empty());

        let mut twice = configs[3].config.clone();
        twice.sources.push(source);
        assert!(twice.check().unwrap_err().contains("two sources"));
    }

    #[test]
    fn rules_see_the_version_its_author_and_what_it_replaces() {
        let (a, b) = (Author::from_secret([1; 32]), Author::from_secret([2; 32]));
        let mut config = chain(&a).remove(0).config;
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
