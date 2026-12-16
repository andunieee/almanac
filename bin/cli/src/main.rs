use anyhow::anyhow;
use clap::{Parser, Subcommand};
use mimalloc::MiMalloc;
use rigatonn::{ApplyReport, LedgerId, MdbxStore, ModuleHash, Modules, Query, Role, Rule};
use rigatonn_common::report::Params;
use rigatonn_common::{
    entry::{EntryId, from_hex, to_hex, values_to_json},
    rmp_json,
};
use rigatonn_node::{Library, net, reports};
use rigatonn_write::project;
use std::io::Write;

mod editable_entry;
mod text_view;
mod view;
use crate::editable_entry::EditableEntry;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

#[derive(Parser)]
#[command(name = "rig")]
#[command(about = "Rigatonn's command line peer")]
struct Cli {
    #[command(subcommand)]
    command: Commands,

    /// where this peer keeps its key and its ledgers
    #[arg(long, default_value = "./data")]
    dir: std::path::PathBuf,

    /// the ledger to act on; there's no need to say when there's only one
    #[arg(long)]
    ledger: Option<LedgerId>,

    /// a state module (.wasm): founds a ledger running it if there's none yet. As the ledger's
    /// leader, if the ledger runs another build, runs this one from then on (its state is
    /// rebuilt with it)
    #[arg(long)]
    filename: Option<String>,

    /// what this peer goes by among the others; the host's name if it's not given
    #[arg(long)]
    name: Option<String>,
}

impl Cli {
    fn name(&self) -> String {
        self.name.clone().unwrap_or_else(|| {
            rigatonn_common::default_name(&gethostname::gethostname().to_string_lossy(), "rig")
        })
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
    /// run one of the ledger's views in the terminal (its first, if it's not named): its
    /// elements are printed, and commands read from stdin act on them
    View { name: Option<String> },
    /// make the file one of the ledger's reports makes, and print it (or save it with
    /// `--out`); without parameters, say which it takes
    Report {
        name: String,
        /// the parameters' values, like `month=2026-12 format=csv`
        params: Vec<String>,
        /// where to save the file: a directory keeps the report's name for it
        #[arg(long, short)]
        out: Option<std::path::PathBuf>,
    },
    /// rebuild the state from scratch by running every entry through the state module again
    Replay,
    /// print the ledger's id, which its members sync it by, and this peer's
    Id,
    /// print the ledger's config: its leader, members, rule, state module and other modules
    Config,
    /// as the ledger's leader: make a module (.wasm) its view called `name`, or take that view
    /// out if there's no file
    SetView { name: String, file: Option<String> },
    /// as the ledger's leader: make a module (.wasm) its report called `name`, or take that
    /// report out if there's no file
    SetReport { name: String, file: Option<String> },
    /// as the ledger's leader: make a module (.wasm) its schema, or take it out if there's no
    /// file
    SetSchema { file: Option<String> },
    /// as the ledger's leader: change the CEL expression that says who may write what
    Rule { rule: String },
    /// as the ledger's leader: print an invite to it, used once, which makes the device that
    /// uses it a member (this peer's node must run, `rig node`, for it to be used)
    Invite,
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
    /// make a directory a new ledger's, to edit and `push`: its programs (state.rs, schema.rs,
    /// view_<name>.rs and report_<name>.rs, any of which may be .wasm, built elsewhere instead),
    /// ledger.toml (its name and members), rule.cel (who may write what) and dictation.toml (the
    /// models the apps take dictation with)
    Init {
        dir: std::path::PathBuf,
        /// what the ledger's called (default: the directory's name)
        title: Option<String>,
    },
    /// write the ledger's programs and config in a directory (new, or empty), as `init` lays
    /// them out, to edit and `push`
    Export { dir: std::path::PathBuf },
    /// make a ledger what a directory (see `init`) says, compiling its sources: found it, if
    /// its ledger.toml has no id yet (which it then writes there), or else update it, as its
    /// leader
    Push {
        #[arg(default_value = ".")]
        dir: std::path::PathBuf,
        /// a wasm SDK to compile the sources with instead of the one this embeds (default:
        /// RIGATONN_WASM_SDK, if it's set)
        #[arg(long)]
        sdk: Option<std::path::PathBuf>,
    },
    /// as the ledger's leader: offer a member (by its node id) to lead it, which it does once it
    /// takes over; with no member, take the offer back
    OfferLead { key: Option<String> },
    /// take over the ledger, which its leader offers this peer to lead: this peer leads it from
    /// then on (sync it with the others for them to know)
    TakeOver,
    /// run this peer's node until it's stopped: it finds peers on the local network, connects to
    /// those given, and keeps the ledgers it holds in sync with every peer that's a member of
    /// them (an app, among others), joining those they share with it
    Node {
        /// a peer to connect to (its iroh node id, or a ticket), as many times as there are
        #[arg(long)]
        peer: Vec<String>,
    },
    /// become a member of a ledger with an invite its leader made, join it, and sync it, once
    Join {
        invite: rigatonn_node::Invite,
        /// give up after this many seconds
        #[arg(long, default_value_t = 60)]
        timeout: u64,
    },
}

type Lib = Library<MdbxStore>;

/// Opens the library, founding a ledger with `--filename` if there's none yet, and runs the
/// state module given on the ledger asked for, if this peer leads it.
fn load(cli: &Cli) -> anyhow::Result<(std::sync::Arc<Lib>, iroh::SecretKey)> {
    let secret = net::load_or_create_secret(&cli.dir)?;
    let (library, problems) = Library::open(&cli.dir.join("ledgers"), net::author_of(&secret))?;
    for problem in problems {
        writeln!(std::io::stderr(), "{problem}")?;
    }
    let wasm = cli.filename.as_ref().map(std::fs::read).transpose()?;
    // named after the state module's file, e.g. `counter` for `state_counter.wasm`
    let file_name = || {
        let name = cli
            .filename
            .as_deref()
            .and_then(|f| std::path::Path::new(f).file_stem())
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        name.strip_prefix("state_").unwrap_or(&name).to_string()
    };
    if let Some(wasm) = &wasm
        && library.list().is_empty()
        && !matches!(cli.command, Commands::Join { .. })
    {
        let ledger = library.found(&file_name(), &cli.name(), wasm.clone())?;
        writeln!(std::io::stderr(), "founded ledger {}", ledger.id)?;
    } else if let Some(wasm) = wasm
        && let Ok(ledger) = pick(cli, &library)
        && ledger.config().state != ModuleHash::of(&wasm)
    {
        anyhow::ensure!(
            ledger.env().leads(),
            "the ledger runs another build, which only its leader changes"
        );
        print_report(&library.update_state(&ledger.id, wasm)?)?;
    }
    Ok((std::sync::Arc::new(library), secret))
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
                "there's no ledger here: give a state module with --filename"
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

/// Uses `invite`, joins its ledger from its leader, and syncs it once, or gives up after
/// `timeout` seconds.
fn join(
    library: std::sync::Arc<Lib>,
    secret: iroh::SecretKey,
    name: String,
    invite: rigatonn_node::Invite,
    timeout: u64,
) -> anyhow::Result<()> {
    let options = net::Options {
        name,
        mdns: true,
        ble: false,
    };
    let (leader, ledger) = (invite.leader, invite.ledger);
    let (node, events) = net::spawn(library, secret, options);
    node.cmd_tx
        .send(net::Cmd::Join { invite })
        .map_err(|_| anyhow!("sync node stopped"))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match events.recv_timeout(left) {
            Ok(net::Event::Fetched {
                ledger: fetched,
                result,
                ..
            }) if fetched == ledger => {
                result.map_err(|e| anyhow!(e))?;
                writeln!(std::io::stderr(), "joined {ledger}")?;
            }
            Ok(net::Event::Synced {
                peer,
                ledger: synced,
                received,
                sent,
                report,
            }) if peer == leader && synced == ledger => {
                writeln!(std::io::stderr(), "synced: {received} in, {sent} out")?;
                return print_report(&report);
            }
            Ok(net::Event::Error(err)) => writeln!(std::io::stderr(), "{err}")?,
            Ok(_) => {}
            Err(_) => return Err(anyhow!("timed out")),
        }
    }
}

/// Runs a node until it's stopped, connected to `peers`, saying what it syncs.
fn run_node(
    library: std::sync::Arc<Lib>,
    secret: iroh::SecretKey,
    name: String,
    peers: Vec<String>,
) -> anyhow::Result<()> {
    let options = net::Options {
        name,
        mdns: true,
        ble: false,
    };
    writeln!(std::io::stderr(), "peer {}", secret.public())?;
    for ledger in library.list() {
        writeln!(
            std::io::stderr(),
            "holding {} ({})",
            ledger.name(),
            ledger.id
        )?;
    }
    let (node, events) = net::spawn(library.clone(), secret, options);
    for peer in peers {
        node.cmd_tx
            .send(net::Cmd::Connect { peer })
            .map_err(|_| anyhow!("the node stopped"))?;
    }
    let mut err = std::io::stderr();
    for event in events {
        match event {
            net::Event::Catalog { peer, catalog } => {
                for ledger in catalog.ledgers.iter().filter(|l| !library.contains(&l.id)) {
                    let from = &catalog.name;
                    writeln!(err, "joining {} ({}) from {from}", ledger.name, ledger.id)?;
                    let ledger = ledger.id;
                    node.cmd_tx.send(net::Cmd::Fetch { peer, ledger }).ok();
                }
            }
            net::Event::PeerConnected(peer) => writeln!(err, "connected to {peer}")?,
            net::Event::PeerDisconnected(peer) => writeln!(err, "disconnected from {peer}")?,
            net::Event::Synced {
                peer,
                ledger,
                received,
                sent,
                report,
            } => {
                let ledger = ledger.short();
                writeln!(
                    err,
                    "synced {ledger} with {peer}: {received} in, {sent} out"
                )?;
                for (id, why) in &report.failed {
                    writeln!(err, "  entry {id} was rejected: {why}")?;
                }
            }
            net::Event::Followed { peer, ledger, .. } => {
                writeln!(err, "{} has a new config, from {peer}", ledger.short())?
            }
            net::Event::Fetched {
                peer,
                ledger,
                result,
            } => match result {
                Ok(()) => writeln!(err, "joined {} from {peer}", ledger.short())?,
                Err(why) => writeln!(err, "joining {} from {peer}: {why}", ledger.short())?,
            },
            net::Event::Unreachable { peer, error } => {
                writeln!(err, "{peer} is unreachable: {error}")?
            }
            net::Event::Error(why) => writeln!(err, "{why}")?,
            _ => {}
        }
    }
    Ok(())
}

fn print_report(report: &ApplyReport) -> anyhow::Result<()> {
    writeln!(std::io::stderr(), "applied {} entries", report.applied)?;
    for (id, err) in &report.failed {
        writeln!(std::io::stderr(), "  entry {id} was rejected: {err}")?;
    }
    if let Some((id, why)) = &report.halted {
        writeln!(
            std::io::stderr(),
            "  the state module halted right before entry {id}: {why}"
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
    if let Commands::Init { dir, title } = &cli.command {
        let title = title.clone().unwrap_or_else(|| {
            let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.clone());
            dir.file_name()
                .map_or("ledger".into(), |n| n.to_string_lossy().into_owned())
        });
        project::write_dir(dir, &project::starting(&title))?;
        writeln!(
            std::io::stderr(),
            "{} is a new ledger's, called {title}: edit its files, and `push` it",
            dir.display()
        )?;
        return Ok(());
    }
    let (library, secret) = load(&cli)?;
    match &cli.command {
        Commands::Join { invite, timeout } => {
            return join(library, secret, cli.name(), invite.clone(), *timeout);
        }
        Commands::Invite => {
            let ledger = pick(&cli, &library)?.id;
            let nonce = library.invite(&ledger)?;
            let options = net::Options {
                name: cli.name(),
                mdns: false,
                ble: false,
            };
            let (node, _events) = net::spawn(library, secret, options);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let mut invite = node.invite(ledger, nonce);
            while invite.relay.is_none() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(200));
                invite = node.invite(ledger, nonce);
            }
            println!("{invite}");
            return Ok(());
        }
        Commands::Node { peer } => {
            return run_node(library, secret, cli.name(), peer.clone());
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
    if let Commands::Push { dir, sdk } = &cli.command {
        let sdk = sdk
            .clone()
            .or_else(|| std::env::var_os("RIGATONN_WASM_SDK").map(Into::into))
            // where the one this embeds is written out, once for every ledger
            .unwrap_or_else(|| {
                dirs::cache_dir()
                    .unwrap_or_else(std::env::temp_dir)
                    .join("rigatonn/wasm-sdk")
            });
        let files = project::read_dir(dir)?;
        let runtime = tokio::runtime::Runtime::new()?;
        let pushed = runtime
            .block_on(project::push(&library, &cli.name(), &files, &sdk))
            .map_err(anyhow::Error::msg)?;
        match pushed {
            project::Pushed::Founded(id, meta) => {
                // from now on, it updates it
                std::fs::write(dir.join(project::LEDGER_FILE), meta)?;
                writeln!(std::io::stderr(), "founded ledger {id}")?
            }
            project::Pushed::Updated(report) => print_report(&report)?,
            project::Pushed::Unchanged => writeln!(std::io::stderr(), "it's as it says already")?,
        }
        return Ok(());
    }
    if let Commands::Id = cli.command {
        writeln!(std::io::stdout(), "peer {}", secret.public())?;
        if let Ok(ledger) = pick(&cli, &library) {
            writeln!(std::io::stdout(), "ledger {}", ledger.id)?;
        }
        return Ok(());
    }
    let ledger = pick(&cli, &library)?;
    if let Commands::Export { dir } = &cli.command {
        let (files, missing) = project::export(&ledger);
        project::write_dir(dir, &files)?;
        for file in missing {
            writeln!(
                std::io::stderr(),
                "{file} isn't here yet: sync the ledger to have it"
            )?;
        }
        return Ok(());
    }
    match cli.command {
        Commands::Rule { rule } => {
            Rule::check(&rule).map_err(|e| anyhow!("the rule doesn't compile: {e}"))?;
            print_report(&library.reconfigure(&ledger.id, |c| c.rule = rule, Modules::new())?)?;
            return Ok(());
        }
        Commands::OfferLead { key } => {
            let to = match key {
                Some(key) => Some(*key.parse::<iroh::PublicKey>()?.as_bytes()),
                None => None,
            };
            library.reconfigure(&ledger.id, |c| c.offered_to = to, Modules::new())?;
            return Ok(());
        }
        Commands::TakeOver => {
            print_report(&library.take_over(&ledger.id)?)?;
            writeln!(
                std::io::stderr(),
                "this peer leads {} now: sync it with the others",
                ledger.id
            )?;
            return Ok(());
        }
        Commands::SetView { name, file } => {
            let wasm = file.map(std::fs::read).transpose()?;
            library.set_module(&ledger.id, &Role::View(name), wasm)?;
            return Ok(());
        }
        Commands::SetReport { name, file } => {
            let wasm = file.map(std::fs::read).transpose()?;
            library.set_module(&ledger.id, &Role::Report(name), wasm)?;
            return Ok(());
        }
        Commands::SetSchema { file } => {
            let wasm = file.map(std::fs::read).transpose()?;
            library.set_module(&ledger.id, &Role::Schema, wasm)?;
            return Ok(());
        }
        Commands::Report { name, params, out } => {
            let host = rigatonn::ReportHost::new()?;
            let wanted = reports::params(&host, ledger.clone(), &name)
                .ok_or_else(|| anyhow!("the ledger has no report called {name}"))??;
            let mut given = Params::default();
            for param in &params {
                let (param, value) = param
                    .split_once('=')
                    .ok_or_else(|| anyhow!("say parameters as name=value: {param}"))?;
                given.set(param, value);
            }
            if params.is_empty() && !wanted.is_empty() {
                let mut stderr = std::io::stderr();
                writeln!(stderr, "{name} takes:")?;
                for param in &wanted {
                    let choices: Vec<&str> =
                        param.choices.iter().map(|c| c.value.as_str()).collect();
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
            writeln!(std::io::stderr(), "{} ({})", file.name, file.content_type)?;
            match out {
                Some(out) => {
                    let out = if out.is_dir() {
                        out.join(file.safe_name())
                    } else {
                        out
                    };
                    std::fs::write(&out, &file.body)?;
                    writeln!(std::io::stderr(), "saved as {}", out.display())?;
                }
                None => std::io::stdout().write_all(&file.body)?,
            }
            return Ok(());
        }
        _ => {}
    }
    let mut env = ledger.env();

    match cli.command {
        Commands::Entry {
            when,
            until,
            kind,
            data,
        } => {
            let (entry, report) = env.add_with_report(kind, data, when, until)?;
            writeln!(std::io::stderr(), "added entry:{}", entry.id)?;
            for (id, err) in &report.failed {
                writeln!(std::io::stderr(), "  entry {id} is now rejected: {err}")?;
            }
        }
        Commands::CatchUp => print_report(&env.catch_up()?)?,
        Commands::View { name } => {
            let name = name
                .or_else(|| env.views().into_iter().next())
                .ok_or_else(|| anyhow!("the ledger has no view"))?;
            view::run(&mut env, &name)?
        }
        Commands::Id
        | Commands::Init { .. }
        | Commands::Export { .. }
        | Commands::Push { .. }
        | Commands::Sync { .. }
        | Commands::Node { .. }
        | Commands::Join { .. }
        | Commands::Rule { .. }
        | Commands::OfferLead { .. }
        | Commands::TakeOver
        | Commands::Invite
        | Commands::SetView { .. }
        | Commands::SetReport { .. }
        | Commands::SetSchema { .. }
        | Commands::Report { .. } => unreachable!(),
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
                writeln!(std::io::stderr(), "the state module rejects it: {failure}")?;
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
        Commands::Config => {
            let config = env.config();
            let key = |k: &[u8; 32]| to_hex(k);
            let config = serde_json::json!({
                "ledger": config.ledger.to_hex(),
                "version": config.version,
                "name": config.name,
                "leader": key(&config.leader),
                "state": config.state.to_hex(),
                "views": config.views.iter().map(|m| serde_json::json!({
                    "name": m.name,
                    "module": m.module.to_hex(),
                })).collect::<Vec<_>>(),
                "reports": config.reports.iter().map(|m| serde_json::json!({
                    "name": m.name,
                    "module": m.module.to_hex(),
                })).collect::<Vec<_>>(),
                "schema": config.schema.map(|m| m.to_hex()),
                "sources": config.sources.iter().map(|s| &s.file).collect::<Vec<_>>(),
                "members": config.members.iter().map(|m| serde_json::json!({
                    "key": key(&m.key),
                    "name": m.name,
                })).collect::<Vec<_>>(),
                "rule": config.rule,
            });
            writeln!(std::io::stdout(), "{}", serde_yaml::to_string(&config)?)?;
        }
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
                        let (when, until, kind, values) = changed.to_parts();
                        if when == orig.when {
                            let (edit, report) = env.edit(id, until, kind, values)?;
                            print_report(&report)?;
                            writeln!(
                                std::io::stderr(),
                                "edited entry:{id}, now version {}",
                                edit.version
                            )?;
                        } else {
                            // the id says when it happened: another time is another entry
                            let (replacement, report) =
                                env.add_with_report(kind, values, Some(when), until)?;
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
