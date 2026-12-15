//! Entry schemas: what entries a ledger's state module takes, for apps that make and edit entries
//! themselves (as forms, or lines of text) rather than through one of its views. A ledger's
//! config may name a module that describes them, its schema, which exports `memory`, `malloc`,
//! `init` and:
//!
//! - `schema_describe()`: answers with a [`EntrySchema`];
//! - `schema_suggest(ptr, len)` (optional): called with a [`SuggestRequest`], answers with a list
//!   of [`Suggestion`]s, best first;
//! - `schema_label(ptr, len)` (optional): called with a list of [`LabelRequest`]s, answers with a
//!   list as long, of what to call each value (a string), or nil if it has no name.
//!
//! Calls and answers are MessagePack, with structs as maps (as `rmp_serde::to_vec_named` writes
//! them), so that fields can be added. They answer by calling `schema_reply(ptr, len)`. Like view handlers, they can read the state
//! but not change it, so suggestions and names can come from it (the names of the items sold so
//! far, say). Names come from the state as it is now, which may not be what a value referred to
//! when its entry was made: references that are never reused name the same thing always.
//! A schema only helps people make entries the state module takes: the state module still
//! decides, in `process`.

use crate::entry::EntryId;
use crate::view::EntryValues;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SCHEMA_EXPORT: &str = "schema_describe";
pub const SUGGEST_EXPORT: &str = "schema_suggest";
pub const LABEL_EXPORT: &str = "schema_label";

/// The kinds of entries a state module takes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EntrySchema {
    pub kinds: Vec<KindSchema>,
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
}

impl EntrySchema {
    pub fn kind(&self, name: &str) -> Option<&KindSchema> {
        self.kinds.iter().find(|k| k.name == name)
    }

    pub fn key(&self, kind: &str, key: &str) -> Option<&KeySchema> {
        self.kind(kind)?.keys.iter().find(|k| k.name == key)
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

    pub fn choices(mut self, choices: impl IntoIterator<Item = impl Into<Value>>) -> Self {
        self.choices = Some(choices.into_iter().map(Into::into).collect());
        self
    }
}

/// What to suggest for a value being typed: for `key` of an entry of `kind`, which has
/// `values` so far, starting with `prefix`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SuggestRequest {
    pub kind: String,
    pub key: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub values: EntryValues,
}

/// A value to suggest, and what to show for it if the value doesn't say enough by itself (an
/// item's name for its id, say).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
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
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LabelRequest {
    pub kind: String,
    #[serde(default)]
    pub entry: Option<EntryId>,
    pub key: String,
    pub value: Value,
}
