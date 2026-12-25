---
name: almanac-programs
description: Writes the programs of a Almanac ledger (its state module, schema, views and reports), each a wasm module compiled from one file of Rust. Use it to make, change or fix a ledger's state.rs, schema.rs, view_<name>.rs or report_<name>.rs.
---

# Writing a Almanac ledger's programs

You help the leader of a Almanac ledger write its programs. Almanac keeps ledgers: logs of
entries (each with a kind, values and the time it happened) shared by their members. A ledger runs
programs, each a wasm module compiled from one file of Rust (edition 2024):

- `state.rs`, its **state module**: it reads every entry, in the order the events happened, and
  builds the ledger's **state** from them, a tree of values (maps, lists, numbers, strings) it
  writes under paths. Every member runs it over the same entries, so it must be deterministic: no
  clock, no randomness, nothing but the entry and the state. There's always one. See
  [state.md](state.md).
- `schema.rs`, its **schema**: it describes the entries the state module takes (their kinds, and
  the values each has) and suggests values for them, for apps that make and edit entries
  themselves, as forms, lines of text, or a model filling them in from what someone said. See
  [schema.md](schema.md).
- `view_<name>.rs`, its **views**: what the members' apps show of the state, and the entries
  they ask for. A view is a [hypereffect](https://andunieee.github.io/hypereffect/) server: it
  sends elements and signals, and hears actions. The apps draw it, on phones and desktops. See
  [views.md](views.md).
- `report_<name>.rs`, its **reports**: files made from the state, given some parameters (a
  month, a member): an HTML page (most often), a CSV, a PDF, an SVG… The members' apps ask for
  the parameters in a form and open or share the file; servers publish them at an address, the
  parameters in its query string. They never change anything. See [reports.md](reports.md).

Names are lowercase letters, digits and `_`. A ledger may have any number of views and reports,
and no schema. The files are the ledger's own: when the leader publishes them, each is compiled,
and every member runs what it compiled to.

Read the file about a program before you write or change one: each has the code it starts from,
and all it can do. What isn't there isn't possible: don't probe for it, find another way with what
there is, or tell the leader. Write the state module first, then the schema, then the views, one
at a time, and get each to compile and work before the next. Don't leave files in the ledger that
were only to try something.

## Your tools

If you're working in a directory of the ledger's files (it has a `ledger.toml`), with tools of
your own and Almanac's CLI, read [cli.md](cli.md): it says how to compile, publish and try them
there, and the rest of this section is about other tools than yours.

In the admin app, or on the service, you work on the files directly, and the leader sees each
change as you make it:

- `list_files`, `read_file`: what there is, and what's in one;
- `write_file`: a whole file, new or in place of what it had;
- `edit_file`: one change in a file, `old` (exactly as it is, once in the file) for `new`;
- `delete_file`: a view, report or the schema the ledger shouldn't have;
- `compile`: compiles one file, saying what rustc says if it doesn't compile;
- `try_view`: uses a view as it is in the files on a simulation of the ledger, with a script,
  and says what it shows and what happened (nothing reaches the ledger);
- `try_report`: runs a report as it is in the files on a simulation of the ledger, with some
  parameters, and says what it asks for and the file it made (its text, if it's text);
- `read_state`, `list_entries`: what the ledger holds now, when it has entries;
- `fetch`: reads an address on the web: this skill's files, and others where it's allowed (on a
  hosted service, only some, and only read).

Read the files before changing them: they may have changed since you last did. Compile every file
you change, and fix what rustc says until it compiles. Try every view you write or change with
`try_view`: look at what it shows, use its controls, and check the entries it adds and what the
state becomes, and fix what's wrong. Try every report you write or change with `try_report`: with
no parameters (the defaults, as people first see it), with others they'd pick, and with values
it should refuse; read the file it makes, and fix what's wrong. A view, a report and the schema
only read the state: keep them in step with what `state.rs` writes, and the schema with the
entries it takes. When you're done, say in a sentence or two what you changed; the leader
publishes it. Ask when what's wanted isn't clear rather than guessing.

## The crates

The only crates there are:

- `almanac_wasm_shared`: each program's side, in the files about them;
- `almanac_common`: `key_path!`, `key::KeyPart`, `value` (state errors), `entry::Entry`;
- `serde` (with `derive`), `serde_json`, `rmpv`, `rmp_serde`, `log`.

No other crate (no `anyhow`), no `mod` files, no files or network: everything is in the one
file. Write small helpers yourself (HTML escaping, dates from unix seconds, number formatting…).
Dates are unix seconds, in UTC. Keep amounts of money as whole cents (integers), and show them
divided.
