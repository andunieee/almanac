//! Counter: one number that goes up and down. `increase` and `decrease` entries change it by
//! their `amount` (1 if it's not given). The state is `counter`.

use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    state::{Entry, Stop},
    state_app, state_decr, state_incr,
};

fn apply(entry: &Entry) -> Result<(), Stop> {
    let amount = match entry.get_raw_value("amount") {
        None => 1,
        Some(_) => entry
            .get_i64("amount")
            .ok_or_else(|| Stop::Skip("the amount must be a whole number".into()))?,
    };
    match entry.kind.as_str() {
        "increase" => state_incr(key_path!("counter"), amount)?,
        "decrease" => state_decr(key_path!("counter"), amount)?,
        other => return Err(Stop::Skip(format!("unknown kind {other}"))),
    }
    Ok(())
}

state_app!(apply);
