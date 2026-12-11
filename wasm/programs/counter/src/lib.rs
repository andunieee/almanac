use rigatonn_common::{
    entry::{Entry, FromValue},
    key::KeyPart,
    key_path,
};
use rigatonn_wasm_shared::{
    StateError,
    logger::Logger,
    return_err, return_skip, state_decr, state_get, state_incr,
    ui::{
        Action, EntryOutcome, EntryRequest, EntryResult, EntryValues, Handler, Map, Outbox, Ui,
        Value, add_entry, button, cel, column, input, json, row, text,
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

fn update(entry: &Entry) -> Result<(), anyhow::Error> {
    let amount = match entry.get_raw_value("amount") {
        None => 1,
        Some(value) => {
            i64::from_value(value).ok_or_else(|| anyhow::anyhow!("amount must be an integer"))?
        }
    };
    match entry.kind.as_str() {
        "increase" => state_incr(key_path!("counter"), amount)?,
        "decrease" => state_decr(key_path!("counter"), amount)?,
        _ => {}
    };

    Ok(())
}

// UI

fn counter() -> i64 {
    state_get::<i64>(key_path!("counter")).unwrap_or(0)
}

#[derive(Default)]
struct CounterUi;

ui_app!(CounterUi);

impl Ui for CounterUi {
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
        // these two go to the program, which turns them into entries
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
