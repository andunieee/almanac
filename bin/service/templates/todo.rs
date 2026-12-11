//! To-do list: tasks to do, and done. `task` entries add one (an `id` of your choosing, a
//! `title`, maybe a `due` date like `2026-12-24`); `done`, `reopen` and `drop` ones, by its
//! `id`, mark it done, not done, or take it out.
//!
//! The state keeps `tasks.<id>` (`{title, due, done, added}`, `added` in unix seconds), and how
//! many are `open` and `done`.

use rigatonn_common::{entry::Entry, key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    StateError,
    form::{Form, FormSchema, KeyForm, KindForm},
    form_app,
    logger::Logger,
    return_err, return_skip, state_delete, state_get, state_incr, state_set,
};
use serde::{Deserialize, Serialize};

static LOGGER: Logger = Logger;

#[unsafe(no_mangle)]
pub extern "C" fn init() {
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(log::LevelFilter::Info);
}

/// # Safety
///
/// `ptr` must be valid for `len` bytes and point to an encoded `Entry`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn process(ptr: *const u8, len: usize) {
    let bytes = unsafe { core::slice::from_raw_parts(ptr, len) };
    let entry = rmp_serde::from_slice::<Entry>(bytes).expect("invalid entry");
    if let Err(why) = apply(&entry) {
        match why {
            Why::State(err) => {
                let why = err.to_string();
                unsafe { return_err(why.as_ptr(), why.len()) }
            }
            Why::Entry(why) => unsafe { return_skip(why.as_ptr(), why.len()) },
        }
    }
}

/// Why an entry wasn't applied: the state failed (the program halts), or the entry is wrong
/// (it's skipped).
enum Why {
    State(StateError),
    Entry(String),
}

impl From<StateError> for Why {
    fn from(err: StateError) -> Self {
        Why::State(err)
    }
}

#[derive(Serialize, Deserialize)]
struct Task {
    title: String,
    due: Option<String>,
    done: bool,
    added: u64,
}

fn apply(entry: &Entry) -> Result<(), Why> {
    let id = entry
        .get_string("id")
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| Why::Entry("which task (its `id`)?".into()))?;
    let path = key_path!("tasks", id.as_str());
    let task: Option<Task> = state_get(path).ok();
    match (entry.kind.as_str(), task) {
        ("task", Some(_)) => return Err(Why::Entry(format!("there's a task {id} already"))),
        ("task", None) => {
            let title = entry
                .get_string("title")
                .filter(|t| !t.trim().is_empty())
                .ok_or_else(|| Why::Entry("a task needs a title".into()))?;
            let due = entry.get_string("due").filter(|d| !d.trim().is_empty());
            if let Some(due) = &due
                && !is_date(due)
            {
                return Err(Why::Entry(format!("{due} isn't a date like 2026-12-24")));
            }
            let added = entry.when();
            state_set(path, Task { title, due, done: false, added })?;
            state_incr(key_path!("open"), 1)?;
        }
        (_, None) => return Err(Why::Entry(format!("there's no task {id}"))),
        ("done", Some(task)) if !task.done => {
            state_set(key_path!("tasks", id.as_str(), "done"), true)?;
            state_incr(key_path!("open"), -1)?;
            state_incr(key_path!("done"), 1)?;
        }
        ("reopen", Some(task)) if task.done => {
            state_set(key_path!("tasks", id.as_str(), "done"), false)?;
            state_incr(key_path!("open"), 1)?;
            state_incr(key_path!("done"), -1)?;
        }
        ("done" | "reopen", Some(_)) => {
            return Err(Why::Entry(format!("task {id} is that way already")));
        }
        ("drop", Some(task)) => {
            state_delete(path, ())?;
            let count = if task.done { "done" } else { "open" };
            state_incr(key_path!(count), -1)?;
        }
        (other, _) => return Err(Why::Entry(format!("unknown kind {other}"))),
    }
    Ok(())
}

/// Whether `text` is a date like `2026-12-24`.
fn is_date(text: &str) -> bool {
    let parts: Vec<&str> = text.split('-').collect();
    matches!(parts.as_slice(), [y, m, d]
        if y.len() == 4 && m.len() == 2 && d.len() == 2
            && [y, m, d].iter().all(|p| p.bytes().all(|b| b.is_ascii_digit()))
            && (1..=12).contains(&m.parse::<u8>().unwrap_or(0))
            && (1..=31).contains(&d.parse::<u8>().unwrap_or(0)))
}

struct Entries;

impl Form for Entries {
    fn schema() -> FormSchema {
        let by_id = |kind: &str| KindForm::new(kind).key(KeyForm::new("id").required());
        FormSchema {
            kinds: vec![
                by_id("task")
                    .key(KeyForm::new("title").required())
                    .key(KeyForm::new("due")),
                by_id("done"),
                by_id("reopen"),
                by_id("drop"),
            ],
        }
    }
}

form_app!(Entries);
