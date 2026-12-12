//! Shared expenses: every `expense` entry, kept two ways. Each month's expenses in order, for a
//! report of what was spent on each category and what each person paid; and totals, overall, by
//! category and by who paid, for numbers that don't need going through them. Its UIs are the
//! `expense_report` and `expense_stats` UI examples.

use anyhow::{anyhow, bail};
use rigatonn_common::{entry::Entry, key::KeyPart, key_path, value};
use rmpv::Value;

use rigatonn_wasm_shared::{
    StateError, logger::Logger, return_err, return_skip, state_get, state_incr, state_push,
    state_set,
};

static LOGGER: Logger = Logger;

#[unsafe(no_mangle)]
pub extern "C" fn init() {
    log::set_logger(&LOGGER).unwrap();
    log::set_max_level(log::LevelFilter::Debug);
}

#[unsafe(no_mangle)]
/// # Safety
///
/// `entry_ptr` must be valid for `entry_len` bytes and point to an encoded `Entry`.
pub unsafe extern "C" fn process(entry_ptr: *const u8, entry_len: usize) {
    let entry_slice = unsafe { core::slice::from_raw_parts(entry_ptr, entry_len) };
    let entry = rmp_serde::from_slice::<Entry>(entry_slice).expect("invalid entry");

    if let Err(err) = update(&entry) {
        // the state's errors are the state module's own problem, so it halts; any other is about
        // the entry, which is left out
        let why = format!("{err:#}");
        if err.downcast_ref::<StateError>().is_some() {
            unsafe { return_err(why.as_ptr(), why.len()) }
        } else {
            unsafe { return_skip(why.as_ptr(), why.len()) }
        }
    }
}

// The entries

/// The longest a category or a name may be, in bytes.
const MAX_NAME: usize = 40;

/// An `expense` entry: an amount in cents, what it was for, who paid it and maybe a note.
struct Expense {
    amount: i64,
    category: String,
    paid_by: String,
    note: String,
}

/// Reads an `expense` entry, or fails saying what's wrong with it. Other kinds are none.
fn expense(entry: &Entry) -> anyhow::Result<Option<Expense>> {
    if entry.kind != "expense" {
        return Ok(None);
    }
    let text = |name: &str| -> anyhow::Result<String> {
        match entry.get_raw_value(name) {
            None => Ok(String::new()),
            Some(Value::String(s)) => Ok(s.as_str().unwrap_or_default().trim().to_string()),
            Some(_) => bail!("the {} must be text", name.replace('_', " ")),
        }
    };
    let amount = entry
        .get_raw_value("amount")
        .ok_or_else(|| anyhow!("an expense needs an amount"))?
        .as_i64()
        .filter(|amount| *amount > 0)
        .ok_or_else(|| anyhow!("the amount must be a positive whole number of cents"))?;
    let named = |name: &str, what: &str| -> anyhow::Result<String> {
        let value = text(name)?;
        if value.is_empty() {
            bail!("an expense needs {what}");
        }
        if value.len() > MAX_NAME {
            bail!("{what} can't be longer than {MAX_NAME} characters");
        }
        Ok(value)
    };
    Ok(Some(Expense {
        amount,
        category: named("category", "a category")?,
        paid_by: named("paid_by", "who paid it")?,
        note: text("note")?,
    }))
}

// The state: each month's expenses, in the order they happened, and its total; and the totals
// of every expense, by category and by who paid, and the largest one

/// How much, in how many expenses.
#[derive(Debug, Clone, Copy, Default, serde::Deserialize, serde::Serialize)]
struct Tally {
    total: i64,
    count: i64,
}

/// An expense in its month's report.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
struct Line {
    /// when it happened, in seconds since the unix epoch
    when: u64,
    amount: i64,
    category: String,
    paid_by: String,
    note: String,
}

fn update(entry: &Entry) -> anyhow::Result<()> {
    let Some(expense) = expense(entry)? else {
        return Ok(());
    };
    let when = entry.when();
    let month = month_key(when);
    let one = Tally {
        total: expense.amount,
        count: 1,
    };
    // incrementing a struct increments each of its fields
    state_incr(key_path!("months", month.as_str()), one)?;
    state_incr(key_path!("all"), one)?;
    state_incr(key_path!("categories", expense.category.as_str()), one)?;
    state_incr(key_path!("people", expense.paid_by.as_str()), one)?;
    let largest: i64 = get_or_default(key_path!("largest"))?;
    if expense.amount > largest {
        state_set(key_path!("largest"), expense.amount)?;
    }
    state_push(
        key_path!("lines", month.as_str()),
        Line {
            when,
            amount: expense.amount,
            category: expense.category,
            paid_by: expense.paid_by,
            note: expense.note,
        },
    )?;
    Ok(())
}

/// Reads a value that's missing until something is first written there.
fn get_or_default<T: serde::de::DeserializeOwned + Default>(
    path: &[KeyPart],
) -> Result<T, StateError> {
    match state_get::<T>(path) {
        Ok(v) => Ok(v),
        Err(StateError::StateDeserialize(value::Error::EndOfRows)) => Ok(T::default()),
        Err(err) => Err(err),
    }
}

// Dates, in UTC

/// `secs` since the unix epoch as (year, month, day, hour, minute).
fn civil(secs: u64) -> (i64, i64, i64, u64, u64) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Howard Hinnant's civil_from_days
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day, rem / 3600, rem % 3600 / 60)
}

/// The month `secs` falls in as `yyyy-mm`, which sorts like the months do.
fn month_key(secs: u64) -> String {
    let (year, month, ..) = civil(secs);
    format!("{year:04}-{month:02}")
}
