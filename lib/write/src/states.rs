//! Trying a state module out on entries, in a throwaway ledger.

use rigatonn::{Author, Config, Lineage, MemStore, Member, ModuleHash, Modules, RunEnvironment};
use rigatonn_common::{
    entry::{Entry, EntryId, PeerPrefix},
    rmp_json,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::atomic::Ordering;

/// The most entries a try runs.
const MAX_TRIED: usize = 500;

/// An entry to try a state module on.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TryEntry {
    pub kind: String,
    #[serde(default)]
    pub values: serde_json::Map<String, Value>,
    /// when it happened, unix seconds; a second after the one before if it's not given
    #[serde(default)]
    pub when: Option<u64>,
}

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

/// Runs `wasm` over `entries`, in a ledger of its own that's thrown away after. Blocks while
/// it runs.
pub fn try_entries(wasm: &[u8], entries: &[TryEntry]) -> Result<Tried, String> {
    let mut secret = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut secret);
    let author = Author::from_secret(secret);
    let first = Config::first(
        Member {
            key: author.public(),
            name: String::new(),
        },
        "Try",
        ModuleHash::of(wasm),
    );
    let ledger = first.ledger;
    let lineage = Lineage {
        handovers: Vec::new(),
        config: author.sign_config(first),
    };
    let modules = Modules::from([(ModuleHash::of(wasm), wasm.to_vec())]);
    let mut env = RunEnvironment::<MemStore>::join(
        std::path::Path::new(""),
        &modules,
        author.clone(),
        lineage,
    )
    .map_err(|e| e.to_string())?;
    let meter = env.fuel_meter();

    // signed as if they came from a peer, and applied all at once: that reports both the
    // entries skipped and the one the state module halted at, which adding them here doesn't tell
    // apart. They happened a while ago, so none is in the future.
    let mut when = rigatonn::now_secs() - entries.len() as u64 - 1;
    let mut ids = Vec::new();
    let mut signed = Vec::new();
    for (at, entry) in entries.iter().take(MAX_TRIED).enumerate() {
        when = entry.when.unwrap_or(when + 1);
        let id = EntryId::new(when, at as u16, rand::random());
        let mut made = Entry {
            id,
            version: id,
            author: PeerPrefix::default(),
            kind: entry.kind.clone(),
            values: entry
                .values
                .iter()
                .map(|(k, v)| (k.clone(), rmp_json::json_value_to_rmp_value(v)))
                .collect(),
            void: false,
            signature: None,
            until: None,
        };
        author.sign(&mut made, &ledger);
        ids.push(id);
        signed.push(made);
    }
    let at = |id: &EntryId| ids.iter().position(|i| i == id).unwrap_or(usize::MAX);
    let peer = env.peer();
    env.store_log(signed, peer).map_err(|e| e.to_string())?;
    let report = env.catch_up().map_err(|e| e.to_string())?;
    let mut skipped: Vec<(usize, String)> = report
        .failed
        .iter()
        .map(|(id, why)| (at(id), why.clone()))
        .collect();
    skipped.sort();
    Ok(Tried {
        state: env.state_json("").map_err(|e| e.to_string())?,
        skipped,
        halted: report.halted.map(|(id, why)| (at(&id), why)),
        fuel: meter.load(Ordering::Relaxed),
    })
}
