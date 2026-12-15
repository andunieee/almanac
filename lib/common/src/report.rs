//! What a report and its host exchange. A report is a wasm module that makes a file from what a
//! ledger holds (an HTML page, a CSV, a PDF…), given some parameters: the month to report on,
//! say. It says which parameters it takes, for hosts to ask for them (in a form, from a URL's
//! query string), and makes the file from their values; it's the hosts' business how the file
//! gets to whoever asked (an HTTP response, a page opened in a browser, the system's share menu).
//! It reads the ledger's state, the way its state module does, and asks for entries with an
//! [`EntriesQuery`]; it can't change anything.
//!
//! A report exports `memory`, `malloc`, `init` and:
//!
//! - `report_params()`: answers with the [`Param`]s it takes, a list (which may come from the
//!   state: the months there are, say);
//! - `report(ptr, len)`: called with [`Params`] in a buffer the host allocated with its `malloc`
//!   (the report owns it), answers with a `Result<ReportFile, String>`: the file, or why it
//!   can't make it from those values.
//!
//! Calls and answers are MessagePack, with structs as maps (as `rmp_serde::to_vec_named` writes
//! them). It answers by calling `report_respond(ptr, len)` before it returns. It may call
//! `report_entries(ptr, len)` with a query: the host answers with `[u32 len][the matching
//! entries, encoded]`, allocated with the report's `malloc`.
//!
//! [`query_pairs`] and [`form_page`] are for hosts that serve reports over HTTP.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::entry::Entry;

pub const REPORT_EXPORT: &str = "report";
pub const PARAMS_EXPORT: &str = "report_params";

/// A parameter a report takes. Its value is always a string, as typed: a number's digits, a
/// date's `yyyy-mm-dd`, a month's `yyyy-mm`, a choice's value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Param {
    /// what it goes by in [`Params`] (and in URLs: lowercase letters, digits and `_` read best)
    pub name: String,
    /// what people are asked for: the name if it's empty
    #[serde(default)]
    pub label: String,
    pub kind: ParamKind,
    /// the report can't do without it: hosts ask for it before running the report
    #[serde(default)]
    pub required: bool,
    /// what it is when it's not given
    #[serde(default)]
    pub default: Option<String>,
    /// for [`ParamKind::Choice`], what it can be
    #[serde(default)]
    pub choices: Vec<Choice>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ParamKind {
    Text,
    Number,
    /// a day, `yyyy-mm-dd`
    Date,
    /// a month, `yyyy-mm`
    Month,
    /// one of its [`Param::choices`]
    Choice,
}

/// One of what a [`ParamKind::Choice`] parameter can be.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub value: String,
    /// what people see: the value if it's empty
    #[serde(default)]
    pub label: String,
}

impl Param {
    pub fn new(name: &str, kind: ParamKind) -> Param {
        Param {
            name: name.into(),
            label: String::new(),
            kind,
            required: false,
            default: None,
            choices: Vec::new(),
        }
    }

    pub fn text(name: &str) -> Param {
        Param::new(name, ParamKind::Text)
    }

    pub fn number(name: &str) -> Param {
        Param::new(name, ParamKind::Number)
    }

    pub fn date(name: &str) -> Param {
        Param::new(name, ParamKind::Date)
    }

    pub fn month(name: &str) -> Param {
        Param::new(name, ParamKind::Month)
    }

    /// One of `choices`: values, or `(value, label)` pairs.
    pub fn choice<C: Into<Choice>>(name: &str, choices: impl IntoIterator<Item = C>) -> Param {
        Param {
            choices: choices.into_iter().map(Into::into).collect(),
            ..Param::new(name, ParamKind::Choice)
        }
    }

    pub fn label(mut self, label: &str) -> Param {
        self.label = label.into();
        self
    }

    pub fn required(mut self) -> Param {
        self.required = true;
        self
    }

    pub fn default(mut self, value: impl Into<String>) -> Param {
        self.default = Some(value.into());
        self
    }

    /// What people are asked for.
    pub fn shown(&self) -> &str {
        if self.label.is_empty() {
            &self.name
        } else {
            &self.label
        }
    }
}

impl Choice {
    /// What people see.
    pub fn shown(&self) -> &str {
        if self.label.is_empty() {
            &self.value
        } else {
            &self.label
        }
    }
}

impl From<&str> for Choice {
    fn from(value: &str) -> Choice {
        Choice {
            value: value.into(),
            label: String::new(),
        }
    }
}

impl From<String> for Choice {
    fn from(value: String) -> Choice {
        Choice {
            value,
            label: String::new(),
        }
    }
}

impl<V: Into<String>, L: Into<String>> From<(V, L)> for Choice {
    fn from((value, label): (V, L)) -> Choice {
        Choice {
            value: value.into(),
            label: label.into(),
        }
    }
}

/// The values a report is run with, by parameter name. Those left empty aren't given.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Params(pub BTreeMap<String, String>);

impl Params {
    /// The value of the parameter `name`, if it's given.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .get(name)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }

    pub fn set(&mut self, name: &str, value: impl Into<String>) {
        self.0.insert(name.into(), value.into());
    }

    pub fn with(mut self, name: &str, value: impl Into<String>) -> Params {
        self.set(name, value);
        self
    }

    /// From a URL's query string (`month=2026-12&format=pdf`): the first value of each name.
    pub fn from_query(query: &str) -> Params {
        let mut params = Params::default();
        for (name, value) in query_pairs(query) {
            params.0.entry(name).or_insert(value);
        }
        params
    }

    /// These, with the defaults of `params` for those not given.
    pub fn with_defaults(mut self, params: &[Param]) -> Params {
        for param in params {
            if let Some(default) = &param.default
                && self.get(&param.name).is_none()
            {
                self.set(&param.name, default.clone());
            }
        }
        self
    }

    /// The required parameters of `params` these don't give.
    pub fn missing<'p>(&self, params: &'p [Param]) -> Vec<&'p Param> {
        params
            .iter()
            .filter(|p| p.required && self.get(&p.name).is_none() && p.default.is_none())
            .collect()
    }

    /// As a URL's query string.
    pub fn to_query(&self) -> String {
        self.0
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(n, v)| format!("{}={}", url_encode(n), url_encode(v)))
            .collect::<Vec<_>>()
            .join("&")
    }
}

/// The file a report made.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReportFile {
    /// what to call it when it's saved or shared, with the extension that says what it is
    /// (`expenses-2026-12.pdf`)
    pub name: String,
    /// its media type (`text/html; charset=utf-8`, `application/pdf`…)
    pub content_type: String,
    #[serde(with = "serde_bytes")]
    pub body: Vec<u8>,
}

impl ReportFile {
    pub fn new(name: &str, content_type: &str, body: impl Into<Vec<u8>>) -> ReportFile {
        ReportFile {
            name: name.into(),
            content_type: content_type.into(),
            body: body.into(),
        }
    }

    /// An HTML page, called `name` (`.html` is added if it doesn't end with it).
    pub fn html(name: &str, page: impl Into<String>) -> ReportFile {
        Self::new(
            &with_extension(name, "html"),
            "text/html; charset=utf-8",
            page.into(),
        )
    }

    pub fn text(name: &str, text: impl Into<String>) -> ReportFile {
        Self::new(
            &with_extension(name, "txt"),
            "text/plain; charset=utf-8",
            text.into(),
        )
    }

    pub fn csv(name: &str, csv: impl Into<String>) -> ReportFile {
        Self::new(
            &with_extension(name, "csv"),
            "text/csv; charset=utf-8",
            csv.into(),
        )
    }

    pub fn pdf(name: &str, pdf: impl Into<Vec<u8>>) -> ReportFile {
        Self::new(&with_extension(name, "pdf"), "application/pdf", pdf)
    }

    /// Its name, safe to put in a header or a path: no quotes, slashes nor control characters.
    pub fn safe_name(&self) -> String {
        let name: String = self
            .name
            .chars()
            .map(|c| match c {
                '"' | '\\' | '/' | ':' => '_',
                c if c.is_control() => '_',
                c => c,
            })
            .collect();
        match name.trim_matches('.') {
            "" => "report".into(),
            name => name.into(),
        }
    }
}

fn with_extension(name: &str, extension: &str) -> String {
    if name.ends_with(&format!(".{extension}")) {
        name.into()
    } else {
        format!("{name}.{extension}")
    }
}

/// Which entries a report wants: those that happened at `since <= when < until` (seconds since
/// the unix epoch), of the given kinds (any if empty), in the order they're applied in. With a
/// `limit`, the oldest ones if `since` is given, the newest ones otherwise. Deleted entries
/// aren't there.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EntriesQuery {
    pub since: Option<u64>,
    pub until: Option<u64>,
    pub limit: Option<usize>,
    pub kinds: Vec<String>,
}

/// The entries the host answers an [`EntriesQuery`] with: their versions in effect, without
/// signatures.
pub type Entries = Vec<Entry>;

/// The pairs of a URL's query string, decoded, in order.
pub fn query_pairs(query: &str) -> Vec<(String, String)> {
    query
        .trim_start_matches('?')
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            (url_decode(name), url_decode(value))
        })
        .collect()
}

fn url_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => decoded.push(b' '),
            b'%' => {
                let hex = |at: usize| bytes.get(at).and_then(|b| (*b as char).to_digit(16));
                match (hex(i + 1), hex(i + 2)) {
                    (Some(high), Some(low)) => {
                        decoded.push((high * 16 + low) as u8);
                        i += 2;
                    }
                    _ => decoded.push(b'%'),
                }
            }
            byte => decoded.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn url_encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b => format!("%{b:02X}"),
        })
        .collect()
}

pub fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// A page asking for a report's parameters, headed `title`, with what's given in `values`
/// filled in: sending it asks for the report again, at the same address, with them in its query
/// string.
pub fn form_page(title: &str, params: &[Param], values: &Params) -> String {
    let fields: String = params
        .iter()
        .map(|param| {
            let value = values
                .get(&param.name)
                .map(str::to_string)
                .or_else(|| param.default.clone())
                .unwrap_or_default();
            let name = escape_html(&param.name);
            let required = if param.required { " required" } else { "" };
            let input = match param.kind {
                ParamKind::Choice => {
                    let blank = if param.required {
                        String::new()
                    } else {
                        "<option value=\"\"></option>".into()
                    };
                    let options: String = param
                        .choices
                        .iter()
                        .map(|c| {
                            let selected = if c.value == value { " selected" } else { "" };
                            format!(
                                "<option value=\"{}\"{selected}>{}</option>",
                                escape_html(&c.value),
                                escape_html(c.shown())
                            )
                        })
                        .collect();
                    format!("<select name=\"{name}\"{required}>{blank}{options}</select>")
                }
                kind => {
                    let kind = match kind {
                        ParamKind::Number => "number\" step=\"any",
                        ParamKind::Date => "date",
                        ParamKind::Month => "month",
                        _ => "text",
                    };
                    format!(
                        "<input type=\"{kind}\" name=\"{name}\" value=\"{}\"{required}>",
                        escape_html(&value)
                    )
                }
            };
            format!(
                "<label>{}{}{input}</label>",
                escape_html(param.shown()),
                if param.required {
                    ""
                } else {
                    " <small>(optional)</small>"
                }
            )
        })
        .collect();
    format!(
        "<!doctype html><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <title>{title}</title>\
         <style>body{{font-family:system-ui,sans-serif;max-width:32rem;margin:2rem auto;\
         padding:0 1rem}}label{{display:block;margin:0 0 1rem}}input,select{{display:block;\
         width:100%;box-sizing:border-box;margin-top:.25rem;padding:.4rem;font:inherit}}\
         button{{padding:.5rem 1rem;font:inherit}}\
         @media (prefers-color-scheme:dark){{body{{background:#111;color:#eee}}}}</style>\
         <h1>{title}</h1><form method=\"get\">{fields}<button>Show it</button></form>",
        title = escape_html(title)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_strings_are_parameters() {
        let params = Params::from_query("?month=2026-12&note=caf%C3%A9+bar&month=2027-01&empty=");
        assert_eq!(params.get("month"), Some("2026-12"));
        assert_eq!(params.get("note"), Some("café bar"));
        assert_eq!(params.get("empty"), None);
        assert_eq!(
            Params::from_query(&params.to_query()).get("note"),
            Some("café bar")
        );

        let wanted = [
            Param::month("month").required(),
            Param::choice("format", ["html", "pdf"]).default("html"),
            Param::text("title"),
        ];
        assert!(params.missing(&wanted).is_empty());
        let none = Params::default();
        assert_eq!(none.missing(&wanted), vec![&wanted[0]]);
        assert_eq!(none.with_defaults(&wanted).get("format"), Some("html"));
        assert_eq!(url_decode("100%"), "100%");
        assert_eq!(url_decode("%4"), "%4");
    }
}
