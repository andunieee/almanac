//! The peers the app knows: those the user added for a ledger (or to join one from), which are
//! kept connected, and those that connected to it, with what each calls itself and whether it
//! added this device. Kept in `peers.json`; what's learned about them while running (what they
//! offer, when they last synced) isn't.

use iroh::PublicKey;
use rigatonn::LedgerId;
use rigatonn_node::net::{LedgerInfo, Source};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
};

/// Lines of the sync log kept for the user.
const LOG_LINES: usize = 50;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedPeer {
    pub id: PublicKey,
    /// the ticket it was added with, if any, which may still hold its addresses
    #[serde(default)]
    pub addr: Option<String>,
    /// what it calls itself, as it said last
    #[serde(default)]
    pub name: String,
    /// the user added it, so it's kept connected; peers that connected on their own aren't
    #[serde(default)]
    pub dial: bool,
    /// the ledgers it was added for; none if it was added to join one from
    #[serde(default)]
    pub ledgers: Vec<LedgerId>,
    #[serde(default)]
    pub blocked: bool,
    /// it added this device, as its catalog said last
    #[serde(default)]
    pub added_me: bool,
}

/// A peer found around, that isn't necessarily known.
#[derive(Debug, Clone, Default)]
pub struct Nearby {
    pub sources: HashSet<SourceKind>,
    /// what it calls itself, if it said
    pub name: String,
    /// short ids of the ledgers it advertises
    pub ledgers: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceKind {
    LocalNetwork,
    Bluetooth,
}

impl From<Source> for SourceKind {
    fn from(source: Source) -> Self {
        match source {
            Source::Mdns => SourceKind::LocalNetwork,
            Source::Ble => SourceKind::Bluetooth,
        }
    }
}

pub struct PeerBook {
    path: PathBuf,
    pub saved: Vec<SavedPeer>,
    pub catalogs: HashMap<PublicKey, Vec<LedgerInfo>>,
    pub nearby: HashMap<PublicKey, Nearby>,
    /// when each peer last synced something, in seconds since the unix epoch
    pub last_sync: HashMap<PublicKey, u64>,
    /// why dialing it failed last
    pub problems: HashMap<PublicKey, String>,
    pub log: VecDeque<String>,
}

impl PeerBook {
    pub fn open(path: PathBuf) -> anyhow::Result<PeerBook> {
        let saved = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(err) => return Err(err.into()),
        };
        Ok(PeerBook {
            path,
            saved,
            catalogs: HashMap::new(),
            nearby: HashMap::new(),
            last_sync: HashMap::new(),
            problems: HashMap::new(),
            log: VecDeque::new(),
        })
    }

    fn save(&self) -> anyhow::Result<()> {
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&self.saved)?)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    pub fn get(&self, id: &PublicKey) -> Option<&SavedPeer> {
        self.saved.iter().find(|p| p.id == *id)
    }

    fn get_mut(&mut self, id: &PublicKey) -> Option<&mut SavedPeer> {
        self.saved.iter_mut().find(|p| p.id == *id)
    }

    pub fn is_blocked(&self, id: &PublicKey) -> bool {
        self.get(id).is_some_and(|p| p.blocked)
    }

    /// Adds a peer for `ledger`, or to join one from, and keeps it connected.
    pub fn add(
        &mut self,
        id: PublicKey,
        addr: Option<String>,
        ledger: Option<LedgerId>,
    ) -> anyhow::Result<()> {
        if self.get(&id).is_none() {
            let name = self
                .nearby
                .get(&id)
                .map(|n| n.name.clone())
                .unwrap_or_default();
            self.saved.push(SavedPeer {
                id,
                addr: None,
                name,
                dial: false,
                ledgers: Vec::new(),
                blocked: false,
                added_me: false,
            });
        }
        let peer = self.get_mut(&id).unwrap();
        peer.dial = true;
        peer.blocked = false;
        if addr.is_some() {
            peer.addr = addr;
        }
        if let Some(ledger) = ledger
            && !peer.ledgers.contains(&ledger)
        {
            peer.ledgers.push(ledger);
        }
        self.save()
    }

    /// Ties a peer this device added to a ledger it joined from it.
    pub fn joined(&mut self, id: &PublicKey, ledger: LedgerId) -> anyhow::Result<()> {
        match self.get(id) {
            Some(peer) if peer.dial && !peer.ledgers.contains(&ledger) => {
                self.add(*id, None, Some(ledger))
            }
            _ => Ok(()),
        }
    }

    /// Whether a peer shows among `ledger`'s: it was added for it, or for no ledger yet.
    pub fn shown_in(&self, id: &PublicKey, ledger: Option<&LedgerId>) -> bool {
        self.get(id)
            .is_some_and(|p| p.ledgers.is_empty() || ledger.is_some_and(|l| p.ledgers.contains(l)))
    }

    /// Whether a peer was added for `ledger` (or, with none, to join from).
    pub fn added_for(&self, id: &PublicKey, ledger: Option<&LedgerId>) -> bool {
        self.get(id).is_some_and(|p| {
            p.dial
                && match ledger {
                    Some(ledger) => p.ledgers.contains(ledger),
                    None => p.ledgers.is_empty(),
                }
        })
    }

    /// Notes what a peer calls itself (nothing, if it didn't say).
    pub fn named(&mut self, id: PublicKey, name: &str) -> anyhow::Result<()> {
        let name = name.trim();
        if name.is_empty() {
            return Ok(());
        }
        if let Some(nearby) = self.nearby.get_mut(&id) {
            nearby.name = name.to_string();
        }
        match self.get_mut(&id) {
            Some(peer) if peer.name != name => {
                peer.name = name.to_string();
                self.save()
            }
            _ => Ok(()),
        }
    }

    /// Notes whether a known peer added this device, as its catalog says.
    pub fn added_me(&mut self, id: PublicKey, added: bool) -> anyhow::Result<()> {
        match self.get_mut(&id) {
            Some(peer) if peer.added_me != added => {
                peer.added_me = added;
                self.save()
            }
            _ => Ok(()),
        }
    }

    /// Whether this device added a peer for `ledger`, and the peer added it back.
    pub fn mutual(&self, id: &PublicKey, ledger: &LedgerId) -> bool {
        self.get(id)
            .is_some_and(|p| p.dial && p.added_me && !p.blocked && p.ledgers.contains(ledger))
    }

    /// What a peer calls itself, if it said.
    pub fn name_of(&self, id: &PublicKey) -> Option<&str> {
        self.get(id)
            .map(|p| p.name.as_str())
            .or_else(|| self.nearby.get(id).map(|n| n.name.as_str()))
            .filter(|name| !name.is_empty())
    }

    /// Remembers a peer that connected on its own.
    pub fn met(&mut self, id: PublicKey) -> anyhow::Result<()> {
        if self.get(&id).is_some() {
            return Ok(());
        }
        let name = self
            .nearby
            .get(&id)
            .map(|n| n.name.clone())
            .unwrap_or_default();
        self.saved.push(SavedPeer {
            id,
            addr: None,
            name,
            dial: false,
            ledgers: Vec::new(),
            blocked: false,
            added_me: false,
        });
        self.save()
    }

    /// Forgets a peer for `ledger`, or altogether: whether it's gone.
    pub fn forget(&mut self, id: &PublicKey, ledger: Option<&LedgerId>) -> anyhow::Result<bool> {
        if let (Some(ledger), Some(peer)) = (ledger, self.get_mut(id)) {
            peer.ledgers.retain(|l| l != ledger);
            if !peer.ledgers.is_empty() {
                self.save()?;
                return Ok(false);
            }
        }
        self.saved.retain(|p| p.id != *id);
        self.catalogs.remove(id);
        self.problems.remove(id);
        self.last_sync.remove(id);
        self.save()?;
        Ok(true)
    }

    /// Forgets the peers only added for `ledger`: those that are gone.
    pub fn drop_ledger(&mut self, ledger: &LedgerId) -> anyhow::Result<Vec<PublicKey>> {
        let only: Vec<PublicKey> = self
            .saved
            .iter()
            .filter(|p| p.ledgers.contains(ledger))
            .map(|p| p.id)
            .collect();
        let mut gone = Vec::new();
        for id in only {
            if self.forget(&id, Some(ledger))? {
                gone.push(id);
            }
        }
        Ok(gone)
    }

    pub fn set_blocked(&mut self, id: PublicKey, blocked: bool) -> anyhow::Result<()> {
        match self.get_mut(&id) {
            Some(peer) => {
                peer.blocked = blocked;
                if blocked {
                    peer.dial = false;
                }
            }
            None => self.saved.push(SavedPeer {
                id,
                addr: None,
                name: String::new(),
                dial: false,
                ledgers: Vec::new(),
                blocked,
                added_me: false,
            }),
        }
        self.save()
    }

    /// The ledgers a connected peer offers that this device doesn't `have`.
    pub fn offers(&self, id: &PublicKey, have: impl Fn(&LedgerInfo) -> bool) -> Vec<LedgerInfo> {
        self.catalogs
            .get(id)
            .into_iter()
            .flatten()
            .filter(|p| !have(p))
            .cloned()
            .collect()
    }

    pub fn note(&mut self, line: String) {
        eprintln!("sync: {line}");
        self.log.push_front(line);
        self.log.truncate(LOG_LINES);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_what_the_user_decided() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("peers.json");
        let (a, b) = (
            iroh::SecretKey::generate().public(),
            iroh::SecretKey::generate().public(),
        );
        let mut book = PeerBook::open(path.clone()).unwrap();
        let ledger = LedgerId([1; 32]);
        book.add(a, Some("ticket".into()), Some(ledger)).unwrap();
        book.met(b).unwrap();
        book.met(a).unwrap();
        book.named(a, " Phone ").unwrap();
        book.named(a, "").unwrap();
        book.set_blocked(b, true).unwrap();
        book.added_me(a, true).unwrap();
        book.added_me(b, true).unwrap();

        let book = PeerBook::open(path).unwrap();
        assert_eq!(book.saved.len(), 2);
        let phone = book.get(&a).unwrap();
        assert_eq!((book.name_of(&a), phone.dial), (Some("Phone"), true));
        assert_eq!(book.name_of(&b), None);
        assert!(book.is_blocked(&b) && !book.is_blocked(&a));
        assert!(book.mutual(&a, &ledger) && !book.mutual(&b, &ledger));
        assert!(!book.mutual(&a, &LedgerId([2; 32])));
    }

    #[test]
    fn peers_belong_to_the_ledgers_they_were_added_for() {
        let dir = tempfile::tempdir().unwrap();
        let mut book = PeerBook::open(dir.path().join("peers.json")).unwrap();
        let key = || iroh::SecretKey::generate().public();
        let (x, y) = (LedgerId([1; 32]), LedgerId([2; 32]));
        let (only_x, both, joining, met) = (key(), key(), key(), key());
        book.add(only_x, None, Some(x)).unwrap();
        book.add(both, None, Some(x)).unwrap();
        book.add(both, None, Some(y)).unwrap();
        book.add(joining, None, None).unwrap();
        book.met(met).unwrap();

        assert!(book.shown_in(&only_x, Some(&x)) && !book.shown_in(&only_x, Some(&y)));
        assert!(book.shown_in(&joining, Some(&y)) && book.shown_in(&met, Some(&y)));
        assert!(book.added_for(&joining, None) && !book.added_for(&met, Some(&y)));

        book.joined(&joining, x).unwrap();
        book.joined(&met, x).unwrap();
        assert!(!book.shown_in(&joining, Some(&y)) && book.added_for(&joining, Some(&x)));
        assert!(!book.added_for(&met, Some(&x)));

        assert!(!book.forget(&both, Some(&y)).unwrap());
        assert!(!book.shown_in(&both, Some(&y)));
        let mut gone = book.drop_ledger(&x).unwrap();
        gone.sort();
        let mut expected = vec![only_x, both, joining];
        expected.sort();
        assert_eq!(gone, expected);
        assert!(book.get(&met).is_some());
    }
}
