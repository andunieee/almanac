//! Tally: counts things. `count` entries add `n` (1 if it's not given) of an `item`; `uncount`
//! ones take them back. The state keeps how many of each item (`items.<item>`), and the total
//! (`total`).

use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    state::{Entry, Stop},
    state_app, state_get, state_incr,
};

fn apply(entry: &Entry) -> Result<(), Stop> {
    let item = entry
        .get_string("item")
        .filter(|item| !item.trim().is_empty())
        .ok_or_else(|| Stop::Skip("which item?".into()))?;
    let n = entry.get_i64("n").unwrap_or(1);
    if n <= 0 {
        return Err(Stop::Skip(format!("can't count {n} of something")));
    }
    match entry.kind.as_str() {
        "count" => {
            state_incr(key_path!("items", item.as_str()), n)?;
            state_incr(key_path!("total"), n)?;
        }
        "uncount" => {
            let has: i64 = state_get(key_path!("items", item.as_str())).unwrap_or(0);
            if has < n {
                return Err(Stop::Skip(format!("there are only {has} of {item}")));
            }
            state_incr(key_path!("items", item.as_str()), -n)?;
            state_incr(key_path!("total"), -n)?;
        }
        other => return Err(Stop::Skip(format!("unknown kind {other}"))),
    }
    Ok(())
}

state_app!(apply);
