//! Counts what the users' ledgers cost, in the background:
//!
//! - the fuel their state modules burn, every few seconds: each ledger counts what it burned since
//!   it was opened (`RunEnvironment::fuel_meter`), whatever made it burn it (entries added
//!   here, entries synced from peers, replays), and its owner is charged for what it burned
//!   since the last count;
//! - the bytes they keep, every so often: each ledger's states and log are measured, and its
//!   owner charged for them for the time since they were last measured (bytes × seconds).
//!
//! Views' fuel and models' tokens are counted where they're spent (see `views` and `programs`).

use crate::{billing::Metric, state::AppState};
use rigatonn::{LedgerId, MdbxStore, table_sizes};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

pub fn spawn(state: Arc<AppState>) {
    let every = Duration::from_secs(state.config.meter_fuel_every.max(1));
    let fuel = state.clone();
    std::thread::spawn(move || {
        let mut meter = FuelMeter::default();
        loop {
            meter.count(&fuel);
            std::thread::sleep(every);
        }
    });
    let every = Duration::from_secs(state.config.meter_storage_every.max(1));
    std::thread::spawn(move || {
        loop {
            measure_storage(&state);
            std::thread::sleep(every);
        }
    });
}

/// Every ledger's meter, and what it said the last time.
#[derive(Default)]
pub struct FuelMeter {
    meters: HashMap<LedgerId, (Arc<AtomicU64>, u64)>,
}

impl FuelMeter {
    /// Charges every ledger's owner for what it burned since the last count.
    pub fn count(&mut self, state: &AppState) {
        let Ok(owned) = state.db.all_ledgers() else {
            return;
        };
        for (id, user) in owned {
            let Ok(ledger_id) = id.parse::<LedgerId>() else {
                continue;
            };
            let Some(ledger) = state.peer.library.get(&ledger_id) else {
                continue;
            };
            let (meter, seen) = match self.meters.get_mut(&ledger_id) {
                Some(found) => found,
                // a ledger's environment lives as long as it does, and its meter with it; it's
                // asked for when the environment isn't busy, not to wait for a long replay
                None => match ledger.env.try_lock() {
                    Ok(env) => self
                        .meters
                        .entry(ledger_id)
                        .or_insert((env.fuel_meter(), 0)),
                    Err(_) => continue,
                },
            };
            let now = meter.load(Ordering::Relaxed);
            let burned = now.saturating_sub(*seen);
            if burned > 0
                && state
                    .db
                    .add_usage(user, &id, Metric::Fuel, burned as i64)
                    .is_ok()
            {
                *seen = now;
            }
        }
    }
}

/// Charges every ledger's owner for the bytes it keeps, since they were last measured.
pub fn measure_storage(state: &AppState) {
    let Ok(owned) = state.db.all_ledgers() else {
        return;
    };
    for (id, user) in owned {
        let Some(ledger) = id
            .parse::<LedgerId>()
            .ok()
            .and_then(|l| state.peer.library.get(&l))
        else {
            continue;
        };
        let db: Arc<MdbxStore> = ledger.env().shared_db();
        let Ok(sizes) = table_sizes(&*db) else {
            continue;
        };
        let Ok(seconds) = state.db.sampled(&id, rigatonn::now_secs()) else {
            continue;
        };
        let seconds = seconds as i64;
        let _ = state.db.add_usage(
            user,
            &id,
            Metric::StateByteSeconds,
            sizes.state as i64 * seconds,
        );
        // what the ledger keeps besides the states is its log, as far as anyone is concerned
        let _ = state.db.add_usage(
            user,
            &id,
            Metric::LogByteSeconds,
            (sizes.log + sizes.meta) as i64 * seconds,
        );
    }
}
