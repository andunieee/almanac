//! Habits: days you kept them. `check` entries say a `habit` was kept on the day they
//! happened; once a day counts. The state keeps `habits.<habit>`: `{days, streak, best, last}`,
//! `last` being the last day kept, in days since 1970 (UTC), and the streak the days kept in
//! a row up to it.

use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    state::{Entry, Stop},
    state_app, state_get, state_set,
};
use serde::{Deserialize, Serialize};

#[derive(Default, Serialize, Deserialize)]
struct Habit {
    days: u64,
    streak: u64,
    best: u64,
    last: Option<u64>,
}

fn apply(entry: &Entry) -> Result<(), Stop> {
    if entry.kind != "check" {
        return Err(Stop::Skip(format!("unknown kind {}", entry.kind)));
    }
    let name = entry
        .get_string("habit")
        .map(|h| h.trim().to_lowercase())
        .filter(|h| !h.is_empty())
        .ok_or_else(|| Stop::Skip("which habit?".into()))?;
    let path = key_path!("habits", name.as_str());
    let mut habit: Habit = state_get(path).unwrap_or_default();
    // entries come in the order they happened, so a day is never before the last one
    let day = entry.when() / 86_400;
    habit.streak = match habit.last {
        Some(last) if last == day => return Err(Stop::Skip(format!("{name} was kept that day"))),
        Some(last) if last + 1 == day => habit.streak + 1,
        _ => 1,
    };
    habit.days += 1;
    habit.best = habit.best.max(habit.streak);
    habit.last = Some(day);
    state_set(path, habit)?;
    Ok(())
}

state_app!(apply);
