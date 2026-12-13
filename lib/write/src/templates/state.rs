//! The ledger's state module: it reads every entry, in the order the events happened, and builds
//! the ledger's state from them. Every member runs it over the same entries, so it must only
//! depend on them: no clock, no randomness.

use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    state::{Entry, Stop},
    state_app, state_incr,
};

fn apply(entry: &Entry) -> Result<(), Stop> {
    // every entry is counted by its kind, until the kinds the ledger takes are written here
    state_incr(key_path!("count", entry.kind.as_str()), 1)?;
    Ok(())
}

state_app!(apply);
