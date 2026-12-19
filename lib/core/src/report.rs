//! Reports: wasm modules that make files from what a ledger holds, given some parameters (see
//! [`almanac_common::report`] for what they export and exchange with the host). They read, and
//! never change: the ledger's state, and entries.
//!
//! A [`ReportHost`] compiles reports and runs them; what they read comes from a [`ReportSource`],
//! asked for each read, so nothing is held between them (a ledger's lock, say) while the report
//! works. Every call gets a new instance.

use crate::run::{RunError, give_guest, give_rows, guest_bytes};
use crate::store::Row;
use almanac_common::entry::Entry;
use almanac_common::report::{
    EntriesQuery, PARAMS_EXPORT, Param, Params, REPORT_EXPORT, ReportFile,
};
use serde::de::DeserializeOwned;
use wasmtime::{Caller, Engine, Linker, Module, StoreLimits, StoreLimitsBuilder};

/// How much a report may compute for one file, where others' code runs: ten times what a state
/// module gets for an entry.
pub const DEFAULT_REPORT_FUEL: u64 = 10_000_000_000;

/// Where a report reads from.
pub trait ReportSource: 'static {
    /// The rows of the ledger's state under the encoded key `prefix`, with keys relative to
    /// it.
    fn state(&self, prefix: &[u8]) -> anyhow::Result<Vec<Row>>;

    /// The live entries `query` matches.
    fn entries(&self, query: &EntriesQuery) -> anyhow::Result<Vec<Entry>>;
}

/// A compiled report, for the [`ReportHost`] that compiled it.
#[derive(Clone)]
pub struct ReportModule(Module);

#[derive(thiserror::Error, Debug)]
pub enum ReportError {
    #[error("not a report: {0}")]
    BadWasm(String),

    /// it trapped (it panicked, ran out of fuel or memory), or never answered
    #[error("the report failed: {0}")]
    Failed(String),

    /// it can't make a file from the values it was given: it says why, to whoever gave them
    #[error("{0}")]
    Refused(String),

    /// reading what it asked for failed, which isn't the report's fault
    #[error("{0}")]
    Source(String),
}

/// Compiles and runs reports.
#[derive(Clone)]
pub struct ReportHost {
    engine: Engine,
    pub fuel: u64,
    pub max_memory: usize,
}

struct ReportData {
    source: Box<dyn ReportSource>,
    /// what it answered with, encoded
    answer: Option<Vec<u8>>,
    /// what the report reported with `return_err`, or why it couldn't be understood
    errors: Vec<String>,
    source_error: Option<String>,
    limits: StoreLimits,
}

impl ReportHost {
    pub fn new() -> Result<Self, RunError> {
        let mut config = wasmtime::Config::new();
        config.consume_fuel(true);
        Ok(ReportHost {
            engine: Engine::new(&config).map_err(RunError::Wasm)?,
            fuel: crate::run::fuel(DEFAULT_REPORT_FUEL),
            max_memory: crate::DEFAULT_MAX_MEMORY,
        })
    }

    /// Compiles a report, checking it has what reports export.
    pub fn compile(&self, wasm: &[u8]) -> Result<ReportModule, ReportError> {
        let module =
            Module::new(&self.engine, wasm).map_err(|e| ReportError::BadWasm(format!("{e:#}")))?;
        for export in ["memory", "malloc", "init", PARAMS_EXPORT, REPORT_EXPORT] {
            if module.get_export(export).is_none() {
                return Err(ReportError::BadWasm(format!(
                    "it doesn't export '{export}'"
                )));
            }
        }
        Ok(ReportModule(module))
    }

    /// The parameters `report` takes, which it may read from `source`. Blocks while it runs.
    pub fn params(
        &self,
        report: &ReportModule,
        source: impl ReportSource,
    ) -> Result<Vec<Param>, ReportError> {
        self.params_metered(report, source).0
    }

    /// [`ReportHost::params`], saying too how much fuel the report burned.
    pub fn params_metered(
        &self,
        report: &ReportModule,
        source: impl ReportSource,
    ) -> (Result<Vec<Param>, ReportError>, u64) {
        self.call(report, source, PARAMS_EXPORT, None)
    }

    /// The file `report` makes from `params`, reading `source`. Blocks while it runs.
    pub fn run(
        &self,
        report: &ReportModule,
        source: impl ReportSource,
        params: &Params,
    ) -> Result<ReportFile, ReportError> {
        self.run_metered(report, source, params).0
    }

    /// [`ReportHost::run`], saying too how much fuel the report burned, whether it made the file
    /// or not.
    pub fn run_metered(
        &self,
        report: &ReportModule,
        source: impl ReportSource,
        params: &Params,
    ) -> (Result<ReportFile, ReportError>, u64) {
        let encoded = match rmp_serde::to_vec_named(params) {
            Ok(encoded) => encoded,
            Err(err) => return (Err(ReportError::Failed(err.to_string())), 0),
        };
        let (answer, spent) =
            self.call::<Result<ReportFile, String>>(report, source, REPORT_EXPORT, Some(encoded));
        let answer = answer.and_then(|made| made.map_err(ReportError::Refused));
        (answer, spent)
    }

    /// Calls `export` of a new instance of `report`, with `input` in its memory if it's given,
    /// and decodes what it answers.
    fn call<T: DeserializeOwned>(
        &self,
        report: &ReportModule,
        source: impl ReportSource,
        export: &str,
        input: Option<Vec<u8>>,
    ) -> (Result<T, ReportError>, u64) {
        let mut store = wasmtime::Store::new(
            &self.engine,
            ReportData {
                source: Box::new(source),
                answer: None,
                errors: Vec::new(),
                source_error: None,
                limits: StoreLimitsBuilder::new()
                    .memory_size(self.max_memory)
                    .build(),
            },
        );
        store.limiter(|data| &mut data.limits);
        if let Err(err) = store.set_fuel(self.fuel) {
            return (Err(ReportError::Failed(format!("{err:#}"))), 0);
        }
        let result = (|| {
            let instance = linker(&self.engine)?.instantiate(&mut store, &report.0)?;
            instance
                .get_typed_func::<(), ()>(&mut store, "init")?
                .call(&mut store, ())?;
            let Some(input) = input else {
                return instance
                    .get_typed_func::<(), ()>(&mut store, export)?
                    .call(&mut store, ());
            };
            let malloc = instance.get_typed_func::<i32, i32>(&mut store, "malloc")?;
            let ptr = malloc.call(&mut store, input.len() as i32)?;
            instance
                .get_memory(&mut store, "memory")
                .ok_or_else(|| wasmtime::Error::msg("it doesn't export 'memory'"))?
                .write(&mut store, ptr as u32 as usize, &input)?;
            instance
                .get_typed_func::<(i32, i32), ()>(&mut store, export)?
                .call(&mut store, (ptr, input.len() as i32))
        })();
        let spent = self.fuel - store.get_fuel().unwrap_or(0);
        let data = store.data_mut();
        if let Some(err) = data.source_error.take() {
            return (Err(ReportError::Source(err)), spent);
        }
        if let Err(err) = result {
            return (Err(ReportError::Failed(format!("{err:#}"))), spent);
        }
        let answer = match data.answer.take() {
            Some(answer) => rmp_serde::from_slice(&answer)
                .map_err(|e| ReportError::Failed(format!("its answer can't be read: {e}"))),
            None => Err(ReportError::Failed(match data.errors.join("; ") {
                errors if errors.is_empty() => "it didn't answer".to_string(),
                errors => errors,
            })),
        };
        (answer, spent)
    }
}

fn linker(engine: &Engine) -> wasmtime::Result<Linker<ReportData>> {
    let mut linker = Linker::new(engine);
    linker
        .func_wrap(
            "env",
            "state_get_internal",
            |mut caller: Caller<'_, ReportData>, ptr: i32, len: i32| -> wasmtime::Result<i32> {
                let prefix = guest_bytes(&mut caller, ptr, len)?;
                match caller.data().source.state(&prefix) {
                    Ok(rows) => give_rows(&mut caller, &rows),
                    Err(err) => {
                        let err = format!("{err:#}");
                        caller.data_mut().source_error = Some(err.clone());
                        Err(wasmtime::Error::msg(err))
                    }
                }
            },
        )?
        .func_wrap(
            "env",
            "state_modify_internal",
            |_: Caller<'_, ReportData>,
             _: i32,
             _: i32,
             _: i32,
             _: i32,
             _: i32|
             -> wasmtime::Result<i32> {
                Err(wasmtime::Error::msg("reports can't change the state"))
            },
        )?
        .func_wrap(
            "env",
            "report_entries",
            |mut caller: Caller<'_, ReportData>, ptr: i32, len: i32| -> wasmtime::Result<i32> {
                let bytes = guest_bytes(&mut caller, ptr, len)?;
                let query: EntriesQuery = rmp_serde::from_slice(&bytes)
                    .map_err(|e| wasmtime::Error::msg(format!("invalid entries query: {e}")))?;
                match caller.data().source.entries(&query) {
                    Ok(entries) => {
                        let encoded = rmp_serde::to_vec_named(&entries)
                            .map_err(|e| wasmtime::Error::msg(e.to_string()))?;
                        give_guest(
                            &mut caller,
                            &[&(encoded.len() as u32).to_le_bytes()[..], &encoded[..]],
                        )
                    }
                    Err(err) => {
                        let err = format!("{err:#}");
                        caller.data_mut().source_error = Some(err.clone());
                        Err(wasmtime::Error::msg(err))
                    }
                }
            },
        )?
        .func_wrap(
            "env",
            "report_respond",
            |mut caller: Caller<'_, ReportData>, ptr: i32, len: i32| -> wasmtime::Result<()> {
                let bytes = guest_bytes(&mut caller, ptr, len)?;
                caller.data_mut().answer = Some(bytes);
                Ok(())
            },
        )?
        .func_wrap(
            "env",
            "print_from_buffer",
            |mut caller: Caller<'_, ReportData>, ptr: i32, len: i32| -> wasmtime::Result<()> {
                let bytes = guest_bytes(&mut caller, ptr, len)?;
                eprintln!("[wasm report] {}", String::from_utf8_lossy(&bytes));
                Ok(())
            },
        )?
        .func_wrap(
            "env",
            "return_err",
            |mut caller: Caller<'_, ReportData>, ptr: i32, len: i32| -> wasmtime::Result<()> {
                let bytes = guest_bytes(&mut caller, ptr, len)?;
                let err = String::from_utf8_lossy(&bytes).into_owned();
                caller.data_mut().errors.push(err);
                Ok(())
            },
        )?;
    // reports built with the state modules' helpers may import the views' functions too
    for name in ["view_send", "view_add_entry", "schema_reply"] {
        linker.func_wrap(
            "env",
            name,
            |_: Caller<'_, ReportData>, _: i32, _: i32| -> wasmtime::Result<()> {
                Err(wasmtime::Error::msg(
                    "reports have no view, and can't add entries",
                ))
            },
        )?;
    }
    Ok(linker)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Nothing;

    impl ReportSource for Nothing {
        fn state(&self, _prefix: &[u8]) -> anyhow::Result<Vec<Row>> {
            Ok(Vec::new())
        }

        fn entries(&self, _query: &EntriesQuery) -> anyhow::Result<Vec<Entry>> {
            Ok(Vec::new())
        }
    }

    /// A report whose `report` runs `body`, with `answer` in its memory at 1024, and whose
    /// `report_params` answers with it too.
    fn report(body: &str, answer: &[u8]) -> Vec<u8> {
        let data: String = answer.iter().map(|b| format!("\\{b:02x}")).collect();
        format!(
            r#"(module
                (import "env" "report_respond" (func $respond (param i32 i32)))
                (memory (export "memory") 1)
                (data (i32.const 1024) "{data}")
                (global $next (mut i32) (i32.const 4096))
                (func (export "malloc") (param $len i32) (result i32)
                    (local $at i32)
                    (local.set $at (global.get $next))
                    (global.set $next (i32.add (global.get $next) (local.get $len)))
                    (local.get $at))
                (func (export "init"))
                (func (export "report_params") {body})
                (func (export "report") (param i32 i32) {body}))"#
        )
        .into_bytes()
    }

    fn respond(encoded: &[u8]) -> String {
        format!(
            "(call $respond (i32.const 1024) (i32.const {}))",
            encoded.len()
        )
    }

    #[test]
    fn reports_make_files_or_fail() {
        let mut host = ReportHost::new().unwrap();
        let file = ReportFile::html("hi", "<p>hi</p>");
        let encoded = rmp_serde::to_vec_named(&Ok::<_, String>(file.clone())).unwrap();
        let params = Params::default().with("month", "2026-12");

        let module = host.compile(&report(&respond(&encoded), &encoded)).unwrap();
        assert_eq!(host.run(&module, Nothing, &params).unwrap(), file);
        let (made, spent) = host.run_metered(&module, Nothing, &params);
        assert!(made.is_ok() && spent > 0 && spent < host.fuel);

        let refusal = rmp_serde::to_vec_named(&Err::<ReportFile, _>("which month?")).unwrap();
        let refusing = host.compile(&report(&respond(&refusal), &refusal)).unwrap();
        assert!(matches!(
            host.run(&refusing, Nothing, &params),
            Err(ReportError::Refused(why)) if why == "which month?"
        ));

        let wanted = vec![Param::month("month").required()];
        let encoded = rmp_serde::to_vec_named(&wanted).unwrap();
        let asking = host.compile(&report(&respond(&encoded), &encoded)).unwrap();
        assert_eq!(host.params(&asking, Nothing).unwrap(), wanted);

        let silent = host.compile(&report("", &encoded)).unwrap();
        assert!(matches!(
            host.run(&silent, Nothing, &params),
            Err(ReportError::Failed(_))
        ));

        // it runs out of fuel
        host.fuel = 1_000_000;
        let endless = host.compile(&report("(loop (br 0))", &encoded)).unwrap();
        let (made, spent) = host.run_metered(&endless, Nothing, &params);
        assert!(matches!(made, Err(ReportError::Failed(_))));
        assert_eq!(spent, host.fuel);

        assert!(matches!(
            host.compile(b"\0asm\x01\0\0\0"),
            Err(ReportError::BadWasm(_))
        ));
    }
}
