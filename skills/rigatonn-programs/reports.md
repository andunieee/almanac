# Reports (`report_<name>.rs`)

Files made from the state, given some parameters (a month, a member): an HTML page (most often),
a CSV, a PDF, an SVG… The members' apps ask for the parameters in a form and open or share the
file; servers publish them at an address, the parameters in its query string. They never change
anything.

A report exports two functions, through `report_app!`: `params()`, the parameters it takes,
which the apps ask for in a form and servers in the query string, and `report(params)`, the file
it makes from their values. Neither gets a request or answers one: no paths, headers or links.

```rust
use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    report::{Param, Params, Report, ReportFile, escape_html},
    report_app, state_get,
};
use std::collections::BTreeMap;

struct LedgerReport;

report_app!(LedgerReport);

/// what the state module keeps of each month: its total, by category
fn months() -> BTreeMap<String, BTreeMap<String, i64>> {
    state_get(key_path!("months")).unwrap_or_default()
}

impl Report for LedgerReport {
    /// the parameters it takes, which the apps and servers ask for
    fn params() -> Vec<Param> {
        let months = months();
        // the months there are, newest first, the latest picked unless another is
        let mut month = Param::choice("month", months.keys().rev().cloned())
            .label("Month")
            .required();
        if let Some(latest) = months.keys().next_back() {
            month = month.default(latest.clone());
        }
        vec![
            month,
            Param::choice("format", [("html", "A page"), ("csv", "CSV")])
                .label("Format")
                .default("html"),
        ]
    }

    /// the file it makes from their values, or why it can't
    fn report(params: &Params) -> Result<ReportFile, String> {
        let month = params.get("month").unwrap_or_default();
        let totals = months()
            .remove(month)
            .ok_or(format!("There's nothing in {month}."))?;
        let name = format!("expenses-{month}");
        if params.get("format") == Some("csv") {
            let csv: String = totals.iter().map(|(c, n)| format!("{c},{n}\n")).collect();
            return Ok(ReportFile::csv(&name, format!("category,total\n{csv}")));
        }
        let rows: String = totals
            .iter()
            .map(|(c, n)| format!("<tr><td>{}</td><td>{n}</td></tr>", escape_html(c)))
            .collect();
        Ok(ReportFile::html(
            &name,
            format!(
                "<!doctype html><meta charset=utf-8>\
                 <meta name=viewport content='width=device-width, initial-scale=1'>\
                 <title>{month}</title><h1>{month}</h1><table>{rows}</table>"
            ),
        ))
    }
}
```

## Parameters

`Param::text(name)`, `::number(name)`, `::date(name)` (`yyyy-mm-dd`), `::month(name)`
(`yyyy-mm`) and `::choice(name, choices)` (values, or `(value, label)` pairs), with
`.label("…")` (what people are asked for), `.required()` and `.default(value)`. `params()` may
read the state: the months there are entries in, as a choice, say, the latest as its default.
Values are strings, as typed: `params.get(name) -> Option<&str>` (`None` when it's not given or
empty). Those with a default have it when they're not given, and the report isn't run without
its required ones. Return `Err(why)` for values it can't make a file from ("There are no
expenses in 2026-13."): whoever gave them sees it. Name parameters in lowercase letters, digits
and `_`, as they go in addresses (`?month=2026-12&format=pdf`).

## The file

`ReportFile::html(name, page)`, `::csv(name, text)`, `::text(name, text)`, `::pdf(name, bytes)`
and `::new(name, content_type, bytes)`. `name` is what it's saved or shared as
(`expenses-2026-12`: the extension is added): say what's in it. One report can make several
formats, with a `format` choice. A file stands alone: it's shared, saved or opened anywhere, so
don't link to other files or addresses.

## Entries

`entries(&EntriesQuery { since, until, limit, kinds }) -> Result<Vec<Entry>, String>` gives the
live entries that happened at `since <= when < until` (unix seconds, `Option<u64>`) of the given
kinds (`Vec<String>`, any if empty), oldest first; with `limit` (`Option<usize>`), the oldest
ones if `since` is given, the newest otherwise. Most reports read the state, which the state
module already worked out; read entries for what it doesn't keep.

## Pages

Make pages that read well on a phone and on a computer: a `<meta name="viewport">`, a small
stylesheet in the page (system fonts, a readable width, tables that scroll sideways), light and
dark (`prefers-color-scheme`). Escape everything from the data you put in HTML (`escape_html`).

## Trying one

Try every report you write or change with `try_report`: with no parameters (the defaults, as
people first see it), with others they'd pick, and with values it should refuse; read the file it
makes, and fix what's wrong.
