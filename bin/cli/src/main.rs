use almanac::{ApplyReport, MdbxStore, Query, RunEnvironment};
use almanac_common::report::Params;
use almanac_common::{
    entry::{EntryId, from_hex, to_hex, values_to_json},
    rmp_json,
};
use almanac_node::reports;
use almanac_write::project;
use anyhow::anyhow;
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::{Shell, generate};
use mimalloc::MiMalloc;
use std::io::Write;
use std::path::PathBuf;

mod backup;
mod editable_entry;
mod files;
mod here;
mod peers;
mod sync;
mod text_view;
mod view;
use crate::editable_entry::EditableEntry;
use crate::here::{Here, Peer};
use crate::peers::Peers;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

/// Almanac's command line peer, which keeps a ledger in a directory: its programs and config as
/// files, and this peer's store of it in `.almanac/`.
#[derive(Parser)]
#[command(name = "alm")]
struct Cli {
    #[command(subcommand)]
    command: Command,

    /// run as if in this directory
    #[arg(short = 'C', global = true, value_name = "DIR")]
    chdir: Option<PathBuf>,
}

#[derive(Subcommand)]
enum Command {
    /// make a directory (this one, if it's not given) a new ledger's: its programs, which start
    /// as programs that compile and do little, its config, and git, to keep their history
    Init {
        dir: Option<PathBuf>,
        /// what the ledger's called (default: the directory's name)
        #[arg(long)]
        title: Option<String>,
        /// what this peer goes by among the others (default: the host's name)
        #[arg(long)]
        name: Option<String>,
    },
    /// become a member of a ledger with an invite its leader made, and have it in a directory
    /// (this one, if it's not given)
    Join {
        invite: almanac_node::Invite,
        dir: Option<PathBuf>,
        /// what this peer goes by among the others (default: the host's name)
        #[arg(long)]
        name: Option<String>,
        /// give up after this many seconds
        #[arg(long, default_value_t = 60)]
        timeout: u64,
    },
    /// print this peer's iroh public key and name
    Id,
    /// the ledger, the files changed since the config they're of, and the peers, with what
    /// each doesn't have yet
    Status,
    /// as one of the ledger's leaders: compile the programs, and make the files its config
    /// (founding it, the first time), committed; as an admin, only its members change
    Apply {
        /// the commit's message (default: the version, and the files changed)
        #[arg(long, short)]
        message: Option<String>,
        /// a wasm SDK to compile the programs with instead of the one this embeds (default:
        /// ALMANAC_WASM_SDK, if it's set)
        #[arg(long)]
        sdk: Option<PathBuf>,
    },
    /// add an entry: its kind, and its values, like `amount=1250 note=lunch` (JSON, or else
    /// text)
    Add {
        kind: String,
        #[arg(value_parser = parse_value)]
        values: Vec<(String, rmpv::Value)>,
        /// when it happened (default: now): a date, a time (`2026-12-18 09:30`), or seconds
        /// since the unix epoch
        #[arg(long, value_parser = parse_time)]
        at: Option<u64>,
        /// when it happened by, if it isn't known to the second: sometime from `at` until this
        #[arg(long, value_parser = parse_time)]
        until: Option<u64>,
    },
    /// the entries, in the order they happened
    Log {
        /// the last n
        #[arg(long, short = 'n')]
        last: Option<usize>,
        /// those that happened since then
        #[arg(long, value_parser = parse_time)]
        since: Option<u64>,
        /// those that happened before then
        #[arg(long, value_parser = parse_time)]
        until: Option<u64>,
        #[arg(long, value_enum, default_value_t = Format::Yaml)]
        format: Format,
    },
    /// every version of an entry, oldest first: who made it, and who it came from
    Show { id: EntryId },
    /// how many entries there are, deleted ones included
    Count,
    /// edit entries in a text editor (those given, or else the last ones): those taken out of
    /// the list are deleted
    Edit {
        id: Vec<EntryId>,
        #[arg(long, short = 'n', default_value_t = 20)]
        last: usize,
        #[arg(long, value_parser = parse_time)]
        since: Option<u64>,
        #[arg(long, value_enum, default_value_t = Format::Yaml)]
        format: Format,
    },
    /// delete entries
    Rm {
        #[arg(required = true)]
        id: Vec<EntryId>,
    },
    /// make an older version of an entry (by its key, from `show`) the entry again
    Revert { id: EntryId, key: String },
    /// the state, or what's under a path in it, like `months.2026-12`, as JSON
    State { path: Option<String> },
    /// run one of the ledger's views in the terminal (its first, if it's not named): its
    /// elements are printed, and commands read from stdin act on them
    View { name: Option<String> },
    /// make the file one of the ledger's reports makes, and print it (or save it with `--out`);
    /// without parameters, say which it takes
    Report {
        name: String,
        /// the parameters' values, like `month=2026-12 format=csv`
        params: Vec<String>,
        /// where to save the file: a directory keeps the report's name for it
        #[arg(long, short)]
        out: Option<PathBuf>,
    },
    /// rebuild the state from scratch, running every entry through the state module again
    Replay {
        /// only apply the entries stored but not applied yet
        #[arg(long)]
        unapplied: bool,
    },
    /// as one of the ledger's leaders or admins: print an invite to it, used once, which makes
    /// the device that uses it a member while `alm sync` runs here
    Invite,
    /// the peers the ledger is synced with: its members, and those added
    Peers {
        #[command(subcommand)]
        action: Option<PeersAction>,
    },
    /// sync the ledger with every peer, until it's stopped: it says when it seems to be in sync
    /// with those it reaches
    Sync,
    /// back the ledger up in a bucket, as text made to be read: whole, but for this peer's key,
    /// `.almanac/iroh.key`, which is to be kept elsewhere
    Backup {
        #[command(flatten)]
        bucket: backup::Bucket,
    },
    /// put a ledger back from its backups in a directory (this one, if it's not given): with the
    /// peer's `.almanac/iroh.key` there, as the same peer
    Restore {
        dir: Option<PathBuf>,
        #[command(flatten)]
        bucket: backup::Bucket,
        /// the key of the peer that made the backups, if it isn't this one
        #[arg(long)]
        node: Option<String>,
        /// as it was at the end of a day (`2026-12-20`, in UTC), instead of the newest
        #[arg(long)]
        date: Option<String>,
        /// which ledger, if the peer backed up several
        #[arg(long)]
        ledger: Option<almanac::LedgerId>,
    },
    /// print a completion script for a shell, to save where it reads them
    Completions {
        #[arg(value_enum)]
        shell: Shell,
    },
}

#[derive(Subcommand)]
enum PeersAction {
    /// reach a peer by a ticket, for one that isn't found by its node id
    Add { ticket: String },
    /// forget a peer added (by its key)
    Rm { key: String },
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Yaml,
    Json,
    Toml,
}

impl Format {
    fn write<T: serde::Serialize>(self, value: &T) -> anyhow::Result<String> {
        Ok(match self {
            Format::Yaml => serde_yaml::to_string(value)?,
            Format::Json => serde_json::to_string_pretty(value)?,
            Format::Toml => toml::to_string_pretty(value)?,
        })
    }

    fn read<T: serde::de::DeserializeOwned>(self, text: &str) -> anyhow::Result<T> {
        Ok(match self {
            Format::Yaml => serde_yaml::from_str(text)?,
            Format::Json => serde_json::from_str(text)?,
            Format::Toml => toml::from_str(text)?,
        })
    }
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    if let Some(dir) = &cli.chdir {
        std::env::set_current_dir(dir)?;
    }
    let command = cli.command;
    match command {
        Command::Init { dir, title, name } => return init(dir, title, name),
        Command::Completions { shell } => {
            let mut cmd = Cli::command();
            generate(shell, &mut cmd, "alm", &mut std::io::stdout());
            return Ok(());
        }
        Command::Join {
            invite,
            dir,
            name,
            timeout,
        } => {
            let here = Here::make(&dir.unwrap_or_else(|| ".".into()), name)?;
            let peer = here.open()?;
            return sync::join(&here, peer, invite, timeout);
        }
        Command::Restore {
            dir,
            bucket,
            node,
            date,
            ledger,
        } => {
            let which = almanac_backup::Which::parse(node.into_iter().chain(date))?;
            return backup::restore(dir.unwrap_or_else(|| ".".into()), bucket, which, ledger);
        }
        _ => {}
    }
    let here = Here::find()?;
    match command {
        Command::Init { .. }
        | Command::Join { .. }
        | Command::Restore { .. }
        | Command::Completions { .. } => unreachable!(),
        Command::Backup { bucket } => backup::backup(&here, bucket),
        Command::Id => {
            let key = almanac_node::net::load_or_create_secret(&here.store())?.public();
            writeln!(std::io::stdout(), "{key} {}", here.name())?;
            Ok(())
        }
        Command::Status => status(&here),
        Command::Apply { message, sdk } => apply(&here, message, sdk),
        Command::Sync => sync::sync(&here, here.open()?),
        Command::Invite => {
            let invite = sync::invite(&here, here.open()?)?;
            writeln!(std::io::stdout(), "{invite}")?;
            Ok(())
        }
        Command::Peers { action } => peers(&here, action),
        Command::Log {
            last,
            since,
            until,
            format,
        } => {
            let ledger = here.open()?.ledger()?;
            let query = Query::ByTime {
                since,
                until,
                limit: last,
            };
            let entries: Vec<EditableEntry> = (ledger.env().entries(query)?.into_iter())
                .map(Into::into)
                .collect();
            write!(std::io::stdout(), "{}", format.write(&entries)?)?;
            Ok(())
        }
        Command::Show { id } => show(&here.open()?, id),
        Command::Count => {
            let count = here.open()?.ledger()?.env().count()?;
            writeln!(std::io::stdout(), "{}", entries(count))?;
            Ok(())
        }
        Command::State { path } => {
            let state = here.open()?.ledger()?.env().state_json(path.as_deref().unwrap_or(""))?;
            writeln!(std::io::stdout(), "{}", serde_json::to_string_pretty(&state)?)?;
            Ok(())
        }
        Command::Report { name, params, out } => report(&here.open()?, name, params, out),
        command => {
            let _lock = here.lock()?;
            let peer = here.open()?;
            let ledger = peer.ledger()?;
            let report = change(&mut ledger.env(), command)?;
            print_report(&report)?;
            files::catch_up(&here, &ledger)
        }
    }
}

/// Does what changes the ledger, with `alm sync` kept from running meanwhile.
fn change(
    env: &mut RunEnvironment<MdbxStore>,
    command: Command,
) -> anyhow::Result<ApplyReport> {
    let mut stderr = std::io::stderr();
    let report = match command {
        Command::Add {
            kind,
            values,
            at,
            until,
        } => {
            let (entry, report) = env.add_with_report(kind, values, at, until)?;
            writeln!(stderr, "added entry:{}", entry.id)?;
            report
        }
        Command::Edit {
            id,
            last,
            since,
            format,
        } => return edit(env, id, last, since, format),
        Command::Rm { id } => {
            let mut report = ApplyReport::default();
            for id in id {
                report = env.delete(id)?;
                writeln!(stderr, "deleted entry:{id}")?;
            }
            report
        }
        Command::Revert { id, key } => {
            let key = from_hex(&key).ok_or_else(|| anyhow!("that isn't a version's key"))?;
            let (entry, report) = env.revert(id, &key)?;
            writeln!(stderr, "entry:{id} is version {} now", entry.version)?;
            report
        }
        Command::View { name } => {
            let name = name
                .or_else(|| env.views().into_iter().next())
                .ok_or_else(|| anyhow!("the ledger has no view"))?;
            view::run(env, &name)?;
            ApplyReport::default()
        }
        Command::Replay { unapplied: true } => env.catch_up()?,
        Command::Replay { unapplied: false } => env.replay()?,
        _ => unreachable!(),
    };
    Ok(report)
}

fn init(dir: Option<PathBuf>, title: Option<String>, name: Option<String>) -> anyhow::Result<()> {
    let dir = dir.unwrap_or_else(|| ".".into());
    let title = title.unwrap_or_else(|| {
        let dir = std::path::absolute(&dir).unwrap_or_else(|_| dir.clone());
        dir.file_name()
            .map_or("ledger".into(), |n| n.to_string_lossy().into_owned())
    });
    let starting = project::starting(&title);
    if let Some(file) = starting.keys().find(|file| dir.join(file).exists()) {
        return Err(anyhow!("{} has a {file} already", dir.display()));
    }
    let here = Here::make(&dir, name)?;
    for (file, contents) in &starting {
        std::fs::write(here.root.join(file), contents)?;
    }
    let key = almanac_node::net::load_or_create_secret(&here.store())?.public();
    files::commit_new(&here, &starting, &here.name(), key.as_bytes())?;
    writeln!(
        std::io::stderr(),
        "{} is a new ledger's, called {title}: write its programs, and `alm apply` them",
        dir.display()
    )?;
    Ok(())
}

fn apply(here: &Here, message: Option<String>, sdk: Option<PathBuf>) -> anyhow::Result<()> {
    let _lock = here.lock()?;
    let peer = here.open()?;
    if let Ok(ledger) = peer.ledger()
        && !files::current(here, &ledger)?
    {
        files::record(here, &ledger, true, None)?;
        return Err(anyhow!(
            "the files weren't of the ledger's config, v{}: they are now, with what was changed \
             here merged in; look at them, and apply them again",
            ledger.config().version
        ));
    }
    let sdk = sdk
        .or_else(|| std::env::var_os("ALMANAC_WASM_SDK").map(Into::into))
        // where the one this embeds is written out, once for every ledger
        .unwrap_or_else(|| {
            dirs::cache_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("almanac/wasm-sdk")
        });
    let dir = project::read_dir(&here.root)?;
    let runtime = tokio::runtime::Runtime::new()?;
    let pushed = runtime
        .block_on(project::push(&peer.library, &here.name(), &dir, &sdk))
        .map_err(anyhow::Error::msg)?;
    let mut stderr = std::io::stderr();
    match pushed {
        project::Pushed::Founded(id, _) => writeln!(stderr, "founded ledger {id}")?,
        project::Pushed::Updated(report) => print_report(&report)?,
        project::Pushed::Unchanged => writeln!(stderr, "the ledger is as the files say already")?,
    }
    let ledger = peer.ledger()?;
    files::record(here, &ledger, false, message.as_deref())
}

fn status(here: &Here) -> anyhow::Result<()> {
    let peer = here.open()?;
    let mut out = std::io::stdout();
    let me = peer.secret.public();
    let Ok(ledger) = peer.ledger() else {
        writeln!(out, "not founded yet: `alm apply` founds it")?;
        return Ok(());
    };
    let config = ledger.config();
    let named = |key: &[u8; 32]| {
        let name = (config.members.iter())
            .find(|m| &m.key == key)
            .map_or("", |m| m.name.as_str());
        format!("{name} ({})", &to_hex(key)[..10])
    };
    writeln!(out, "{} {}", config.name, ledger.id)?;
    let leaders: Vec<String> = config.leaders().map(|m| named(&m.key)).collect();
    writeln!(out, "config v{}, led by {}", config.version, leaders.join(", "))?;
    let role = config.role_of(me.as_bytes()).map_or("not a member", |r| r.as_str());
    writeln!(out, "this peer: {}, {role}", named(me.as_bytes()))?;

    let working = project::read_dir(&here.root)?;
    let (applied, missing) = project::export(&ledger);
    if !files::current(here, &ledger)? {
        writeln!(out, "the files aren't of v{}: `alm sync` or any change makes them so", config.version)?;
    }
    let mut names: Vec<&String> = working.keys().chain(applied.keys()).collect();
    names.sort();
    names.dedup();
    let changed: Vec<String> = (names.into_iter())
        .filter(|name| !missing.contains(name))
        .filter_map(|name| match (working.get(name), applied.get(name)) {
            (Some(a), Some(b)) if a == b => None,
            (Some(_), Some(_)) => Some(format!("  changed: {name}")),
            (Some(_), None) => Some(format!("  new:     {name}")),
            _ => Some(format!("  gone:    {name}")),
        })
        .collect();
    if !changed.is_empty() {
        writeln!(out, "not applied:")?;
        for line in changed {
            writeln!(out, "{line}")?;
        }
    }
    for file in missing {
        writeln!(out, "{file} isn't here yet: sync to have it")?;
    }
    writeln!(out)?;
    print_peers(here, &peer)
}

fn print_peers(here: &Here, peer: &Peer) -> anyhow::Result<()> {
    let ledger = peer.ledger()?;
    let me = peer.secret.public();
    let env = ledger.env();
    let mine: Vec<u64> = (env.raw_entries(Query::ALL)?.into_iter())
        .filter(|raw| raw.current.from == env.peer())
        .map(|raw| raw.current.stored_at)
        .collect();
    let mut out = std::io::stdout();
    let listed = Peers::load(here)?.listed(env.config(), me.as_bytes());
    if listed.is_empty() {
        writeln!(out, "no peers: invite some with `alm invite`")?;
    }
    for peer in listed {
        let name = match peer.name.as_str() {
            "" => String::new(),
            name => format!("{name} "),
        };
        let what = if peer.member { "" } else { ", not a member" };
        let unsynced = mine.iter().filter(|&&at| peer.synced.is_none_or(|s| at > s)).count();
        let synced = match peer.synced {
            Some(at) => format!("synced {}", ago(at)),
            None => "never synced".into(),
        };
        writeln!(
            out,
            "{name}{}{what}: {synced}, {} from here it doesn't have",
            &to_hex(&peer.key)[..10],
            entries(unsynced),
        )?;
    }
    if here.syncing() {
        writeln!(out, "`alm sync` is running")?;
    }
    Ok(())
}

fn peers(here: &Here, action: Option<PeersAction>) -> anyhow::Result<()> {
    let Some(action) = action else {
        return print_peers(here, &here.open()?);
    };
    let _lock = here.lock()?;
    let mut peers = Peers::load(here)?;
    match action {
        PeersAction::Add { ticket } => {
            let key = almanac_node::net::parse_addr(&ticket)?.id;
            peers.known(key.as_bytes()).addr = Some(ticket);
        }
        PeersAction::Rm { key } => {
            let before = peers.list.len();
            peers.list.retain(|k| !k.key.starts_with(key.trim()));
            anyhow::ensure!(peers.list.len() < before, "there's no peer {key} added");
        }
    }
    peers.save(here)
}

fn show(peer: &Peer, id: EntryId) -> anyhow::Result<()> {
    let ledger = peer.ledger()?;
    let env = ledger.env();
    let versions: Vec<serde_json::Value> = (env.history(id)?.into_iter())
        .map(|stored| {
            let entry = &stored.entry;
            serde_json::json!({
                "key": to_hex(&entry.version_key()),
                "version": entry.version.to_string(),
                "published": entry.version.secs(),
                "author": entry.author.to_hex(),
                "from": stored.from.to_hex(),
                "stored_at": stored.stored_at,
                "deleted": entry.void,
                "kind": entry.kind,
                "values": values_to_json(&entry.values),
            })
        })
        .collect();
    if versions.is_empty() {
        return Err(anyhow!("entry {id} not found"));
    }
    if let Some(failure) = env.failure(id)? {
        writeln!(std::io::stderr(), "the state module rejects it: {failure}")?;
    }
    write!(std::io::stdout(), "{}", serde_yaml::to_string(&versions)?)?;
    Ok(())
}

fn edit(
    env: &mut RunEnvironment<MdbxStore>,
    id: Vec<EntryId>,
    last: usize,
    since: Option<u64>,
    format: Format,
) -> anyhow::Result<ApplyReport> {
    let query = if !id.is_empty() {
        Query::ByIds(id)
    } else {
        Query::ByTime {
            since,
            until: None,
            limit: Some(last),
        }
    };
    let entries: Vec<EditableEntry> = env.entries(query)?.into_iter().map(Into::into).collect();
    let edited: Vec<EditableEntry> = format.read(&edit::edit(format.write(&entries)?)?)?;
    let mut stderr = std::io::stderr();
    let mut report = ApplyReport::default();
    for orig in &entries {
        let id: EntryId = orig.id.parse()?;
        match edited.iter().find(|e| e.id == orig.id) {
            // this equality check ignores the is_atomic field
            Some(changed) if changed != orig => {
                let mut changed = changed.clone();
                changed.is_atomic = orig.is_atomic.clone();
                let (when, until, kind, values) = changed.to_parts();
                if when == orig.when {
                    let edit;
                    (edit, report) = env.edit(id, until, kind, values)?;
                    writeln!(stderr, "edited entry:{id}, now version {}", edit.version)?;
                } else {
                    // the id says when it happened: another time is another entry
                    let (replacement, _) = env.add_with_report(kind, values, Some(when), until)?;
                    report = env.delete(id)?;
                    writeln!(stderr, "replaced entry:{id} with {}", replacement.id)?;
                }
            }
            Some(_) => {}
            None => {
                report = env.delete(id)?;
                writeln!(stderr, "deleted entry:{id}")?;
            }
        }
    }
    Ok(report)
}

fn report(
    peer: &Peer,
    name: String,
    params: Vec<String>,
    out: Option<PathBuf>,
) -> anyhow::Result<()> {
    let ledger = peer.ledger()?;
    let host = almanac::ReportHost::new()?;
    let wanted = reports::params(&host, ledger.clone(), &name)
        .ok_or_else(|| anyhow!("the ledger has no report called {name}"))??;
    let mut given = Params::default();
    for param in &params {
        let (param, value) = param
            .split_once('=')
            .ok_or_else(|| anyhow!("say parameters as name=value: {param}"))?;
        given.set(param, value);
    }
    let mut stderr = std::io::stderr();
    if params.is_empty() && !wanted.is_empty() {
        writeln!(stderr, "{name} takes:")?;
        for param in &wanted {
            let choices: Vec<&str> = param.choices.iter().map(|c| c.value.as_str()).collect();
            writeln!(
                stderr,
                "  {}: {}, {:?}{}{}{}",
                param.name,
                param.shown(),
                param.kind,
                if param.required { ", required" } else { "" },
                param
                    .default
                    .as_ref()
                    .map(|d| format!(", {d} if it's not given"))
                    .unwrap_or_default(),
                if choices.is_empty() {
                    String::new()
                } else {
                    format!(", one of {}", choices.join(" "))
                },
            )?;
        }
        if !given.missing(&wanted).is_empty() {
            return Ok(());
        }
    }
    let file = reports::run(&host, ledger, &name, &given)
        .ok_or_else(|| anyhow!("the ledger has no report called {name}"))??;
    writeln!(stderr, "{} ({})", file.name, file.content_type)?;
    match out {
        Some(out) => {
            let out = if out.is_dir() {
                out.join(file.safe_name())
            } else {
                out
            };
            std::fs::write(&out, &file.body)?;
            writeln!(stderr, "saved as {}", out.display())?;
        }
        None => std::io::stdout().write_all(&file.body)?,
    }
    Ok(())
}

pub fn print_report(report: &ApplyReport) -> anyhow::Result<()> {
    let mut stderr = std::io::stderr();
    if report.applied > 0 {
        writeln!(stderr, "applied {}", entries(report.applied))?;
    }
    for (id, err) in &report.failed {
        writeln!(stderr, "  entry {id} is rejected: {err}")?;
    }
    if let Some((id, why)) = &report.halted {
        writeln!(stderr, "  the state module halted right before entry {id}: {why}")?;
    }
    Ok(())
}

fn entries(n: usize) -> String {
    match n {
        1 => "1 entry".into(),
        n => format!("{n} entries"),
    }
}

fn ago(secs: u64) -> String {
    let elapsed = almanac::now_secs().saturating_sub(secs);
    match elapsed {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", elapsed / 60),
        3600..86400 => format!("{}h ago", elapsed / 3600),
        _ => format!("{}d ago", elapsed / 86400),
    }
}

/// `key=value`, the value as JSON, or else as text.
fn parse_value(s: &str) -> anyhow::Result<(String, rmpv::Value)> {
    let (key, value) = s
        .split_once('=')
        .ok_or_else(|| anyhow!("say values as key=value: {s}"))?;
    let json = serde_json::from_str(value).unwrap_or_else(|_| serde_json::Value::from(value));
    Ok((key.to_string(), rmp_json::json_value_to_rmp_value(&json)))
}

/// Seconds since the unix epoch, or a date or time, here.
fn parse_time(s: &str) -> anyhow::Result<u64> {
    use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone};
    let s = s.trim();
    if let Ok(secs) = s.parse() {
        return Ok(secs);
    }
    if let Ok(time) = DateTime::parse_from_rfc3339(s) {
        return Ok(time.timestamp().try_into()?);
    }
    let formats = ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M"];
    let naive = (formats.iter())
        .find_map(|f| NaiveDateTime::parse_from_str(s, f).ok())
        .or_else(|| {
            let date = NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()?;
            date.and_hms_opt(0, 0, 0)
        })
        .ok_or_else(|| anyhow!("not a time: {s} (say it as 2026-12-18, 2026-12-18 09:30, or in seconds)"))?;
    let time = (Local.from_local_datetime(&naive).earliest())
        .ok_or_else(|| anyhow!("{s} doesn't happen here"))?;
    Ok(time.timestamp().try_into()?)
}
