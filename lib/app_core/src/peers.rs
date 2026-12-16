//! The peers the app knows: the leaders whose invites it used, by ledger, which are kept
//! connected, and those that connected to it, with what each calls itself. Kept in `peers.json`;
//! what's learned about them while running (what they offer, when they last synced) isn't.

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
    /// what it calls itself, as it said last
    #[serde(default)]
    pub name: String,
    /// it invited this device, so it's kept connected; peers that connected on their own aren't
    #[serde(default)]
    pub dial: bool,
    /// the ledgers it invited this device to
    #[serde(default)]
    pub ledgers: Vec<LedgerId>,
    #[serde(default)]
    pub blocked: bool,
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

    /// Keeps a peer that invited this device to `ledger` connected.
    pub fn add(&mut self, id: PublicKey, ledger: LedgerId) -> anyhow::Result<()> {
        if self.get(&id).is_none() {
            let name = self
                .nearby
                .get(&id)
                .map(|n| n.name.clone())
                .unwrap_or_default();
            self.saved.push(SavedPeer {
                id,
                name,
                dial: false,
                ledgers: Vec::new(),
                blocked: false,
            });
        }
        let peer = self.get_mut(&id).unwrap();
        peer.dial = true;
        peer.blocked = false;
        if !peer.ledgers.contains(&ledger) {
            peer.ledgers.push(ledger);
        }
        self.save()
    }

    /// Whether a peer shows among `ledger`'s: it invited this device to it, or it's tied to no
    /// ledger.
    pub fn shown_in(&self, id: &PublicKey, ledger: Option<&LedgerId>) -> bool {
        self.get(id)
            .is_some_and(|p| p.ledgers.is_empty() || ledger.is_some_and(|l| p.ledgers.contains(l)))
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
            name,
            dial: false,
            ledgers: Vec::new(),
            blocked: false,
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

    /// Forgets the peers only there for `ledger`: those that are gone.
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
                name: String::new(),
                dial: false,
                ledgers: Vec::new(),
                blocked,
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
        book.add(a, LedgerId([1; 32])).unwrap();
        book.met(b).unwrap();
        book.met(a).unwrap();
        book.named(a, " Phone ").unwrap();
        book.named(a, "").unwrap();
        book.set_blocked(b, true).unwrap();

        let book = PeerBook::open(path).unwrap();
        assert_eq!(book.saved.len(), 2);
        let phone = book.get(&a).unwrap();
        assert_eq!((book.name_of(&a), phone.dial), (Some("Phone"), true));
        assert_eq!(book.name_of(&b), None);
        assert!(book.is_blocked(&b) && !book.is_blocked(&a));
    }

    #[test]
    fn peers_belong_to_the_ledgers_they_invited_to() {
        let dir = tempfile::tempdir().unwrap();
        let mut book = PeerBook::open(dir.path().join("peers.json")).unwrap();
        let key = || iroh::SecretKey::generate().public();
        let (x, y) = (LedgerId([1; 32]), LedgerId([2; 32]));
        let (only_x, both, met) = (key(), key(), key());
        book.add(only_x, x).unwrap();
        book.add(both, x).unwrap();
        book.add(both, y).unwrap();
        book.met(met).unwrap();

        assert!(book.shown_in(&only_x, Some(&x)) && !book.shown_in(&only_x, Some(&y)));
        assert!(book.shown_in(&met, Some(&y)) && book.shown_in(&met, None));

        assert!(!book.forget(&both, Some(&y)).unwrap());
        assert!(!book.shown_in(&both, Some(&y)));
        let mut gone = book.drop_ledger(&x).unwrap();
        gone.sort();
        let mut expected = vec![only_x, both];
        expected.sort();
        assert_eq!(gone, expected);
        assert!(book.get(&met).is_some());
    }
}
