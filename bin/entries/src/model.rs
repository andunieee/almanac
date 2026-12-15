//! Entries as lines of text: `kind / key=value key=value`, values being JSON (strings quoted,
//! numbers and the rest as they are). Entries keep their values as rigatonn does, as `rmpv`
//! values, and JSON is only how they're written and typed.

use rigatonn_common::rmp_json::{json_value_to_rmp_value as from_json, rmp_value_to_json_value};
use rmpv::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub key: String,
    pub value: Value,
}

/// What an entry says. Keys may repeat.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub kind: String,
    pub fields: Vec<Field>,
}

impl Entry {
    #[cfg(test)]
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.fields.iter().find(|f| f.key == key).map(|f| &f.value)
    }

    pub fn from_values(kind: &str, values: &[(String, rmpv::Value)]) -> Entry {
        Entry {
            kind: kind.to_string(),
            fields: values
                .iter()
                .map(|(key, value)| Field {
                    key: key.clone(),
                    value: value.clone(),
                })
                .collect(),
        }
    }

    pub fn values(&self) -> Vec<(String, rmpv::Value)> {
        self.fields
            .iter()
            .map(|f| (f.key.clone(), f.value.clone()))
            .collect()
    }
}

/// How a value shows in a line.
pub fn value_text(value: &Value) -> String {
    rmp_value_to_json_value(value).to_string()
}

/// How a value shows while it's edited: strings without their quotes, unless they'd read as
/// something else then.
pub fn edit_text(value: &Value) -> String {
    match value.as_str() {
        Some(s) if matches!(parse_input(s), Value::String(_)) => s.to_string(),
        _ => value_text(value),
    }
}

/// What typed text means: JSON if it is, a string otherwise.
pub fn parse_input(text: &str) -> Value {
    match serde_json::from_str(text.trim()) {
        Ok(json) => from_json(&json),
        Err(_) => Value::from(text),
    }
}

/// Where each part of a formatted line starts and ends, in chars.
pub struct Layout {
    pub text: String,
    pub kind: (usize, usize),
    /// (key start, key end, value end, end) for each field: past the value, its name, if it's
    /// shown with one.
    pub fields: Vec<(usize, usize, usize, usize)>,
}

pub fn layout(entry: &Entry) -> Layout {
    layout_named(entry, &[], &[])
}

/// A line with the values `shown` says shown that way instead (times as dates, say), and what
/// each value is called after it, where `names` says: the names of what references refer to.
/// It's only shown: it doesn't read back as the entry.
pub fn layout_named(entry: &Entry, shown: &[Option<String>], names: &[Option<String>]) -> Layout {
    let mut text = String::new();
    let mut col = 0;
    let mut push = |text: &mut String, s: &str| {
        text.push_str(s);
        col += s.chars().count();
        col
    };
    let kind_end = push(&mut text, &entry.kind);
    push(&mut text, " /");
    let mut fields = Vec::with_capacity(entry.fields.len());
    for (i, f) in entry.fields.iter().enumerate() {
        let start = push(&mut text, " ");
        let key_end = push(&mut text, &f.key);
        push(&mut text, "=");
        let value = shown.get(i).and_then(Option::as_ref);
        let value_end = push(
            &mut text,
            &value.cloned().unwrap_or_else(|| value_text(&f.value)),
        );
        let end = match names.get(i).and_then(Option::as_ref) {
            Some(name) => push(&mut text, &format!(" «{name}»")),
            None => value_end,
        };
        fields.push((start, key_end, value_end, end));
    }
    Layout {
        text,
        kind: (0, kind_end),
        fields,
    }
}

pub fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && !key
            .chars()
            .any(|c| c.is_whitespace() || c == '=' || c == '"' || c == '/')
}

/// Reads a line as [`layout`] writes it. Values may also be bare words, which are strings.
pub fn parse_line(line: &str) -> Result<Entry, String> {
    let (kind, mut rest) = line
        .split_once(" /")
        .ok_or_else(|| "expected 'kind / key=value ...'".to_string())?;
    let kind = kind.trim();
    if kind.is_empty() || kind.contains(char::is_whitespace) {
        return Err(format!("invalid kind '{kind}'"));
    }
    let mut fields = Vec::new();
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        let (key, after) = rest
            .split_once('=')
            .filter(|(key, _)| valid_key(key))
            .ok_or_else(|| format!("expected key=value at '{rest}'"))?;
        let (value, after) = read_value(after);
        fields.push(Field {
            key: key.to_string(),
            value,
        });
        rest = after;
    }
    Ok(Entry {
        kind: kind.to_string(),
        fields,
    })
}

/// A value at the start of `text` (JSON, or else a word), and what follows it.
fn read_value(text: &str) -> (Value, &str) {
    let mut json = serde_json::Deserializer::from_str(text).into_iter::<serde_json::Value>();
    if let Some(Ok(value)) = json.next() {
        let end = json.byte_offset();
        if text[end..].chars().next().is_none_or(char::is_whitespace) {
            return (from_json(&value), &text[end..]);
        }
    }
    let end = text.find(char::is_whitespace).unwrap_or(text.len());
    (parse_input(&text[..end]), &text[end..])
}

/// What entries to show: those that have all of its terms.
#[derive(Default)]
pub struct Filter {
    terms: Vec<Term>,
}

#[derive(Debug, PartialEq)]
enum Term {
    /// in the entry's line, anywhere
    Text(String),
    Kind(String),
    /// a field with this key and value, or with this key at all if there's no value
    Equals(String, Option<Value>),
    /// a field with this key whose value has this text
    Contains(String, String),
}

impl Filter {
    /// Reads terms separated by spaces: `kind/`, `key=value`, `key:text`, and any other text.
    /// Text with spaces goes in quotes. Case doesn't matter.
    pub fn parse(query: &str) -> Filter {
        Filter {
            terms: split_terms(query).into_iter().map(read_term).collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    pub fn matches(&self, entry: &Entry) -> bool {
        let mut line = None;
        self.terms.iter().all(|term| match term {
            Term::Text(text) => line
                .get_or_insert_with(|| layout(entry).text.to_lowercase())
                .contains(text),
            Term::Kind(kind) => entry.kind.to_lowercase() == *kind,
            Term::Equals(key, value) => entry
                .fields
                .iter()
                .any(|f| f.key == *key && value.as_ref().is_none_or(|v| same(&f.value, v))),
            Term::Contains(key, text) => entry
                .fields
                .iter()
                .any(|f| f.key == *key && edit_text(&f.value).to_lowercase().contains(text)),
        })
    }
}

/// Splits at spaces outside of quotes.
fn split_terms(query: &str) -> Vec<&str> {
    let (mut terms, mut start) = (Vec::new(), None);
    let (mut quoted, mut escaped) = (false, false);
    for (i, c) in query.char_indices() {
        if c.is_whitespace() && !quoted {
            if let Some(s) = start.take() {
                terms.push(&query[s..i]);
            }
            continue;
        }
        start.get_or_insert(i);
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            _ => {}
        }
    }
    terms.extend(start.map(|s| &query[s..]));
    terms
}

fn read_term(term: &str) -> Term {
    if let Some(kind) = term.strip_suffix('/').filter(|k| valid_key(k)) {
        return Term::Kind(kind.to_lowercase());
    }
    if let Some(at) = term.find(['=', ':'])
        && valid_key(&term[..at])
    {
        let (key, rest) = (term[..at].to_string(), &term[at + 1..]);
        return match &term[at..=at] {
            "=" if rest.is_empty() => Term::Equals(key, None),
            "=" => Term::Equals(key, Some(parse_input(rest))),
            _ => Term::Contains(key, unquote(rest).to_lowercase()),
        };
    }
    Term::Text(unquote(term).to_lowercase())
}

/// The text in quotes, if it's quoted.
fn unquote(text: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(serde_json::Value::String(s)) => s,
        _ => text.to_string(),
    }
}

/// Whether values are the same, but for case, and for how numbers are written.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::String(a), Value::String(b)) => match (a.as_str(), b.as_str()) {
            (Some(a), Some(b)) => a.to_lowercase() == b.to_lowercase(),
            _ => a == b,
        },
        _ if a.is_number() && b.is_number() => a.as_f64() == b.as_f64(),
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn v(json: serde_json::Value) -> Value {
        from_json(&json)
    }

    #[test]
    fn roundtrip() {
        let line = r#"sale / item="Item \"name\"" amount=2 note="" x=bare map={"a":"b c"} ok=true"#;
        let e = parse_line(line).unwrap();
        assert_eq!(e.kind, "sale");
        assert_eq!(e.get("item"), Some(&v(json!(r#"Item "name""#))));
        assert_eq!(e.get("amount"), Some(&v(json!(2))));
        assert_eq!(e.get("note"), Some(&v(json!(""))));
        assert_eq!(e.get("x"), Some(&v(json!("bare"))));
        assert_eq!(e.get("map"), Some(&v(json!({"a": "b c"}))));
        assert_eq!(e.get("ok"), Some(&v(json!(true))));
        assert_eq!(parse_line(&layout(&e).text).unwrap(), e);
    }

    #[test]
    fn layout_columns() {
        let e = parse_line("sale / a=1 bb=\"x y\"").unwrap();
        let l = layout(&e);
        assert_eq!(l.text, "sale / a=1 bb=\"x y\"");
        assert_eq!(l.kind, (0, 4));
        assert_eq!(l.fields, vec![(7, 8, 10, 10), (11, 13, 19, 19)]);

        let named = layout_named(&e, &[], &[Some("one".into())]);
        assert_eq!(named.text, "sale / a=1 «one» bb=\"x y\"");
        assert_eq!(named.fields, vec![(7, 8, 10, 16), (17, 19, 25, 25)]);
    }

    #[test]
    fn typed_text() {
        assert_eq!(parse_input("12"), v(json!(12)));
        assert_eq!(parse_input("Penne rigate"), v(json!("Penne rigate")));
        assert_eq!(parse_input("\"12\""), v(json!("12")));
        assert_eq!(edit_text(&v(json!("Penne"))), "Penne");
        assert_eq!(edit_text(&v(json!("12"))), "\"12\"");
        assert_eq!(edit_text(&v(json!(12))), "12");
        assert_eq!(parse_input(&edit_text(&v(json!("true")))), v(json!("true")));
    }

    #[test]
    fn filters() {
        let e = parse_line(r#"sale / item="Penne rigate" amount=2 note="12""#).unwrap();
        let shows = |q: &str| Filter::parse(q).matches(&e);
        assert!(shows(""));
        assert!(shows("penne"));
        assert!(shows("\"penne rigate\" amount"));
        assert!(!shows("penne fusilli"));
        assert!(shows("Sale/"));
        assert!(!shows("item/"));
        assert!(shows("item=\"penne rigate\""));
        assert!(!shows("item=penne"));
        assert!(shows("item:penne"));
        assert!(shows("item:\"e r\""));
        assert!(shows("amount=2.0"));
        assert!(!shows("amount=\"2\""));
        assert!(shows("note=\"12\""));
        assert!(!shows("note=12"));
        assert!(shows("amount="));
        assert!(!shows("price="));
        assert!(shows("amount:2"));
        assert!(!shows("price:2"));
    }

    #[test]
    fn rigatonn_values() {
        let e = Entry::from_values("k", &[("n".into(), 5.into()), ("s".into(), "x".into())]);
        assert_eq!(e.get("n"), Some(&v(json!(5))));
        assert_eq!(Entry::from_values("k", &e.values()), e);
    }
}
