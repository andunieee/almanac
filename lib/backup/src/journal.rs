//! A ledger as text made to be read, like a journal: who's in it and its entries first, each
//! with its edits under it, then the sources of its programs, and at the end what only a peer
//! reads (every config it had, its modules, and the signatures of the entries' versions):
//!
//! ```text
//! almanac ledger, format 2
//! id    a16b…
//! name  "Trip"
//! rule  "true"
//!
//! == people
//! ana  leader  3739…
//!
//! == entries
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
//! - It has all another peer needs to hold the ledger, which is checked when it's read as what
//!   comes from peers is. Its state isn't there: it's built again from the entries.

use almanac::{
    Config, LedgerId, Lineage, ModuleHash, Modules, ReadTxn, SignedConfig, Store, Table,
};
use almanac_common::{
    entry::{Entry, EntryId, PeerPrefix, Signature, StoredEntry, from_hex, to_hex},
    rmp_json::{json_value_to_rmp_value, rmp_value_to_json_value},
};
use almanac_node::{Ledger, Library};
use anyhow::{Context, anyhow, bail, ensure};
use base64::{Engine, prelude::BASE64_STANDARD};
use chrono::{DateTime, NaiveDateTime};
use serde_json::Value;
use std::{collections::HashMap, io::Write, iter::Peekable, ops::ControlFlow, str::Split};

const TITLE: &str = "almanac ledger, format 2";
const END: &str = "== end";
const TIME: &str = "%Y-%m-%d %H:%M:%S";
const MSGPACK: &str = "msgpack:";
/// the bits of an id after its seconds
const REST_BITS: u32 = EntryId::COUNTER_BITS + EntryId::RANDOM_BITS;
const BASE64_WIDTH: usize = 100;

type Key = [u8; 32];

pub fn write_ledger<S: Store>(ledger: &Ledger<S>, out: &mut impl Write) -> anyhow::Result<()> {
    let env = ledger.env();
    let lineage = env.lineage().clone();
    let modules = ledger.modules();
    let db = env.shared_db();
    let txn = db.read()?;
    drop(env);
    let config = lineage.config();

    let mut entries = Vec::new();
    let mut failed = None;
    txn.visit(Table::Log, &[], &mut |_, bytes| {
        match rmp_serde::from_slice::<StoredEntry>(bytes) {
            Ok(stored) => entries.push(stored.entry),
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
    entries.sort_by_cached_key(|e| (e.id, e.version_key()));

    writeln!(out, "{TITLE}")?;
    writeln!(out, "id    {}", ledger.id)?;
    writeln!(out, "name  {}", json(&config.name))?;
    writeln!(out, "rule  {}", json(&config.rule))?;

    let people = people(&lineage, &entries)?;
    writeln!(out, "\n== people")?;
    let width = widest(people.iter().map(|(_, name)| name.as_str()));
    for (key, name) in &people {
        let role = config.role_of(key).map_or("former", |r| r.as_str());
        writeln!(out, "{name:width$}  {role:6}  {}", to_hex(key))?;
    }

    writeln!(out, "\n== entries")?;
    let names: HashMap<Key, String> = people.into_iter().collect();
    for versions in entries.chunk_by(|a, b| a.id == b.id) {
        writeln!(out)?;
        write_entry(versions, &names, out)?;
    }

    for source in &config.sources {
        let bytes = module(&modules, &source.text)?;
        if let Ok(text) = std::str::from_utf8(bytes) {
            writeln!(out, "\n== source {}", word(&source.file))?;
            for line in text.split('\n') {
                writeln!(out, "  {line}")?;
            }
        }
    }

    writeln!(out, "\n== configs")?;
    for signed in &lineage.configs {
        let mut config = serde_json::to_value(&signed.config)?;
        bytes_to_hex(&mut config);
        writeln!(out, "{} {config}", to_hex(&signed.signature))?;
    }

    writeln!(out, "\n== modules")?;
    for (name, hash) in named(config) {
        let bytes = module(&modules, &hash)?;
        let source = config.sources.iter().any(|s| s.text == hash);
        if source && std::str::from_utf8(bytes).is_ok() {
            continue;
        }
        writeln!(out, "{}", word(&name))?;
        let base64 = BASE64_STANDARD.encode(bytes);
        for line in base64.as_bytes().chunks(BASE64_WIDTH) {
            writeln!(out, "  {}", std::str::from_utf8(line)?)?;
        }
    }

    writeln!(out, "\n== signatures")?;
    for entry in &entries {
        let signature = BASE64_STANDARD.encode(signature(entry)?.bytes);
        writeln!(out, "{} {} {signature}", entry.id, entry.version)?;
    }
    writeln!(out, "\n{END}")?;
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

/// Writes an entry, by its versions, oldest first.
fn write_entry(
    versions: &[Entry],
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
        write_values(first, "  ", out)?;
    }
    for version in &versions[usize::from(!first.void)..] {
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
            write_values(version, "    ", out)?;
        }
    }
    Ok(())
}

fn write_values(entry: &Entry, indent: &str, out: &mut impl Write) -> anyhow::Result<()> {
    let keys: Vec<String> = entry.values.iter().map(|(key, _)| word(key)).collect();
    let width = widest(keys.iter().map(String::as_str));
    for (key, (_, value)) in keys.iter().zip(&entry.values) {
        writeln!(out, "{indent}{key:width$}  {}", value_to_text(value))?;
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

fn value_to_text(value: &rmpv::Value) -> String {
    let bytes = encoded(value);
    let text = rmp_value_to_json_value(value).to_string();
    let same = text_to_value(&text).is_ok_and(|read| encoded(&read) == bytes);
    match same && sorted(value) {
        true => text,
        false => format!("{MSGPACK}{}", BASE64_STANDARD.encode(bytes)),
    }
}

fn text_to_value(text: &str) -> anyhow::Result<rmpv::Value> {
    if let Some(base64) = text.strip_prefix(MSGPACK) {
        let bytes = BASE64_STANDARD.decode(base64)?;
        return Ok(rmpv::decode::read_value(&mut bytes.as_slice())?);
    }
    Ok(json_value_to_rmp_value(&serde_json::from_str(text)?))
}

/// Whether its maps are in the order of their keys, the only one every reader of JSON keeps.
fn sorted(value: &rmpv::Value) -> bool {
    match value {
        rmpv::Value::Array(items) => items.iter().all(sorted),
        rmpv::Value::Map(map) => {
            map.windows(2).all(|w| w[0].0.as_str() < w[1].0.as_str())
                && map.iter().all(|(_, v)| sorted(v))
        }
        _ => true,
    }
}

/// A ledger, as its text has it.
pub struct Saved {
    id: LedgerId,
    lineage: Lineage,
    modules: Modules,
    entries: Vec<Entry>,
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

pub fn read_ledger(text: &str) -> anyhow::Result<Saved> {
    let mut lines = Lines {
        lines: text.split('\n').peekable(),
        at: 0,
    };
    let read = read(&mut lines);
    read.with_context(|| format!("line {}", lines.at))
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
    let (mut configs, mut modules, mut entries) = (Vec::new(), Modules::new(), Vec::new());
    let mut signed = 0;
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
                    read_entry(line, lines, &people, &mut entries)?;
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
                while lines.inside()?.is_some() {
                    let mut base64 = String::new();
                    while let Some(line) = lines.under("  ") {
                        base64.push_str(line);
                    }
                    let bytes = BASE64_STANDARD.decode(base64)?;
                    modules.insert(ModuleHash::of(&bytes), bytes);
                }
            }
            "signatures" => {
                while let Some(line) = lines.inside()? {
                    let mut words = Words(line);
                    let of = (words.next()?.parse()?, words.next()?.parse()?);
                    let entry: &mut Entry = (entries.get_mut(signed))
                        .filter(|e: &&mut Entry| (e.id, e.version) == of)
                        .context("it isn't of the next version in the entries")?;
                    let signature = entry.signature.as_mut().context("no author")?;
                    signature.bytes = fixed(BASE64_STANDARD.decode(words.next()?).ok())?;
                    signed += 1;
                }
            }
            other => bail!("there's no section {other} in this format"),
        }
    }
    ensure!(
        signed == entries.len(),
        "some of the entries have no signature"
    );
    Ok(Saved {
        id: id.context("it doesn't say its id")?,
        lineage: Lineage { configs },
        modules,
        entries,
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
    let entries = saved.entries;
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
            (map(&["b", "a"]), false),
            (V::Map(vec![(1.into(), 2.into())]), false),
            (deep, false),
        ] {
            let text = value_to_text(&value);
            assert_eq!(!text.starts_with(MSGPACK), plain, "{value}");
            assert_eq!(encoded(&text_to_value(&text).unwrap()), encoded(&value));
        }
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

        let mut text = Vec::new();
        write_ledger(&ledger, &mut text).unwrap();
        let text = String::from_utf8(text).unwrap();
        let left_out = restore_ledger(&other, read_ledger(&text).unwrap()).unwrap();
        assert_eq!(left_out, 0, "{text}");
        let restored = other.get(&ledger.id).unwrap();
        assert_eq!(restored.lineage(), ledger.lineage());
        assert_eq!(restored.modules(), ledger.modules());
        assert!(restored.env().settled().unwrap());
        assert_eq!(restored.env().history(id).unwrap().len(), 4);
        let mut again = Vec::new();
        write_ledger(&restored, &mut again).unwrap();
        assert_eq!(text, String::from_utf8(again).unwrap());

        // cut anywhere, it isn't taken for a whole one
        let lines: Vec<&str> = text.lines().collect();
        for n in 0..lines.len() {
            assert!(read_ledger(&lines[..n].join("\n")).is_err(), "{n}");
        }
    }
}
