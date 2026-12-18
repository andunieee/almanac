use crate::here::Here;
use almanac::Config;
use almanac_common::entry::{from_hex, to_hex};
use serde::{Deserialize, Serialize};

const FILE: &str = "peers.toml";

/// What this peer knows of the others, besides the ledger's members: where to find them, and
/// when it last synced with them.
#[derive(Default, Serialize, Deserialize)]
pub struct Peers {
    #[serde(default, rename = "peer")]
    pub list: Vec<Known>,
}

#[derive(Serialize, Deserialize)]
pub struct Known {
    /// its node id, in hex
    pub key: String,
    /// a ticket to reach it by, for peers that aren't found by their node id
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addr: Option<String>,
    /// when it last synced with this one, in seconds since the unix epoch
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced: Option<u64>,
}

/// A peer to sync with.
pub struct Listed {
    pub key: [u8; 32],
    pub name: String,
    pub member: bool,
    pub addr: Option<String>,
    pub synced: Option<u64>,
}

impl Listed {
    /// How it's dialed: by its ticket, or by its node id.
    pub fn dial(&self) -> String {
        self.addr.clone().unwrap_or_else(|| to_hex(&self.key))
    }
}

impl Peers {
    pub fn load(here: &Here) -> anyhow::Result<Peers> {
        match std::fs::read_to_string(here.store().join(FILE)) {
            Ok(text) => Ok(toml::from_str(&text)?),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Peers::default()),
            Err(err) => Err(err.into()),
        }
    }

    pub fn save(&self, here: &Here) -> anyhow::Result<()> {
        let tmp = here.store().join(format!("{FILE}.tmp"));
        std::fs::write(&tmp, toml::to_string_pretty(self)?)?;
        std::fs::rename(&tmp, here.store().join(FILE))?;
        Ok(())
    }

    pub fn known(&mut self, key: &[u8; 32]) -> &mut Known {
        let hex = to_hex(key);
        if let Some(at) = self.list.iter().position(|k| k.key == hex) {
            return &mut self.list[at];
        }
        self.list.push(Known {
            key: hex,
            addr: None,
            synced: None,
        });
        self.list.last_mut().unwrap()
    }

    /// The ledger's other members, then the peers added that aren't.
    pub fn listed(&self, config: &Config, me: &[u8; 32]) -> Vec<Listed> {
        let find = |key: &[u8; 32]| self.list.iter().find(|k| k.key == to_hex(key));
        let mut listed: Vec<Listed> = (config.members.iter())
            .filter(|m| &m.key != me)
            .map(|m| Listed {
                key: m.key,
                name: m.name.clone(),
                member: true,
                addr: find(&m.key).and_then(|k| k.addr.clone()),
                synced: find(&m.key).and_then(|k| k.synced),
            })
            .collect();
        for known in &self.list {
            let Some(key) = from_hex(&known.key).and_then(|k| <[u8; 32]>::try_from(k).ok()) else {
                continue;
            };
            if known.addr.is_some() && !config.is_member(&key) && &key != me {
                listed.push(Listed {
                    key,
                    name: String::new(),
                    member: false,
                    addr: known.addr.clone(),
                    synced: known.synced,
                });
            }
        }
        listed
    }
}
