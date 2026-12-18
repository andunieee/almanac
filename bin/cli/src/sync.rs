use crate::here::{Here, Peer};
use crate::peers::Peers;
use crate::{files, print_report};
use almanac_node::net;
use anyhow::anyhow;
use iroh::PublicKey;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::time::Duration;

/// Where `sync` keeps the ticket it's reached by while it runs, for invites to name.
pub const TICKET: &str = "ticket";

/// Syncs the ledger with every peer it's shared with, until it's stopped.
pub fn sync(here: &Here, peer: Peer) -> anyhow::Result<()> {
    let _lock = here.lock()?;
    let ledger = peer.ledger()?;
    let mut peers = Peers::load(here)?;
    let me = peer.secret.public();
    let options = net::Options {
        name: here.name(),
        mdns: true,
        ble: false,
    };
    let (node, events) = net::spawn(peer.library, peer.secret, options);
    let mut err = std::io::stderr();
    let listed = peers.listed(&ledger.config(), me.as_bytes());
    let mut names: HashMap<PublicKey, String> = HashMap::new();
    for peer in &listed {
        let key = PublicKey::from_bytes(&peer.key)?;
        names.insert(key, peer.name.clone());
        node.cmd_tx
            .send(net::Cmd::Connect { peer: peer.dial() })
            .map_err(|_| anyhow!("the node stopped"))?;
    }
    writeln!(err, "syncing {} as {} ({me})", ledger.name(), here.name())?;
    let name = |names: &HashMap<PublicKey, String>, peer: &PublicKey| match names.get(peer) {
        Some(name) if !name.is_empty() => format!("{name} ({})", peer.fmt_short()),
        _ => peer.fmt_short().to_string(),
    };
    // the peers connected that have synced the ledger since they connected
    let mut fresh: HashSet<PublicKey> = HashSet::new();
    let mut settled = false;
    let mut reached: HashSet<PublicKey> = HashSet::new();
    let mut ticket = String::new();
    loop {
        let event = match events.recv_timeout(Duration::from_secs(1)) {
            Ok(event) => Some(event),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        };
        match event {
            Some(net::Event::Catalog { peer, catalog }) => {
                names.entry(peer).or_insert(catalog.name);
            }
            Some(net::Event::PeerConnected(peer)) => {
                if reached.insert(peer) {
                    writeln!(err, "connected to {}", name(&names, &peer))?;
                }
                fresh.remove(&peer);
                settled = false;
            }
            Some(net::Event::PeerDisconnected(peer)) => {
                if reached.remove(&peer) {
                    writeln!(err, "disconnected from {}", name(&names, &peer))?;
                }
                fresh.remove(&peer);
            }
            Some(net::Event::Synced {
                peer,
                ledger: synced,
                received,
                sent,
                report,
            }) if synced == ledger.id => {
                if received + sent > 0 {
                    writeln!(
                        err,
                        "synced with {}: {received} in, {sent} out",
                        name(&names, &peer)
                    )?;
                }
                for (id, why) in &report.failed {
                    writeln!(err, "  entry {id} is rejected: {why}")?;
                }
                peers.known(peer.as_bytes()).synced = Some(almanac::now_secs());
                peers.save(here)?;
                fresh.insert(peer);
            }
            Some(net::Event::Settled {
                peer,
                ledger: settled_ledger,
                settled,
            }) if settled_ledger == ledger.id => match settled {
                true => writeln!(err, "the log is settled, from {}", name(&names, &peer))?,
                false => writeln!(err, "the log isn't settled yet, from {}", name(&names, &peer))?,
            },
            Some(net::Event::Followed { peer, .. }) => {
                let version = ledger.config().version;
                writeln!(err, "v{version} of the config, from {}", name(&names, &peer))?;
            }
            Some(net::Event::Unreachable { peer, error }) => {
                writeln!(err, "{} is unreachable: {error}", name(&names, &peer))?;
            }
            Some(net::Event::Error(why)) => writeln!(err, "{why}")?,
            _ => {}
        }
        if !files::current(here, &ledger)? {
            files::record(here, &ledger, true, None)?;
            writeln!(err, "the files are of v{} now", ledger.config().version)?;
        }
        let config = ledger.config();
        let connected: Vec<PublicKey> = (node.connected().into_keys())
            .filter(|peer| config.is_member(peer.as_bytes()))
            .collect();
        if !settled && !connected.is_empty() && connected.iter().all(|p| fresh.contains(p)) {
            settled = true;
            let with: Vec<String> = connected.iter().map(|p| name(&names, p)).collect();
            writeln!(err, "in sync with {}", with.join(", "))?;
        }
        if node.ticket() != ticket {
            ticket = node.ticket();
            std::fs::write(here.store().join(TICKET), &ticket)?;
        }
    }
}

/// Uses `invite` to become a member of its ledger, joins it from its leader and syncs it once,
/// or gives up after `timeout` seconds.
pub fn join(
    here: &Here,
    peer: Peer,
    invite: almanac_node::Invite,
    timeout: u64,
) -> anyhow::Result<()> {
    let options = net::Options {
        name: here.name(),
        mdns: true,
        ble: false,
    };
    let (leader, ledger) = (invite.leader, invite.ledger);
    let library = peer.library.clone();
    let (node, events) = net::spawn(peer.library, peer.secret, options);
    node.cmd_tx
        .send(net::Cmd::Join { invite })
        .map_err(|_| anyhow!("the node stopped"))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(timeout);
    let mut err = std::io::stderr();
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match events.recv_timeout(left) {
            Ok(net::Event::Fetched {
                ledger: fetched,
                result,
                ..
            }) if fetched == ledger => {
                result.map_err(|e| anyhow!(e))?;
                writeln!(err, "joined {ledger}")?;
            }
            Ok(net::Event::Synced {
                peer,
                ledger: synced,
                received,
                sent,
                report,
            }) if peer == leader && synced == ledger => {
                writeln!(err, "synced: {received} in, {sent} out")?;
                print_report(&report)?;
                break;
            }
            Ok(net::Event::Error(why)) => writeln!(err, "{why}")?,
            Ok(_) => {}
            Err(_) => return Err(anyhow!("timed out")),
        }
    }
    let ledger = library
        .get(&ledger)
        .ok_or_else(|| anyhow!("the ledger isn't here"))?;
    let joined = format!("v{}: joined", ledger.config().version);
    files::record(here, &ledger, false, Some(&joined))?;
    let mut peers = Peers::load(here)?;
    peers.known(leader.as_bytes()).synced = Some(almanac::now_secs());
    peers.save(here)
}

/// An invite to the ledger, which `alm sync` running here lets in, or else a node run just to
/// know where it's reached.
pub fn invite(here: &Here, peer: Peer) -> anyhow::Result<almanac_node::Invite> {
    let ledger = peer.ledger()?.id;
    let nonce = peer.library.invite(&ledger)?;
    let leader = peer.secret.public();
    if here.syncing()
        && let Ok(ticket) = std::fs::read_to_string(here.store().join(TICKET))
        && let Ok(addr) = net::parse_addr(&ticket)
    {
        return Ok(almanac_node::Invite {
            ledger,
            nonce,
            leader,
            relay: addr.relay_urls().next().cloned(),
        });
    }
    writeln!(
        std::io::stderr(),
        "it's let in while `alm sync` runs here: start it for the invite to be used"
    )?;
    let options = net::Options {
        name: here.name(),
        mdns: false,
        ble: false,
    };
    let (node, _events) = net::spawn(peer.library, peer.secret, options);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut invite = node.invite(ledger, nonce);
    while invite.relay.is_none() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        invite = node.invite(ledger, nonce);
    }
    Ok(invite)
}
