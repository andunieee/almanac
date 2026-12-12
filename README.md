# rigatonn

Ledgers of signed entries, shared among their members' devices. Each ledger runs a **state module**:
a WebAssembly module that reads every entry, in the order the events happened, and builds the
ledger's **state** from them. Every peer runs the same state module over the same entries, so they
all reach the same state. Other modules show it: UIs, which also ask for new entries, views, which
answer HTTP requests, and forms, which describe the entries the state module takes.

- **entry**: something that happened: a kind (`"expense"`), values (`amount=1200`) and when.
  Editing or deleting one adds a new signed *version* of it.
- **state module**: a `.wasm` module that exports `process(entry)` and changes the state through
  host calls (`state_set`, `state_incr`, `state_push`…).
- **ledger**: a log of entries plus a **config**: its leader, members, state module, the modules
  that
  show its state (UIs, views, forms) and a rule saying who may write what.

| path               | crate                  | what it is                                                                              |
| ---                | ---                    | ---                                                                                     |
| `lib/common`       | `rigatonn_common`      | entries, state keys and values, and what state modules, UIs and views exchange with the host |
| `lib/core`         | `rigatonn`             | runs state modules over entries (wasmtime), stores everything, applies the config and rule   |
| `lib/node`         | `rigatonn_node`        | the ledgers a peer holds, and syncing them over iroh                                    |
| `lib/serve`        | `rigatonn_serve`       | what servers share: the HTTP API's ledger operations, views, compiling Rust into them   |
| `lib/llm`          | `rigatonn_llm`         | the models the server's assistant and the app's dictation use                           |
| `lib/app_core`     | `rigatonn_app_core`    | everything the app does, for its UI to call                                             |
| `bin/cli`          | `rigatonn_cli`         | a command line peer, used in this guide                                                 |
| `bin/app`          | `rigatonn_app`         | the desktop and Android app                                                             |
| `bin/server`       | `rigatonn_server`      | a self-hosted peer, with an HTTP API and views for whoever its admins let in            |
| `bin/service`      | `rigatonn_service`     | a hosted peer for many users, who pay for what they use (see its README)                |
| `bin/entries`      | `rigatonn_entries`     | a desktop app to look at, add and edit a ledger's entries                               |
| `wasm/sdk`         | `rigatonn_wasm_shared` | the modules' side: host calls, `ui_app!`, `view_app!`, `form_app!`                      |
| `wasm/states`    | `example_*`            | example state modules: `counter`, `shop`, `expenses`                                         |
| `wasm/uis`         | `ui_*`                 | example UIs: `counter`, `shop`, `expense_report`, `expense_stats`                       |
| `wasm/views`       | `view_*`               | example views: `expense_report`                                                         |
| `wasm/forms`       | `forms_*`              | example forms: `shop`                                                                   |

## A new ledger with a new state module, from scratch

This guide writes a state module, `tally`, that counts things. It founds a ledger running it, adds
entries, gives the state module a UI and changes it. Commands run from the repository root, and need
the wasm target (`rustup target add wasm32-unknown-unknown`).

### 1. Write the state module

Crates under `wasm/states/` are workspace members.

`wasm/states/tally/Cargo.toml`:

```toml
[package]
name = "state_tally"
version.workspace = true
edition.workspace = true

[lib]
crate-type = ["cdylib"]

[dependencies]
rigatonn_common = { path = "../../../lib/common" }
rigatonn_wasm_shared = { path = "../../sdk" }
rmp-serde = { workspace = true }
anyhow = { workspace = true }
log = { workspace = true }
```

`wasm/states/tally/src/lib.rs`:

```rust
use anyhow::{anyhow, bail};
use rigatonn_common::{entry::Entry, key::KeyPart, key_path};
use rigatonn_wasm_shared::{StateError, logger::Logger, return_err, return_skip, state_incr};

static LOGGER: Logger = Logger;

#[unsafe(no_mangle)]
pub extern "C" fn init() {
    log::set_logger(&LOGGER).unwrap();
    log::set_max_level(log::LevelFilter::Debug);
}

/// # Safety
///
/// `ptr` must be valid for `len` bytes and point to an encoded `Entry`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn process(ptr: *const u8, len: usize) {
    let bytes = unsafe { core::slice::from_raw_parts(ptr, len) };
    let entry = rmp_serde::from_slice::<Entry>(bytes).expect("invalid entry");
    if let Err(err) = apply(&entry) {
        let why = format!("{err:#}");
        if err.downcast_ref::<StateError>().is_some() {
            unsafe { return_err(why.as_ptr(), why.len()) }
        } else {
            unsafe { return_skip(why.as_ptr(), why.len()) }
        }
    }
}

/// `count` entries: `n` (1 if it's not given) more of `item`.
fn apply(entry: &Entry) -> anyhow::Result<()> {
    match entry.kind.as_str() {
        "count" => {
            let item = entry.get_string("item").ok_or_else(|| anyhow!("which item?"))?;
            let n = entry.get_i64("n").unwrap_or(1);
            if n <= 0 {
                bail!("can't count {n} of something");
            }
            state_incr(key_path!("items", item.as_str()), n)?;
            state_incr(key_path!("total"), n)?;
        }
        other => bail!("unknown kind {other}"),
    }
    Ok(())
}
```

**Inside:** the host requires four exports: `memory`, `malloc` (from `rigatonn_wasm_shared`),
`init` and `process`. It calls `process` with each entry encoded with MessagePack. State host calls write
under a path (`items.apples`); the writes stay pending until the entry is done, so a failed
entry leaves no trace. Each entry runs on limited fuel (about 10⁹ instructions) and memory
(256 MiB).

`return_skip` *skips* the entry, here when the error is about the entry (a missing `item`).
`return_err` *halts* the state module, here when the error comes from the state host calls (see
step 7).

### 2. Build it, and the CLI

```sh
cargo build --release -p state_tally --target wasm32-unknown-unknown
cargo build -p rigatonn_cli
```

The module is at `target/wasm32-unknown-unknown/release/state_tally.wasm`.

### 3. Found a ledger running it

Giving `--filename` to a peer with no ledgers founds one, whatever the command:

```sh
target/debug/cli --dir tmp/tally --filename target/wasm32-unknown-unknown/release/state_tally.wasm config
```

```
founded ledger 026678ea01304b42…
ledger: 026678ea01304b42…
version: 1
name: tally
leader: 3f26a1d2fc501f39…
program: 5d9d8d9751ba1ea7…
members:
- key: 3f26a1d2fc501f39…
  name: <your host name>
rule: 'true'
```

**Inside:**

1. The peer gets an ed25519 key (`tmp/tally/iroh.key`): its iroh node id, which it signs
   everything with.
2. The module is checked: it compiles and has the exports it needs.
3. The first config is written and signed by the founder, who leads the ledger and is its only
   member. The ledger is named after the file, without `example_`. The rule `true` lets members
   write anything.
4. The ledger's id is derived from the founder's key, so anyone holding the chain of configs can
   check each one is the leader's.
5. `tmp/tally/ledgers/<ledger id>/` holds the module, as `<its hash>.wasm`, and `store/`, an
   MDBX database of entries, states, snapshots and bookkeeping.

With one ledger, later commands don't need `--ledger`.

### 4. Add entries and read the state

Values are JSON, so strings need quotes:

```sh
target/debug/cli --dir tmp/tally entry -k count -d 'item="apples"' -d n=3
target/debug/cli --dir tmp/tally entry -k count -d 'item="pears"'
target/debug/cli --dir tmp/tally entry -k count -d n=2     # Error: rejected: which item?

target/debug/cli --dir tmp/tally state                     # {"items": {"apples": 3, "pears": 1}, "total": 4}
target/debug/cli --dir tmp/tally state items.apples        # 3
target/debug/cli --dir tmp/tally entries                   # --format json|toml, --last N, --since T
target/debug/cli --dir tmp/tally history <entry id>        # every version of an entry
```

**Inside:**

1. The id packs when the event happened (33 bits of unix seconds), a counter and random bits,
   so ids sort by time and peers never make the same one.
2. The version is signed for this ledger and checked against the rule, a CEL expression.
3. The state module runs it. If it skips or halts at it, the entry is refused and not stored.
4. The entry and the state changes are committed together. Every 1000 entries, a snapshot of
   the state is kept.

The state is stored as rows keyed by path, so a state module touches only what it reads and writes.
`state` reassembles the rows under a path as JSON.

### 5. Entries out of order: backdated, approximate, edited, deleted

```sh
# yesterday at 9:00
target/debug/cli --dir tmp/tally entry -k count -d 'item="figs"' --when $(date -d 'yesterday 09:00' +%s)
# sometime between 9:00 and 10:00 ("around 9h" in the app)
target/debug/cli --dir tmp/tally entry -k count -d 'item="figs"' \
    --when $(date -d 'yesterday 09:00' +%s) --until $(date -d 'yesterday 10:00' +%s)
# edit entries in $EDITOR; ones removed from the list are deleted
target/debug/cli --dir tmp/tally entries --edit
# make an older version (its key from `history`) the entry again
target/debug/cli --dir tmp/tally revert <entry id> <version key>
```

**Inside:** state modules see entries in the order their events happened. An entry that goes before
the newest one applied rolls the state back to the snapshot before it and replays from there.
This covers backdated entries, edits and deletions of old ones, and entries synced from other
peers. An edit adds a newer version with the same id, and a deletion adds an empty ("void")
one; the newest version is the one applied. Entries that no longer apply after the replay are
reported ("entry … is now rejected").

### 6. Give the ledger a UI

A UI is a module of its own, which the ledger's config names besides its state module: a
[hypereffect](https://andunieee.github.io/hypereffect/) server of the state, with signals (the
view's data) and elements bound to them. Crates under `wasm/uis/` are workspace members.

`wasm/uis/tally/Cargo.toml`:

```toml
[package]
name = "ui_tally"
version.workspace = true
edition.workspace = true

[lib]
crate-type = ["cdylib"]

[dependencies]
rigatonn_common = { path = "../../../lib/common" }
rigatonn_wasm_shared = { path = "../../sdk" }
log = { workspace = true }
```

`wasm/uis/tally/src/lib.rs`:

```rust
use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    state_get,
    ui::{
        Action, EntryRequest, EntryValues, Handler, Map, Outbox, Ui, Value, add_entry, button,
        cel, column, input, json, text,
    },
    ui_app,
};

fn total() -> i64 {
    state_get(key_path!("total")).unwrap_or(0)
}

#[derive(Default)]
struct TallyUi;

ui_app!(TallyUi);

impl Ui for TallyUi {
    fn hello(&mut self, out: &mut Outbox, _signals: &Map<String, Value>) {
        out.signal(json!({ "total": total(), "item": "" }));
        out.element(column("main"));
        out.element(text("total").parent("main").text(cel("'Total: ' + string(s.total)")));
        out.element(input("item").parent("main").label("Item").bind("item"));
        out.element(
            button("count")
                .parent("main")
                .label("Count one")
                .on_press(Handler::action("count")),
        );
    }

    fn action(&mut self, _out: &mut Outbox, action: &Action) {
        let Some(item) = action.signal("item") else { return };
        let values = EntryValues::new().with("item", item.clone());
        add_entry(&EntryRequest::new("count", values));
    }

    fn state_changed(&mut self, out: &mut Outbox) {
        out.signal(json!({ "total": total() }));
    }
}
```

Build it, name it the ledger's UI `Tally`, and run it:

```sh
cargo build --release -p ui_tally --target wasm32-unknown-unknown
target/debug/cli --dir tmp/tally set-ui Tally target/wasm32-unknown-unknown/release/ui_tally.wasm
target/debug/cli --dir tmp/tally ui
```

```
Total: 4
Item: ⟨⟩ (#item)
[Count one] (#count)
```

`set item "plums"` then `press count` adds an entry, and the total goes up.

**Inside:**

1. The leader signs a new config naming the module as the UI `Tally`. Its state stays as it
   is: a UI only reads it.
2. A UI runs in a long-lived instance of its own, so it can keep view state (a cart, a selected
   tab) in memory. A ledger can have several, to show the same state different ways; `ui
   <name>` picks one, and the app switches between them.
3. `ui_app!` exports `init` and the handlers: `ui_hello` (a renderer connected), `ui_action`
   (the user did something), `ui_state_changed` (entries came in) and `ui_entry` (what became of
   an entry the UI asked for).
4. Handlers can read the state but not change it. `add_entry` asks the host for an entry, which
   it adds once the handler returns, through `process` like any other.
5. `cel(...)` expressions, `bind` and `Handler::patch` run in the renderer, with no round trip to
   the UI. The CLI, the app and the server's dashboard all render the same messages.

A ledger names two other kinds of modules besides its state module: **views** (`set-view`), which
answer HTTP requests with pages of the state (`view <name> <path>` asks one; servers publish
them), and **forms** (`set-forms`), which describe the entries the state module takes, for apps that
edit entries themselves.

### 7. Change the state module

```sh
cargo build --release -p state_tally --target wasm32-unknown-unknown
target/debug/cli --dir tmp/tally --filename target/wasm32-unknown-unknown/release/state_tally.wasm state
```

```
applied 4 entries
```

**Inside:** only the leader can do this. The new build has another hash, so the leader writes
and signs config version 2 naming it. The state is thrown away and rebuilt from the
whole log. Members pick up the new config and module when they next sync, and rebuild too.

**Halting:** if the state module calls `rigatonn_wasm_shared::return_err` while processing an entry,
or crashes (a panic, running out of fuel), it halts right before that entry:

```
applied 3 entries
  the program halted right before entry 358df00c80002f4f: plums are out of season
```

```sh
target/debug/cli --dir tmp/tally entry -k count -d 'item="kiwis"'
# Error: the program is halted at entry 358df00c80002f4f, before it: plums are out of season
```

**Inside:** the state stays as it was before the entry, and no entries can be made after it. Entries
keep syncing. Every catch-up retries the entry, so the state module resumes once the entry is edited
or deleted, or a fixed build is given. Skipping is for entries that are wrong; halting is for state
modules that are.

### 8. Try it in the app

```sh
cargo run -p rigatonn_app
```

In the settings, pick the state module's `.wasm` file to found a ledger running it, then add the
UI's in its Modules. The app renders the UI (with buttons to switch, if there are several) and
lists the entries with their times ("around 9h").

For Android, build the APK with `./gradlew assembleDebug` in `bin/app/android`, and copy the
modules to the device with `adb push <file>.wasm /sdcard/Download/` to pick them there.

### 9. Share the ledger

Members keep full copies and sync directly, over iroh. With a second peer in `tmp/tally2`:

```sh
target/debug/cli --dir tmp/tally2 id                                # peer <its node id>
target/debug/cli --dir tmp/tally member <its node id> laptop        # the leader makes it a member
target/debug/cli --dir tmp/tally id                                 # peer <the leader's node id>
target/debug/cli --dir tmp/tally2 join --peer <the leader's node id>
```

**Inside:**

1. The joining peer fetches the chain of configs and checks every signature from the founder's
   on, then fetches the modules and checks them against their hashes.
2. The two logs are compared by fingerprints of key ranges, narrowing down to the versions each
   side lacks, and only those are sent.
3. The joining peer checks each entry's signature and the rule, then runs the entries through
   the state module itself. It reaches the same state without being sent one.

`replay` rebuilds the state from the log, and `catch-up` applies entries stored but not yet
applied.

## Testing

```sh
cargo test -p rigatonn -p rigatonn_common -p rigatonn_node -p app_core -p rigatonn_app
```

To test a state module, do as this guide does: found a ledger with it in a throwaway `--dir`, add
entries and check the state. Tests can do the same in Rust: `app_core/src/testing.rs` builds an
example to wasm, and `app_core/tests/counter.rs` drives a ledger running it, UI included.
