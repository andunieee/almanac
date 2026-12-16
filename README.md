# rigatonn

Ledgers of signed entries, shared among their members' devices. Each ledger runs a **state module**:
a WebAssembly module that reads every entry, in the order the events happened, and builds the
ledger's **state** from them. Every peer runs the same state module over the same entries, so they
all reach the same state. Other modules show it: **views**, which the apps show and which ask for
new entries, **reports**, which make files (pages, CSVs, PDFs) from it given some parameters,
and a **schema**, which describes the entries
the state module takes.

- **entry**: something that happened: a kind (`"expense"`), values (`amount=1200`) and when.
  Editing or deleting one adds a new signed *version* of it.
- **state module**: a `.wasm` module that exports `process(entry)` and changes the state through
  host calls (`state_set`, `state_incr`, `state_push`…).
- **ledger**: a log of entries plus a **config**: its leader, members, state module, the modules
  that show its state (views, reports, schema), the Rust they were written in, the models its
  members take dictation with, and a rule saying who may write what.

A ledger's programs are files of Rust, which a model writes as well as anyone: models learn how
from a skill, [`skills/rigatonn-programs`](skills/rigatonn-programs/SKILL.md), which they read
from GitHub. Ledgers are founded and led from a directory of those files, with the CLI and an
agent of your choice ([Getting started](#getting-started)), or from the **admin app**
(`bin/admin`), with a model in a conversation beside them ([Leading ledgers from the admin
app](#leading-ledgers-from-the-admin-app)). The admin app's model reads the skill with a tool that
fetches addresses on the web (any there; on the service, only some, read with GET): a change to
the skill reaches every model once it's pushed to `master`.

| path               | crate                  | what it is                                                                              |
| ---                | ---                    | ---                                                                                     |
| `lib/common`       | `rigatonn_common`      | entries, state keys and values, and what modules exchange with the host                 |
| `lib/core`         | `rigatonn`             | runs modules (wasmtime), stores everything, applies the config and rule                 |
| `lib/node`         | `rigatonn_node`        | the ledgers a peer holds, and syncing them over iroh                                    |
| `lib/serve`        | `rigatonn_serve`       | what servers share: the HTTP API's ledger operations, reports                           |
| `lib/llm`          | `rigatonn_llm`         | accounts with providers of models, and asking them                                      |
| `lib/write`        | `rigatonn_write`       | a ledger's programs as files, compiling Rust into modules, and models writing them      |
| `lib/app_core`     | `rigatonn_app_core`    | everything the app does, for its UI to call                                             |
| `bin/cli`          | `rigatonn_cli`         | a command line peer, used in these guides                                               |
| `bin/app`          | `rigatonn_app`         | the desktop and Android app                                                             |
| `bin/admin`        | `rigatonn_admin`       | the desktop app that founds ledgers and leads them, their programs written with a model |
| `bin/server`       | `rigatonn_server`      | a self-hosted peer, with an HTTP API and reports for whoever its admins let in          |
| `bin/service`      | `rigatonn_service`     | a hosted peer for many users, who pay for what they use (see its README)                |
| `bin/entries`      | `rigatonn_entries`     | a desktop app to look at, add and edit a ledger's entries                               |
| `wasm/sdk`         | `rigatonn_wasm_shared` | the modules' side: host calls, `state_app!`, `view_app!`, `report_app!`, `schema_app!`  |
| `wasm/states`      | `state_*`              | example state modules: `counter`, `shop`, `expenses`                                    |
| `wasm/views`       | `view_*`               | example views: `counter`, `shop`, `expense_report`, `expense_stats`                     |
| `wasm/reports`     | `report_*`             | example reports: `expense_report`                                                       |
| `wasm/schemas`     | `schema_*`             | example schemas: `shop`                                                                 |
| `skills`           |                        | how models write ledgers' programs, as skills, read from GitHub                         |

## Getting started

This makes a ledger in a directory of its own, has an agent (Claude Code, Codex, any that reads
and writes files and runs commands) write its programs, and shows it in the app on your
computer or your phone.

### 1. Install the CLI

It needs Rust and [`just`](https://github.com/casey/just). From a clone of this repository:

```sh
rustup target add wasm32-unknown-unknown
cargo install --path bin/cli               # installs `cli`
just wasm-sdk                              # what the programs are compiled with, in target/wasm-sdk
export RIGATONN_WASM_SDK=$PWD/target/wasm-sdk
```

The SDK is built by the Rust you have: build it again (`just wasm-sdk`) when you update Rust.
Keep `RIGATONN_WASM_SDK` set where you'll use the CLI (in your shell's profile, say).

### 2. Make a ledger in a directory

```sh
cli init groceries
cd groceries
```

`groceries/` has the ledger's programs, which start as programs that compile and do little
(`state.rs`, its state module; `schema.rs`; a view, `view_main.rs`; a report,
`report_main.rs`), `ledger.toml` (its name and members), `rule.cel` (who may write what) and
`dictation.toml` (the models the apps take dictation with). Nothing is founded yet.

### 3. Have an agent write the programs

Open your agent in `groceries/`, and point it to the skill, saying what the ledger is for:

```text
Read https://raw.githubusercontent.com/rigatonn/rigatonn/master/skills/rigatonn-programs/SKILL.md
and the files it links to, then write this ledger's programs: we keep the shopping list of our
house in it. Anyone adds what's missing, with how many and which shop; whoever buys it marks it
bought, with what it cost. Show what's left to buy by shop, and a report of what we spent each
month.
```

The skill tells it what each program does, how to write it, and how to compile and try them with
the CLI ([`cli.md`](skills/rigatonn-programs/cli.md)): on a throwaway copy of the ledger, so
what it tries doesn't end up in yours. Read what it wrote, and ask it for changes until it's
what you want.

### 4. Found the ledger

```sh
cli push
```

It compiles the programs and founds the ledger, writing its id in `ledger.toml`; this peer (its
key and what it holds, in `groceries/data/`) leads it. Every `push` after updates it: change
the files (or have the agent change them) and push again, and members get the new programs when
they sync.

### 5. Show it in the app

Run the app on your computer (`just run-app`) or your phone (`just run-android`, with it
plugged in). Its **Peers** tab shows its node id, under *This device*. Make it a member, in
`ledger.toml`:

```toml
members = [{ key = "<the app's node id>", name = "phone" }]
```

and push, then run this peer's node:

```sh
cli push
cli node            # says its node id: "peer <its node id>"; Ctrl-C stops it
```

In the app's **Peers**, add the node by its node id (*Ticket or node id*, then *Add*): it says
it shares `groceries` with the device, and *Get it* joins it. The app shows the view, takes
entries, and syncs them with the node while both are running, on the same network or not.
Stop the node before you push again, and run it again after.

To make the ledger from the admin app instead, see [Leading ledgers from the admin
app](#leading-ledgers-from-the-admin-app): it founds a ledger given only its name, and has a
model write its programs beside them, reading the same skill.

## A new ledger with a new state module, by hand

This guide writes a state module, `tally`, that counts things. It founds a ledger running it, adds
entries, gives the state module a view and changes it. Commands run from the repository root, and need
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
```

`wasm/states/tally/src/lib.rs`:

```rust
use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    state::{Entry, Stop},
    state_app, state_incr,
};

/// `count` entries: `n` (1 if it's not given) more of `item`.
fn apply(entry: &Entry) -> Result<(), Stop> {
    match entry.kind.as_str() {
        "count" => {
            let item = entry.get_string("item").ok_or("which item?")?;
            let n = entry.get_i64("n").unwrap_or(1);
            if n <= 0 {
                return Err(Stop::skip(format!("can't count {n} of something")));
            }
            state_incr(key_path!("items", item.as_str()), n)?;
            state_incr(key_path!("total"), n)?;
        }
        other => return Err(Stop::skip(format!("unknown kind {other}"))),
    }
    Ok(())
}

state_app!(apply);
```

**Inside:** the host requires four exports: `memory`, `malloc` (from `rigatonn_wasm_shared`),
`init` and `process`; `state_app!` makes the last two from `apply`. The host calls `process`
with each entry encoded with MessagePack. State host calls write under a path
(`items.apples`); the writes stay pending until the entry is done, so a failed entry leaves no
trace. Each entry runs on limited fuel (about 10⁹ instructions) and memory (256 MiB).

`Stop::Skip` *skips* the entry, here when it's wrong (a missing `item`: a `&str` or `String`
error turns into a skip with `?`). `Stop::Halt` *halts* the state module, here when the error
comes from the state host calls, which `?` turns into one (see step 7).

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
state: 5d9d8d9751ba1ea7…
views: []
reports: []
schema: null
sources: []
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
   member. The ledger is named after the file, without `state_`. The rule `true` lets members
   write anything.
4. The ledger's id is derived from the founder's key, so anyone can check the config is the
   founder's. A ledger keeps only its latest config, with what proves who leads it: the
   founder, until it offers the lead to a member, who takes it by signing that offer (a
   *handover*). Each leadership is a *term*, and the config names its own, so it's checked
   against the handovers alone, however many configs came before it.
5. `tmp/tally/ledgers/<ledger id>/` holds what the config names by hash, the module here, in
   `files/`, and `store/`, an MDBX database of entries, states, snapshots and bookkeeping.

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

### 6. Give the ledger a view

A view is a module of its own, which the ledger's config names besides its state module: a
[hypereffect](https://andunieee.github.io/hypereffect/) server of the state, with signals (the
view's data) and elements bound to them. Crates under `wasm/views/` are workspace members.

`wasm/views/tally/Cargo.toml`:

```toml
[package]
name = "view_tally"
version.workspace = true
edition.workspace = true

[lib]
crate-type = ["cdylib"]

[dependencies]
rigatonn_common = { path = "../../../lib/common" }
rigatonn_wasm_shared = { path = "../../sdk" }
log = { workspace = true }
```

`wasm/views/tally/src/lib.rs`:

```rust
use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    state_get,
    view::{
        Action, EntryRequest, EntryValues, Handler, Map, Outbox, Value, View, add_entry, button,
        cel, column, input, json, text,
    },
    view_app,
};

fn total() -> i64 {
    state_get(key_path!("total")).unwrap_or(0)
}

#[derive(Default)]
struct TallyView;

view_app!(TallyView);

impl View for TallyView {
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

Build it, name it the ledger's view `Tally`, and run it:

```sh
cargo build --release -p view_tally --target wasm32-unknown-unknown
target/debug/cli --dir tmp/tally set-view Tally target/wasm32-unknown-unknown/release/view_tally.wasm
target/debug/cli --dir tmp/tally view
```

```
Total: 4
Item: ⟨⟩ (#item)
[Count one] (#count)
```

`set item "plums"` then `press count` adds an entry, and the total goes up.

**Inside:**

1. The leader signs a new config naming the module as the view `Tally`. Its state stays as it
   is: a view only reads it.
2. A view runs in a long-lived instance of its own, so it can keep what the user is doing (a
   cart, a selected tab) in memory. A ledger can have several, to show the same state different
   ways; `view <name>` picks one, and the app switches between them.
3. `view_app!` exports `init` and the handlers: `view_hello` (a renderer connected),
   `view_action` (the user did something), `view_state_changed` (entries came in) and
   `view_entry` (what became of an entry the view asked for).
4. Handlers can read the state but not change it. `add_entry` asks the host for an entry, which
   it adds once the handler returns, through `process` like any other.
5. `cel(...)` expressions, `bind` and `Handler::patch` run in the renderer, with no round trip to
   the view. The CLI and the app render the same messages.

A ledger names two other kinds of modules besides its state module: **reports** (`set-report`),
which make a file from the state (a page, a CSV, a PDF) given some parameters they say they take
(`report <name> month=2026-12 --out .` makes one, and says which parameters it takes when none
are given; the app's Reports tab asks for them in a form and opens the file in the browser, or
shares it on Android; servers publish them at an address, the parameters in its query string),
and a **schema** (`set-schema`), which describes the entries the state module takes, for apps
that edit entries themselves.

### 7. Change the state module

```sh
cargo build --release -p state_tally --target wasm32-unknown-unknown
target/debug/cli --dir tmp/tally --filename target/wasm32-unknown-unknown/release/state_tally.wasm state
```

```
applied 4 entries
```

**Inside:** only the leader can do this. The new build has another hash, so the leader writes
and signs config version 2 naming it, which replaces version 1. The state is thrown away and
rebuilt from the whole log. Members pick up the new config and module when they next sync, and
rebuild too.

**Halting:** if `apply` returns `Stop::Halt` for an entry, or the state module crashes (a panic,
running out of fuel), it halts right before that entry:

```
applied 3 entries
  the state module halted right before entry 358df00c80002f4f: plums are out of season
```

```sh
target/debug/cli --dir tmp/tally entry -k count -d 'item="kiwis"'
# Error: the state module is halted at entry 358df00c80002f4f, before it: plums are out of season
```

**Inside:** the state stays as it was before the entry, and no entries can be made after it. Entries
keep syncing. Every catch-up retries the entry, so the state module resumes once the entry is edited
or deleted, or a fixed build is given. Skipping is for entries that are wrong; halting is for state
modules that are.

### 8. Try it in the app

```sh
cargo run -p rigatonn_app
```

The app doesn't found ledgers: make it a member of this one (`member <its node id>`, as in the
next step, its node id in its Peers), and it joins it. Its leader adds views in the app's
settings, in the ledger's Modules. The app renders the view (with buttons to switch, if there are several) and
lists the entries with their times ("around 9h"). When the ledger's leader lends a model for
dictation (see below), the app puts what's said into the view with it.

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

1. The joining peer fetches the config and the handovers of its leadership, and checks every
   signature from the founder's on, then fetches what the config names (its modules, and its
   sources) and checks it against their hashes.
2. The two logs are compared by fingerprints of key ranges, narrowing down to the versions each
   side lacks, and only those are sent.
3. The joining peer checks each entry's signature and the rule, then runs the entries through
   the state module itself. It reaches the same state without being sent one.

`replay` rebuilds the state from the log, and `catch-up` applies entries stored but not yet
applied.

## Leading ledgers from the admin app

```sh
just run-admin    # its data under DATA_DIR, or rigatonn-admin in the platform's data directory
```

`run-admin` and `build-admin` build the wasm SDK it compiles programs with first, which it
embeds. The admin app is a peer like the others, without entries or states to show: it founds
ledgers (given only a name) and leads them. Only it founds ledgers, takes members out and
changes rules: the app and the server don't. A new ledger starts with four files of Rust, from
templates:

- `state.rs`, its state module, which runs from the start (it counts entries by kind);
- `schema.rs`, its schema;
- `view_main.rs`, a view, and `report_main.rs`, a report.

Views and reports are added and taken out as files of their own (`view_<name>.rs`,
`report_<name>.rs`). Beside the files, a model works on them in a conversation: it reads, writes,
edits and compiles them, and can read the ledger's state and entries. The model is one of the
accounts with providers set up in its Models tab. **Publish** compiles the files that changed and
signs a config naming what they compiled to, with their sources, tagged `rust`: every member gets
the sources with the config, to read, and runs the modules, which sync on their own.

Its Ledger tab has the rest of the config: the members (added by their keys or tickets), the
member offered to lead, the rule, and the models the members' apps take dictation with, which
it lends them from its accounts (their keys go to every member). Its Peers tab has its key and
ticket, and connects to peers. It joins the ledgers peers make it a member of.

## Testing

```sh
cargo test -p rigatonn -p rigatonn_common -p rigatonn_node -p rigatonn_app_core -p rigatonn_app
just test-admin   # with the wasm SDK it embeds, built first
```

To test a state module, do as this guide does: found a ledger with it in a throwaway `--dir`, add
entries and check the state. Tests can do the same in Rust: `app_core/src/testing.rs` builds an
example to wasm, and `app_core/tests/counter.rs` drives a ledger running it, view included.
