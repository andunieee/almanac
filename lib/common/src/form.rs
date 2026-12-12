//! Entry forms: what entries a ledger's state module takes, for apps that make and edit entries
//! themselves (as forms, or lines of text) rather than through one of its UIs. A ledger's config
//! may name a module that describes them, its forms, which exports `memory`, `malloc`, `init` and:
//!
//! - `form_schema()`: answers with a [`FormSchema`] as JSON;
//! - `form_suggest(ptr, len)` (optional): called with a [`SuggestRequest`] as JSON, answers with a
//!   list of [`Suggestion`]s as JSON, best first.
//!
//! They answer by calling `form_reply(ptr, len)`. Like UI handlers, they can read the state but not
//! change it, so suggestions can come from it (the names of the items sold so far, say). A schema
//! only helps people make entries the state module takes: the state module still decides, in
//! `process`.

use crate::ui::EntryValues;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SCHEMA_EXPORT: &str = "form_schema";
pub const SUGGEST_EXPORT: &str = "form_suggest";

/// The kinds of entries a state module takes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FormSchema {
    pub kinds: Vec<KindForm>,
}

/// A kind of entry, and its values.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KindForm {
    pub name: String,
    #[serde(default)]
    pub keys: Vec<KeyForm>,
    /// it takes keys besides those in `keys` too
    #[serde(default)]
    pub open: bool,
}

/// A value an entry of a kind has.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KeyForm {
    pub name: String,
    #[serde(default)]
    pub required: bool,
    /// the values it may have, if it may have only these
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choices: Option<Vec<Value>>,
}

impl FormSchema {
    pub fn kind(&self, name: &str) -> Option<&KindForm> {
        self.kinds.iter().find(|k| k.name == name)
    }

    pub fn key(&self, kind: &str, key: &str) -> Option<&KeyForm> {
        self.kind(kind)?.keys.iter().find(|k| k.name == key)
    }
}

impl KindForm {
    pub fn new(name: impl Into<String>) -> Self {
        KindForm {
            name: name.into(),
            ..KindForm::default()
        }
    }

    pub fn key(mut self, key: KeyForm) -> Self {
        self.keys.push(key);
        self
    }

    pub fn open(mut self) -> Self {
        self.open = true;
        self
    }
}

impl KeyForm {
    pub fn new(name: impl Into<String>) -> Self {
        KeyForm {
            name: name.into(),
            ..KeyForm::default()
        }
    }

    pub fn required(mut self) -> Self {
        self.required = true;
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
