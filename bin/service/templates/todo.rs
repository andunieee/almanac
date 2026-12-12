//! To-do list: tasks to do, and done. `task` entries add one (an `id` of your choosing, a
//! `title`, maybe a `due` date like `2026-12-24`); `done`, `reopen` and `drop` ones, by its
//! `id`, mark it done, not done, or take it out.
//!
//! The state keeps `tasks.<id>` (`{title, due, done, added}`, `added` in unix seconds), and how
//! many are `open` and `done`.

use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    state::{Entry, Stop},
    state_app, state_delete, state_get, state_incr, state_set,
};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Task {
    title: String,
    due: Option<String>,
    done: bool,
    added: u64,
}

fn apply(entry: &Entry) -> Result<(), Stop> {
    let id = entry
        .get_string("id")
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| Stop::Skip("which task (its `id`)?".into()))?;
    let path = key_path!("tasks", id.as_str());
    let task: Option<Task> = state_get(path).ok();
    match (entry.kind.as_str(), task) {
        ("task", Some(_)) => return Err(Stop::Skip(format!("there's a task {id} already"))),
        ("task", None) => {
            let title = entry
                .get_string("title")
                .filter(|t| !t.trim().is_empty())
                .ok_or_else(|| Stop::Skip("a task needs a title".into()))?;
            let due = entry.get_string("due").filter(|d| !d.trim().is_empty());
            if let Some(due) = &due
                && !is_date(due)
            {
                return Err(Stop::Skip(format!("{due} isn't a date like 2026-12-24")));
            }
            let added = entry.when();
            state_set(
                path,
                Task {
                    title,
                    due,
                    done: false,
                    added,
                },
            )?;
            state_incr(key_path!("open"), 1)?;
        }
        (_, None) => return Err(Stop::Skip(format!("there's no task {id}"))),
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
            return Err(Stop::Skip(format!("task {id} is that way already")));
        }
        ("drop", Some(task)) => {
            state_delete(path, ())?;
            let count = if task.done { "done" } else { "open" };
            state_incr(key_path!(count), -1)?;
        }
        (other, _) => return Err(Stop::Skip(format!("unknown kind {other}"))),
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

state_app!(apply);
