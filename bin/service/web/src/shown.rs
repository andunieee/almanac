//! How values show, as the ledger's schema says: times as dates (in the browser's time zone),
//! and references by the names of what they refer to, which the schema is asked for all at once
//! (`/api/<ledger>/labels`). What a value is shows when it's hovered.

use crate::api::{self, FormSchema};
use leptos::prelude::*;
use serde_json::{Value, json};
use std::collections::HashMap;

/// A value that's a time (seconds since the unix epoch), as `how` (`date` or `datetime`) says.
pub fn time(value: &Value, how: &str) -> Option<String> {
    let secs = value.as_u64()?;
    let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(secs as f64 * 1000.));
    let shown = match how {
        "date" => date.to_locale_date_string("default", &wasm_bindgen::JsValue::UNDEFINED),
        _ => date.to_locale_string("default", &wasm_bindgen::JsValue::UNDEFINED),
    };
    Some(shown.into())
}

/// A time typed in a date (`yyyy-mm-dd`) or datetime-local input, in seconds since the unix
/// epoch: a day starts at its local midnight.
pub fn typed_time(text: &str) -> Option<u64> {
    let text = match text.contains('T') {
        true => text.to_string(),
        // without a time, JavaScript takes it as UTC
        false => format!("{text}T00:00"),
    };
    let ms = js_sys::Date::new(&wasm_bindgen::JsValue::from_str(&text)).get_time();
    (!ms.is_nan() && ms >= 0.).then(|| (ms / 1000.) as u64)
}

/// The names of the references in `entries`, by the entry's id and the value's place in it.
pub async fn entry_names(
    ledger: &str,
    schema: &FormSchema,
    entries: &[api::Entry],
) -> HashMap<(String, usize), String> {
    let mut asked = Vec::new();
    let mut requests = Vec::new();
    for entry in entries {
        for (i, v) in entry.values.iter().enumerate() {
            let reference = schema.key(&entry.kind, &v.key).is_some_and(|k| k.reference);
            if !reference || v.value.is_null() {
                continue;
            }
            asked.push((entry.id.clone(), i));
            requests.push(json!({
                "kind": entry.kind,
                "entry": u64::from_str_radix(&entry.id, 16).ok(),
                "key": v.key,
                "value": v.value,
            }));
        }
    }
    let names = labels(ledger, json!({ "entries": requests }), "entries").await;
    named(asked, names)
}

/// The paths in `value` (at `at`, its keys from the state's root) the schema says something
/// about, and how they show: times as dates, and references by name.
pub async fn state_shown(
    ledger: &str,
    schema: &FormSchema,
    at: Vec<Value>,
    value: &Value,
) -> HashMap<Vec<Value>, String> {
    let mut found = Vec::new();
    described(schema, value, &mut at.clone(), &mut found);
    let mut shown = HashMap::new();
    let (mut asked, mut requests) = (Vec::new(), Vec::new());
    for (path, value, about) in found {
        if let Some(how) = &about.time {
            if let Some(text) = time(&value, how) {
                shown.insert(path, text);
            }
        } else if about.reference {
            requests.push(json!({ "path": path, "value": value }));
            asked.push(path);
        }
    }
    let names = labels(ledger, json!({ "state": requests }), "state").await;
    shown.extend(named(asked, names));
    shown
}

/// A path written dotted, as its keys: numbers are indexes.
pub fn keys(dotted: &str) -> Vec<Value> {
    (dotted.split('.'))
        .filter(|part| !part.is_empty())
        .map(|part| match part.parse::<u64>() {
            Ok(i) => json!(i),
            Err(_) => json!(part),
        })
        .collect()
}

async fn labels(ledger: &str, body: Value, which: &str) -> Vec<Option<String>> {
    let asked = body[which].as_array().is_some_and(|r| !r.is_empty());
    if !asked {
        return Vec::new();
    }
    let answer = api::post::<Value>(&format!("/api/{ledger}/labels"), &body).await;
    let names = answer.ok().map(|a| a[which].clone()).unwrap_or_default();
    serde_json::from_value(names).unwrap_or_default()
}

fn named<K: std::hash::Hash + Eq>(asked: Vec<K>, names: Vec<Option<String>>) -> HashMap<K, String> {
    (asked.into_iter().zip(names))
        .filter_map(|(at, name)| Some((at, name?)))
        .collect()
}

fn described(
    schema: &FormSchema,
    value: &Value,
    keys: &mut Vec<Value>,
    found: &mut Vec<(Vec<Value>, Value, api::PathForm)>,
) {
    if let Some(about) = schema.state.iter().find(|p| p.matches(keys)) {
        found.push((keys.clone(), value.clone(), about.clone()));
        return;
    }
    let mut visit = |key: Value, value: &Value| {
        keys.push(key);
        described(schema, value, keys, found);
        keys.pop();
    };
    match value {
        Value::Object(map) => map.iter().for_each(|(k, v)| visit(json!(k), v)),
        Value::Array(items) => (items.iter().enumerate()).for_each(|(i, v)| visit(json!(i), v)),
        _ => {}
    }
}

/// How a key of a path shows, and matches: a number as it's written.
fn key_text(key: &Value) -> String {
    match key {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

impl api::PathForm {
    /// Whether it's about `path`: nil in its path matches any key.
    pub fn matches(&self, path: &[Value]) -> bool {
        self.path.len() == path.len()
            && (self.path.iter().zip(path)).all(|(p, k)| p.is_null() || key_text(p) == key_text(k))
    }
}

/// The state as a tree of keys and values, those `shown` says showing that way, with what they
/// are in their tooltip.
pub fn tree(value: &Value, path: &mut Vec<Value>, shown: &HashMap<Vec<Value>, String>) -> AnyView {
    match value {
        Value::Object(_) | Value::Array(_) => {
            let children: Vec<(Value, Value)> = match value {
                Value::Object(map) => map.iter().map(|(k, v)| (json!(k), v.clone())).collect(),
                Value::Array(items) => (items.iter().enumerate())
                    .map(|(i, v)| (json!(i), v.clone()))
                    .collect(),
                _ => Vec::new(),
            };
            let items = children
                .into_iter()
                .map(|(key, child)| {
                    path.push(key.clone());
                    let inner = tree(&child, path, shown);
                    path.pop();
                    view! { <li><span class="key">{key_text(&key)}": "</span>{inner}</li> }
                })
                .collect_view();
            view! { <ul class="tree">{items}</ul> }.into_any()
        }
        leaf => {
            let raw = match leaf {
                Value::String(s) => format!("{s:?}"),
                other => other.to_string(),
            };
            match shown.get(path.as_slice()) {
                Some(text) => {
                    view! { <span class="shown" title=raw>{text.clone()}</span> }.into_any()
                }
                None => view! { <span class="mono">{raw}</span> }.into_any(),
            }
        }
    }
}

impl FormSchema {
    pub fn key(&self, kind: &str, key: &str) -> Option<&api::KeyForm> {
        (self.kinds.iter().find(|k| k.name == kind))?
            .keys
            .iter()
            .find(|k| k.name == key)
    }
}
