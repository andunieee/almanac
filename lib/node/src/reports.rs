//! A ledger's reports (see [`rigatonn::ReportHost`]): what they read of a ledger here, and running
//! the ones its config names.

use crate::Ledger;
use rigatonn::{Query, ReportError, ReportHost, ReportModule, ReportSource, Row, Store};
use rigatonn_common::entry::Entry;
use rigatonn_common::report::{EntriesQuery, Param, Params, ReportFile};
use std::sync::Arc;

/// What a report of a ledger reads: its state, and its entries.
pub struct LedgerSource<S: Store + 'static>(pub Arc<Ledger<S>>);

impl<S: Store + Send + Sync + 'static> ReportSource for LedgerSource<S> {
    fn state(&self, prefix: &[u8]) -> anyhow::Result<Vec<Row>> {
        self.0.env().state_rows(prefix)
    }

    fn entries(&self, query: &EntriesQuery) -> anyhow::Result<Vec<Entry>> {
        entries(&self.0, query)
    }
}

/// The live entries of `ledger` that `query` matches, without signatures.
pub fn entries<S: Store + 'static>(
    ledger: &Ledger<S>,
    query: &EntriesQuery,
) -> anyhow::Result<Vec<Entry>> {
    let mut entries: Vec<Entry> = ledger
        .env()
        .entries(Query::ByTime {
            since: query.since,
            until: query.until,
            limit: None,
        })?
        .into_iter()
        .filter(|e| query.kinds.is_empty() || query.kinds.contains(&e.kind))
        .map(|mut e| {
            e.signature = None;
            e
        })
        .collect();
    if let Some(limit) = query.limit {
        if query.since.is_some() {
            entries.truncate(limit);
        } else {
            entries.drain(..entries.len().saturating_sub(limit));
        }
    }
    Ok(entries)
}

/// The ledger's report called `name`, compiled by `host`; `None` if it has none.
pub fn report<S: Store + 'static>(
    host: &ReportHost,
    ledger: &Ledger<S>,
    name: &str,
) -> Option<Result<ReportModule, ReportError>> {
    let module = ledger.config().report(name)?.module;
    let wasm = ledger.modules().get(&module).cloned();
    Some(match wasm {
        Some(wasm) => host.compile(&wasm),
        None => Err(ReportError::Failed("its module isn't here".into())),
    })
}

/// The file the ledger's report called `name` makes from `params`; `None` if it has none. Blocks
/// while it runs.
pub fn run<S: Store + Send + Sync + 'static>(
    host: &ReportHost,
    ledger: Arc<Ledger<S>>,
    name: &str,
    params: &Params,
) -> Option<Result<ReportFile, ReportError>> {
    let module = match report(host, &ledger, name)? {
        Ok(module) => module,
        Err(err) => return Some(Err(err)),
    };
    Some(host.run(&module, LedgerSource(ledger), params))
}

/// The parameters the ledger's report called `name` takes; `None` if it has none. Blocks while
/// it runs.
pub fn params<S: Store + Send + Sync + 'static>(
    host: &ReportHost,
    ledger: Arc<Ledger<S>>,
    name: &str,
) -> Option<Result<Vec<Param>, ReportError>> {
    let module = match report(host, &ledger, name)? {
        Ok(module) => module,
        Err(err) => return Some(Err(err)),
    };
    Some(host.params(&module, LedgerSource(ledger)))
}
