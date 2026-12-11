//! Habits: days you kept them. `check` entries say a `habit` was kept on the day they
//! happened; once a day counts. The state keeps `habits.<habit>`: `{days, streak, best, last}`,
//! `last` being the last day kept, in days since 1970 (UTC), and the streak the days kept in
//! a row up to it.

use rigatonn_common::{entry::Entry, key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    StateError,
    form::{Form, FormSchema, KeyForm, KindForm},
    form_app,
    logger::Logger,
    return_err, return_skip, state_get, state_set,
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

#[derive(Default, Serialize, Deserialize)]
struct Habit {
    days: u64,
    streak: u64,
    best: u64,
    last: Option<u64>,
}

fn apply(entry: &Entry) -> Result<(), Why> {
    if entry.kind != "check" {
        return Err(Why::Entry(format!("unknown kind {}", entry.kind)));
    }
    let name = entry
        .get_string("habit")
        .map(|h| h.trim().to_lowercase())
        .filter(|h| !h.is_empty())
        .ok_or_else(|| Why::Entry("which habit?".into()))?;
    let path = key_path!("habits", name.as_str());
    let mut habit: Habit = state_get(path).unwrap_or_default();
    // entries come in the order they happened, so a day is never before the last one
    let day = entry.when() / 86_400;
    habit.streak = match habit.last {
        Some(last) if last == day => return Err(Why::Entry(format!("{name} was kept that day"))),
        Some(last) if last + 1 == day => habit.streak + 1,
        _ => 1,
    };
    habit.days += 1;
    habit.best = habit.best.max(habit.streak);
    habit.last = Some(day);
    state_set(path, habit)?;
    Ok(())
}

struct Entries;

impl Form for Entries {
    fn schema() -> FormSchema {
        FormSchema {
            kinds: vec![KindForm::new("check").key(KeyForm::new("habit").required())],
        }
    }
}

form_app!(Entries);
