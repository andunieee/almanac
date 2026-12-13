//! A counter: `increase` and `decrease` entries change it by their `amount`, 1 if they have
//! none. Its view is the `counter` view example.

use rigatonn_common::{entry::FromValue, key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    state::{Entry, Stop},
    state_app, state_decr, state_incr,
};

fn apply(entry: &Entry) -> Result<(), Stop> {
    let amount = match entry.get_raw_value("amount") {
        None => 1,
        Some(value) => i64::from_value(value).ok_or("amount must be an integer")?,
    };
    match entry.kind.as_str() {
        "increase" => state_incr(key_path!("counter"), amount)?,
        "decrease" => state_decr(key_path!("counter"), amount)?,
        _ => {}
    };
    Ok(())
}

state_app!(apply);
