//! What a node keeps besides its ledgers, as JSON, one [`Line`] for each thing: its files, and
//! the rows of its database.

use almanac::{ModuleHash, Modules};
use anyhow::{Context, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    io::{BufRead, Write},
    path::{Component, Path},
};

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Line {
    File {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        /// the hash of what it has, if it isn't text, which is kept as a file of its own
        #[serde(default, skip_serializing_if = "Option::is_none")]
        module: Option<String>,
        /// what it has, if it isn't text and it's here
        #[serde(skip)]
        bytes: Option<Vec<u8>>,
    },
    /// a row of a database's table
    Row {
        table: String,
        row: Map<String, Value>,
    },
    /// how many lines came before it: without it, the text was cut short
    End { lines: usize },
}

impl Line {
    pub fn file(name: String, bytes: Vec<u8>) -> Line {
        let (text, bytes) = match String::from_utf8(bytes) {
            Ok(text) => (Some(text), None),
            Err(err) => (None, Some(err.into_bytes())),
        };
        Line::File {
            name,
            text,
            module: bytes.as_ref().map(|b| ModuleHash::of(b).to_hex()),
            bytes,
        }
    }
}

/// What the files that aren't text have.
pub fn modules(lines: &[Line]) -> Modules {
    (lines.iter())
        .filter_map(|line| match line {
            Line::File { bytes, .. } => bytes.clone(),
            _ => None,
        })
        .map(|bytes| (ModuleHash::of(&bytes), bytes))
        .collect()
}

pub fn write_lines(lines: &[Line], out: &mut impl Write) -> anyhow::Result<()> {
    let end = Line::End { lines: lines.len() };
    for line in lines.iter().chain([&end]) {
        serde_json::to_writer(&mut *out, line)?;
        out.write_all(b"\n")?;
    }
    Ok(())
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
        let Line::File {
            name, text, bytes, ..
        } = line
        else {
            continue;
        };
        let inside = (Path::new(name).components()).all(|c| matches!(c, Component::Normal(_)));
        ensure!(inside, "{name} would be written elsewhere");
        let bytes = (text.as_ref().map(String::as_bytes))
            .or(bytes.as_deref())
            .with_context(|| format!("what {name} has is missing"))?;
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
            .and_then(|mut file| file.write_all(bytes))
            .with_context(|| path.display().to_string())?;
    }
    Ok(())
}
