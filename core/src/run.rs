use crate::author::{self, Author};
use crate::ledger::{self, Config, InvalidConfig, Program, Rule, SignedConfig};
use crate::program::{LedgerId, ModuleHash, ProgramId};
use crate::store::{ReadTxn, Row, Store, Table, WriteTxn};
use crate::sync::{Key, KeySource};
use log::{trace, warn};
use rigatonn_common::entry::{Entry, EntryId, Hlc, PeerPrefix, StoredEntry, VERSION_KEY_LEN};
use rigatonn_common::key::{self, KeyPart};
use rigatonn_common::state::State;
use rigatonn_common::{Opcode, rmp_json, value};
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::io::Cursor;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use wasmtime::{Caller, Engine, Linker, Module, StoreLimits, StoreLimitsBuilder};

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

/// The rest of the bookkeeping is a program's, under `program:` ++ its id (see
/// [`program_meta`]), as is its state, which is under its id in `State` and `Snapshots`.
const META_PROGRAM: &[u8] = b"program:";
/// id of the last entry the state reflects
const META_TIP: &[u8] = b"tip";
/// id of the oldest entry at or before the tip that isn't reflected correctly in the state
/// (because a version of it arrived late, or was made here)
const META_DIRTY: &[u8] = b"dirty";
/// entries applied since the last snapshot
const META_SINCE_SNAPSHOT: &[u8] = b"since_snapshot";
/// `snapshot:` ++ entry id: a snapshot of the state right after that entry
const META_SNAPSHOT: &[u8] = b"snapshot:";
/// `failed:` ++ entry id => why the program skipped the entry the last time it was applied
const META_FAILED: &[u8] = b"failed:";
/// the entry the program halted at (its id, then why): its state stops right before it
const META_HALTED: &[u8] = b"halted";
/// the newest id made or seen here, which the clock that makes ids starts from
const META_CLOCK: &[u8] = b"clock";
/// the ledger's configs: big-endian version => messagepack [`SignedConfig`]
const META_CONFIG: &[u8] = b"config:";
/// the version of the config the state was built under, which is rebuilt under another
const META_BUILT: &[u8] = b"built";

/// The key of a program's `key` in `Meta`.
fn program_meta(program: &ProgramId, key: &[u8]) -> Vec<u8> {
    [META_PROGRAM, &program.0[..], key].concat()
}

/// The WASM of programs, by the hash of their module.
pub type Modules = BTreeMap<ModuleHash, Vec<u8>>;

/// One of the ledger's programs, compiled.
pub(crate) struct Runner {
    pub(crate) program: Program,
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
/// Every program of the ledger runs every entry, each building its own state: a program may
/// reject an entry another one accepts.
pub struct RunEnvironment<S: Store + 'static> {
    pub(crate) engine: Engine,
    /// the programs of the config in effect, in its order
    pub(crate) programs: Vec<Runner>,
    /// the ledger's configs, oldest first: the last one is in effect
    chain: Vec<SignedConfig>,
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
    pub snapshot_interval: u64,
    pub max_snapshots: usize,
    /// the fuel its programs have burned on entries since it was opened, for hosts that charge
    /// for it: shared, so they can read it without waiting for the environment
    fuel_spent: Arc<AtomicU64>,
}

impl<S: Store + 'static> std::fmt::Debug for RunEnvironment<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<RunEnvironment {:?}>", self.author)
    }
}

/// What a program instance can reach while processing one entry. Each entry gets a fresh
/// wasmtime store (instances are only freed with their store), and `base` is lent to it.
struct WasmData<S> {
    /// what the program said to do instead of applying the entry, if anything
    stop: Option<Stop>,
    /// set when a host function failed for reasons that aren't the program's fault
    host_error: Option<String>,
    db: Arc<S>,
    /// the program whose state it is
    program: ProgramId,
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
    /// entries the rule didn't allow or a program skipped, and why: they're kept in the log
    /// but have no effect on the state (of that program)
    pub failed: Vec<(EntryId, String)>,
    /// which program skipped which entry, of those
    pub rejected: Vec<(ProgramId, EntryId)>,
    /// the programs that halted at an entry, and why: their states stop right before it
    pub halted: Vec<(ProgramId, EntryId, String)>,
}

/// What a change (a new entry, an edit, a deletion) does to the entries besides the one it
/// changes, which it can't tell from the entry itself: an entry after it that needed what it
/// changes is now rejected, say. Found with [`RunEnvironment::check_add`] and the like, which
/// run the change and replay what follows without storing anything.
///
/// Entries stored but not applied yet (that arrived while a program was halted, say) are
/// applied too, and count if a program rejects them.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Impact {
    /// entries a program would reject, which it didn't the last time it applied them, and why
    pub rejected: Vec<(ProgramId, EntryId, String)>,
    /// programs that would halt at an entry, which aren't halted at it now, and why
    pub halted: Vec<(ProgramId, EntryId, String)>,
}

impl Impact {
    pub fn is_empty(&self) -> bool {
        self.rejected.is_empty() && self.halted.is_empty()
    }
}

impl ApplyReport {
    /// How many entries a program rejected.
    pub fn rejected_by(&self, program: &ProgramId) -> usize {
        self.rejected.iter().filter(|(p, _)| p == program).count()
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

    /// Writes it to `program`'s state.
    fn apply(&self, txn: &impl WriteTxn, program: &ProgramId) -> anyhow::Result<()> {
        for prefix in &self.cleared {
            txn.delete_prefix(Table::State, &[&program.0[..], prefix].concat())?;
        }
        for (key, value) in &self.writes {
            txn.put(Table::State, &[&program.0[..], key].concat(), value)?;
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

/// The stored state of `program` under `prefix`, with keys relative to the program's state.
pub(crate) fn stored_state(
    txn: &impl ReadTxn,
    program: &ProgramId,
    prefix: &[u8],
) -> anyhow::Result<Vec<Row>> {
    let rows = txn.scan(Table::State, &[&program.0[..], prefix].concat())?;
    Ok(rows
        .into_iter()
        .map(|(key, value)| (key[program.0.len()..].to_vec(), value))
        .collect())
}

/// State rows under `prefix`, with keys relative to it, as the program currently sees them.
fn scan_relative<S: Store>(data: &WasmData<S>, prefix: &[u8]) -> anyhow::Result<Vec<Row>> {
    let mut rows = data.pending.scan(prefix, || {
        data.base.scan(prefix, || {
            let read = || stored_state(&data.db.read()?, &data.program, prefix);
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
        .map_err(RunError::Linking)?
        .func_wrap(
            "env",
            "form_reply",
            |_: Caller<'_, WasmData<S>>, _: i32, _: i32| -> wasmtime::Result<()> {
                Err(wasmtime::Error::msg(
                    "forms can only be answered from the form handlers, not from process",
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

/// Compiles the programs of `config`, reusing the modules of those `compiled` already. On
/// failure, `compiled` is handed back.
fn compile_programs(
    engine: &Engine,
    config: &Config,
    compiled: Vec<Runner>,
    modules: &Modules,
) -> Result<Vec<Runner>, (Vec<Runner>, RunError)> {
    let mut programs = Vec::new();
    for program in &config.programs {
        let module = match compiled.iter().find(|r| r.program.module == program.module) {
            Some(runner) => runner.module.clone(),
            None => {
                let result = match modules.get(&program.module) {
                    None => Err(RunError::BadWasm(format!(
                        "the module of {} isn't here",
                        program.name
                    ))),
                    Some(wasm) if ModuleHash::of(wasm) != program.module => {
                        Err(RunError::BadWasm(format!(
                            "it isn't the module the ledger's config names for {}",
                            program.name
                        )))
                    }
                    Some(wasm) => compile(engine, wasm),
                };
                match result {
                    Ok(module) => module,
                    Err(err) => return Err((compiled, err)),
                }
            }
        };
        programs.push(Runner {
            program: program.clone(),
            module,
        });
    }
    Ok(programs)
}

/// Fails unless an event that started at `id`'s time and happened by `until`, if that's given,
/// ends after it starts.
fn check_time(id: EntryId, until: Option<u64>) -> Result<(), RunError> {
    match until {
        Some(until) if !rigatonn_common::entry::valid_until(id.secs(), Some(until)) => {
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
    /// the programs' states, and their snapshots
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
/// it has, and which programs rejected it.
#[derive(Debug, Clone, PartialEq)]
pub struct RawEntry {
    pub current: StoredEntry,
    pub versions: usize,
    /// the programs that rejected the entry the last time they applied it, and why: it has no
    /// effect on their state
    pub failures: Vec<(ProgramId, String)>,
}

fn decode_stored(bytes: &[u8]) -> Result<StoredEntry, RunError> {
    Ok(rmp_serde::from_slice(bytes)?)
}

fn halted_in(
    txn: &impl ReadTxn,
    program: &ProgramId,
) -> Result<Option<(EntryId, String)>, RunError> {
    Ok(txn
        .get(Table::Meta, &program_meta(program, META_HALTED))?
        .and_then(|bytes| {
            let id = EntryId::from_bytes(bytes.get(..EntryId::LEN)?)?;
            Some((
                id,
                String::from_utf8_lossy(&bytes[EntryId::LEN..]).into_owned(),
            ))
        }))
}

fn failed_key(program: &ProgramId, id: EntryId) -> Vec<u8> {
    [&program_meta(program, META_FAILED)[..], &id.to_bytes()[..]].concat()
}

fn snapshot_keys(txn: &impl ReadTxn, program: &ProgramId) -> anyhow::Result<Vec<Vec<u8>>> {
    let prefix = program_meta(program, META_SNAPSHOT);
    Ok(txn
        .scan(Table::Meta, &prefix)?
        .into_iter()
        .map(|(k, _)| k[prefix.len()..].to_vec())
        .collect())
}

/// Snapshot rows are keyed by the program's id, the length-prefixed order key, then the state
/// path.
fn snapshot_prefix(program: &ProgramId, order: &[u8]) -> Vec<u8> {
    [
        &program.0[..],
        &(order.len() as u16).to_be_bytes()[..],
        order,
    ]
    .concat()
}

fn delete_snapshot(txn: &impl WriteTxn, program: &ProgramId, order: &[u8]) -> anyhow::Result<()> {
    txn.delete(
        Table::Meta,
        &[&program_meta(program, META_SNAPSHOT)[..], order].concat(),
    )?;
    txn.delete_prefix(Table::Snapshots, &snapshot_prefix(program, order))
}

/// The programs whose bookkeeping is in the store.
fn stored_programs(txn: &impl ReadTxn) -> anyhow::Result<BTreeSet<ProgramId>> {
    let mut found = BTreeSet::new();
    let mut from = META_PROGRAM.to_vec();
    loop {
        let mut next = None;
        txn.visit(Table::Meta, &from, &mut |key, _| {
            if let Some(id) = key.strip_prefix(META_PROGRAM)
                && let Some(id) = id.get(..16)
            {
                next = Some(ProgramId(id.try_into().expect("16 bytes")));
            }
            ControlFlow::Break(())
        })?;
        let Some(id) = next else {
            return Ok(found);
        };
        found.insert(id);
        // past every key of this program
        match u128::from_be_bytes(id.0).checked_add(1) {
            Some(after) => from = [META_PROGRAM, &after.to_be_bytes()[..]].concat(),
            None => return Ok(found),
        }
    }
}

fn lower_dirty(dirty: &mut Option<Vec<u8>>, key: Vec<u8>) {
    if dirty.as_ref().is_none_or(|d| key < *d) {
        *dirty = Some(key);
    }
}

/// The configs stored, oldest first.
fn stored_chain(db: &impl Store) -> Result<Vec<SignedConfig>, RunError> {
    db.read()?
        .scan(Table::Meta, META_CONFIG)?
        .into_iter()
        .map(|(_, bytes)| Ok(rmp_serde::from_slice(&bytes)?))
        .collect()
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

/// The entries with ids in `lower..upper` (as bytes), at most `limit` of them, each with every
/// version of it, oldest first.
fn groups(
    txn: &impl ReadTxn,
    lower: &[u8],
    upper: &[u8],
    limit: usize,
) -> Result<Vec<Vec<StoredEntry>>, RunError> {
    let mut groups: Vec<Vec<Vec<u8>>> = Vec::new();
    let mut bad_key = false;
    txn.visit(Table::Entries, lower, &mut |key, _| {
        if key >= upper {
            return ControlFlow::Break(());
        }
        if key.len() != VERSION_KEY_LEN {
            bad_key = true;
            return ControlFlow::Break(());
        }
        // an entry's versions follow each other, the newest last
        if let Some(group) = groups.last_mut()
            && group[0][..EntryId::LEN] == key[..EntryId::LEN]
        {
            group.push(key.to_vec());
            return ControlFlow::Continue(());
        }
        if groups.len() >= limit {
            return ControlFlow::Break(());
        }
        groups.push(vec![key.to_vec()]);
        ControlFlow::Continue(())
    })?;
    if bad_key {
        return Err(anyhow::anyhow!("invalid key in the entries table").into());
    }
    groups
        .into_iter()
        .map(|keys| keys.iter().map(|key| stored_at_id_key(txn, key)).collect())
        .collect()
}

/// Which version of an entry is in effect.
#[derive(Default)]
struct InEffect {
    entry: Option<Entry>,
    /// the key of whoever made the first version in effect
    creator: Option<[u8; 32]>,
    /// why the newest version isn't in effect, if it isn't
    denied: Option<String>,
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

/// Why an entry has no effect on a program's state.
enum Failure {
    /// the rule didn't allow its newest version: the same for every program
    Denied(String),
    /// the program skipped it
    Rejected(String),
}

/// What a program says to do with an entry instead of applying it.
#[derive(Debug, Clone, PartialEq)]
enum Stop {
    /// leave it out, and go on: `return_skip`
    Skip(String),
    /// stop right before it until it changes: `return_err`, and crashes
    Halt(String),
}

/// What processing a program did, for the report.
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
    since_snapshot: u64,
    snapshots: Vec<(Vec<u8>, Vec<Row>)>,
    stale_from: Option<Vec<u8>>,
    failures: Vec<(EntryId, String)>,
    /// the entry it halted at, and why
    halted: Option<(EntryId, String)>,
    uncommitted: usize,
}

impl<S: Store + 'static> RunEnvironment<S> {
    /// Opens the ledger whose store is in `db_path`; `modules` has the WASM of the programs its
    /// config names. Versions made here are `author`'s.
    pub fn open(
        db_path: &std::path::Path,
        modules: &Modules,
        author: Author,
    ) -> Result<Self, RunError> {
        let db = S::open(db_path).map_err(RunError::Store)?;
        let chain = stored_chain(&db)?;
        if chain.is_empty() {
            return Err(anyhow::anyhow!("there's no ledger in {}", db_path.display()).into());
        }
        Self::start_with(db, modules, author, chain)
    }

    /// Puts a ledger in a new store in `db_path`: `chain` is its configs (the first one, to
    /// found it, or what a member had, to join it), and `modules` the programs the last one
    /// names.
    pub fn join(
        db_path: &std::path::Path,
        modules: &Modules,
        author: Author,
        chain: Vec<SignedConfig>,
    ) -> Result<Self, RunError> {
        let db = S::open(db_path).map_err(RunError::Store)?;
        if !stored_chain(&db)?.is_empty() {
            return Err(
                anyhow::anyhow!("there's a ledger in {} already", db_path.display()).into(),
            );
        }
        Self::start_with(db, modules, author, chain)
    }

    /// The config in effect of the ledger whose store is in `db_path`, to find the WASM of its
    /// programs before opening it; `None` if there's no ledger there.
    pub fn config_in(db_path: &std::path::Path) -> Result<Option<Config>, RunError> {
        let db = S::open(db_path).map_err(RunError::Store)?;
        Ok(stored_chain(&db)?.pop().map(|s| s.config))
    }

    fn start_with(
        db: S,
        modules: &Modules,
        author: Author,
        chain: Vec<SignedConfig>,
    ) -> Result<Self, RunError> {
        let config = ledger::verify_chain(&chain)?;
        let mut wasm_config = wasmtime::Config::new();
        wasm_config.consume_fuel(true);
        let engine = Engine::new(&wasm_config).map_err(RunError::Wasm)?;
        let programs =
            compile_programs(&engine, config, Vec::new(), modules).map_err(|(_, e)| e)?;
        let linker = build_linker(&engine)?;
        let db = Arc::new(db);

        let mut clock = Hlc::new();
        if let Some(latest) = db.read()?.get(Table::Meta, META_CLOCK)?
            && let Some(latest) = EntryId::from_bytes(&latest)
        {
            clock.observe(latest, now_secs());
        }

        let mut env = RunEnvironment {
            engine,
            programs,
            rule: Rule::compile(&config.rule),
            chain: Vec::new(),
            linker,
            db,
            base: Overlay::default(),
            author,
            clock,
            fuel_per_entry: DEFAULT_FUEL_PER_ENTRY,
            snapshot_interval: DEFAULT_SNAPSHOT_INTERVAL,
            max_snapshots: DEFAULT_MAX_SNAPSHOTS,
            fuel_spent: Arc::default(),
        };
        env.save_chain(&chain)?;
        env.chain = chain;
        // the states built under another config are rebuilt, and those of programs that
        // aren't the ledger's anymore dropped
        let version = env.config().version.to_le_bytes();
        let txn = env.db.write()?;
        env.drop_others(&txn)?;
        for runner in &env.programs {
            let id = &runner.program.id;
            if txn
                .get(Table::Meta, &program_meta(id, META_BUILT))?
                .as_deref()
                != Some(&version)
            {
                env.rebuild(&txn, id)?;
            }
        }
        txn.commit()?;
        env.catch_up()?;
        Ok(env)
    }

    /// Stores the configs not stored yet.
    fn save_chain(&self, chain: &[SignedConfig]) -> Result<(), RunError> {
        let txn = self.db.write()?;
        for signed in &chain[self.chain.len()..] {
            let key = [META_CONFIG, &signed.config.version.to_be_bytes()[..]].concat();
            txn.put(Table::Meta, &key, &rmp_serde::to_vec(signed)?)?;
        }
        txn.commit()?;
        Ok(())
    }

    /// The fuel its programs have burned on entries since it was opened, counting up: shared,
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
        &self.chain.last().expect("a ledger has a config").config
    }

    /// Every config the ledger had, oldest first, which proves the last one is its leader's.
    pub fn chain(&self) -> &[SignedConfig] {
        &self.chain
    }

    /// Whether this device leads the ledger.
    pub fn leads(&self) -> bool {
        self.config().leader == self.author.public()
    }

    /// Changes the ledger's config, as its leader, with `change`; `modules` has the WASM of
    /// the programs it names that aren't here yet. Rebuilds the states under it.
    pub fn reconfigure(
        &mut self,
        change: impl FnOnce(&mut Config),
        modules: &Modules,
    ) -> Result<ApplyReport, RunError> {
        if !self.leads() {
            return Err(RunError::Rejected(
                "only the ledger's leader changes its config".into(),
            ));
        }
        let mut config = self.config().clone();
        change(&mut config);
        if config.leader != self.config().leader {
            return Err(RunError::Rejected(
                "nobody is made the leader: offer it to a member, who takes it over".into(),
            ));
        }
        config.version = self.config().version + 1;
        config.format = ledger::CONFIG_FORMAT;
        config.name = config.name.trim().to_string();
        for program in &mut config.programs {
            program.name = program.name.trim().to_string();
        }
        config.check().map_err(RunError::Rejected)?;
        let mut chain = self.chain.clone();
        chain.push(self.author.sign_config(config));
        Ok(self.follow(chain, modules)?.unwrap_or_default())
    }

    /// Whether the leader offers this device to lead the ledger.
    pub fn offered(&self) -> bool {
        self.config().offered_to == Some(self.author.public())
    }

    /// Takes over the ledger, as the member its leader offers to lead: this device leads it
    /// from then on, and signs its configs.
    pub fn take_over(&mut self) -> Result<ApplyReport, RunError> {
        let config = ledger::take_over(self.config(), &self.author.public()).ok_or_else(|| {
            RunError::Rejected("the leader doesn't offer this device to lead".into())
        })?;
        let mut chain = self.chain.clone();
        chain.push(self.author.sign_config(config));
        Ok(self.follow(chain, &Modules::new())?.unwrap_or_default())
    }

    /// Follows the ledger's newer configs, as a peer handed them: `chain` must go on from the
    /// one here, and `modules` have the WASM of the programs its last config names that aren't
    /// here yet. Rebuilds the states under it. Returns `None` if `chain` isn't newer.
    pub fn follow(
        &mut self,
        chain: Vec<SignedConfig>,
        modules: &Modules,
    ) -> Result<Option<ApplyReport>, RunError> {
        if !ledger::extends(&self.chain, &chain)? {
            return Ok(None);
        }
        let config = &chain.last().unwrap().config;
        let compiled = std::mem::take(&mut self.programs);
        let programs = compile_programs(&self.engine, config, compiled, modules);
        let programs = match programs {
            Ok(programs) => programs,
            Err((compiled, err)) => {
                self.programs = compiled;
                return Err(err);
            }
        };
        self.programs = programs;
        self.rule = Rule::compile(&config.rule);
        self.save_chain(&chain)?;
        self.chain = chain;
        Ok(Some(self.replay()?))
    }

    /// The modules the programs of `config` run that aren't compiled here.
    pub fn missing_modules(&self, config: &Config) -> Vec<ModuleHash> {
        let mut missing: Vec<ModuleHash> = config
            .programs
            .iter()
            .map(|p| p.module)
            .filter(|m| !self.programs.iter().any(|r| r.program.module == *m))
            .collect();
        missing.dedup();
        missing
    }

    fn runner(&self, program: &ProgramId) -> Result<&Runner, RunError> {
        self.programs
            .iter()
            .find(|r| r.program.id == *program)
            .ok_or_else(|| RunError::NoProgram(*program))
    }

    /// Makes a program's state be built again from the whole log, on the next catch-up.
    fn rebuild(&self, txn: &impl WriteTxn, program: &ProgramId) -> Result<(), RunError> {
        for key in snapshot_keys(txn, program)? {
            delete_snapshot(txn, program, &key)?;
        }
        txn.put(Table::Meta, &program_meta(program, META_DIRTY), &[])?;
        txn.put(
            Table::Meta,
            &program_meta(program, META_BUILT),
            &self.config().version.to_le_bytes(),
        )?;
        Ok(())
    }

    /// Drops the states of the programs that aren't the ledger's anymore.
    fn drop_others(&self, txn: &impl WriteTxn) -> Result<(), RunError> {
        for id in stored_programs(txn)? {
            if self.config().program(&id).is_none() {
                txn.delete_prefix(Table::State, &id.0)?;
                txn.delete_prefix(Table::Snapshots, &id.0)?;
                txn.delete_prefix(Table::Meta, &program_meta(&id, &[]))?;
            }
        }
        Ok(())
    }

    /// Which of an entry's versions (oldest first) is in effect: the newest one the ledger's
    /// rule allows, each checked against the one in effect before it.
    fn in_effect<'a>(&self, versions: impl IntoIterator<Item = &'a Entry>) -> InEffect {
        let config = self.config();
        let mut found = InEffect::default();
        for version in versions {
            match self.rule.allows(
                config,
                version,
                found.entry.as_ref(),
                found.creator.as_ref(),
            ) {
                Ok(()) => {
                    if found.creator.is_none() {
                        found.creator = version.signature.map(|s| s.key);
                    }
                    found.entry = Some(version.clone());
                    found.denied = None;
                }
                Err(err) => {
                    found.denied = Some(format!(
                        "version {} by {}: {err}",
                        version.version,
                        version.author.to_hex()
                    ))
                }
            }
        }
        found
    }

    /// The rows of a program's state under the encoded key `prefix`, with keys relative to it:
    /// what a program reading it there gets.
    pub fn state_rows(&self, program: &ProgramId, prefix: &[u8]) -> anyhow::Result<Vec<Row>> {
        self.runner(program)?;
        Ok(stored_state(&self.db().read()?, program, prefix)?
            .into_iter()
            .map(|(k, v)| (k[prefix.len()..].to_vec(), v))
            .collect())
    }

    /// Reads a program's state under a dotted path (like `"items.3"`) as JSON. Missing paths
    /// are `null`.
    pub fn state_json(&self, program: &ProgramId, path: &str) -> anyhow::Result<serde_json::Value> {
        self.runner(program)?;
        let prefix = key::to_bytes(&key::parse(path)?);
        let rows: Vec<Row> = stored_state(&self.db().read()?, program, &prefix)?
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

    /// The programs that rejected the entry the last time they applied it, and why.
    pub fn failures(&self, id: EntryId) -> Result<Vec<(ProgramId, String)>, RunError> {
        self.failures_in(&self.db().read()?, id)
    }

    fn failures_in(
        &self,
        txn: &impl ReadTxn,
        id: EntryId,
    ) -> Result<Vec<(ProgramId, String)>, RunError> {
        let mut failures = Vec::new();
        for runner in &self.programs {
            let program = runner.program.id;
            if let Some(bytes) = txn.get(Table::Meta, &failed_key(&program, id))? {
                failures.push((program, String::from_utf8_lossy(&bytes).into_owned()));
            }
            if let Some((at, why)) = halted_in(txn, &program)?
                && at == id
            {
                failures.push((program, format!("halted here: {why}")));
            }
        }
        Ok(failures)
    }

    /// The entry a program halted at, and why: its state stops right before it, until the
    /// entry changes (or the program does) and the program takes it.
    pub fn halted(&self, program: &ProgramId) -> Result<Option<(EntryId, String)>, RunError> {
        halted_in(&self.db().read()?, program)
    }

    /// The versions of the entries matching `query`, in the order they're applied in.
    fn query(&self, txn: &impl ReadTxn, query: Query) -> Result<Vec<Vec<StoredEntry>>, RunError> {
        Ok(match query {
            Query::ByIds(ids) => ids
                .into_iter()
                .map(|id| versions(txn, id))
                .filter(|versions| !matches!(versions, Ok(v) if v.is_empty()))
                .collect::<Result<_, _>>()?,
            Query::ByTime {
                since,
                until,
                limit,
            } => {
                let lower = order_key(EntryId::first_of(since.unwrap_or(0)));
                let upper = until.map_or(IDS_END.to_vec(), |u| order_key(EntryId::first_of(u)));
                let mut found = groups(txn, &lower, &upper, usize::MAX)?;
                if let Some(limit) = limit {
                    if since.is_some() {
                        found.truncate(limit);
                    } else {
                        found.drain(..found.len().saturating_sub(limit));
                    }
                }
                found
            }
        })
    }

    /// Entries matching `query`, in the order they're applied in, as the raw log shows them:
    /// their newest versions, deleted ones included.
    pub fn raw_entries(&self, query: Query) -> Result<Vec<RawEntry>, RunError> {
        let txn = self.db().read()?;
        self.query(&txn, query)?
            .into_iter()
            .map(|mut versions| {
                let count = versions.len();
                let current = versions.pop().expect("entries have versions");
                let failures = self.failures_in(&txn, current.entry.id)?;
                Ok(RawEntry {
                    current,
                    versions: count,
                    failures,
                })
            })
            .collect()
    }

    /// Live entries matching `query` (their versions in effect), in the order they're applied
    /// in. Deleted entries, and those no version of which is in effect, are left out.
    pub fn entries(&self, query: Query) -> Result<Vec<Entry>, RunError> {
        // they don't count towards the limit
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
        let txn = self.db().read()?;
        let mut entries: Vec<Entry> = self
            .query(&txn, query)?
            .iter()
            .filter_map(|versions| self.in_effect(versions.iter().map(|s| &s.entry)).entry)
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

    /// Creates an entry here, through one of the ledger's programs, runs it and stores it.
    /// Nothing is stored if that program rejects it; the others may, and it has no effect on
    /// their states then. `when` (seconds) is when the event happened, exactly, and defaults to
    /// now.
    pub fn add(
        &mut self,
        through: &ProgramId,
        kind: String,
        values: Vec<(String, rmpv::Value)>,
        when: Option<u64>,
    ) -> Result<Entry, RunError> {
        Ok(self.add_with_report(through, kind, values, when, None)?.0)
    }

    /// Like [`Self::add`], for an event that happened sometime from `when` until `until`, if
    /// that's given (see [`Entry::until`]). It also reports the entries that were replayed
    /// after the new one because it happened before the newest entry. Some may have been
    /// rejected by the program in their new context (e.g. they referred to something the new
    /// entry changed).
    pub fn add_with_report(
        &mut self,
        through: &ProgramId,
        kind: String,
        values: Vec<(String, rmpv::Value)>,
        when: Option<u64>,
        until: Option<u64>,
    ) -> Result<(Entry, ApplyReport), RunError> {
        let entry = self.added(kind, values, when, until)?;
        let report = self.process(std::slice::from_ref(&entry), Some(through))?;
        Ok((entry, report))
    }

    /// What adding an entry would do to the others (see [`Impact`]), without adding it. Fails
    /// as [`Self::add_with_report`] would.
    pub fn check_add(
        &mut self,
        through: &ProgramId,
        kind: String,
        values: Vec<(String, rmpv::Value)>,
        when: Option<u64>,
        until: Option<u64>,
    ) -> Result<Impact, RunError> {
        let entry = self.added(kind, values, when, until)?;
        Ok(self.run_new(&[entry], Some(through), false)?.1)
    }

    /// The first version of a new entry.
    fn added(
        &mut self,
        kind: String,
        values: Vec<(String, rmpv::Value)>,
        when: Option<u64>,
        until: Option<u64>,
    ) -> Result<Entry, RunError> {
        let id = self.new_id(when)?;
        check_time(id, until)?;
        // made as its event happens, it's published then
        let version = match when {
            None => id,
            Some(_) => self.clock.next(now_secs()),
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
    fn new_id(&mut self, when: Option<u64>) -> Result<EntryId, RunError> {
        let db = self.db.clone();
        let txn = db.read()?;
        loop {
            let now = now_secs();
            let id = match when {
                Some(when) => self.clock.at(when, now),
                None => self.clock.next(now),
            };
            if txn.scan(Table::Entries, &id.to_bytes())?.is_empty() {
                return Ok(id);
            }
        }
    }

    /// Adds a version of an entry with new contents: same id (so the same time it started),
    /// next version. It happened by `until`, or exactly then without it (see
    /// [`Entry::until`]). Rejected as a whole if the program it's made through rejects it.
    /// Editing a deleted entry brings it back.
    pub fn edit(
        &mut self,
        through: &ProgramId,
        id: EntryId,
        until: Option<u64>,
        kind: String,
        values: Vec<(String, rmpv::Value)>,
    ) -> Result<(Entry, ApplyReport), RunError> {
        let edit = self.edited(id, until, kind, values)?;
        let report = self.process(std::slice::from_ref(&edit), Some(through))?;
        Ok((edit, report))
    }

    /// What editing an entry would do to the others (see [`Impact`]), without editing it.
    /// Fails as [`Self::edit`] would.
    pub fn check_edit(
        &mut self,
        through: &ProgramId,
        id: EntryId,
        until: Option<u64>,
        kind: String,
        values: Vec<(String, rmpv::Value)>,
    ) -> Result<Impact, RunError> {
        let edit = self.edited(id, until, kind, values)?;
        Ok(self.run_new(&[edit], Some(through), false)?.1)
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
        self.process(&[void], None)
    }

    /// What deleting an entry would do to the others (see [`Impact`]), without deleting it.
    /// Fails as [`Self::delete`] would.
    pub fn check_delete(&mut self, id: EntryId) -> Result<Impact, RunError> {
        let void = self.deleted(id)?;
        Ok(self.run_new(&[void], None, false)?.1)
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

    /// Makes an older version (by its [`Entry::version_key`]) the entry again, by adding a
    /// new version with its contents, through one of the programs (see [`Self::edit`]).
    pub fn revert(
        &mut self,
        through: &ProgramId,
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
        let report = self.process(std::slice::from_ref(&revert), Some(through))?;
        Ok((revert, report))
    }

    /// Stores versions received from `from` without running them; call [`Self::catch_up`]
    /// to apply them. Returns the keys of those that were new. Versions their authors didn't
    /// sign as they are (see [`author::verify`]) are left out.
    pub fn store_log(
        &mut self,
        entries: Vec<Entry>,
        from: PeerPrefix,
    ) -> Result<Vec<Key>, RunError> {
        let db = self.db.clone();
        let txn = db.write()?;
        // each program's tip, and where its state stops reflecting the log
        let mut marks = Vec::new();
        for runner in &self.programs {
            let id = runner.program.id;
            let tip = txn.get(Table::Meta, &program_meta(&id, META_TIP))?;
            let dirty = txn.get(Table::Meta, &program_meta(&id, META_DIRTY))?;
            marks.push((id, tip, dirty));
        }
        let mut accepted = Vec::new();
        let now = now_secs();
        let ledger = self.ledger_id();
        for entry in entries {
            let key = Key::of(&entry);
            if txn.get(Table::Log, &key.0)?.is_some() {
                continue;
            }
            if let Err(err) = author::verify(&entry, &ledger) {
                warn!("left out a version from {}: {err}", from.to_hex());
                continue;
            }
            self.clock.observe(entry.version, now);
            let stored = StoredEntry {
                entry,
                from,
                stored_at: now,
            };
            let order = Self::insert(&txn, &stored)?;
            for (_, tip, dirty) in &mut marks {
                if tip.as_ref().is_some_and(|tip| order <= *tip) {
                    lower_dirty(dirty, order.clone());
                }
            }
            accepted.push(key);
        }
        for (id, _, dirty) in marks {
            if let Some(dirty) = dirty {
                txn.put(Table::Meta, &program_meta(&id, META_DIRTY), &dirty)?;
            }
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

    /// Applies stored entries the states don't reflect yet.
    pub fn catch_up(&mut self) -> Result<ApplyReport, RunError> {
        self.process(&[], None)
    }

    /// Discards the states and all snapshots and rebuilds them from the whole log, e.g. after
    /// the config changed.
    pub fn replay(&mut self) -> Result<ApplyReport, RunError> {
        let txn = self.db().write()?;
        self.drop_others(&txn)?;
        for runner in &self.programs {
            self.rebuild(&txn, &runner.program.id)?;
        }
        txn.commit()?;
        self.catch_up()
    }

    /// Figures out where processing a program has to start: right after its tip, or, if
    /// entries arrived (or `new` ones go) before it, from its latest snapshot before them.
    fn start(&self, program: &ProgramId, new: &[Entry]) -> Result<Start, RunError> {
        let txn = self.db().read()?;
        let tip = txn.get(Table::Meta, &program_meta(program, META_TIP))?;
        let mut from = txn.get(Table::Meta, &program_meta(program, META_DIRTY))?;
        for entry in new {
            let key = order_key(entry.id);
            if tip.as_ref().is_some_and(|tip| key <= *tip) {
                lower_dirty(&mut from, key);
            }
        }

        let Some(from) = from else {
            let since_snapshot = txn
                .get(Table::Meta, &program_meta(program, META_SINCE_SNAPSHOT))?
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
        let snapshot = snapshot_keys(&txn, program)?
            .into_iter()
            .filter(|k| *k < from)
            .max();
        if let Some(snapshot) = &snapshot {
            let prefix = snapshot_prefix(program, snapshot);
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
        Ok(groups(&txn, &lower, &IDS_END, limit)?
            .into_iter()
            .map(|versions| {
                let key = order_key(versions[0].entry.id);
                (key, self.in_effect(versions.iter().map(|s| &s.entry)))
            })
            .collect())
    }

    /// Runs every entry each program's state doesn't reflect through it, in order, and commits
    /// the result. `new` versions (made here) aren't stored yet: if the program they're made
    /// `through` rejects any of them, nothing is committed; otherwise they're stored with the
    /// rest. Stored entries a program rejects are no-ops for it, as they are on every peer.
    fn process(
        &mut self,
        new: &[Entry],
        through: Option<&ProgramId>,
    ) -> Result<ApplyReport, RunError> {
        Ok(self.run_new(new, through, true)?.0)
    }

    /// [`Self::process`], which commits nothing unless `commit`, also telling the [`Impact`]
    /// of the `new` versions.
    fn run_new(
        &mut self,
        new: &[Entry],
        through: Option<&ProgramId>,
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
        if let Some(through) = through {
            self.runner(through)?;
        }
        // the program new entries are made through goes first: if it rejects them, the others
        // don't have to run
        let mut order: Vec<usize> = (0..self.programs.len()).collect();
        order.sort_by_key(|&i| Some(&self.programs[i].program.id) != through);
        let named = self.programs.len() > 1;

        let mut report = ApplyReport::default();
        let mut impact = Impact::default();
        // what's committed with the new entries, all at once
        let mut done = Vec::new();
        for (n, i) in order.into_iter().enumerate() {
            let program = self.programs[i].program.clone();
            let start = self.start(&program.id, new)?;
            self.base = start.base;
            let mut progress = Progress {
                last: start.after,
                since_snapshot: start.since_snapshot,
                stale_from: start.stale_from,
                ..Progress::default()
            };
            let mut part = PartReport::default();
            let through_it = through == Some(&program.id);
            let result = self.run_entries(i, new, through_it, &mut progress, &mut part);
            let result = result.and_then(|()| match new {
                [] => self.commit(&program.id, &mut progress),
                _ => {
                    done.push((program.id, progress, std::mem::take(&mut self.base)));
                    Ok(())
                }
            });
            self.base = Overlay::default();
            result?;

            // what changed from what's stored, as the program applied it last
            {
                let txn = self.db().read()?;
                for (id, why) in &part.failed {
                    if let Failure::Rejected(why) = why
                        && txn
                            .get(Table::Meta, &failed_key(&program.id, *id))?
                            .is_none()
                    {
                        impact.rejected.push((program.id, *id, why.clone()));
                    }
                }
                if let Some((id, why)) = &part.halted
                    && halted_in(&txn, &program.id)?.is_none_or(|(at, _)| at != *id)
                {
                    impact.halted.push((program.id, *id, why.clone()));
                }
            }

            // every program sees the same versions in effect: their denials are told once
            if n == 0 {
                report.applied = part.applied;
            }
            if let Some((id, why)) = part.halted {
                report.halted.push((program.id, id, why));
            }
            for (id, why) in part.failed {
                if let Failure::Rejected(_) = why {
                    report.rejected.push((program.id, id));
                }
                match why {
                    Failure::Denied(why) if n == 0 => report.failed.push((id, why)),
                    Failure::Denied(_) => {}
                    Failure::Rejected(why) if named => {
                        report.failed.push((id, format!("{}: {why}", program.name)))
                    }
                    Failure::Rejected(why) => report.failed.push((id, why)),
                }
            }
        }
        if !new.is_empty() && commit {
            let txn = self.db().write()?;
            for (program, mut progress, base) in done {
                Self::write_progress(&txn, &program, &mut progress, base, self.max_snapshots)?;
            }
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

    /// Runs the entries after `progress` through the program `program` (an index), and the
    /// `new` ones among them, until it halts at one. They fail as a whole if they're made
    /// `through` it and it doesn't take one of them, or halts before it.
    fn run_entries(
        &mut self,
        program: usize,
        new: &[Entry],
        through: bool,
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
        let id = self.programs[program].program.id;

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
                let entry_id = EntryId::from_bytes(&key).expect("order keys are ids");
                if let Some(denied) = found.denied {
                    report
                        .failed
                        .push((entry_id, Failure::Denied(denied.clone())));
                    progress.failures.push((entry_id, denied));
                }
                if let Some(entry) = found.entry.filter(|e| !e.void) {
                    match self.execute(program, &entry)? {
                        None => {}
                        Some(Stop::Skip(why) | Stop::Halt(why))
                            if through && new_ids.contains(&entry.id) =>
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
                            if through && new_ids.iter().any(|id| *id > entry.id) {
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
                progress.since_snapshot += 1;
                progress.uncommitted += 1;

                if progress.since_snapshot >= self.snapshot_interval {
                    let rows = self.current_state(&id)?;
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
                self.commit(&id, progress)?;
            }
        }
    }

    /// A program's full state as it sees it right now (stored state plus pending writes).
    fn current_state(&self, program: &ProgramId) -> Result<Vec<Row>, RunError> {
        Ok(self
            .base
            .scan(&[], || stored_state(&self.db.read()?, program, &[]))?)
    }

    /// Commits what processing a program did so far.
    fn commit(&mut self, program: &ProgramId, progress: &mut Progress) -> Result<(), RunError> {
        let base = std::mem::take(&mut self.base);
        let txn = self.db().write()?;
        Self::write_progress(&txn, program, progress, base, self.max_snapshots)?;
        txn.commit()?;
        Ok(())
    }

    fn write_progress(
        txn: &impl WriteTxn,
        program: &ProgramId,
        progress: &mut Progress,
        base: Overlay,
        max_snapshots: usize,
    ) -> Result<(), RunError> {
        if let Some(from) = progress.stale_from.take() {
            for key in snapshot_keys(txn, program)?
                .into_iter()
                .filter(|k| *k >= from)
            {
                delete_snapshot(txn, program, &key)?;
            }
            // what's applied again may be accepted this time
            let failed = program_meta(program, META_FAILED);
            for (key, _) in txn.scan(Table::Meta, &failed)? {
                if key[failed.len()..] >= from[..] {
                    txn.delete(Table::Meta, &key)?;
                }
            }
        }
        for (id, err) in progress.failures.drain(..) {
            txn.put(Table::Meta, &failed_key(program, id), err.as_bytes())?;
        }
        let halted = program_meta(program, META_HALTED);
        match progress.halted.take() {
            Some((id, why)) => txn.put(
                Table::Meta,
                &halted,
                &[&id.to_bytes()[..], why.as_bytes()].concat(),
            )?,
            None => txn.delete(Table::Meta, &halted)?,
        }
        base.apply(txn, program)?;
        for (order, rows) in progress.snapshots.drain(..) {
            let index = [&program_meta(program, META_SNAPSHOT)[..], &order].concat();
            txn.put(Table::Meta, &index, &[])?;
            let prefix = snapshot_prefix(program, &order);
            for (key, value) in rows {
                txn.put(Table::Snapshots, &[&prefix[..], &key].concat(), &value)?;
            }
        }
        let snapshots = snapshot_keys(txn, program)?;
        for key in &snapshots[..snapshots.len().saturating_sub(max_snapshots)] {
            delete_snapshot(txn, program, key)?;
        }

        match &progress.last {
            Some(last) => txn.put(Table::Meta, &program_meta(program, META_TIP), last)?,
            None => txn.delete(Table::Meta, &program_meta(program, META_TIP))?,
        }
        txn.put(
            Table::Meta,
            &program_meta(program, META_SINCE_SNAPSHOT),
            &progress.since_snapshot.to_le_bytes(),
        )?;
        txn.delete(Table::Meta, &program_meta(program, META_DIRTY))?;
        progress.uncommitted = 0;
        Ok(())
    }

    /// Runs a program (an index) on one entry and, if it takes it, merges its state writes
    /// into `base`. The error is a host failure that must abort processing; a [`Stop`] is what
    /// the program said instead (a crash halts it), which every peer will agree on.
    fn execute(&mut self, program: usize, entry: &Entry) -> Result<Option<Stop>, RunError> {
        let runner = &self.programs[program];
        let mut wasm = wasmtime::Store::new(
            &self.engine,
            WasmData {
                stop: None,
                host_error: None,
                db: self.db.clone(),
                program: runner.program.id,
                base: std::mem::take(&mut self.base),
                pending: Overlay::default(),
                limits: StoreLimitsBuilder::new()
                    .memory_size(DEFAULT_MAX_MEMORY)
                    .build(),
            },
        );
        wasm.limiter(|data| &mut data.limits);
        let result = self.execute_in(&mut wasm, &self.programs[program].module, entry);
        // what it burned, whatever came of it: replays and checks burn it too
        let spent = self.fuel_per_entry - wasm.get_fuel().unwrap_or(0);
        self.fuel_spent.fetch_add(spent, Ordering::Relaxed);

        let mut data = wasm.into_data();
        self.base = data.base;
        if let Some(err) = data.host_error.take() {
            return Err(RunError::Store(anyhow::anyhow!(err)));
        }
        Ok(match (result, data.stop) {
            (Ok(()), None) => {
                self.base.merge(data.pending);
                None
            }
            (Ok(()), Some(stop)) => Some(stop),
            (Err(err), _) => Some(Stop::Halt(format!("it crashed: {err:#}"))),
        })
    }

    fn execute_in(
        &self,
        wasm: &mut wasmtime::Store<WasmData<S>>,
        module: &Module,
        entry: &Entry,
    ) -> anyhow::Result<()> {
        wasm.set_fuel(self.fuel_per_entry)?;
        let instance = self.linker.instantiate(&mut *wasm, module)?;
        instance
            .get_typed_func::<(), ()>(&mut *wasm, "init")?
            .call(&mut *wasm, ())?;

        // write entry
        let alloc_fn = instance.get_typed_func::<i32, i32>(&mut *wasm, "malloc")?;
        let mem = instance
            .get_memory(&mut *wasm, "memory")
            .ok_or_else(|| anyhow::anyhow!("wasm doesn't export 'memory'"))?;
        let entry_bytes = entry.program_bytes();
        let write_ptr = alloc_fn.call(&mut *wasm, entry_bytes.len() as i32)? as u32 as usize;
        mem.write(&mut *wasm, write_ptr, &entry_bytes)?;

        instance
            .get_typed_func::<(i32, i32), ()>(&mut *wasm, "process")?
            .call(&mut *wasm, (write_ptr as i32, entry_bytes.len() as i32))
    }
}

impl<S: Store + 'static> KeySource for RunEnvironment<S> {
    fn keys(&self, lower: &Key, upper: &Key) -> anyhow::Result<Vec<Key>> {
        let rows = self
            .db()
            .read()?
            .range(Table::Log, &lower.0, &upper.0, usize::MAX)?;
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

    #[error("rejected: {0}")]
    Rejected(String),

    #[error("the program is halted at entry {entry}, before it: {why}")]
    Halted { entry: EntryId, why: String },

    #[error("{0}")]
    Config(#[from] InvalidConfig),

    #[error("entry {0} not found")]
    NotFound(EntryId),

    #[error("it can't have happened by {until}, which is before it started, {when}")]
    EndsBeforeItStarts { when: u64, until: u64 },

    #[error("the ledger has no program {0}")]
    NoProgram(ProgramId),

    #[error("failed to encode to messagepack: {0}")]
    MessagePackEncode(#[from] rmp_serde::encode::Error),

    #[error("failed to decode from messagepack: {0}")]
    MessagePackDecode(#[from] rmp_serde::decode::Error),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        MemStore,
        testing::{COUNTER_WAT, PROGRAM},
    };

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
    fn ledger() -> Vec<SignedConfig> {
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
        env.snapshot_interval = 3;
        env.max_snapshots = 3;
        env
    }

    /// the peer entries made elsewhere arrive from
    const REMOTE: PeerPrefix = PeerPrefix([2; 8]);

    /// who makes the entries made elsewhere
    fn remote_author() -> Author {
        Author::from_secret([2; 32])
    }

    fn signed(mut entry: Entry, by: &Author) -> Entry {
        by.sign(&mut entry, &ledger()[0].config.ledger);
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

    /// the counter program counts entries and records the encoded size of the last one
    fn size_of(entry: &Entry) -> u64 {
        entry.program_bytes().len() as u64
    }

    fn state<S: Store>(env: &RunEnvironment<S>) -> serde_json::Value {
        env.state_json(&PROGRAM, "").unwrap()
    }

    #[test]
    fn meters_the_fuel_burned_and_the_bytes_kept() {
        let mut env = env(1);
        let meter = env.fuel_meter();
        let before = table_sizes(env.db()).unwrap();
        assert_eq!(meter.load(Ordering::Relaxed), 0);

        env.store_log(vec![remote(100, "a")], REMOTE).unwrap();
        env.catch_up().unwrap();
        let once = meter.load(Ordering::Relaxed);
        assert!(once > 0);
        // a backdated entry replays the one after it, which burns fuel again
        env.store_log(vec![remote(50, "b")], REMOTE).unwrap();
        env.catch_up().unwrap();
        assert!(meter.load(Ordering::Relaxed) >= 3 * once);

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
            },
            "Other",
            vec![Program::new("Counter", COUNTER_WAT.as_bytes())],
        );
        let chain = vec![founder.sign_config(first)];
        let founded = RunEnvironment::<MemStore>::join(
            std::path::Path::new(""),
            &modules(&[COUNTER_WAT]),
            founder,
            chain,
        )
        .unwrap();
        assert_ne!(founded.ledger_id(), id);
        assert!(founded.leads());
        for kind in ["a", "b", "c"] {
            leader.add(&PROGRAM, kind.into(), vec![], None).unwrap();
        }
        assert_eq!(leader.state_json(&PROGRAM, "c").unwrap(), 3);

        // rejects every entry
        let strict = COUNTER_WAT.replace("(i32.const 100)", "(i32.const 1)");
        let new_module = |c: &mut Config| c.programs[0].module = ModuleHash::of(strict.as_bytes());
        assert!(leader.reconfigure(new_module, &Modules::new()).is_err());
        assert_eq!(leader.config().version, 1);
        let report = leader
            .reconfigure(new_module, &modules(&[&strict]))
            .unwrap();
        assert_eq!(
            leader.config().programs[0].module,
            ModuleHash::of(strict.as_bytes())
        );
        assert_eq!(report.failed.len(), 3);
        assert_eq!(
            leader.state_json(&PROGRAM, "c").unwrap(),
            serde_json::Value::Null
        );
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
                .follow(leader.chain().to_vec(), &Modules::new())
                .is_err()
        );
        let report = follower
            .follow(leader.chain().to_vec(), &modules(&[&strict]))
            .unwrap();
        assert!(report.is_some());
        assert!(follower.missing_modules(leader.config()).is_empty());
        // and nothing happens the second time
        assert!(
            follower
                .follow(leader.chain().to_vec(), &Modules::new())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn programs_share_the_entries_and_build_their_own_states() {
        let mut leader = env(1);
        let a = leader.add(&PROGRAM, "a".into(), vec![], None).unwrap();

        // a program that rejects every entry builds its state from the log once it's added
        let strict = COUNTER_WAT.replace("(i32.const 100)", "(i32.const 1)");
        let second = Program::new("Strict", strict.as_bytes());
        let add = |c: &mut Config| c.programs.push(second.clone());
        let report = leader.reconfigure(add, &modules(&[&strict])).unwrap();
        assert_eq!(report.failed, vec![(a.id, "Strict: too long".to_string())]);
        assert_eq!(leader.state_json(&PROGRAM, "c").unwrap(), 1);
        assert_eq!(
            leader.state_json(&second.id, "c").unwrap(),
            serde_json::Value::Null
        );

        // an entry made through the first one is stored, which the second one rejects
        let b = leader.add(&PROGRAM, "b".into(), vec![], None).unwrap();
        assert_eq!(leader.state_json(&PROGRAM, "c").unwrap(), 2);
        assert_eq!(
            leader.failures(b.id).unwrap(),
            vec![(second.id, "too long".to_string())]
        );
        // through the second one, it isn't
        assert!(matches!(
            leader.add(&second.id, "c".into(), vec![], None),
            Err(RunError::Rejected(_))
        ));
        assert!(matches!(
            leader.add(&ProgramId([9; 16]), "c".into(), vec![], None),
            Err(RunError::NoProgram(_))
        ));
        assert_eq!(leader.entries(Query::ALL).unwrap().len(), 2);

        // a member gets both programs, and the entries, and builds the same states
        let mut member = env(2);
        member
            .follow(leader.chain().to_vec(), &modules(&[&strict]))
            .unwrap();
        member
            .store_log(leader.entries(Query::ALL).unwrap(), REMOTE)
            .unwrap();
        member.catch_up().unwrap();
        for program in [PROGRAM, second.id] {
            assert_eq!(
                member.state_json(&program, "").unwrap(),
                leader.state_json(&program, "").unwrap()
            );
        }

        // a program that's taken out takes its state with it
        let only_first = |c: &mut Config| c.programs.retain(|p| p.id == PROGRAM);
        leader.reconfigure(only_first, &Modules::new()).unwrap();
        assert!(leader.state_json(&second.id, "").is_err());
        assert_eq!(
            stored_programs(&leader.db().read().unwrap()).unwrap(),
            BTreeSet::from([PROGRAM])
        );
        assert_eq!(leader.state_json(&PROGRAM, "c").unwrap(), 2);
    }

    #[test]
    fn the_rule_decides_which_version_is_in_effect() {
        let mut leader = env(1);
        let mut member = env(2);
        let entry = leader.add(&PROGRAM, "k".into(), vec![], None).unwrap();
        member.store_log(vec![entry.clone()], REMOTE).unwrap();
        member.catch_up().unwrap();

        // only the creator edits or deletes; the leader changes anything
        leader
            .reconfigure(
                |c| c.rule = "previous == null || creator == author.key || author.leader".into(),
                &Modules::new(),
            )
            .unwrap();
        member
            .follow(leader.chain().to_vec(), &Modules::new())
            .unwrap();
        assert!(matches!(
            member.delete(entry.id),
            Err(RunError::Rejected(_))
        ));

        // a peer that ignores the rule deletes it anyway: everyone skips that version
        let void = remote_void(&entry);
        for env in [&mut leader, &mut member] {
            env.store_log(vec![void.clone()], REMOTE).unwrap();
            let report = env.catch_up().unwrap();
            assert_eq!(report.failed.len(), 1);
            assert_eq!(env.state_json(&PROGRAM, "c").unwrap(), 1);
            assert_eq!(env.get_entry(entry.id).unwrap(), Some(entry.clone()));
            let raw = &env.raw_entries(Query::ALL).unwrap()[0];
            assert!(raw.current.entry.void && raw.failures.len() == 1);
        }
        // the member's own entries are its to change
        let own = member.add(&PROGRAM, "k".into(), vec![], None).unwrap();
        member
            .edit(&PROGRAM, own.id, None, "kk".into(), vec![])
            .unwrap();
        assert_eq!(member.state_json(&PROGRAM, "c").unwrap(), 2);

        // rules apply to what's in the log already when they change
        leader
            .reconfigure(|c| c.rule = "author.leader".into(), &Modules::new())
            .unwrap();
        member
            .follow(leader.chain().to_vec(), &Modules::new())
            .unwrap();
        assert_eq!(member.state_json(&PROGRAM, "c").unwrap(), 1);
        assert!(matches!(
            member.add(&PROGRAM, "k".into(), vec![], None),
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
        in_order.store_log(entries.clone(), REMOTE).unwrap();
        assert_eq!(in_order.catch_up().unwrap().applied, 20);
        assert_eq!(state(&in_order), expected);

        // one at a time, newest first, catching up after each: every arrival rolls back
        let mut reversed = env(9);
        for e in entries.iter().rev() {
            reversed.store_log(vec![e.clone()], REMOTE).unwrap();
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
            shuffled.store_log(chunk.to_vec(), REMOTE).unwrap();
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
            env.snapshot_interval = 2;
            env
        };
        let entries: Vec<Entry> = (0..9)
            .map(|i| remote(10 + i, &"k".repeat(1 + i as usize)))
            .collect();
        {
            let mut env = open();
            env.store_log(entries[4..].to_vec(), REMOTE).unwrap();
            env.catch_up().unwrap();
        }
        let mut env = open();
        env.store_log(entries[..4].to_vec(), REMOTE).unwrap();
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
        let (_, report) = env
            .add_with_report(&PROGRAM, "k".into(), vec![], None, None)
            .unwrap();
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
        let a = env.add(&PROGRAM, "a".into(), vec![], None).unwrap();
        let b = env.add(&PROGRAM, "b".into(), vec![], None).unwrap();
        assert!(b.id > a.id);
        assert_eq!(a.author, Author::from_secret([1; 32]).prefix());
        // an entry from a peer whose clock is ahead pushes ours
        let ahead = remote(now_secs() + 30, "c");
        env.store_log(vec![ahead.clone()], REMOTE).unwrap();
        let d = env.add(&PROGRAM, "d".into(), vec![], None).unwrap();
        assert!(d.id > ahead.id);
        // backdated entries keep their time, and are published now
        let old = env.add(&PROGRAM, "e".into(), vec![], Some(1000)).unwrap();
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
        env.store_log(vec![future.clone()], REMOTE).unwrap();
        env.catch_up().unwrap();
        let (edit, _) = env.edit(&PROGRAM, d.id, None, "g".into(), vec![]).unwrap();
        assert!(edit.version > future.version);
        assert_eq!(env.get_entry(d.id).unwrap(), Some(edit));
        // which didn't move the clock
        assert!(env.add(&PROGRAM, "h".into(), vec![], None).unwrap().when() < now_secs() + 100);
    }

    #[test]
    fn rejected_local_entries_are_not_stored() {
        let mut env = env(1);
        env.add(&PROGRAM, "short".into(), vec![], Some(10)).unwrap();
        let err = env
            .add(&PROGRAM, "x".repeat(80), vec![], Some(20))
            .unwrap_err();
        assert!(matches!(err, RunError::Rejected(_)), "{err}");
        // also when it would have to be inserted before the tip
        assert!(env.add(&PROGRAM, "x".repeat(80), vec![], Some(5)).is_err());
        assert_eq!(env.entries(Query::ALL).unwrap().len(), 1);
        assert_eq!(state(&env)["c"], 1);
    }

    #[test]
    fn rejected_remote_entries_are_no_ops_until_fixed() {
        let mut env = env(1);
        let bad = remote(5, &"x".repeat(80));
        env.store_log(vec![remote(1, "a"), bad.clone(), remote(9, "b")], REMOTE)
            .unwrap();
        let report = env.catch_up().unwrap();
        assert_eq!(report.applied, 3);
        assert_eq!(report.failed, vec![(bad.id, "too long".to_string())]);
        assert_eq!(state(&env)["c"], 2);
        assert_eq!(
            env.failures(bad.id).unwrap(),
            vec![(PROGRAM, "too long".to_string())]
        );

        // fixing it by editing it
        env.edit(&PROGRAM, bad.id, None, "fine".into(), vec![])
            .unwrap();
        assert_eq!(state(&env)["c"], 3);
        assert!(env.failures(bad.id).unwrap().is_empty());
    }

    #[test]
    fn backdated_entries_report_what_they_break() {
        let mut env = env(1);
        env.add(&PROGRAM, "a".into(), vec![], Some(100)).unwrap();
        let (_, report) = env
            .add_with_report(&PROGRAM, "b".into(), vec![], Some(50), None)
            .unwrap();
        assert_eq!(report.applied, 2);
        assert!(report.failed.is_empty());
    }

    #[test]
    fn times_can_be_approximate() {
        let mut env = env(1);
        // sometime between 100 and 160
        let (a, _) = env
            .add_with_report(&PROGRAM, "a".into(), vec![], Some(100), Some(160))
            .unwrap();
        assert_eq!((a.when(), a.until), (100, Some(160)));
        assert_eq!(env.get_entry(a.id).unwrap(), Some(a.clone()));
        assert!(matches!(
            env.add_with_report(&PROGRAM, "b".into(), vec![], Some(100), Some(100)),
            Err(RunError::EndsBeforeItStarts {
                when: 100,
                until: 100
            })
        ));

        // edits change it, or make it exact; reverts bring it back
        let (exact, _) = env.edit(&PROGRAM, a.id, None, "a".into(), vec![]).unwrap();
        assert_eq!(exact.until, None);
        assert!(
            env.edit(&PROGRAM, a.id, Some(50), "a".into(), vec![])
                .is_err()
        );
        let (back, _) = env.revert(&PROGRAM, a.id, &a.version_key()).unwrap();
        assert_eq!(back.until, Some(160));
    }

    #[test]
    fn programs_halt_at_what_they_cant_apply_and_skip_what_they_skip() {
        let mut env = env(1);
        env.add(&PROGRAM, "a".into(), vec![], Some(100)).unwrap();
        // from a peer: one it skips, one it halts at, and one after it
        let skipped = remote(200, &"s".repeat(80));
        let halting = remote(300, &"h".repeat(200));
        let after = remote(400, "b");
        env.store_log(vec![skipped.clone(), halting.clone(), after], REMOTE)
            .unwrap();
        let report = env.catch_up().unwrap();
        assert_eq!(
            report.halted,
            vec![(PROGRAM, halting.id, "way too long".to_string())]
        );
        assert_eq!(report.failed, vec![(skipped.id, "too long".to_string())]);
        // its state stops right before it
        assert_eq!(state(&env)["c"], 1);
        assert_eq!(
            env.halted(&PROGRAM).unwrap(),
            Some((halting.id, "way too long".to_string()))
        );
        assert_eq!(
            env.failures(halting.id).unwrap(),
            vec![(PROGRAM, "halted here: way too long".to_string())]
        );
        // nothing new goes through it after where it halted
        assert!(matches!(
            env.add(&PROGRAM, "c".into(), vec![], None),
            Err(RunError::Halted { entry, .. }) if entry == halting.id
        ));
        // before it, it does
        env.add(&PROGRAM, "c".into(), vec![], Some(250)).unwrap();
        assert_eq!(state(&env)["c"], 2);

        // once the entry changes, it goes on
        env.delete(halting.id).unwrap();
        assert_eq!(env.halted(&PROGRAM).unwrap(), None);
        assert_eq!(state(&env)["c"], 3);
        env.add(&PROGRAM, "c".into(), vec![], None).unwrap();
        assert_eq!(state(&env)["c"], 4);
    }

    #[test]
    fn edits_deletes_and_reverts_are_versions() {
        let mut env = env(1);
        let a = env.add(&PROGRAM, "a".into(), vec![], Some(100)).unwrap();
        let b = env.add(&PROGRAM, "bb".into(), vec![], Some(200)).unwrap();
        assert_eq!(state(&env)["last"], size_of(&b));

        // an edit keeps the id, and so the time and place in the order
        let (a2, _) = env
            .edit(&PROGRAM, a.id, None, "aaaa".into(), vec![])
            .unwrap();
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

        let (b2, _) = env.edit(&PROGRAM, b.id, None, "b2".into(), vec![]).unwrap();
        assert_eq!(state(&env)["last"], size_of(&b2));

        // a rejected edit leaves the entry as it was
        assert!(
            env.edit(&PROGRAM, b.id, None, "x".repeat(80), vec![])
                .is_err()
        );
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
        let (b3, _) = env.revert(&PROGRAM, b.id, &b.version_key()).unwrap();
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
        env.store_log(vec![remote_void(&b), a.clone()], REMOTE)
            .unwrap();
        env.catch_up().unwrap();
        env.store_log(vec![b.clone()], PeerPrefix([3; 8])).unwrap();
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
        env.store_log(vec![edit(7, "from-7", 5)], REMOTE).unwrap();
        env.catch_up().unwrap();
        env.store_log(vec![edit(4, "from-4", 9)], REMOTE).unwrap();
        env.catch_up().unwrap();
        assert_eq!(env.get_entry(a.id).unwrap().unwrap().kind, "from-4");
        // and one published before the newest one is history right away
        env.store_log(vec![edit(8, "from-8", 7)], REMOTE).unwrap();
        env.catch_up().unwrap();
        assert_eq!(env.get_entry(a.id).unwrap().unwrap().kind, "from-4");
        assert_eq!(env.history(a.id).unwrap().len(), 4);
        // and a version that's already there is no news
        assert!(env.store_log(vec![a], REMOTE).unwrap().is_empty());
    }

    #[test]
    fn snapshots_are_bounded_and_invalidated() {
        let mut env = env(1);
        for i in 0..30 {
            env.store_log(vec![remote(100 + i, "a")], REMOTE).unwrap();
        }
        env.catch_up().unwrap();
        let snapshots = snapshot_keys(&env.db().read().unwrap(), &PROGRAM).unwrap();
        assert_eq!(snapshots.len(), 3);

        // an entry in the middle of the snapshot range drops the snapshots after it, and
        // processing resumes from the one before it
        env.store_log(vec![remote(125, "b")], REMOTE).unwrap();
        let report = env.catch_up().unwrap();
        assert!(report.applied <= 8, "replayed {} entries", report.applied);
        assert_eq!(state(&env)["c"], 31);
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
                REMOTE,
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
                &[
                    &PROGRAM.0[..],
                    &path(&[KeyPart::Field("a"), KeyPart::Field("x")]),
                ]
                .concat(),
                b"1",
            )
            .unwrap();
            txn.put(
                Table::State,
                &[
                    &PROGRAM.0[..],
                    &path(&[KeyPart::Field("a"), KeyPart::Field("y")]),
                ]
                .concat(),
                b"2",
            )
            .unwrap();
            let b = [&PROGRAM.0[..], &path(&[KeyPart::Field("b")])].concat();
            txn.put(Table::State, &b, b"3").unwrap();
            txn.commit().unwrap();
        }

        let mut overlay = Overlay::default();
        overlay.clear(&path(&[KeyPart::Field("a")]));
        overlay.put(
            path(&[KeyPart::Field("a"), KeyPart::Field("z")]),
            b"4".to_vec(),
        );

        let read = db.read().unwrap();
        let rows = overlay
            .scan(&[], || stored_state(&read, &PROGRAM, &[]))
            .unwrap();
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
        overlay.apply(&txn, &PROGRAM).unwrap();
        txn.commit().unwrap();
        assert_eq!(
            stored_state(&db.read().unwrap(), &PROGRAM, &[]).unwrap(),
            rows
        );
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

    /// A program where entries depend on others: an "open" entry (one that encodes to more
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
        let open = env
            .add(&PROGRAM, "open".into(), open_values(), Some(1000))
            .unwrap();
        let after = env.add(&PROGRAM, "x".into(), vec![], Some(2000)).unwrap();
        // an entry that's already rejected isn't news
        let mut early = env
            .add(&PROGRAM, "open".into(), open_values(), Some(500))
            .unwrap();
        let rejected = remote(400, "x");
        env.store_log(vec![rejected.clone()], REMOTE).unwrap();
        env.catch_up().unwrap();
        assert_eq!(env.failures(rejected.id).unwrap().len(), 1);
        early = env.get_entry(early.id).unwrap().unwrap();

        // deleting the open entry before `after` breaks it, but the earlier one still opens
        assert!(env.check_delete(open.id).unwrap().is_empty());
        env.delete(early.id).unwrap();
        let impact = env.check_delete(open.id).unwrap();
        assert_eq!(
            impact.rejected,
            vec![(PROGRAM, after.id, "nothing is open".to_string())]
        );
        assert!(impact.halted.is_empty());

        // so does editing it into one that doesn't open, but not into one that still does
        let impact = env
            .check_edit(&PROGRAM, open.id, None, "x".into(), vec![])
            .unwrap_err();
        assert!(matches!(impact, RunError::Rejected(_)), "{impact:?}");
        assert!(
            env.check_edit(&PROGRAM, open.id, None, "open".into(), open_values())
                .unwrap()
                .is_empty()
        );

        // a new entry is checked as adding it is
        assert!(matches!(
            env.check_add(&PROGRAM, "x".into(), vec![], Some(100), None),
            Err(RunError::Rejected(_))
        ));
        assert!(
            env.check_add(&PROGRAM, "x".into(), vec![], Some(3000), None)
                .unwrap()
                .is_empty()
        );

        // checking stores nothing
        assert_eq!(env.entries(Query::ALL).unwrap().len(), 3);
        assert!(env.failures(after.id).unwrap().is_empty());
        let impact = env.check_delete(open.id).unwrap();
        assert_eq!(impact.rejected.len(), 1);
        env.delete(open.id).unwrap();
        assert_eq!(env.failures(after.id).unwrap().len(), 1);
    }
}
