//! Tally: counts things. `count` entries add `n` (1 if it's not given) of an `item`; `uncount`
//! ones take them back. The state keeps how many of each item (`items.<item>`), and the total
//! (`total`).

use rigatonn_common::{entry::Entry, key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    StateError,
    form::{Form, FormSchema, KeyForm, KindForm},
    form_app,
    logger::Logger,
    return_err, return_skip, state_get, state_incr,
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
    let item = entry
        .get_string("item")
        .filter(|item| !item.trim().is_empty())
        .ok_or_else(|| Why::Entry("which item?".into()))?;
    let n = entry.get_i64("n").unwrap_or(1);
    if n <= 0 {
        return Err(Why::Entry(format!("can't count {n} of something")));
    }
    match entry.kind.as_str() {
        "count" => {
            state_incr(key_path!("items", item.as_str()), n)?;
            state_incr(key_path!("total"), n)?;
        }
        "uncount" => {
            let has: i64 = state_get(key_path!("items", item.as_str())).unwrap_or(0);
            if has < n {
                return Err(Why::Entry(format!("there are only {has} of {item}")));
            }
            state_incr(key_path!("items", item.as_str()), -n)?;
            state_incr(key_path!("total"), -n)?;
        }
        other => return Err(Why::Entry(format!("unknown kind {other}"))),
    }
    Ok(())
}

struct Entries;

impl Form for Entries {
    fn schema() -> FormSchema {
        let kind = |name: &str| {
            KindForm::new(name)
                .key(KeyForm::new("item").required())
                .key(KeyForm::new("n"))
        };
        FormSchema {
            kinds: vec![kind("count"), kind("uncount")],
        }
    }
}

form_app!(Entries);
