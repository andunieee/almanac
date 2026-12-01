use anyhow::anyhow;
use clap::{Parser, Subcommand};
use mimalloc::MiMalloc;
use ribolita::{ApplyReport, MdbxStore, ProgramId, Query, RunEnvironment};
use ribolita_common::{
    entry::{EntryId, from_hex, to_hex, values_to_json},
    rmp_json,
};
use std::io::Write;

mod editable_entry;
mod ui;
use crate::editable_entry::EditableEntry;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

#[derive(Parser)]
#[command(name = "ribolita")]
#[command(about = "cli for ribolita")]
struct Cli {
    #[command(subcommand)]
    command: Commands,

    #[arg(long, default_value = "./data")]
    dir: std::path::PathBuf,

    /// the program (.wasm); when it's another one than last time, the state is rebuilt with it
    #[arg(long)]
    filename: String,
}

#[derive(Subcommand)]
enum Commands {
    Entry {
        /// when the event happened, in seconds since the unix epoch (default: now)
        #[arg(long)]
        when: Option<u64>,

        /// kind of the entry
        #[arg(long, required = true, short = 'k')]
        kind: String,

        /// key-value pairs for entry data (format: key=value)
        #[arg(long = "data", short = 'd', value_parser = parse_key_val)]
        data: Vec<(String, rmpv::Value)>,
    },
    State {
        /// optional path like "field.index.field.field"
        path: Option<String>,
    },
    Entries {
        /// select entries by id
        #[arg(long)]
        id: Vec<EntryId>,

        /// select entries that happened since a timestamp (seconds)
        #[arg(long)]
        since: Option<u64>,

        /// get the last n entries
        #[arg(long)]
        last: Option<usize>,

        /// format: yaml, json or toml
        #[arg(long, default_value = "yaml")]
        format: String,

        /// open the entries in a text editor and save the changes; entries removed from the
        /// list are deleted
        #[arg(long)]
        edit: bool,
    },
    /// every version of an entry, oldest first: who made it, and who it came from
    History { id: EntryId },
    /// make an older version of an entry (by its key, from `history`) the entry again
    Revert { id: EntryId, key: String },
    /// apply entries that were stored but not applied yet
    CatchUp,
    /// run the program's UI in the terminal: its elements are printed, and commands read from
    /// stdin act on them
    Ui,
    /// rebuild the state from scratch by running every entry through the program again
    Replay,
    /// print the id of the program, which peers sync it by, or make the entries another
    /// program's (e.g. a device's) to sync with peers that have that one
    Id { set: Option<ProgramId> },
    /// sync the entries with a peer (another device, or a server) that has the same program
    /// (see `id`), over iroh, once
    Sync {
        /// the peer's iroh node id, or a ticket
        #[arg(long)]
        peer: String,
        /// for servers: the program's api key
        #[arg(long)]
        token: Option<String>,
        /// give up after this many seconds
        #[arg(long, default_value_t = 60)]
        timeout: u64,
    },
}

type Env = RunEnvironment<MdbxStore>;

fn load_env(cli: &Cli) -> anyhow::Result<(Env, Vec<u8>)> {
    let wasm = std::fs::read(&cli.filename)?;
    let secret = ribolita_node::net::load_or_create_secret(&cli.dir)?;
    let peer = ribolita_node::net::prefix_of(&secret.public());
    Ok((RunEnvironment::new(&cli.dir, &wasm, peer)?, wasm))
}

fn print_report(report: &ApplyReport) -> anyhow::Result<()> {
    writeln!(std::io::stderr(), "applied {} entries", report.applied)?;
    for (id, err) in &report.failed {
        writeln!(std::io::stderr(), "  entry {id} was rejected: {err}")?;
    }
    Ok(())
}

fn parse_key_val(s: &str) -> Result<(String, rmpv::Value), anyhow::Error> {
    let parts: Vec<&str> = s.splitn(2, '=').collect();
    if parts.len() != 2 {
        return Err(anyhow!("invalid key=value format: {}", s));
    }

    let jval: serde_json::Value = serde_json::from_str(parts[1])?;
    let mpval = rmp_json::json_value_to_rmp_value(&jval);
    Ok((parts[0].to_string(), mpval))
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let (mut env, wasm) = load_env(&cli)?;

    match cli.command {
        Commands::Entry { when, kind, data } => {
            let (entry, report) = env.add_with_report(kind, data, when)?;
            writeln!(std::io::stderr(), "added entry:{}", entry.id)?;
            for (id, err) in &report.failed {
                writeln!(std::io::stderr(), "  entry {id} is now rejected: {err}")?;
            }
        }
        Commands::CatchUp => print_report(&env.catch_up()?)?,
        Commands::Ui => ui::run(&mut env)?,
        Commands::Sync {
            peer,
            token,
            timeout,
        } => {
            use ribolita_node::net;
            let secret = net::load_or_create_secret(&cli.dir)?;
            let program = env.program_id();
            let info = net::ProgramInfo {
                id: program,
                module: env.module_hash(),
                name: cli.filename.clone(),
                size: wasm.len() as u64,
            };
            let host = net::SingleProgram {
                info,
                wasm: std::sync::Arc::new(wasm),
                env: std::sync::Arc::new(std::sync::Mutex::new(env)),
            };
            let (node, events) = net::spawn(host, secret, net::Options::default());
            let tokens: Vec<(ProgramId, String)> =
                token.map(|t| (program, t)).into_iter().collect();
            node.cmd_tx
                .send(net::Cmd::Connect {
                    peer,
                    tokens: tokens.clone(),
                })
                .map_err(|_| anyhow!("sync node stopped"))?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout);
            loop {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                match events.recv_timeout(left) {
                    Ok(net::Event::Synced {
                        program: synced,
                        received,
                        sent,
                        report,
                        ..
                    }) if synced == program => {
                        writeln!(std::io::stderr(), "synced: {received} in, {sent} out")?;
                        print_report(&report)?;
                        break;
                    }
                    Ok(net::Event::Catalog { programs, .. })
                        if tokens.is_empty() && !programs.iter().any(|p| p.id == program) =>
                    {
                        return Err(anyhow!(
                            "the peer doesn't have this program ({})",
                            program.short()
                        ));
                    }
                    Ok(net::Event::Unreachable { error, .. }) => return Err(anyhow!(error)),
                    Ok(net::Event::Error(err)) => return Err(anyhow!(err)),
                    Ok(_) => {}
                    Err(_) => return Err(anyhow!("timed out")),
                }
            }
            return Ok(());
        }
        Commands::History { id } => {
            let versions: Vec<serde_json::Value> = env
                .history(id)?
                .into_iter()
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
                writeln!(std::io::stderr(), "the program rejects it: {failure}")?;
            }
            writeln!(std::io::stdout(), "{}", serde_yaml::to_string(&versions)?)?;
        }
        Commands::Revert { id, key } => {
            let key = from_hex(&key).ok_or_else(|| anyhow!("invalid version key"))?;
            let (entry, report) = env.revert(id, &key)?;
            print_report(&report)?;
            writeln!(
                std::io::stderr(),
                "entry:{id} is version {} now",
                entry.version
            )?;
        }
        Commands::Replay => print_report(&env.replay()?)?,
        Commands::Id { set: Some(id) } => env.set_program_id(id)?,
        Commands::Id { set: None } => writeln!(std::io::stdout(), "{}", env.program_id())?,
        Commands::State { path } => {
            let json_value = env.state_json(path.as_deref().unwrap_or(""))?;
            writeln!(
                std::io::stdout(),
                "{}",
                serde_json::to_string_pretty(&json_value).unwrap()
            )?;
        }
        Commands::Entries {
            id,
            since,
            last,
            format,
            edit,
        } => {
            let query = if !id.is_empty() {
                Query::ByIds(id)
            } else {
                Query::ByTime {
                    since,
                    until: None,
                    limit: last,
                }
            };
            let entries = env.entries(query)?;

            // serialize the entries in a format that can be edited as text
            let editable_entries: Vec<EditableEntry> =
                entries.into_iter().map(|e| e.into()).collect();
            let serialized = match format.as_str() {
                "toml" => toml::to_string_pretty(&editable_entries).map_err(|e| anyhow!(e))?,
                "yaml" => serde_yaml::to_string(&editable_entries).map_err(|e| anyhow!(e))?,
                _ => serde_json::to_string_pretty(&editable_entries).map_err(|e| anyhow!(e))?,
            };

            if !edit {
                writeln!(std::io::stdout(), "{}", serialized)?;
                return Ok(());
            }

            // open up an editor so they can be edited, then parse back the edited ones
            let edited = edit::edit(serialized)?;
            let edited_entries: Vec<EditableEntry> = match format.as_str() {
                "toml" => toml::from_str(&edited).map_err(|e| anyhow!(e))?,
                "yaml" => serde_yaml::from_str(&edited).map_err(|e| anyhow!(e))?,
                _ => serde_json::from_str(&edited).map_err(|e| anyhow!(e))?,
            };

            for orig in &editable_entries {
                let id: EntryId = orig.id.parse()?;
                match edited_entries.iter().find(|e| e.id == orig.id) {
                    // this equality check ignores the is_atomic field
                    Some(changed) if changed != orig => {
                        let mut changed = changed.clone();
                        changed.is_atomic = orig.is_atomic.clone();
                        let (when, kind, values) = changed.to_parts();
                        if when == orig.when {
                            let (edit, report) = env.edit(id, kind, values)?;
                            print_report(&report)?;
                            writeln!(
                                std::io::stderr(),
                                "edited entry:{id}, now version {}",
                                edit.version
                            )?;
                        } else {
                            // the id says when it happened: another time is another entry
                            let (replacement, report) =
                                env.add_with_report(kind, values, Some(when))?;
                            print_report(&report)?;
                            print_report(&env.delete(id)?)?;
                            writeln!(
                                std::io::stderr(),
                                "replaced entry:{id} with {}",
                                replacement.id
                            )?;
                        }
                    }
                    Some(_) => {}
                    None => {
                        print_report(&env.delete(id)?)?;
                        writeln!(std::io::stderr(), "deleted entry:{id}")?;
                    }
                }
            }
        }
    }

    Ok(())
}
