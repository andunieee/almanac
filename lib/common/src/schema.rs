//! Entry schemas: what entries a ledger's state module takes, for apps that make and edit entries
//! themselves (as forms, or lines of text) rather than through one of its views, and what's in
//! the state it builds, for apps that show it. A ledger's config may name a module that describes
//! them, its schema, which exports `memory`, `malloc`, `init` and:
//!
//! - `schema_describe()`: answers with a [`EntrySchema`];
//! - `schema_suggest(ptr, len)` (optional): called with a [`SuggestRequest`], answers with a list
//!   of [`Suggestion`]s, best first;
//! - `schema_label(ptr, len)` (optional): called with a list of [`LabelRequest`]s, answers with a
//!   list as long, of what to call each value (a string), or nil if it has no name;
//! - `schema_state_label(ptr, len)` (optional): the same for values in the state, called with a
//!   list of [`StateLabelRequest`]s.
//!
//! Values that are times (see [`TimeShown`]) are seconds since the unix epoch, as entries' times
//! are: the schema only says how apps show them, and how people type them.
//!
//! Calls and answers are MessagePack, with structs as maps (as `rmp_serde::to_vec_named` writes
//! them), so that fields can be added. They answer by calling `schema_reply(ptr, len)`. Like view handlers, they can read the state
//! but not change it, so suggestions and names can come from it (the names of the items sold so
//! far, say). Names come from the state as it is now, which may not be what a value referred to
//! when its entry was made: references that are never reused name the same thing always.
//! A schema only helps people make entries the state module takes: the state module still
//! decides, in `process`.

use crate::entry::EntryId;
use rmpv::Value;
use serde::{Deserialize, Serialize};

pub const SCHEMA_EXPORT: &str = "schema_describe";
pub const SUGGEST_EXPORT: &str = "schema_suggest";
pub const LABEL_EXPORT: &str = "schema_label";
pub const STATE_LABEL_EXPORT: &str = "schema_state_label";

/// The kinds of entries a state module takes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EntrySchema {
    pub kinds: Vec<KindSchema>,
    /// what's at some paths of the state
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub state: Vec<PathSchema>,
}

/// How a value that's a time (seconds since the unix epoch) is shown and typed: as the local day
/// it's in, or to the minute.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TimeShown {
    Date,
    DateTime,
}

/// What the values at the paths of the state that `path` matches are: a dotted path, where `*`
/// matches any key (`sales.*.item`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PathSchema {
    pub path: String,
    /// they refer to something (an item, a person) the schema can name (see
    /// [`StateLabelRequest`])
    #[serde(default)]
    pub reference: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<TimeShown>,
}

/// A kind of entry, and its values.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KindSchema {
    pub name: String,
    #[serde(default)]
    pub keys: Vec<KeySchema>,
    /// it takes keys besides those in `keys` too
    #[serde(default)]
    pub open: bool,
}

/// A value an entry of a kind has.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KeySchema {
    pub name: String,
    #[serde(default)]
    pub required: bool,
    /// the values it may have, if it may have only these
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choices: Option<Vec<Value>>,
    /// its values refer to something (an item, a person) the schema can name (see
    /// [`LabelRequest`])
    #[serde(default)]
    pub reference: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<TimeShown>,
}

impl EntrySchema {
    pub fn kind(&self, name: &str) -> Option<&KindSchema> {
        self.kinds.iter().find(|k| k.name == name)
    }

    pub fn key(&self, kind: &str, key: &str) -> Option<&KeySchema> {
        self.kind(kind)?.keys.iter().find(|k| k.name == key)
    }

    /// What's at `path` in the state (its keys, from the root), if the schema says.
    pub fn state_path(&self, path: &[&str]) -> Option<&PathSchema> {
        self.state.iter().find(|p| p.matches(path))
    }
}

impl PathSchema {
    pub fn new(path: impl Into<String>) -> Self {
        PathSchema {
            path: path.into(),
            ..PathSchema::default()
        }
    }

    pub fn reference(mut self) -> Self {
        self.reference = true;
        self
    }

    pub fn date(mut self) -> Self {
        self.time = Some(TimeShown::Date);
        self
    }

    pub fn datetime(mut self) -> Self {
        self.time = Some(TimeShown::DateTime);
        self
    }

    /// Whether it's about `path` (its keys, from the root).
    pub fn matches(&self, path: &[&str]) -> bool {
        let pattern: Vec<&str> = self.path.split('.').collect();
        pattern.len() == path.len() && pattern.iter().zip(path).all(|(p, k)| *p == "*" || p == k)
    }
}

impl KindSchema {
    pub fn new(name: impl Into<String>) -> Self {
        KindSchema {
            name: name.into(),
            ..KindSchema::default()
        }
    }

    pub fn key(mut self, key: KeySchema) -> Self {
        self.keys.push(key);
        self
    }

    pub fn open(mut self) -> Self {
        self.open = true;
        self
    }
}

impl KeySchema {
    pub fn new(name: impl Into<String>) -> Self {
        KeySchema {
            name: name.into(),
            ..KeySchema::default()
        }
    }

    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }

    pub fn reference(mut self) -> Self {
        self.reference = true;
        self
    }

    pub fn date(mut self) -> Self {
        self.time = Some(TimeShown::Date);
        self
    }

    pub fn datetime(mut self) -> Self {
        self.time = Some(TimeShown::DateTime);
        self
    }

    pub fn choices(mut self, choices: impl IntoIterator<Item = impl Into<Value>>) -> Self {
        self.choices = Some(choices.into_iter().map(Into::into).collect());
        self
    }
}

/// What to suggest for a value being typed: for `key` of an entry of `kind`, which has
/// `values` so far (in order, keys may repeat), starting with `prefix`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SuggestRequest {
    pub kind: String,
    pub key: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub values: Vec<(String, Value)>,
}

/// A value to suggest, and what to show for it if the value doesn't say enough by itself (an
/// item's name for its id, say).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Suggestion {
    pub value: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl Suggestion {
    pub fn new(value: impl Into<Value>) -> Self {
        Suggestion {
            value: value.into(),
            label: None,
        }
    }

    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }
}

/// What to call `value`, of `key` of the entry `entry` of `kind`: the name of what it refers
/// to, say, for an id. `entry` (whose id says when it happened) is none for one not added yet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LabelRequest {
    pub kind: String,
    #[serde(default)]
    pub entry: Option<EntryId>,
    pub key: String,
    pub value: Value,
}

/// What to call `value`, at `path` in the state (its keys, from the root): the name of what it
/// refers to, say, for an id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StateLabelRequest {
    pub path: Vec<String>,
    pub value: Value,
}

impl StateLabelRequest {
    /// Its path's keys, to match: `["sales", _, "item"]`.
    pub fn parts(&self) -> Vec<&str> {
        self.path.iter().map(String::as_str).collect()
    }
}
