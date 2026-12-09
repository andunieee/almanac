//! A view of the `expense_report` example's state, for a server to publish: the months there are
//! expenses in, and for each a page listing them, with their subtotals, to read in a browser or
//! to download as CSV or PDF.
//!
//! - `/` lists the months;
//! - `/<yyyy-mm>` is a month's report; `?format=csv` and `?format=pdf` download it.
//!
//! Its settings: `title`, what the pages are headed with ("Expenses" if it's not set), and
//! `currency`, written after the amounts (none if it's not set).

mod pdf;

use ribolita_common::{key::KeyPart, key_path, value};
use ribolita_wasm_shared::{
    StateError, state_get,
    view::{ViewRequest, ViewResponse},
    view_app,
};
use std::collections::BTreeMap;

/// How much, in how many expenses: a month, in the report program's state.
#[derive(Debug, Clone, Copy, Default, serde::Deserialize)]
struct Tally {
    total: i64,
    count: i64,
}

/// An expense, in the report program's state.
#[derive(Debug, Clone, serde::Deserialize)]
struct Line {
    when: u64,
    amount: i64,
    category: String,
    paid_by: String,
    note: String,
}

fn get_or_default<T: serde::de::DeserializeOwned + Default>(
    path: &[KeyPart],
) -> Result<T, StateError> {
    match state_get::<T>(path) {
        Ok(v) => Ok(v),
        Err(StateError::StateDeserialize(value::Error::EndOfRows)) => Ok(T::default()),
        Err(err) => Err(err),
    }
}

view_app!(handle);

fn handle(request: &ViewRequest) -> ViewResponse {
    let settings = Settings::of(request);
    let months: BTreeMap<String, Tally> = match get_or_default(key_path!("months")) {
        Ok(months) => months,
        Err(err) => {
            return ViewResponse::text(format!(
                "Couldn't read the expenses ({err}). Is this view set up with the expense report \
                 program?"
            ))
            .status(500);
        }
    };
    let path = request.path.trim_matches('/');
    if path.is_empty() {
        return ViewResponse::html(index(request, &settings, &months));
    }
    let Some(tally) = months.get(path) else {
        return ViewResponse::html(page(
            &settings.title,
            &format!("<p>There are no expenses in {}.</p>", escape(path)),
        ))
        .status(404);
    };
    let mut lines: Vec<Line> = get_or_default(key_path!("lines", path)).unwrap_or_default();
    lines.sort_by_key(|line| line.when);
    let month = Month {
        key: path,
        tally: *tally,
        lines: &lines,
    };
    match request.query("format") {
        Some("csv") => ViewResponse::new("text/csv; charset=utf-8", month.csv())
            .download(&format!("expenses-{path}.csv")),
        Some("pdf") => ViewResponse::new("application/pdf", month.pdf(&settings))
            .download(&format!("expenses-{path}.pdf")),
        _ => ViewResponse::html(month.html(request, &settings)),
    }
}

struct Settings {
    title: String,
    currency: String,
}

impl Settings {
    fn of(request: &ViewRequest) -> Self {
        let set = |name| request.param(name).map(str::trim).filter(|v| !v.is_empty());
        Settings {
            title: set("title").unwrap_or("Expenses").to_string(),
            currency: set("currency").unwrap_or_default().to_string(),
        }
    }

    fn money(&self, cents: i64) -> String {
        let amount = format!("{}.{:02}", cents / 100, (cents % 100).abs());
        if self.currency.is_empty() {
            amount
        } else {
            format!("{amount} {}", self.currency)
        }
    }
}

fn index(request: &ViewRequest, settings: &Settings, months: &BTreeMap<String, Tally>) -> String {
    let mut body = String::new();
    if months.is_empty() {
        body.push_str("<p>No expenses yet.</p>");
    } else {
        body.push_str("<table><thead><tr><th>Month</th><th>Expenses</th><th class=n>Total</th></tr></thead><tbody>");
        for (key, tally) in months.iter().rev() {
            body.push_str(&format!(
                "<tr><td><a href=\"{base}/{key}\">{name}</a></td><td>{count}</td><td class=n>{total}</td></tr>",
                base = request.base,
                name = month_name(key),
                count = tally.count,
                total = escape(&settings.money(tally.total)),
            ));
        }
        body.push_str("</tbody></table>");
    }
    page(&settings.title, &body)
}

struct Month<'a> {
    key: &'a str,
    tally: Tally,
    lines: &'a [Line],
}

impl Month<'_> {
    /// The month's subtotals by what `by` says, largest first.
    fn subtotals(&self, by: impl Fn(&Line) -> &str) -> Vec<(String, i64, usize)> {
        let mut groups: BTreeMap<&str, (i64, usize)> = BTreeMap::new();
        for line in self.lines {
            let group = groups.entry(by(line)).or_default();
            group.0 += line.amount;
            group.1 += 1;
        }
        let mut groups: Vec<_> = groups
            .into_iter()
            .map(|(name, (total, count))| (name.to_string(), total, count))
            .collect();
        groups.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        groups
    }

    fn html(&self, request: &ViewRequest, settings: &Settings) -> String {
        let here = format!("{}/{}", request.base, self.key);
        let mut body = format!(
            "<p><a href=\"{base}/\">All months</a> · <a href=\"{here}?format=csv\">CSV</a> · \
             <a href=\"{here}?format=pdf\">PDF</a></p><h2>{name}: {total} in {count}</h2>",
            base = request.base,
            name = month_name(self.key),
            total = escape(&settings.money(self.tally.total)),
            count = expenses(self.tally.count as usize),
        );
        body.push_str("<table><thead><tr><th>When</th><th>What</th><th>Category</th><th>Paid by</th><th class=n>Amount</th></tr></thead><tbody>");
        for line in self.lines {
            body.push_str(&format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td class=n>{}</td></tr>",
                day_and_time(line.when),
                escape(&line.note),
                escape(&line.category),
                escape(&line.paid_by),
                escape(&settings.money(line.amount)),
            ));
        }
        body.push_str("</tbody></table>");
        for (heading, groups) in [
            ("By category", self.subtotals(|l| &l.category)),
            ("Paid by", self.subtotals(|l| &l.paid_by)),
        ] {
            body.push_str(&format!("<h3>{heading}</h3><table><tbody>"));
            for (name, total, count) in groups {
                body.push_str(&format!(
                    "<tr><td>{}</td><td>{}</td><td class=n>{}</td></tr>",
                    escape(&name),
                    expenses(count),
                    escape(&settings.money(total)),
                ));
            }
            body.push_str("</tbody></table>");
        }
        page(&settings.title, &body)
    }

    fn csv(&self) -> String {
        let field = |s: &str| {
            if s.contains([',', '"', '\n']) {
                format!("\"{}\"", s.replace('"', "\"\""))
            } else {
                s.to_string()
            }
        };
        let mut csv = String::from("when,amount,category,paid_by,note\n");
        for line in self.lines {
            csv.push_str(&format!(
                "{},{}.{:02},{},{},{}\n",
                iso_time(line.when),
                line.amount / 100,
                line.amount % 100,
                field(&line.category),
                field(&line.paid_by),
                field(&line.note),
            ));
        }
        csv
    }

    fn pdf(&self, settings: &Settings) -> Vec<u8> {
        let mut doc = pdf::Document::new();
        doc.heading(&format!("{}: {}", settings.title, month_name(self.key)));
        doc.line(&format!(
            "{} in {}",
            settings.money(self.tally.total),
            expenses(self.tally.count as usize)
        ));
        doc.gap();
        for line in self.lines {
            let what = if line.note.is_empty() {
                line.category.clone()
            } else {
                format!("{} ({})", line.note, line.category)
            };
            doc.columns(&[
                (day_and_time(line.when), 0.),
                (what, 90.),
                (line.paid_by.clone(), 330.),
                (settings.money(line.amount), 430.),
            ]);
        }
        for (heading, groups) in [
            ("By category", self.subtotals(|l| &l.category)),
            ("Paid by", self.subtotals(|l| &l.paid_by)),
        ] {
            doc.gap();
            doc.subheading(heading);
            for (name, total, count) in groups {
                doc.columns(&[
                    (name, 0.),
                    (expenses(count), 200.),
                    (settings.money(total), 430.),
                ]);
            }
        }
        doc.finish()
    }
}

/// A page with the view's style.
fn page(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html lang=en><head><meta charset=utf-8>\
         <meta name=viewport content=\"width=device-width, initial-scale=1\">\
         <title>{title}</title><style>{STYLE}</style></head>\
         <body><main><h1>{title}</h1>{body}</main></body></html>",
        title = escape(title),
    )
}

const STYLE: &str = "\
body{font:16px/1.5 system-ui,sans-serif;margin:0;background:#f6f6f4;color:#1c1c1a}\
main{max-width:52rem;margin:0 auto;padding:1.5rem 1rem}\
h1{margin:0 0 .5rem}h2{margin:1.5rem 0 .5rem}h3{margin:1.5rem 0 .25rem}\
a{color:#2e7d32}\
table{width:100%;border-collapse:collapse;background:#fff;border-radius:8px;overflow:hidden}\
th,td{text-align:left;padding:.5rem .75rem;border-bottom:1px solid #e4e4e0}\
th{font-weight:600;background:#efefeb}.n{text-align:right;white-space:nowrap}\
@media (prefers-color-scheme:dark){body{background:#151514;color:#e8e8e4}\
table{background:#1f1f1d}th{background:#262624}th,td{border-color:#33332f}a{color:#81c784}}";

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn expenses(count: usize) -> String {
    match count {
        1 => "1 expense".to_string(),
        n => format!("{n} expenses"),
    }
}

// Dates, in UTC

/// `secs` since the unix epoch as (year, month, day, hour, minute).
fn civil(secs: u64) -> (i64, i64, i64, u64, u64) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Howard Hinnant's civil_from_days
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day, rem / 3600, rem % 3600 / 60)
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// A `yyyy-mm` month as people say it: "December 2026".
fn month_name(key: &str) -> String {
    let (year, month) = key.split_once('-').unwrap_or((key, "1"));
    let month = month.parse::<usize>().unwrap_or(1).clamp(1, 12);
    format!("{} {}", MONTHS[month - 1], escape(year))
}

/// "3 Dec, 14:05"
fn day_and_time(secs: u64) -> String {
    let (_, month, day, hour, minute) = civil(secs);
    format!(
        "{day} {}, {hour:02}:{minute:02}",
        &MONTHS[month as usize - 1][..3]
    )
}

/// "2026-12-03T14:05:00Z"
fn iso_time(secs: u64) -> String {
    let (year, month, day, hour, minute) = civil(secs);
    format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{:02}Z",
        secs % 60
    )
}
