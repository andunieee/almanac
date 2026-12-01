use crate::program::{ModuleHash, ProgramId};
use crate::store::{ReadTxn, Row, Store, Table, WriteTxn};
use crate::sync::{Key, KeySource};
use log::trace;
use ribolita_common::entry::{Entry, EntryId, Hlc, PeerPrefix, StoredEntry, VERSION_KEY_LEN};
use ribolita_common::key::{self, KeyPart};
use ribolita_common::state::State;
use ribolita_common::{Opcode, rmp_json, value};
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::io::Cursor;
use std::ops::ControlFlow;
use std::sync::Arc;
use wasmtime::{Caller, Config, Engine, Linker, Module, StoreLimits, StoreLimitsBuilder};

/// Instructions (roughly) a single entry may execute before it's aborted.
pub const DEFAULT_FUEL_PER_ENTRY: u64 = 1_000_000_000;
/// Maximum linear memory a program instance may grow to.
pub const DEFAULT_MAX_MEMORY: usize = 256 * 1024 * 1024;
/// Entries applied between state snapshots.
pub const DEFAULT_SNAPSHOT_INTERVAL: u64 = 1000;
/// Snapshots kept; inserting an entry older than all of them replays the whole log.
pub const DEFAULT_MAX_SNAPSHOTS: usize = 8;

const REQUIRED_EXPORTS: &[&str] = &["memory", "malloc", "init", "process"];
const BATCH: usize = 1024;
/// Entries applied per transaction while catching up, which bounds the memory pending writes use.
const COMMIT_EVERY: usize = 4096;

/// id of the last entry the state reflects
const META_TIP: &[u8] = b"tip";
/// id of the oldest entry at or before the tip that isn't reflected correctly in the state
/// (because a version of it arrived late, or was made here)
const META_DIRTY: &[u8] = b"dirty";
/// entries applied since the last snapshot
const META_SINCE_SNAPSHOT: &[u8] = b"since_snapshot";
/// `snapshot:` ++ entry id: a snapshot of the state right after that entry
const META_SNAPSHOT: &[u8] = b"snapshot:";
/// `failed:` ++ entry id => why the program rejected the entry the last time it was applied
const META_FAILED: &[u8] = b"failed:";
/// the newest id made or seen here, which the clock that makes ids starts from
const META_CLOCK: &[u8] = b"clock";
/// how the store's keys are laid out: [`FORMAT`] (missing before versions were clock readings)
const META_FORMAT: &[u8] = b"format";
const FORMAT: u8 = 1;
/// the [`ProgramId`] of the program whose log this is
const META_PROGRAM: &[u8] = b"program";
/// the [`ModuleHash`] of the module that built the state, which is rebuilt when it's another
const META_MODULE: &[u8] = b"module";

/// Where an entry goes in the order entries are applied in: its id, big-endian.
fn order_key(id: EntryId) -> Vec<u8> {
    id.to_bytes().to_vec()
}
/// Entries are processed in the order of their ids, which is when their events happened. They
/// can arrive in any order, e.g. from other peers or backdated: those that go before the newest
/// applied one roll the state back to a snapshot and replay from there. Entries are immutable,
/// but have versions: editing one adds a new version of it, deleting one adds a void version,
/// and the newest version is the one applied. Every version is kept, to audit and revert to.
pub struct RunEnvironment<S: Store + 'static> {
    pub(crate) engine: Engine,
    pub(crate) module: Module,
    module_hash: ModuleHash,
    program: ProgramId,
    linker: Linker<WasmData<S>>,
    pub(crate) db: Arc<S>,
    /// writes of entries already applied in this batch, not yet committed
    base: Overlay,
    /// this peer, which makes the versions made here
    peer: PeerPrefix,
    clock: Hlc,
    pub fuel_per_entry: u64,
    pub snapshot_interval: u64,
    pub max_snapshots: usize,
}

impl<S: Store + 'static> std::fmt::Debug for RunEnvironment<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<RunEnvironment {:?}>", self.peer)
    }
}

/// What a program instance can reach while processing one entry. Each entry gets a fresh
/// wasmtime store (instances are only freed with their store), and `base` is lent to it.
struct WasmData<S> {
    result: Result<(), String>,
    /// set when a host function failed for reasons that aren't the program's fault
    host_error: Option<String>,
    db: Arc<S>,
    /// writes of entries already applied in this batch, not yet committed
    base: Overlay,
    /// writes of the entry being processed, merged into `base` if it succeeds
    pending: Overlay,
    limits: StoreLimits,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct ApplyReport {
    /// entries run through the program (including those that failed)
    pub applied: usize,
    /// entries the program rejected: they're kept in the log but have no effect on the state
    pub failed: Vec<(EntryId, String)>,
}

#[derive(Debug)]
pub enum Query {
    ByIds(Vec<EntryId>),
    /// entries that happened at `since <= when < until` (seconds), in the order they're applied.
    /// With a `limit`, the oldest ones if `since` is given, the newest ones otherwise.
    ByTime {
        since: Option<u64>,
        until: Option<u64>,
        limit: Option<usize>,
    },
}

impl Query {
    pub const ALL: Query = Query::ByTime {
        since: None,
        until: None,
        limit: None,
    };
}

/// State writes made while processing entries, not yet committed to the store.
///
/// Writes replace whole subtrees (setting `a.b` drops everything that was under `a.b`), which is
/// modeled as a set of cleared prefixes plus the rows written after them.
#[derive(Default)]
struct Overlay {
    cleared: BTreeSet<Vec<u8>>,
    writes: BTreeMap<Vec<u8>, Vec<u8>>,
}

impl Overlay {
    /// whether `key` (or a parent of it) was cleared. Keys are self-delimiting, so any byte prefix
    /// that matches a cleared path is a path prefix.
    fn is_cleared(&self, key: &[u8]) -> bool {
        (0..=key.len()).any(|i| self.cleared.contains(&key[..i]))
    }

    fn clear(&mut self, prefix: &[u8]) {
        let cleared: Vec<Vec<u8>> = self
            .cleared
            .range(prefix.to_vec()..)
            .take_while(|k| k.starts_with(prefix))
            .cloned()
            .collect();
        for key in cleared {
            self.cleared.remove(&key);
        }
        let written: Vec<Vec<u8>> = self
            .writes
            .range(prefix.to_vec()..)
            .take_while(|(k, _)| k.starts_with(prefix))
            .map(|(k, _)| k.clone())
            .collect();
        for key in written {
            self.writes.remove(&key);
        }
        if !self.is_cleared(prefix) {
            self.cleared.insert(prefix.to_vec());
        }
    }

    fn put(&mut self, key: Vec<u8>, value: Vec<u8>) {
        self.writes.insert(key, value);
    }

    /// Rows under `prefix` (full keys) as seen through the overlay, on top of `lower`.
    fn scan(
        &self,
        prefix: &[u8],
        lower: impl FnOnce() -> anyhow::Result<Vec<Row>>,
    ) -> anyhow::Result<Vec<Row>> {
        let mut rows = BTreeMap::new();
        if !self.is_cleared(prefix) {
            for (key, value) in lower()? {
                if !self.is_cleared(&key) {
                    rows.insert(key, value);
                }
            }
        }
        for (key, value) in self
            .writes
            .range(prefix.to_vec()..)
            .take_while(|(k, _)| k.starts_with(prefix))
        {
            rows.insert(key.clone(), value.clone());
        }
        Ok(rows.into_iter().collect())
    }

    /// Applies the writes of `newer` on top of this overlay.
    fn merge(&mut self, newer: Overlay) {
        // writes covered by a clear were dropped when it happened, so all clears go first
        for prefix in &newer.cleared {
            self.clear(prefix);
        }
        self.writes.extend(newer.writes);
    }

    fn apply(&self, txn: &impl WriteTxn) -> anyhow::Result<()> {
        for prefix in &self.cleared {
            txn.delete_prefix(Table::State, prefix)?;
        }
        for (key, value) in &self.writes {
            txn.put(Table::State, key, value)?;
        }
        Ok(())
    }
}

/// Marks errors that come from the host (the store), as opposed to the program.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct HostFailure(String);

/// Copies `len` bytes at `ptr` out of the guest's memory, trapping on out-of-bounds access.
pub(crate) fn guest_bytes<T>(
    caller: &mut Caller<'_, T>,
    ptr: i32,
    len: i32,
) -> wasmtime::Result<Vec<u8>> {
    let mem = caller
        .get_export("memory")
        .and_then(|exp| exp.into_memory())
        .ok_or_else(|| wasmtime::Error::msg("wasm doesn't export 'memory'"))?;
    let (start, len) = (ptr as u32 as usize, len as u32 as usize);
    mem.data(&caller)
        .get(start..start + len)
        .map(<[u8]>::to_vec)
        .ok_or_else(|| wasmtime::Error::msg(format!("out of bounds guest buffer {start}+{len}")))
}

/// Records host failures so they abort processing instead of counting as a program error.
fn note_host_failure<S>(
    caller: &mut Caller<'_, WasmData<S>>,
    err: anyhow::Error,
) -> wasmtime::Error {
    if let Some(failure) = err.downcast_ref::<HostFailure>() {
        caller.data_mut().host_error = Some(failure.0.clone());
    }
    err
}

/// State rows under `prefix`, with keys relative to it, as the program currently sees them.
fn scan_relative<S: Store>(data: &WasmData<S>, prefix: &[u8]) -> anyhow::Result<Vec<Row>> {
    let mut rows = data.pending.scan(prefix, || {
        data.base.scan(prefix, || {
            let read = || data.db.read()?.scan(Table::State, prefix);
            read().map_err(|e: anyhow::Error| HostFailure(format!("{e:#}")).into())
        })
    })?;
    for (key, _) in rows.iter_mut() {
        key.drain(..prefix.len());
    }
    Ok(rows)
}

/// Hands state rows to the guest as `[u32 blob_len][blob]`, allocated with its own `malloc`
/// (so the guest owns it), and returns where they are.
pub(crate) fn give_rows<T>(caller: &mut Caller<'_, T>, rows: &[Row]) -> wasmtime::Result<i32> {
    let blob = value::join_rows(rows);
    let ptr = give_guest(caller, &[&(blob.len() as u32).to_le_bytes(), &blob[..]])?;
    Ok(ptr)
}

/// Copies `parts`, one after the other, into a buffer allocated with the guest's own `malloc`,
/// and returns where it is. The guest owns it.
pub(crate) fn give_guest<T>(caller: &mut Caller<'_, T>, parts: &[&[u8]]) -> wasmtime::Result<i32> {
    let len: usize = parts.iter().map(|p| p.len()).sum();
    let malloc = caller
        .get_export("malloc")
        .and_then(|exp| exp.into_func())
        .ok_or_else(|| wasmtime::Error::msg("wasm doesn't export 'malloc'"))?
        .typed::<i32, i32>(&*caller)?;
    let ptr = malloc.call(&mut *caller, len as i32)?;
    let mem = caller
        .get_export("memory")
        .and_then(|exp| exp.into_memory())
        .ok_or_else(|| wasmtime::Error::msg("wasm doesn't export 'memory'"))?;
    let mut at = ptr as u32 as usize;
    for part in parts {
        mem.write(&mut *caller, at, part)?;
        at += part.len();
    }
    Ok(ptr)
}

fn state_modify<S: Store>(
    data: &mut WasmData<S>,
    path: &[u8],
    rows_blob: &[u8],
    opcode: Opcode,
) -> anyhow::Result<()> {
    let rows = value::split_rows(rows_blob)?;
    match opcode {
        Opcode::Set => {
            data.pending.clear(path);
            for (rel_key, value) in rows {
                data.pending.put([path, rel_key].concat(), value.to_vec());
            }
        }
        Opcode::Delete => data.pending.clear(path),
        Opcode::Push => {
            // append under the next free index of the sequence at `path`
            let mut next = 0u32;
            for (rel_key, _) in scan_relative(data, path)? {
                match key::decode_part(&rel_key, &mut 0)? {
                    KeyPart::Index(i) => next = next.max(i + 1),
                    KeyPart::Field(_) => anyhow::bail!("push target is a map, not a sequence"),
                }
            }
            let index = key::to_bytes(&[KeyPart::Index(next)]);
            for (rel_key, value) in rows {
                data.pending
                    .put([path, &index, rel_key].concat(), value.to_vec());
            }
        }
        Opcode::Incr | Opcode::Decr => {
            let existing: BTreeMap<Vec<u8>, Vec<u8>> =
                scan_relative(data, path)?.into_iter().collect();
            for (rel_key, delta) in rows {
                let delta = decode_integer(delta)?;
                let base = match existing.get(rel_key) {
                    Some(value) => decode_integer(value)?,
                    None => 0,
                };
                let next = match opcode {
                    Opcode::Incr => base.checked_add(delta),
                    _ => base.checked_sub(delta),
                }
                .ok_or_else(|| anyhow::anyhow!("integer overflow"))?;
                data.pending
                    .put([path, rel_key].concat(), encode_integer(next)?);
            }
        }
        other => anyhow::bail!("unsupported state opcode {other:?}"),
    }
    Ok(())
}

fn build_linker<S: Store + 'static>(engine: &Engine) -> Result<Linker<WasmData<S>>, RunError> {
    let mut linker = Linker::new(engine);

    linker
        .func_wrap(
            "env",
            "state_get_internal",
            |mut caller: Caller<'_, WasmData<S>>, ptr: i32, len: i32| -> wasmtime::Result<i32> {
                let prefix = guest_bytes(&mut caller, ptr, len)?;
                let rows = scan_relative(caller.data(), &prefix)
                    .map_err(|e| note_host_failure(&mut caller, e))?;
                give_rows(&mut caller, &rows)
            },
        )
        .map_err(RunError::Linking)?;

    linker
        .func_wrap(
            "env",
            "state_modify_internal",
            |mut caller: Caller<'_, WasmData<S>>,
             key_ptr: i32,
             key_len: i32,
             val_ptr: i32,
             val_len: i32,
             opcode: i32|
             -> wasmtime::Result<i32> {
                let opcode = Opcode::from(opcode);
                trace!("state_modify {:?}", opcode);
                let path = guest_bytes(&mut caller, key_ptr, key_len)?;
                let rows_blob = guest_bytes(&mut caller, val_ptr, val_len)?;
                state_modify(caller.data_mut(), &path, &rows_blob, opcode)
                    .map_err(|e| note_host_failure(&mut caller, e))?;
                Ok(1)
            },
        )
        .map_err(RunError::Linking)?;

    linker
        .func_wrap(
            "env",
            "print_from_buffer",
            |mut caller: Caller<'_, WasmData<S>>, ptr: i32, len: i32| -> wasmtime::Result<()> {
                let bytes = guest_bytes(&mut caller, ptr, len)?;
                eprintln!("[wasm] {}", String::from_utf8_lossy(&bytes));
                Ok(())
            },
        )
        .map_err(RunError::Linking)?
        .func_wrap(
            "env",
            "return_err",
            |mut caller: Caller<'_, WasmData<S>>, ptr: i32, len: i32| -> wasmtime::Result<()> {
                let bytes = guest_bytes(&mut caller, ptr, len)?;
                caller.data_mut().result = Err(String::from_utf8_lossy(&bytes).into_owned());
                Ok(())
            },
        )
        .map_err(RunError::Linking)?
        .func_wrap(
            "env",
            "ui_send",
            |_: Caller<'_, WasmData<S>>, _: i32, _: i32| -> wasmtime::Result<()> {
                // the state must only depend on entries, and processing is replayed at will
                Err(wasmtime::Error::msg(
                    "UI messages can only be sent from the UI handlers, not from process",
                ))
            },
        )
        .map_err(RunError::Linking)?
        .func_wrap(
            "env",
            "ui_add_entry",
            |_: Caller<'_, WasmData<S>>, _: i32, _: i32| -> wasmtime::Result<()> {
                Err(wasmtime::Error::msg(
                    "entries can only be asked for from the UI handlers, not from process",
                ))
            },
        )
        .map_err(RunError::Linking)?;

    Ok(linker)
}

fn compile(engine: &Engine, wasm_module: &[u8]) -> Result<Module, RunError> {
    let module = Module::new(engine, wasm_module).map_err(RunError::Wasm)?;
    let exports: BTreeSet<&str> = module.exports().map(|e| e.name()).collect();
    for name in REQUIRED_EXPORTS {
        if !exports.contains(name) {
            return Err(RunError::BadWasm(format!("missing export '{name}'")));
        }
    }
    Ok(module)
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// An entry as the raw log shows it: its newest version (which may be void), how many versions
/// it has, and whether the program rejected it.
#[derive(Debug, Clone, PartialEq)]
pub struct RawEntry {
    pub current: StoredEntry,
    pub versions: usize,
    /// why the program rejected the entry the last time it was applied; it has no effect then
    pub failure: Option<String>,
}

fn decode_stored(bytes: &[u8]) -> Result<StoredEntry, RunError> {
    Ok(rmp_serde::from_slice(bytes)?)
}

fn failed_key(id: EntryId) -> Vec<u8> {
    [META_FAILED, &id.to_bytes()[..]].concat()
}

fn snapshot_keys(txn: &impl ReadTxn) -> anyhow::Result<Vec<Vec<u8>>> {
    Ok(txn
        .scan(Table::Meta, META_SNAPSHOT)?
        .into_iter()
        .map(|(k, _)| k[META_SNAPSHOT.len()..].to_vec())
        .collect())
}

/// Snapshot rows are keyed by the length-prefixed order key, then the state path.
fn snapshot_prefix(order: &[u8]) -> Vec<u8> {
    [&(order.len() as u16).to_be_bytes()[..], order].concat()
}

fn delete_snapshot(txn: &impl WriteTxn, order: &[u8]) -> anyhow::Result<()> {
    txn.delete(Table::Meta, &[META_SNAPSHOT, order].concat())?;
    txn.delete_prefix(Table::Snapshots, &snapshot_prefix(order))
}

fn lower_dirty(dirty: &mut Option<Vec<u8>>, key: Vec<u8>) {
    if dirty.as_ref().is_none_or(|d| key < *d) {
        *dirty = Some(key);
    }
}

/// A version key with its version and id swapped: its key in `Ids` from its key in `Entries`,
/// and back.
fn flip(key: &[u8]) -> Vec<u8> {
    [&key[8..16], &key[..8], &key[16..]].concat()
}

/// The version a key of `Ids` stands for.
fn stored_at_id_key(txn: &impl ReadTxn, id_key: &[u8]) -> Result<StoredEntry, RunError> {
    let bytes = txn
        .get(Table::Entries, &flip(id_key))?
        .ok_or_else(|| anyhow::anyhow!("the ids table has a version the entries table hasn't"))?;
    decode_stored(&bytes)
}

/// The entries with ids in `lower..upper` (as bytes), at most `limit` of them, each with its
/// newest version and its number of versions.
fn slots(
    txn: &impl ReadTxn,
    lower: &[u8],
    upper: &[u8],
    limit: usize,
) -> Result<Vec<(StoredEntry, usize)>, RunError> {
    // each entry's newest key, and its number of versions
    let mut rows: Vec<(Vec<u8>, usize)> = Vec::new();
    let mut bad_key = false;
    txn.visit(Table::Ids, lower, &mut |key, _| {
        if key >= upper {
            return ControlFlow::Break(());
        }
        if key.len() != VERSION_KEY_LEN {
            bad_key = true;
            return ControlFlow::Break(());
        }
        // an entry's versions follow each other, the newest last
        if let Some((last, versions)) = rows.last_mut()
            && last[..EntryId::LEN] == key[..EntryId::LEN]
        {
            *last = key.to_vec();
            *versions += 1;
            return ControlFlow::Continue(());
        }
        if rows.len() >= limit {
            return ControlFlow::Break(());
        }
        rows.push((key.to_vec(), 1));
        ControlFlow::Continue(())
    })?;
    if bad_key {
        return Err(anyhow::anyhow!("invalid key in the ids table").into());
    }
    rows.into_iter()
        .map(|(key, versions)| Ok((stored_at_id_key(txn, &key)?, versions)))
        .collect()
}

/// Every version of an entry, oldest first.
fn versions(txn: &impl ReadTxn, id: EntryId) -> Result<Vec<StoredEntry>, RunError> {
    txn.scan(Table::Ids, &id.to_bytes())?
        .into_iter()
        .map(|(key, _)| stored_at_id_key(txn, &key))
        .collect()
}

/// The first id after `id`, as bytes (none after the last one).
fn after(id: EntryId) -> Option<Vec<u8>> {
    id.0.checked_add(1).map(|next| order_key(EntryId(next)))
}

/// Above every id.
const IDS_END: [u8; 9] = [0xff; 9];

/// Where a processing run starts from.
struct Start {
    /// the state is the one right after the entry with this order key (None: before the first)
    after: Option<Vec<u8>>,
    /// the overlay that turns the stored state into the starting state
    base: Overlay,
    since_snapshot: u64,
    /// snapshots (and rejections) at or after this order key are outdated
    stale_from: Option<Vec<u8>>,
}

/// Work done by a processing run that's not committed yet.
#[derive(Default)]
struct Progress {
    last: Option<Vec<u8>>,
    since_snapshot: u64,
    snapshots: Vec<(Vec<u8>, Vec<Row>)>,
    stale_from: Option<Vec<u8>>,
    failures: Vec<(EntryId, String)>,
    uncommitted: usize,
}

impl<S: Store + 'static> RunEnvironment<S> {
    /// Opens the store in `db_path`. Versions made here are attributed to `peer`.
    pub fn new(
        db_path: &std::path::Path,
        wasm_module: &[u8],
        peer: PeerPrefix,
    ) -> Result<Self, RunError> {
        let mut config = Config::new();
        config.consume_fuel(true);
        let engine = Engine::new(&config).map_err(RunError::Wasm)?;
        let module = compile(&engine, wasm_module)?;
        let module_hash = ModuleHash::of(wasm_module);
        let db = Arc::new(S::open(db_path).map_err(RunError::Store)?);
        let program = Self::identify(&db, module_hash)?;
        let migrated = Self::migrate(&db)?;
        let linker = build_linker(&engine)?;

        let mut clock = Hlc::new();
        if let Some(latest) = db.read()?.get(Table::Meta, META_CLOCK)?
            && let Some(latest) = EntryId::from_bytes(&latest)
        {
            clock.observe(latest, now_secs());
        }

        let built_by = db.read()?.get(Table::Meta, META_MODULE)?;
        let mut env = RunEnvironment {
            engine,
            module,
            module_hash,
            program,
            linker,
            db,
            base: Overlay::default(),
            peer,
            clock,
            fuel_per_entry: DEFAULT_FUEL_PER_ENTRY,
            snapshot_interval: DEFAULT_SNAPSHOT_INTERVAL,
            max_snapshots: DEFAULT_MAX_SNAPSHOTS,
        };
        // the program sees versions, which changed when migrating
        if migrated || built_by.as_deref() != Some(&module_hash.0[..]) {
            env.replay()?;
        }
        Ok(env)
    }

    /// The id of the program whose log the store holds, made up the first time it's opened.
    /// Stores from before programs had ids get the hash of their module, which is what peers
    /// knew them by then.
    fn identify(db: &S, module: ModuleHash) -> Result<ProgramId, RunError> {
        let txn = db.write()?;
        if let Some(id) = txn.get(Table::Meta, META_PROGRAM)?
            && let Ok(id) = id.try_into()
        {
            return Ok(ProgramId(id));
        }
        let existed = txn.get(Table::Meta, META_FORMAT)?.is_some()
            || !txn.scan(Table::Entries, &[])?.is_empty();
        let id = if existed {
            ProgramId(module.0)
        } else {
            ProgramId::random()
        };
        txn.put(Table::Meta, META_PROGRAM, &id.0)?;
        txn.commit()?;
        Ok(id)
    }

    /// Brings a store from before versions were clock readings up to date. Versions counted
    /// edits then (0 for the original) and keys started with the id; each one is now dated at
    /// its entry's id plus that count, which keeps the versions of an entry in order and comes
    /// out the same on every peer, so peers that migrated still agree on keys. Returns whether
    /// there was anything to migrate.
    fn migrate(db: &S) -> Result<bool, RunError> {
        let txn = db.write()?;
        if txn.get(Table::Meta, META_FORMAT)?.is_some() {
            return Ok(false);
        }
        let old = txn.scan(Table::Entries, &[])?;
        for (key, bytes) in &old {
            txn.delete(Table::Entries, key)?;
            let mut stored = decode_stored(bytes)?;
            let edits = stored.entry.version.0;
            stored.entry.version = EntryId(stored.entry.id.0.saturating_add(edits));
            Self::insert(&txn, &stored)?;
        }
        txn.put(Table::Meta, META_FORMAT, &[FORMAT])?;
        txn.commit()?;
        Ok(!old.is_empty())
    }

    pub fn peer(&self) -> PeerPrefix {
        self.peer
    }

    pub fn db(&self) -> &S {
        &self.db
    }

    /// The program whose log this is, which peers sync it by.
    pub fn program_id(&self) -> ProgramId {
        self.program
    }

    /// Makes the log another program's, e.g. one downloaded from a peer, to sync with the
    /// peers that have it.
    pub fn set_program_id(&mut self, id: ProgramId) -> Result<(), RunError> {
        let txn = self.db().write()?;
        txn.put(Table::Meta, META_PROGRAM, &id.0)?;
        txn.commit()?;
        self.program = id;
        Ok(())
    }

    /// The hash of the module that runs the entries.
    pub fn module_hash(&self) -> ModuleHash {
        self.module_hash
    }

    /// Swaps the module, keeping the entries. Existing state is left as is, call
    /// [`Self::replay`] to rebuild it (which happens anyway the next time the store is opened).
    pub fn set_module(&mut self, wasm_module: &[u8]) -> Result<(), RunError> {
        self.module = compile(&self.engine, wasm_module)?;
        self.module_hash = ModuleHash::of(wasm_module);
        Ok(())
    }

    /// Reads the state under a dotted path (like `"items.3"`) as JSON. Missing paths are `null`.
    pub fn state_json(&self, path: &str) -> anyhow::Result<serde_json::Value> {
        let prefix = key::to_bytes(&key::parse(path)?);
        let rows: Vec<Row> = self
            .db()
            .read()?
            .scan(Table::State, &prefix)?
            .into_iter()
            .map(|(k, v)| (k[prefix.len()..].to_vec(), v))
            .collect();
        if rows.is_empty() {
            return Ok(serde_json::Value::Null);
        }
        let state: State = value::from_bytes(&value::join_rows(&rows))?;
        Ok(rmp_json::rmp_value_to_json_value(&state.0))
    }

    /// The newest version of the entry with this id, which is void if it was deleted.
    pub fn get_entry(&self, id: EntryId) -> Result<Option<Entry>, RunError> {
        Ok(self.history(id)?.pop().map(|stored| stored.entry))
    }

    /// Every version of an entry, oldest first: the last one is the entry.
    pub fn history(&self, id: EntryId) -> Result<Vec<StoredEntry>, RunError> {
        versions(&self.db().read()?, id)
    }

    /// Why the program rejected the entry the last time it was applied, if it did.
    pub fn failure(&self, id: EntryId) -> Result<Option<String>, RunError> {
        let bytes = self.db().read()?.get(Table::Meta, &failed_key(id))?;
        Ok(bytes.map(|b| String::from_utf8_lossy(&b).into_owned()))
    }

    /// Entries matching `query`, in the order they're applied in, as the raw log shows them:
    /// deleted ones included.
    pub fn raw_entries(&self, query: Query) -> Result<Vec<RawEntry>, RunError> {
        let txn = self.db().read()?;
        let found = match query {
            Query::ByIds(ids) => {
                let mut found = Vec::new();
                for id in ids {
                    let versions = versions(&txn, id)?;
                    let count = versions.len();
                    if let Some(current) = versions.into_iter().last() {
                        found.push((current, count));
                    }
                }
                found
            }
            Query::ByTime {
                since,
                until,
                limit,
            } => {
                let lower = order_key(EntryId::first_of(since.unwrap_or(0)));
                let upper = until.map_or(IDS_END.to_vec(), |u| order_key(EntryId::first_of(u)));
                let mut found = slots(&txn, &lower, &upper, usize::MAX)?;
                if let Some(limit) = limit {
                    if since.is_some() {
                        found.truncate(limit);
                    } else {
                        found.drain(..found.len().saturating_sub(limit));
                    }
                }
                found
            }
        };
        found
            .into_iter()
            .map(|(current, versions)| {
                let failure = txn
                    .get(Table::Meta, &failed_key(current.entry.id))?
                    .map(|b| String::from_utf8_lossy(&b).into_owned());
                Ok(RawEntry {
                    current,
                    versions,
                    failure,
                })
            })
            .collect()
    }

    /// Live entries matching `query` (their newest versions), in the order they're applied
    /// in. Deleted entries are left out.
    pub fn entries(&self, query: Query) -> Result<Vec<Entry>, RunError> {
        // deleted entries don't count towards the limit
        let (query, limit, oldest) = match query {
            Query::ByTime {
                since,
                until,
                limit,
            } => (
                Query::ByTime {
                    since,
                    until,
                    limit: None,
                },
                limit,
                since.is_some(),
            ),
            by_ids => (by_ids, None, true),
        };
        let mut entries: Vec<Entry> = self
            .raw_entries(query)?
            .into_iter()
            .map(|raw| raw.current.entry)
            .filter(|entry| !entry.void)
            .collect();
        if let Some(limit) = limit {
            if oldest {
                entries.truncate(limit);
            } else {
                entries.drain(..entries.len().saturating_sub(limit));
            }
        }
        Ok(entries)
    }

    /// Creates an entry here, runs it and stores it. Nothing is stored if the program rejects
    /// it. `when` (seconds) is when the event happened, and defaults to now.
    pub fn add(
        &mut self,
        kind: String,
        values: Vec<(String, rmpv::Value)>,
        when: Option<u64>,
    ) -> Result<Entry, RunError> {
        Ok(self.add_with_report(kind, values, when)?.0)
    }

    /// Like [`Self::add`], also reporting the entries that were replayed after the new one
    /// because it happened before the newest entry. Some may have been rejected by the program
    /// in their new context (e.g. they referred to something the new entry changed).
    pub fn add_with_report(
        &mut self,
        kind: String,
        values: Vec<(String, rmpv::Value)>,
        when: Option<u64>,
    ) -> Result<(Entry, ApplyReport), RunError> {
        let id = self.new_id(when)?;
        // made as its event happens, it's published then
        let version = match when {
            None => id,
            Some(_) => self.clock.next(now_secs()),
        };
        let entry = Entry {
            id,
            version,
            author: self.peer,
            kind,
            values,
            void: false,
        };
        let report = self.process(std::slice::from_ref(&entry))?;
        Ok((entry, report))
    }

    /// An id no entry here has yet.
    fn new_id(&mut self, when: Option<u64>) -> Result<EntryId, RunError> {
        let db = self.db.clone();
        let txn = db.read()?;
        loop {
            let now = now_secs();
            let id = match when {
                Some(when) => self.clock.at(when, now),
                None => self.clock.next(now),
            };
            if txn.scan(Table::Ids, &id.to_bytes())?.is_empty() {
                return Ok(id);
            }
        }
    }

    /// Adds a version of an entry with new contents: same id (so the same time), next version.
    /// Rejected as a whole if the program rejects it. Editing a deleted entry brings it back.
    pub fn edit(
        &mut self,
        id: EntryId,
        kind: String,
        values: Vec<(String, rmpv::Value)>,
    ) -> Result<(Entry, ApplyReport), RunError> {
        let current = self.get_entry(id)?.ok_or(RunError::NotFound(id))?;
        let edit = Entry {
            id,
            version: self.clock.next_after(current.version, now_secs()),
            author: self.peer,
            kind,
            values,
            void: false,
        };
        let report = self.process(std::slice::from_ref(&edit))?;
        Ok((edit, report))
    }

    /// Deletes an entry by adding a void version of it.
    pub fn delete(&mut self, id: EntryId) -> Result<ApplyReport, RunError> {
        let current = match self.get_entry(id)? {
            Some(entry) if !entry.void => entry,
            _ => return Err(RunError::NotFound(id)),
        };
        let void = Entry {
            id,
            version: self.clock.next_after(current.version, now_secs()),
            author: self.peer,
            kind: String::new(),
            values: Vec::new(),
            void: true,
        };
        self.process(&[void])
    }

    /// Makes an older version (by its [`Entry::version_key`]) the entry again, by adding a
    /// new version with its contents.
    pub fn revert(
        &mut self,
        id: EntryId,
        version_key: &[u8],
    ) -> Result<(Entry, ApplyReport), RunError> {
        let versions = self.history(id)?;
        let newest = versions.last().ok_or(RunError::NotFound(id))?.entry.version;
        let old = versions
            .iter()
            .find(|v| v.entry.version_key() == version_key)
            .ok_or(RunError::NotFound(id))?;
        let revert = Entry {
            version: self.clock.next_after(newest, now_secs()),
            author: self.peer,
            ..old.entry.clone()
        };
        let report = self.process(std::slice::from_ref(&revert))?;
        Ok((revert, report))
    }

    /// Stores versions received from `from` without running them; call [`Self::catch_up`]
    /// to apply them. Returns the keys of those that were new.
    pub fn store_entries(
        &mut self,
        entries: Vec<Entry>,
        from: PeerPrefix,
    ) -> Result<Vec<Key>, RunError> {
        let db = self.db.clone();
        let txn = db.write()?;
        let tip = txn.get(Table::Meta, META_TIP)?;
        let mut dirty = txn.get(Table::Meta, META_DIRTY)?;
        let mut accepted = Vec::new();
        let now = now_secs();
        for mut entry in entries {
            if entry.void {
                // void versions have nothing else to them
                entry.kind.clear();
                entry.values.clear();
            }
            let key = Key::of(&entry);
            if txn.get(Table::Entries, &key.0)?.is_some() {
                continue;
            }
            self.clock.observe(entry.version, now);
            let stored = StoredEntry {
                entry,
                from,
                stored_at: now,
            };
            if let Some(order) = Self::insert(&txn, &stored)?
                && tip.as_ref().is_some_and(|tip| order <= *tip)
            {
                lower_dirty(&mut dirty, order);
            }
            accepted.push(key);
        }
        if let Some(dirty) = dirty {
            txn.put(Table::Meta, META_DIRTY, &dirty)?;
        }
        self.save_clock(&txn)?;
        txn.commit()?;
        Ok(accepted)
    }

    fn save_clock(&self, txn: &impl WriteTxn) -> Result<(), RunError> {
        txn.put(Table::Meta, META_CLOCK, &self.clock.latest().to_bytes())?;
        Ok(())
    }

    /// Writes a version. Returns its entry's order key if it's the newest version, in which
    /// case the state has to be recomputed from there.
    fn insert(txn: &impl WriteTxn, stored: &StoredEntry) -> Result<Option<Vec<u8>>, RunError> {
        let key = stored.entry.version_key();
        txn.put(Table::Entries, &key, &rmp_serde::to_vec(stored)?)?;
        let key = flip(&key);
        txn.put(Table::Ids, &key, &[])?;
        let id = stored.entry.id.to_bytes();
        let mut newer = false;
        txn.visit(Table::Ids, &key, &mut |k, _| {
            if k == key {
                return ControlFlow::Continue(());
            }
            newer = k.starts_with(&id);
            ControlFlow::Break(())
        })?;
        Ok((!newer).then(|| order_key(stored.entry.id)))
    }

    /// Stored versions, as sync peers exchange them.
    pub fn entries_for_sync(&self, keys: &[Key]) -> Result<Vec<Entry>, RunError> {
        let txn = self.db().read()?;
        let mut entries = Vec::with_capacity(keys.len());
        for key in keys {
            if let Some(bytes) = txn.get(Table::Entries, &key.0)? {
                entries.push(decode_stored(&bytes)?.entry);
            }
        }
        Ok(entries)
    }

    /// Applies stored entries the state doesn't reflect yet.
    pub fn catch_up(&mut self) -> Result<ApplyReport, RunError> {
        self.process(&[])
    }

    /// Discards the state and all snapshots and rebuilds them from the whole log, e.g. after
    /// the module changed.
    pub fn replay(&mut self) -> Result<ApplyReport, RunError> {
        let txn = self.db().write()?;
        for key in snapshot_keys(&txn)? {
            delete_snapshot(&txn, &key)?;
        }
        txn.put(Table::Meta, META_DIRTY, &[])?;
        txn.put(Table::Meta, META_MODULE, &self.module_hash.0)?;
        txn.commit()?;
        self.catch_up()
    }

    /// Figures out where processing has to start: right after the tip, or, if entries arrived
    /// (or `new` ones go) before it, from the latest snapshot before them.
    fn start(&self, new: &[Entry]) -> Result<Start, RunError> {
        let txn = self.db().read()?;
        let tip = txn.get(Table::Meta, META_TIP)?;
        let mut from = txn.get(Table::Meta, META_DIRTY)?;
        for entry in new {
            let key = order_key(entry.id);
            if tip.as_ref().is_some_and(|tip| key <= *tip) {
                lower_dirty(&mut from, key);
            }
        }

        let Some(from) = from else {
            let since_snapshot = txn
                .get(Table::Meta, META_SINCE_SNAPSHOT)?
                .and_then(|b| Some(u64::from_le_bytes(b.try_into().ok()?)))
                .unwrap_or(0);
            return Ok(Start {
                after: tip,
                base: Overlay::default(),
                since_snapshot,
                stale_from: None,
            });
        };

        // roll back: start from the newest snapshot before `from`, or from nothing
        let mut base = Overlay::default();
        base.clear(&[]);
        let snapshot = snapshot_keys(&txn)?.into_iter().filter(|k| *k < from).max();
        if let Some(snapshot) = &snapshot {
            let prefix = snapshot_prefix(snapshot);
            for (key, value) in txn.scan(Table::Snapshots, &prefix)? {
                base.put(key[prefix.len()..].to_vec(), value);
            }
        }
        trace!("rolling back to {snapshot:?} to apply entries from {from:?}");
        Ok(Start {
            after: snapshot,
            base,
            since_snapshot: 0,
            stale_from: Some(from),
        })
    }

    /// The newest versions of the entries after the one with order key `after` (exclusive),
    /// with their order keys.
    fn entries_after(
        &self,
        after_key: Option<&[u8]>,
        limit: usize,
    ) -> Result<Vec<(Vec<u8>, Entry)>, RunError> {
        let lower = match after_key {
            None => Vec::new(),
            Some(key) => match EntryId::from_bytes(key).and_then(after) {
                Some(lower) => lower,
                None => return Ok(Vec::new()),
            },
        };
        let txn = self.db().read()?;
        Ok(slots(&txn, &lower, &IDS_END, limit)?
            .into_iter()
            .map(|(stored, _)| (order_key(stored.entry.id), stored.entry))
            .collect())
    }

    /// Runs every entry the state doesn't reflect through the program, in order, and commits
    /// the result. `new` versions (made here) aren't stored yet: if the program rejects any of
    /// them, nothing is committed; otherwise they're stored with the rest. Stored entries the
    /// program rejects are no-ops, as they are on every peer.
    fn process(&mut self, new: &[Entry]) -> Result<ApplyReport, RunError> {
        let start = self.start(new)?;
        self.base = start.base;
        let mut progress = Progress {
            last: start.after,
            since_snapshot: start.since_snapshot,
            stale_from: start.stale_from,
            ..Progress::default()
        };
        let mut report = ApplyReport::default();
        let result = self.run_entries(new, &mut progress, &mut report);
        let result = result.and_then(|()| self.commit(&mut progress, new));
        self.base = Overlay::default();
        result.map(|()| report)
    }

    fn run_entries(
        &mut self,
        new: &[Entry],
        progress: &mut Progress,
        report: &mut ApplyReport,
    ) -> Result<(), RunError> {
        let new_ids: HashSet<EntryId> = new.iter().map(|e| e.id).collect();
        let mut pending: Vec<(Vec<u8>, Entry)> =
            new.iter().map(|e| (order_key(e.id), e.clone())).collect();
        pending.sort_by(|a, b| a.0.cmp(&b.0));
        let mut pending = VecDeque::from(pending);

        loop {
            let mut batch = self.entries_after(progress.last.as_deref(), BATCH)?;
            let at_end = batch.len() < BATCH;
            // merge in the new versions that go within this batch: they're newer than what's
            // stored for their entries
            while let Some((key, _)) = pending.front()
                && (at_end || batch.last().is_some_and(|(last, _)| key <= last))
            {
                let item = pending.pop_front().unwrap();
                match batch.binary_search_by(|(k, _)| k.cmp(&item.0)) {
                    Ok(position) => batch[position] = item,
                    Err(position) => batch.insert(position, item),
                }
            }

            for (key, entry) in batch {
                if !entry.void {
                    if let Err(err) = self.execute(&entry)? {
                        if new_ids.contains(&entry.id) {
                            return Err(RunError::Rejected(err));
                        }
                        report.failed.push((entry.id, err.clone()));
                        progress.failures.push((entry.id, err));
                    }
                    report.applied += 1;
                }
                progress.since_snapshot += 1;
                progress.uncommitted += 1;

                if progress.since_snapshot >= self.snapshot_interval {
                    let rows = self.current_state()?;
                    progress.snapshots.push((key.clone(), rows));
                    let excess = progress.snapshots.len().saturating_sub(self.max_snapshots);
                    progress.snapshots.drain(..excess);
                    progress.since_snapshot = 0;
                }
                progress.last = Some(key);
            }

            if at_end && pending.is_empty() {
                return Ok(());
            }
            if new.is_empty() && progress.uncommitted >= COMMIT_EVERY {
                self.commit(progress, &[])?;
            }
        }
    }

    /// The full state as seen by the program right now (stored state plus pending writes).
    fn current_state(&self) -> Result<Vec<Row>, RunError> {
        Ok(self
            .base
            .scan(&[], || self.db.read()?.scan(Table::State, &[]))?)
    }

    fn commit(&mut self, progress: &mut Progress, new: &[Entry]) -> Result<(), RunError> {
        let base = std::mem::take(&mut self.base);
        let txn = self.db().write()?;

        if let Some(from) = progress.stale_from.take() {
            for key in snapshot_keys(&txn)?.into_iter().filter(|k| *k >= from) {
                delete_snapshot(&txn, &key)?;
            }
            // what's applied again may be accepted this time
            for (key, _) in txn.scan(Table::Meta, META_FAILED)? {
                if key[META_FAILED.len()..] >= from[..] {
                    txn.delete(Table::Meta, &key)?;
                }
            }
        }
        for (id, err) in progress.failures.drain(..) {
            txn.put(Table::Meta, &failed_key(id), err.as_bytes())?;
        }
        base.apply(&txn)?;
        for (order, rows) in progress.snapshots.drain(..) {
            txn.put(Table::Meta, &[META_SNAPSHOT, &order].concat(), &[])?;
            let prefix = snapshot_prefix(&order);
            for (key, value) in rows {
                txn.put(Table::Snapshots, &[&prefix[..], &key].concat(), &value)?;
            }
        }
        let snapshots = snapshot_keys(&txn)?;
        for key in &snapshots[..snapshots.len().saturating_sub(self.max_snapshots)] {
            delete_snapshot(&txn, key)?;
        }

        match &progress.last {
            Some(last) => txn.put(Table::Meta, META_TIP, last)?,
            None => txn.delete(Table::Meta, META_TIP)?,
        }
        txn.put(
            Table::Meta,
            META_SINCE_SNAPSHOT,
            &progress.since_snapshot.to_le_bytes(),
        )?;
        txn.delete(Table::Meta, META_DIRTY)?;
        let now = now_secs();
        for entry in new {
            let stored = StoredEntry {
                entry: entry.clone(),
                from: self.peer,
                stored_at: now,
            };
            Self::insert(&txn, &stored)?;
        }
        if !new.is_empty() {
            self.save_clock(&txn)?;
        }
        txn.commit()?;
        progress.uncommitted = 0;
        Ok(())
    }

    /// Runs the program on one entry and, if it succeeds, merges its state writes into `base`.
    /// The outer error is a host failure that must abort processing; the inner one means the
    /// program rejected the entry, which every peer will agree on.
    fn execute(&mut self, entry: &Entry) -> Result<Result<(), String>, RunError> {
        let mut wasm = wasmtime::Store::new(
            &self.engine,
            WasmData {
                result: Ok(()),
                host_error: None,
                db: self.db.clone(),
                base: std::mem::take(&mut self.base),
                pending: Overlay::default(),
                limits: StoreLimitsBuilder::new()
                    .memory_size(DEFAULT_MAX_MEMORY)
                    .build(),
            },
        );
        wasm.limiter(|data| &mut data.limits);
        let result = self.execute_in(&mut wasm, entry);

        let mut data = wasm.into_data();
        self.base = data.base;
        if let Some(err) = data.host_error.take() {
            return Err(RunError::Store(anyhow::anyhow!(err)));
        }
        Ok(match result {
            Ok(()) => {
                self.base.merge(data.pending);
                Ok(())
            }
            Err(err) => Err(format!("{err:#}")),
        })
    }

    fn execute_in(
        &self,
        wasm: &mut wasmtime::Store<WasmData<S>>,
        entry: &Entry,
    ) -> anyhow::Result<()> {
        wasm.set_fuel(self.fuel_per_entry)?;
        let instance = self.linker.instantiate(&mut *wasm, &self.module)?;
        instance
            .get_typed_func::<(), ()>(&mut *wasm, "init")?
            .call(&mut *wasm, ())?;

        // write entry
        let alloc_fn = instance.get_typed_func::<i32, i32>(&mut *wasm, "malloc")?;
        let mem = instance
            .get_memory(&mut *wasm, "memory")
            .ok_or_else(|| anyhow::anyhow!("wasm doesn't export 'memory'"))?;
        let entry_bytes = rmp_serde::to_vec(entry)?;
        let write_ptr = alloc_fn.call(&mut *wasm, entry_bytes.len() as i32)? as u32 as usize;
        mem.write(&mut *wasm, write_ptr, &entry_bytes)?;

        instance
            .get_typed_func::<(i32, i32), ()>(&mut *wasm, "process")?
            .call(&mut *wasm, (write_ptr as i32, entry_bytes.len() as i32))?;

        wasm.data().result.clone().map_err(anyhow::Error::msg)
    }
}

impl<S: Store + 'static> KeySource for RunEnvironment<S> {
    fn keys(&self, lower: &Key, upper: &Key) -> anyhow::Result<Vec<Key>> {
        let rows = self
            .db()
            .read()?
            .range(Table::Entries, &lower.0, &upper.0, usize::MAX)?;
        Ok(rows.into_iter().map(|(key, _)| Key(key)).collect())
    }
}

fn decode_integer(value: &[u8]) -> anyhow::Result<i128> {
    let val = rmpv::decode::read_value(&mut Cursor::new(value))
        .map_err(|_| anyhow::anyhow!("failed to decode value"))?;
    match val {
        rmpv::Value::Integer(n) => {
            if let Some(v) = n.as_i64() {
                Ok(v as i128)
            } else if let Some(v) = n.as_u64() {
                Ok(v as i128)
            } else {
                anyhow::bail!("integer out of range")
            }
        }
        rmpv::Value::Nil => Ok(0),
        _ => anyhow::bail!("expected integer"),
    }
}

fn encode_integer(value: i128) -> anyhow::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let val = if (i64::MIN as i128) <= value && value <= (i64::MAX as i128) {
        rmpv::Value::Integer((value as i64).into())
    } else if value >= 0 && value <= (u64::MAX as i128) {
        rmpv::Value::Integer((value as u64).into())
    } else {
        anyhow::bail!("integer out of range");
    };

    rmpv::encode::write_value(&mut buf, &val)
        .map_err(|_| anyhow::anyhow!("failed to encode value"))?;
    Ok(buf)
}

#[derive(thiserror::Error, Debug)]
pub enum RunError {
    #[error("store: {0:#}")]
    Store(#[from] anyhow::Error),

    #[error("wasm: {0:#}")]
    Wasm(wasmtime::Error),

    #[error("error linking: {0}")]
    Linking(wasmtime::Error),

    #[error("bad wasm code: {0}")]
    BadWasm(String),

    #[error("program rejected the entry: {0}")]
    Rejected(String),

    #[error("entry {0} not found")]
    NotFound(EntryId),

    #[error("failed to encode to messagepack: {0}")]
    MessagePackEncode(#[from] rmp_serde::encode::Error),

    #[error("failed to decode from messagepack: {0}")]
    MessagePackDecode(#[from] rmp_serde::decode::Error),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MemStore, testing::COUNTER_WAT};

    fn path(parts: &[KeyPart]) -> Vec<u8> {
        key::to_bytes(parts)
    }

    fn env(peer: u8) -> RunEnvironment<MemStore> {
        let mut env = RunEnvironment::new(
            std::path::Path::new(""),
            COUNTER_WAT.as_bytes(),
            PeerPrefix([peer; 8]),
        )
        .unwrap();
        env.snapshot_interval = 3;
        env.max_snapshots = 3;
        env
    }

    const REMOTE: PeerPrefix = PeerPrefix([2; 8]);

    /// an entry created elsewhere, as it would arrive from a peer
    fn remote(when: u64, kind: &str) -> Entry {
        let id = EntryId::new(when, fastrand::u16(..), fastrand::u16(..));
        Entry {
            id,
            version: id,
            author: REMOTE,
            kind: kind.into(),
            values: vec![],
            void: false,
        }
    }

    /// a later version of `target`, published `secs` after it
    fn later(target: &Entry, secs: u64) -> EntryId {
        EntryId::new(target.version.secs() + secs, 0, fastrand::u16(..))
    }

    fn remote_void(target: &Entry) -> Entry {
        Entry {
            version: later(target, 1),
            kind: String::new(),
            void: true,
            ..target.clone()
        }
    }

    /// the counter program counts entries and records the encoded size of the last one
    fn size_of(entry: &Entry) -> u64 {
        rmp_serde::to_vec(entry).unwrap().len() as u64
    }

    fn state<S: Store>(env: &RunEnvironment<S>) -> serde_json::Value {
        env.state_json("").unwrap()
    }

    #[test]
    fn another_module_keeps_the_log_and_rebuilds_the_state() {
        let mut env = env(1);
        let id = env.program_id();
        assert_ne!(
            id,
            RunEnvironment::<MemStore>::new(
                std::path::Path::new(""),
                COUNTER_WAT.as_bytes(),
                PeerPrefix([1; 8]),
            )
            .unwrap()
            .program_id()
        );
        for kind in ["a", "b", "c"] {
            env.add(kind.into(), vec![], None).unwrap();
        }
        assert_eq!(env.state_json("c").unwrap(), 3);

        // rejects every entry
        let strict = COUNTER_WAT.replace("(i32.const 100)", "(i32.const 1)");
        env.set_module(strict.as_bytes()).unwrap();
        assert_eq!(env.module_hash(), ModuleHash::of(strict.as_bytes()));
        let report = env.replay().unwrap();
        assert_eq!(report.failed.len(), 3);
        assert_eq!(env.state_json("c").unwrap(), serde_json::Value::Null);
        assert_eq!(env.entries(Query::ALL).unwrap().len(), 3);
        assert_eq!(env.program_id(), id);
    }

    #[test]
    fn applies_in_event_order_whatever_the_arrival_order() {
        // created in this order, but they happened in a different one
        let entries: Vec<Entry> = (0..20)
            .map(|i| remote(1000 + (i * 7) % 20, &"k".repeat(1 + (i as usize % 5))))
            .collect();
        let last_event = entries.iter().max_by_key(|e| e.id).unwrap();
        let expected = serde_json::json!({ "c": 20, "last": size_of(last_event) });

        let mut in_order = env(9);
        in_order.store_entries(entries.clone(), REMOTE).unwrap();
        assert_eq!(in_order.catch_up().unwrap().applied, 20);
        assert_eq!(state(&in_order), expected);

        // one at a time, newest first, catching up after each: every arrival rolls back
        let mut reversed = env(9);
        for e in entries.iter().rev() {
            reversed.store_entries(vec![e.clone()], REMOTE).unwrap();
            reversed.catch_up().unwrap();
        }
        assert_eq!(state(&reversed), expected);

        // shuffled batches
        let mut shuffled = env(9);
        for chunk in [
            &entries[10..15],
            &entries[0..3],
            &entries[15..20],
            &entries[3..10],
        ] {
            shuffled.store_entries(chunk.to_vec(), REMOTE).unwrap();
            shuffled.catch_up().unwrap();
        }
        assert_eq!(state(&shuffled), expected);

        shuffled.replay().unwrap();
        assert_eq!(state(&shuffled), expected);

        let ids: Vec<EntryId> = shuffled
            .entries(Query::ALL)
            .unwrap()
            .iter()
            .map(|e| e.id)
            .collect();
        assert!(ids.is_sorted());
    }

    /// the same out-of-order scenario on the on-disk backends, reopening the store halfway
    fn disk_backend_scenario<S: Store + 'static>() {
        let dir = tempfile::tempdir().unwrap();
        let open = || {
            let mut env =
                RunEnvironment::<S>::new(dir.path(), COUNTER_WAT.as_bytes(), PeerPrefix([1; 8]))
                    .unwrap();
            env.snapshot_interval = 2;
            env
        };
        let entries: Vec<Entry> = (0..9)
            .map(|i| remote(10 + i, &"k".repeat(1 + i as usize)))
            .collect();
        {
            let mut env = open();
            env.store_entries(entries[4..].to_vec(), REMOTE).unwrap();
            env.catch_up().unwrap();
        }
        let mut env = open();
        env.store_entries(entries[..4].to_vec(), REMOTE).unwrap();
        env.catch_up().unwrap();
        assert_eq!(
            state(&env),
            serde_json::json!({ "c": 9, "last": size_of(&entries[8]) })
        );
        env.delete(entries[8].id).unwrap();
        assert_eq!(
            state(&env),
            serde_json::json!({ "c": 8, "last": size_of(&entries[7]) })
        );
        // the clock survives reopening, and adding after it applies only what's new
        let latest = env.clock.latest();
        drop(env);
        let mut env = open();
        assert!(env.clock.latest() >= latest);
        let (_, report) = env.add_with_report("k".into(), vec![], None).unwrap();
        assert_eq!(report.applied, 1);
        assert_eq!(state(&env)["c"], 9);

        // visiting from past the last key finds nothing
        let txn = env.db().read().unwrap();
        let mut seen = 0;
        txn.visit(Table::Ids, &IDS_END, &mut |_, _| {
            seen += 1;
            ControlFlow::Continue(())
        })
        .unwrap();
        assert_eq!(seen, 0);
    }

    #[cfg(feature = "backend-redb")]
    #[test]
    fn redb_backend() {
        disk_backend_scenario::<crate::RedbStore>();
    }

    #[cfg(feature = "backend-libmdbx")]
    #[test]
    fn mdbx_backend() {
        disk_backend_scenario::<crate::MdbxStore>();
    }

    #[test]
    fn ids_follow_the_clock() {
        let mut env = env(1);
        let a = env.add("a".into(), vec![], None).unwrap();
        let b = env.add("b".into(), vec![], None).unwrap();
        assert!(b.id > a.id);
        assert_eq!(a.author, PeerPrefix([1; 8]));
        // an entry from a peer whose clock is ahead pushes ours
        let ahead = remote(now_secs() + 30, "c");
        env.store_entries(vec![ahead.clone()], REMOTE).unwrap();
        let d = env.add("d".into(), vec![], None).unwrap();
        assert!(d.id > ahead.id);
        // backdated entries keep their time, and are published now
        let old = env.add("e".into(), vec![], Some(1000)).unwrap();
        assert_eq!(old.when(), 1000);
        assert!(old.version > d.version);
        // an entry made now is published as it's made
        assert_eq!(d.version, d.id);
        // edits are published after every version seen, even one from a clock too far ahead
        // to be observed
        let future = Entry {
            version: EntryId::new(now_secs() + 100_000, 0, 0),
            kind: "f".into(),
            ..d.clone()
        };
        env.store_entries(vec![future.clone()], REMOTE).unwrap();
        env.catch_up().unwrap();
        let (edit, _) = env.edit(d.id, "g".into(), vec![]).unwrap();
        assert!(edit.version > future.version);
        assert_eq!(env.get_entry(d.id).unwrap(), Some(edit));
        // which didn't move the clock
        assert!(env.add("h".into(), vec![], None).unwrap().when() < now_secs() + 100);
    }

    #[test]
    fn rejected_local_entries_are_not_stored() {
        let mut env = env(1);
        env.add("short".into(), vec![], Some(10)).unwrap();
        let err = env.add("x".repeat(80), vec![], Some(20)).unwrap_err();
        assert!(matches!(err, RunError::Rejected(_)), "{err}");
        // also when it would have to be inserted before the tip
        assert!(env.add("x".repeat(80), vec![], Some(5)).is_err());
        assert_eq!(env.entries(Query::ALL).unwrap().len(), 1);
        assert_eq!(state(&env)["c"], 1);
    }

    #[test]
    fn rejected_remote_entries_are_no_ops_until_fixed() {
        let mut env = env(1);
        let bad = remote(5, &"x".repeat(80));
        env.store_entries(vec![remote(1, "a"), bad.clone(), remote(9, "b")], REMOTE)
            .unwrap();
        let report = env.catch_up().unwrap();
        assert_eq!(report.applied, 3);
        assert_eq!(report.failed, vec![(bad.id, "too long".to_string())]);
        assert_eq!(state(&env)["c"], 2);
        assert_eq!(env.failure(bad.id).unwrap().as_deref(), Some("too long"));

        // fixing it by editing it
        env.edit(bad.id, "fine".into(), vec![]).unwrap();
        assert_eq!(state(&env)["c"], 3);
        assert_eq!(env.failure(bad.id).unwrap(), None);
    }

    #[test]
    fn backdated_entries_report_what_they_break() {
        let mut env = env(1);
        env.add("a".into(), vec![], Some(100)).unwrap();
        let (_, report) = env.add_with_report("b".into(), vec![], Some(50)).unwrap();
        assert_eq!(report.applied, 2);
        assert!(report.failed.is_empty());
    }

    #[test]
    fn edits_deletes_and_reverts_are_versions() {
        let mut env = env(1);
        let a = env.add("a".into(), vec![], Some(100)).unwrap();
        let b = env.add("bb".into(), vec![], Some(200)).unwrap();
        assert_eq!(state(&env)["last"], size_of(&b));

        // an edit keeps the id, and so the time and place in the order
        let (a2, _) = env.edit(a.id, "aaaa".into(), vec![]).unwrap();
        assert_eq!(a2.id, a.id);
        assert!(a2.version > b.version);
        assert_eq!(
            env.entries(Query::ALL).unwrap(),
            vec![a2.clone(), b.clone()]
        );
        assert_eq!(
            state(&env),
            serde_json::json!({ "c": 2, "last": size_of(&b) })
        );

        let (b2, _) = env.edit(b.id, "b2".into(), vec![]).unwrap();
        assert_eq!(state(&env)["last"], size_of(&b2));

        // a rejected edit leaves the entry as it was
        assert!(env.edit(b.id, "x".repeat(80), vec![]).is_err());
        assert_eq!(env.get_entry(b.id).unwrap(), Some(b2.clone()));

        env.delete(b.id).unwrap();
        assert_eq!(
            state(&env),
            serde_json::json!({ "c": 1, "last": size_of(&a2) })
        );
        assert!(matches!(env.delete(b.id), Err(RunError::NotFound(_))));
        assert_eq!(env.entries(Query::ALL).unwrap(), vec![a2.clone()]);

        // every version is kept, and any can be brought back
        let history = env.history(b.id).unwrap();
        assert_eq!(history.len(), 3);
        assert!(history.iter().all(|v| v.from == PeerPrefix([1; 8])));
        assert!(history[2].entry.void);
        let (b3, _) = env.revert(b.id, &b.version_key()).unwrap();
        assert_eq!(b3.kind, "bb");
        assert!(b3.version > history[2].entry.version);
        assert_eq!(
            state(&env),
            serde_json::json!({ "c": 2, "last": size_of(&b3) })
        );

        let raw = env.raw_entries(Query::ALL).unwrap();
        assert_eq!(raw.len(), 2);
        assert_eq!(raw[1].versions, 4);
    }

    #[test]
    fn versions_can_arrive_in_any_order() {
        let mut env = env(1);
        let a = remote(10, "a");
        let b = remote(20, "bb");
        // b's deletion arrives before b
        env.store_entries(vec![remote_void(&b), a.clone()], REMOTE)
            .unwrap();
        env.catch_up().unwrap();
        env.store_entries(vec![b.clone()], PeerPrefix([3; 8]))
            .unwrap();
        env.catch_up().unwrap();
        assert_eq!(
            state(&env),
            serde_json::json!({ "c": 1, "last": size_of(&a) })
        );
        // whoever sent each version is remembered
        let froms: Vec<PeerPrefix> = env.history(b.id).unwrap().iter().map(|v| v.from).collect();
        assert_eq!(froms, vec![PeerPrefix([3; 8]), REMOTE]);

        // concurrent edits: the one published last wins everywhere, whatever the arrival order
        let edit = |author: u8, kind: &str, secs: u64| Entry {
            version: later(&a, secs),
            author: PeerPrefix([author; 8]),
            kind: kind.into(),
            ..a.clone()
        };
        env.store_entries(vec![edit(7, "from-7", 5)], REMOTE)
            .unwrap();
        env.catch_up().unwrap();
        env.store_entries(vec![edit(4, "from-4", 9)], REMOTE)
            .unwrap();
        env.catch_up().unwrap();
        assert_eq!(env.get_entry(a.id).unwrap().unwrap().kind, "from-4");
        // and one published before the newest one is history right away
        env.store_entries(vec![edit(8, "from-8", 7)], REMOTE)
            .unwrap();
        env.catch_up().unwrap();
        assert_eq!(env.get_entry(a.id).unwrap().unwrap().kind, "from-4");
        assert_eq!(env.history(a.id).unwrap().len(), 4);
        // and a version that's already there is no news
        assert!(env.store_entries(vec![a], REMOTE).unwrap().is_empty());
    }

    #[test]
    fn snapshots_are_bounded_and_invalidated() {
        let mut env = env(1);
        for i in 0..30 {
            env.store_entries(vec![remote(100 + i, "a")], REMOTE)
                .unwrap();
        }
        env.catch_up().unwrap();
        let snapshots = snapshot_keys(&env.db().read().unwrap()).unwrap();
        assert_eq!(snapshots.len(), 3);

        // an entry in the middle of the snapshot range drops the snapshots after it, and
        // processing resumes from the one before it
        env.store_entries(vec![remote(125, "b")], REMOTE).unwrap();
        let report = env.catch_up().unwrap();
        assert!(report.applied <= 8, "replayed {} entries", report.applied);
        assert_eq!(state(&env)["c"], 31);
    }

    #[test]
    fn stores_with_counted_versions_are_migrated() {
        let db = MemStore::default();
        let old = |id: EntryId, version: u32, kind: &str| {
            // the old Entry: a u32 version, and keys led by the id
            let entry = (
                id,
                version,
                PeerPrefix([2; 8]),
                kind,
                Vec::<(String, rmpv::Value)>::new(),
                false,
            );
            let stored = (entry, REMOTE, 0u64);
            let key = [&id.to_bytes()[..], &version.to_be_bytes(), &[2; 8], &[0; 8]].concat();
            (key, rmp_serde::to_vec(&stored).unwrap())
        };
        let (a, b) = (EntryId::new(10, 0, 0), EntryId::new(20, 0, 0));
        {
            let txn = db.write().unwrap();
            for (key, value) in [old(a, 0, "a"), old(b, 0, "b"), old(b, 1, "bb")] {
                txn.put(Table::Entries, &key, &value).unwrap();
            }
            txn.commit().unwrap();
        }
        let db = Arc::new(db);
        assert!(RunEnvironment::<MemStore>::migrate(&db).unwrap());
        let txn = db.read().unwrap();
        assert_eq!(txn.scan(Table::Entries, &[]).unwrap().len(), 3);
        let versions = versions(&txn, b).unwrap();
        let kinds: Vec<&str> = versions.iter().map(|v| v.entry.kind.as_str()).collect();
        assert_eq!(kinds, ["b", "bb"]);
        assert_eq!(versions[0].entry.version, b);
        assert_eq!(versions[1].entry.version, EntryId(b.0 + 1));
        drop(txn);
        // once
        assert!(!RunEnvironment::<MemStore>::migrate(&db).unwrap());
    }

    #[test]
    fn overlay_masks_cleared_rows() {
        let db = MemStore::default();
        {
            let txn = db.write().unwrap();
            txn.put(
                Table::State,
                &path(&[KeyPart::Field("a"), KeyPart::Field("x")]),
                b"1",
            )
            .unwrap();
            txn.put(
                Table::State,
                &path(&[KeyPart::Field("a"), KeyPart::Field("y")]),
                b"2",
            )
            .unwrap();
            txn.put(Table::State, &path(&[KeyPart::Field("b")]), b"3")
                .unwrap();
            txn.commit().unwrap();
        }

        let mut overlay = Overlay::default();
        overlay.clear(&path(&[KeyPart::Field("a")]));
        overlay.put(
            path(&[KeyPart::Field("a"), KeyPart::Field("z")]),
            b"4".to_vec(),
        );

        let read = db.read().unwrap();
        let rows = overlay.scan(&[], || read.scan(Table::State, &[])).unwrap();
        assert_eq!(
            rows,
            vec![
                (
                    path(&[KeyPart::Field("a"), KeyPart::Field("z")]),
                    b"4".to_vec()
                ),
                (path(&[KeyPart::Field("b")]), b"3".to_vec()),
            ]
        );

        let txn = db.write().unwrap();
        overlay.apply(&txn).unwrap();
        txn.commit().unwrap();
        assert_eq!(db.read().unwrap().scan(Table::State, &[]).unwrap(), rows);
    }

    #[test]
    fn overlay_merge_keeps_order() {
        let mut base = Overlay::default();
        base.put(
            path(&[KeyPart::Field("a"), KeyPart::Field("x")]),
            b"1".to_vec(),
        );
        base.put(path(&[KeyPart::Field("b")]), b"2".to_vec());

        let mut newer = Overlay::default();
        newer.clear(&path(&[KeyPart::Field("a")]));
        newer.put(
            path(&[KeyPart::Field("a"), KeyPart::Field("y")]),
            b"3".to_vec(),
        );
        base.merge(newer);

        let rows = base.scan(&[], || Ok(vec![])).unwrap();
        assert_eq!(
            rows,
            vec![
                (
                    path(&[KeyPart::Field("a"), KeyPart::Field("y")]),
                    b"3".to_vec()
                ),
                (path(&[KeyPart::Field("b")]), b"2".to_vec()),
            ]
        );
    }
}
