//! A ledger as text made to be read, like a journal, in a few files:
//!
//! - the ledger itself: who's in it, which files its entries are in, the sources of its programs,
//!   and at the end what only a peer reads (every config it had, which files its modules are);
//! - its entries, each with its edits under it, [`PART`] in each file, by when they were written:
//!   new ones only change the last file. Each is named by its number and the hash of what it
//!   has, so one that's kept already needn't be again;
//! - for each of those, the signatures of its entries' versions, in the same order.
//!
//! ```text
//! almanac ledger, format 4
//! id    a16b…
//! name  "Trip"
//! rule  "true"
//!
//! == people
//! ana  leader  3739…
//!
//! == entries
//! 00001-5d41…  5000
//! 00002-9b74…  1
//! ```
//!
//! ```text
//! almanac entries, format 4
//!
//! 2026-12-24 10:30:13  expense  #000083df  by ana
//!   amount   1000
//!   paid_by  "ana"
//!   edited 2026-12-24 12:15:02 #00000a41 by ana
//!     expense
//!     amount   310
//!   deleted 2026-12-25 09:00:00 #0000c3f0 by ana
//! ```
//!
//! - A time (UTC) and the `#…` near it are an id. An entry published at another time than it
//!   happened says when: `written <time> #…`.
//! - Values are JSON, or `msgpack:<base64>` where JSON would lose something. Names are as they
//!   are, or JSON strings if they have spaces or could be taken for something else.
//! - What a value refers to, as the ledger's schema named it when the file was written, comes
//!   after it in parentheses, inside lists and maps too: `{"item": 3 (Olive oil), "n": 2}`. It's
//!   skipped when it's read, and isn't in the file's hash.
//! - With the files it names, it has all another peer needs to hold the ledger, which is checked
//!   when it's read as what comes from peers is. Its state isn't there: it's built again from the
//!   entries.

use almanac::{
    Config, LedgerId, Lineage, ModuleHash, Modules, ReadTxn, SignedConfig, Store, Table, ViewError,
    ViewSession,
};
use almanac_common::{
    entry::{Entry, EntryId, PeerPrefix, Signature, StoredEntry, from_hex, to_hex},
    rmp_json::rmp_value_to_json_value,
    schema::{LabelRequest, PathKey},
};
use almanac_node::{Ledger, Library};
use anyhow::{Context, anyhow, bail, ensure};
use base64::{Engine, prelude::BASE64_STANDARD};
use chrono::{DateTime, NaiveDateTime};
use serde_json::Value;
use std::{
    collections::HashMap, io::Write, iter::Peekable, ops::ControlFlow, str::Split, sync::Arc,
};

/// How many entries are in each file.
pub const PART: usize = 5000;
const TITLE: &str = "almanac ledger, format 4";
const ENTRIES_TITLE: &str = "almanac entries, format 4";
const SIGNATURES_TITLE: &str = "almanac signatures, format 4";
const END: &str = "== end";
const TIME: &str = "%Y-%m-%d %H:%M:%S";
const MSGPACK: &str = "msgpack:";
/// the bits of an id after its seconds
const REST_BITS: u32 = EntryId::COUNTER_BITS + EntryId::RANDOM_BITS;
/// how many references the schema names in a call, which has a limit of fuel
const LABELS_PER_CALL: usize = 256;

type Key = [u8; 32];
/// What the references in an entry are called, by the value they're in and where in it.
type Labels = HashMap<(usize, Vec<PathKey>), String>;

/// What the file of a module is called.
pub fn file_name(hash: &ModuleHash) -> String {
    format!("{hash}.wasm")
}

/// A ledger as it was at some moment, to be written.
pub struct Journal {
    id: LedgerId,
    lineage: Lineage,
    modules: Arc<Modules>,
    people: Vec<(Key, String)>,
    names: HashMap<Key, String>,
    parts: Vec<Part>,
}

/// The entries of a file.
struct Part {
    name: String,
    /// their versions, by id and then oldest first
    versions: Vec<Entry>,
    /// how many they are
    entries: usize,
}

impl Journal {
    /// `ledger` as it is now, with up to `size` entries in each file.
    pub fn of<S: Store>(ledger: &Ledger<S>, size: usize) -> anyhow::Result<Journal> {
        let env = ledger.env();
        let lineage = env.lineage().clone();
        let modules = ledger.modules();
        let db = env.shared_db();
        let txn = db.read()?;
        drop(env);

        let mut versions = Vec::new();
        let mut failed = None;
        txn.visit(Table::Log, &[], &mut |_, bytes| {
            match rmp_serde::from_slice::<StoredEntry>(bytes) {
                Ok(stored) => versions.push(stored.entry),
                Err(err) => failed = Some(err),
            }
            match failed {
                None => ControlFlow::Continue(()),
                Some(_) => ControlFlow::Break(()),
            }
        })?;
        drop(txn);
        if let Some(err) = failed {
            return Err(err.into());
        }
        versions.sort_by_cached_key(|e| (e.id, e.version_key()));
        let people = people(&lineage, &versions)?;

        let mut entries: Vec<Vec<Entry>> = Vec::new();
        for version in versions {
            match entries.last_mut() {
                Some(entry) if entry[0].id == version.id => entry.push(version),
                _ => entries.push(vec![version]),
            }
        }
        entries.sort_by_key(|versions| (versions[0].version, versions[0].id));
        let mut journal = Journal {
            id: ledger.id,
            lineage,
            modules,
            names: people.iter().cloned().collect(),
            people,
            parts: Vec::new(),
        };
        let mut entries = entries.into_iter();
        loop {
            let mut part: Vec<Vec<Entry>> = entries.by_ref().take(size.max(1)).collect();
            if part.is_empty() {
                return Ok(journal);
            }
            part.sort_by_key(|versions| versions[0].id);
            let mut part = Part {
                name: String::new(),
                entries: part.len(),
                versions: part.into_iter().flatten().collect(),
            };
            let mut has = Vec::new();
            journal.write_part(&part, &vec![Labels::new(); part.versions.len()], &mut has)?;
            write_signatures(&part, &mut has)?;
            let hash = ModuleHash::of(&has).to_hex();
            part.name = format!("{:05}-{}", journal.parts.len() + 1, &hash[..32]);
            journal.parts.push(part);
        }
    }

    /// What the files of its entries are called.
    pub fn parts(&self) -> impl Iterator<Item = &str> {
        self.parts.iter().map(|part| part.name.as_str())
    }

    /// Writes the `n`th file of entries, with what `ledger`'s schema calls what they refer to.
    pub fn write_entries<S: Store>(
        &self,
        n: usize,
        ledger: &Ledger<S>,
        out: &mut impl Write,
    ) -> anyhow::Result<()> {
        let part = &self.parts[n];
        let mut labels = vec![Labels::new(); part.versions.len()];
        let schema = ledger.env().schema_session();
        let labelled = (schema.map_err(ViewError::from)).and_then(|schema| {
            schema.map_or(Ok(()), |mut s| label(&mut s, &part.versions, &mut labels))
        });
        if let Err(err) = labelled {
            eprintln!("{}: some references are left without names: {err}", self.id);
        }
        self.write_part(part, &labels, out)
    }

    /// Writes the signatures of the `n`th file of entries.
    pub fn write_signatures(&self, n: usize, out: &mut impl Write) -> anyhow::Result<()> {
        write_signatures(&self.parts[n], out)
    }

    fn write_part(
        &self,
        part: &Part,
        mut labels: &[Labels],
        out: &mut impl Write,
    ) -> anyhow::Result<()> {
        writeln!(out, "{ENTRIES_TITLE}")?;
        for versions in part.versions.chunk_by(|a, b| a.id == b.id) {
            let (theirs, rest) = labels.split_at(versions.len());
            labels = rest;
            writeln!(out)?;
            write_entry(versions, theirs, &self.names, out)?;
        }
        writeln!(out, "\n{END}")?;
        Ok(())
    }

    /// Writes the ledger, but for its entries. Returns the modules it names, which are to be kept
    /// as files.
    pub fn write_ledger(&self, out: &mut impl Write) -> anyhow::Result<Modules> {
        let config = self.lineage.config();
        writeln!(out, "{TITLE}")?;
        writeln!(out, "id    {}", self.id)?;
        writeln!(out, "name  {}", json(&config.name))?;
        writeln!(out, "rule  {}", json(&config.rule))?;

        writeln!(out, "\n== people")?;
        let width = widest(self.people.iter().map(|(_, name)| name.as_str()));
        for (key, name) in &self.people {
            let role = config.role_of(key).map_or("former", |r| r.as_str());
            writeln!(out, "{name:width$}  {role:6}  {}", to_hex(key))?;
        }

        writeln!(out, "\n== entries")?;
        for part in &self.parts {
            writeln!(out, "{}  {}", part.name, part.entries)?;
        }

        for source in &config.sources {
            let bytes = module(&self.modules, &source.text)?;
            if let Ok(text) = std::str::from_utf8(bytes) {
                writeln!(out, "\n== source {}", word(&source.file))?;
                for line in text.split('\n') {
                    writeln!(out, "  {line}")?;
                }
            }
        }

        writeln!(out, "\n== configs")?;
        for signed in &self.lineage.configs {
            let mut config = serde_json::to_value(&signed.config)?;
            bytes_to_hex(&mut config);
            writeln!(out, "{} {config}", to_hex(&signed.signature))?;
        }

        writeln!(out, "\n== modules")?;
        let mut files = Modules::new();
        for (name, hash) in named(config) {
            let bytes = module(&self.modules, &hash)?;
            let source = config.sources.iter().any(|s| s.text == hash);
            if source && std::str::from_utf8(bytes).is_ok() {
                continue;
            }
            writeln!(out, "{}  {}", word(&name), file_name(&hash))?;
            files.insert(hash, bytes.clone());
        }
        writeln!(out, "\n{END}")?;
        Ok(files)
    }
}

fn write_signatures(part: &Part, out: &mut impl Write) -> anyhow::Result<()> {
    writeln!(out, "{SIGNATURES_TITLE}")?;
    for entry in &part.versions {
        let signature = BASE64_STANDARD.encode(signature(entry)?.bytes);
        writeln!(out, "{} {} {signature}", entry.id, entry.version)?;
    }
    writeln!(out, "{END}")?;
    Ok(())
}

fn module<'a>(modules: &'a Modules, hash: &ModuleHash) -> anyhow::Result<&'a Vec<u8>> {
    (modules.get(hash)).ok_or_else(|| anyhow!("module {hash} isn't here yet"))
}

/// What a config names by hash, each once, by a name for who reads it.
fn named(config: &Config) -> Vec<(String, ModuleHash)> {
    let mut all = vec![("state".to_string(), config.state)];
    all.extend(config.schema.map(|hash| ("schema".to_string(), hash)));
    all.extend((config.views.iter()).map(|m| (format!("view {}", m.name), m.module)));
    all.extend((config.reports.iter()).map(|m| (format!("report {}", m.name), m.module)));
    all.extend((config.sources.iter()).map(|s| (s.file.clone(), s.text)));
    let mut seen = Vec::new();
    all.retain(|(_, hash)| {
        let new = !seen.contains(hash);
        seen.push(*hash);
        new
    });
    all
}

fn signature(entry: &Entry) -> anyhow::Result<&Signature> {
    (entry.signature.as_ref()).ok_or_else(|| anyhow!("entry {} isn't signed", entry.id))
}

/// The members, and then who else wrote entries, each by a name of one word that's only theirs.
fn people(lineage: &Lineage, entries: &[Entry]) -> anyhow::Result<Vec<(Key, String)>> {
    let mut keys: Vec<Key> = lineage.config().members.iter().map(|m| m.key).collect();
    let mut former = std::collections::BTreeSet::new();
    for entry in entries {
        former.insert(signature(entry)?.key);
    }
    former.retain(|key| !keys.contains(key));
    keys.extend(former);

    let mut taken = std::collections::HashSet::new();
    Ok((keys.into_iter())
        .map(|key| {
            let name = (lineage.configs.iter().rev())
                .find_map(|c| c.config.name_of(&key))
                .unwrap_or_default();
            let plain = |c: char| {
                if c.is_alphanumeric() || c == '_' {
                    c
                } else {
                    '-'
                }
            };
            let name: String = name.trim().chars().map(plain).collect();
            let name = match name.trim_matches('-') {
                "" => to_hex(&key[..4]),
                name => name.to_string(),
            };
            let mut unique = name.clone();
            let mut n = 2;
            while !taken.insert(unique.clone()) {
                unique = format!("{name}-{n}");
                n += 1;
            }
            (key, unique)
        })
        .collect())
}

/// Asks the schema what the references in `entries` are called.
fn label<S: Store>(
    session: &mut ViewSession<S>,
    entries: &[Entry],
    labels: &mut [Labels],
) -> Result<(), ViewError> {
    let schema = session.schema()?;
    let (mut places, mut requests) = (Vec::new(), Vec::new());
    for (n, entry) in entries.iter().enumerate() {
        for (i, (key, value)) in entry.values.iter().enumerate() {
            let Some(about) = schema.key(&entry.kind, key) else {
                continue;
            };
            for (path, value) in about.references(value) {
                places.push((n, i));
                requests.push(LabelRequest {
                    kind: entry.kind.clone(),
                    entry: Some(entry.id),
                    key: key.clone(),
                    path,
                    value: value.clone(),
                });
            }
        }
    }
    let calls = requests.chunks(LABELS_PER_CALL);
    for (places, requests) in places.chunks(LABELS_PER_CALL).zip(calls) {
        let named = session.labels(requests)?;
        for (((n, i), request), name) in places.iter().zip(requests).zip(named) {
            if let Some(name) = name {
                labels[*n].insert((*i, request.path.clone()), name);
            }
        }
    }
    Ok(())
}

/// Writes an entry, by its versions, oldest first.
fn write_entry(
    versions: &[Entry],
    labels: &[Labels],
    names: &HashMap<Key, String>,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let by = |entry: &Entry| anyhow::Ok(names[&signature(entry)?.key].clone());
    let first = &versions[0];
    let id = first.id;
    let (when, rest) = (time(id.secs()), rest(id));
    if first.void {
        writeln!(out, "{when}  {rest}")?;
    } else {
        let until = first.until.map(|t| format!(" until {}", time(t)));
        let until = until.unwrap_or_default();
        write!(
            out,
            "{when}{until}  {}  {rest}  by {}",
            word(&first.kind),
            by(first)?
        )?;
        if first.version != id {
            write!(out, "  written {}", stamp(first.version))?;
        }
        writeln!(out)?;
        write_values(first, &labels[0], "  ", out)?;
    }
    let edits = versions.iter().zip(labels).skip(usize::from(!first.void));
    for (version, labels) in edits {
        let what = if version.void { "deleted" } else { "edited" };
        writeln!(
            out,
            "  {what} {} by {}",
            stamp(version.version),
            by(version)?
        )?;
        if !version.void {
            write!(out, "    {}", word(&version.kind))?;
            if let Some(until) = version.until {
                write!(out, "  until {}", time(until))?;
            }
            writeln!(out)?;
            write_values(version, labels, "    ", out)?;
        }
    }
    Ok(())
}

fn write_values(
    entry: &Entry,
    labels: &Labels,
    indent: &str,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let keys: Vec<String> = entry.values.iter().map(|(key, _)| word(key)).collect();
    let width = widest(keys.iter().map(String::as_str));
    for (i, (key, (_, value))) in keys.iter().zip(&entry.values).enumerate() {
        let text = value_to_text(value, &|path| labels.get(&(i, path.to_vec())));
        writeln!(out, "{indent}{key:width$}  {text}")?;
    }
    Ok(())
}

fn widest<'a>(words: impl Iterator<Item = &'a str>) -> usize {
    words.map(|w| w.chars().count()).max().unwrap_or(0)
}

fn json(text: &str) -> String {
    Value::from(text).to_string()
}

/// `name` as it is if it can't be taken for anything else, or as a JSON string.
fn word(name: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/');
    match !name.is_empty()
        && name.chars().all(plain)
        && !["edited", "deleted", "until"].contains(&name)
    {
        true => name.to_string(),
        false => json(name),
    }
}

/// Seconds since the unix epoch as a date and a time, or `@<seconds>` past those ids have.
fn time(secs: u64) -> String {
    (i64::try_from(secs).ok())
        .filter(|_| secs <= EntryId::MAX_SECS)
        .and_then(|secs| DateTime::from_timestamp(secs, 0))
        .map_or_else(|| format!("@{secs}"), |t| t.format(TIME).to_string())
}

/// What an id has besides its seconds.
fn rest(id: EntryId) -> String {
    format!("#{:08x}", id.0 & ((1 << REST_BITS) - 1))
}

fn stamp(id: EntryId) -> String {
    format!("{} {}", time(id.secs()), rest(id))
}

fn encoded(value: &rmpv::Value) -> Vec<u8> {
    let mut bytes = Vec::new();
    rmpv::encode::write_value(&mut bytes, value).expect("writing to memory doesn't fail");
    bytes
}

/// `value`, with what `label` calls what's at each path in it.
fn value_to_text<'a>(
    value: &rmpv::Value,
    label: &impl Fn(&[PathKey]) -> Option<&'a String>,
) -> String {
    let bytes = encoded(value);
    let mut text = String::new();
    push_json(value, label, &mut Vec::new(), &mut text);
    if text_to_value(&text).is_ok_and(|read| encoded(&read) == bytes) {
        return text;
    }
    let mut text = format!("{MSGPACK}{}", BASE64_STANDARD.encode(bytes));
    push_label(label(&[]), &mut text);
    text
}

fn push_json<'a>(
    value: &rmpv::Value,
    label: &impl Fn(&[PathKey]) -> Option<&'a String>,
    at: &mut Vec<PathKey>,
    text: &mut String,
) {
    match value {
        rmpv::Value::Array(items) => {
            text.push('[');
            for (i, item) in items.iter().enumerate() {
                text.push_str(if i > 0 { ", " } else { "" });
                at.push(PathKey::Index(i as u64));
                push_json(item, label, at, text);
                at.pop();
            }
            text.push(']');
        }
        rmpv::Value::Map(map) => {
            text.push('{');
            for (i, (key, item)) in map.iter().enumerate() {
                text.push_str(if i > 0 { ", " } else { "" });
                text.push_str(&rmp_value_to_json_value(key).to_string());
                text.push_str(": ");
                at.push(PathKey::Key(key.as_str().unwrap_or_default().to_string()));
                push_json(item, label, at, text);
                at.pop();
            }
            text.push('}');
        }
        _ => text.push_str(&rmp_value_to_json_value(value).to_string()),
    }
    push_label(label(at), text);
}

/// Adds a label, in one line and with its parentheses in pairs, so it's clear where it ends.
fn push_label(label: Option<&String>, text: &mut String) {
    let Some(label) = label else { return };
    let mut label = label.replace(char::is_control, " ");
    let open = label.chars().try_fold(0u32, |open, c| match c {
        '(' => Some(open + 1),
        ')' => open.checked_sub(1),
        _ => Some(open),
    });
    if open != Some(0) {
        label = label.replace('(', "[").replace(')', "]");
    }
    text.push_str(&format!(" ({})", label.trim()));
}

fn without_labels(text: &str) -> anyhow::Result<String> {
    let mut kept = String::with_capacity(text.len());
    let (mut quoted, mut escaped, mut open) = (false, false, 0);
    for c in text.chars() {
        match c {
            '(' if !quoted => open += 1,
            ')' if open > 0 => open -= 1,
            _ if open > 0 => {}
            _ => {
                kept.push(c);
                quoted ^= c == '"' && !escaped;
                escaped = quoted && c == '\\' && !escaped;
            }
        }
    }
    ensure!(open == 0, "a label doesn't end");
    Ok(kept)
}

fn text_to_value(text: &str) -> anyhow::Result<rmpv::Value> {
    let text = without_labels(text)?;
    if let Some(base64) = text.strip_prefix(MSGPACK) {
        let bytes = BASE64_STANDARD.decode(base64.trim_end())?;
        return Ok(rmpv::decode::read_value(&mut bytes.as_slice())?);
    }
    Ok(serde_json::from_str(&text)?)
}

/// A ledger, as its text has it.
pub struct Saved {
    id: LedgerId,
    lineage: Lineage,
    people: HashMap<String, Key>,
    modules: Modules,
    entries: Vec<Entry>,
    files: Vec<ModuleHash>,
    /// the files of its entries, with how many each has
    parts: Vec<(String, usize)>,
    /// how many of them were given
    given: usize,
}

impl Saved {
    /// The modules that are files besides the text, to be given with [`Self::add_file`].
    pub fn files(&self) -> &[ModuleHash] {
        &self.files
    }

    pub fn add_file(&mut self, bytes: Vec<u8>) {
        self.modules.insert(ModuleHash::of(&bytes), bytes);
    }

    /// The files its entries are in, to be given with [`Self::add_entries`], in order.
    pub fn parts(&self) -> Vec<String> {
        self.parts.iter().map(|(name, _)| name.clone()).collect()
    }

    /// Adds the next file of entries, and that of their signatures.
    pub fn add_entries(&mut self, entries: &str, signatures: &str) -> anyhow::Result<()> {
        let (name, count) = self.parts.get(self.given).context("there are no more")?;
        let people = &self.people;
        let mut versions = whole(entries, |lines| read_entries(lines, people))
            .with_context(|| format!("the entries of {name}"))?;
        ensure!(
            versions.chunk_by(|a, b| a.id == b.id).count() == *count,
            "{name} doesn't have the {count} entries it should"
        );
        whole(signatures, |lines| read_signatures(lines, &mut versions))
            .with_context(|| format!("the signatures of {name}"))?;
        self.entries.extend(versions);
        self.given += 1;
        Ok(())
    }
}

/// The words of a line.
struct Words<'a>(&'a str);

impl<'a> Words<'a> {
    fn rest(&mut self) -> &'a str {
        self.0 = self.0.trim_start_matches(' ');
        self.0
    }

    fn next(&mut self) -> anyhow::Result<String> {
        let rest = self.rest();
        ensure!(!rest.is_empty(), "something is missing");
        if rest.starts_with('"') {
            let mut read = serde_json::Deserializer::from_str(rest).into_iter::<String>();
            let word = read.next().context("something is missing")??;
            self.0 = &rest[read.byte_offset()..];
            return Ok(word);
        }
        let (word, rest) = rest.split_at(rest.find(' ').unwrap_or(rest.len()));
        self.0 = rest;
        Ok(word.to_string())
    }

    /// Goes past `word`, if it's what's next.
    fn skip(&mut self, word: &str) -> bool {
        match self.rest().strip_prefix(word) {
            Some(rest) if rest.is_empty() || rest.starts_with(' ') => {
                self.0 = rest;
                true
            }
            _ => false,
        }
    }

    fn time(&mut self) -> anyhow::Result<u64> {
        let date = self.next()?;
        if let Some(secs) = date.strip_prefix('@') {
            return Ok(secs.parse()?);
        }
        let time = format!("{date} {}", self.next()?);
        let time = NaiveDateTime::parse_from_str(&time, TIME).with_context(|| time.clone())?;
        Ok(time.and_utc().timestamp().try_into()?)
    }

    fn id(&mut self, secs: u64) -> anyhow::Result<EntryId> {
        let word = self.next()?;
        let rest = (word.strip_prefix('#'))
            .and_then(|hex| u64::from_str_radix(hex, 16).ok())
            .filter(|rest| rest >> REST_BITS == 0 && secs <= EntryId::MAX_SECS)
            .ok_or_else(|| anyhow!("{word} isn't the rest of an id"))?;
        Ok(EntryId(secs << REST_BITS | rest))
    }

    fn stamp(&mut self) -> anyhow::Result<EntryId> {
        let secs = self.time()?;
        self.id(secs)
    }

    fn until(&mut self) -> anyhow::Result<Option<u64>> {
        self.skip("until").then(|| self.time()).transpose()
    }

    fn by(&mut self, people: &HashMap<String, Key>) -> anyhow::Result<Key> {
        ensure!(self.skip("by"), "it doesn't say by who");
        let name = self.next()?;
        (people.get(&name).copied()).ok_or_else(|| anyhow!("{name} isn't one of its people"))
    }

    fn end(&mut self) -> anyhow::Result<()> {
        ensure!(self.rest().is_empty(), "what's {:?}?", self.0);
        Ok(())
    }
}

/// The lines of a text, counted.
struct Lines<'a> {
    lines: Peekable<Split<'a, char>>,
    at: usize,
}

impl<'a> Lines<'a> {
    fn next(&mut self) -> anyhow::Result<&'a str> {
        self.at += 1;
        self.lines.next().context("it was cut short")
    }

    /// The next line of the section, past empty ones, unless it ends.
    fn inside(&mut self) -> anyhow::Result<Option<&'a str>> {
        while self.lines.next_if_eq(&"").is_some() {
            self.at += 1;
        }
        match self.lines.peek().context("it was cut short")? {
            line if line.starts_with("== ") => Ok(None),
            _ => self.next().map(Some),
        }
    }

    /// The next line without `indent`, if it has it.
    fn under(&mut self, indent: &str) -> Option<&'a str> {
        let line = self.lines.peek()?.strip_prefix(indent)?;
        self.lines.next();
        self.at += 1;
        Some(line)
    }
}

/// What `read` reads from `text`, all of it.
fn whole<T>(text: &str, read: impl FnOnce(&mut Lines) -> anyhow::Result<T>) -> anyhow::Result<T> {
    let mut lines = Lines {
        lines: text.split('\n').peekable(),
        at: 0,
    };
    let read = read(&mut lines);
    read.with_context(|| format!("line {}", lines.at))
}

pub fn read_ledger(text: &str) -> anyhow::Result<Saved> {
    whole(text, read)
}

fn read_entries(lines: &mut Lines, people: &HashMap<String, Key>) -> anyhow::Result<Vec<Entry>> {
    ensure!(
        lines.next()? == ENTRIES_TITLE,
        "they aren't entries, in a format known here"
    );
    let mut entries = Vec::new();
    while let Some(line) = lines.inside()? {
        read_entry(line, lines, people, &mut entries)?;
    }
    ensure!(lines.next()? == END, "it should end");
    Ok(entries)
}

fn read_signatures(lines: &mut Lines, entries: &mut [Entry]) -> anyhow::Result<()> {
    ensure!(
        lines.next()? == SIGNATURES_TITLE,
        "they aren't signatures, in a format known here"
    );
    for entry in entries {
        let mut words = Words(lines.inside()?.context("some are missing")?);
        let of = (words.next()?.parse()?, words.next()?.parse()?);
        ensure!(
            (entry.id, entry.version) == of,
            "it isn't of the next version in the entries"
        );
        let signature = entry.signature.as_mut().context("no author")?;
        signature.bytes = fixed(BASE64_STANDARD.decode(words.next()?).ok())?;
    }
    ensure!(lines.inside()?.is_none(), "it isn't of any entry");
    ensure!(lines.next()? == END, "it should end");
    Ok(())
}

fn read(lines: &mut Lines) -> anyhow::Result<Saved> {
    ensure!(
        lines.next()? == TITLE,
        "it isn't a ledger, in a format known here"
    );
    let mut id = None;
    while let Some(line) = lines.inside()? {
        if let Some(hex) = line.strip_prefix("id ") {
            id = Some(hex.parse()?);
        }
    }
    let mut people = HashMap::new();
    let (mut configs, mut modules) = (Vec::new(), Modules::new());
    let (mut parts, mut files) = (Vec::new(), Vec::new());
    loop {
        let title = lines.next()?;
        if title == END {
            break;
        }
        let mut words = Words(
            title
                .strip_prefix("== ")
                .context("a section should start")?,
        );
        match words.next()?.as_str() {
            "people" => {
                while let Some(line) = lines.inside()? {
                    let mut words = Words(line);
                    let (name, _role) = (words.next()?, words.next()?);
                    people.insert(name, fixed(from_hex(&words.next()?))?);
                }
            }
            "entries" => {
                while let Some(line) = lines.inside()? {
                    let mut words = Words(line);
                    parts.push((words.next()?, words.next()?.parse()?));
                }
            }
            "source" => {
                let mut text = Vec::new();
                while let Some(line) = lines.under("  ") {
                    text.push(line);
                }
                let bytes = text.join("\n").into_bytes();
                modules.insert(ModuleHash::of(&bytes), bytes);
                ensure!(lines.inside()?.is_none(), "it isn't part of the source");
            }
            "configs" => {
                while let Some(line) = lines.inside()? {
                    let (signature, config) = line.split_once(' ').context("no config")?;
                    let mut config = serde_json::from_str(config)?;
                    hex_to_bytes(&mut config)?;
                    configs.push(SignedConfig {
                        config: serde_json::from_value(config)?,
                        signature: fixed(from_hex(signature))?,
                    });
                }
            }
            "modules" => {
                while let Some(line) = lines.inside()? {
                    let mut words = Words(line);
                    let (_name, file) = (words.next()?, words.next()?);
                    let hash = file.strip_suffix(".wasm").context("it isn't a module")?;
                    files.push(hash.parse()?);
                }
            }
            other => bail!("there's no section {other} in this format"),
        }
    }
    Ok(Saved {
        id: id.context("it doesn't say its id")?,
        lineage: Lineage { configs },
        people,
        modules,
        entries: Vec::new(),
        files,
        parts,
        given: 0,
    })
}

fn read_entry(
    line: &str,
    lines: &mut Lines,
    people: &HashMap<String, Key>,
    entries: &mut Vec<Entry>,
) -> anyhow::Result<()> {
    let version = |id, version, until, kind, key: Key, void| Entry {
        id,
        version,
        author: PeerPrefix::of(&key),
        kind,
        values: Vec::new(),
        void,
        signature: Some(Signature {
            key,
            bytes: [0; 64],
        }),
        until,
    };
    let mut words = Words(line);
    let secs = words.time()?;
    let until = words.until()?;
    let id = if words.rest().starts_with('#') {
        words.id(secs)?
    } else {
        let kind = words.next()?;
        let id = words.id(secs)?;
        let key = words.by(people)?;
        let written = match words.skip("written") {
            true => words.stamp()?,
            false => id,
        };
        let mut first = version(id, written, until, kind, key, false);
        read_values(&mut first, "  ", lines)?;
        entries.push(first);
        id
    };
    words.end()?;
    while let Some(line) = lines.under("  ") {
        let mut words = Words(line);
        let void = words.skip("deleted");
        ensure!(void || words.skip("edited"), "it isn't part of an entry");
        let at = words.stamp()?;
        let key = words.by(people)?;
        words.end()?;
        let mut next = version(id, at, None, String::new(), key, void);
        if !void {
            let mut words = Words(lines.under("    ").context("the edit has no kind")?);
            next.kind = words.next()?;
            next.until = words.until()?;
            words.end()?;
            read_values(&mut next, "    ", lines)?;
        }
        entries.push(next);
    }
    Ok(())
}

fn read_values(entry: &mut Entry, indent: &str, lines: &mut Lines) -> anyhow::Result<()> {
    let ends = |line: &str| {
        let line = line.strip_prefix(indent);
        line.is_none_or(|l| l.starts_with("edited ") || l.starts_with("deleted "))
    };
    while lines.lines.peek().is_some_and(|line| !ends(line)) {
        let mut words = Words(lines.next()?);
        let key = words.next()?;
        entry.values.push((key, text_to_value(words.rest())?));
    }
    Ok(())
}

/// Puts a ledger in `library`, checking it as if it came from a peer. Returns how many of its
/// versions weren't let in.
pub fn restore_ledger<S: Store + Send + 'static>(
    library: &Library<S>,
    saved: Saved,
) -> anyhow::Result<usize> {
    let is = saved.lineage.configs.first().map(|c| c.config.ledger);
    ensure!(
        is == Some(saved.id),
        "its configs aren't of the ledger it says"
    );
    if let Some(hash) = (saved.files.iter()).find(|h| !saved.modules.contains_key(h)) {
        bail!("{} is missing", file_name(hash));
    }
    ensure!(
        saved.given == saved.parts.len(),
        "some of its entries are missing"
    );
    let mut entries = saved.entries;
    entries.sort_by_cached_key(|e| (e.id, e.version_key()));
    let ledger = library.join(saved.lineage, saved.modules)?;
    let restored = (|| {
        let mut env = ledger.env();
        let (from, total) = (env.peer(), entries.len());
        // what was made before the cutoff first, to settle against it, as syncing does
        let mut stored = env.store_log(entries.clone(), from, true)?.len();
        env.settle_without(&[])?;
        stored += env.store_log(entries, from, false)?.len();
        env.catch_up()?;
        anyhow::Ok(total - stored)
    })();
    drop(ledger);
    if restored.is_err() {
        library.remove(&saved.id).ok();
    }
    restored
}

/// The fields of configs that are bytes, which JSON would have as lists of numbers.
const BYTES: &[&str] = &[
    "ledger",
    "seed",
    "parent",
    "signer",
    "state",
    "module",
    "schema",
    "key",
    "text",
    "fingerprint",
];

fn bytes_to_hex(json: &mut Value) {
    match json {
        Value::Object(map) => {
            for (name, value) in map {
                let bytes = match value {
                    Value::Array(_) if BYTES.contains(&name.as_str()) => {
                        serde_json::from_value::<Vec<u8>>(value.clone()).ok()
                    }
                    _ => None,
                };
                match bytes {
                    Some(bytes) => *value = to_hex(&bytes).into(),
                    None => bytes_to_hex(value),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(bytes_to_hex),
        _ => {}
    }
}

fn hex_to_bytes(json: &mut Value) -> anyhow::Result<()> {
    match json {
        Value::Object(map) => {
            for (name, value) in map {
                match value {
                    Value::String(hex) if BYTES.contains(&name.as_str()) => {
                        let bytes = from_hex(hex).ok_or_else(|| anyhow!("{name} isn't hex"))?;
                        *value = bytes.into();
                    }
                    _ => hex_to_bytes(value)?,
                }
            }
        }
        Value::Array(items) => items.iter_mut().try_for_each(hex_to_bytes)?,
        _ => {}
    }
    Ok(())
}

fn fixed<const N: usize>(bytes: Option<Vec<u8>>) -> anyhow::Result<[u8; N]> {
    (bytes.and_then(|bytes| bytes.try_into().ok()))
        .ok_or_else(|| anyhow!("{N} encoded bytes are expected"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use almanac::{Author, Member, MemberRole, RedbStore, Source, testing::COUNTER_WAT};
    use rmpv::Value as V;
    use std::path::Path;

    /// A ledger's files: itself, its entries with their signatures, and its modules.
    #[derive(Debug, PartialEq)]
    struct Texts {
        ledger: String,
        parts: Vec<(String, String)>,
        files: Modules,
    }

    fn write(ledger: &Ledger<RedbStore>, size: usize) -> Texts {
        let text = |write: &mut dyn FnMut(&mut Vec<u8>)| {
            let mut out = Vec::new();
            write(&mut out);
            String::from_utf8(out).unwrap()
        };
        let journal = Journal::of(ledger, size).unwrap();
        let mut files = Modules::new();
        Texts {
            ledger: text(&mut |out| files = journal.write_ledger(out).unwrap()),
            parts: (0..journal.parts().count())
                .map(|n| {
                    (
                        text(&mut |out| journal.write_entries(n, ledger, out).unwrap()),
                        text(&mut |out| journal.write_signatures(n, out).unwrap()),
                    )
                })
                .collect(),
            files,
        }
    }

    fn read_all(texts: &Texts) -> Saved {
        let mut saved = read_ledger(&texts.ledger).unwrap();
        assert_eq!(saved.files().len(), texts.files.len());
        assert_eq!(saved.parts().len(), texts.parts.len());
        texts.files.values().for_each(|f| saved.add_file(f.clone()));
        for (entries, signatures) in &texts.parts {
            saved.add_entries(entries, signatures).unwrap();
        }
        saved
    }

    #[test]
    fn values_come_back_as_they_were() {
        let map = |keys: &[&str]| V::Map(keys.iter().map(|k| ((*k).into(), 1.into())).collect());
        let deep = (0..200).fold(V::Nil, |inside, _| V::Array(vec![inside]));
        for (value, plain) in [
            (V::Nil, true),
            (V::from(u64::MAX), true),
            (V::from(-3), true),
            (V::from("msgpack:wA=="), true),
            (V::from("a\nb"), true),
            (V::F64(0.1 + 0.2), true),
            (V::F64(1.0), true),
            (V::F64(f64::NAN), false),
            (V::F32(0.1), false),
            (V::Binary(vec![0, 255]), false),
            (V::Ext(1, vec![2]), false),
            (map(&["a", "b"]), true),
            (map(&["b", "a"]), true),
            (V::Map(vec![(1.into(), 2.into())]), false),
            (deep, false),
        ] {
            for label in ["", "a (b) \"c", "a)\n(b", "((", "\\"].map(String::from) {
                let text = value_to_text(&value, &|_| Some(&label));
                assert_eq!(!text.starts_with(MSGPACK), plain, "{value}");
                assert!(!text.contains('\n'));
                assert_eq!(encoded(&text_to_value(&text).unwrap()), encoded(&value));
            }
        }
    }

    #[test]
    fn references_are_written_with_their_labels() {
        let dirs = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let open = |dir: &Path| {
            Library::<RedbStore>::open(dir, Author::from_secret([1; 32]))
                .unwrap()
                .0
        };
        let (library, other) = (open(dirs.0.path()), open(dirs.1.path()));
        let schema = almanac_node::testing::schema("orders");
        let hash = ModuleHash::of(&schema);
        let ledger = library
            .found_with(
                "Orders",
                "ana",
                almanac_node::testing::state("orders"),
                Modules::from([(hash, schema)]),
                |c| c.schema = Some(hash),
            )
            .unwrap();

        let map = |of: Vec<(&str, V)>| V::Map(of.into_iter().map(|(k, v)| (k.into(), v)).collect());
        let line = |product: &str, n: u64| map(vec![("product", product.into()), ("n", n.into())]);
        let shipments = V::Array(vec![
            map(vec![
                ("to", map(vec![("country", "br".into())])),
                ("lines", V::Array(vec![line("oil", 2), line("salt", 1)])),
            ]),
            map(vec![
                ("to", map(vec![("country", "pt".into())])),
                ("lines", V::Array(vec![line("oil", 5)])),
            ]),
        ]);
        let order = {
            let mut env = ledger.env();
            let mut add = |kind: &str, values: Vec<(&str, V)>| {
                let values = values.into_iter().map(|(k, v)| (k.into(), v)).collect();
                env.add(kind.into(), values, None).unwrap().id
            };
            let named = |id: &str, name: &str| vec![("id", id.into()), ("name", name.into())];
            let of = |id, name, key, of: &str| [named(id, name), vec![(key, of.into())]].concat();
            add("country", named("pt", "Portugal"));
            add("country", named("br", "Brazil"));
            add("supplier", of("alto", "Sitio Alto", "country", "pt"));
            add("product", of("oil", "Oil", "supplier", "alto"));
            add("product", of("salt", "Salt :)", "supplier", "alto"));
            let order = add(
                "order",
                vec![("first", "oil".into()), ("shipments", shipments)],
            );
            // names are the ones things have now
            add("product", of("oil", "Olive oil", "supplier", "alto"));
            order
        };

        let mut texts = write(&ledger, PART);
        let text = texts.parts[0].0.clone();
        for line in [
            r#"  country  "pt" (Portugal)"#,
            r#"  supplier  "alto" (Sitio Alto, from Portugal)"#,
            r#"  first      "oil" (Olive oil (Sitio Alto, from Portugal))"#,
            concat!(
                r#"  shipments  [{"to": {"country": "br" (Brazil)}, "lines": ["#,
                r#"{"product": "oil" (Olive oil (Sitio Alto, from Portugal)), "n": 2}, "#,
                r#"{"product": "salt" (Salt :] [Sitio Alto, from Portugal]), "n": 1}]}, "#,
                r#"{"to": {"country": "pt" (Portugal)}, "lines": ["#,
                r#"{"product": "oil" (Olive oil (Sitio Alto, from Portugal)), "n": 5}]}]"#,
            ),
        ] {
            assert!(text.lines().any(|l| l == line), "{line}\n\n{text}");
        }

        // what labels say doesn't matter: signatures wouldn't be valid if any were kept
        let relabelled = text.replace("Olive oil (", "Lard (");
        assert_ne!(relabelled, text);
        texts.parts[0].0 = relabelled;
        assert_eq!(restore_ledger(&other, read_all(&texts)).unwrap(), 0);
        let restored = other.get(&ledger.id).unwrap();
        let ordered = |ledger: &Ledger<RedbStore>| {
            let history = ledger.env().history(order).unwrap();
            history.into_iter().map(|s| s.entry).collect::<Vec<_>>()
        };
        assert_eq!(ordered(&restored), ordered(&ledger));
        texts.parts[0].0 = text;
        assert_eq!(write(&restored, PART), texts);
    }

    #[test]
    fn ledgers_come_back_from_their_text() {
        let dirs = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let open = |dir: &Path, n| {
            Library::<RedbStore>::open(dir, Author::from_secret([n; 32]))
                .unwrap()
                .0
        };
        let (library, other) = (open(dirs.0.path(), 1), open(dirs.1.path(), 2));
        // it takes entries of up to 100 bytes
        let roomy = COUNTER_WAT.replace("(i32.const 100)", "(i32.const 5000)");
        let source = "fn a() {}\r\n\n== end\n  b";
        let text = ModuleHash::of(source.as_bytes());
        let ledger = library
            .found_with(
                "Shop \"1\"\n",
                "ana",
                roomy.into(),
                Modules::from([(text, source.into())]),
                |c| {
                    c.sources.push(Source {
                        file: "my state.rs".into(),
                        language: "rust".into(),
                        text,
                    });
                    c.members.push(Member {
                        key: Author::from_secret([2; 32]).public(),
                        name: "ana".into(),
                        role: MemberRole::Member,
                    });
                },
            )
            .unwrap();
        let odd = vec![
            ("photo".into(), V::Binary(vec![0, 159])),
            ("edited".into(), "x".into()),
            ("deleted".into(), 1.into()),
            ("until when\n".into(), "a\n  b".into()),
            ("".into(), V::F64(1.0)),
            ("#".into(), V::Nil),
            ("photo".into(), true.into()),
        ];
        let id = {
            let mut env = ledger.env();
            env.add("k".into(), odd.clone(), None).unwrap();
            env.add("until".into(), vec![], None).unwrap();
            let (far, day) = (Some(u64::MAX), Some(86_400));
            env.add_with_report("a day".into(), vec![], Some(0), far)
                .unwrap();
            let id = env.add("#k".into(), vec![], Some(10)).unwrap().id;
            env.edit(id, day, "until".into(), odd).unwrap();
            env.delete(id).unwrap();
            env.edit(id, None, "".into(), vec![]).unwrap();
            id
        };
        // a cutoff, and an entry on each side of it
        let rule = |c: &mut Config| c.rule = "author.leader".into();
        library
            .reconfigure(&ledger.id, rule, Modules::new())
            .unwrap();
        ledger.env().add("k".into(), vec![], None).unwrap();

        let texts = write(&ledger, 2);
        assert_eq!(texts.parts.len(), 3);
        let mut saved = read_ledger(&texts.ledger).unwrap();
        assert!(restore_ledger(&other, read_ledger(&texts.ledger).unwrap()).is_err());
        texts.files.values().for_each(|f| saved.add_file(f.clone()));
        assert!(restore_ledger(&other, saved).is_err());
        let left_out = restore_ledger(&other, read_all(&texts)).unwrap();
        assert_eq!(left_out, 0, "{texts:?}");
        let restored = other.get(&ledger.id).unwrap();
        assert_eq!(restored.lineage(), ledger.lineage());
        assert_eq!(restored.modules(), ledger.modules());
        assert!(restored.env().settled().unwrap());
        assert_eq!(restored.env().history(id).unwrap().len(), 4);
        assert_eq!(write(&restored, 2), texts);

        // cut anywhere, they aren't taken for whole ones
        let cuts = |text: &str| {
            let lines: Vec<String> = text.lines().map(String::from).collect();
            (0..lines.len()).map(move |n| lines[..n].join("\n"))
        };
        assert!(cuts(&texts.ledger).all(|cut| read_ledger(&cut).is_err()));
        let (entries, signatures) = &texts.parts[0];
        let empty = || read_ledger(&texts.ledger).unwrap();
        assert!(cuts(entries).all(|cut| empty().add_entries(&cut, signatures).is_err()));
        assert!(cuts(signatures).all(|cut| empty().add_entries(entries, &cut).is_err()));
    }

    #[test]
    fn new_entries_change_only_the_last_file() {
        let dir = tempfile::tempdir().unwrap();
        let author = Author::from_secret([1; 32]);
        let library = Library::<RedbStore>::open(dir.path(), author).unwrap().0;
        let ledger = library.found("Shop", "ana", COUNTER_WAT.into()).unwrap();
        let add = |when| {
            let mut env = ledger.env();
            env.add("k".into(), vec![], when).unwrap().id
        };
        let first = add(None);
        for _ in 0..4 {
            add(None);
        }
        let parts = || -> Vec<String> {
            let journal = Journal::of(&ledger, 2).unwrap();
            journal.parts().map(String::from).collect()
        };
        let before = parts();
        assert_eq!(before.len(), 3);
        // also those that happened before the others
        add(Some(10));
        add(Some(20));
        let after = parts();
        assert_eq!(after.len(), 4);
        assert_eq!(after[..2], before[..2]);
        assert_ne!(after[2], before[2]);
        // and an edit, that of the entry it's of
        ledger.env().edit(first, None, "k2".into(), vec![]).unwrap();
        let edited = parts();
        assert_ne!(edited[0], after[0]);
        assert_eq!(edited[1..], after[1..]);
    }
}
