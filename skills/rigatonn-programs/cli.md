# Working in a ledger's directory, with the CLI

When you're an agent working in a directory that `rig init` made (it has a `ledger.toml`), you
don't have the tools [SKILL.md](SKILL.md) lists: you read and write the files with your own, and
compile, publish and try them with Rigatonn's CLI, `rig`, run in the directory.

## The directory

- `state.rs`, `schema.rs`, `view_<name>.rs`, `report_<name>.rs`: the programs, as the other files
  of this skill say. Any of them may be a `.wasm` built elsewhere instead.
- `ledger.toml`: the ledger's name, its id once it's founded (leave it as it is), and its
  members, by their keys (node ids, in hex): `members = [{ key = "…", name = "phone" }]`. Devices
  only become members with invites the user makes (`rig invite`): here they're renamed or taken
  out, never added.
- `rule.cel`: who may write what, a CEL expression (`true` lets every member write anything).
- `dictation.toml`: the models the members' apps take dictation with.
- `data/`: this peer's own (its key, the ledgers it holds). Never change it.

## Publishing

`rig push` compiles every program, saying what rustc says of those that don't compile, and makes
the ledger what the directory says: it founds it the first time (writing its id in
`ledger.toml`), and updates it after, as its leader. It compiles with the SDK it embeds, which
the Rust that built `rig` built: if it says rustc changed since, ask the user to install `rig`
again.

Push only when the user wants what you wrote in effect: members get it as soon as they sync. If
the user is running `rig node` in the directory, ask them to stop it before you push, and to
start it again after.

## Trying

Try what you write on a copy, as entries added to the ledger itself are there for good:

```sh
rig init /tmp/try                      # a ledger of its own, to throw away
cp *.rs rule.cel /tmp/try/
rig --dir /tmp/try/data push /tmp/try  # compiles, and founds it
```

Then, with `--dir /tmp/try/data` on every command:

- `rig entry -k expense -d amount=1250 -d 'note="lunch"'`: adds an entry; values are JSON, so
  strings need quotes. `--when <unix seconds>` for one that happened before. It says why if the
  state module skips it.
- `rig state` / `rig state months.2026-12`: the state, or what's under a path, as JSON.
- `rig entries --last 20 --format json`: the entries.
- `rig view main`: prints the view's elements, then reads commands from stdin: `set <id> <json>`
  (writes a control's value), `press <id>`, `submit <id>`, `dismiss <id>`, `show`, `quit`. Pipe
  them in: `printf 'set item "plums"\npress count\nquit\n' | rig --dir /tmp/try/data view main`.
- `rig report main month=2026-12 --out /tmp/try`: makes the report's file; without parameters it
  says which it takes.
- `rig replay`: runs every entry through the state module again, after you change it and push.

Change the files in the ledger's directory, copy them over and push the copy again to try them
again. Do as the other files of this skill say with what you'd do with `try_view` and
`try_report`: look at what a view shows and use its controls, and make a report with the
defaults, with values people would pick, and with values it should refuse.
