mod author;
mod ids;
mod ledger;
mod report;
mod run;
mod store;
mod store_mem;
mod store_overlay;
pub mod sync;
mod view;

#[cfg(feature = "backend-libmdbx")]
mod store_mdbx;
#[cfg(feature = "backend-redb")]
mod store_redb;

pub use author::{Author, InvalidVersion, verify};
pub use ids::{LedgerId, ModuleHash, ParseHexError};
pub use ledger::{
    CONFIG_FORMAT, Config, Cutoff, DEFAULT_RULE, InvalidConfig, Lineage, Member, MemberRole,
    Module, Role, Rule, SignedConfig, Source, now_millis, supersedes, verify_lineage,
};
pub use report::{DEFAULT_REPORT_FUEL, ReportError, ReportHost, ReportModule, ReportSource};
pub use run::{
    ApplyReport, DEFAULT_FUEL_PER_ENTRY, DEFAULT_MAX_MEMORY, DEFAULT_MAX_SNAPSHOTS,
    DEFAULT_SNAPSHOT_INTERVAL, Impact, LOCAL_FUEL_FACTOR, Modules, Opening, Query, RawEntry,
    RunEnvironment, RunError, Standing, TableSizes, limit_fuel, now_secs, table_sizes,
};
pub use store::{ReadTxn, Row, Store, Table, WriteTxn};
pub use store_mem::MemStore;
pub use store_overlay::OverlayStore;
pub use view::{ViewError, ViewOutput, ViewSession, entry_values};

#[cfg(feature = "backend-libmdbx")]
pub use store_mdbx::MdbxStore;
#[cfg(feature = "backend-redb")]
pub use store_redb::RedbStore;

#[doc(hidden)]
pub mod testing {
    use crate::{Author, Config, LedgerId, Lineage, Member, ModuleHash};

    /// The modules of `wasm`.
    pub fn modules(wasm: &[u8]) -> crate::Modules {
        crate::Modules::from([(ModuleHash::of(wasm), wasm.to_vec())])
    }

    /// The first config of a ledger `founder` leads, running `wasm`: the same one every time,
    /// so tests can put several stores in it.
    pub fn ledger(founder: &Author, wasm: &[u8]) -> Lineage {
        ledger_where(founder, wasm, |_| {})
    }

    /// [`ledger`], with what `change` does to its config.
    pub fn ledger_where(
        founder: &Author,
        wasm: &[u8],
        change: impl FnOnce(&mut Config),
    ) -> Lineage {
        let seed = [0; 16];
        let mut config = Config {
            ledger: LedgerId::founded(&founder.public(), &seed),
            seed,
            ..Config::first(
                Member {
                    key: founder.public(),
                    name: String::new(),
                    role: crate::MemberRole::Leader,
                },
                "Test",
                ModuleHash::of(wasm),
            )
        };
        change(&mut config);
        Lineage::founded(founder.sign_config(config))
    }

    /// A tiny state module for tests: on every entry it increments `c` and sets `last` to the size
    /// of the encoded entry, which makes the state depend on the order entries are applied in.
    /// Entries that encode to more than 200 bytes halt it, and those to more than 100 are
    /// skipped.
    pub const COUNTER_WAT: &str = r#"
(module
  (import "env" "state_modify_internal" (func $modify (param i32 i32 i32 i32 i32) (result i32)))
  (import "env" "return_err" (func $err (param i32 i32)))
  (import "env" "return_skip" (func $skip (param i32 i32)))
  (memory (export "memory") 2)
  (global $heap (mut i32) (i32.const 4096))
  ;; path "c" and path "last"
  (data (i32.const 0) "\81c")
  (data (i32.const 8) "\84last")
  ;; row blobs: one row, empty relative key, 1-byte value (patched for "last")
  (data (i32.const 16) "\01\00\00\00\00\00\01\00\00\00\01")
  (data (i32.const 32) "\01\00\00\00\00\00\01\00\00\00\00")
  (data (i32.const 64) "too long")
  (data (i32.const 72) "way too long")
  (func (export "malloc") (param $size i32) (result i32)
    (local $p i32)
    (local.set $p (global.get $heap))
    (global.set $heap (i32.add (global.get $heap) (local.get $size)))
    (local.get $p))
  (func (export "init"))
  (func (export "process") (param $ptr i32) (param $len i32)
    (if (i32.gt_u (local.get $len) (i32.const 200))
      (then (call $err (i32.const 72) (i32.const 12)) (return)))
    (if (i32.gt_u (local.get $len) (i32.const 100))
      (then (call $skip (i32.const 64) (i32.const 8)) (return)))
    ;; incr c by 1
    (drop (call $modify (i32.const 0) (i32.const 2) (i32.const 16) (i32.const 11) (i32.const 7)))
    ;; set last = len (a positive fixint)
    (i32.store8 (i32.const 42) (local.get $len))
    (drop (call $modify (i32.const 8) (i32.const 5) (i32.const 32) (i32.const 11) (i32.const 1)))))
"#;
}
