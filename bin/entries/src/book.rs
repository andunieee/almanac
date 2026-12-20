//! A ledger as this app sees it: its live entries, without versions or deletions, and the
//! changes made to them, which its state module checks.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};

use almanac::{ApplyReport, Impact, Query, RedbStore, RunError, ViewSession};
use almanac_common::entry::{self as log, EntryId, StoredEntry};
use almanac_common::schema::{EntrySchema, LabelRequest, SuggestRequest, Suggestion};

use crate::model::Entry;

pub type Ledger = almanac_node::Ledger<RedbStore>;

/// A live entry.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: EntryId,
    /// when it happened, and by when if that isn't known to the second (seconds)
    pub when: u64,
    pub until: Option<u64>,
    pub entry: Entry,
    /// why the state module rejected it, which happens to entries from other peers, or to those a
    /// change before them broke
    pub failure: Option<String>,
}

impl Row {
    fn of(e: log::Entry, failure: Option<String>) -> Row {
        Row {
            id: e.id,
            when: e.when(),
            until: e.until,
            entry: Entry::from_values(&e.kind, &e.values),
            failure,
        }
    }
}

/// What a change made.
pub struct Applied {
    /// the entry it's to (the new one, for a retime)
    pub id: EntryId,
    /// that entry's row, unless it's deleted
    pub row: Option<Row>,
    /// whether no other entry was run again: the other rows are as they were
    pub alone: bool,
}

/// When an event happened: at `when`, or sometime from it by `until` (seconds).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Time {
    pub when: u64,
    pub until: Option<u64>,
}

/// A change to the entries.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// a new entry, which happens now unless it's given a time
    Add(Entry, Option<Time>),
    /// a new entry right after another, in the same second, by `until` if that's given
    Insert(Entry, EntryId, Option<u64>),
    Edit(EntryId, Entry),
    /// says an entry happened at another time, which makes it another entry
    Retime(EntryId, Time),
    Delete(EntryId),
}

/// What a check made in the background is for: the edit being typed, as of its `n`th check, or
/// the changes of a draft.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CheckFor {
    Edit(u64),
    Draft(u64),
}

impl CheckFor {
    /// Checks for the same thing: only the latest of them is made.
    fn slot(self) -> Option<u64> {
        match self {
            CheckFor::Edit(_) => None,
            CheckFor::Draft(key) => Some(key),
        }
    }
}

type Checked = (CheckFor, Result<Impact, String>);

pub struct Book {
    pub ledger: Arc<Ledger>,
    form: Option<ViewSession<RedbStore>>,
    pub schema: EntrySchema,
    /// the version of the config the above are for
    version: u64,
    name: String,
    checks: mpsc::Sender<(CheckFor, Change)>,
    checked: mpsc::Receiver<Checked>,
    pending: Arc<AtomicUsize>,
}

fn why(err: RunError) -> String {
    match err {
        RunError::Rejected(why) => why,
        err => err.to_string(),
    }
}

impl Book {
    pub fn open(ledger: Arc<Ledger>) -> Book {
        let (checks, jobs) = mpsc::channel();
        let (done, checked) = mpsc::channel();
        let pending = Arc::new(AtomicUsize::new(0));
        let worker = (ledger.clone(), pending.clone());
        std::thread::spawn(move || check_all(&worker.0, &worker.1, &jobs, &done));
        let mut book = Book {
            name: ledger.name(),
            ledger,
            form: None,
            schema: EntrySchema::default(),
            version: 0,
            checks,
            checked,
            pending,
        };
        book.load_modules();
        book
    }

    /// Checks a change in the background, as [`Book::check`] does: entries long before the last
    /// take a while. Its result comes from [`Book::checked`].
    pub fn check_later(&self, of: CheckFor, change: Change) {
        self.pending.fetch_add(1, Ordering::SeqCst);
        if self.checks.send((of, change)).is_err() {
            self.pending.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// The checks made in the background since this was last called.
    pub fn checked(&self) -> Vec<Checked> {
        self.checked.try_iter().collect()
    }

    /// Whether checks are being made in the background.
    pub fn checking(&self) -> bool {
        self.pending.load(Ordering::SeqCst) > 0
    }

    /// Follows changes to the config (a new build of the state module, say).
    pub fn refresh(&mut self) {
        if self.ledger.config().version != self.version {
            self.load_modules();
        }
    }

    fn load_modules(&mut self) {
        let env = self.ledger.env();
        let config = env.config().clone();
        self.version = config.version;
        self.name = if config.name.is_empty() {
            self.ledger.id.short()
        } else {
            config.name.clone()
        };
        self.form = None;
        self.schema = EntrySchema::default();
        if let Ok(Some(mut form)) = env.schema_session()
            && let Ok(schema) = form.schema()
        {
            self.form = Some(form);
            self.schema = schema;
        }
    }

    pub fn name(&self) -> String {
        self.name.clone()
    }

    /// The live entries, in the order they happened.
    pub fn rows(&self) -> anyhow::Result<Vec<Row>> {
        let raw = self.ledger.env().raw_entries(Query::ALL)?;
        Ok(raw
            .into_iter()
            .filter(|raw| !raw.current.entry.void)
            .map(|raw| Row::of(raw.current.entry, raw.failure))
            .collect())
    }

    /// Every version of an entry, oldest first.
    pub fn history(&self, id: EntryId) -> anyhow::Result<Vec<StoredEntry>> {
        Ok(self.ledger.env().history(id)?)
    }

    /// What a change would do to the other entries, without making it; an error if it can't
    /// be made (the state module rejects it, say).
    pub fn check(&self, change: &Change) -> Result<Impact, String> {
        check(&self.ledger, change)
    }

    pub fn apply(&self, change: &Change) -> Result<Applied, String> {
        let alone = |report: &ApplyReport| {
            report.applied <= 1 && report.failed.is_empty() && report.halted.is_none()
        };
        let mut env = self.ledger.env();
        let (entry, report) = match change {
            Change::Add(e, time) => env.add_with_report(
                e.kind.clone(),
                e.values(),
                time.map(|t| t.when),
                time.and_then(|t| t.until),
            ),
            Change::Insert(e, after, until) => {
                env.add_after_with_report(e.kind.clone(), e.values(), *after, *until)
            }
            Change::Edit(id, e) => {
                let until = env.get_entry(*id).map_err(why)?.and_then(|e| e.until);
                env.edit(*id, until, e.kind.clone(), e.values())
            }
            Change::Retime(id, t) => env.retime(*id, t.when, t.until),
            Change::Delete(id) => {
                let report = env.delete(*id).map_err(why)?;
                return Ok(Applied {
                    id: *id,
                    row: None,
                    alone: alone(&report),
                });
            }
        }
        .map_err(why)?;
        Ok(Applied {
            id: entry.id,
            alone: alone(&report),
            row: Some(Row::of(entry, None)),
        })
    }

    /// What the schema calls each value, if it names it.
    pub fn labels(&mut self, requests: &[LabelRequest]) -> Vec<Option<String>> {
        let none = vec![None; requests.len()];
        let Some(form) = &mut self.form else {
            return none;
        };
        match form.labels(requests) {
            Ok(labels) => labels,
            Err(_) => {
                // a crashed session stays dead: start another one next time
                self.version = u64::MAX;
                none
            }
        }
    }

    /// What the state module suggests for `key` of `entry`, being typed as `prefix`.
    pub fn suggest(&mut self, entry: &Entry, key: &str, prefix: &str) -> Vec<Suggestion> {
        let Some(form) = &mut self.form else {
            return Vec::new();
        };
        let request = SuggestRequest {
            kind: entry.kind.clone(),
            key: key.to_string(),
            prefix: prefix.to_string(),
            values: entry.values(),
        };
        match form.suggest(&request) {
            Ok(suggestions) => suggestions,
            Err(_) => {
                // a crashed session stays dead: start another one next time
                self.version = u64::MAX;
                Vec::new()
            }
        }
    }
}

fn check(ledger: &Ledger, change: &Change) -> Result<Impact, String> {
    let mut env = ledger.env();
    match change {
        Change::Add(e, time) => env.check_add(
            e.kind.clone(),
            e.values(),
            time.map(|t| t.when),
            time.and_then(|t| t.until),
        ),
        Change::Insert(e, after, until) => {
            env.check_add_after(e.kind.clone(), e.values(), *after, *until)
        }
        Change::Edit(id, e) => {
            let until = env.get_entry(*id).map_err(why)?.and_then(|e| e.until);
            env.check_edit(*id, until, e.kind.clone(), e.values())
        }
        Change::Retime(id, t) => env.check_retime(*id, t.when, t.until),
        Change::Delete(id) => env.check_delete(*id),
    }
    .map_err(why)
}

/// Makes the checks sent to `jobs`, one at a time: of those for the same thing that waited, only
/// the latest.
fn check_all(
    ledger: &Ledger,
    pending: &AtomicUsize,
    jobs: &mpsc::Receiver<(CheckFor, Change)>,
    done: &mpsc::Sender<Checked>,
) {
    while let Ok(first) = jobs.recv() {
        let waiting: Vec<_> = std::iter::once(first).chain(jobs.try_iter()).collect();
        let n = waiting.len();
        let mut latest = HashMap::new();
        for (i, (of, _)) in waiting.iter().enumerate() {
            latest.insert(of.slot(), i);
        }
        for (i, (of, change)) in waiting.into_iter().enumerate() {
            if latest.get(&of.slot()) == Some(&i) {
                let _ = done.send((of, check(ledger, &change)));
            }
        }
        pending.fetch_sub(n, Ordering::SeqCst);
    }
}
