//! Trying a state module out on entries, in a [`Simulation`] of a ledger.

use crate::simulation::{Programs, Simulation};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use crate::simulation::TryEntry;

/// What came of trying a state module on entries.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tried {
    /// the state they built
    pub state: Value,
    /// the entries it skipped (by their place in the list), and why
    pub skipped: Vec<(usize, String)>,
    /// the entry it halted at, and why: those after it weren't run
    pub halted: Option<(usize, String)>,
    /// the fuel it burned
    pub fuel: u64,
}

/// Runs `wasm` over `entries` (at most [`crate::simulation::MAX_SEEDED`]), in a ledger of its
/// own that's thrown away after. Blocks while it runs.
pub fn try_entries(wasm: &[u8], entries: &[TryEntry]) -> Result<Tried, String> {
    let programs = Programs {
        state: wasm.to_vec(),
        ..Programs::default()
    };
    let (simulation, seeded) = Simulation::new(&programs, entries)?;
    Ok(Tried {
        state: simulation.state("")?,
        skipped: seeded.skipped,
        halted: seeded.halted,
        fuel: simulation.fuel(),
    })
}
