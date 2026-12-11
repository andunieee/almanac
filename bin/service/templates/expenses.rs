//! Shared expenses: who paid what, and who owes whom. `expense` entries say someone (`paid_by`)
//! paid an `amount` (in cents), split evenly among the people in `split` (names separated by
//! commas), or among everyone seen so far if it's not given. `transfer` entries settle up: an
//! `amount` `from` someone `to` someone else.
//!
//! The state keeps:
//!
//! - `balances.<name>`: what they're owed (positive) or owe (negative), in cents;
//! - `paid.<name>`: what they paid in all;
//! - `total`, `categories.<category>` and `months.<yyyy-mm>`: what was spent;
//! - `people`: everyone seen, in the order they were.

use rigatonn_common::{entry::Entry, key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    StateError,
    form::{Form, FormSchema, KeyForm, KindForm},
    form_app,
    logger::Logger,
    return_err, return_skip, state_get, state_incr, state_push,
};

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

fn apply(entry: &Entry) -> Result<(), Why> {
    let amount = entry
        .get_i64("amount")
        .filter(|a| *a > 0)
        .ok_or_else(|| Why::Entry("the amount must be a positive number of cents".into()))?;
    match entry.kind.as_str() {
        "expense" => {
            let paid_by = name(entry, "paid_by")?;
            seen(&paid_by)?;
            let split: Vec<String> = match entry.get_string("split") {
                Some(split) if !split.trim().is_empty() => split
                    .split(',')
                    .map(|n| n.trim().to_lowercase())
                    .filter(|n| !n.is_empty())
                    .collect(),
                _ => state_get(key_path!("people")).unwrap_or_default(),
            };
            for person in &split {
                seen(person)?;
            }
            // evenly, the cents left over going to the first ones
            let each = amount / split.len() as i64;
            let left = amount % split.len() as i64;
            for (at, person) in split.iter().enumerate() {
                let share = each + i64::from((at as i64) < left);
                state_incr(key_path!("balances", person.as_str()), -share)?;
            }
            state_incr(key_path!("balances", paid_by.as_str()), amount)?;
            state_incr(key_path!("paid", paid_by.as_str()), amount)?;
            state_incr(key_path!("total"), amount)?;
            let category = entry
                .get_string("category")
                .map(|c| c.trim().to_lowercase())
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| "other".into());
            state_incr(key_path!("categories", category.as_str()), amount)?;
            state_incr(key_path!("months", month(entry.when()).as_str()), amount)?;
        }
        "transfer" => {
            let (from, to) = (name(entry, "from")?, name(entry, "to")?);
            if from == to {
                return Err(Why::Entry("a transfer is between two people".into()));
            }
            seen(&from)?;
            seen(&to)?;
            state_incr(key_path!("balances", from.as_str()), amount)?;
            state_incr(key_path!("balances", to.as_str()), -amount)?;
        }
        other => return Err(Why::Entry(format!("unknown kind {other}"))),
    }
    Ok(())
}

fn name(entry: &Entry, key: &str) -> Result<String, Why> {
    entry
        .get_string(key)
        .map(|n| n.trim().to_lowercase())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| Why::Entry(format!("who's `{key}`?")))
}

/// Adds `person` to the people, if they're new.
fn seen(person: &str) -> Result<(), Why> {
    let people: Vec<String> = state_get(key_path!("people")).unwrap_or_default();
    if !people.iter().any(|p| p == person) {
        state_push(key_path!("people"), person)?;
        state_incr(key_path!("balances", person), 0)?;
    }
    Ok(())
}

/// `yyyy-mm` of unix seconds, in UTC.
fn month(secs: u64) -> String {
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}")
}

struct Entries;

impl Form for Entries {
    fn schema() -> FormSchema {
        FormSchema {
            kinds: vec![
                KindForm::new("expense")
                    .key(KeyForm::new("amount").required())
                    .key(KeyForm::new("paid_by").required())
                    .key(KeyForm::new("split"))
                    .key(KeyForm::new("category"))
                    .key(KeyForm::new("note")),
                KindForm::new("transfer")
                    .key(KeyForm::new("amount").required())
                    .key(KeyForm::new("from").required())
                    .key(KeyForm::new("to").required()),
            ],
        }
    }
}

form_app!(Entries);
