use ribolita_common::entry::{from_hex, to_hex};
use serde::{Deserialize, Serialize};

/// Identifies a program: its log of entries, which peers sync by it. It's made up at random
/// along with the program's store (see [`crate::RunEnvironment::program_id`]) and stays the same
/// as its module is updated, so different builds of a program share entries. Programs are
/// independent of each other, and peers only sync entries of the same program.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ProgramId(pub [u8; 32]);

impl ProgramId {
    pub fn random() -> ProgramId {
        let mut id = [0; 32];
        getrandom::fill(&mut id).expect("no randomness available");
        ProgramId(id)
    }

    /// An id made from `seed`, the same everywhere: for programs known by name, like the one an
    /// app has built in.
    pub fn derive(seed: &str) -> ProgramId {
        ProgramId(blake3::derive_key("ribolita program id", seed.as_bytes()))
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

hex_bytes!(ProgramId);
hex_bytes!(ModuleHash);

#[derive(thiserror::Error, Debug)]
#[error("expected 64 hex digits")]
pub struct ParseHexError;
