//! The dental clinic template's forms: the entries its state module takes, for apps that edit
//! entries themselves, with patients, dentists, treatments and sessions suggested and shown by name.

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
    ("patient", "patients"),
    ("dentist", "dentists"),
    ("treatment", "treatments"),
    ("follows", "treatments"),
    ("session", "sessions"),
];

/// And the paths in the state that do.
const IN_STATE: &[(&str, &str)] = &[
    ("patients.*.treatments.*", "treatments"),
    ("patients.*.sessions.*", "sessions"),
    ("treatments.*.patient", "patients"),
    ("treatments.*.dentist", "dentists"),
    ("treatments.*.follows", "treatments"),
    ("treatments.*.followed_by.*", "treatments"),
    ("treatments.*.sessions.*.session", "sessions"),
    ("treatments.*.sessions.*.dentist", "dentists"),
    ("sessions.*.patient", "patients"),
    ("sessions.*.dentist", "dentists"),
    ("sessions.*.treatments.*.treatment", "treatments"),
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
                kind("patient", &["id", "name"], &["born", "phone", "email"]),
                kind("dentist", &["id", "name"], &["specialty"]),
                kind(
                    "treatment",
                    &["id", "patient", "dentist", "procedure"],
                    &["tooth", "price", "follows"],
                ),
                kind(
                    "session",
                    &["id", "patient", "dentist"],
                    &["minutes", "note"],
                ),
                kind("worked", &["session", "treatment"], &["note"]),
                kind("finish", &["treatment"], &[]),
                kind("cancel", &["treatment"], &[]),
                kind("payment", &["patient", "amount"], &["treatment"]),
            ],
            state: (IN_STATE.iter())
                .map(|(path, _)| PathSchema::new(path).reference())
                .chain(["patients.*.born"].map(|p| PathSchema::new(p).date()))
                .chain(
                    ["sessions.*.when", "treatments.*.sessions.*.when"]
                        .map(|p| PathSchema::new(p).datetime()),
                )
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
        let patient = (things == "treatments").then(|| patient(request)).flatten();
        (names.into_iter())
            .filter(|(id, name)| {
                id.to_lowercase().contains(&prefix) || name.to_lowercase().contains(&prefix)
            })
            .filter(|(id, _)| patient.as_ref().is_none_or(|p| of(id, p)))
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
        _ if refers(name).is_some() => key.reference(),
        _ => key,
    }
}

/// The patient the treatment being picked should be of: the one the entry names, or the
/// session's.
fn patient(request: &SuggestRequest) -> Option<String> {
    let value = |key: &str| {
        let (_, value) = request.values.iter().find(|(k, _)| k == key)?;
        id(value)
    };
    match value("patient") {
        Some(patient) => Some(patient),
        None => state_get(key_path!("sessions", value("session")?.as_str(), "patient")).ok(),
    }
}

/// Whether a treatment is `patient`'s, and can still be worked on.
fn of(treatment: &str, patient: &str) -> bool {
    let at = |field| state_get::<String>(key_path!("treatments", treatment, field)).ok();
    at("patient").as_deref() == Some(patient)
        && !matches!(at("status").as_deref(), Some("finished" | "cancelled"))
}

fn refers(key: &str) -> Option<&'static str> {
    REFERENCES
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, things)| *things)
}

/// What the one of `things` that `value` is the id of is called.
fn name(things: &str, value: &Value) -> Option<String> {
    state_get(key_path!("names", things, id(value)?.as_str())).ok()
}

fn id(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.as_str()?.trim().to_string()),
        Value::Integer(i) => Some(i.to_string()),
        _ => None,
    }
}

schema_app!(Entries);
