use crate::author::{self, Author};
use crate::ids::{LedgerId, ModuleHash};
use crate::ledger::{self, Config, Cutoff, InvalidConfig, Lineage, Rule, SignedConfig};
use crate::store::{ReadTxn, Row, Store, Table, WriteTxn};
use crate::store_overlay::after_prefix;
use crate::sync::{Key, KeySource};
use log::{trace, warn};
use almanac_common::entry::{Entry, EntryId, Hlc, PeerPrefix, StoredEntry, VERSION_KEY_LEN};
use almanac_common::key::{self, KeyPart};
use almanac_common::report::EntriesQuery;
use almanac_common::state::State;
use almanac_common::{Opcode, rmp_json, value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::io::Cursor;
use std::ops::{Bound, ControlFlow};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use wasmtime::{
    Caller, Engine, Linker, Memory, Module, StoreLimits, StoreLimitsBuilder, TypedFunc,
};

/// Instructions (roughly) a single entry may execute before it's aborted, where others' code
/// runs (see [`limit_fuel`]).
pub const DEFAULT_FUEL_PER_ENTRY: u64 = 1_000_000_000;
/// How many times the default fuel wasm gets on one's own machine.
pub const LOCAL_FUEL_FACTOR: u64 = 100;

static LIMITED_FUEL: AtomicBool = AtomicBool::new(false);

/// Holds the wasm run from then on to the default fuel, for hosts that run others' code.
pub fn limit_fuel() {
    LIMITED_FUEL.store(true, Ordering::Relaxed);
}

/// The fuel wasm gets, where it's `default` for others' code.
pub(crate) fn fuel(default: u64) -> u64 {
    match LIMITED_FUEL.load(Ordering::Relaxed) {
        true => default,
        false => default.saturating_mul(LOCAL_FUEL_FACTOR),
    }
}
/// Maximum linear memory a state module instance may grow to.
pub const DEFAULT_MAX_MEMORY: usize = 256 * 1024 * 1024;
/// Memory past which the running state module is started again (see [`Running`]).
const RESTART_MEMORY: usize = 64 * 1024 * 1024;
/// The snapshots of the state kept: about 500, 1000, 2000, 4000, 6000 and 8000 entries back.
/// Inserting an entry older than all of them replays the whole log.
pub const DEFAULT_SNAPSHOTS: Snapshots = Snapshots {
    every: 500,
    oldest: 8050,
    gaps: &[(1200, 600), (2600, 1200), (u64::MAX, 2200)],
};
/// The snapshots a simulated ledger keeps (see [`RunEnvironment::simulate`]).
const SIMULATED_SNAPSHOTS: Snapshots = Snapshots {
    every: 500,
    oldest: 1050,
    gaps: &[(u64::MAX, 600)],
};

/// When the state is snapshotted, and which snapshots are kept. Snapshots are only taken of the
/// state at the end of a run, never of the states it passes through, and dropped as they age:
/// none is taken again once dropped.
#[derive(Clone, Copy, Debug)]
pub struct Snapshots {
    /// a run's end is snapshotted when the newest snapshot is at least this many entries back
    pub every: u64,
    /// those older than this many entries are dropped
    pub oldest: u64,
    /// (age, gap): a snapshot is dropped if the ones on both sides of it are at most `gap`
    /// entries apart, the older one being up to `age` entries back
    pub gaps: &'static [(u64, u64)],
}

impl Snapshots {
    /// Which of the snapshots at these ages (oldest first) it keeps.
    fn kept(&self, ages: &[u64]) -> Vec<bool> {
        let mut kept: Vec<bool> = ages.iter().map(|age| *age <= self.oldest).collect();
        let gap = |age| (self.gaps.iter()).find(|g| age <= g.0).map_or(0, |g| g.1);
        // the oldest and the newest stay; each is weighed against its kept neighbours
        let mut older = kept.iter().position(|k| *k);
        for i in older.map_or(ages.len(), |o| o + 1)..ages.len().saturating_sub(1) {
            let Some(o) = older else { break };
            if ages[o] - ages[i + 1] <= gap(ages[o]) {
                kept[i] = false;
            } else {
                older = Some(i);
            }
        }
        kept
    }
}

/// What a state module exports; views and schemas export their handlers instead of `process` (see
/// [`crate::ViewSession`]).
const STATE_EXPORTS: &[&str] = &["memory", "malloc", "init", "process"];
const BATCH: usize = 1024;
/// Entries applied per transaction while catching up, which bounds the memory pending writes use.
const COMMIT_EVERY: usize = 4096;

/// id of the last entry the state reflects
const META_TIP: &[u8] = b"tip";
/// id of the oldest entry at or before the tip that isn't reflected correctly in the state
/// (because a version of it arrived late, or was made here)
const META_DIRTY: &[u8] = b"dirty";
/// entries up to the tip
const META_COUNT: &[u8] = b"count";
/// what older stores kept instead of the count
const META_SINCE_SNAPSHOT: &[u8] = b"since_snapshot";
/// `snapshot:` ++ entry id: a snapshot of the state right after that entry, with how many
/// entries there are up to it
const META_SNAPSHOT: &[u8] = b"snapshot:";
/// `failed:` ++ entry id => why the state module skipped the entry the last time it was applied
const META_FAILED: &[u8] = b"failed:";
/// the entry the state module halted at (its id, then why): its state stops right before it
const META_HALTED: &[u8] = b"halted";
/// the newest id made or seen here, which the clock that makes ids starts from
const META_CLOCK: &[u8] = b"clock";
/// the ledger's [`Lineage`], messagepack: every config it had
const META_LINEAGE: &[u8] = b"lineage";
/// the version of the config the state was built under, which is rebuilt under another
const META_BUILT: &[u8] = b"built";
/// the [`Cutoff`] the log was settled against, messagepack: until it's the config's, the log
/// syncs only to settle
const META_SETTLED: &[u8] = b"settled";
/// `refused:` ++ version key => why the rule refused that version, which syncs count as had
const META_REFUSED: &[u8] = b"refused:";

/// The WASM of modules, by their hash.
pub type Modules = BTreeMap<ModuleHash, Vec<u8>>;

/// One of the modules the ledger runs, compiled.
#[derive(Clone)]
pub(crate) struct Compiled {
    pub(crate) hash: ModuleHash,
    pub(crate) module: Module,
}

/// Where an entry goes in the order entries are applied in: its id, big-endian.
fn order_key(id: EntryId) -> Vec<u8> {
    id.to_bytes().to_vec()
}
/// Entries are processed in the order of their ids, which is when their events happened. They
/// can arrive in any order, e.g. from other peers or backdated: those that go before the newest
/// applied one roll the state back to a snapshot and replay from there. Entries are immutable,
/// but have versions: editing one adds a new version of it, deleting one adds a void version,
/// and the newest version is the one applied. Every version is kept, to audit and revert to.
///
/// The ledger's state module runs every entry, building the ledger's state.
pub struct RunEnvironment<S: Store + 'static> {
    pub(crate) engine: Engine,
    /// the state module of the config in effect
    pub(crate) state: Compiled,
    /// its views, by name, in its order
    pub(crate) views: Vec<(String, Compiled)>,
    /// what describes its entries
    pub(crate) schema: Option<Compiled>,
    /// every config the ledger had, the last in effect
    lineage: Lineage,
    /// its rule
    rule: Rule,
    linker: Linker<WasmData<S>>,
    pub(crate) db: Arc<S>,
    /// writes of entries already applied in this batch, not yet committed
    base: Overlay,
    /// this device, which makes and signs the versions made here
    author: Author,
    clock: Hlc,
    pub fuel_per_entry: u64,
    pub snapshots: Snapshots,
    /// the fuel its state module has burned on entries since it was opened, for hosts that charge
    /// for it: shared, so they can read it without waiting for the environment
    fuel_spent: Arc<AtomicU64>,
    running: Option<Running<S>>,
}

impl<S: Store + 'static> std::fmt::Debug for RunEnvironment<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<RunEnvironment {:?}>", self.author)
    }
}

/// What a state module instance can reach while processing an entry: `base` is lent to it.
struct WasmData<S> {
    /// what the state module said to do instead of applying the entry, if anything
    stop: Option<Stop>,
    /// set when a host function failed for reasons that aren't the state module's fault
    host_error: Option<String>,
    db: Arc<S>,
    /// writes of entries already applied in this batch, not yet committed
    base: Overlay,
    /// writes of the entry being processed, merged into `base` if it succeeds
    pending: Overlay,
    limits: StoreLimits,
}

/// The state module, instantiated once and given entry after entry. It starts again when it
/// changes, when it traps, and when its memory grows past [`RESTART_MEMORY`]: modules built with
/// older SDKs leak each entry's buffer. Instances are only freed with their wasmtime store.
struct Running<S: 'static> {
    hash: ModuleHash,
    store: wasmtime::Store<WasmData<S>>,
    malloc: TypedFunc<i32, i32>,
    process: TypedFunc<(i32, i32), ()>,
    memory: Memory,
}

impl<S> Running<S> {
    fn process(&mut self, entry: &Entry) -> anyhow::Result<()> {
        let bytes = entry.process_bytes();
        let ptr = self.malloc.call(&mut self.store, bytes.len() as i32)?;
        self.memory
            .write(&mut self.store, ptr as u32 as usize, &bytes)?;
        self.process
            .call(&mut self.store, (ptr, bytes.len() as i32))
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct ApplyReport {
    /// entries run through the state module (including those that failed)
    pub applied: usize,
    /// entries the rule didn't allow or the state module skipped, and why: they're kept in the log
    /// but have no effect on the state
    pub failed: Vec<(EntryId, String)>,
    /// which of those the state module skipped
    pub rejected: Vec<EntryId>,
    /// the entry the state module halted at, and why: the state stops right before it
    pub halted: Option<(EntryId, String)>,
}

/// What a change (a new entry, an edit, a deletion) does to the entries besides the one it
/// changes, which it can't tell from the entry itself: an entry after it that needed what it
/// changes is now rejected, say. Found with [`RunEnvironment::check_add`] and the like, which
/// run the change and replay what follows without storing anything.
///
/// Entries stored but not applied yet (that arrived while the state module was halted, say) are
/// applied too, and count if the state module rejects them.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Impact {
    /// entries the state module would reject, which it didn't the last time it applied them, and
    /// why
    pub rejected: Vec<(EntryId, String)>,
    /// the entry the state module would halt at, which it isn't halted at now, and why
    pub halted: Option<(EntryId, String)>,
}

impl Impact {
    pub fn is_empty(&self) -> bool {
        self.rejected.is_empty() && self.halted.is_none()
    }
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

    /// The last key under `prefix` it writes that `shown` lets through.
    fn last_under(&self, prefix: &[u8], shown: impl Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
        let end = after_prefix(prefix);
        let end = end.as_deref().map_or(Bound::Unbounded, Bound::Excluded);
        (self.writes.range::<[u8], _>((Bound::Included(prefix), end)))
            .rev()
            .map(|(k, _)| k)
            .find(|k| shown(k))
            .cloned()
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

    /// Writes it to the state.
    fn apply(&self, txn: &impl WriteTxn) -> anyhow::Result<()> {
        for prefix in &self.cleared {
            let bounds = (Bound::Included(&prefix[..]), Bound::Unbounded);
            let under = (self.writes.range::<[u8], _>(bounds))
                .take_while(|(k, _)| k.starts_with(prefix))
                .map(|(k, v)| (&k[prefix.len()..], &v[..]));
            replace_rows(txn, Table::State, prefix, under)?;
        }
        for (key, value) in self.writes.iter().filter(|(k, _)| !self.is_cleared(k)) {
            txn.put(Table::State, key, value)?;
        }
        Ok(())
    }
}

/// Makes the rows of `table` under `prefix` be `rows` (keys relative to it, in order), touching
/// only those that differ from what's stored.
fn replace_rows<'a>(
    txn: &impl WriteTxn,
    table: Table,
    prefix: &[u8],
    rows: impl IntoIterator<Item = (&'a [u8], &'a [u8])>,
) -> anyhow::Result<()> {
    let mut rows = rows.into_iter().peekable();
    let (mut puts, mut deletes) = (Vec::new(), Vec::new());
    txn.visit(table, prefix, &mut |key, value| {
        let Some(rel) = key.strip_prefix(prefix) else {
            return ControlFlow::Break(());
        };
        while let Some(row) = rows.next_if(|(k, _)| *k < rel) {
            puts.push(row);
        }
        match rows.next_if(|(k, _)| *k == rel) {
            Some((_, v)) if v == value => {}
            Some(row) => puts.push(row),
            None => deletes.push(key.to_vec()),
        }
        ControlFlow::Continue(())
    })?;
    puts.extend(rows);
    for key in deletes {
        txn.delete(table, &key)?;
    }
    for (rel, value) in puts {
        txn.put(table, &[prefix, rel].concat(), value)?;
    }
    Ok(())
}

/// Marks errors that come from the host (the store), as opposed to the state module.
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

/// Records host failures so they abort processing instead of counting as a state module error.
fn note_host_failure<S>(
    caller: &mut Caller<'_, WasmData<S>>,
    err: anyhow::Error,
) -> wasmtime::Error {
    if let Some(failure) = err.downcast_ref::<HostFailure>() {
        caller.data_mut().host_error = Some(failure.0.clone());
    }
    err
}

/// The stored state under `prefix`, with full keys.
pub(crate) fn stored_state(txn: &impl ReadTxn, prefix: &[u8]) -> anyhow::Result<Vec<Row>> {
    txn.scan(Table::State, prefix)
}

/// Whether any state row is under `prefix`.
fn has_state(txn: &impl ReadTxn, prefix: &[u8]) -> anyhow::Result<bool> {
    let mut found = false;
    txn.visit(Table::State, prefix, &mut |k, _| {
        found = k.starts_with(prefix);
        ControlFlow::Break(())
    })?;
    Ok(found)
}

/// State rows under `prefix`, with keys relative to it, as the state module currently sees them.
fn scan_relative<S: Store>(data: &WasmData<S>, prefix: &[u8]) -> anyhow::Result<Vec<Row>> {
    let mut rows = data.pending.scan(prefix, || {
        data.base.scan(prefix, || {
            let read = || stored_state(&data.db.read()?, prefix);
            read().map_err(|e: anyhow::Error| HostFailure(format!("{e:#}")).into())
        })
    })?;
    for (key, _) in rows.iter_mut() {
        key.drain(..prefix.len());
    }
    Ok(rows)
}

/// The last state key under `prefix`, relative to it, as the state module currently sees it.
fn last_relative<S: Store>(data: &WasmData<S>, prefix: &[u8]) -> anyhow::Result<Option<Vec<u8>>> {
    let (pending, base) = (&data.pending, &data.base);
    let mut last = pending.last_under(prefix, |_| true);
    if !pending.is_cleared(prefix) {
        last = last.max(base.last_under(prefix, |k| !pending.is_cleared(k)));
        if !base.is_cleared(prefix) {
            let shown = |k: &[u8]| !base.is_cleared(k) && !pending.is_cleared(k);
            last = last.max(last_stored(&data.db.read()?, prefix, shown)?);
        }
    }
    Ok(last.map(|k| k[prefix.len()..].to_vec()))
}

/// The last stored state key under `prefix` that `shown` lets through.
fn last_stored(
    txn: &impl ReadTxn,
    prefix: &[u8],
    shown: impl Fn(&[u8]) -> bool,
) -> anyhow::Result<Option<Vec<u8>>> {
    let Some(end) = after_prefix(prefix) else {
        let rows = stored_state(txn, prefix)?;
        return Ok(rows.into_iter().rev().map(|(k, _)| k).find(|k| shown(k)));
    };
    let mut found = None;
    txn.visit_back(Table::State, &end, &mut |k, _| {
        if !k.starts_with(prefix) {
            return ControlFlow::Break(());
        }
        if shown(k) {
            found = Some(k.to_vec());
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    })?;
    Ok(found)
}

/// The index of the last element of the sequence at `path`, if it has any.
fn last_index<S: Store>(data: &WasmData<S>, path: &[u8], op: &str) -> anyhow::Result<Option<u32>> {
    let Some(rel_key) = last_relative(data, path)? else {
        return Ok(None);
    };
    match key::decode_part(&rel_key, &mut 0)? {
        KeyPart::Index(i) => Ok(Some(i)),
        KeyPart::Field(_) => anyhow::bail!("{op} target is a map, not a sequence"),
    }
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
            let next = last_index(data, path, "push")?.map_or(0, |last| last + 1);
            let index = key::to_bytes(&[KeyPart::Index(next)]);
            for (rel_key, value) in rows {
                data.pending
                    .put([path, &index, rel_key].concat(), value.to_vec());
            }
        }
        Opcode::Pop => {
            // drop the last element of the sequence at `path`, if there is one
            if let Some(last) = last_index(data, path, "pop")? {
                data.pending
                    .clear(&[path, &key::to_bytes(&[KeyPart::Index(last)])].concat());
            }
        }
        Opcode::Remove | Opcode::SwapRemove => {
            // `path` names an element of a sequence, which is taken out of it like `Vec::remove`
            // (the ones after move down) or `Vec::swap_remove` (the last one takes its place)
            let (list, at) = split_index(path)?;
            let mut elements = list_elements(data, list, "remove")?;
            let Some(&last) = elements.keys().next_back() else {
                anyhow::bail!("remove target {at} is past the end of an empty sequence");
            };
            if !elements.contains_key(&at) {
                anyhow::bail!("remove target {at} isn't in the sequence");
            }
            let element = |i: u32| [list, &key::to_bytes(&[KeyPart::Index(i)])].concat();
            let moved: Vec<(u32, u32)> = match opcode {
                Opcode::Remove => (at + 1..=last).map(|i| (i, i - 1)).collect(),
                _ if at == last => Vec::new(),
                _ => vec![(last, at)],
            };
            data.pending.clear(&element(at));
            for &(from, _) in &moved {
                data.pending.clear(&element(from));
            }
            for (from, to) in moved {
                for (rel_key, value) in elements.remove(&from).unwrap_or_default() {
                    data.pending.put([element(to), rel_key].concat(), value);
                }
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

/// The elements of the sequence at `path` by index, each as its rows with keys relative to it.
fn list_elements<S: Store>(
    data: &WasmData<S>,
    path: &[u8],
    op: &str,
) -> anyhow::Result<BTreeMap<u32, Vec<Row>>> {
    let mut elements: BTreeMap<u32, Vec<Row>> = BTreeMap::new();
    for (rel_key, value) in scan_relative(data, path)? {
        let mut at = 0;
        match key::decode_part(&rel_key, &mut at)? {
            KeyPart::Index(i) => elements
                .entry(i)
                .or_default()
                .push((rel_key[at..].to_vec(), value)),
            KeyPart::Field(_) => anyhow::bail!("{op} target is a map, not a sequence"),
        }
    }
    Ok(elements)
}

/// Splits a path that ends in an index into the sequence's path and the index.
fn split_index(path: &[u8]) -> anyhow::Result<(&[u8], u32)> {
    let (mut at, mut last) = (0, None);
    while at < path.len() {
        let start = at;
        last = Some((start, key::decode_part(path, &mut at)?));
    }
    match last {
        Some((start, KeyPart::Index(i))) => Ok((&path[..start], i)),
        _ => anyhow::bail!(
            "remove target isn't an element of a sequence (its path must end in an index)"
        ),
    }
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
                caller.data_mut().stop = Some(Stop::Halt(String::from_utf8_lossy(&bytes).into()));
                Ok(())
            },
        )
        .map_err(RunError::Linking)?
        .func_wrap(
            "env",
            "return_skip",
            |mut caller: Caller<'_, WasmData<S>>, ptr: i32, len: i32| -> wasmtime::Result<()> {
                let bytes = guest_bytes(&mut caller, ptr, len)?;
                caller.data_mut().stop = Some(Stop::Skip(String::from_utf8_lossy(&bytes).into()));
                Ok(())
            },
        )
        .map_err(RunError::Linking)?
        .func_wrap(
            "env",
            "view_send",
            |_: Caller<'_, WasmData<S>>, _: i32, _: i32| -> wasmtime::Result<()> {
                // the state must only depend on entries, and processing is replayed at will
                Err(wasmtime::Error::msg(
                    "view messages can only be sent from the view handlers, not from process",
                ))
            },
        )
        .map_err(RunError::Linking)?
        .func_wrap(
            "env",
            "view_add_entry",
            |_: Caller<'_, WasmData<S>>, _: i32, _: i32| -> wasmtime::Result<()> {
                Err(wasmtime::Error::msg(
                    "entries can only be asked for from the view handlers, not from process",
                ))
            },
        )
        .map_err(RunError::Linking)?
        .func_wrap(
            "env",
            "schema_reply",
            |_: Caller<'_, WasmData<S>>, _: i32, _: i32| -> wasmtime::Result<()> {
                Err(wasmtime::Error::msg(
                    "schemas can only be answered from the schema handlers, not from process",
                ))
            },
        )
        .map_err(RunError::Linking)?;

    Ok(linker)
}

/// The modules of a config the ledger runs, compiled: its state module, views and schema.
struct CompiledConfig {
    state: Compiled,
    views: Vec<(String, Compiled)>,
    schema: Option<Compiled>,
}

/// Compiles the modules of `config` the ledger runs, reusing those `compiled` already.
fn compile_config(
    engine: &Engine,
    config: &Config,
    compiled: &[&Compiled],
    modules: &Modules,
) -> Result<CompiledConfig, RunError> {
    let one = |hash: ModuleHash, what: &str, exports: &[&str]| -> Result<Compiled, RunError> {
        let module = match compiled.iter().find(|c| c.hash == hash) {
            Some(compiled) => compiled.module.clone(),
            None => match modules.get(&hash) {
                None => {
                    return Err(RunError::BadWasm(format!(
                        "the module of {what} isn't here"
                    )));
                }
                Some(wasm) if ModuleHash::of(wasm) != hash => {
                    return Err(RunError::BadWasm(format!(
                        "it isn't the module the ledger's config names for {what}"
                    )));
                }
                Some(wasm) => Module::new(engine, wasm).map_err(RunError::Wasm)?,
            },
        };
        let has: BTreeSet<&str> = module.exports().map(|e| e.name()).collect();
        if let Some(missing) = exports.iter().find(|name| !has.contains(*name)) {
            return Err(RunError::BadWasm(format!(
                "{what} doesn't export '{missing}'"
            )));
        }
        Ok(Compiled { hash, module })
    };
    Ok(CompiledConfig {
        state: one(config.state, "its state module", STATE_EXPORTS)?,
        views: config
            .views
            .iter()
            .map(|view| {
                let what = format!("the view {}", view.name);
                Ok((
                    view.name.clone(),
                    one(view.module, &what, crate::view::VIEW_EXPORTS)?,
                ))
            })
            .collect::<Result<_, RunError>>()?,
        schema: config
            .schema
            .map(|schema| one(schema, "its schema", crate::view::SCHEMA_EXPORTS))
            .transpose()?,
    })
}

/// Fails unless an event that started at `id`'s time and happened by `until`, if that's given,
/// ends after it starts.
fn check_time(id: EntryId, until: Option<u64>) -> Result<(), RunError> {
    match until {
        Some(until) if !almanac_common::entry::valid_until(id.secs(), Some(until)) => {
            Err(RunError::EndsBeforeItStarts {
                when: id.secs(),
                until,
            })
        }
        _ => Ok(()),
    }
}

/// How many bytes each table of a store holds, keys and values.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TableSizes {
    /// every version of every entry, and the index of them by entry
    pub log: u64,
    /// the state, and its snapshots
    pub state: u64,
    pub meta: u64,
}

/// What `db` holds, table by table. Reads every row, in one read transaction.
pub fn table_sizes<S: Store>(db: &S) -> anyhow::Result<TableSizes> {
    let txn = db.read()?;
    let size = |table| {
        let mut bytes = 0u64;
        txn.visit(table, &[], &mut |k, v| {
            bytes += (k.len() + v.len()) as u64;
            ControlFlow::Continue(())
        })
        .map(|()| bytes)
    };
    Ok(TableSizes {
        log: size(Table::Log)? + size(Table::Entries)?,
        state: size(Table::State)? + size(Table::Snapshots)?,
        meta: size(Table::Meta)?,
    })
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// An entry as the raw log shows it: its newest version (which may be void), how many versions
/// it has, and whether the state module rejected it.
#[derive(Debug, Clone, PartialEq)]
pub struct RawEntry {
    pub current: StoredEntry,
    pub versions: usize,
    /// why the state module rejected the entry the last time it applied it, or halted at it, if it
    /// did: it has no effect on the state
    pub failure: Option<String>,
}

fn decode_stored(bytes: &[u8]) -> Result<StoredEntry, RunError> {
    Ok(rmp_serde::from_slice(bytes)?)
}

fn halted_in(txn: &impl ReadTxn) -> Result<Option<(EntryId, String)>, RunError> {
    Ok(txn.get(Table::Meta, META_HALTED)?.and_then(|bytes| {
        let id = EntryId::from_bytes(bytes.get(..EntryId::LEN)?)?;
        Some((
            id,
            String::from_utf8_lossy(&bytes[EntryId::LEN..]).into_owned(),
        ))
    }))
}

fn failure_in(txn: &impl ReadTxn, id: EntryId) -> Result<Option<String>, RunError> {
    if let Some(bytes) = txn.get(Table::Meta, &failed_key(id))? {
        return Ok(Some(String::from_utf8_lossy(&bytes).into_owned()));
    }
    Ok(halted_here(&halted_in(txn)?, id))
}

fn halted_here(halted: &Option<(EntryId, String)>, id: EntryId) -> Option<String> {
    (halted.as_ref())
        .filter(|(at, _)| *at == id)
        .map(|(_, why)| format!("halted here: {why}"))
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

/// How many entries there are up to the snapshot after `order`.
fn snapshot_count(txn: &impl ReadTxn, order: &[u8]) -> anyhow::Result<u64> {
    match txn.get(Table::Meta, &[META_SNAPSHOT, order].concat())? {
        Some(count) if count.len() == 8 => Ok(u64::from_le_bytes(count.try_into().unwrap())),
        // older stores didn't say
        _ => count_ids(txn, None, Some(order)),
    }
}

/// How many entries have ids after `after` and up to `upto`, both order keys.
fn count_ids(txn: &impl ReadTxn, after: Option<&[u8]>, upto: Option<&[u8]>) -> anyhow::Result<u64> {
    let from = after.and_then(after_prefix).unwrap_or_default();
    let (mut count, mut last) = (0, Vec::new());
    txn.visit(Table::Entries, &from, &mut |key, _| {
        let id = &key[..EntryId::LEN];
        if upto.is_some_and(|upto| id > upto) {
            return ControlFlow::Break(());
        }
        if id != last {
            count += 1;
            last = id.to_vec();
        }
        ControlFlow::Continue(())
    })?;
    Ok(count)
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

/// The lineage stored, if there's a ledger.
fn stored_lineage(db: &impl Store) -> Result<Option<Lineage>, RunError> {
    let txn = db.read()?;
    match txn.get(Table::Meta, META_LINEAGE)? {
        Some(bytes) => Ok(Some(rmp_serde::from_slice(&bytes)?)),
        None => Ok(None),
    }
}

/// A version key with its version and id swapped: its key in `Entries` from its key in `Log`,
/// and back.
fn flip(key: &[u8]) -> Vec<u8> {
    [&key[8..16], &key[..8], &key[16..]].concat()
}

/// The version a key of `Entries` stands for.
fn stored_at_id_key(txn: &impl ReadTxn, id_key: &[u8]) -> Result<StoredEntry, RunError> {
    let bytes = txn
        .get(Table::Log, &flip(id_key))?
        .ok_or_else(|| anyhow::anyhow!("the entries table has a version the log hasn't"))?;
    decode_stored(&bytes)
}

/// What `kept` makes of the entries with ids in `lower..upper` (as bytes), each with every
/// version of it, oldest first: of the first `limit` it makes something of, from the oldest, or
/// from the newest if `newest` (and then the newest first). Only those looked at are read.
fn groups<T>(
    txn: &impl ReadTxn,
    lower: &[u8],
    upper: &[u8],
    newest: bool,
    limit: usize,
    kept: &mut dyn FnMut(Vec<StoredEntry>) -> Option<T>,
) -> Result<Vec<T>, RunError> {
    let mut found = Vec::new();
    let mut take = |keys: &mut Vec<Vec<u8>>, found: &mut Vec<T>| -> Result<(), RunError> {
        if newest {
            keys.reverse();
        }
        let versions: Vec<StoredEntry> = (keys.drain(..))
            .map(|key| stored_at_id_key(txn, &key))
            .collect::<Result<_, _>>()?;
        if !versions.is_empty() {
            found.extend(kept(versions));
        }
        Ok(())
    };
    let mut keys: Vec<Vec<u8>> = Vec::new();
    let mut failed = None;
    let mut visitor = |key: &[u8], _: &[u8]| {
        if key.len() != VERSION_KEY_LEN {
            failed = Some(anyhow::anyhow!("invalid key in the entries table").into());
            return ControlFlow::Break(());
        }
        if (newest && key < lower) || (!newest && key >= upper) {
            return ControlFlow::Break(());
        }
        // an entry's versions follow each other
        if keys.last().is_some_and(|last| last[..EntryId::LEN] != key[..EntryId::LEN]) {
            if let Err(err) = take(&mut keys, &mut found) {
                failed = Some(err);
                return ControlFlow::Break(());
            }
            if found.len() >= limit {
                return ControlFlow::Break(());
            }
        }
        keys.push(key.to_vec());
        ControlFlow::Continue(())
    };
    if newest {
        txn.visit_back(Table::Entries, upper, &mut visitor)?;
    } else {
        txn.visit(Table::Entries, lower, &mut visitor)?;
    }
    if let Some(err) = failed {
        return Err(err);
    }
    if found.len() < limit {
        take(&mut keys, &mut found)?;
    }
    Ok(found)
}

/// Which version of an entry is in effect.
#[derive(Default)]
struct InEffect {
    entry: Option<Entry>,
    /// the key of whoever made the first version
    creator: Option<[u8; 32]>,
}

/// Where the versions made at `before` and after start among the log's keys.
fn cutoff_key(before: EntryId) -> Vec<u8> {
    before.to_bytes().to_vec()
}

/// The keys of `table` in `lower..upper`, without reading their values.
fn keys_in(
    txn: &impl ReadTxn,
    table: Table,
    lower: &[u8],
    upper: &[u8],
) -> anyhow::Result<Vec<Vec<u8>>> {
    let mut keys = Vec::new();
    txn.visit(table, lower, &mut |key, _| {
        if key >= upper {
            return ControlFlow::Break(());
        }
        keys.push(key.to_vec());
        ControlFlow::Continue(())
    })?;
    Ok(keys)
}

/// The fingerprint of the versions in the log made before `before`.
fn log_fingerprint(txn: &impl ReadTxn, before: EntryId) -> Result<[u8; 16], RunError> {
    let keys: Vec<Key> = (keys_in(txn, Table::Log, &[], &cutoff_key(before))?)
        .into_iter()
        .map(Key)
        .collect();
    Ok(crate::sync::fingerprint(&keys))
}

fn refused_key(key: &[u8]) -> Vec<u8> {
    [META_REFUSED, key].concat()
}

/// Takes a version out of the log. Returns its entry's order key.
fn remove(txn: &impl WriteTxn, key: &[u8]) -> Result<Vec<u8>, RunError> {
    txn.delete(Table::Log, key)?;
    txn.delete(Table::Entries, &flip(key))?;
    Ok(key[8..16].to_vec())
}

/// Every version of an entry, oldest first.
fn versions(txn: &impl ReadTxn, id: EntryId) -> Result<Vec<StoredEntry>, RunError> {
    txn.scan(Table::Entries, &id.to_bytes())?
        .into_iter()
        .map(|(key, _)| stored_at_id_key(txn, &key))
        .collect()
}

/// The first id after `id`, as bytes (none after the last one).
fn after(id: EntryId) -> Option<Vec<u8>> {
    id.0.checked_add(1).map(|next| order_key(EntryId(next)))
}

/// The id of the first entry from `lower` (as bytes), if there's one.
fn next_id(txn: &impl ReadTxn, lower: &[u8]) -> Result<Option<EntryId>, RunError> {
    let mut next = None;
    txn.visit(Table::Entries, lower, &mut |key, _| {
        next = EntryId::from_bytes(key);
        ControlFlow::Break(())
    })?;
    Ok(next)
}

/// The id of the last entry in second `secs`, if there's one.
fn last_in(txn: &impl ReadTxn, secs: u64) -> Result<Option<EntryId>, RunError> {
    let mut last = None;
    txn.visit(
        Table::Entries,
        &order_key(EntryId::first_of(secs)),
        &mut |key, _| match EntryId::from_bytes(key).filter(|id| id.secs() == secs) {
            Some(id) => {
                last = Some(id);
                ControlFlow::Continue(())
            }
            None => ControlFlow::Break(()),
        },
    )?;
    Ok(last)
}

/// An id right after `after`, in its second, and before `next`: with the next counter and a
/// random rest, or, when `next` leaves no room there, anything between them.
fn id_after(after: EntryId, next: Option<EntryId>) -> Option<EntryId> {
    let pick = |lower: u64, upper: u64| {
        let random = getrandom::u64().unwrap_or_default();
        (lower < upper).then(|| EntryId(lower + random % (upper - lower)))
    };
    let upper = next.map_or(u64::MAX, |next| next.0);
    let second_end = match after.secs() {
        EntryId::MAX_SECS => u64::MAX,
        secs => EntryId::first_of(secs + 1).0,
    };
    if after.counter() < EntryId::MAX_COUNTER {
        let counter = EntryId::new(after.secs(), after.counter() + 1, 0).0;
        let counter_end = counter + (1 << EntryId::RANDOM_BITS);
        if let Some(id) = pick(counter, counter_end.min(upper)) {
            return Some(id);
        }
    }
    pick(after.0 + 1, second_end.min(upper))
}

/// Where a new entry goes.
#[derive(Clone, Copy)]
enum At {
    /// it happens now
    Now,
    /// it happened at this time (seconds)
    When(u64),
    /// it happened right after this entry
    After(EntryId),
}

impl At {
    fn when(when: Option<u64>) -> At {
        when.map_or(At::Now, At::When)
    }
}

/// Above every id.
const IDS_END: [u8; 9] = [0xff; 9];

/// The keys of the entries that happened at `since <= when < until` (seconds): from, and before.
fn time_range(since: Option<u64>, until: Option<u64>) -> (Vec<u8>, Vec<u8>) {
    let lower = order_key(EntryId::first_of(since.unwrap_or(0)));
    let upper = until.map_or(IDS_END.to_vec(), |u| order_key(EntryId::first_of(u)));
    (lower, upper)
}

/// Where a processing run starts from.
struct Start {
    /// the state is the one right after the entry with this order key (None: before the first)
    after: Option<Vec<u8>>,
    /// the overlay that turns the stored state into the starting state
    base: Overlay,
    /// entries up to `after`
    count: u64,
    /// snapshots (and rejections) at or after this order key are outdated
    stale_from: Option<Vec<u8>>,
}

/// Why an entry has no effect on the state.
enum Failure {
    /// the state module skipped it
    Rejected(String),
}

/// What a state module says to do with an entry instead of applying it.
#[derive(Debug, Clone, PartialEq)]
enum Stop {
    /// leave it out, and go on: `return_skip`
    Skip(String),
    /// stop right before it until it changes: `return_err`, and crashes
    Halt(String),
}

/// What processing did, for the report.
#[derive(Default)]
struct PartReport {
    applied: usize,
    failed: Vec<(EntryId, Failure)>,
    halted: Option<(EntryId, String)>,
}

/// Work done by a processing run that's not committed yet.
#[derive(Default)]
struct Progress {
    last: Option<Vec<u8>>,
    /// entries up to `last`
    count: u64,
    /// the state at `last` to snapshot, with how many entries there are up to it
    snapshot: Option<(Vec<u8>, u64, Vec<Row>)>,
    stale_from: Option<Vec<u8>>,
    failures: Vec<(EntryId, String)>,
    /// the entry it halted at, and why
    halted: Option<(EntryId, String)>,
    uncommitted: usize,
}

/// What opening a ledger is doing, for whoever waits on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opening {
    /// compiling its modules
    Compiling,
    /// running the entries its state doesn't reflect yet through its state module
    Applying,
}

impl<S: Store + 'static> RunEnvironment<S> {
    /// Opens the ledger whose store is in `db_path`; `modules` has the WASM of the state module its
    /// config names. Versions made here are `author`'s.
    pub fn open(
        db_path: &std::path::Path,
        modules: &Modules,
        author: Author,
    ) -> Result<Self, RunError> {
        Self::open_saying(db_path, modules, author, &|_| {})
    }

    /// Opens a ledger as [`Self::open`] does, telling `said` what it's doing.
    pub fn open_saying(
        db_path: &std::path::Path,
        modules: &Modules,
        author: Author,
        said: &dyn Fn(Opening),
    ) -> Result<Self, RunError> {
        let db = S::open(db_path).map_err(RunError::Store)?;
        let lineage = stored_lineage(&db)?
            .ok_or_else(|| anyhow::anyhow!("there's no ledger in {}", db_path.display()))?;
        ledger::verify_lineage(&lineage)?;
        Self::start_with(db, modules, author, lineage, DEFAULT_SNAPSHOTS, said)
    }

    /// Puts a ledger in a new store in `db_path`: `lineage` is every config it had (its first
    /// alone, to found it, or what a member had, to join it),
    /// and `modules` the state module its config names.
    pub fn join(
        db_path: &std::path::Path,
        modules: &Modules,
        author: Author,
        lineage: Lineage,
    ) -> Result<Self, RunError> {
        let db = S::open(db_path).map_err(RunError::Store)?;
        if stored_lineage(&db)?.is_some() {
            return Err(
                anyhow::anyhow!("there's a ledger in {} already", db_path.display()).into(),
            );
        }
        ledger::verify_lineage(&lineage)?;
        Self::start_with(db, modules, author, lineage, DEFAULT_SNAPSHOTS, &|_| {})
    }

    /// Runs the ledger in `db` under `config` as it is, which nobody signed: a simulation of
    /// it, with programs its leader didn't publish (see [`crate::OverlayStore`], to run it over
    /// a ledger's store without changing it). Its state is rebuilt from the entries in `db`
    /// unless `config` has the version of the config the state there was built under. Versions
    /// made here are `author`'s, for the ledger `config` names: give it an id of its own, so
    /// they're never another ledger's. It keeps fewer snapshots than a ledger, as they're in
    /// memory when `db` is.
    pub fn simulate(
        db: S,
        modules: &Modules,
        author: Author,
        config: Config,
    ) -> Result<Self, RunError> {
        let lineage = Lineage::founded(SignedConfig {
            config,
            signature: [0; 64],
        });
        Self::start_with(db, modules, author, lineage, SIMULATED_SNAPSHOTS, &|_| {})
    }

    /// The config in effect of the ledger whose store is in `db_path`, to find the WASM of its
    /// state module before opening it; `None` if there's no ledger there.
    pub fn config_in(db_path: &std::path::Path) -> Result<Option<Config>, RunError> {
        let db = S::open(db_path).map_err(RunError::Store)?;
        Ok(stored_lineage(&db)?.map(|l| l.config().clone()))
    }

    fn start_with(
        db: S,
        modules: &Modules,
        author: Author,
        lineage: Lineage,
        snapshots: Snapshots,
        said: &dyn Fn(Opening),
    ) -> Result<Self, RunError> {
        let config = lineage.config();
        let mut wasm_config = wasmtime::Config::new();
        wasm_config.consume_fuel(true);
        let engine = Engine::new(&wasm_config).map_err(RunError::Wasm)?;
        said(Opening::Compiling);
        let compiled = compile_config(&engine, config, &[], modules)?;
        let linker = build_linker(&engine)?;
        let db = Arc::new(db);

        let mut clock = Hlc::new();
        if let Some(latest) = db.read()?.get(Table::Meta, META_CLOCK)?
            && let Some(latest) = EntryId::from_bytes(&latest)
        {
            clock.observe(latest, now_secs());
        }
        // what's made here is made after the cutoff
        if let Some(cutoff) = config.cutoff {
            clock.observe(cutoff.before, now_secs());
        }

        let mut env = RunEnvironment {
            engine,
            state: compiled.state,
            views: compiled.views,
            schema: compiled.schema,
            rule: Rule::compile(&config.rule),
            lineage: lineage.clone(),
            linker,
            db,
            base: Overlay::default(),
            author,
            clock,
            fuel_per_entry: fuel(DEFAULT_FUEL_PER_ENTRY),
            snapshots,
            fuel_spent: Arc::default(),
            running: None,
        };
        env.save_lineage()?;
        // a state built under another config is rebuilt
        let version = env.config().version.to_le_bytes();
        let txn = env.db.write()?;
        if txn.get(Table::Meta, META_BUILT)?.as_deref() != Some(&version) {
            env.rebuild(&txn)?;
        }
        txn.commit()?;
        said(Opening::Applying);
        env.settle()?;
        env.catch_up()?;
        Ok(env)
    }

    /// Stores the lineage, in place of the one stored.
    fn save_lineage(&self) -> Result<(), RunError> {
        let txn = self.db.write()?;
        txn.put(
            Table::Meta,
            META_LINEAGE,
            &rmp_serde::to_vec(&self.lineage)?,
        )?;
        txn.commit()?;
        Ok(())
    }

    /// The fuel its state module has burned on entries since it was opened, counting up: shared,
    /// so it can be read while the environment is busy.
    pub fn fuel_meter(&self) -> Arc<AtomicU64> {
        self.fuel_spent.clone()
    }

    /// Its store, to read apart from the environment (see [`table_sizes`]).
    pub fn shared_db(&self) -> Arc<S> {
        self.db.clone()
    }

    pub fn peer(&self) -> PeerPrefix {
        self.author.prefix()
    }

    pub fn author(&self) -> &Author {
        &self.author
    }

    pub fn db(&self) -> &S {
        &self.db
    }

    /// The ledger whose log this is, which peers sync it by.
    pub fn ledger_id(&self) -> LedgerId {
        self.config().ledger
    }

    /// The ledger's config in effect.
    pub fn config(&self) -> &Config {
        self.lineage.config()
    }

    /// Every config the ledger had, which prove the one in effect is its leaders'.
    pub fn lineage(&self) -> &Lineage {
        &self.lineage
    }

    /// Whether this device is one of the ledger's leaders.
    pub fn leads(&self) -> bool {
        self.config().leads(&self.author.public())
    }

    /// The role this device has in the ledger, if it's a member.
    pub fn role(&self) -> Option<ledger::MemberRole> {
        self.config().role_of(&self.author.public())
    }

    /// Changes the ledger's config with `change`, as one of its leaders (or an admin, adding and
    /// taking out members); `modules` has the WASM of the state module it names if it isn't here
    /// yet. Rebuilds the state under it.
    pub fn reconfigure(
        &mut self,
        change: impl FnOnce(&mut Config),
        modules: &Modules,
    ) -> Result<ApplyReport, RunError> {
        let before = self.config().clone();
        let mut config = before.clone();
        change(&mut config);
        config.version = before.version + 1;
        config.parent = Some(self.lineage.latest().hash());
        config.signer = self.author.public();
        config.made = ledger::now_millis().max(before.made + 1);
        config.format = ledger::CONFIG_FORMAT;
        config.name = config.name.trim().to_string();
        config.cutoff = match before.judges_alike(&config) {
            true => before.cutoff,
            false => {
                // everything made here so far is before it
                let before = self.clock.next(now_secs());
                let fingerprint = log_fingerprint(&self.db.read()?, before)?;
                Some(Cutoff {
                    before,
                    fingerprint,
                })
            }
        };
        if !before.allows(&config.signer, &config) {
            return Err(RunError::Rejected(match self.role() {
                Some(ledger::MemberRole::Admin) => {
                    "an admin only adds and takes out members".into()
                }
                _ => "only the ledger's leaders change its config".into(),
            }));
        }
        config.check().map_err(RunError::Rejected)?;
        let lineage = self.lineage.then(self.author.sign_config(config));
        Ok(self.follow(lineage, modules)?.unwrap_or_default())
    }

    /// Follows the ledger's newer config, as a peer handed it: `lineage` must be the one to keep
    /// (see [`ledger::supersedes`]), and `modules` have the WASM of the modules its
    /// config names that aren't compiled here yet. Rebuilds the state under it, unless it builds
    /// it as the one before did (see [`Config::same_state`]). Returns `None` if it isn't newer.
    pub fn follow(
        &mut self,
        lineage: Lineage,
        modules: &Modules,
    ) -> Result<Option<ApplyReport>, RunError> {
        if !ledger::supersedes(&self.lineage, &lineage)? {
            return Ok(None);
        }
        let config = lineage.config();
        let compiled: Vec<&Compiled> = std::iter::once(&self.state)
            .chain(self.views.iter().map(|(_, view)| view))
            .chain(&self.schema)
            .collect();
        let compiled = compile_config(&self.engine, config, &compiled, modules)?;
        let same_state = self.config().same_state(config);
        let new_cutoff = self.config().cutoff != config.cutoff;
        (self.state, self.views, self.schema) = (compiled.state, compiled.views, compiled.schema);
        self.rule = Rule::compile(&config.rule);
        self.lineage = lineage;
        self.save_lineage()?;
        if let Some(cutoff) = self.config().cutoff
            && new_cutoff
        {
            self.clock.observe(cutoff.before, now_secs());
            self.settle()?;
        }
        if same_state {
            let txn = self.db.write()?;
            txn.put(
                Table::Meta,
                META_BUILT,
                &self.config().version.to_le_bytes(),
            )?;
            txn.commit()?;
            return Ok(Some(ApplyReport::default()));
        }
        Ok(Some(self.replay()?))
    }

    /// The modules `config` names that the ledger runs (its state module, views and schema, but
    /// not its reports) and aren't compiled here.
    pub fn missing_modules(&self, config: &Config) -> Vec<ModuleHash> {
        let compiled: Vec<ModuleHash> = std::iter::once(&self.state)
            .chain(self.views.iter().map(|(_, view)| view))
            .chain(&self.schema)
            .map(|c| c.hash)
            .collect();
        let mut missing: Vec<ModuleHash> = std::iter::once(config.state)
            .chain(config.views.iter().map(|view| view.module))
            .chain(config.schema)
            .filter(|m| !compiled.contains(m))
            .collect();
        missing.sort();
        missing.dedup();
        missing
    }

    /// Makes the state be built again from the whole log, on the next catch-up.
    fn rebuild(&self, txn: &impl WriteTxn) -> Result<(), RunError> {
        for key in snapshot_keys(txn)? {
            delete_snapshot(txn, &key)?;
        }
        txn.put(Table::Meta, META_DIRTY, &[])?;
        txn.put(
            Table::Meta,
            META_BUILT,
            &self.config().version.to_le_bytes(),
        )?;
        Ok(())
    }

    /// Which of an entry's versions (oldest first) is in effect: the newest, as the log only
    /// keeps those the rule allowed.
    fn in_effect<'a>(&self, versions: impl IntoIterator<Item = &'a Entry>) -> InEffect {
        let mut found = InEffect::default();
        for version in versions {
            if found.creator.is_none() {
                found.creator = version.signature.map(|s| s.key);
            }
            found.entry = Some(version.clone());
        }
        found
    }

    /// Whether the rule allows `version` after the versions of its entry made before it in the
    /// log.
    fn judge(&self, txn: &impl ReadTxn, version: &Entry) -> Result<(), String> {
        let before = versions(txn, version.id).map_err(|e| e.to_string())?;
        let before = (before.iter().map(|s| &s.entry)).filter(|e| e.version < version.version);
        let current = self.in_effect(before);
        self.rule.allows(
            self.config(),
            version,
            current.entry.as_ref(),
            current.creator.as_ref(),
        )
    }

    /// The rows of the state under the encoded key `prefix`, with keys relative to it: what a
    /// state module reading it there gets.
    pub fn state_rows(&self, prefix: &[u8]) -> anyhow::Result<Vec<Row>> {
        Ok(stored_state(&self.db().read()?, prefix)?
            .into_iter()
            .map(|(k, v)| (k[prefix.len()..].to_vec(), v))
            .collect())
    }

    /// Reads the state under a dotted path (like `"items.3"`) as JSON. Missing paths are
    /// `null`. A number in it is an index where there's an array, and a map's key elsewhere.
    pub fn state_json(&self, path: &str) -> anyhow::Result<serde_json::Value> {
        let txn = self.db().read()?;
        let mut prefix = Vec::new();
        for (part, written) in key::parse(path)?.into_iter().zip(path.split('.')) {
            let mut at = prefix.clone();
            at.extend(key::to_bytes(&[part.clone()]));
            if matches!(part, KeyPart::Index(_)) && !has_state(&txn, &at)? {
                at.truncate(prefix.len());
                at.extend(key::to_bytes(&[KeyPart::Field(written)]));
            }
            prefix = at;
        }
        let rows: Vec<Row> = stored_state(&txn, &prefix)?
            .into_iter()
            .map(|(k, v)| (k[prefix.len()..].to_vec(), v))
            .collect();
        if rows.is_empty() {
            return Ok(serde_json::Value::Null);
        }
        let state: State = value::from_bytes(&value::join_rows(&rows))?;
        Ok(rmp_json::rmp_value_to_json_value(&state.0))
    }

    /// The version in effect of the entry with this id, which is void if it was deleted.
    pub fn get_entry(&self, id: EntryId) -> Result<Option<Entry>, RunError> {
        let history = self.history(id)?;
        Ok(self.in_effect(history.iter().map(|s| &s.entry)).entry)
    }

    /// Every version of an entry, oldest first.
    pub fn history(&self, id: EntryId) -> Result<Vec<StoredEntry>, RunError> {
        versions(&self.db().read()?, id)
    }

    /// Why the state module rejected the entry the last time it applied it, or halted at it, if it
    /// did.
    pub fn failure(&self, id: EntryId) -> Result<Option<String>, RunError> {
        failure_in(&self.db().read()?, id)
    }

    /// The entry the state module halted at, and why: the state stops right before it, until the
    /// entry changes (or the state module does) and the state module takes it.
    pub fn halted(&self) -> Result<Option<(EntryId, String)>, RunError> {
        halted_in(&self.db().read()?)
    }

    /// The versions of the entries matching `query`, in the order they're applied in.
    /// What `kept` makes of the entries `query` matches, in the order they're applied in.
    fn query<T>(
        &self,
        txn: &impl ReadTxn,
        query: Query,
        kept: &mut dyn FnMut(Vec<StoredEntry>) -> Option<T>,
    ) -> Result<Vec<T>, RunError> {
        Ok(match query {
            Query::ByIds(ids) => {
                let mut found = Vec::new();
                for id in ids {
                    let versions = versions(txn, id)?;
                    if !versions.is_empty() {
                        found.extend(kept(versions));
                    }
                }
                found
            }
            Query::ByTime {
                since,
                until,
                limit,
            } => {
                let newest = limit.is_some() && since.is_none();
                let (lower, upper) = time_range(since, until);
                let limit = limit.unwrap_or(usize::MAX);
                let mut found = groups(txn, &lower, &upper, newest, limit, kept)?;
                if newest {
                    found.reverse();
                }
                found
            }
        })
    }

    /// Entries matching `query`, in the order they're applied in, as the raw log shows them:
    /// their newest versions, deleted ones included.
    pub fn raw_entries(&self, query: Query) -> Result<Vec<RawEntry>, RunError> {
        let txn = self.db().read()?;
        let failed: HashMap<Vec<u8>, String> = (txn.scan(Table::Meta, META_FAILED)?.into_iter())
            .map(|(key, why)| {
                let why = String::from_utf8_lossy(&why).into_owned();
                (key[META_FAILED.len()..].to_vec(), why)
            })
            .collect();
        let halted = halted_in(&txn)?;
        Ok(self
            .query(&txn, query, &mut Some)?
            .into_iter()
            .map(|mut versions| {
                let count = versions.len();
                let current = versions.pop().expect("entries have versions");
                let id = current.entry.id;
                let failure =
                    (failed.get(&id.to_bytes()[..]).cloned()).or_else(|| halted_here(&halted, id));
                RawEntry {
                    current,
                    versions: count,
                    failure,
                }
            })
            .collect())
    }

    /// Live entries matching `query` (their versions in effect), in the order they're applied
    /// in. Deleted entries, and those no version of which is in effect, are left out.
    pub fn entries(&self, query: Query) -> Result<Vec<Entry>, RunError> {
        let txn = self.db().read()?;
        self.query(&txn, query, &mut |versions| {
            (self.in_effect(versions.iter().map(|s| &s.entry)).entry).filter(|e| !e.void)
        })
    }

    /// The entries that happened at `since <= when < until`, of one of `kinds` (any, if there's
    /// none): the first `limit` of them past `skip`, from the newest if `newest`. Live ones,
    /// as [`Self::entries`] has them, and if `deleted`, deleted ones too, as they were before
    /// (marked `true`). Only the entries looked at are read.
    pub fn find(
        &self,
        query: &EntriesQuery,
        newest: bool,
        deleted: bool,
        mut skip: usize,
    ) -> Result<Vec<(Entry, bool)>, RunError> {
        let of_kind = |e: &Entry| query.kinds.is_empty() || query.kinds.contains(&e.kind);
        let mut found = |versions: Vec<StoredEntry>| {
            if !versions.iter().any(|s| of_kind(&s.entry)) {
                return None;
            }
            let live = self.in_effect(versions.iter().map(|s| &s.entry)).entry;
            let found = match live.filter(|e| !e.void) {
                Some(entry) => Some((entry, false)).filter(|(e, _)| of_kind(e)),
                None if deleted && versions.last().is_some_and(|s| s.entry.void) => {
                    let before = versions.iter().rev().map(|s| &s.entry).find(|e| !e.void);
                    before.filter(|e| of_kind(e)).map(|e| (e.clone(), true))
                }
                None => None,
            };
            found.filter(|_| skip == 0 || {
                skip -= 1;
                false
            })
        };
        let (lower, upper) = time_range(query.since, query.until);
        let limit = query.limit.unwrap_or(usize::MAX);
        let txn = self.db().read()?;
        groups(&txn, &lower, &upper, newest, limit, &mut found)
    }

    /// How many entries there are, deleted ones included, without reading them.
    pub fn count(&self) -> Result<usize, RunError> {
        let txn = self.db().read()?;
        let (mut count, mut last) = (0, Vec::new());
        txn.visit(Table::Entries, &[], &mut |key, _| {
            if key.len() >= EntryId::LEN && key[..EntryId::LEN] != last[..] {
                last = key[..EntryId::LEN].to_vec();
                count += 1;
            }
            ControlFlow::Continue(())
        })?;
        Ok(count)
    }

    /// Creates an entry here, runs it and stores it. Nothing is stored if the state module rejects
    /// it. `when` (seconds) is when the event happened, exactly, and defaults to now.
    pub fn add(
        &mut self,
        kind: String,
        values: Vec<(String, rmpv::Value)>,
        when: Option<u64>,
    ) -> Result<Entry, RunError> {
        Ok(self.add_with_report(kind, values, when, None)?.0)
    }

    /// Like [`Self::add`], for an event that happened sometime from `when` until `until`, if
    /// that's given (see [`Entry::until`]). It also reports the entries that were replayed
    /// after the new one because it happened before the newest entry. Some may have been
    /// rejected by the state module in their new context (e.g. they referred to something the new
    /// entry changed).
    pub fn add_with_report(
        &mut self,
        kind: String,
        values: Vec<(String, rmpv::Value)>,
        when: Option<u64>,
        until: Option<u64>,
    ) -> Result<(Entry, ApplyReport), RunError> {
        let entry = self.added(kind, values, At::when(when), until)?;
        let report = self.process(std::slice::from_ref(&entry), true)?;
        Ok((entry, report))
    }

    /// Like [`Self::add_with_report`], for an event that happened right after the entry
    /// `after`: in the same second, ordered after it but before whatever entry follows it. Its
    /// id has the same seconds and the next counter, when that's free. It happened by `until`,
    /// if that's given.
    pub fn add_after_with_report(
        &mut self,
        kind: String,
        values: Vec<(String, rmpv::Value)>,
        after: EntryId,
        until: Option<u64>,
    ) -> Result<(Entry, ApplyReport), RunError> {
        let entry = self.added(kind, values, At::After(after), until)?;
        let report = self.process(std::slice::from_ref(&entry), true)?;
        Ok((entry, report))
    }

    /// What adding an entry would do to the others (see [`Impact`]), without adding it. Fails
    /// as [`Self::add_with_report`] would.
    pub fn check_add(
        &mut self,
        kind: String,
        values: Vec<(String, rmpv::Value)>,
        when: Option<u64>,
        until: Option<u64>,
    ) -> Result<Impact, RunError> {
        let entry = self.added(kind, values, At::when(when), until)?;
        Ok(self.run_new(&[entry], true, false)?.1)
    }

    /// What adding an entry right after `after` would do to the others, without adding it.
    /// Fails as [`Self::add_after_with_report`] would.
    pub fn check_add_after(
        &mut self,
        kind: String,
        values: Vec<(String, rmpv::Value)>,
        after: EntryId,
        until: Option<u64>,
    ) -> Result<Impact, RunError> {
        let entry = self.added(kind, values, At::After(after), until)?;
        Ok(self.run_new(&[entry], true, false)?.1)
    }

    /// The first version of a new entry.
    fn added(
        &mut self,
        kind: String,
        values: Vec<(String, rmpv::Value)>,
        at: At,
        until: Option<u64>,
    ) -> Result<Entry, RunError> {
        let id = self.new_id(at)?;
        check_time(id, until)?;
        // made as its event happens, it's published then
        let version = match at {
            At::Now => id,
            At::When(_) | At::After(_) => self.clock.next(now_secs()),
        };
        Ok(self.version(id, until, version, kind, values, false))
    }

    /// A version made here, signed.
    fn version(
        &self,
        id: EntryId,
        until: Option<u64>,
        version: EntryId,
        kind: String,
        values: Vec<(String, rmpv::Value)>,
        void: bool,
    ) -> Entry {
        let mut entry = Entry {
            id,
            version,
            author: self.author.prefix(),
            kind,
            values,
            void,
            signature: None,
            until,
        };
        self.author.sign(&mut entry, &self.ledger_id());
        entry
    }

    /// An id no entry here has yet.
    fn new_id(&mut self, at: At) -> Result<EntryId, RunError> {
        let db = self.db.clone();
        let txn = db.read()?;
        // the entry that follows the one it goes after, which it has to stay before
        let next = match at {
            At::After(after) => match self::after(after) {
                Some(lower) => next_id(&txn, &lower)?,
                None => None,
            },
            _ => None,
        };
        loop {
            let now = now_secs();
            let id = match at {
                At::Now => self.clock.next(now),
                At::When(when) if when == now => self.clock.next(now),
                // after what happened in that second, which the clock knows nothing about
                At::When(when) => match last_in(&txn, when)? {
                    Some(last) => id_after(last, None).unwrap_or_else(|| self.clock.at(when, now)),
                    None => EntryId::new(when, 0, getrandom::u32().unwrap_or_default() as u16),
                },
                At::After(after) => id_after(after, next).ok_or_else(|| {
                    RunError::Rejected(
                        "there's no room for an entry right after that one, in its second".into(),
                    )
                })?,
            };
            if txn.scan(Table::Entries, &id.to_bytes())?.is_empty() {
                return Ok(id);
            }
        }
    }

    /// Adds a version of an entry with new contents: same id (so the same time it started),
    /// next version. It happened by `until`, or exactly then without it (see
    /// [`Entry::until`]). Rejected as a whole if the state module rejects it. Editing a deleted
    /// entry brings it back.
    pub fn edit(
        &mut self,
        id: EntryId,
        until: Option<u64>,
        kind: String,
        values: Vec<(String, rmpv::Value)>,
    ) -> Result<(Entry, ApplyReport), RunError> {
        let edit = self.edited(id, until, kind, values)?;
        let report = self.process(std::slice::from_ref(&edit), true)?;
        Ok((edit, report))
    }

    /// What editing an entry would do to the others (see [`Impact`]), without editing it.
    /// Fails as [`Self::edit`] would.
    pub fn check_edit(
        &mut self,
        id: EntryId,
        until: Option<u64>,
        kind: String,
        values: Vec<(String, rmpv::Value)>,
    ) -> Result<Impact, RunError> {
        let edit = self.edited(id, until, kind, values)?;
        Ok(self.run_new(&[edit], true, false)?.1)
    }

    /// A new version of an entry with these contents.
    fn edited(
        &mut self,
        id: EntryId,
        until: Option<u64>,
        kind: String,
        values: Vec<(String, rmpv::Value)>,
    ) -> Result<Entry, RunError> {
        let current = self.get_entry(id)?.ok_or(RunError::NotFound(id))?;
        check_time(id, until)?;
        let version = self.clock.next_after(current.version, now_secs());
        Ok(self.version(id, until, version, kind, values, false))
    }

    /// Deletes an entry by adding a void version of it.
    pub fn delete(&mut self, id: EntryId) -> Result<ApplyReport, RunError> {
        let void = self.deleted(id)?;
        self.process(&[void], false)
    }

    /// What deleting an entry would do to the others (see [`Impact`]), without deleting it.
    /// Fails as [`Self::delete`] would.
    pub fn check_delete(&mut self, id: EntryId) -> Result<Impact, RunError> {
        let void = self.deleted(id)?;
        Ok(self.run_new(&[void], false, false)?.1)
    }

    /// The void version of an entry, which deletes it.
    fn deleted(&mut self, id: EntryId) -> Result<Entry, RunError> {
        let current = match self.get_entry(id)? {
            Some(entry) if !entry.void => entry,
            _ => return Err(RunError::NotFound(id)),
        };
        let version = self.clock.next_after(current.version, now_secs());
        Ok(self.version(id, None, version, String::new(), Vec::new(), true))
    }

    /// Says an entry happened at another time: from `when`, by `until` if that's given (see
    /// [`Entry::until`]). The id says when it happened, so that's another entry with its
    /// contents, which is added as the old one is deleted, together: rejected as a whole if
    /// the state module rejects the new one. Returns the new entry.
    pub fn retime(
        &mut self,
        id: EntryId,
        when: u64,
        until: Option<u64>,
    ) -> Result<(Entry, ApplyReport), RunError> {
        let (void, moved) = self.retimed(id, when, until)?;
        let report = self.process(&[void, moved.clone()], true)?;
        Ok((moved, report))
    }

    /// What retiming an entry would do to the others (see [`Impact`]), without retiming it.
    /// Fails as [`Self::retime`] would.
    pub fn check_retime(
        &mut self,
        id: EntryId,
        when: u64,
        until: Option<u64>,
    ) -> Result<Impact, RunError> {
        let (void, moved) = self.retimed(id, when, until)?;
        Ok(self.run_new(&[void, moved], true, false)?.1)
    }

    /// The void version of an entry, and the entry with its contents at another time.
    fn retimed(
        &mut self,
        id: EntryId,
        when: u64,
        until: Option<u64>,
    ) -> Result<(Entry, Entry), RunError> {
        let void = self.deleted(id)?;
        let current = self.get_entry(id)?.ok_or(RunError::NotFound(id))?;
        let moved = self.added(current.kind, current.values, At::When(when), until)?;
        Ok((void, moved))
    }

    /// Makes an older version (by its [`Entry::version_key`]) the entry again, by adding a
    /// new version with its contents (see [`Self::edit`]).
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
        let old = old.entry.clone();
        let version = self.clock.next_after(newest, now_secs());
        let revert = self.version(id, old.until, version, old.kind, old.values, old.void);
        let report = self.process(std::slice::from_ref(&revert), true)?;
        Ok((revert, report))
    }

    /// Stores versions received from `from` without running them; call [`Self::catch_up`]
    /// to apply them. Returns the keys of those that were new. Versions their authors didn't
    /// sign as they are (see [`author::verify`]) are left out, and so are those the rule
    /// doesn't allow, which are kept as refused. Versions made before the cutoff are only
    /// taken from a peer whose log was settled against it, while this one's settles
    /// (`settling`): they're the log that stands, and they're taken as they are.
    pub fn store_log(
        &mut self,
        mut entries: Vec<Entry>,
        from: PeerPrefix,
        settling: bool,
    ) -> Result<Vec<Key>, RunError> {
        let db = self.db.clone();
        let txn = db.write()?;
        // the tip, and where the state stops reflecting the log
        let tip = txn.get(Table::Meta, META_TIP)?;
        let mut dirty = txn.get(Table::Meta, META_DIRTY)?;
        let mut accepted = Vec::new();
        let now = now_secs();
        let ledger = self.ledger_id();
        let cutoff = self.config().cutoff.map(|c| cutoff_key(c.before));
        // each judged after the versions of its entry made before it
        entries.sort_by_key(|e| e.version_key());
        for entry in entries {
            let key = Key::of(&entry);
            if txn.get(Table::Log, &key.0)?.is_some() {
                continue;
            }
            if let Err(err) = author::verify(&entry, &ledger) {
                warn!("left out a version from {}: {err}", from.to_hex());
                continue;
            }
            let standing = cutoff.as_ref().is_some_and(|cutoff| key.0 < *cutoff);
            if standing != settling {
                continue;
            }
            if !settling && let Err(why) = self.judge(&txn, &entry) {
                txn.put(Table::Meta, &refused_key(&key.0), why.as_bytes())?;
                continue;
            }
            self.clock.observe(entry.version, now);
            let stored = StoredEntry {
                entry,
                from,
                stored_at: now,
            };
            let order = Self::insert(&txn, &stored)?;
            if tip.as_ref().is_some_and(|tip| order <= *tip) {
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

    /// Writes a version. Returns its entry's order key: the state has to be recomputed from
    /// there, as any version may change which one is in effect.
    fn insert(txn: &impl WriteTxn, stored: &StoredEntry) -> Result<Vec<u8>, RunError> {
        let key = stored.entry.version_key();
        txn.put(Table::Log, &key, &rmp_serde::to_vec(stored)?)?;
        txn.put(Table::Entries, &flip(&key), &[])?;
        Ok(order_key(stored.entry.id))
    }

    /// Stored versions from the log, as sync peers exchange them.
    pub fn log_for_sync(&self, keys: &[Key]) -> Result<Vec<Entry>, RunError> {
        let txn = self.db().read()?;
        let mut entries = Vec::with_capacity(keys.len());
        for key in keys {
            if let Some(bytes) = txn.get(Table::Log, &key.0)? {
                entries.push(decode_stored(&bytes)?.entry);
            }
        }
        Ok(entries)
    }

    /// Whether the log was settled against the config's cutoff, if it has one: until it is, it
    /// syncs only to settle, with peers whose logs are.
    pub fn settled(&self) -> Result<bool, RunError> {
        let Some(cutoff) = self.config().cutoff else {
            return Ok(true);
        };
        let settled = self.db().read()?.get(Table::Meta, META_SETTLED)?;
        let settled: Option<Cutoff> = settled.and_then(|s| rmp_serde::from_slice(&s).ok());
        Ok(settled == Some(cutoff))
    }

    /// The versions made before the cutoff, which settling reconciles.
    pub fn standing(&self) -> Standing<'_, S> {
        Standing(self)
    }

    /// Takes out of the log versions made before the cutoff that aren't of the log that stands
    /// (a peer whose log is settled doesn't have them), and settles it if it's the one that
    /// stands now. Returns whether it is.
    pub fn settle_without(&mut self, extra: &[Key]) -> Result<bool, RunError> {
        let Some(cutoff) = self.config().cutoff else {
            return Ok(true);
        };
        let txn = self.db.write()?;
        let mut dirty = txn.get(Table::Meta, META_DIRTY)?;
        for key in extra.iter().filter(|k| k.0 < cutoff_key(cutoff.before)) {
            if txn.get(Table::Log, &key.0)?.is_some() {
                lower_dirty(&mut dirty, remove(&txn, &key.0)?);
            }
        }
        if let Some(dirty) = dirty {
            txn.put(Table::Meta, META_DIRTY, &dirty)?;
        }
        txn.commit()?;
        self.settle()
    }

    /// Settles the log if its versions made before the cutoff are the ones that stand: then
    /// those made after it are judged again, by the rule in effect, which drops those it
    /// doesn't allow. Returns whether it's settled.
    fn settle(&mut self) -> Result<bool, RunError> {
        let Some(cutoff) = self.config().cutoff else {
            return Ok(true);
        };
        if self.settled()? {
            return Ok(true);
        }
        let db = self.db.clone();
        let txn = db.write()?;
        if log_fingerprint(&txn, cutoff.before)? != cutoff.fingerprint {
            return Ok(false);
        }
        for (key, _) in txn.scan(Table::Meta, META_REFUSED)? {
            txn.delete(Table::Meta, &key)?;
        }
        let mut dirty = txn.get(Table::Meta, META_DIRTY)?;
        let after = txn.range(Table::Log, &cutoff_key(cutoff.before), &IDS_END, usize::MAX)?;
        for (key, bytes) in after {
            let version = decode_stored(&bytes)?.entry;
            if let Err(why) = self.judge(&txn, &version) {
                lower_dirty(&mut dirty, remove(&txn, &key)?);
                txn.put(Table::Meta, &refused_key(&key), why.as_bytes())?;
            }
        }
        if let Some(dirty) = dirty {
            txn.put(Table::Meta, META_DIRTY, &dirty)?;
        }
        txn.put(Table::Meta, META_SETTLED, &rmp_serde::to_vec(&cutoff)?)?;
        txn.commit()?;
        Ok(true)
    }

    /// Applies stored entries the state doesn't reflect yet.
    pub fn catch_up(&mut self) -> Result<ApplyReport, RunError> {
        self.process(&[], false)
    }

    /// Discards the state and all snapshots and rebuilds them from the whole log, e.g. after
    /// the config changed.
    pub fn replay(&mut self) -> Result<ApplyReport, RunError> {
        let txn = self.db().write()?;
        self.rebuild(&txn)?;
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
            let count = match (&tip, txn.get(Table::Meta, META_COUNT)?) {
                (None, _) => 0,
                (Some(_), Some(count)) if count.len() == 8 => {
                    u64::from_le_bytes(count.try_into().unwrap())
                }
                // older stores didn't say
                (Some(tip), _) => count_ids(&txn, None, Some(tip))?,
            };
            return Ok(Start {
                after: tip,
                base: Overlay::default(),
                count,
                stale_from: None,
            });
        };

        // roll back: start from the newest snapshot before `from`, or from nothing
        let mut base = Overlay::default();
        base.clear(&[]);
        let snapshot = snapshot_keys(&txn)?.into_iter().filter(|k| *k < from).max();
        let mut count = 0;
        if let Some(snapshot) = &snapshot {
            let prefix = snapshot_prefix(snapshot);
            for (key, value) in txn.scan(Table::Snapshots, &prefix)? {
                base.put(key[prefix.len()..].to_vec(), value);
            }
            count = snapshot_count(&txn, snapshot)?;
        }
        trace!("rolling back to {snapshot:?} to apply entries from {from:?}");
        Ok(Start {
            after: snapshot,
            base,
            count,
            stale_from: Some(from),
        })
    }

    /// Which versions are in effect of the entries after the one with order key `after`
    /// (exclusive), with their order keys.
    fn entries_after(
        &self,
        after_key: Option<&[u8]>,
        limit: usize,
    ) -> Result<Vec<(Vec<u8>, InEffect)>, RunError> {
        let lower = match after_key {
            None => Vec::new(),
            Some(key) => match EntryId::from_bytes(key).and_then(after) {
                Some(lower) => lower,
                None => return Ok(Vec::new()),
            },
        };
        let txn = self.db().read()?;
        Ok(groups(&txn, &lower, &IDS_END, false, limit, &mut Some)?
            .into_iter()
            .map(|versions| {
                let key = order_key(versions[0].entry.id);
                (key, self.in_effect(versions.iter().map(|s| &s.entry)))
            })
            .collect())
    }

    /// Runs every entry the state doesn't reflect through the state module, in order, and commits
    /// the result. `new` versions (made here) aren't stored yet: if they're `strict` and the
    /// state module rejects any of them, nothing is committed; otherwise they're stored with the
    /// rest. Stored entries the state module rejects are no-ops, as they are on every peer.
    fn process(&mut self, new: &[Entry], strict: bool) -> Result<ApplyReport, RunError> {
        Ok(self.run_new(new, strict, true)?.0)
    }

    /// [`Self::process`], which commits nothing unless `commit`, also telling the [`Impact`]
    /// of the `new` versions.
    fn run_new(
        &mut self,
        new: &[Entry],
        strict: bool,
        commit: bool,
    ) -> Result<(ApplyReport, Impact), RunError> {
        for entry in new {
            let history = self.history(entry.id)?;
            let current = self.in_effect(history.iter().map(|s| &s.entry));
            self.rule
                .allows(
                    self.config(),
                    entry,
                    current.entry.as_ref(),
                    current.creator.as_ref(),
                )
                .map_err(RunError::Rejected)?;
        }

        let start = self.start(new)?;
        self.base = start.base;
        let mut progress = Progress {
            last: start.after,
            count: start.count,
            stale_from: start.stale_from,
            ..Progress::default()
        };
        let mut part = PartReport::default();
        let result = self.run_entries(new, strict, &mut progress, &mut part);
        let result = result.and_then(|()| match commit {
            true => self.snapshot_end(&mut progress),
            false => Ok(()),
        });
        let result = result.and_then(|()| match new {
            [] => self.commit(&mut progress),
            _ => Ok(()),
        });
        // what's committed with the new entries
        let base = std::mem::take(&mut self.base);
        result?;

        // what changed from what's stored, as the state module applied it last
        let mut impact = Impact::default();
        {
            let txn = self.db().read()?;
            for (id, why) in &part.failed {
                if let Failure::Rejected(why) = why
                    && txn.get(Table::Meta, &failed_key(*id))?.is_none()
                {
                    impact.rejected.push((*id, why.clone()));
                }
            }
            if let Some((id, why)) = &part.halted
                && halted_in(&txn)?.is_none_or(|(at, _)| at != *id)
            {
                impact.halted = Some((*id, why.clone()));
            }
        }

        let mut report = ApplyReport {
            applied: part.applied,
            halted: part.halted,
            ..ApplyReport::default()
        };
        for (id, why) in part.failed {
            match why {
                Failure::Rejected(why) => {
                    report.rejected.push(id);
                    report.failed.push((id, why));
                }
            }
        }
        if !new.is_empty() && commit {
            let txn = self.db().write()?;
            Self::write_progress(&txn, &mut progress, base, self.snapshots)?;
            let now = now_secs();
            for entry in new {
                let stored = StoredEntry {
                    entry: entry.clone(),
                    from: self.author.prefix(),
                    stored_at: now,
                };
                Self::insert(&txn, &stored)?;
            }
            self.save_clock(&txn)?;
            txn.commit()?;
        }
        Ok((report, impact))
    }

    /// Runs the entries after `progress` through the state module, and the `new` ones among them,
    /// until it halts at one. They fail as a whole if they're `strict` and it doesn't take one
    /// of them, or halts before it.
    fn run_entries(
        &mut self,
        new: &[Entry],
        strict: bool,
        progress: &mut Progress,
        report: &mut PartReport,
    ) -> Result<(), RunError> {
        let new_ids: HashSet<EntryId> = new.iter().map(|e| e.id).collect();
        // checked against the rule already
        let mut pending: Vec<(Vec<u8>, InEffect)> = new
            .iter()
            .map(|e| {
                let found = InEffect {
                    entry: Some(e.clone()),
                    ..InEffect::default()
                };
                (order_key(e.id), found)
            })
            .collect();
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

            for (key, found) in batch {
                if let Some(entry) = found.entry.filter(|e| !e.void) {
                    match self.execute(&entry)? {
                        None => {}
                        Some(Stop::Skip(why) | Stop::Halt(why))
                            if strict && new_ids.contains(&entry.id) =>
                        {
                            return Err(RunError::Rejected(why));
                        }
                        Some(Stop::Skip(why)) => {
                            report
                                .failed
                                .push((entry.id, Failure::Rejected(why.clone())));
                            progress.failures.push((entry.id, why));
                        }
                        Some(Stop::Halt(why)) => {
                            // the new entries after it can't be run through it
                            if strict && new_ids.iter().any(|id| *id > entry.id) {
                                return Err(RunError::Halted {
                                    entry: entry.id,
                                    why,
                                });
                            }
                            report.halted = Some((entry.id, why.clone()));
                            progress.halted = Some((entry.id, why));
                            return Ok(());
                        }
                    }
                    report.applied += 1;
                }
                progress.count += 1;
                progress.uncommitted += 1;
                progress.last = Some(key);
            }

            if at_end && pending.is_empty() {
                return Ok(());
            }
            if new.is_empty() && progress.uncommitted >= COMMIT_EVERY {
                self.commit(progress)?;
            }
        }
    }

    /// Has the state a run ended at snapshotted, unless a snapshot that stays is recent enough.
    fn snapshot_end(&self, progress: &mut Progress) -> Result<(), RunError> {
        let Some(last) = progress.last.clone() else {
            return Ok(());
        };
        let txn = self.db().read()?;
        let mut newest = 0;
        for key in snapshot_keys(&txn)? {
            if progress.stale_from.as_ref().is_none_or(|from| key < *from) {
                newest = newest.max(snapshot_count(&txn, &key)?);
            }
        }
        if progress.count >= newest + self.snapshots.every {
            progress.snapshot = Some((last, progress.count, self.current_state()?));
        }
        Ok(())
    }

    /// The full state as the state module sees it right now (stored state plus pending writes).
    fn current_state(&self) -> Result<Vec<Row>, RunError> {
        Ok(self
            .base
            .scan(&[], || stored_state(&self.db.read()?, &[]))?)
    }

    /// Commits what processing did so far.
    fn commit(&mut self, progress: &mut Progress) -> Result<(), RunError> {
        let base = std::mem::take(&mut self.base);
        let txn = self.db().write()?;
        Self::write_progress(&txn, progress, base, self.snapshots)?;
        txn.commit()?;
        Ok(())
    }

    fn write_progress(
        txn: &impl WriteTxn,
        progress: &mut Progress,
        base: Overlay,
        policy: Snapshots,
    ) -> Result<(), RunError> {
        let mut stale = Vec::new();
        if let Some(from) = progress.stale_from.take() {
            stale = snapshot_keys(txn)?
                .into_iter()
                .filter(|k| *k >= from)
                .collect();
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
        match progress.halted.take() {
            Some((id, why)) => txn.put(
                Table::Meta,
                META_HALTED,
                &[&id.to_bytes()[..], why.as_bytes()].concat(),
            )?,
            None => txn.delete(Table::Meta, META_HALTED)?,
        }
        base.apply(txn)?;
        let snapshot = progress.snapshot.take();
        // a stale snapshot of the same entry is mostly what it was
        if let Some((order, _, _)) = &snapshot {
            stale.retain(|key| key != order);
        }
        for key in stale {
            delete_snapshot(txn, &key)?;
        }
        if let Some((order, count, rows)) = snapshot {
            txn.put(
                Table::Meta,
                &[META_SNAPSHOT, &order].concat(),
                &count.to_le_bytes(),
            )?;
            let rows = rows.iter().map(|(k, v)| (&k[..], &v[..]));
            replace_rows(txn, Table::Snapshots, &snapshot_prefix(&order), rows)?;
            let mut aged = Vec::new();
            for key in snapshot_keys(txn)? {
                let age = count.saturating_sub(snapshot_count(txn, &key)?);
                aged.push((age, key));
            }
            aged.sort_by(|a, b| b.0.cmp(&a.0));
            let ages: Vec<u64> = aged.iter().map(|(age, _)| *age).collect();
            for ((_, key), kept) in aged.iter().zip(policy.kept(&ages)) {
                if !kept {
                    delete_snapshot(txn, key)?;
                }
            }
        }

        match &progress.last {
            Some(last) => txn.put(Table::Meta, META_TIP, last)?,
            None => txn.delete(Table::Meta, META_TIP)?,
        }
        txn.put(Table::Meta, META_COUNT, &progress.count.to_le_bytes())?;
        txn.delete(Table::Meta, META_SINCE_SNAPSHOT)?;
        txn.delete(Table::Meta, META_DIRTY)?;
        progress.uncommitted = 0;
        Ok(())
    }

    /// Runs the state module on one entry and, if it takes it, merges its state writes into
    /// `base`. The error is a host failure that must abort processing; a [`Stop`] is what the
    /// state module said instead (a crash halts it), which every peer will agree on.
    fn execute(&mut self, entry: &Entry) -> Result<Option<Stop>, RunError> {
        let mut running = match self.running.take() {
            Some(running) if running.hash == self.state.hash => running,
            _ => match self.instantiate() {
                Ok(running) => running,
                Err(err) => return Ok(Some(Stop::Halt(format!("it crashed: {err:#}")))),
            },
        };
        let data = running.store.data_mut();
        data.base = std::mem::take(&mut self.base);
        running
            .store
            .set_fuel(self.fuel_per_entry)
            .map_err(RunError::Store)?;
        let result = running.process(entry);
        // what it burned, whatever came of it: replays and checks burn it too
        let spent = self.fuel_per_entry - running.store.get_fuel().unwrap_or(0);
        self.fuel_spent.fetch_add(spent, Ordering::Relaxed);

        let data = running.store.data_mut();
        self.base = std::mem::take(&mut data.base);
        let pending = std::mem::take(&mut data.pending);
        let (stop, host_error) = (data.stop.take(), data.host_error.take());
        if result.is_ok() && running.memory.data_size(&running.store) <= RESTART_MEMORY {
            self.running = Some(running);
        }
        if let Some(err) = host_error {
            return Err(RunError::Store(anyhow::anyhow!(err)));
        }
        Ok(match (result, stop) {
            (Ok(()), None) => {
                self.base.merge(pending);
                None
            }
            (Ok(()), Some(stop)) => Some(stop),
            (Err(err), _) => Some(Stop::Halt(format!("it crashed: {err:#}"))),
        })
    }

    /// Instantiates the state module, and runs its `init`.
    fn instantiate(&self) -> anyhow::Result<Running<S>> {
        let data = WasmData {
            stop: None,
            host_error: None,
            db: self.db.clone(),
            base: Overlay::default(),
            pending: Overlay::default(),
            limits: StoreLimitsBuilder::new()
                .memory_size(DEFAULT_MAX_MEMORY)
                .build(),
        };
        let mut store = wasmtime::Store::new(&self.engine, data);
        store.limiter(|data| &mut data.limits);
        store.set_fuel(self.fuel_per_entry)?;
        let instance = self.linker.instantiate(&mut store, &self.state.module)?;
        let init = instance
            .get_typed_func::<(), ()>(&mut store, "init")?
            .call(&mut store, ());
        let spent = self.fuel_per_entry - store.get_fuel().unwrap_or(0);
        self.fuel_spent.fetch_add(spent, Ordering::Relaxed);
        init?;
        Ok(Running {
            hash: self.state.hash,
            malloc: instance.get_typed_func(&mut store, "malloc")?,
            process: instance.get_typed_func(&mut store, "process")?,
            memory: (instance.get_memory(&mut store, "memory"))
                .ok_or_else(|| anyhow::anyhow!("wasm doesn't export 'memory'"))?,
            store,
        })
    }
}

/// The log as syncs see it: its versions, and those refused, which the peers that have them
/// needn't send again.
impl<S: Store + 'static> KeySource for RunEnvironment<S> {
    fn keys(&self, lower: &Key, upper: &Key) -> anyhow::Result<Vec<Key>> {
        let txn = self.db().read()?;
        let mut keys: Vec<Key> = (keys_in(&txn, Table::Log, &lower.0, &upper.0)?)
            .into_iter()
            .map(Key)
            .collect();
        let (from, to) = (refused_key(&lower.0), refused_key(&upper.0));
        let refused = keys_in(&txn, Table::Meta, &from, &to)?;
        keys.extend((refused.into_iter()).map(|key| Key(key[META_REFUSED.len()..].to_vec())));
        keys.sort();
        Ok(keys)
    }
}

/// The versions of a ledger's log made before its config's cutoff: those that stand, once it's
/// settled.
pub struct Standing<'a, S: Store + 'static>(&'a RunEnvironment<S>);

impl<S: Store + 'static> KeySource for Standing<'_, S> {
    fn keys(&self, lower: &Key, upper: &Key) -> anyhow::Result<Vec<Key>> {
        let Some(cutoff) = self.0.config().cutoff else {
            return Ok(Vec::new());
        };
        let upper = upper.0.as_slice().min(&cutoff_key(cutoff.before)).to_vec();
        let keys = keys_in(&self.0.db().read()?, Table::Log, &lower.0, &upper)?;
        Ok(keys.into_iter().map(Key).collect())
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

    #[error("rejected: {0}")]
    Rejected(String),

    #[error("the state module is halted at entry {entry}, before it: {why}")]
    Halted { entry: EntryId, why: String },

    #[error("{0}")]
    Config(#[from] InvalidConfig),

    #[error("entry {0} not found")]
    NotFound(EntryId),

    #[error("it can't have happened by {until}, which is before it started, {when}")]
    EndsBeforeItStarts { when: u64, until: u64 },

    #[error("failed to encode to messagepack: {0}")]
    MessagePackEncode(#[from] rmp_serde::encode::Error),

    #[error("failed to decode from messagepack: {0}")]
    MessagePackDecode(#[from] rmp_serde::decode::Error),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MemStore, testing::COUNTER_WAT};

    /// the modules of these WATs
    fn modules(wats: &[&str]) -> Modules {
        wats.iter()
            .map(|wat| (ModuleHash::of(wat.as_bytes()), wat.as_bytes().to_vec()))
            .collect()
    }

    fn path(parts: &[KeyPart]) -> Vec<u8> {
        key::to_bytes(parts)
    }

    /// the ledger every test env is in, which peer 1 leads
    fn ledger() -> Lineage {
        crate::testing::ledger(&Author::from_secret([1; 32]), COUNTER_WAT.as_bytes())
    }

    fn env(peer: u8) -> RunEnvironment<MemStore> {
        let mut env = RunEnvironment::join(
            std::path::Path::new(""),
            &modules(&[COUNTER_WAT]),
            Author::from_secret([peer; 32]),
            ledger(),
        )
        .unwrap();
        env.snapshots = Snapshots {
            every: 3,
            oldest: 20,
            gaps: &[(8, 3), (u64::MAX, 8)],
        };
        env
    }

    /// the peer entries made elsewhere arrive from
    const REMOTE: PeerPrefix = PeerPrefix([2; 8]);

    /// who makes the entries made elsewhere
    fn remote_author() -> Author {
        Author::from_secret([2; 32])
    }

    fn signed(mut entry: Entry, by: &Author) -> Entry {
        by.sign(&mut entry, &ledger().config().ledger);
        entry
    }

    /// an entry created elsewhere, as it would arrive from a peer
    fn remote(when: u64, kind: &str) -> Entry {
        let id = EntryId::new(when, fastrand::u16(..), fastrand::u16(..));
        let entry = Entry {
            id,
            version: id,
            author: PeerPrefix::default(),
            kind: kind.into(),
            values: vec![],
            void: false,
            signature: None,
            until: None,
        };
        signed(entry, &remote_author())
    }

    /// a later version of `target`, published `secs` after it
    fn later(target: &Entry, secs: u64) -> EntryId {
        EntryId::new(target.version.secs() + secs, 0, fastrand::u16(..))
    }

    fn remote_void(target: &Entry) -> Entry {
        let void = Entry {
            version: later(target, 1),
            kind: String::new(),
            values: vec![],
            void: true,
            ..target.clone()
        };
        signed(void, &remote_author())
    }

    /// the counter state module counts entries and records the encoded size of the last one
    fn size_of(entry: &Entry) -> u64 {
        entry.process_bytes().len() as u64
    }

    fn state<S: Store>(env: &RunEnvironment<S>) -> serde_json::Value {
        env.state_json("").unwrap()
    }

    #[test]
    fn meters_the_fuel_burned_and_the_bytes_kept() {
        let mut env = env(1);
        let meter = env.fuel_meter();
        let before = table_sizes(env.db()).unwrap();
        assert_eq!(meter.load(Ordering::Relaxed), 0);

        env.store_log(vec![remote(100, "a")], REMOTE, false).unwrap();
        env.catch_up().unwrap();
        let once = meter.load(Ordering::Relaxed);
        assert!(once > 0);
        // a backdated entry replays the one after it, which burns fuel again
        env.store_log(vec![remote(50, "b")], REMOTE, false).unwrap();
        env.catch_up().unwrap();
        // three runs: the first also burned what starting the module does
        assert!(meter.load(Ordering::Relaxed) > 2 * once);

        let after = table_sizes(&*env.shared_db()).unwrap();
        assert!(after.log > before.log && after.state > before.state);
    }

    #[test]
    fn another_module_keeps_the_log_and_rebuilds_the_state() {
        let mut leader = env(1);
        let id = leader.ledger_id();
        // a new store founds another ledger
        let founder = Author::from_secret([1; 32]);
        let first = Config::first(
            crate::Member {
                key: founder.public(),
                name: String::new(),
                role: crate::MemberRole::Leader,
            },
            "Other",
            ModuleHash::of(COUNTER_WAT.as_bytes()),
        );
        let lineage = Lineage::founded(founder.sign_config(first));
        let founded = RunEnvironment::<MemStore>::join(
            std::path::Path::new(""),
            &modules(&[COUNTER_WAT]),
            founder,
            lineage,
        )
        .unwrap();
        assert_ne!(founded.ledger_id(), id);
        assert!(founded.leads());
        for kind in ["a", "b", "c"] {
            leader.add(kind.into(), vec![], None).unwrap();
        }
        assert_eq!(leader.state_json("c").unwrap(), 3);

        // rejects every entry
        let strict = COUNTER_WAT.replace("(i32.const 100)", "(i32.const 1)");
        let new_module = |c: &mut Config| c.state = ModuleHash::of(strict.as_bytes());
        assert!(leader.reconfigure(new_module, &Modules::new()).is_err());
        assert_eq!(leader.config().version, 1);
        let report = leader
            .reconfigure(new_module, &modules(&[&strict]))
            .unwrap();
        assert_eq!(leader.config().state, ModuleHash::of(strict.as_bytes()));
        assert_eq!(report.failed.len(), 3);
        assert_eq!(leader.state_json("c").unwrap(), serde_json::Value::Null);
        assert_eq!(leader.entries(Query::ALL).unwrap().len(), 3);
        assert_eq!((leader.ledger_id(), leader.config().version), (id, 2));

        // a follower gets the new config with the new module, and can't change it itself
        let mut follower = env(2);
        assert!(!follower.leads());
        assert!(matches!(
            follower.reconfigure(|c| c.rule = "false".into(), &Modules::new()),
            Err(RunError::Rejected(_))
        ));
        assert_eq!(
            follower.missing_modules(leader.config()),
            vec![ModuleHash::of(strict.as_bytes())]
        );
        assert!(
            follower
                .follow(leader.lineage().clone(), &Modules::new())
                .is_err()
        );
        let report = follower
            .follow(leader.lineage().clone(), &modules(&[&strict]))
            .unwrap();
        assert!(report.is_some());
        assert!(follower.missing_modules(leader.config()).is_empty());
        // and nothing happens the second time
        assert!(
            follower
                .follow(leader.lineage().clone(), &Modules::new())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn modules_that_only_read_the_state_keep_it() {
        let mut leader = env(1);
        for kind in ["a", "b"] {
            leader.add(kind.into(), vec![], None).unwrap();
        }
        // a report isn't run here, so its WASM isn't needed to name it
        let totals = crate::Module::new("totals", b"a report");
        let report = leader
            .reconfigure(|c| c.reports.push(totals.clone()), &Modules::new())
            .unwrap();
        assert_eq!(report.applied, 0);
        assert_eq!(leader.config().reports, vec![totals.clone()]);
        assert_eq!(leader.config().modules().len(), 2);
        assert!(leader.missing_modules(leader.config()).is_empty());
        assert_eq!(leader.state_json("c").unwrap(), 2);
        // nor two of them called the same
        assert!(
            leader
                .reconfigure(|c| c.reports.push(totals), &Modules::new())
                .is_err()
        );

        // a new rule rebuilds it
        let report = leader
            .reconfigure(|c| c.rule = "true || false".into(), &Modules::new())
            .unwrap();
        assert_eq!(report.applied, 2);
    }

    #[test]
    fn the_rule_decides_which_versions_are_kept() {
        let mut leader = env(1);
        let mut member = env(2);
        let entry = leader.add("k".into(), vec![], None).unwrap();
        member.store_log(vec![entry.clone()], REMOTE, false).unwrap();
        member.catch_up().unwrap();

        // only the creator edits or deletes; the leader changes anything
        leader
            .reconfigure(
                |c| c.rule = "previous == null || creator == author.key || author.leader".into(),
                &Modules::new(),
            )
            .unwrap();
        member
            .follow(leader.lineage().clone(), &Modules::new())
            .unwrap();
        assert!(matches!(
            member.delete(entry.id),
            Err(RunError::Rejected(_))
        ));

        // the member's log was the leader's when it changed the rule: it stands
        assert!(member.settled().unwrap());

        // a peer that ignores the rule deletes it anyway: everyone refuses that version, which
        // syncs count as had
        let void = remote_void(&entry);
        for env in [&mut leader, &mut member] {
            assert!(env.store_log(vec![void.clone()], REMOTE, false).unwrap().is_empty());
            env.catch_up().unwrap();
            assert_eq!(env.state_json("c").unwrap(), 1);
            assert_eq!(env.get_entry(entry.id).unwrap(), Some(entry.clone()));
            assert_eq!(env.raw_entries(Query::ALL).unwrap()[0].versions, 1);
            assert_eq!(env.keys(&Key::min(), &Key::max()).unwrap().len(), 2);
        }
        // the member's own entries are its to change
        let own = member.add("k".into(), vec![], None).unwrap();
        member.edit(own.id, None, "kk".into(), vec![]).unwrap();
        assert_eq!(member.state_json("c").unwrap(), 2);

        // versions made before a rule changes stand as the leader had them: the member's own,
        // which the leader didn't have, go once it settles
        leader.clock.observe(member.clock.latest(), now_secs());
        leader
            .reconfigure(|c| c.rule = "author.leader".into(), &Modules::new())
            .unwrap();
        assert!(leader.settled().unwrap());
        member
            .follow(leader.lineage().clone(), &Modules::new())
            .unwrap();
        assert!(!member.settled().unwrap());
        let extra: Vec<Key> = (member.history(own.id).unwrap().iter())
            .map(|v| Key::of(&v.entry))
            .collect();
        assert!(member.settle_without(&extra).unwrap());
        member.catch_up().unwrap();
        assert_eq!(member.state_json("c").unwrap(), 1);
        assert_eq!(member.raw_entries(Query::ALL).unwrap().len(), 1);
        assert!(matches!(
            member.add("k".into(), vec![], None),
            Err(RunError::Rejected(_))
        ));
        assert!(
            leader
                .reconfigure(|c| c.rule = "author.".into(), &Modules::new())
                .is_err()
        );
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
        in_order.store_log(entries.clone(), REMOTE, false).unwrap();
        assert_eq!(in_order.catch_up().unwrap().applied, 20);
        assert_eq!(state(&in_order), expected);

        // one at a time, newest first, catching up after each: every arrival rolls back
        let mut reversed = env(9);
        for e in entries.iter().rev() {
            reversed.store_log(vec![e.clone()], REMOTE, false).unwrap();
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
            shuffled.store_log(chunk.to_vec(), REMOTE, false).unwrap();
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
        let wasm = modules(&[COUNTER_WAT]);
        drop(
            RunEnvironment::<S>::join(dir.path(), &wasm, Author::from_secret([1; 32]), ledger())
                .unwrap(),
        );
        // opening it again keeps the ledger it joined
        let open = || {
            let mut env =
                RunEnvironment::<S>::open(dir.path(), &wasm, Author::from_secret([1; 32])).unwrap();
            env.snapshots = Snapshots {
                every: 2,
                oldest: 16,
                gaps: &[],
            };
            env
        };
        let entries: Vec<Entry> = (0..9)
            .map(|i| remote(10 + i, &"k".repeat(1 + i as usize)))
            .collect();
        {
            let mut env = open();
            env.store_log(entries[4..].to_vec(), REMOTE, false).unwrap();
            env.catch_up().unwrap();
        }
        let mut env = open();
        env.store_log(entries[..4].to_vec(), REMOTE, false).unwrap();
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
        let (_, report) = env.add_with_report("k".into(), vec![], None, None).unwrap();
        assert_eq!(report.applied, 1);
        assert_eq!(state(&env)["c"], 9);

        // visiting from past the last key finds nothing
        let txn = env.db().read().unwrap();
        let mut seen = 0;
        txn.visit(Table::Entries, &IDS_END, &mut |_, _| {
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
        assert_eq!(a.author, Author::from_secret([1; 32]).prefix());
        // an entry from a peer whose clock is ahead pushes ours
        let ahead = remote(now_secs() + 30, "c");
        env.store_log(vec![ahead.clone()], REMOTE, false).unwrap();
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
        let future = signed(future, env.author());
        env.store_log(vec![future.clone()], REMOTE, false).unwrap();
        env.catch_up().unwrap();
        let (edit, _) = env.edit(d.id, None, "g".into(), vec![]).unwrap();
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
        env.store_log(vec![remote(1, "a"), bad.clone(), remote(9, "b")], REMOTE, false)
            .unwrap();
        let report = env.catch_up().unwrap();
        assert_eq!(report.applied, 3);
        assert_eq!(report.failed, vec![(bad.id, "too long".to_string())]);
        assert_eq!(state(&env)["c"], 2);
        assert_eq!(env.failure(bad.id).unwrap(), Some("too long".to_string()));

        // fixing it by editing it
        env.edit(bad.id, None, "fine".into(), vec![]).unwrap();
        assert_eq!(state(&env)["c"], 3);
        assert_eq!(env.failure(bad.id).unwrap(), None);
    }

    #[test]
    fn backdated_entries_report_what_they_break() {
        let mut env = env(1);
        env.add("a".into(), vec![], Some(100)).unwrap();
        let (_, report) = env
            .add_with_report("b".into(), vec![], Some(50), None)
            .unwrap();
        assert_eq!(report.applied, 2);
        assert!(report.failed.is_empty());
    }

    #[test]
    fn times_can_be_approximate() {
        let mut env = env(1);
        // sometime between 100 and 160
        let (a, _) = env
            .add_with_report("a".into(), vec![], Some(100), Some(160))
            .unwrap();
        assert_eq!((a.when(), a.until), (100, Some(160)));
        assert_eq!(env.get_entry(a.id).unwrap(), Some(a.clone()));
        assert!(matches!(
            env.add_with_report("b".into(), vec![], Some(100), Some(100)),
            Err(RunError::EndsBeforeItStarts {
                when: 100,
                until: 100
            })
        ));

        // edits change it, or make it exact; reverts bring it back
        let (exact, _) = env.edit(a.id, None, "a".into(), vec![]).unwrap();
        assert_eq!(exact.until, None);
        assert!(env.edit(a.id, Some(50), "a".into(), vec![]).is_err());
        let (back, _) = env.revert(a.id, &a.version_key()).unwrap();
        assert_eq!(back.until, Some(160));
    }

    #[test]
    fn programs_halt_at_what_they_cant_apply_and_skip_what_they_skip() {
        let mut env = env(1);
        env.add("a".into(), vec![], Some(100)).unwrap();
        // from a peer: one it skips, one it halts at, and one after it
        let skipped = remote(200, &"s".repeat(80));
        let halting = remote(300, &"h".repeat(200));
        let after = remote(400, "b");
        env.store_log(vec![skipped.clone(), halting.clone(), after], REMOTE, false)
            .unwrap();
        let report = env.catch_up().unwrap();
        assert_eq!(
            report.halted,
            Some((halting.id, "way too long".to_string()))
        );
        assert_eq!(report.failed, vec![(skipped.id, "too long".to_string())]);
        // its state stops right before it
        assert_eq!(state(&env)["c"], 1);
        assert_eq!(
            env.halted().unwrap(),
            Some((halting.id, "way too long".to_string()))
        );
        assert_eq!(
            env.failure(halting.id).unwrap(),
            Some("halted here: way too long".to_string())
        );
        // nothing new goes through it after where it halted
        assert!(matches!(
            env.add("c".into(), vec![], None),
            Err(RunError::Halted { entry, .. }) if entry == halting.id
        ));
        // before it, it does
        env.add("c".into(), vec![], Some(250)).unwrap();
        assert_eq!(state(&env)["c"], 2);

        // once the entry changes, it goes on
        env.delete(halting.id).unwrap();
        assert_eq!(env.halted().unwrap(), None);
        assert_eq!(state(&env)["c"], 3);
        env.add("c".into(), vec![], None).unwrap();
        assert_eq!(state(&env)["c"], 4);
    }

    #[test]
    fn edits_deletes_and_reverts_are_versions() {
        let mut env = env(1);
        let a = env.add("a".into(), vec![], Some(100)).unwrap();
        let b = env.add("bb".into(), vec![], Some(200)).unwrap();
        assert_eq!(state(&env)["last"], size_of(&b));

        // an edit keeps the id, and so the time and place in the order
        let (a2, _) = env.edit(a.id, None, "aaaa".into(), vec![]).unwrap();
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

        let (b2, _) = env.edit(b.id, None, "b2".into(), vec![]).unwrap();
        assert_eq!(state(&env)["last"], size_of(&b2));

        // a rejected edit leaves the entry as it was
        assert!(env.edit(b.id, None, "x".repeat(80), vec![]).is_err());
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
        assert!(history.iter().all(|v| v.from == env.peer()));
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
        env.store_log(vec![remote_void(&b), a.clone()], REMOTE, false)
            .unwrap();
        env.catch_up().unwrap();
        env.store_log(vec![b.clone()], PeerPrefix([3; 8]), false).unwrap();
        env.catch_up().unwrap();
        assert_eq!(
            state(&env),
            serde_json::json!({ "c": 1, "last": size_of(&a) })
        );
        // whoever sent each version is remembered
        let froms: Vec<PeerPrefix> = env.history(b.id).unwrap().iter().map(|v| v.from).collect();
        assert_eq!(froms, vec![PeerPrefix([3; 8]), REMOTE]);

        // concurrent edits: the one published last wins everywhere, whatever the arrival order
        let edit = |author: u8, kind: &str, secs: u64| {
            let edit = Entry {
                version: later(&a, secs),
                kind: kind.into(),
                ..a.clone()
            };
            signed(edit, &Author::from_secret([author; 32]))
        };
        env.store_log(vec![edit(7, "from-7", 5)], REMOTE, false).unwrap();
        env.catch_up().unwrap();
        env.store_log(vec![edit(4, "from-4", 9)], REMOTE, false).unwrap();
        env.catch_up().unwrap();
        assert_eq!(env.get_entry(a.id).unwrap().unwrap().kind, "from-4");
        // and one published before the newest one is history right away
        env.store_log(vec![edit(8, "from-8", 7)], REMOTE, false).unwrap();
        env.catch_up().unwrap();
        assert_eq!(env.get_entry(a.id).unwrap().unwrap().kind, "from-4");
        assert_eq!(env.history(a.id).unwrap().len(), 4);
        // and a version that's already there is no news
        assert!(env.store_log(vec![a], REMOTE, false).unwrap().is_empty());
    }

    #[test]
    fn snapshots_are_taken_at_the_end_bounded_and_invalidated() {
        let mut env = env(1);
        let snapshots = |env: &RunEnvironment<MemStore>| {
            let txn = env.db().read().unwrap();
            let keys = snapshot_keys(&txn).unwrap();
            (keys.iter().map(|k| snapshot_count(&txn, k).unwrap())).collect::<Vec<u64>>()
        };
        // a run snapshots where it ends, and none of the states it goes through
        for i in 0..30 {
            env.store_log(vec![remote(100 + i, "a")], REMOTE, false).unwrap();
        }
        env.catch_up().unwrap();
        assert_eq!(snapshots(&env), [30]);

        // runs that end often snapshot as often as it says, and drop them as they age
        for i in 30..60 {
            env.store_log(vec![remote(100 + i, "a")], REMOTE, false).unwrap();
            env.catch_up().unwrap();
        }
        let taken = snapshots(&env);
        assert!(taken.iter().all(|at| 60 - at <= 20 + 3), "{taken:?}");
        assert!((2..=7).contains(&taken.len()), "{taken:?}");

        // an entry among them drops the snapshots after it, and processing resumes from the one
        // before it, up to the end
        env.store_log(vec![remote(155, "b")], REMOTE, false).unwrap();
        let report = env.catch_up().unwrap();
        assert!(report.applied <= 12, "replayed {} entries", report.applied);
        assert_eq!(state(&env)["c"], 61);
        assert!(snapshots(&env).iter().all(|at| *at <= 56 || *at == 61));
    }

    #[test]
    fn adds_right_after_an_entry() {
        let mut env = env(1);
        let a = env.add("a".into(), vec![], Some(100)).unwrap();
        let b = env.add("b".into(), vec![], Some(200)).unwrap();
        let (c, _) = env
            .add_after_with_report("c".into(), vec![], a.id, None)
            .unwrap();
        // the same second (the counter is in ids_after_stay_in_their_second)
        assert_eq!(c.id.secs(), 100);
        let kinds: Vec<_> = (env.entries(Query::ALL).unwrap().into_iter())
            .map(|e| e.kind)
            .collect();
        assert_eq!(kinds, ["a", "c", "b"]);
        assert!(c.id < b.id);

        // between an entry and the next one, even when the next counter is taken
        let (d, _) = env
            .add_after_with_report("d".into(), vec![], a.id, None)
            .unwrap();
        assert!(a.id < d.id && d.id < c.id, "{a:?} {d:?} {c:?}");
    }

    #[test]
    fn entries_at_a_past_second_go_in_the_order_added() {
        let mut env = env(1);
        let ids: Vec<_> = (0..5)
            .map(|i| env.add(i.to_string(), vec![], Some(100)).unwrap().id)
            .collect();
        assert!(ids.iter().all(|id| id.secs() == 100));
        assert_eq!(ids[0].counter(), 0);
        assert!(ids.is_sorted(), "{ids:?}");
    }

    #[test]
    fn ids_after_stay_in_their_second() {
        let a = EntryId::new(100, 5, 10);
        let id = id_after(a, None).unwrap();
        assert_eq!((id.secs(), id.counter()), (100, 6));
        // the next counter is taken from below by the next entry
        let next = EntryId::new(100, 6, 0);
        let id = id_after(a, Some(next)).unwrap();
        assert!(a < id && id < next);
        // no room at all
        assert_eq!(id_after(a, Some(EntryId(a.0 + 1))), None);
        let last = EntryId::new(100, EntryId::MAX_COUNTER, 0xffff);
        assert_eq!(id_after(last, None), None);
    }

    #[test]
    fn unsigned_and_forged_versions_are_left_out() {
        let mut env = env(1);
        let good = remote(10, "a");
        let mut unsigned = remote(20, "b");
        unsigned.signature = None;
        let mut tampered = remote(30, "c");
        tampered.kind = "cc".into();
        // signed by its sender, but naming someone else as its author
        let mut forged = remote(40, "d");
        Author::from_secret([9; 32]).sign(&mut forged, &env.ledger_id());
        forged.author = remote_author().prefix();
        // signed for another ledger
        let mut elsewhere = remote(50, "e");
        remote_author().sign(&mut elsewhere, &LedgerId([0; 32]));
        let accepted = env
            .store_log(
                vec![good.clone(), unsigned, tampered, forged, elsewhere],
                REMOTE, false,
            )
            .unwrap();
        assert_eq!(accepted, vec![Key::of(&good)]);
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
        let rows = overlay.scan(&[], || stored_state(&read, &[])).unwrap();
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
        assert_eq!(stored_state(&db.read().unwrap(), &[]).unwrap(), rows);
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

    /// A state module where entries depend on others: an "open" entry (one that encodes to more
    /// than 60 bytes) sets `c`, and the others are skipped unless one was applied before them.
    const GATE_WAT: &str = r#"
(module
  (import "env" "state_get_internal" (func $get (param i32 i32) (result i32)))
  (import "env" "state_modify_internal" (func $modify (param i32 i32 i32 i32 i32) (result i32)))
  (import "env" "return_err" (func $err (param i32 i32)))
  (import "env" "return_skip" (func $skip (param i32 i32)))
  (memory (export "memory") 2)
  (global $heap (mut i32) (i32.const 4096))
  ;; path "c"
  (data (i32.const 0) "\81c")
  ;; a row blob: one row, empty relative key, 1-byte value
  (data (i32.const 16) "\01\00\00\00\00\00\01\00\00\00\01")
  (data (i32.const 64) "nothing is open")
  (func (export "malloc") (param $size i32) (result i32)
    (local $p i32)
    (local.set $p (global.get $heap))
    (global.set $heap (i32.add (global.get $heap) (local.get $size)))
    (local.get $p))
  (func (export "init"))
  (func (export "process") (param $ptr i32) (param $len i32)
    (if (i32.gt_u (local.get $len) (i32.const 60))
      (then
        (drop (call $modify (i32.const 0) (i32.const 2) (i32.const 16) (i32.const 11) (i32.const 7)))
        (return)))
    ;; the rows of "c": [u32 blob length][u32 row count]...
    (if (i32.eqz (i32.load (i32.add (call $get (i32.const 0) (i32.const 2)) (i32.const 4))))
      (then (call $skip (i32.const 64) (i32.const 15))))))
"#;

    fn gate_env() -> RunEnvironment<MemStore> {
        RunEnvironment::join(
            std::path::Path::new(""),
            &modules(&[GATE_WAT]),
            Author::from_secret([1; 32]),
            crate::testing::ledger(&Author::from_secret([1; 32]), GATE_WAT.as_bytes()),
        )
        .unwrap()
    }

    fn open_values() -> Vec<(String, rmpv::Value)> {
        vec![("note".into(), "x".repeat(40).into())]
    }

    #[test]
    fn checks_tell_what_a_change_breaks_after_it() {
        let mut env = gate_env();
        let open = env.add("open".into(), open_values(), Some(1000)).unwrap();
        let after = env.add("x".into(), vec![], Some(2000)).unwrap();
        // an entry that's already rejected isn't news
        let mut early = env.add("open".into(), open_values(), Some(500)).unwrap();
        let rejected = remote(400, "x");
        env.store_log(vec![rejected.clone()], REMOTE, false).unwrap();
        env.catch_up().unwrap();
        assert!(env.failure(rejected.id).unwrap().is_some());
        early = env.get_entry(early.id).unwrap().unwrap();

        // deleting the open entry before `after` breaks it, but the earlier one still opens
        assert!(env.check_delete(open.id).unwrap().is_empty());
        env.delete(early.id).unwrap();
        let impact = env.check_delete(open.id).unwrap();
        assert_eq!(
            impact.rejected,
            vec![(after.id, "nothing is open".to_string())]
        );
        assert!(impact.halted.is_none());

        // so does editing it into one that doesn't open, but not into one that still does
        let impact = env
            .check_edit(open.id, None, "x".into(), vec![])
            .unwrap_err();
        assert!(matches!(impact, RunError::Rejected(_)), "{impact:?}");
        assert!(
            env.check_edit(open.id, None, "open".into(), open_values())
                .unwrap()
                .is_empty()
        );

        // a new entry is checked as adding it is
        assert!(matches!(
            env.check_add("x".into(), vec![], Some(100), None),
            Err(RunError::Rejected(_))
        ));
        assert!(
            env.check_add("x".into(), vec![], Some(3000), None)
                .unwrap()
                .is_empty()
        );

        // checking stores nothing
        assert_eq!(env.entries(Query::ALL).unwrap().len(), 3);
        assert_eq!(env.failure(after.id).unwrap(), None);
        let impact = env.check_delete(open.id).unwrap();
        assert_eq!(impact.rejected.len(), 1);
        env.delete(open.id).unwrap();
        assert!(env.failure(after.id).unwrap().is_some());
    }
}
