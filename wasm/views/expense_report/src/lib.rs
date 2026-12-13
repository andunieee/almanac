//! The `expenses` example's report view: each month's expenses in order, with what was spent on
//! each category and what each person paid. The `expense_stats` view shows the same state as
//! numbers instead.

use std::collections::BTreeMap;

use rigatonn_common::{key::KeyPart, key_path, value};
use rigatonn_wasm_shared::{
    StateError, state_get,
    view::{
        Action, EntryOutcome, EntryRequest, EntryResult, EntryValues, Handler, Map, Outbox, View,
        add_entry, button, card, cel, column, input, json, list, notice, row, select, text,
    },
    view_app,
};

// What the expenses example keeps in its state

/// How much, in how many expenses.
#[derive(Debug, Clone, Copy, Default, serde::Deserialize, serde::Serialize)]
struct Tally {
    total: i64,
    count: i64,
}

/// An expense in its month's report.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
struct Line {
    /// when it happened, in seconds since the unix epoch
    when: u64,
    amount: i64,
    category: String,
    paid_by: String,
    note: String,
}

/// Reads a value that's missing until something is first written there.
fn get_or_default<T: serde::de::DeserializeOwned + Default>(
    path: &[KeyPart],
) -> Result<T, StateError> {
    match state_get::<T>(path) {
        Ok(v) => Ok(v),
        Err(StateError::StateDeserialize(value::Error::EndOfRows)) => Ok(T::default()),
        Err(err) => Err(err),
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
    format!("{} {year}", MONTHS[month - 1])
}

/// The day and time of `secs`: "3 Dec, 14:05".
fn day_and_time(secs: u64) -> String {
    let (_, month, day, hour, minute) = civil(secs);
    format!(
        "{day} {}, {hour:02}:{minute:02}",
        &MONTHS[month as usize - 1][..3]
    )
}

// view

fn money(cents: i64) -> String {
    format!("{}.{:02}", cents / 100, cents % 100)
}

fn expenses(count: usize) -> String {
    match count {
        1 => "1 expense".to_string(),
        n => format!("{n} expenses"),
    }
}

#[derive(Default)]
struct ReportView {
    /// the month shown, `yyyy-mm`
    month: Option<String>,
    /// the newest month there was when the report was last shown
    newest: Option<String>,
    /// how many rows of each list were sent
    line_rows: usize,
    category_rows: usize,
    people_rows: usize,
}

view_app!(ReportView);

impl View for ReportView {
    fn hello(&mut self, out: &mut Outbox, _signals: &Map<String, serde_json::Value>) {
        out.signal(json!({ "new": {} }));
        out.element(column("main"));
        out.element(
            text("title")
                .parent("main")
                .variant("h1")
                .text("Expense report"),
        );
        out.element(
            select("month")
                .parent("main")
                .label("Month")
                .bind("month")
                .on_change(Handler::action("showMonth")),
        );
        out.element(text("summary").parent("main").variant("h2"));

        out.element(card("lines_card").parent("main").title("Expenses"));
        out.element(
            list("lines")
                .parent("lines_card")
                .empty("No expenses this month"),
        );
        out.element(card("categories_card").parent("main").title("By category"));
        out.element(list("categories").parent("categories_card"));
        out.element(card("people_card").parent("main").title("Paid by"));
        out.element(list("people").parent("people_card"));

        expense_form(out);
        self.show_report(out);
    }

    fn action(&mut self, out: &mut Outbox, action: &Action) {
        match action.name.as_str() {
            "showMonth" => {
                self.month = action
                    .signal("month")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string);
                self.show_report(out);
            }
            "addExpense" => add_expense(out, action),
            other => log::warn!("unknown action {other}"),
        }
    }

    fn state_changed(&mut self, out: &mut Outbox) {
        self.show_report(out);
    }

    fn entry(&mut self, out: &mut Outbox, result: &EntryResult) {
        expense_added(out, result);
    }
}

impl ReportView {
    /// Shows the months there are to pick from and the report of the one picked: the newest
    /// unless another was, and a newer one once it's there if the newest was showing.
    fn show_report(&mut self, out: &mut Outbox) {
        let months: BTreeMap<String, Tally> =
            get_or_default(key_path!("months")).unwrap_or_default();
        let newest = months.keys().next_back().cloned();
        let following = self.month.is_none() || self.month == self.newest;
        if following || !self.month.as_ref().is_some_and(|m| months.contains_key(m)) {
            self.month = newest.clone();
        }
        self.newest = newest;
        let options: Vec<_> = months
            .keys()
            .rev()
            .map(|key| json!({ "value": key, "label": month_name(key) }))
            .collect();
        out.element(
            select("month")
                .parent("main")
                .label("Month")
                .bind("month")
                .options(options)
                .visible(!months.is_empty())
                .on_change(Handler::action("showMonth")),
        );
        out.signal(json!({ "month": self.month }));

        let lines: Vec<Line> = match &self.month {
            Some(month) => get_or_default(key_path!("lines", month.as_str())).unwrap_or_default(),
            None => vec![],
        };
        let total: i64 = lines.iter().map(|line| line.amount).sum();
        out.element(
            text("summary")
                .parent("main")
                .variant("h2")
                .text(match &self.month {
                    Some(month) => format!(
                        "{}: {} in {}",
                        month_name(month),
                        money(total),
                        expenses(lines.len())
                    ),
                    None => "No expenses yet".to_string(),
                }),
        );

        // every expense, in the order they happened
        let mut ordered: Vec<&Line> = lines.iter().collect();
        ordered.sort_by_key(|line| line.when);
        for (i, line) in ordered.iter().enumerate() {
            let id = format!("line-{i}");
            out.element(column(&id).parent("lines"));
            out.element(row(format!("{id}-top")).parent(&id).justify("between"));
            out.element(
                text(format!("{id}-title"))
                    .parent(format!("{id}-top"))
                    .text(if line.note.is_empty() {
                        line.category.clone()
                    } else {
                        line.note.clone()
                    }),
            );
            out.element(
                text(format!("{id}-amount"))
                    .parent(format!("{id}-top"))
                    .text(money(line.amount)),
            );
            out.element(
                text(format!("{id}-detail"))
                    .parent(&id)
                    .variant("caption")
                    .text(format!(
                        "{}, {}, paid by {}",
                        day_and_time(line.when),
                        line.category,
                        line.paid_by
                    )),
            );
        }
        for i in ordered.len()..self.line_rows {
            out.remove(format!("line-{i}"));
        }
        self.line_rows = ordered.len();

        self.category_rows = subtotals(out, "categories", self.category_rows, &lines, |line| {
            &line.category
        });
        self.people_rows = subtotals(out, "people", self.people_rows, &lines, |line| {
            &line.paid_by
        });
    }
}

/// Lists in `list` the month's subtotals by what `by` says, largest first, replacing the
/// `shown` rows there were. Returns how many there are now.
fn subtotals(
    out: &mut Outbox,
    list: &str,
    shown: usize,
    lines: &[Line],
    by: impl Fn(&Line) -> &String,
) -> usize {
    let mut groups: BTreeMap<&String, (i64, usize)> = BTreeMap::new();
    for line in lines {
        let group = groups.entry(by(line)).or_default();
        group.0 += line.amount;
        group.1 += 1;
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by(|a, b| b.1.0.cmp(&a.1.0).then_with(|| a.0.cmp(b.0)));
    for (i, (name, (total, count))) in groups.iter().enumerate() {
        let id = format!("{list}-{i}");
        out.element(row(&id).parent(list).justify("between"));
        out.element(
            text(format!("{id}-name"))
                .parent(&id)
                .text(format!("{name} ({})", expenses(*count))),
        );
        out.element(text(format!("{id}-total")).parent(&id).text(money(*total)));
    }
    for i in groups.len()..shown {
        out.remove(format!("{list}-{i}"));
    }
    groups.len()
}

// The form for a new expense, the same in both expense views

fn expense_form(out: &mut Outbox) {
    let amount_ok = "has(s.new.amount) && s.new.amount > 0";
    let filled = "has(s.new.category) && size(s.new.category) > 0 \
                  && has(s.new.paid_by) && size(s.new.paid_by) > 0";
    out.element(card("new").parent("main").title("New expense"));
    out.element(
        input("new_amount")
            .parent("new")
            .variant("number")
            .label("Amount")
            .bind("new.amount")
            .error(cel(format!(
                "!has(s.new.amount) || {amount_ok} ? '' : 'More than nothing'"
            ))),
    );
    out.element(
        input("new_category")
            .parent("new")
            .label("Category")
            .placeholder("Food, rent, travel…")
            .bind("new.category"),
    );
    out.element(
        input("new_paid_by")
            .parent("new")
            .label("Paid by")
            .bind("new.paid_by"),
    );
    out.element(
        input("new_note")
            .parent("new")
            .label("Note")
            .placeholder("What it was")
            .bind("new.note"),
    );
    out.element(
        button("new_add")
            .parent("new")
            .variant("primary")
            .label("Add expense")
            .disabled(cel(format!("!({amount_ok}) || !({filled})")))
            .on_press(Handler::action("addExpense")),
    );
    out.element(
        notice("status")
            .parent("main")
            .text(cel("has(s.status) ? s.status : ''"))
            .variant(cel("has(s.failed) && s.failed ? 'failure' : 'success'"))
            .visible(cel("has(s.status)")),
    );
}

fn add_expense(out: &mut Outbox, action: &Action) {
    let field = |name: &str| {
        action
            .signal(&format!("new.{name}"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let Some(amount) = action
        .signal("new.amount")
        .and_then(serde_json::Value::as_f64)
        .map(|amount| (amount * 100.).round() as i64)
        .filter(|cents| *cents > 0)
    else {
        return status(out, "How much was it?", true);
    };
    let values = EntryValues::new()
        .with("amount", amount)
        .with("category", field("category"))
        .with("paid_by", field("paid_by"));
    let note = field("note");
    let values = if note.is_empty() {
        values
    } else {
        values.with("note", note)
    };
    add_entry(&EntryRequest::new("expense", values));
}

/// Clears the form once the expense is in, but for who paid, who likely pays the next one too.
fn expense_added(out: &mut Outbox, result: &EntryResult) {
    match &result.outcome {
        EntryOutcome::Id(_) => {
            out.signal(json!({ "new": { "amount": null, "category": null, "note": null } }));
            status(out, "Expense added", false);
        }
        EntryOutcome::Error(error) => {
            status(out, &format!("Couldn't add the expense: {error}"), true)
        }
    }
}

fn status(out: &mut Outbox, text: &str, failed: bool) {
    out.signal(json!({ "status": text, "failed": failed }));
}
