//! The cattle ranching template's forms: the entries its state module takes, for apps that edit
//! entries themselves, with animals suggested and shown by name and tag.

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
const REFERENCES: &[(&str, &str)] = &[("animal", "animals"), ("mother", "animals")];

/// And the paths in the state that do.
const IN_STATE: &[(&str, &str)] = &[("animals.*.mother", "animals")];

/// What usually happens to an animal, to suggest.
const EVENTS: &[&str] = &[
    "vaccination",
    "deworming",
    "treatment",
    "insemination",
    "pregnancy check",
    "castration",
    "injury",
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
                kind(
                    "animal",
                    &["id"],
                    &["name", "sex", "breed", "born", "mother", "price"],
                ),
                kind("weight", &["animal", "kg"], &[]),
                kind("event", &["animal", "what"], &["note", "cost"]),
                kind("move", &["animal", "pasture"], &[]),
                kind("product", &["what", "quantity"], &["unit"]),
                kind("sale", &["amount"], &["animal", "what", "quantity", "note"]),
                kind("death", &["animal"], &["cause"]),
                kind("cost", &["amount", "category"], &["animal", "note"]),
            ],
            state: (IN_STATE.iter())
                .map(|(path, _)| PathSchema::new(path).reference())
                .chain(["animals.*.born", "animals.*.weighed"].map(|p| PathSchema::new(p).date()))
                .chain([PathSchema::new("animals.*.events.*.when").datetime()])
                .collect(),
        }
    }

    fn suggest(request: &SuggestRequest) -> Vec<Suggestion> {
        let prefix = request.prefix.to_lowercase();
        if (request.kind.as_str(), request.key.as_str()) == ("event", "what") {
            return (EVENTS.iter())
                .filter(|e| e.contains(&prefix))
                .map(|e| Suggestion::new(*e))
                .collect();
        }
        let Some(things) = refers(&request.key) else {
            return Vec::new();
        };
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

/// A key, which refers to something if it's one of the [`REFERENCES`].
fn key(name: &str) -> KeySchema {
    let key = KeySchema::new(name);
    match name {
        "born" => key.date(),
        "sex" => key.choices(["female", "male"]),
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
