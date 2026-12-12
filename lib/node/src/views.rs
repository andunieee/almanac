//! A ledger's views (see [`rigatonn::ViewHost`]): what they read of a ledger here, and running
//! the ones its config names.

use crate::Ledger;
use rigatonn::{Query, Row, Store, ViewError, ViewHost, ViewModule, ViewSource};
use rigatonn_common::entry::Entry;
use rigatonn_common::view::{EntriesQuery, ViewRequest, ViewResponse};
use std::sync::Arc;

/// What a view of a ledger reads: its state, and its entries.
pub struct LedgerSource<S: Store + 'static>(pub Arc<Ledger<S>>);

impl<S: Store + Send + Sync + 'static> ViewSource for LedgerSource<S> {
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

/// The ledger's view called `name`, compiled by `host`; `None` if it has none.
pub fn view<S: Store + 'static>(
    host: &ViewHost,
    ledger: &Ledger<S>,
    name: &str,
) -> Option<Result<ViewModule, ViewError>> {
    let module = ledger.config().view(name)?.module;
    let wasm = ledger.modules().get(&module).cloned();
    Some(match wasm {
        Some(wasm) => host.compile(&wasm),
        None => Err(ViewError::Failed("its module isn't here".into())),
    })
}

/// Answers `request` with the ledger's view called `name`; `None` if it has none. Blocks while
/// it runs.
pub fn run<S: Store + Send + Sync + 'static>(
    host: &ViewHost,
    ledger: Arc<Ledger<S>>,
    name: &str,
    request: &ViewRequest,
) -> Option<Result<ViewResponse, ViewError>> {
    let module = match view(host, &ledger, name)? {
        Ok(module) => module,
        Err(err) => return Some(Err(err)),
    };
    Some(host.run(&module, LedgerSource(ledger), request))
}
