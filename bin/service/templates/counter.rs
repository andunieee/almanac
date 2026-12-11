//! Counter: one number that goes up and down. `increase` and `decrease` entries change it by
//! their `amount` (1 if it's not given). The state is `counter`.

use rigatonn_common::{entry::Entry, key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    StateError,
    form::{Form, FormSchema, KeyForm, KindForm},
    form_app,
    logger::Logger,
    return_err, return_skip, state_decr, state_incr,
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
    let amount = match entry.get_raw_value("amount") {
        None => 1,
        Some(_) => entry
            .get_i64("amount")
            .ok_or_else(|| Why::Entry("the amount must be a whole number".into()))?,
    };
    match entry.kind.as_str() {
        "increase" => state_incr(key_path!("counter"), amount)?,
        "decrease" => state_decr(key_path!("counter"), amount)?,
        other => return Err(Why::Entry(format!("unknown kind {other}"))),
    }
    Ok(())
}

struct Entries;

impl Form for Entries {
    fn schema() -> FormSchema {
        FormSchema {
            kinds: vec![
                KindForm::new("increase").key(KeyForm::new("amount")),
                KindForm::new("decrease").key(KeyForm::new("amount")),
            ],
        }
    }
}

form_app!(Entries);
