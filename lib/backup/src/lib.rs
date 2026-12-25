//! Backups of the ledgers a peer holds, and of what else a service does, as text (see [`journal`] and [`text`]), in a bucket of Amazon S3,
//! Backblaze B2 or anything that speaks S3's protocol:
//!
//! - `<prefix>/<node id>/ledgers/<ledger id>/<date>.txt.gz`: a ledger, whole but for its entries
//!   and its modules, which it names;
//! - `<prefix>/<node id>/ledgers/<ledger id>/entries/<number>-<hash>.txt.gz`: some thousands of its
//!   entries, with their signatures in `signatures/`, by the same name. Each is put once, so
//!   only what changed is sent, and deleted once no backup that's kept names it;
//! - `<prefix>/<node id>/ledgers/<ledger id>/modules/<hash>.wasm`: its modules, each put once and
//!   kept;
//! - `<prefix>/<node id>/node/<date>.jsonl.gz`: what else the node keeps, which it says, with
//!   what isn't text in `modules/` too.
//!
//! What has a date is written again when it changes, over the one of the same day, and those of the last
//! [`Config::keep`] days it changed in are kept. The node's key is never there.

mod bucket;
pub mod journal;
mod public;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod text;

use almanac::{LedgerId, ModuleHash, Modules, Store};
use almanac_common::entry::to_hex;
use almanac_node::{Ledger, Library};
use anyhow::{Context, ensure};
use bucket::Bucket;
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use journal::Journal;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::{BufWriter, Read, Write},
    sync::Arc,
    time::Duration,
};
use text::Line;

/// the most a text may be, unpacked
const MAX_TEXT: u64 = 1 << 30;
const NODE: &str = "node";
const LEDGERS: &str = "ledgers/";
const MODULES: &str = "modules";
const ENTRIES: &str = "entries";
const SIGNATURES: &str = "signatures";
const NODE_EXTENSION: &str = ".jsonl.gz";
const LEDGER_EXTENSION: &str = ".txt.gz";

/// The hash of what was put last in each place, not to put it again.
pub type Kept = HashMap<String, ModuleHash>;

/// Where backups are kept.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Config {
    pub bucket: String,
    /// the service's address: Amazon's for the region if it's not given
    #[serde(default)]
    pub endpoint: String,
    #[serde(default = "default_region")]
    pub region: String,
    pub key_id: String,
    pub secret: String,
    #[serde(default = "default_prefix")]
    pub prefix: String,
    /// how often what changed is backed up, in seconds
    #[serde(default = "default_every")]
    pub every: u64,
    /// how many days' backups of each thing are kept
    #[serde(default = "default_keep")]
    pub keep: usize,
    /// it's a stranger's: only reached over https, at a public address, and not read without end
    #[serde(skip)]
    pub strangers: bool,
}

fn default_region() -> String {
    "us-east-1".into()
}

fn default_prefix() -> String {
    "almanac".into()
}

fn default_every() -> u64 {
    3600
}

fn default_keep() -> usize {
    30
}

impl Default for Config {
    fn default() -> Config {
        Config {
            bucket: String::new(),
            endpoint: String::new(),
            region: default_region(),
            key_id: String::new(),
            secret: String::new(),
            prefix: default_prefix(),
            every: default_every(),
            keep: default_keep(),
            strangers: false,
        }
    }
}

impl Config {
    /// Reads the variables that start with `prefix`: there are no backups without its `BUCKET`.
    pub fn from_env(prefix: &str) -> anyhow::Result<Option<Config>> {
        if std::env::var(format!("{prefix}BUCKET"))
            .unwrap_or_default()
            .is_empty()
        {
            return Ok(None);
        }
        let config = envy::prefixed(prefix).from_env();
        Ok(Some(config.with_context(|| format!("{prefix}*"))?))
    }
}

/// Which backups to restore, as the command line says: `[node id] [date]`.
#[derive(Default)]
pub struct Which {
    /// another node's, instead of this one's
    pub node: Option<String>,
    /// as they were at the end of this day, instead of the last ones
    pub date: Option<String>,
}

impl Which {
    pub fn parse(args: impl Iterator<Item = String>) -> anyhow::Result<Which> {
        let mut which = Which::default();
        for arg in args {
            if arg.parse::<LedgerId>().is_ok() {
                which.node = Some(arg);
            } else if is_date(&arg) {
                which.date = Some(arg);
            } else {
                anyhow::bail!("{arg} is neither a node id nor a date (YYYY-MM-DD)");
            }
        }
        Ok(which)
    }
}

fn is_date(s: &str) -> bool {
    s.len() == 10 && chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
}

/// A node's backups.
pub struct Backups {
    bucket: Bucket,
    /// where every node's are
    prefix: String,
    /// where this one's are
    root: String,
    every: Duration,
    keep: usize,
    /// how many entries are in each file
    part: usize,
}

impl Backups {
    /// The backups of the node whose public key is `node`.
    pub fn new(config: &Config, node: &[u8; 32]) -> anyhow::Result<Backups> {
        let prefix = match config.prefix.trim_matches('/') {
            "" => String::new(),
            prefix => format!("{prefix}/"),
        };
        Ok(Backups {
            bucket: Bucket::new(config)?,
            root: format!("{prefix}{}/", to_hex(node)),
            prefix,
            every: Duration::from_secs(config.every.max(1)),
            keep: config.keep.max(1),
            part: journal::PART,
        })
    }

    /// With `size` entries in each file, for tests not to need thousands.
    #[cfg(any(test, feature = "testing"))]
    pub fn in_parts_of(mut self, size: usize) -> Backups {
        self.part = size;
        self
    }

    /// Backs up what changed every so often, from now on: the ledgers, and what `node` gives.
    pub fn spawn<S: Store + Send + Sync + 'static>(
        self,
        library: Arc<Library<S>>,
        node: impl Fn() -> anyhow::Result<Vec<Line>> + Send + Sync + 'static,
    ) {
        let node = Arc::new(node);
        tokio::spawn(async move {
            let mut kept = Kept::new();
            loop {
                if let Err(err) = self.run(&library, node.clone(), &mut kept).await {
                    eprintln!("backup: {err:#}");
                }
                tokio::time::sleep(self.every).await;
            }
        });
    }

    /// Backs up what isn't as `kept` has it.
    async fn run<S: Store + Send + Sync + 'static>(
        &self,
        library: &Arc<Library<S>>,
        node: Arc<impl Fn() -> anyhow::Result<Vec<Line>> + Send + Sync + 'static>,
        kept: &mut Kept,
    ) -> anyhow::Result<()> {
        let ledgers = library.list();
        if ledgers.is_empty() && kept.is_empty() {
            // a node that lost its disk would put its emptiness over what it had
            ensure!(
                self.bucket
                    .list(&format!("{}{LEDGERS}", self.root))
                    .await?
                    .is_empty(),
                "this node holds no ledgers but has backups, which are left as they are: stop it \
                 and run it with `restore`"
            );
        }
        let packed = pack(move |out| {
            let lines = node()?;
            text::write_lines(&lines, out)?;
            Ok(text::modules(&lines))
        })
        .await;
        let put = async { self.put(NODE, packed?, kept).await };
        if let Err(err) = put.await {
            eprintln!("backup of the node: {err:#}");
        }
        for ledger in ledgers {
            let id = ledger.id;
            if let Err(err) = self.back_up(ledger, kept).await {
                eprintln!("backup of ledger {id}: {err:#}");
            }
        }
        Ok(())
    }

    /// Backs up a ledger, unless it's as `kept` has it. Returns whether it did.
    pub async fn back_up<S: Store + Send + Sync + 'static>(
        &self,
        ledger: Arc<Ledger<S>>,
        kept: &mut Kept,
    ) -> anyhow::Result<bool> {
        let place = format!("{LEDGERS}{}", ledger.id);
        let (journal, size) = (ledger.clone(), self.part);
        let journal = tokio::task::spawn_blocking(move || Journal::of(&journal, size)).await??;
        let journal = Arc::new(journal);
        let packed = {
            let journal = journal.clone();
            pack(move |out| journal.write_ledger(out)).await?
        };
        if kept.get(&place) == Some(&ModuleHash::of(&packed.0)) {
            return Ok(false);
        }
        let folder = format!("{}{place}", self.root);
        let there = BTreeSet::from_iter(self.bucket.list(&format!("{folder}/")).await?);
        let mut sent = 0;
        for (n, part) in journal.parts().enumerate() {
            let key = part_key(&folder, SIGNATURES, part);
            if !there.contains(&key) {
                let journal = journal.clone();
                let packed = pack(move |out| journal.write_signatures(n, out)).await?;
                self.bucket.put(&key, packed.0).await?;
            }
            let key = part_key(&folder, ENTRIES, part);
            if !there.contains(&key) {
                let (journal, ledger) = (journal.clone(), ledger.clone());
                let packed = pack(move |out| journal.write_entries(n, &ledger, out)).await?;
                self.bucket.put(&key, packed.0).await?;
                sent += 1;
            }
        }
        let first_today = !there.contains(&self.key_today(&place));
        let new = self.put(&place, packed, kept).await?;
        let all = journal.parts().count();
        println!("  {sent} of its {all} files of entries");
        if first_today {
            self.sweep(&folder, &there, &journal).await?;
        }
        Ok(new)
    }

    /// Deletes the files of entries of `there` that no backup of the ledger names anymore.
    async fn sweep(
        &self,
        folder: &str,
        there: &BTreeSet<String>,
        journal: &Journal,
    ) -> anyhow::Result<()> {
        let named: BTreeSet<&str> = journal.parts().collect();
        let folders = [ENTRIES, SIGNATURES].map(|of| format!("{folder}/{of}/"));
        let mut old: Vec<(&String, &str)> = (there.iter())
            .filter_map(|key| {
                let name = folders.iter().find_map(|f| key.strip_prefix(f.as_str()))?;
                let name = name.strip_suffix(LEDGER_EXTENSION)?;
                (!named.contains(name)).then_some((key, name))
            })
            .collect();
        if old.is_empty() {
            return Ok(());
        }
        for key in self.bucket.list(&format!("{folder}/")).await? {
            if dated(&key).is_some_and(|(place, _)| place == folder) {
                let text = text_of(&self.bucket, &key).await?;
                old.retain(|(_, name)| !text.contains(name));
            }
        }
        for (key, _) in old {
            self.bucket.delete(key).await?;
        }
        Ok(())
    }

    /// Where the backup of `place` made today is.
    fn key_today(&self, place: &str) -> String {
        let date = chrono::Utc::now().format("%Y-%m-%d");
        format!("{}{place}/{date}{}", self.root, extension(place))
    }

    /// Puts `packed` in `place`, after the modules it names, if it changed. Returns whether it did.
    async fn put(
        &self,
        place: &str,
        (packed, modules): (Vec<u8>, Modules),
        kept: &mut Kept,
    ) -> anyhow::Result<bool> {
        let hash = ModuleHash::of(&packed);
        if kept.get(place) == Some(&hash) {
            return Ok(false);
        }
        self.put_modules(place, modules).await?;
        let size = packed.len();
        self.bucket.put(&self.key_today(place), packed).await?;
        kept.insert(place.to_string(), hash);
        println!("backed up {place} ({size} bytes)");
        self.prune(place).await?;
        Ok(true)
    }

    /// Puts the modules of what's in `place` that aren't there.
    async fn put_modules(&self, place: &str, modules: Modules) -> anyhow::Result<()> {
        if modules.is_empty() {
            return Ok(());
        }
        let folder = format!("{}{place}", self.root);
        let there = self.bucket.list(&format!("{folder}/{MODULES}/")).await?;
        for (hash, wasm) in modules {
            let key = module_key(&folder, &hash);
            if !there.contains(&key) {
                self.bucket.put(&key, wasm).await?;
            }
        }
        Ok(())
    }

    async fn prune(&self, place: &str) -> anyhow::Result<()> {
        let folder = format!("{}{place}/", self.root);
        let mut keys = self.bucket.list(&folder).await?;
        keys.retain(|key| dated(key).is_some_and(|(dir, _)| dir == folder.trim_end_matches('/')));
        for key in &keys[..keys.len().saturating_sub(self.keep)] {
            self.bucket.delete(key).await?;
        }
        Ok(())
    }

    /// The backups to restore.
    pub async fn find(&self, which: &Which) -> anyhow::Result<Found<'_>> {
        let root = match &which.node {
            Some(node) => format!("{}{node}/", self.prefix),
            None => self.root.clone(),
        };
        let keys = self.bucket.list(&root).await?;
        let mut newest = BTreeMap::new();
        for key in &keys {
            if let Some((place, date)) = key.strip_prefix(&root).and_then(dated)
                && which.date.as_deref().is_none_or(|last| date <= last)
            {
                newest.insert(place.to_string(), key.clone());
            }
        }
        if newest.is_empty() {
            let all = self.bucket.list(&self.prefix).await?;
            let nodes: BTreeSet<&str> = (all.iter())
                .filter_map(|key| key.strip_prefix(&self.prefix)?.split('/').next())
                .collect();
            let nodes = Vec::from_iter(nodes).join(", ");
            anyhow::bail!("there are no such backups in {root} (there are of nodes: {nodes})");
        }
        Ok(Found {
            bucket: &self.bucket,
            newest,
        })
    }
}

/// Where a module is, of what has its backups in `folder`.
fn module_key(folder: &str, hash: &ModuleHash) -> String {
    format!("{folder}/{MODULES}/{}", journal::file_name(hash))
}

/// Where a file of entries, or of their signatures, is, of the ledger kept in `folder`.
fn part_key(folder: &str, of: &str, name: &str) -> String {
    format!("{folder}/{of}/{name}{LEDGER_EXTENSION}")
}

async fn text_of(bucket: &Bucket, key: &str) -> anyhow::Result<String> {
    let packed = bucket.get(key).await?;
    let mut text = String::new();
    (GzDecoder::new(&packed[..]).take(MAX_TEXT))
        .read_to_string(&mut text)
        .with_context(|| key.to_string())?;
    ensure!((text.len() as u64) < MAX_TEXT, "{key} is too big");
    Ok(text)
}

/// The place and the date of a backup, by its key.
fn dated(key: &str) -> Option<(&str, &str)> {
    let (place, file) = key.rsplit_once('/')?;
    let date = file.strip_suffix(extension(place))?;
    is_date(date).then_some((place, date))
}

/// What the files of a place, or of the end of its path, are called after their date.
fn extension(place: &str) -> &'static str {
    match place.rsplit('/').next() {
        Some(NODE) => NODE_EXTENSION,
        _ => LEDGER_EXTENSION,
    }
}

pub struct Found<'a> {
    bucket: &'a Bucket,
    /// the key of the backup to restore of each place
    newest: BTreeMap<String, String>,
}

impl Found<'_> {
    pub fn list(&self) -> Vec<LedgerId> {
        (self.newest.keys())
            .filter_map(|place| place.strip_prefix(LEDGERS)?.parse().ok())
            .collect()
    }

    /// What the node kept besides its ledgers.
    pub async fn node(&self) -> anyhow::Result<Vec<Line>> {
        let key = self
            .newest
            .get(NODE)
            .context("there's no backup of the node itself")?;
        println!("restoring {key}");
        let text = self.text(key).await?;
        let mut lines = text::read_lines(text.as_bytes()).with_context(|| key.clone())?;
        for line in &mut lines {
            if let Line::File {
                module: Some(hash),
                bytes,
                ..
            } = line
            {
                *bytes = Some(self.module(key, &hash.parse()?).await?);
            }
        }
        Ok(lines)
    }

    /// Puts the ledgers `wanted` says in `library`, but for those it has. Fails if any couldn't be,
    /// once it's done with the others.
    pub async fn ledgers<S: Store + Send + 'static>(
        &self,
        library: &Library<S>,
        wanted: impl Fn(&LedgerId) -> bool,
    ) -> anyhow::Result<()> {
        let mut failed = 0;
        for (place, key) in &self.newest {
            let Some(id) = place.strip_prefix(LEDGERS).and_then(|id| id.parse().ok()) else {
                continue;
            };
            if library.contains(&id) || !wanted(&id) {
                continue;
            }
            println!("restoring {key}");
            let saved = self.ledger(key).await;
            match saved.and_then(|saved| journal::restore_ledger(library, saved)) {
                Ok(left_out) => {
                    if left_out > 0 {
                        eprintln!("  {left_out} versions of its entries aren't valid: left out");
                    }
                    let ledger = library.get(&id).context("it was just restored")?;
                    if !ledger.config().is_member(&library.author().public()) {
                        eprintln!(
                            "  {} doesn't have this node as a member: it won't sync it until one \
                             of its leaders invites it",
                            ledger.name()
                        );
                    }
                }
                Err(err) => {
                    eprintln!("  {err:#}");
                    failed += 1;
                }
            }
        }
        ensure!(failed == 0, "{failed} ledgers couldn't be restored");
        Ok(())
    }

    /// The ledger in the backup `key`, with its modules and its entries.
    async fn ledger(&self, key: &str) -> anyhow::Result<journal::Saved> {
        let mut saved = journal::read_ledger(&self.text(key).await?)?;
        for hash in saved.files().to_vec() {
            saved.add_file(self.module(key, &hash).await?);
        }
        let (folder, _) = key.rsplit_once('/').context("it isn't in a folder")?;
        for name in saved.parts() {
            let entries = self.text(&part_key(folder, ENTRIES, &name)).await?;
            let signatures = self.text(&part_key(folder, SIGNATURES, &name)).await?;
            saved.add_entries(&entries, &signatures)?;
        }
        Ok(saved)
    }

    /// A module that the backup `key` names.
    async fn module(&self, key: &str, hash: &ModuleHash) -> anyhow::Result<Vec<u8>> {
        let (folder, _) = key.rsplit_once('/').context("it isn't in a folder")?;
        let key = module_key(folder, hash);
        let wasm = self.bucket.get(&key).await?;
        ensure!(ModuleHash::of(&wasm) == *hash, "{key} isn't what it was");
        Ok(wasm)
    }

    async fn text(&self, key: &str) -> anyhow::Result<String> {
        text_of(self.bucket, key).await
    }
}

type Packer<'a> = BufWriter<&'a mut GzEncoder<Vec<u8>>>;

/// What `write` writes, compressed (the same bytes for the same text), and what it returns.
async fn pack<T: Send + 'static>(
    write: impl FnOnce(&mut Packer) -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<(Vec<u8>, T)> {
    tokio::task::spawn_blocking(move || {
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        let mut out = BufWriter::new(&mut gz);
        let returned = write(&mut out)?;
        out.flush()?;
        drop(out);
        Ok((gz.finish()?, returned))
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use almanac::{Author, RedbStore, testing::COUNTER_WAT};
    use std::path::Path;

    #[tokio::test]
    async fn backups_come_back_from_the_bucket() {
        let (mut config, objects) = testing::bucket().await;
        config.keep = 2;

        let dirs = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let author = || Author::from_secret([1; 32]);
        let open = |dir: &Path| Arc::new(Library::<RedbStore>::open(dir, author()).unwrap().0);
        let (library, empty) = (open(dirs.0.path()), open(dirs.1.path()));
        let ledger = library.found("Shop", "ana", COUNTER_WAT.into()).unwrap();
        ledger.env().add("k".into(), vec![], None).unwrap();

        let backups = Backups::new(&config, &author().public()).unwrap();
        let files = [("a.json", b"{}".to_vec()), ("reports/b.wasm", vec![0, 255])];
        let node = {
            let files = files.clone();
            let lines = move || {
                files
                    .clone()
                    .map(|(name, has)| Line::file(name.into(), has))
            };
            Arc::new(move || anyhow::Ok(Vec::from(lines())))
        };
        let folder = format!("{}{LEDGERS}{}", backups.root, ledger.id);
        for day in 1..=3 {
            let old = format!("{folder}/2020-01-0{day}{LEDGER_EXTENSION}");
            objects.lock().unwrap().insert(old, Vec::new());
        }
        let mut kept = Kept::new();
        backups
            .run(&library, node.clone(), &mut kept)
            .await
            .unwrap();
        let module = module_key(&folder, &ModuleHash::of(COUNTER_WAT.as_bytes()));
        {
            let objects = objects.lock().unwrap();
            assert_eq!(objects[&module], COUNTER_WAT.as_bytes());
            let texts = objects
                .keys()
                .filter(|k| dated(k).is_some_and(|(p, _)| p == folder));
            assert_eq!(texts.count(), config.keep);
        }

        // what didn't change isn't put again, and a node without ledgers puts nothing
        let before = objects.lock().unwrap().clone();
        objects.lock().unwrap().remove(&module);
        backups
            .run(&library, node.clone(), &mut kept)
            .await
            .unwrap();
        assert!(!objects.lock().unwrap().contains_key(&module));
        let lost = backups.run(&empty, node, &mut Kept::new()).await;
        assert!(lost.unwrap_err().to_string().contains("restore"));

        // without its modules a ledger isn't restored
        let found = backups.find(&Which::default()).await.unwrap();
        assert!(found.ledgers(&empty, |_| true).await.is_err());
        assert!(!empty.contains(&ledger.id));
        *objects.lock().unwrap() = before;
        text::restore_files(dirs.1.path(), &found.node().await.unwrap()).unwrap();
        for (name, has) in files {
            assert_eq!(std::fs::read(dirs.1.path().join(name)).unwrap(), has);
        }
        found.ledgers(&empty, |_| true).await.unwrap();
        let restored = empty.get(&ledger.id).unwrap();
        assert_eq!(restored.modules(), ledger.modules());
        assert_eq!(
            restored.env().state_json("").unwrap(),
            ledger.env().state_json("").unwrap()
        );
    }
    #[tokio::test]
    async fn only_the_entries_that_changed_are_put() {
        let (mut config, objects) = testing::bucket().await;
        config.keep = 2;
        let dirs = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let author = || Author::from_secret([1; 32]);
        let open = |dir: &Path| Arc::new(Library::<RedbStore>::open(dir, author()).unwrap().0);
        let (library, empty) = (open(dirs.0.path()), open(dirs.1.path()));
        let ledger = library.found("Shop", "ana", COUNTER_WAT.into()).unwrap();
        let add = |n| {
            let add = |_| drop(ledger.env().add("k".into(), vec![], None).unwrap());
            (0..n).for_each(add);
        };
        let backups = Backups::new(&config, &author().public())
            .unwrap()
            .in_parts_of(2);
        let folder = format!("{}{LEDGERS}{}", backups.root, ledger.id);
        let files = |of: &str| -> Vec<String> {
            let prefix = format!("{folder}/{of}/");
            let objects = objects.lock().unwrap();
            let keys = objects.keys().filter(|key| key.starts_with(&prefix));
            keys.cloned().collect()
        };
        let move_to = |date: &str| {
            let mut objects = objects.lock().unwrap();
            let index = objects.remove(&backups.key_today(&format!("{LEDGERS}{}", ledger.id)));
            let key = format!("{folder}/{date}{LEDGER_EXTENSION}");
            objects.insert(key, index.unwrap());
        };

        add(5);
        // nothing is remembered between runs, as with `alm backup`
        let back_up = async || {
            let backed_up = backups.back_up(ledger.clone(), &mut Kept::new()).await;
            assert!(backed_up.unwrap());
        };
        back_up().await;
        let first = files(ENTRIES);
        assert_eq!((first.len(), files(SIGNATURES).len()), (3, 3));
        move_to("2020-01-01");

        // the whole ones aren't put again: what's in their place stays
        let whole = first[0].clone();
        let was = (objects.lock().unwrap()).insert(whole.clone(), b"untouched".to_vec());
        add(1);
        back_up().await;
        let second = files(ENTRIES);
        assert_eq!(second.len(), 4);
        assert_eq!(objects.lock().unwrap()[&whole], b"untouched");
        objects.lock().unwrap().insert(whole, was.unwrap());
        move_to("2020-01-02");

        // an old day still has its entries, until it's not kept
        let then = Which {
            date: Some("2020-01-01".into()),
            ..Which::default()
        };
        let found = backups.find(&then).await.unwrap();
        found.ledgers(&empty, |_| true).await.unwrap();
        let log = |library: &Library<RedbStore>| {
            let ledger = library.get(&ledger.id).unwrap();
            journal::Journal::of(&ledger, 1).unwrap().parts().count()
        };
        assert_eq!((log(&empty), log(&library)), (5, 6));
        add(1);
        back_up().await;
        let third = files(ENTRIES);
        assert_eq!((third.len(), files(SIGNATURES).len()), (4, 4));
        assert!(!third.contains(&first[2]));
        let newest = backups.find(&Which::default()).await.unwrap();
        empty.remove(&ledger.id).unwrap();
        newest.ledgers(&empty, |_| true).await.unwrap();
        assert_eq!(log(&empty), 7);
    }
}
