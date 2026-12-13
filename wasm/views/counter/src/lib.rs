//! The counter example's view: the count, and buttons that ask for `increase` and `decrease`
//! entries by the amount typed.

use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    state_get,
    view::{
        Action, EntryOutcome, EntryRequest, EntryResult, EntryValues, Handler, Map, Outbox, Value,
        View, add_entry, button, cel, column, input, json, row, text,
    },
    view_app,
};

fn counter() -> i64 {
    state_get::<i64>(key_path!("counter")).unwrap_or(0)
}

#[derive(Default)]
struct CounterView;

view_app!(CounterView);

impl View for CounterView {
    fn hello(&mut self, out: &mut Outbox, _signals: &Map<String, Value>) {
        out.signal(json!({ "count": counter(), "amount": 1 }));
        // a cleared or unparsable amount is removed from the signals
        let label = |sign: &str| {
            cel(format!(
                "has(s.amount) ? '{sign} ' + string(s.amount) : '{sign}'"
            ))
        };
        let no_amount = cel("!has(s.amount)");
        out.element(column("main"));
        out.element(text("title").parent("main").variant("h1").text("Counter"));
        out.element(
            text("value")
                .parent("main")
                .variant("h2")
                .text(cel("'Count: ' + string(s.count)")),
        );
        out.element(
            input("amount")
                .parent("main")
                .variant("number")
                .label("Amount")
                .bind("amount")
                .error(cel("has(s.amount) ? '' : 'The amount must be a number'")),
        );
        out.element(row("buttons").parent("main"));
        // these two go to the view, which turns them into entries
        out.element(
            button("decrease")
                .parent("buttons")
                .label(label("−"))
                .disabled(no_amount.clone())
                .on_press(Handler::action("decrease")),
        );
        out.element(
            button("increase")
                .parent("buttons")
                .variant("primary")
                .label(label("+"))
                .disabled(no_amount)
                .on_press(Handler::action("increase")),
        );
        // and this one only matters to the view: the renderer handles it on its own
        out.element(
            button("reset")
                .parent("buttons")
                .variant("plain")
                .label("Reset amount")
                .on_press(Handler::patch(json!({ "amount": 1 }))),
        );
        out.element(
            text("status")
                .parent("main")
                .variant("caption")
                .text(cel("has(s.status) ? s.status : ''"))
                .visible(cel("has(s.status)")),
        );
    }

    fn action(&mut self, _out: &mut Outbox, action: &Action) {
        let kind = match action.name.as_str() {
            kind @ ("increase" | "decrease") => kind,
            other => return log::warn!("unknown action {other}"),
        };
        let mut values = EntryValues::new();
        if let Some(amount) = action.signal("amount") {
            values = values.with("amount", amount.clone());
        }
        add_entry(&EntryRequest::new(kind, values));
    }

    fn state_changed(&mut self, out: &mut Outbox) {
        out.signal(json!({ "count": counter() }));
    }

    fn entry(&mut self, out: &mut Outbox, result: &EntryResult) {
        match &result.outcome {
            EntryOutcome::Id(_) => out.signal(json!({ "status": null })),
            EntryOutcome::Error(error) => out.signal(json!({
                "status": format!("Couldn't change the counter: {error}")
            })),
        }
    }
}
