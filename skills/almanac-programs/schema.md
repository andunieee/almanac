# The schema (`schema.rs`)

It describes the entries the state module takes (their kinds, and the values each has) and
suggests values for them, for apps that make and edit entries themselves, as forms, lines of
text, or a model filling them in from what someone said. A ledger may have none.

```rust
use almanac_common::{key::KeyPart, key_path};
use almanac_wasm_shared::{
    schema::{
        EntrySchema, KeySchema, KindSchema, LabelRequest, PathSchema, Schema, StateLabelRequest,
        SuggestRequest, Suggestion,
    },
    schema_app, state_get,
};

struct LedgerSchema;

schema_app!(LedgerSchema);

impl Schema for LedgerSchema {
    fn schema() -> EntrySchema {
        EntrySchema {
            kinds: vec![
                KindSchema::new("expense")
                    .key(KeySchema::new("amount").required())
                    .key(KeySchema::new("category").choices(["food", "rent", "other"]))
                    .key(KeySchema::new("note")),
                KindSchema::new("payment")
                    .key(KeySchema::new("member").required().reference())
                    .key(KeySchema::new("amount").required())
                    .key(KeySchema::new("due").date()),
            ],
            state: vec![
                PathSchema::new("payments.*.member").reference(),
                PathSchema::new("payments.*.paid_at").datetime(),
            ],
        }
    }

    fn suggest(request: &SuggestRequest) -> Vec<Suggestion> {
        Vec::new()
    }

    fn label(request: &LabelRequest) -> Option<String> {
        match (request.kind.as_str(), request.key.as_str()) {
            ("payment", "member") => {
                let id = request.value.as_u64()?;
                state_get(key_path!("members", id, "name")).ok()
            }
            _ => None,
        }
    }

    fn state_label(request: &StateLabelRequest) -> Option<String> {
        if request.is_at("payments.*.member") {
            let id = request.value.as_u64()?;
            return state_get(key_path!("members", id, "name")).ok();
        }
        None
    }
}
```

## Kinds and keys

`schema()` gives every kind the state module takes, and for each the keys of its values:
`.required()` when the state module skips entries without it, `.choices([...])` when it only
takes some values, and `.open()` on the kind when it takes keys besides those listed.

## Values

Values in the schema are `rmpv::Value`s, as entries keep them (`schema::Value`): read them with
`.as_u64()`, `.as_str()`, `value["id"]` and so on, and make them with `.into()`
(`Value::Map(vec![("id".into(), 3.into())])` for a map).

## Suggestions

`suggest()` (optional) answers what to suggest for the value of `request.key` in an entry of
`request.kind` being made, with `request.values` (the `(key, Value)` pairs the entry has so far,
in order), best first: `Suggestion::new(value)`, with `.label("…")` when the value doesn't say
enough by itself. Suggestions come from the state, read with `state_get`. It answers with all of
them, not only those matching what's typed: it's asked once per value, and apps filter them as
people type, by the value and its label.

## References and their names

`.reference()` marks a key whose values point at something in the state, like an id, which
apps would otherwise show bare. `label()` (optional) names such a value: it's given
`request.kind` and `request.key` (so it knows what the value refers to there),
`request.value`, and `request.entry` (the entry's `EntryId`, whose `.secs()` is when it
happened; `None` for one not added yet), and answers `Some(name)` read from the state, or
`None`. It's called for many values at once and the names are cached, so it only reads the
state, cheaply. Names come from the current state, so give what's referred to ids that are never
reused (a counter kept in the state, not list indexes, which shift when something is removed),
or old entries end up named after something else.

When the values are maps or lists with references inside, say where with `.inside()`, by paths
from the value's root where `*` matches any key or index. `label()` is then asked about each, with
`request.path` saying which it is and `request.value` being only the id:

```rust
KeySchema::new("shipments")
    .inside(PathSchema::new("*.to.country").reference())
    .inside(PathSchema::new("*.lines.*.product").reference())

// in label()
("order", "shipments") if request.is_at("*.lines.*.product") => …
```

Backups write these names next to the ids; apps only show those of whole values for now.

## Times

`.date()` and `.datetime()` mark values that are times, in seconds since the unix epoch (as
`entry.when()` is): apps show them, and let people type them, as a day or as a day and time.

## The state

`state` says the same about the state the state module builds, for apps that show it: each
`PathSchema` is a path, written dotted, where `*` matches any key (a map's key or a list's
index), with `.reference()`, `.date()` or `.datetime()`. `state_label()` (optional) names the
references there, like `label()`: it's given `request.path` (the keys from the root, a list of
`PathKey::Key(String)` and `PathKey::Index(u64)`; `request.is_at("payments.*.member")` matches
it against a dotted pattern) and `request.value`.
