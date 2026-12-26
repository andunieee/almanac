# almanac

Ledgers of signed entries, shared among their members' devices. Each ledger runs a **state module**:
a WebAssembly module that reads every entry, in the order the events happened, and builds the
ledger's **state** from them. Every peer runs the same state module over the same entries, so they
all reach the same state. Other modules show it: **views**, which the apps show and which ask for
new entries, **reports**, which make files (pages, CSVs, PDFs) from it, and a **schema**, which
describes the entries the state module takes.

- **entry**: something that happened: a kind (`"expense"`), values (`amount=1200`) and when.
  Editing or deleting one adds a new signed *version* of it.
- **config**: what a ledger's members agree on besides its entries: its members and their roles,
  its modules and the Rust they were written in, a rule saying who may write what, and the models
  it lends its members' apps. Its **leaders** change it.
- **ledger**: a log of entries, and every config it had.

A ledger's programs are files of Rust, which a model writes as well as anyone: models learn how
from a skill, [`skills/almanac-programs`](skills/almanac-programs/SKILL.md), which they read from
GitHub. Ledgers are led from a directory of those files, with the CLI and an agent of your choice
([Getting started](#getting-started)), or from the **admin app**, with a model beside them ([The
admin app](#the-admin-app)).

| path           | crate                 | what it is                                                                    |
| ---            | ---                   | ---                                                                           |
| `lib/common`   | `almanac_common`      | entries, state keys and values, and what modules exchange with the host       |
| `lib/core`     | `almanac`             | runs modules (wasmtime), stores everything, checks configs and the rule       |
| `lib/node`     | `almanac_node`        | the ledgers a peer holds, and syncing them over iroh                          |
| `lib/serve`    | `almanac_serve`       | what servers share: the HTTP API's ledger operations, reports                 |
| `lib/backup`   | `almanac_backup`      | what servers hold, as text, backed up in a bucket (S3, Backblaze B2…)         |
| `lib/llm`      | `almanac_llm`         | accounts with providers of models, and asking them                            |
| `lib/write`    | `almanac_write`       | a ledger's programs as files, compiling Rust into modules, models writing them |
| `lib/app_core` | `almanac_app_core`    | everything the app does, for its UI to call                                   |
| `lib/i18n`     | `almanac_i18n`        | what the apps say, in English, Spanish, Portuguese and Indonesian             |
| `bin/cli`      | `almanac_cli`         | `alm`, a command line peer that keeps a ledger in a directory                 |
| `bin/app`      | `almanac_app`         | the desktop and Android app                                                   |
| `bin/admin`    | `almanac_admin`       | the desktop app that founds and leads ledgers, their programs written with a model |
| `bin/server`   | `almanac_server`      | a self-hosted peer, with an HTTP API and reports                              |
| `bin/service`  | `almanac_service`     | a hosted peer for many users, who pay for what they use (see its README)      |
| `bin/entries`  | `almanac_entries`     | a desktop app to look at, add and edit a ledger's entries                     |
| `wasm/sdk`     | `almanac_wasm_shared` | the modules' side: host calls, `state_app!`, `view_app!`, `report_app!`, `schema_app!` |
| `wasm/states`, `wasm/views`, `wasm/reports`, `wasm/schemas` | `state_*`… | example modules |
| `skills`       |                       | how models write ledgers' programs, read from GitHub                          |

## Getting started

This makes a ledger in a directory, has an agent (Claude Code, Codex, any that reads and writes
files and runs commands) write its programs, and shows it in the app.

```sh
rustup target add wasm32-unknown-unknown
cargo install --path bin/cli      # installs `alm`, with the SDK programs are compiled with
alm init groceries                # the ledger's files, .almanac/ and git
cd groceries
```

Open your agent in `groceries/` and tell it what the ledger is for:

```text
Read https://raw.githubusercontent.com/almanac/almanac/master/skills/almanac-programs/SKILL.md
and the files it links to, then write this ledger's programs: we keep the shopping list of our
house in it. Anyone adds what's missing; whoever buys it marks it bought, with what it cost. Show
what's left to buy by shop, and a report of what we spent each month.
```

It tries what it writes on a throwaway ledger (see [`cli.md`](skills/almanac-programs/cli.md)).
When it's what you want, found the ledger, and let devices in:

```sh
alm apply           # compiles the programs and founds the ledger, which this peer leads
alm invite          # prints an invite, used once: alm…
alm sync            # syncs with every member until it's stopped, letting in who uses the invite
```

Run the app (`just run-app`, or `just run-android` with a phone plugged in), and paste the invite
in its **Peers**, under *Join a ledger* (or scan it: `alm invite | qrencode -t ansiutf8`). The app
joins `groceries`, shows its view, takes entries, and syncs them while both are running, on the
same network or not.

`alm` is built again with `cargo install` when Rust is updated: the SDK it embeds only works with
the Rust that built it.

## The ledger's directory

| file                                  | what it is                                                           |
| ---                                   | ---                                                                  |
| `state.rs`                            | the state module                                                     |
| `schema.rs`, `view_<name>.rs`, `report_<name>.rs` | the other modules; any of them may be a `.wasm` built elsewhere |
| `ledger.toml`                         | its name, id and config version, and its members with their roles    |
| `rule.cel`                            | who may write what                                                   |
| `providers.toml`                      | the models it lends its members' apps                                |
| `.almanac/`                           | this peer's key and its copy of the ledger; never in git             |

The files are the ledger's config, as git keeps it: `alm apply` makes them the config and commits
them (`-m` gives the message), and a config that comes from another member when syncing is written
to them and committed too, authored by the member that made it. What was changed here and not
applied yet stays, merged with what came in. `git log` is the ledger's history on every member's
copy. `alm status` says which files aren't applied yet, and what each peer doesn't have.

A directory inside another git repository commits there, unless that repository ignores it: then
it gets one of its own.

| command                         | what it does                                                         |
| ---                             | ---                                                                  |
| `init [dir]`, `join <invite> [dir]` | a new ledger's directory; a ledger joined with an invite         |
| `status`                        | the ledger, this peer's role, files not applied, peers and what they lack |
| `apply [-m msg]`                | the files become the config (founding it the first time)             |
| `sync`                          | syncs with every peer, until it's stopped                            |
| `invite`                        | an invite, used once, which `sync` lets in                           |
| `peers [add <ticket> \| rm <key>]` | the members, and peers reached by a ticket                        |
| `add <kind> [k=v…] [--at t] [--until t]` | an entry; values are JSON, or else text                     |
| `log`, `show <id>`, `count`     | the entries; every version of one; how many there are                |
| `edit [ids…]`, `rm <ids…>`, `revert <id> <key>` | changes entries: in `$EDITOR`, deleted, made an older version again |
| `state [path]`, `view [name]`, `report <name> [k=v…]` | the state as JSON; a view in the terminal; a report's file |
| `replay [--unapplied]`          | runs every entry through the state module again                      |

Commands act on the ledger of the directory they run in (or under), or of `-C <dir>`. While
`alm sync` runs, the commands that change the ledger wait for it to stop.

## Leaders, admins and members

Every member has a role, in `ledger.toml` (`role = "leader"`, `"admin"` or `"member"`) as in the
apps:

- a **leader** changes anything in the config: programs, rule, providers, members and their roles;
- an **admin** invites members and takes them out, and changes nothing else;
- a **member** syncs the ledger and writes entries, as the rule lets it.

A ledger always has a leader, and may have several. Devices become members only with invites, which
leaders and admins make. The rule sees the role of who writes (`author.role`, and `author.leader`).

Each version is judged once, by the rule in effect when it was made, and kept only if it's
allowed: a peer refuses what the rule doesn't allow, made here or synced. A config that changes
the rule, the members or their roles names a **cutoff**: the fingerprint of the log of versions
made before it, as its leader had it. That log stands as it is, under the new rule too. Before
syncing anything else, every peer settles its own against it: it takes what it lacks from its
peers, and drops what a settled peer doesn't have (made offline before the cutoff, say). Once
settled, it takes nothing more made before the cutoff, and syncs what's made after it, which the
new rule judges.

A ledger keeps every config it had. Each names the one it was made from, and is signed by who made
it, which every peer checks against that one: a leader of it may have made anything, an admin
only added or taken out members. The first config is the founder's, whose key the ledger's id is
made from. Two leaders may change the same config at once, without knowing of each other: then
the change made first stands, by when they say they made it, on every peer, and the other is
dropped. Its leader makes it again, if it still wants it.

## Models the ledger lends

`providers.toml` lists models of accounts with providers, the leaders' keys with them:

```toml
[[inference]]                 # asked to put what's said into a view, and about the ledger
provider = "openai"
base_url = "https://api.openai.com/v1"
wire = "openai"               # or "anthropic"
api_key = "…"
model = "…"

[[speech]]                    # turns what's said into text; without one, dictation is typed
base_url = "https://api.openai.com/v1"
wire = "openai"
api_key = "…"
model = "whisper-1"
```

Each kind may be given several times. The apps use the first; each device may pick another of
those for inference, in the ledger's card. An account is known by its address's host and the start
of its key's hash (`api.openai.com#3fa2c1`). The keys go to every member, and into the history:
a key a member shouldn't have anymore is revoked with its provider.

## A state module by hand

The examples in `wasm/` are workspace members, built for `wasm32-unknown-unknown`. A state module
that counts things, `wasm/states/tally/src/lib.rs` (its `Cargo.toml` as the others', a `cdylib`
depending on `almanac_common` and `almanac_wasm_shared`):

```rust
use almanac_common::{key::KeyPart, key_path};
use almanac_wasm_shared::{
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

Built, it goes in a ledger's directory as `state.wasm`, in place of `state.rs`:

```sh
cargo build --release -p state_tally --target wasm32-unknown-unknown
alm init tmp/tally && cd tmp/tally && rm *.rs
cp ../../target/wasm32-unknown-unknown/release/state_tally.wasm state.wasm
alm apply
alm add count item=apples n=3
alm add count n=2           # Error: rejected: which item?
alm state                   # {"items": {"apples": 3}, "total": 3}
```

A view goes in the same way, as `view_<name>.wasm` (see `wasm/views/counter`), and `alm view`
runs it in the terminal: it prints its elements, and reads commands from stdin (`set item
"plums"`, `press count`).

**How it runs:**

- The host calls `process` (which `state_app!` makes from `apply`) with each entry, encoded with
  MessagePack, on limited fuel and memory. Its writes, under paths like `items.apples`, are kept
  only if the entry goes through.
- `Stop::Skip` *skips* an entry that's wrong: it's refused, and not stored. `Stop::Halt` (and a
  panic, or running out of fuel) *halts* the state module right before the entry: its state stays
  as it was before it, until the entry is edited or deleted or a fixed build is applied. Skipping
  is for entries that are wrong; halting is for state modules that are.
- Entries are applied in the order their events happened. One that goes before the newest
  applied (backdated, edited, deleted, or synced from a peer) rolls the state back to the snapshot
  before it, kept every 1000 entries, and replays from there.
- A new build of the state module rebuilds the state from the whole log, here and on every member
  once it syncs.
- Members compare their logs by fingerprints of key ranges and send only what the other lacks.
  Each peer checks every version's signature and the rule as it comes, and runs the entries
  itself: they reach the same state without sending one.

## The admin app

```sh
just run-admin    # its data under DATA_DIR, or almanac-admin in the platform's data directory
```

A peer that founds ledgers, given only a name, and leads them, with the wasm SDK it compiles
programs with embedded. Beside each ledger's files a model works on them, in a conversation: it
reads, writes and compiles them, and reads the ledger's state and entries. **Publish** makes the
files that changed its config; what another leader publishes meanwhile is merged into them, with
conflict marks where both changed the same lines. The model is one of the accounts set up in its
Models tab; its Ledger tab has the members, their roles and when each last synced, the rule, the
models the ledger lends, its state (rebuilt there, when the state module halted, say) and every
config it had. Its Peers tab adds peers by their tickets.

A ledger may start from a **setup**: the programs of a kind of ledger, without entries, as
`{"almanac_setup": 1, "name", "description", "rule", "files": {"state.rs": "…"}}` (see
`lib/write/src/setup.rs`; `rule` may be left out). **New ledger** reads one from its address, from
that of a site that has it at `/setup.json`, or from a file, and so does
`almanac-admin <address or file>`.

## Backups

Ledgers are backed up in a bucket of Amazon S3, Backblaze B2, or anything else that speaks
S3's protocol (Cloudflare R2, MinIO…), by the peers that lead them:

- **`alm backup`** backs up the ledger of the directory it's run in: have cron run it for daily ones.
- **The admin app** backs up every ledger it holds, once its Backups tab is told of a bucket: every
  hour while it's open, if they changed, and when it's asked to. It restores them there too.
- **The service** backs up its users' ledgers ([its README](bin/service/README.md#backups)).

`alm` is told of the bucket with options (see `alm backup --help`), or these variables:

```sh
ALMANAC_BACKUP_BUCKET=my-almanac
ALMANAC_BACKUP_KEY_ID=…
ALMANAC_BACKUP_SECRET=…
ALMANAC_BACKUP_REGION=us-west-004        # us-east-1 if it's not given
ALMANAC_BACKUP_ENDPOINT=https://s3.us-west-004.backblazeb2.com    # Amazon's if it's not given
ALMANAC_BACKUP_KEEP=30                   # daily backups kept of each ledger
ALMANAC_BACKUP_PREFIX=almanac            # where in the bucket
```

The key has to be able to list, read, write and delete objects.

Each ledger is a folder, `<prefix>/<node id>/ledgers/<ledger id>/`, of compressed text files made to
be read. Its entries are in files of their own, 5000 in each, by when they were written:
`entries/<number>-<hash>.txt.gz`, each entry with its edits under it:

```text
almanac entries, format 4

2026-12-24 10:30:13  expense  #000083df  by ana
  amount   1000
  paid_by  "ana"
  edited 2026-12-24 12:15:02 #00000a41 by ana
    expense
    amount   310
```

The rest of it is in `<date>.txt.gz`:

```text
almanac ledger, format 4
id    a16b6882fc33cbac240246dc24ce741ab27975bd42c9cfc809c40f2b6fe0ed25
name  "Trip"
rule  "true"

== people
ana  leader  3739afacba60d659ea506d2d296240579cc53049408161fcf4a49b7174a42cf9

== entries
00001-5d41402abc4b2a76b9719d911017c592  1
```

A file of entries is named by what it has, and sent once: a backup only sends those that changed,
which for new entries is the last one, and the small one of the day. An edit changes the file its
entry is in. Files that no day's backup names anymore are deleted.

If the ledger has a schema that names what its entries refer to, the names come after the ids, like
`{"product": "oil" (Olive oil), "n": 2}`: they're there to be read, and skipped when restoring.
They're the ones things had when the file was sent: a new name alone doesn't send it again.

Every version of every entry is there, times in UTC and values as JSON. The day's file goes on with
the sources of the ledger's programs, and what only a peer reads: every config it had, and which
files its modules are ([`journal.rs`](lib/backup/src/journal.rs) says how it's written). The entries'
signatures are in `signatures/`, by the same names, and the modules in `modules/<hash>.wasm`, each
put once and never deleted, as older backups may need them. The day's file is written over the
one of the same day.

**What's not there is the peer's key**, `iroh.key` (in `.almanac/`, or in the admin app's data
directory): it never changes, so copy it once somewhere safe. Without it the ledgers can be read,
but the peer isn't their member anymore, and those only it led can't be changed by anyone. **Keep
the bucket private**: it has the ledgers' entries, and the keys of the models they lend.

To restore a ledger with `alm`, put `iroh.key` in `.almanac/` in an empty directory, and there run:

```sh
alm restore                       # the newest backup
alm restore --date 2026-12-20     # as it was at the end of that day (UTC)
alm restore --node <key>          # another peer's, if its key was lost
```

Everything restored is checked as if it came from a peer, and the states are built again from the
entries.

## Testing

```sh
just wasm-sdk           # the SDK the tests that compile programs use; again when Rust is updated
cargo test --workspace
```

`lib/app_core/tests/counter.rs` drives a ledger running an example module, view included, as a
test of a state module can.
