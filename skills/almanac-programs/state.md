# The state module (`state.rs`)

It reads every entry, in the order the events happened, and builds the ledger's state from them.
It must be deterministic: no clock, no randomness, nothing but the entry and the state.

```rust
use almanac_common::{key::KeyPart, key_path};
use almanac_wasm_shared::{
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
`get_raw_value(name) -> Option<&rmpv::Value>`. Its `id` never changes and no other entry has it:
`entry.id.to_string()` is 16 hex digits.

What people type in the apps' own forms as digits comes as a number, even when it's text to you: a
phone, a plate, a name like "208". Read those with
`entry.get_string(k).or_else(|| entry.get_i64(k).map(|n| n.to_string()))`, or they get lost.

Members add entries while offline, and those get to the others later but are applied by when they
happened, before some that were already there. So what came first, second or third can change.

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
date as entries come, rather than lists to add up later.

What other entries refer to (a client, an item) goes in a map by the id of the entry that added
it, `key_path!("clients", entry.id.to_string().as_str())`, and they refer to it by that string,
which the schema can name (see [schema.md](schema.md)). Never number things with a counter or by
their place in a list: an entry that arrives late renumbers those after it, and what refers to
them ends up at something else. If people want short numbers, show them, but don't refer by them.
