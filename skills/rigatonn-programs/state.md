# The state module (`state.rs`)

It reads every entry, in the order the events happened, and builds the ledger's state from them.
It must be deterministic: no clock, no randomness, nothing but the entry and the state.

```rust
use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    state::{Entry, Stop},
    state_app, state_get, state_incr, state_push, state_set,
};

fn apply(entry: &Entry) -> Result<(), Stop> {
    // read the entry, change the state
    Ok(())
}

state_app!(apply);
```

`state_app!` exports `apply` as the state module: it's called with each entry. Return
`Err(Stop::Skip(why))` for entries that are wrong (a missing value, a negative amount, an
unknown kind): they're left out, and the next ones go on. A `String` or `&str` error turns into a
skip with `?` (`.ok_or("which item?")?`), and a failing state call (`StateError`) into a halt:
the state module stops right before the entry, which only a state that fails should do. A skipped
entry leaves no trace in the state: the writes of an entry only count if it returns `Ok`.

## Entries

An `Entry` has `kind: String`, `when() -> u64` (unix seconds, UTC), and values read with
`get_string(name) -> Option<String>`, `get_i64(name)`, `get_f64(name)`, `get_bool(name)`, and
`get_raw_value(name) -> Option<&rmpv::Value>`.

## The state

Paths are built with `key_path!("items", name.as_str(), 3)`: string parts are map keys,
numbers list indexes. Write with `state_set(path, value)` (any serde value, replacing what was
there), `state_incr(path, n)` / `state_decr(path, n)` (add to an integer, missing is 0),
`state_push(path, value)` (append to a list), `state_pop(path, ())` (drop a list's last
element), `state_remove(path, ())` / `state_swap_remove(path, ())` (take out the element a path
ending in an index names, moving the ones after it down, or the last one into its place),
`state_delete(path, ())`. Read with `state_get::<T>(path) -> Result<T, StateError>`
(deserialized with serde); a path where nothing was written yet fails: use `.ok()` or
`.unwrap_or_default()` for those.

Keep the state shaped for what people will want to read from it: totals and counts kept up to
date as entries come, rather than lists to add up later. Give what entries refer to ids that are
never reused (a counter kept in the state, not list indexes, which shift when something is
removed), so the schema can name them (see [schema.md](schema.md)).
