//! The report {{NAME}}: a page servers publish from the ledger's state, at its address.

use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    report::{ReportRequest, ReportResponse},
    report_app, state_get,
};
use std::collections::BTreeMap;

/// Escapes text for HTML.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn report(request: &ReportRequest) -> ReportResponse {
    if request.path != "/" && !request.path.is_empty() {
        return ReportResponse::not_found();
    }
    // how many entries of each kind there are, as the state module counts them
    let counts: BTreeMap<String, i64> = state_get(key_path!("count")).unwrap_or_default();
    let rows: String = counts
        .iter()
        .map(|(kind, n)| format!("<tr><td>{}</td><td>{n}</td></tr>", escape(kind)))
        .collect();
    ReportResponse::html(format!(
        "<!doctype html><meta charset=utf-8>\
         <meta name=viewport content='width=device-width, initial-scale=1'>\
         <title>{{NAME}}</title><h1>{{NAME}}</h1>\
         <table><tr><th>Kind</th><th>Entries</th></tr>{rows}</table>"
    ))
}

report_app!(report);
