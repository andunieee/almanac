//! What a ledger's view and its host exchange besides
//! [hypereffect](https://andunieee.github.io/hypereffect/) messages: entries the view asks for,
//! and what became of them.
//!
//! The renderer only speaks hypereffect, so it can't add entries itself: its actions go to the
//! view, which asks the host for an entry with an [`EntryRequest`]. Like any other entry it goes
//! through the state module's `process`, and the view hears back with an [`EntryResult`].

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// An entry to add to the ledger.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EntryRequest {
    pub kind: String,
    #[serde(default)]
    pub values: EntryValues,
    /// when it happened (seconds since the unix epoch); now if missing
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<u64>,
    /// when it happened by, if it isn't known to the second (see
    /// [`Entry::until`](crate::entry::Entry::until))
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
}

impl EntryRequest {
    pub fn new(kind: impl Into<String>, values: EntryValues) -> Self {
        EntryRequest {
            kind: kind.into(),
            values,
            when: None,
            until: None,
        }
    }
}

/// What became of an [`EntryRequest`]: on the wire, `{"kind", "id"}` once it was added, or
/// `{"kind", "error"}` when the state module rejected it or it couldn't be created.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EntryResult {
    pub kind: String,
    #[serde(flatten)]
    pub outcome: EntryOutcome,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryOutcome {
    /// the new entry's id
    Id(String),
    Error(String),
}

/// An entry's values, in order. A key may repeat. On the wire they're an object when the keys
/// are unique, and a list of `[key, value]` pairs otherwise; both are accepted.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct EntryValues(pub Vec<(String, Value)>);

impl EntryValues {
    pub fn new() -> Self {
        EntryValues(Vec::new())
    }

    pub fn with(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.0.push((key.into(), value.into()));
        self
    }
}

impl From<Map<String, Value>> for EntryValues {
    fn from(map: Map<String, Value>) -> Self {
        EntryValues(map.into_iter().collect())
    }
}

impl Serialize for EntryValues {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{SerializeMap, SerializeSeq};
        let mut keys = std::collections::BTreeSet::new();
        if self.0.iter().all(|(k, _)| keys.insert(k)) {
            let mut map = serializer.serialize_map(Some(self.0.len()))?;
            for (k, v) in &self.0 {
                map.serialize_entry(k, v)?;
            }
            map.end()
        } else {
            let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
            for pair in &self.0 {
                seq.serialize_element(pair)?;
            }
            seq.end()
        }
    }
}

impl<'de> Deserialize<'de> for EntryValues {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Map(Map<String, Value>),
            Pairs(Vec<(String, Value)>),
        }
        Ok(match Repr::deserialize(deserializer)? {
            Repr::Map(map) => map.into(),
            Repr::Pairs(pairs) => EntryValues(pairs),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn entry_values() {
        let unique = EntryValues::new().with("name", "x").with("price", 3);
        assert_eq!(
            serde_json::to_value(&unique).unwrap(),
            json!({"name": "x", "price": 3})
        );
        let repeated = EntryValues::new().with("item", 1).with("item", 2);
        let value = serde_json::to_value(&repeated).unwrap();
        assert_eq!(value, json!([["item", 1], ["item", 2]]));
        assert_eq!(
            serde_json::from_value::<EntryValues>(value).unwrap(),
            repeated
        );
    }

    #[test]
    fn entry_results() {
        let added = EntryResult {
            kind: "sale".into(),
            outcome: EntryOutcome::Id("abc".into()),
        };
        let value = serde_json::to_value(&added).unwrap();
        assert_eq!(value, json!({"kind": "sale", "id": "abc"}));
        assert_eq!(serde_json::from_value::<EntryResult>(value).unwrap(), added);
        let rejected: EntryResult =
            serde_json::from_value(json!({"kind": "sale", "error": "no"})).unwrap();
        assert_eq!(rejected.outcome, EntryOutcome::Error("no".into()));
    }
}
