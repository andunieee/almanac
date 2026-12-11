//! Shared expenses, reduced to numbers: how much was spent, on what, and who paid how much of
//! it. It runs on the same entries as the `expense_report` example, which lists them month by
//! month instead: both read every `expense` entry the same way, and each makes its own state of
//! them. Put both on a ledger to see the same entries two ways.

use std::collections::BTreeMap;

use anyhow::{anyhow, bail};
use rigatonn_common::{entry::Entry, key::KeyPart, key_path, value};
use rmpv::Value;

use rigatonn_wasm_shared::{
    StateError,
    logger::Logger,
    return_err, return_skip, state_get, state_incr, state_set,
    ui::{
        Action, EntryOutcome, EntryRequest, EntryResult, EntryValues, Handler, Map, Outbox, Ui,
        add_entry, button, card, cel, column, input, json, list, notice, progress, row, text,
    },
    ui_app,
};

static LOGGER: Logger = Logger;

#[unsafe(no_mangle)]
pub extern "C" fn init() {
    log::set_logger(&LOGGER).unwrap();
    log::set_max_level(log::LevelFilter::Debug);
}

#[unsafe(no_mangle)]
/// # Safety
///
/// `entry_ptr` must be valid for `entry_len` bytes and point to an encoded `Entry`.
pub unsafe extern "C" fn process(entry_ptr: *const u8, entry_len: usize) {
    let entry_slice = unsafe { core::slice::from_raw_parts(entry_ptr, entry_len) };
    let entry = rmp_serde::from_slice::<Entry>(entry_slice).expect("invalid entry");

    if let Err(err) = update(&entry) {
        // the state's errors are the program's own problem, so it halts; any other is about the
        // entry, which is left out
        let why = format!("{err:#}");
        if err.downcast_ref::<StateError>().is_some() {
            unsafe { return_err(why.as_ptr(), why.len()) }
        } else {
            unsafe { return_skip(why.as_ptr(), why.len()) }
        }
    }
}

// The entries, as both expense examples read them

/// The longest a category or a name may be, in bytes.
const MAX_NAME: usize = 40;

/// An `expense` entry: an amount in cents, what it was for, who paid it and maybe a note.
struct Expense {
    amount: i64,
    category: String,
    paid_by: String,
}

/// Reads an `expense` entry, or fails saying what's wrong with it. Other kinds are none.
fn expense(entry: &Entry) -> anyhow::Result<Option<Expense>> {
    if entry.kind != "expense" {
        return Ok(None);
    }
    let text = |name: &str| -> anyhow::Result<String> {
        match entry.get_raw_value(name) {
            None => Ok(String::new()),
            Some(Value::String(s)) => Ok(s.as_str().unwrap_or_default().trim().to_string()),
            Some(_) => bail!("the {} must be text", name.replace('_', " ")),
        }
    };
    let amount = entry
        .get_raw_value("amount")
        .ok_or_else(|| anyhow!("an expense needs an amount"))?
        .as_i64()
        .filter(|amount| *amount > 0)
        .ok_or_else(|| anyhow!("the amount must be a positive whole number of cents"))?;
    let named = |name: &str, what: &str| -> anyhow::Result<String> {
        let value = text(name)?;
        if value.is_empty() {
            bail!("an expense needs {what}");
        }
        if value.len() > MAX_NAME {
            bail!("{what} can't be longer than {MAX_NAME} characters");
        }
        Ok(value)
    };
    let category = named("category", "a category")?;
    let paid_by = named("paid_by", "who paid it")?;
    // the note is only shown in reports, but it has to be text
    text("note")?;
    Ok(Some(Expense {
        amount,
        category,
        paid_by,
    }))
}

// The state: totals, overall and by category and by who paid

/// How much, in how many expenses.
#[derive(Debug, Clone, Copy, Default, serde::Deserialize, serde::Serialize)]
struct Tally {
    total: i64,
    count: i64,
}

fn update(entry: &Entry) -> anyhow::Result<()> {
    let Some(expense) = expense(entry)? else {
        return Ok(());
    };
    let one = Tally {
        total: expense.amount,
        count: 1,
    };
    // incrementing a struct increments each of its fields
    state_incr(key_path!("all"), one)?;
    state_incr(key_path!("categories", expense.category.as_str()), one)?;
    state_incr(key_path!("people", expense.paid_by.as_str()), one)?;
    let largest: i64 = get_or_default(key_path!("largest"))?;
    if expense.amount > largest {
        state_set(key_path!("largest"), expense.amount)?;
    }
    Ok(())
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

// UI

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
struct StatsUi {
    /// how many rows of each list were sent
    category_rows: usize,
    people_rows: usize,
}

ui_app!(StatsUi);

impl Ui for StatsUi {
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

impl StatsUi {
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

// The form for a new expense, the same in both expense examples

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
