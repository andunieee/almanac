use ribolita_common::entry::{from_hex, to_hex};
use serde::{Deserialize, Serialize};

/// Identifies a ledger: a program's log, which its members share, and the config its leader
/// sets (see [`crate::Config`]). It's made from its founder's key and a random seed, so only the
/// founder can have signed its first config.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct LedgerId(pub [u8; 32]);

impl LedgerId {
    pub fn founded(founder: &[u8; 32], seed: &[u8; 16]) -> LedgerId {
        LedgerId(blake3::derive_key(
            "ribolita ledger id",
            &[&founder[..], &seed[..]].concat(),
        ))
    }
}

/// The blake3 hash of a program's WASM: which build of it a peer runs.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ModuleHash(pub [u8; 32]);

impl ModuleHash {
    pub fn of(wasm: &[u8]) -> ModuleHash {
        ModuleHash(*blake3::hash(wasm).as_bytes())
    }
}

/// Identifies one of a ledger's programs: its state is kept by it, so it stays the same
/// program (with its state rebuilt) when the leader runs another build of it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ProgramId(pub [u8; 16]);

impl ProgramId {
    pub fn random() -> ProgramId {
        let mut id = [0; 16];
        getrandom::fill(&mut id).expect("no randomness available");
        ProgramId(id)
    }
}

macro_rules! hex_bytes {
    ($name:ident) => {
        impl $name {
            /// Hex digits of [`Self::short`].
            pub const SHORT_HEX_LEN: usize = 16;

            pub fn to_hex(&self) -> String {
                to_hex(&self.0)
            }

            /// The first 8 bytes, in hex: enough to tell them apart when advertising them.
            pub fn short(&self) -> String {
                to_hex(&self.0[..8])
            }
        }

        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{}({})", stringify!($name), self.short())
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.to_hex())
            }
        }

        impl std::str::FromStr for $name {
            type Err = ParseHexError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                let bytes = from_hex(s.trim()).ok_or(ParseHexError)?;
                Ok($name(bytes.try_into().map_err(|_| ParseHexError)?))
            }
        }
    };
}

hex_bytes!(LedgerId);
hex_bytes!(ModuleHash);
hex_bytes!(ProgramId);

#[derive(thiserror::Error, Debug)]
#[error("expected hex digits of the right length")]
pub struct ParseHexError;
