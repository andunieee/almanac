//! The tenant control template's forms: the entries its state module takes, for apps that edit
//! entries themselves, with buildings, units, tenants and leases suggested and shown by name.

use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    schema::{
        EntrySchema, KeySchema, KindSchema, LabelRequest, PathSchema, Schema, StateLabelRequest,
        SuggestRequest, Suggestion, Value,
    },
    schema_app, state_get,
};
use std::collections::BTreeMap;

/// What the keys that refer to something refer to: the things `names.<things>` names.
const REFERENCES: &[(&str, &str)] = &[
    ("building", "buildings"),
    ("unit", "units"),
    ("tenant", "tenants"),
    ("lease", "leases"),
];

/// And the paths in the state that do.
const IN_STATE: &[(&str, &str)] = &[
    ("units.*.building", "buildings"),
    ("units.*.lease", "leases"),
    ("tenants.*.lease", "leases"),
    ("leases.*.unit", "units"),
    ("leases.*.tenant", "tenants"),
];

struct Entries;

impl Schema for Entries {
    fn schema() -> EntrySchema {
        let kind = |name: &str, keys: &[&str], optional: &[&str]| {
            let required = keys.iter().map(|k| key(k).required());
            let rest = optional.iter().map(|k| key(k));
            (required.chain(rest)).fold(KindSchema::new(name), KindSchema::key)
        };
        EntrySchema {
            kinds: vec![
                kind("building", &["id", "name"], &["address"]),
                kind("unit", &["id", "building", "name", "rent"], &[]),
                kind("tenant", &["id", "name"], &["phone", "email"]),
                kind(
                    "lease",
                    &["id", "unit", "tenant", "starts"],
                    &["ends", "rent"],
                ),
                kind("charge", &["lease"], &["amount", "for"]),
                kind("payment", &["lease", "amount"], &[]),
                kind(
                    "expense",
                    &["building", "amount"],
                    &["category", "unit", "note"],
                ),
                kind("move_out", &["lease"], &["ends"]),
            ],
            state: (IN_STATE.iter())
                .map(|(path, _)| PathSchema::new(path).reference())
                .chain(["leases.*.starts", "leases.*.ends"].map(|p| PathSchema::new(p).date()))
                .collect(),
        }
    }

    fn suggest(request: &SuggestRequest) -> Vec<Suggestion> {
        let Some(things) = refers(&request.key) else {
            return Vec::new();
        };
        let prefix = request.prefix.to_lowercase();
        let names: BTreeMap<String, String> =
            state_get(key_path!("names", things)).unwrap_or_default();
        (names.into_iter())
            .filter(|(id, name)| {
                id.to_lowercase().contains(&prefix) || name.to_lowercase().contains(&prefix)
            })
            .take(20)
            .map(|(id, name)| Suggestion::new(id).label(name))
            .collect()
    }

    fn label(request: &LabelRequest) -> Option<String> {
        name(refers(&request.key)?, &request.value)
    }

    fn state_label(request: &StateLabelRequest) -> Option<String> {
        let (_, things) = IN_STATE.iter().find(|(path, _)| request.is_at(path))?;
        name(things, &request.value)
    }
}

/// A key, which refers to something if it's one of the [`REFERENCES`], and is a date if it's
/// when something starts or ends.
fn key(name: &str) -> KeySchema {
    let key = KeySchema::new(name);
    match name {
        "starts" | "ends" => key.date(),
        _ if refers(name).is_some() => key.reference(),
        _ => key,
    }
}

fn refers(key: &str) -> Option<&'static str> {
    REFERENCES
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, things)| *things)
}

/// What the one of `things` that `value` is the id of is called.
fn name(things: &str, value: &Value) -> Option<String> {
    let id = match value {
        Value::String(s) => s.as_str()?.trim().to_string(),
        Value::Integer(i) => i.to_string(),
        _ => return None,
    };
    state_get(key_path!("names", things, id.as_str())).ok()
}

schema_app!(Entries);
