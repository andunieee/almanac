//! A counter: `increase` and `decrease` entries change it by their `amount`, 1 if they have
//! none. Its UI is the `counter` UI example.

use rigatonn_common::{
    entry::{Entry, FromValue},
    key::KeyPart,
    key_path,
};
use rigatonn_wasm_shared::{
    StateError, logger::Logger, return_err, return_skip, state_decr, state_incr,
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

fn update(entry: &Entry) -> Result<(), anyhow::Error> {
    let amount = match entry.get_raw_value("amount") {
        None => 1,
        Some(value) => {
            i64::from_value(value).ok_or_else(|| anyhow::anyhow!("amount must be an integer"))?
        }
    };
    match entry.kind.as_str() {
        "increase" => state_incr(key_path!("counter"), amount)?,
        "decrease" => state_decr(key_path!("counter"), amount)?,
        _ => {}
    };

    Ok(())
}
