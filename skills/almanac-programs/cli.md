# Working in a ledger's directory, with the CLI

When you're an agent working in a directory that `alm init` made (it has a `ledger.toml`), you
don't have the tools [SKILL.md](SKILL.md) lists: you read and write the files with your own, and
compile, publish and try them with Almanac's CLI, `alm`, run in the directory (or given it
with `-C <dir>`).

## The directory

- `state.rs`, `schema.rs`, `view_<name>.rs`, `report_<name>.rs`: the programs, as the other files
  of this skill say. Any of them may be a `.wasm` built elsewhere instead.
- `ledger.toml`: the ledger's name, its id once it's founded (leave it as it is), and its
  members, by their keys (node ids, in hex), with their roles:
  `members = [{ key = "…", name = "phone", role = "member" }]` (`leader` changes anything, `admin`
  only takes out and invites members). Devices only become members with invites the user makes
  (`alm invite`): here they're renamed, given roles or taken
  out, never added.
- `rule.cel`: who may write what, a CEL expression (`true` lets every member write anything).
- `providers.toml`: the models the ledger lends the members' apps, `[[inference]]` and
  `[[speech]]`, each as many times as there are; apps use the first.
- `.almanac/`: this peer's own (its key, its copy of the ledger). Never change it.

The directory is in git: every config of the ledger is a commit, by the member that leads it.
Don't commit the ledger's files yourself; `alm apply` does.

## Publishing

`alm apply` compiles every program, saying what rustc says of those that don't compile, and makes
the ledger what the directory says: it founds it the first time (writing its id in
`ledger.toml`), and updates it after, as one of its leaders, committing the files (`-m` gives the
message). `alm status` says which files aren't applied yet. It compiles with the SDK it embeds, which
the Rust that built `alm` built: if it says rustc changed since, ask the user to install `alm`
again.

Apply only when the user wants what you wrote in effect: members get it as soon as they sync. If
the user is running `alm sync` in the directory, `alm apply` says so: ask them to stop it before
you apply, and to start it again after.

## Trying

Try what you write on a copy, as entries added to the ledger itself are there for good:

```sh
alm init /tmp/try               # a ledger of its own, to throw away
cp *.rs rule.cel /tmp/try/
alm -C /tmp/try apply           # compiles, and founds it
```

Then, with `-C /tmp/try` on every command:

- `alm add expense amount=1250 note=lunch`: adds an entry; values are JSON, or else text
  (`note='"12"'` for the text 12). `--at 2026-12-17` or `--at '2026-12-17 09:30'` for one that
  happened before. It says why if the state module skips it.
- `alm state` / `alm state months.2026-12`: the state, or what's under a path, as JSON.
- `alm log -n 20 --format json`: the entries.
- `alm view main`: prints the view's elements, then reads commands from stdin: `set <id> <json>`
  (writes a control's value), `press <id>`, `submit <id>`, `dismiss <id>`, `show`, `quit`. Pipe
  them in: `printf 'set item "plums"\npress count\nquit\n' | alm -C /tmp/try view main`.
- `alm report main month=2026-12 --out /tmp/try`: makes the report's file; without parameters it
  says which it takes.
- `alm replay`: runs every entry through the state module again.

Change the files in the ledger's directory, copy them over and apply the copy again to try them
again. Do as the other files of this skill say with what you'd do with `try_view` and
`try_report`: look at what a view shows and use its controls, and make a report with the
defaults, with values people would pick, and with values it should refuse.
