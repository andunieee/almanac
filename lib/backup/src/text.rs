//! What a peer holds, as text: JSON, one [`Line`] for each thing. A ledger's has everything
//! another peer needs to hold it, signatures included, so it's checked when it's read as what
//! comes from peers is. Its state isn't there: it's built again from the entries.

use almanac::{LedgerId, Lineage, ModuleHash, Modules, ReadTxn, SignedConfig, Store, Table};
use almanac_common::{
    entry::{Entry, EntryId, PeerPrefix, Signature, StoredEntry, from_hex, to_hex},
    rmp_json::{json_value_to_rmp_value, rmp_value_to_json_value},
};
use almanac_node::{Ledger, Library};
use anyhow::{Context, anyhow, bail, ensure};
use base64::{Engine, prelude::BASE64_STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    io::{BufRead, Write},
    ops::ControlFlow,
    path::{Component, Path},
};

const FORMAT: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Line {
    Ledger {
        format: u32,
        id: String,
        name: String,
    },
    /// a config the ledger had, the first first
    Config {
        config: Value,
        signature: String,
    },
    File {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        /// what it has, if it isn't text
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base64: Option<String>,
    },
    /// a row of a database's table
    Row {
        table: String,
        row: Map<String, Value>,
    },
    Entry(EntryLine),
    /// how many lines came before it: without it, the text was cut short
    End {
        lines: usize,
    },
}

/// A version of an entry.
#[derive(Debug, Serialize, Deserialize)]
pub struct EntryLine {
    id: String,
    version: String,
    /// told by its id, for who reads it
    when: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    until: Option<u64>,
    kind: String,
    /// as JSON, or `{"msgpack": <base64>}` where JSON would lose something
    values: Vec<(String, Value)>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    void: bool,
    author: String,
    signature: String,
}

impl Line {
    pub fn file(name: String, bytes: Vec<u8>) -> Line {
        let (text, base64) = match String::from_utf8(bytes) {
            Ok(text) => (Some(text), None),
            Err(err) => (None, Some(BASE64_STANDARD.encode(err.as_bytes()))),
        };
        Line::File { name, text, base64 }
    }
}

fn contents(text: Option<String>, base64: Option<String>) -> anyhow::Result<Vec<u8>> {
    match (text, base64) {
        (Some(text), None) => Ok(text.into_bytes()),
        (None, Some(base64)) => Ok(BASE64_STANDARD.decode(base64)?),
        _ => bail!("a file has to have either text or base64"),
    }
}

/// Writes lines, counting them for the last.
struct Lines<W> {
    out: W,
    count: usize,
}

impl<W: Write> Lines<W> {
    fn put(&mut self, line: &Line) -> anyhow::Result<()> {
        serde_json::to_writer(&mut self.out, line)?;
        self.out.write_all(b"\n")?;
        self.count += 1;
        Ok(())
    }

    fn end(mut self) -> anyhow::Result<()> {
        let lines = self.count;
        self.put(&Line::End { lines })
    }
}

pub fn write_lines(lines: &[Line], out: impl Write) -> anyhow::Result<()> {
    let mut to = Lines { out, count: 0 };
    for line in lines {
        to.put(line)?;
    }
    to.end()
}

pub fn read_lines(input: impl BufRead) -> anyhow::Result<Vec<Line>> {
    let mut lines = Vec::new();
    for (i, text) in input.lines().enumerate() {
        let line = serde_json::from_str(&text?).with_context(|| format!("line {}", i + 1))?;
        if let Line::End { lines: count } = line {
            ensure!(count == lines.len(), "some of its lines are missing");
            return Ok(lines);
        }
        lines.push(line);
    }
    bail!("it was cut short")
}

pub fn write_ledger<S: Store>(ledger: &Ledger<S>, out: impl Write) -> anyhow::Result<()> {
    let env = ledger.env();
    let lineage = env.lineage().clone();
    let modules = ledger.modules();
    let db = env.shared_db();
    let txn = db.read()?;
    drop(env);

    let mut to = Lines { out, count: 0 };
    let config = lineage.config();
    to.put(&Line::Ledger {
        format: FORMAT,
        id: ledger.id.to_hex(),
        name: config.name.clone(),
    })?;
    for signed in &lineage.configs {
        let mut config = serde_json::to_value(&signed.config)?;
        bytes_to_hex(&mut config);
        to.put(&Line::Config {
            config,
            signature: to_hex(&signed.signature),
        })?;
    }
    for hash in config.modules() {
        let bytes = (modules.get(&hash)).ok_or_else(|| anyhow!("module {hash} isn't here yet"))?;
        let source = config.sources.iter().find(|s| s.text == hash);
        let name = source.map_or_else(|| format!("{hash}.wasm"), |s| s.file.clone());
        to.put(&Line::file(name, bytes.clone()))?;
    }
    let mut result = Ok(());
    txn.visit(Table::Log, &[], &mut |_, bytes| {
        result = (rmp_serde::from_slice::<StoredEntry>(bytes).map_err(anyhow::Error::from))
            .and_then(|stored| to.put(&Line::Entry(entry_to_line(stored.entry)?)));
        match result {
            Ok(()) => ControlFlow::Continue(()),
            Err(_) => ControlFlow::Break(()),
        }
    })?;
    result?;
    to.end()
}

/// Puts the ledger `lines` have in `library`, checking it as if it came from a peer. Returns it,
/// and how many of its versions weren't let in.
pub fn restore_ledger<S: Store + Send + 'static>(
    library: &Library<S>,
    lines: Vec<Line>,
) -> anyhow::Result<(LedgerId, usize)> {
    let (mut configs, mut modules, mut entries) = (Vec::new(), Modules::new(), Vec::new());
    for line in lines {
        match line {
            Line::Ledger { format, .. } => {
                ensure!(format == FORMAT, "its format, {format}, isn't known here")
            }
            Line::Config {
                mut config,
                signature,
            } => {
                hex_to_bytes(&mut config)?;
                configs.push(SignedConfig {
                    config: serde_json::from_value(config)?,
                    signature: fixed(&signature)?,
                });
            }
            Line::File { text, base64, .. } => {
                let bytes = contents(text, base64)?;
                modules.insert(ModuleHash::of(&bytes), bytes);
            }
            Line::Entry(line) => entries.push(line_to_entry(line)?),
            Line::Row { .. } | Line::End { .. } => bail!("it isn't a ledger's"),
        }
    }
    let ledger = library.join(Lineage { configs }, modules)?;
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
    let id = ledger.id;
    drop(ledger);
    match restored {
        Ok(left_out) => Ok((id, left_out)),
        Err(err) => {
            library.remove(&id).ok();
            Err(err)
        }
    }
}

/// The files at `names` under `root`, and those in them if they're directories.
pub fn files(root: &Path, names: &[&str]) -> anyhow::Result<Vec<Line>> {
    let mut lines = Vec::new();
    for name in names {
        let path = root.join(name);
        if path.is_dir() {
            let mut inside = Vec::new();
            for item in std::fs::read_dir(&path)? {
                inside.push(format!("{name}/{}", item?.file_name().to_string_lossy()));
            }
            inside.sort();
            let inside: Vec<&str> = inside.iter().map(String::as_str).collect();
            lines.extend(files(root, &inside)?);
        } else if path.is_file() {
            lines.push(Line::file(name.to_string(), std::fs::read(&path)?));
        }
    }
    Ok(lines)
}

/// Writes the files `lines` have under `root`, where there may be no others in their
/// place.
pub fn restore_files(root: &Path, lines: &[Line]) -> anyhow::Result<()> {
    for line in lines {
        let Line::File { name, text, base64 } = line else {
            continue;
        };
        let inside = (Path::new(name).components()).all(|c| matches!(c, Component::Normal(_)));
        ensure!(inside, "{name} would be written elsewhere");
        let bytes = contents(text.clone(), base64.clone())?;
        let path = root.join(name);
        if std::fs::read(&path).is_ok_and(|there| there == bytes) {
            continue;
        }
        std::fs::create_dir_all(path.parent().expect("it's under root"))?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        (options.open(&path))
            .and_then(|mut file| file.write_all(&bytes))
            .with_context(|| path.display().to_string())?;
    }
    Ok(())
}

fn entry_to_line(entry: Entry) -> anyhow::Result<EntryLine> {
    let signature = (entry.signature).ok_or_else(|| anyhow!("entry {} isn't signed", entry.id))?;
    Ok(EntryLine {
        id: entry.id.to_string(),
        version: entry.version.to_string(),
        when: entry.when(),
        until: entry.until,
        kind: entry.kind,
        values: (entry.values.into_iter())
            .map(|(key, value)| (key, value_to_json(&value)))
            .collect(),
        void: entry.void,
        author: to_hex(&signature.key),
        signature: to_hex(&signature.bytes),
    })
}

fn line_to_entry(line: EntryLine) -> anyhow::Result<Entry> {
    let id: EntryId = line.id.parse()?;
    let key = fixed(&line.author)?;
    let values = (line.values.into_iter())
        .map(|(name, value)| Ok((name, json_to_value(&value)?)))
        .collect::<anyhow::Result<_>>()
        .with_context(|| format!("entry {id}"))?;
    Ok(Entry {
        id,
        version: line.version.parse()?,
        author: PeerPrefix::of(&key),
        kind: line.kind,
        values,
        void: line.void,
        signature: Some(Signature {
            key,
            bytes: fixed(&line.signature)?,
        }),
        until: line.until,
    })
}

const MSGPACK: &str = "msgpack";

fn encoded(value: &rmpv::Value) -> Vec<u8> {
    let mut bytes = Vec::new();
    rmpv::encode::write_value(&mut bytes, value).expect("writing to memory doesn't fail");
    bytes
}

fn value_to_json(value: &rmpv::Value) -> Value {
    let bytes = encoded(value);
    let json = rmp_value_to_json_value(value);
    let same = json_to_value(&json).is_ok_and(|read| encoded(&read) == bytes);
    match same && sorted(value) {
        true => json,
        false => json!({ MSGPACK: BASE64_STANDARD.encode(bytes) }),
    }
}

fn json_to_value(json: &Value) -> anyhow::Result<rmpv::Value> {
    if let Value::Object(map) = json
        && map.len() == 1
        && let Some(Value::String(base64)) = map.get(MSGPACK)
    {
        let bytes = BASE64_STANDARD.decode(base64)?;
        return Ok(rmpv::decode::read_value(&mut bytes.as_slice())?);
    }
    Ok(json_value_to_rmp_value(json))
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

fn fixed<const N: usize>(hex: &str) -> anyhow::Result<[u8; N]> {
    (from_hex(hex).and_then(|bytes| bytes.try_into().ok()))
        .ok_or_else(|| anyhow!("expected {N} bytes in hex: {hex}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use almanac::{Author, Query, RedbStore, testing::COUNTER_WAT};
    use rmpv::Value as V;

    #[test]
    fn values_come_back_as_they_were() {
        let map = |keys: &[&str]| V::Map(keys.iter().map(|k| ((*k).into(), 1.into())).collect());
        for (value, plain) in [
            (V::Nil, true),
            (V::from(u64::MAX), true),
            (V::from(-3), true),
            (V::F64(0.1 + 0.2), true),
            (V::F64(1.0), true),
            (V::F64(f64::NAN), false),
            (V::F32(0.1), false),
            (V::Binary(vec![0, 255]), false),
            (V::Ext(1, vec![2]), false),
            (map(&["a", "b"]), true),
            (map(&["b", "a"]), false),
            (V::Map(vec![(1.into(), 2.into())]), false),
            (V::Map(vec![("msgpack".into(), "wA==".into())]), false),
        ] {
            let json = value_to_json(&value);
            assert_eq!(json.get(MSGPACK).is_none(), plain, "{value}");
            let read = serde_json::from_str(&json.to_string()).unwrap();
            assert_eq!(encoded(&json_to_value(&read).unwrap()), encoded(&value));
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
        let ledger = (library.found("Counter", "ana", COUNTER_WAT.into())).unwrap();
        let values = vec![("photo".into(), V::Binary(vec![0, 159]))];
        let id = {
            let mut env = ledger.env();
            env.add("k".into(), values, None).unwrap();
            let gone = env.add("k".into(), vec![], Some(10)).unwrap();
            env.delete(gone.id).unwrap();
            gone.id
        };
        // a cutoff, and an entry on each side of it
        let rule = |c: &mut almanac::Config| c.rule = "author.leader".into();
        library
            .reconfigure(&ledger.id, rule, Modules::new())
            .unwrap();
        ledger.env().add("k".into(), vec![], None).unwrap();

        let mut text = Vec::new();
        write_ledger(&ledger, &mut text).unwrap();
        let (_, left_out) = restore_ledger(&other, read_lines(&text[..]).unwrap()).unwrap();
        assert_eq!(left_out, 0);
        let restored = other.get(&ledger.id).unwrap();
        assert_eq!(restored.lineage(), ledger.lineage());
        assert!(restored.env().settled().unwrap());
        assert_eq!(restored.env().history(id).unwrap().len(), 2);
        assert_eq!(
            restored.env().entries(Query::ALL).unwrap(),
            ledger.env().entries(Query::ALL).unwrap()
        );
        let mut again = Vec::new();
        write_ledger(&restored, &mut again).unwrap();
        assert_eq!(text, again);

        let cut = &text[..text.len() / 2];
        assert!(read_lines(cut).is_err());
    }
}
