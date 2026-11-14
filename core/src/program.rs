use ribolita_common::entry::{from_hex, to_hex};
use serde::{Deserialize, Serialize};

/// Identifies a program: the blake3 hash of its WASM. Programs are independent of each other,
/// even different builds of the same one, and peers only sync entries of the same program.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ProgramHash(pub [u8; 32]);

impl ProgramHash {
    /// Hex digits of [`Self::short`].
    pub const SHORT_HEX_LEN: usize = 16;

    pub fn of(wasm: &[u8]) -> ProgramHash {
        ProgramHash(*blake3::hash(wasm).as_bytes())
    }

    pub fn to_hex(&self) -> String {
        to_hex(&self.0)
    }

    /// The first 8 bytes, in hex: enough to tell programs apart when advertising them.
    pub fn short(&self) -> String {
        to_hex(&self.0[..8])
    }
}

impl std::fmt::Debug for ProgramHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ProgramHash({})", self.short())
    }
}

impl std::fmt::Display for ProgramHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl std::str::FromStr for ProgramHash {
    type Err = ParseProgramHashError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bytes = from_hex(s.trim()).ok_or(ParseProgramHashError)?;
        Ok(ProgramHash(
            bytes.try_into().map_err(|_| ParseProgramHashError)?,
        ))
    }
}

#[derive(thiserror::Error, Debug)]
#[error("invalid program hash, expected 64 hex digits")]
pub struct ParseProgramHashError;
