//! Entry schemas: what entries a ledger's state module takes, for apps that make and edit entries
//! themselves (as forms, or lines of text) rather than through one of its views, and what's in
//! the state it builds, for apps that show it. A ledger's config may name a module that describes
//! them, its schema, which exports `memory`, `malloc`, `init` and:
//!
//! - `schema_describe()`: answers with a [`EntrySchema`];
//! - `schema_suggest(ptr, len)` (optional): called with a [`SuggestRequest`], answers with a list
//!   of [`Suggestion`]s, best first: all of them, which apps filter as values are typed;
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

/// A key of a path in the state: a map's key, or a list's index. Paths are lists of them, which
/// people may write dotted (`sales.3.item`, see [`parse_path`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PathKey {
    Index(u64),
    Key(String),
}

impl std::fmt::Display for PathKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PathKey::Index(i) => write!(f, "{i}"),
            PathKey::Key(key) => f.write_str(key),
        }
    }
}

/// A path written dotted, as people do: its parts that are numbers are indexes, the rest keys.
pub fn parse_path(dotted: &str) -> Vec<PathKey> {
    if dotted.is_empty() {
        return Vec::new();
    }
    (dotted.split('.'))
        .map(|part| match part.parse() {
            Ok(i) => PathKey::Index(i),
            Err(_) => PathKey::Key(part.to_string()),
        })
        .collect()
}

/// A path written dotted, as people read it.
pub fn dotted(path: &[PathKey]) -> String {
    let parts: Vec<String> = path.iter().map(PathKey::to_string).collect();
    parts.join(".")
}

/// A part of a [`PathSchema`]'s path: a key, an index, or any of them (nil, which people write
/// `*`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PathPattern {
    Index(u64),
    Key(String),
    Any,
}

impl PathPattern {
    /// Whether it matches `key`: a number matches an index or a key written the same.
    pub fn matches(&self, key: &PathKey) -> bool {
        match (self, key) {
            (PathPattern::Any, _) => true,
            (PathPattern::Index(a), PathKey::Index(b)) => a == b,
            (PathPattern::Key(a), PathKey::Key(b)) => a == b,
            (PathPattern::Index(a), PathKey::Key(b)) => a.to_string() == *b,
            (PathPattern::Key(a), PathKey::Index(b)) => *a == b.to_string(),
        }
    }
}

/// A path pattern written dotted, as people do: `*` matches any key (`sales.*.item`).
pub fn parse_pattern(dotted: &str) -> Vec<PathPattern> {
    if dotted.is_empty() {
        return Vec::new();
    }
    (dotted.split('.'))
        .map(|part| match (part, part.parse()) {
            ("*", _) => PathPattern::Any,
            (_, Ok(i)) => PathPattern::Index(i),
            (part, Err(_)) => PathPattern::Key(part.to_string()),
        })
        .collect()
}

/// Whether `pattern` matches all of `path`.
pub fn path_matches(pattern: &[PathPattern], path: &[PathKey]) -> bool {
    pattern.len() == path.len() && pattern.iter().zip(path).all(|(p, k)| p.matches(k))
}

/// What the values at the paths of the state that `path` matches are.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PathSchema {
    pub path: Vec<PathPattern>,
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
    /// what's at some paths inside its values, from each value's root
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inside: Vec<PathSchema>,
}

impl EntrySchema {
    pub fn kind(&self, name: &str) -> Option<&KindSchema> {
        self.kinds.iter().find(|k| k.name == name)
    }

    pub fn key(&self, kind: &str, key: &str) -> Option<&KeySchema> {
        self.kind(kind)?.keys.iter().find(|k| k.name == key)
    }

    /// What's at `path` in the state (its keys, from the root), if the schema says.
    pub fn state_path(&self, path: &[PathKey]) -> Option<&PathSchema> {
        self.state.iter().find(|p| p.matches(path))
    }
}

impl PathSchema {
    /// About the paths `pattern` matches, written dotted (see [`parse_pattern`]).
    pub fn new(pattern: &str) -> Self {
        Self::at(parse_pattern(pattern))
    }

    pub fn at(path: Vec<PathPattern>) -> Self {
        PathSchema {
            path,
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
    pub fn matches(&self, path: &[PathKey]) -> bool {
        path_matches(&self.path, path)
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

    /// Says what's at some paths inside its values, which are maps or lists.
    pub fn inside(mut self, about: PathSchema) -> Self {
        self.inside.push(about);
        self
    }

    /// The references in `value`, one of its values, and where in it each is.
    pub fn references<'v>(&self, value: &'v Value) -> Vec<(Vec<PathKey>, &'v Value)> {
        let mut found = Vec::new();
        self.find_references(value, &mut Vec::new(), &mut found);
        found
    }

    fn find_references<'v>(
        &self,
        value: &'v Value,
        at: &mut Vec<PathKey>,
        found: &mut Vec<(Vec<PathKey>, &'v Value)>,
    ) {
        let reference = (at.is_empty() && self.reference)
            || (self.inside.iter()).any(|p| p.reference && p.matches(at));
        if reference && !value.is_nil() {
            found.push((at.clone(), value));
        }
        let mut visit = |key: PathKey, value: &'v Value| {
            at.push(key);
            self.find_references(value, at, found);
            at.pop();
        };
        match value {
            _ if self.inside.is_empty() => {}
            Value::Array(items) => {
                (items.iter().zip(0..)).for_each(|(v, i)| visit(PathKey::Index(i), v))
            }
            Value::Map(map) => (map.iter())
                .filter_map(|(k, v)| Some((k.as_str()?, v)))
                .for_each(|(k, v)| visit(PathKey::Key(k.into()), v)),
            _ => {}
        }
    }

    pub fn choices(mut self, choices: impl IntoIterator<Item = impl Into<Value>>) -> Self {
        self.choices = Some(choices.into_iter().map(Into::into).collect());
        self
    }
}

/// What to suggest for a value: for `key` of an entry of `kind`, which has `values` so far (in
/// order, keys may repeat).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SuggestRequest {
    pub kind: String,
    pub key: String,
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
    /// where in the key's value `value` is, if it's inside it (see [`KeySchema::inside`])
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<PathKey>,
    pub value: Value,
}

impl LabelRequest {
    /// Whether it's about a value inside the key's, at a path `pattern` matches, written dotted
    /// (`*.item`, see [`parse_pattern`]).
    pub fn is_at(&self, pattern: &str) -> bool {
        path_matches(&parse_pattern(pattern), &self.path)
    }
}

/// What to call `value`, at `path` in the state (its keys, from the root): the name of what it
/// refers to, say, for an id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StateLabelRequest {
    pub path: Vec<PathKey>,
    pub value: Value,
}

impl StateLabelRequest {
    /// Whether it's about a value at a path `pattern` matches, written dotted (`sales.*.item`,
    /// see [`parse_pattern`]).
    pub fn is_at(&self, pattern: &str) -> bool {
        path_matches(&parse_pattern(pattern), &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_lists_of_keys_and_indexes() {
        let path = parse_path("sales.3.item");
        assert_eq!(
            path,
            [
                PathKey::Key("sales".into()),
                PathKey::Index(3),
                PathKey::Key("item".into())
            ]
        );
        assert_eq!(dotted(&path), "sales.3.item");
        assert_eq!(
            serde_json::to_value(&path).unwrap(),
            serde_json::json!(["sales", 3, "item"])
        );
        let schema = PathSchema::new("sales.*.item");
        assert_eq!(
            serde_json::to_value(&schema.path).unwrap(),
            serde_json::json!(["sales", null, "item"])
        );
        let sent = rmp_serde::to_vec_named(&schema).unwrap();
        assert_eq!(rmp_serde::from_slice::<PathSchema>(&sent).unwrap(), schema);
        assert!(schema.matches(&path));
        assert!(!schema.matches(&parse_path("sales.3")));
        // a number matches a map's key written the same
        assert!(
            PathSchema::new("users.3")
                .matches(&[PathKey::Key("users".into()), PathKey::Key("3".into())])
        );
    }
}
