//! The report {{NAME}}: a page made from the ledger's state, which the apps open or share and
//! servers publish.

use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    report::{Param, Params, Report, ReportFile, escape_html},
    report_app, state_get,
};
use std::collections::BTreeMap;

struct LedgerReport;

report_app!(LedgerReport);

impl Report for LedgerReport {
    fn params() -> Vec<Param> {
        Vec::new()
    }

    fn report(_params: &Params) -> Result<ReportFile, String> {
        // how many entries of each kind there are, as the state module counts them
        let counts: BTreeMap<String, i64> = state_get(key_path!("count")).unwrap_or_default();
        let rows: String = counts
            .iter()
            .map(|(kind, n)| format!("<tr><td>{}</td><td>{n}</td></tr>", escape_html(kind)))
            .collect();
        Ok(ReportFile::html(
            "{{NAME}}",
            format!(
                "<!doctype html><meta charset=utf-8>\
                 <meta name=viewport content='width=device-width, initial-scale=1'>\
                 <title>{{NAME}}</title><h1>{{NAME}}</h1>\
                 <table><tr><th>Kind</th><th>Entries</th></tr>{rows}</table>"
            ),
        ))
    }
}
