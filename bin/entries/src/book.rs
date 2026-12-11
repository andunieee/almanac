//! A ledger as this app sees it: its live entries, without versions or deletions, and the
//! changes made to them, which go through one of its programs.

use std::sync::Arc;

use rigatonn::{Impact, ProgramId, Query, RedbStore, RunError, UiSession};
use rigatonn_common::entry::EntryId;
use rigatonn_common::form::{FormSchema, SuggestRequest, Suggestion};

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
    /// why the program changes are made through rejected it, which happens to entries from
    /// other peers, or to those a change before them broke
    pub failure: Option<String>,
}

/// A change to the entries.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// a new entry, which happens now
    Add(Entry),
    Edit(EntryId, Entry),
    Delete(EntryId),
}

pub struct Book {
    pub ledger: Arc<Ledger>,
    /// the program changes are made through: the first that describes its entries, or else
    /// the first
    through: ProgramId,
    form: Option<UiSession<RedbStore>>,
    pub schema: FormSchema,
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
            through: ProgramId([0; 16]),
            form: None,
            schema: FormSchema::default(),
            version: 0,
        };
        book.load_programs();
        book
    }

    /// Follows changes to the config (a new build of the program, say).
    pub fn refresh(&mut self) {
        if self.ledger.config().version != self.version {
            self.load_programs();
        }
    }

    fn load_programs(&mut self) {
        let env = self.ledger.env();
        let config = env.config().clone();
        self.version = config.version;
        self.form = None;
        self.schema = FormSchema::default();
        self.through = config.programs.first().map_or(ProgramId([0; 16]), |p| p.id);
        for program in &config.programs {
            if let Ok(Some(mut form)) = env.form_session(&program.id)
                && let Ok(schema) = form.form_schema()
            {
                self.through = program.id;
                self.form = Some(form);
                self.schema = schema;
                break;
            }
        }
    }

    pub fn name(&self) -> String {
        self.ledger.name()
    }

    pub fn program_name(&self, id: &ProgramId) -> String {
        self.ledger
            .config()
            .program(id)
            .map_or_else(|| id.to_hex(), |p| p.name.clone())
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
                    failure: raw
                        .failures
                        .into_iter()
                        .find(|(p, _)| *p == self.through)
                        .map(|(_, why)| why),
                }
            })
            .collect())
    }

    /// What a change would do to the other entries, without making it; an error if it can't
    /// be made (the program rejects it, say).
    pub fn check(&self, change: &Change) -> Result<Impact, String> {
        let mut env = self.ledger.env();
        match change {
            Change::Add(e) => env.check_add(&self.through, e.kind.clone(), e.values(), None, None),
            Change::Edit(id, e) => {
                let until = env.get_entry(*id).map_err(why)?.and_then(|e| e.until);
                env.check_edit(&self.through, *id, until, e.kind.clone(), e.values())
            }
            Change::Delete(id) => env.check_delete(*id),
        }
        .map_err(why)
    }

    /// Makes a change. Returns the id of the entry it's to.
    pub fn apply(&self, change: &Change) -> Result<EntryId, String> {
        let mut env = self.ledger.env();
        match change {
            Change::Add(e) => env
                .add(&self.through, e.kind.clone(), e.values(), None)
                .map(|e| e.id),
            Change::Edit(id, e) => {
                let until = env.get_entry(*id).map_err(why)?.and_then(|e| e.until);
                env.edit(&self.through, *id, until, e.kind.clone(), e.values())
                    .map(|(e, _)| e.id)
            }
            Change::Delete(id) => env.delete(*id).map(|_| *id),
        }
        .map_err(why)
    }

    /// What the program suggests for `key` of `entry`, being typed as `prefix`.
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
        match form.form_suggest(&request) {
            Ok(suggestions) => suggestions,
            Err(_) => {
                // a crashed session stays dead: start another one next time
                self.version = u64::MAX;
                Vec::new()
            }
        }
    }
}
