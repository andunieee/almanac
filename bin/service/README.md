# almanac service

A hosted [Almanac](../../README.md) peer: it holds ledgers for many users and syncs them with their
members over iroh, like any peer. Users sign up in a web dashboard, make ledgers (from a
template, a copy of another of their ledgers' state module, or Rust they write), write their
programs (state module, schema, views and reports) as the admin app does, with a model in a
conversation beside the files, add entries, read states, publish views, and reach their ledgers
with the Almanac server's HTTP API using API keys they scope. They pay for what they use, by the month.

| path          | what it is                                                                     |
| ---           | ---                                                                            |
| `src`         | the server (axum, SQLite): accounts, the API, views, metering and billing      |
| `web`         | the landing page and dashboard (Leptos, client-side), embedded in the server   |
| `templates`   | the state modules to start from, as plain Rust, compiled on demand                  |

The parts it shares with `almanac_server` live in `lib/serve` (`almanac_serve`).

## Running it

From the repository root:

```sh
just wasm-sdk      # the SDK state modules and views are compiled with (once per rustc)
just service-web   # the pages, into bin/service/site, which the binary embeds
just run-service   # on http://127.0.0.1:7400, with its data in ./data
```

It's set up with environment variables (see `src/config.rs`): `ALMANAC_SERVICE_HOST`, `_PORT`,
`_DATA_DIR`, `_PUBLIC_URL`, `_SDK`, `_OPEN_SIGNUP` and `_INVITES`. A model writes ledgers' programs
with their users once one is set up: `ALMANAC_SERVICE_LLM_PROVIDER` (`anthropic`, `openai`…), `_LLM_API_KEY`
and `_LLM_MODEL`. It reads how to from the skill in `skills/almanac-programs`, on GitHub, and
it may read only that on the web, with GET, besides the addresses `ALMANAC_SERVICE_FETCH_ALLOW`
names (comma-separated, each with what's under it: `https://docs.example.com/api/`).

An account is a secret, which its user signs in with and which only its hash is kept of. They
may sign in with Google too, once `ALMANAC_SERVICE_GOOGLE_CLIENT_ID` and
`_GOOGLE_CLIENT_SECRET` name an OAuth client (a web application in a Google Cloud project, whose
redirect URI is `<public url>/app/auth/google/callback`): the first time makes an account, and a
signed-in user may link one to theirs.

## Taking ledgers elsewhere

The service is where ledgers start, not where they have to stay. A ledger's **Take it home**
tab:

- downloads its files, as `almanac_write::project` lays them out (`ledger.toml`, `rule.cel`,
  `providers.toml`, and its programs, as sources or built): the CLI applies them (`alm apply`) to
  found a ledger of the user's own elsewhere, or to change this one as one of its leaders;
- hands it over to a peer of the user's (a computer at home): it joins with an invite the
  service makes (`alm join <invite>`), the service makes it a leader, and it syncs with the CLI
  (`alm sync`), then takes the service out. It keeps the
  same ledger, with all its entries, and its members follow it; the user deletes it from the
  service then, and stops paying for it.

## Schemas

What a ledger's schema says shows in the dashboard: entries' forms with date inputs for times,
and the entries and the state with times as dates and references by the names of what they refer
to (what they are shows when they're hovered). `POST /api/<ledger>/labels`, with
`{"entries": [LabelRequest…], "state": [StateLabelRequest…]}`, asks the schema to name references
all at once, for any client.

## What users pay for

Prices are `ALMANAC_SERVICE_PRICE_<NAME>`, in US dollars (see `src/billing.rs`):

- `COMPUTE`: per billion fuel burned by their state modules (on every entry, however it arrived,
  replays included) and views;
- `STATE` and `LOG`: per GB-month of states and of entries kept, measured every
  `ALMANAC_SERVICE_METER_STORAGE_EVERY` seconds;
- `COMPILE`: per program compiled, by them, a model, or publishing;
- `LLM_INPUT` and `LLM_OUTPUT`: per million tokens models read and write for them;
- `FREE`: a credit off every month; `DEFAULT_LIMIT`: a new user's monthly limit.

Past their limit, what costs is refused with HTTP 402 and their views pause, until they raise it.
Reading their ledgers stays free.

## Backups

With `ALMANAC_SERVICE_BACKUP_BUCKET`, `_BACKUP_KEY_ID` and `_BACKUP_SECRET` (and `_BACKUP_ENDPOINT`,
`_BACKUP_REGION`, `_BACKUP_EVERY`, `_BACKUP_KEEP`, `_BACKUP_PREFIX`), every user's ledgers are backed
up as text in a bucket of Amazon S3, Backblaze B2 or the like, [as `alm backup`
does](../../README.md#backups), every `_BACKUP_EVERY` seconds (3600). `node/<date>.jsonl.gz` has the accounts, with their API keys (hashed),
which ledgers are whose, sources, views and usage, and the programs being written; not the
sessions: users sign in again after a restore. `iroh.key` isn't there: **copy it once somewhere
safe**, as the service leads its users' ledgers with it.

`almanac_service restore` puts it all back in a data dir with only `iroh.key` in it. Users aren't
charged for the time in between, nor for backups. A ledger its user deletes isn't restored, but its
last backups stay in the bucket until they're deleted there. A service without ledgers that finds
backups of some leaves them alone, and says so.

## Testing

```sh
cargo test -p almanac_service
```

The template tests and the end-to-end test (`src/tests.rs`) need the SDK, and skip without it.
