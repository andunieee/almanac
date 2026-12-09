use anyhow::anyhow;
use clap::{Parser, Subcommand};
use mimalloc::MiMalloc;
use rigatonn::{
    ApplyReport, Config, LedgerId, MdbxStore, Member, ModuleHash, Modules, ProgramId, Query, Rule,
};
use rigatonn_common::{
    entry::{EntryId, from_hex, to_hex, values_to_json},
    rmp_json,
};
use rigatonn_node::{Library, net};
use std::io::Write;

mod editable_entry;
mod ui;
use crate::editable_entry::EditableEntry;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

#[derive(Parser)]
#[command(name = "rigatonn")]
#[command(about = "cli for rigatonn")]
struct Cli {
    #[command(subcommand)]
    command: Commands,

    /// where this peer keeps its key and its ledgers
    #[arg(long, default_value = "./data")]
    dir: std::path::PathBuf,

    /// the ledger to act on; there's no need to say when there's only one
    #[arg(long)]
    ledger: Option<LedgerId>,

    /// which of the ledger's programs to act through, and read the state of, by id or name;
    /// its first one if it's not given
    #[arg(long)]
    program: Option<String>,

    /// a program (.wasm): founds a ledger running it if there's none yet. As the ledger's
    /// leader, adds it to the ledger if it has no program `--program` names (under that name),
    /// and if that program runs another build, runs this one from then on (its state is rebuilt
    /// with it)
    #[arg(long)]
    filename: Option<String>,

    /// what this peer goes by among the others; the host's name if it's not given
    #[arg(long)]
    name: Option<String>,
}

impl Cli {
    fn name(&self) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| gethostname::gethostname().to_string_lossy().into_owned())
    }
}

#[derive(Subcommand)]
enum Commands {
    Entry {
        /// when the event happened, in seconds since the unix epoch (default: now)
        #[arg(long)]
        when: Option<u64>,

        /// when it happened by, if it isn't known to the second: it happened sometime from
        /// `when` until this, in seconds since the unix epoch
        #[arg(long)]
        until: Option<u64>,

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
    /// rebuild the states from scratch by running every entry through the programs again
    Replay,
    /// print the ledger's id, which its members sync it by, and this peer's
    Id,
    /// print the ledger's config: its leader, members, rule and programs
    Config,
    /// as the ledger's leader: take the program `--program` names out, with its state
    RemoveProgram,
    /// as the ledger's leader: change the CEL expression that says who may write what
    Rule { rule: String },
    /// as the ledger's leader: make a peer (by its node id) a member, which syncs it
    Member {
        key: String,
        #[arg(default_value = "")]
        name: String,
    },
    /// sync the ledger with a peer (another device, or a server) that's a member of it, over
    /// iroh, once
    Sync {
        /// the peer's iroh node id, or a ticket
        #[arg(long)]
        peer: String,
        /// give up after this many seconds
        #[arg(long, default_value_t = 60)]
        timeout: u64,
    },
    /// join a ledger a peer shares with this one (`--ledger`, or the first it shares), and sync
    /// it, once
    Join {
        /// the peer's iroh node id, or a ticket
        #[arg(long)]
        peer: String,
        /// give up after this many seconds
        #[arg(long, default_value_t = 60)]
        timeout: u64,
    },
}

type Lib = Library<MdbxStore>;

/// Opens the library, founding a ledger with `--filename` if there's none yet, and runs the
/// program given on the ledger asked for, if this peer leads it.
fn load(cli: &Cli) -> anyhow::Result<(std::sync::Arc<Lib>, iroh::SecretKey)> {
    let secret = net::load_or_create_secret(&cli.dir)?;
    let (library, problems) = Library::open(&cli.dir.join("ledgers"), net::author_of(&secret))?;
    for problem in problems {
        writeln!(std::io::stderr(), "{problem}")?;
    }
    let wasm = cli.filename.as_ref().map(std::fs::read).transpose()?;
    // named after the program's file, e.g. `counter` for `example_counter.wasm`
    let file_name = || {
        let name = cli
            .filename
            .as_deref()
            .and_then(|f| std::path::Path::new(f).file_stem())
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        name.strip_prefix("example_").unwrap_or(&name).to_string()
    };
    if let Some(wasm) = &wasm
        && library.list().is_empty()
        && !matches!(cli.command, Commands::Join { .. })
    {
        let program = cli.program.clone().unwrap_or_else(file_name);
        let programs = vec![(program.clone(), wasm.clone())];
        let ledger = library.found(&file_name(), &cli.name(), programs)?;
        writeln!(std::io::stderr(), "founded ledger {}", ledger.id)?;
    } else if let Some(wasm) = wasm
        && let Ok(ledger) = pick(cli, &library)
    {
        let config = ledger.config();
        let leads = ledger.env().leads();
        match program_of(&config, cli.program.as_deref()) {
            Ok(program) if config.program(&program).unwrap().module != ModuleHash::of(&wasm) => {
                anyhow::ensure!(
                    leads,
                    "the program runs another build, which only the ledger's leader changes"
                );
                print_report(&library.update_program(&ledger.id, &program, wasm)?)?;
            }
            Ok(_) => {}
            Err(_) => {
                anyhow::ensure!(leads, "only the ledger's leader adds programs");
                let name = cli.program.clone().unwrap_or_else(file_name);
                let (program, report) = library.add_program(&ledger.id, &name, wasm)?;
                writeln!(std::io::stderr(), "added program {name} ({program})")?;
                print_report(&report)?;
            }
        }
    }
    Ok((std::sync::Arc::new(library), secret))
}

/// One of a ledger's programs, by its id or its name; its first one if none is given.
fn program_of(config: &Config, program: Option<&str>) -> anyhow::Result<ProgramId> {
    let found = match program {
        None => config.programs.first(),
        Some(program) => config
            .programs
            .iter()
            .find(|p| p.id.to_hex() == program || p.name == program),
    };
    found
        .map(|p| p.id)
        .ok_or_else(|| anyhow!("the ledger has no such program"))
}

/// The ledger asked for, or the only one.
fn pick(
    cli: &Cli,
    library: &Lib,
) -> anyhow::Result<std::sync::Arc<rigatonn_node::Ledger<MdbxStore>>> {
    match cli.ledger {
        Some(id) => library
            .get(&id)
            .ok_or_else(|| anyhow!("there's no ledger {id} here")),
        None => match library.list().as_slice() {
            [only] => Ok(only.clone()),
            [] => Err(anyhow!(
                "there's no ledger here: give a program with --filename"
            )),
            _ => Err(anyhow!(
                "there are several ledgers here: pick one with --ledger"
            )),
        },
    }
}

/// Runs a node until `ledger` (or the first one the peer shares) synced with `peer` (its node
/// id or ticket), joining it if it isn't here, or `timeout` seconds passed. Other members it
/// syncs with on the way don't count.
fn sync_once(
    library: std::sync::Arc<Lib>,
    secret: iroh::SecretKey,
    name: String,
    peer: String,
    mut ledger: Option<LedgerId>,
    timeout: u64,
) -> anyhow::Result<()> {
    let options = net::Options {
        name,
        mdns: false,
        ble: false,
    };
    let target = net::parse_addr(&peer)?.id;
    let (node, events) = net::spawn(library.clone(), secret, options);
    // the version of the ledger's config the peer has, which this one follows first
    let mut theirs = 0;
    let ours = |id: &LedgerId| library.get(id).map_or(0, |l| l.config().version);
    node.cmd_tx
        .send(net::Cmd::Connect { peer })
        .map_err(|_| anyhow!("sync node stopped"))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match events.recv_timeout(left) {
            Ok(net::Event::Synced {
                peer,
                ledger: synced,
                received,
                sent,
                report,
            }) if peer == target && ledger == Some(synced) && ours(&synced) >= theirs => {
                writeln!(
                    std::io::stderr(),
                    "synced {}: {received} in, {sent} out",
                    synced.short()
                )?;
                return print_report(&report);
            }
            Ok(net::Event::Catalog { catalog, peer }) if peer == target => {
                let shared = match ledger {
                    Some(id) => catalog.ledgers.iter().find(|l| l.id == id),
                    None => catalog.ledgers.first(),
                };
                let Some(shared) = shared else {
                    // a member that doesn't have it yet joins it from this peer, then syncs it
                    let joining = ledger
                        .and_then(|id| library.get(&id))
                        .is_some_and(|l| l.config().is_member(peer.as_bytes()));
                    if joining {
                        writeln!(std::io::stderr(), "waiting for {} to join", catalog.name)?;
                        continue;
                    }
                    return Err(anyhow!("{peer} doesn't share that ledger with this peer"));
                };
                writeln!(
                    std::io::stderr(),
                    "{} ({peer}) shares {} ({})",
                    catalog.name,
                    shared.name,
                    shared.id
                )?;
                ledger = Some(shared.id);
                theirs = shared.version;
                let ledger = shared.id;
                node.cmd_tx.send(net::Cmd::Fetch { peer, ledger }).ok();
            }
            Ok(net::Event::Fetched {
                peer,
                result: Err(err),
                ..
            }) if peer == target => {
                if !err.contains("here already") {
                    return Err(anyhow!(err));
                }
            }
            Ok(net::Event::Unreachable { peer, error }) if peer == target => {
                return Err(anyhow!(error));
            }
            Ok(net::Event::Error(err)) => writeln!(std::io::stderr(), "{err}")?,
            Ok(_) => {}
            Err(_) => return Err(anyhow!("timed out")),
        }
    }
}

fn print_report(report: &ApplyReport) -> anyhow::Result<()> {
    writeln!(std::io::stderr(), "applied {} entries", report.applied)?;
    for (id, err) in &report.failed {
        writeln!(std::io::stderr(), "  entry {id} was rejected: {err}")?;
    }
    for (program, id, why) in &report.halted {
        writeln!(
            std::io::stderr(),
            "  program {} halted right before entry {id}: {why}",
            program.short()
        )?;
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
    let (library, secret) = load(&cli)?;
    match &cli.command {
        Commands::Join { peer, timeout } => {
            return sync_once(
                library,
                secret,
                cli.name(),
                peer.clone(),
                cli.ledger,
                *timeout,
            );
        }
        Commands::Sync { peer, timeout } => {
            let ledger = pick(&cli, &library)?.id;
            return sync_once(
                library,
                secret,
                cli.name(),
                peer.clone(),
                Some(ledger),
                *timeout,
            );
        }
        _ => {}
    }
    if let Commands::Id = cli.command {
        writeln!(std::io::stdout(), "peer {}", secret.public())?;
        if let Ok(ledger) = pick(&cli, &library) {
            writeln!(std::io::stdout(), "ledger {}", ledger.id)?;
        }
        return Ok(());
    }
    let ledger = pick(&cli, &library)?;
    match cli.command {
        Commands::Rule { rule } => {
            Rule::check(&rule).map_err(|e| anyhow!("the rule doesn't compile: {e}"))?;
            print_report(&library.reconfigure(&ledger.id, |c| c.rule = rule, Modules::new())?)?;
            return Ok(());
        }
        Commands::Member { key, name } => {
            let key: iroh::PublicKey = key.parse()?;
            let key = *key.as_bytes();
            let add = |c: &mut Config| c.members.push(Member { key, name });
            library.reconfigure(&ledger.id, add, Modules::new())?;
            return Ok(());
        }
        Commands::RemoveProgram => {
            let program = cli
                .program
                .as_deref()
                .ok_or_else(|| anyhow!("which program? name it with --program"))?;
            let program = program_of(&ledger.config(), Some(program))?;
            library.remove_program(&ledger.id, &program)?;
            return Ok(());
        }
        _ => {}
    }
    let program = program_of(&ledger.config(), cli.program.as_deref())?;
    let mut env = ledger.env();

    match cli.command {
        Commands::Entry {
            when,
            until,
            kind,
            data,
        } => {
            let (entry, report) = env.add_with_report(&program, kind, data, when, until)?;
            writeln!(std::io::stderr(), "added entry:{}", entry.id)?;
            for (id, err) in &report.failed {
                writeln!(std::io::stderr(), "  entry {id} is now rejected: {err}")?;
            }
        }
        Commands::CatchUp => print_report(&env.catch_up()?)?,
        Commands::Ui => ui::run(&mut env, &program)?,
        Commands::Id
        | Commands::Sync { .. }
        | Commands::Join { .. }
        | Commands::Rule { .. }
        | Commands::Member { .. }
        | Commands::RemoveProgram => unreachable!(),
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
            for (by, failure) in env.failures(id)? {
                let name = env.config().program(&by).map_or("", |p| p.name.as_str());
                writeln!(std::io::stderr(), "{name} rejects it: {failure}")?;
            }
            writeln!(std::io::stdout(), "{}", serde_yaml::to_string(&versions)?)?;
        }
        Commands::Revert { id, key } => {
            let key = from_hex(&key).ok_or_else(|| anyhow!("invalid version key"))?;
            let (entry, report) = env.revert(&program, id, &key)?;
            print_report(&report)?;
            writeln!(
                std::io::stderr(),
                "entry:{id} is version {} now",
                entry.version
            )?;
        }
        Commands::Replay => print_report(&env.replay()?)?,
        Commands::Config => {
            let config = env.config();
            let key = |k: &[u8; 32]| to_hex(k);
            let config = serde_json::json!({
                "ledger": config.ledger.to_hex(),
                "version": config.version,
                "name": config.name,
                "leader": key(&config.leader),
                "programs": config.programs.iter().map(|p| serde_json::json!({
                    "id": p.id.to_hex(),
                    "name": p.name,
                    "module": p.module.to_hex(),
                })).collect::<Vec<_>>(),
                "members": config.members.iter().map(|m| serde_json::json!({
                    "key": key(&m.key),
                    "name": m.name,
                })).collect::<Vec<_>>(),
                "rule": config.rule,
            });
            writeln!(std::io::stdout(), "{}", serde_yaml::to_string(&config)?)?;
        }
        Commands::State { path } => {
            let json_value = env.state_json(&program, path.as_deref().unwrap_or(""))?;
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
                        let (when, until, kind, values) = changed.to_parts();
                        if when == orig.when {
                            let (edit, report) = env.edit(&program, id, until, kind, values)?;
                            print_report(&report)?;
                            writeln!(
                                std::io::stderr(),
                                "edited entry:{id}, now version {}",
                                edit.version
                            )?;
                        } else {
                            // the id says when it happened: another time is another entry
                            let (replacement, report) =
                                env.add_with_report(&program, kind, values, Some(when), until)?;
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
