//! A ledger as this app sees it: its live entries, without versions or deletions, and the
//! changes made to them, which its state module checks.

use std::sync::Arc;

use rigatonn::{Impact, Query, RedbStore, RunError, ViewSession};
use rigatonn_common::entry::EntryId;
use rigatonn_common::schema::{EntrySchema, LabelRequest, SuggestRequest, Suggestion};

use crate::model::Entry;

pub type Ledger = rigatonn_node::Ledger<RedbStore>;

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

pub struct Book {
    pub ledger: Arc<Ledger>,
    form: Option<ViewSession<RedbStore>>,
    pub schema: EntrySchema,
    /// the version of the config the above are for
    version: u64,
}

fn why(err: RunError) -> String {
    match err {
        RunError::Rejected(why) => why,
        err => err.to_string(),
    }
}

impl Book {
    pub fn open(ledger: Arc<Ledger>) -> Book {
        let mut book = Book {
            ledger,
            form: None,
            schema: EntrySchema::default(),
            version: 0,
        };
        book.load_modules();
        book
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
        self.ledger.name()
    }

    /// The live entries, in the order they happened.
    pub fn rows(&self) -> anyhow::Result<Vec<Row>> {
        let raw = self.ledger.env().raw_entries(Query::ALL)?;
        Ok(raw
            .into_iter()
            .filter(|raw| !raw.current.entry.void)
            .map(|raw| {
                let e = raw.current.entry;
                Row {
                    id: e.id,
                    when: e.when(),
                    until: e.until,
                    entry: Entry::from_values(&e.kind, &e.values),
                    failure: raw.failure,
                }
            })
            .collect())
    }

    /// What a change would do to the other entries, without making it; an error if it can't
    /// be made (the state module rejects it, say).
    pub fn check(&self, change: &Change) -> Result<Impact, String> {
        let mut env = self.ledger.env();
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

    /// Makes a change. Returns the id of the entry it's to (the new one, for a retime).
    pub fn apply(&self, change: &Change) -> Result<EntryId, String> {
        let mut env = self.ledger.env();
        match change {
            Change::Add(e, time) => env
                .add_with_report(
                    e.kind.clone(),
                    e.values(),
                    time.map(|t| t.when),
                    time.and_then(|t| t.until),
                )
                .map(|(e, _)| e.id),
            Change::Insert(e, after, until) => env
                .add_after_with_report(e.kind.clone(), e.values(), *after, *until)
                .map(|(e, _)| e.id),
            Change::Edit(id, e) => {
                let until = env.get_entry(*id).map_err(why)?.and_then(|e| e.until);
                env.edit(*id, until, e.kind.clone(), e.values())
                    .map(|(e, _)| e.id)
            }
            Change::Retime(id, t) => env.retime(*id, t.when, t.until).map(|(e, _)| e.id),
            Change::Delete(id) => env.delete(*id).map(|_| *id),
        }
        .map_err(why)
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
            values: entry.json_values(),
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
