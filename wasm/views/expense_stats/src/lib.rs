//! The `expenses` example's stats view: how much was spent, on what, and who paid how much of it.
//! The `expense_report` view shows the same state month by month instead.

use std::collections::BTreeMap;

use rigatonn_common::{key::KeyPart, key_path, value};
use rigatonn_wasm_shared::{
    StateError, state_get,
    view::{
        Action, EntryOutcome, EntryRequest, EntryResult, EntryValues, Handler, Map, Outbox, View,
        add_entry, button, card, cel, column, input, json, list, notice, progress, row, text,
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

/// The tallies under `path`, largest first.
fn tallies(path: &[KeyPart]) -> Vec<(String, Tally)> {
    let map: BTreeMap<String, Tally> = get_or_default(path).unwrap_or_default();
    let mut tallies: Vec<_> = map.into_iter().collect();
    tallies.sort_by(|a, b| b.1.total.cmp(&a.1.total).then_with(|| a.0.cmp(&b.0)));
    tallies
}

// view

fn money(cents: i64) -> String {
    let sign = if cents < 0 { "−" } else { "" };
    let cents = cents.unsigned_abs();
    format!("{sign}{}.{:02}", cents / 100, cents % 100)
}

fn percent(part: i64, whole: i64) -> String {
    if whole == 0 {
        return "0%".into();
    }
    format!("{}%", (part * 100 + whole / 2) / whole)
}

#[derive(Default)]
struct StatsView {
    /// how many rows of each list were sent
    category_rows: usize,
    people_rows: usize,
}

view_app!(StatsView);

impl View for StatsView {
    fn hello(&mut self, out: &mut Outbox, _signals: &Map<String, serde_json::Value>) {
        out.signal(json!({ "new": {} }));
        out.element(column("main"));
        out.element(
            text("title")
                .parent("main")
                .variant("h1")
                .text("Expense stats"),
        );
        out.element(text("spent").parent("main").variant("h2"));
        out.element(text("summary").parent("main").variant("caption"));

        out.element(card("categories_card").parent("main").title("By category"));
        out.element(
            list("categories")
                .parent("categories_card")
                .empty("No expenses yet"),
        );

        out.element(card("people_card").parent("main").title("Who paid"));
        out.element(
            list("people")
                .parent("people_card")
                .empty("No expenses yet"),
        );

        expense_form(out);
        self.show_state(out);
    }

    fn action(&mut self, out: &mut Outbox, action: &Action) {
        match action.name.as_str() {
            "addExpense" => add_expense(out, action),
            other => log::warn!("unknown action {other}"),
        }
    }

    fn state_changed(&mut self, out: &mut Outbox) {
        self.show_state(out);
    }

    fn entry(&mut self, out: &mut Outbox, result: &EntryResult) {
        expense_added(out, result);
    }
}

impl StatsView {
    fn show_state(&mut self, out: &mut Outbox) {
        let all: Tally = get_or_default(key_path!("all")).unwrap_or_default();
        let largest: i64 = get_or_default(key_path!("largest")).unwrap_or_default();
        out.element(
            text("spent")
                .parent("main")
                .variant("h2")
                .text(format!("{} spent", money(all.total))),
        );
        out.element(
            text("summary")
                .parent("main")
                .variant("caption")
                .text(match all.count {
                    0 => "No expenses yet".to_string(),
                    1 => "1 expense".to_string(),
                    n => format!(
                        "{n} expenses, {} on average, {} the largest",
                        money(all.total / n),
                        money(largest)
                    ),
                }),
        );

        let categories = tallies(key_path!("categories"));
        for (i, (name, tally)) in categories.iter().enumerate() {
            let id = format!("category-{i}");
            share_row(out, "categories", &id, name, *tally, all.total);
            out.element(
                text(format!("{id}-detail"))
                    .parent(&id)
                    .variant("caption")
                    .text(format!(
                        "{} of the spending, {} on average",
                        percent(tally.total, all.total),
                        money(tally.total / tally.count.max(1))
                    )),
            );
        }
        for i in categories.len()..self.category_rows {
            out.remove(format!("category-{i}"));
        }
        self.category_rows = categories.len();

        // what each paid against an even split between everybody who paid something
        let people = tallies(key_path!("people"));
        let even = all.total / (people.len() as i64).max(1);
        for (i, (name, tally)) in people.iter().enumerate() {
            let id = format!("person-{i}");
            share_row(out, "people", &id, name, *tally, all.total);
            let balance = tally.total - even;
            out.element(
                text(format!("{id}-detail"))
                    .parent(&id)
                    .variant("caption")
                    .text(match balance {
                        0 => "Paid an even share".to_string(),
                        b if b > 0 => format!("Paid {} more than an even share", money(b)),
                        b => format!("Paid {} less than an even share", money(-b)),
                    }),
            );
        }
        for i in people.len()..self.people_rows {
            out.remove(format!("person-{i}"));
        }
        self.people_rows = people.len();
    }
}

/// A row of a list: a name with its total, and a bar of its share of `whole`.
fn share_row(out: &mut Outbox, list: &str, id: &str, name: &str, tally: Tally, whole: i64) {
    out.element(column(id).parent(list));
    out.element(row(format!("{id}-line")).parent(id).justify("between"));
    out.element(
        text(format!("{id}-name"))
            .parent(format!("{id}-line"))
            .text(name),
    );
    out.element(
        text(format!("{id}-total"))
            .parent(format!("{id}-line"))
            .text(format!(
                "{} in {}",
                money(tally.total),
                match tally.count {
                    1 => "1 expense".to_string(),
                    n => format!("{n} expenses"),
                }
            )),
    );
    let share = if whole == 0 {
        0.
    } else {
        tally.total as f64 / whole as f64
    };
    out.element(progress(format!("{id}-share")).parent(id).value(share));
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
