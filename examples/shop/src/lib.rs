use anyhow::anyhow;
use rigatonn_common::{entry::Entry, key::KeyPart, key_path, value};
use rmpv::Value;

use rigatonn_wasm_shared::{
    StateError,
    form::{Form, FormSchema, KeyForm, KindForm, SuggestRequest, Suggestion},
    form_app,
    logger::Logger,
    return_err, return_skip, state_get, state_incr, state_push, state_set,
    ui::{
        Action, EntryOutcome, EntryRequest, EntryResult, EntryValues, Handler, Map, Outbox, Ui,
        add_entry, button, card, cel, column, input, json, list, notice, row, text,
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

#[derive(Debug, serde::Deserialize, serde::Serialize, Default)]
#[allow(dead_code)]
struct State {
    sales: Vec<Sale>,
    items: Vec<Item>,
    next_item: u32,
    /// how many sales there are, so the UI can read the last few without reading them all
    sale_count: u32,
    /// revenue of all sales, in cents
    revenue_total: u64,
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
struct Sale {
    date: u64,
    entries: Vec<SaleEntry>,
    revenue: u32,
    discount: u32,
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
struct SaleEntry {
    item_ref: u32,
    quantity: u32,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
struct Item {
    name: String,
    price: u32,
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

fn update(entry: &Entry) -> Result<(), anyhow::Error> {
    match entry.kind.as_str() {
        "item" => {
            let mut price: Option<u32> = None;
            let mut name: Option<String> = None;

            for (tag, value) in &entry.values {
                match tag.as_str() {
                    "price" => match value {
                        Value::Integer(p) => {
                            price = Some(p.as_u64().ok_or_else(|| anyhow!("invalid price"))? as u32)
                        }
                        _ => anyhow::bail!("the price must be a whole number of cents"),
                    },
                    "name" => match value {
                        Value::String(s) => {
                            name = s.as_str().map(str::to_string);
                        }
                        _ => anyhow::bail!("invalid name type"),
                    },
                    other => anyhow::bail!("unexpected item field '{other}'"),
                }
            }

            match (price, name) {
                (Some(price), Some(name)) if !name.trim().is_empty() => {
                    let next_item: u32 = get_or_default(key_path!("next_item"))?;
                    state_set(key_path!("items", next_item), Item { price, name })?;
                    state_set(key_path!("next_item"), next_item + 1)?;
                }
                (None, _) => anyhow::bail!("invalid item registration: missing price"),
                _ => anyhow::bail!("invalid item registration: missing name"),
            }
        }
        "sale" => {
            let mut sale = Sale {
                date: entry.when(),
                entries: Vec::with_capacity(entry.values.len()),
                revenue: 0,
                discount: 0,
            };
            let mut actual_paid: Option<u32> = None;

            for (tag, value) in &entry.values {
                match tag.as_str() {
                    "item" => match value {
                        Value::Map(map) => {
                            let mut sale_entry = SaleEntry {
                                item_ref: 0,
                                quantity: 1,
                            };

                            for (k, v) in map {
                                match k.as_str() {
                                    Some("id") => {
                                        sale_entry.item_ref = v
                                            .as_u64()
                                            .ok_or_else(|| anyhow!("id must be integer"))?
                                            as u32;
                                    }
                                    Some("quantity") => {
                                        sale_entry.quantity = v
                                            .as_u64()
                                            .ok_or_else(|| anyhow!("quantity must be integer"))?
                                            as u32
                                    }
                                    _ => anyhow::bail!("unexpected field"),
                                }
                            }
                            if let Ok(item) =
                                state_get::<Item>(key_path!("items", sale_entry.item_ref))
                            {
                                sale.revenue = item
                                    .price
                                    .checked_mul(sale_entry.quantity)
                                    .and_then(|total| sale.revenue.checked_add(total))
                                    .ok_or_else(|| anyhow!("sale total overflows"))?;
                            } else {
                                anyhow::bail!("item not found");
                            }

                            sale.entries.push(sale_entry);
                        }
                        _ => anyhow::bail!("item must be mapping"),
                    },
                    "actual_paid" => {
                        actual_paid = Some(
                            value
                                .as_u64()
                                .ok_or_else(|| anyhow!("actual_paid must be integer"))?
                                as u32,
                        );
                    }
                    _ => anyhow::bail!("unexpected value"),
                }
            }

            if let Some(actual) = actual_paid {
                sale.discount = sale
                    .revenue
                    .checked_sub(actual)
                    .ok_or_else(|| anyhow!("paid more than the total amount"))?;
                sale.revenue = actual;
                state_incr(key_path!("revenue_total"), sale.revenue as i64)?;
                state_incr(key_path!("sale_count"), 1)?;
                state_push(key_path!("sales"), sale)?;
            } else {
                anyhow::bail!("invalid sale declaration");
            }
        }
        _ => {}
    };

    Ok(())
}

// UI
//
// The program shows its items, a cart, a form for new items and the latest sales. The cart is
// view state: it only lives in this UI session's memory until it's checked out as a sale.
// Lists have one element per row, which the program adds, replaces and removes as they change.

/// how many of the latest sales are shown
const RECENT_SALES: u32 = 10;

fn money(cents: u64) -> String {
    format!("${}.{:02}", cents / 100, cents % 100)
}

fn items() -> Vec<Item> {
    get_or_default(key_path!("items")).unwrap_or_default()
}

/// `secs` since the unix epoch as `yyyy-mm-dd hh:mm`, in UTC.
fn date(secs: u64) -> String {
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
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60
    )
}

#[derive(Default)]
struct ShopUi {
    /// (item id, quantity)
    cart: Vec<(u32, u32)>,
    /// how many rows of each list were sent
    item_rows: usize,
    cart_rows: usize,
    /// the sales shown, newest first
    sale_rows: Vec<u32>,
}

ui_app!(ShopUi);

// Entry forms, for apps that edit entries themselves: items by name and price, and sales of
// items by their id, which the suggestions name.

struct ShopForm;

form_app!(ShopForm);

impl Form for ShopForm {
    fn schema() -> FormSchema {
        FormSchema {
            kinds: vec![
                KindForm::new("item")
                    .key(KeyForm::new("name").required())
                    .key(KeyForm::new("price").required()),
                KindForm::new("sale")
                    .key(KeyForm::new("item").required())
                    .key(KeyForm::new("actual_paid").required()),
            ],
        }
    }

    fn suggest(request: &SuggestRequest) -> Vec<Suggestion> {
        let items = items();
        match (request.kind.as_str(), request.key.as_str()) {
            ("sale", "item") => {
                let prefix = request.prefix.to_lowercase();
                items
                    .iter()
                    .enumerate()
                    .filter(|(_, item)| item.name.to_lowercase().contains(&prefix))
                    .map(|(id, item)| {
                        Suggestion::new(json!({ "id": id, "quantity": 1 })).label(format!(
                            "{} {}",
                            item.name,
                            money(item.price as u64)
                        ))
                    })
                    .collect()
            }
            // what the items so far add up to
            ("sale", "actual_paid") => {
                let total: u64 = request
                    .values
                    .0
                    .iter()
                    .filter(|(key, _)| key == "item")
                    .filter_map(|(_, item)| {
                        let price = items.get(item["id"].as_u64()? as usize)?.price as u64;
                        Some(price * item["quantity"].as_u64().unwrap_or(1))
                    })
                    .sum();
                vec![Suggestion::new(total).label(format!("the total, {}", money(total)))]
            }
            _ => Vec::new(),
        }
    }
}

impl Ui for ShopUi {
    fn hello(&mut self, out: &mut Outbox, _signals: &Map<String, serde_json::Value>) {
        out.signal(json!({ "new_item": {} }));
        out.element(column("main"));
        out.element(text("title").parent("main").variant("h1").text("Shop"));
        out.element(text("summary").parent("main"));
        out.element(
            notice("status")
                .parent("main")
                .text(cel("has(s.status) ? s.status : ''"))
                .variant(cel("has(s.failed) && s.failed ? 'failure' : 'success'"))
                .visible(cel("has(s.status)")),
        );

        // items, each with a button that puts it in the cart
        out.element(card("items_card").parent("main").title("Items"));
        out.element(list("items").parent("items_card").empty("No items yet"));

        // the cart; the program builds the sale entry itself, from the cart it keeps
        out.element(card("cart_card").parent("main").title("Cart"));
        out.element(list("cart").parent("cart_card").empty("The cart is empty"));
        out.element(text("cart_total").parent("cart_card"));
        out.element(
            input("paid")
                .parent("cart_card")
                .variant("number")
                .label("Paid (cents)")
                .bind("paid")
                .error(cel(
                    "has(s.paid) && s.paid >= 0 ? '' : 'How much was paid, in cents'",
                )),
        );
        out.element(row("cart_buttons").parent("cart_card"));
        out.element(
            button("checkout")
                .parent("cart_buttons")
                .variant("primary")
                .label("Record sale")
                .disabled(cel("!has(s.paid) || s.paid < 0"))
                .on_press(Handler::action("checkout")),
        );
        out.element(
            button("clear_cart")
                .parent("cart_buttons")
                .variant("plain")
                .label("Empty cart")
                .on_press(Handler::action("clearCart")),
        );

        // a new item
        let name_ok = "has(s.new_item.name) && size(s.new_item.name) > 0";
        let price_ok = "has(s.new_item.price) && s.new_item.price >= 0";
        out.element(card("new_item").parent("main").title("New item"));
        out.element(
            input("new_item_name")
                .parent("new_item")
                .label("Name")
                .bind("new_item.name"),
        );
        out.element(
            input("new_item_price")
                .parent("new_item")
                .variant("number")
                .label("Price (cents)")
                .bind("new_item.price")
                .error(cel(format!(
                    "!has(s.new_item.price) || {price_ok} ? '' : 'A price, in cents'"
                ))),
        );
        out.element(
            button("new_item_add")
                .parent("new_item")
                .label("Add item")
                .disabled(cel(format!("!({name_ok}) || !({price_ok})")))
                .on_press(Handler::action("addItem")),
        );

        // the latest sales
        out.element(card("sales_card").parent("main").title("Latest sales"));
        out.element(list("sales").parent("sales_card").empty("No sales yet"));

        self.show_state(out);
        self.show_cart(out, true);
    }

    fn action(&mut self, out: &mut Outbox, action: &Action) {
        let payload = |key: &str| action.payload.as_ref()?.get(key)?.as_u64();
        match action.name.as_str() {
            "addToCart" => {
                let Some(id) = payload("item") else { return };
                let id = id as u32;
                match self.cart.iter_mut().find(|(item, _)| *item == id) {
                    Some((_, quantity)) => *quantity += 1,
                    None => self.cart.push((id, 1)),
                }
                self.show_cart(out, true);
            }
            "removeFromCart" => {
                let Some(index) = payload("index") else {
                    return;
                };
                let index = index as usize;
                if let Some((_, quantity)) = self.cart.get_mut(index) {
                    *quantity -= 1;
                    if *quantity == 0 {
                        self.cart.remove(index);
                    }
                }
                self.show_cart(out, true);
            }
            "clearCart" => {
                self.cart.clear();
                self.show_cart(out, true);
            }
            "checkout" => {
                if self.cart.is_empty() {
                    return status(out, "The cart is empty", true);
                }
                let Some(paid) = action.signal("paid").and_then(serde_json::Value::as_u64) else {
                    return status(out, "How much was paid, in cents?", true);
                };
                let mut values = EntryValues::new();
                for &(id, quantity) in &self.cart {
                    values = values.with("item", json!({"id": id, "quantity": quantity}));
                }
                add_entry(&EntryRequest::new("sale", values.with("actual_paid", paid)));
            }
            "addItem" => {
                let name = action
                    .signal("new_item.name")
                    .and_then(serde_json::Value::as_str);
                let price = action
                    .signal("new_item.price")
                    .and_then(serde_json::Value::as_u64);
                let (Some(name), Some(price)) = (name, price) else {
                    return status(out, "The new item needs a name and a price", true);
                };
                let values = EntryValues::new().with("name", name).with("price", price);
                add_entry(&EntryRequest::new("item", values));
            }
            other => log::warn!("unknown action {other}"),
        }
    }

    fn state_changed(&mut self, out: &mut Outbox) {
        self.show_state(out);
        // names and prices may have changed
        self.show_cart(out, false);
    }

    fn entry(&mut self, out: &mut Outbox, result: &EntryResult) {
        match (&result.outcome, result.kind.as_str()) {
            (EntryOutcome::Id(_), "sale") => {
                self.cart.clear();
                self.show_cart(out, true);
                status(out, "Sale recorded", false);
            }
            (EntryOutcome::Id(_), "item") => {
                out.signal(json!({ "new_item": { "name": null, "price": null } }));
                status(out, "Item added", false);
            }
            (EntryOutcome::Id(_), _) => {}
            (EntryOutcome::Error(error), kind) => {
                status(out, &format!("Couldn't add the {kind}: {error}"), true)
            }
        }
    }
}

fn status(out: &mut Outbox, text: &str, failed: bool) {
    out.signal(json!({ "status": text, "failed": failed }));
}

impl ShopUi {
    /// Shows the items, the summary and the latest sales. Only those sales are read, however
    /// many there are.
    fn show_state(&mut self, out: &mut Outbox) {
        let items = items();
        for (id, item) in items.iter().enumerate() {
            let row_id = format!("item-{id}");
            out.element(row(&row_id).parent("items").justify("between"));
            out.element(
                text(format!("{row_id}-label"))
                    .parent(&row_id)
                    .text(format!("{}, {}", item.name, money(item.price.into()))),
            );
            out.element(
                button(format!("{row_id}-add"))
                    .parent(&row_id)
                    .label(format!("Add {}", item.name))
                    .on_press(Handler::action("addToCart").payload(json!({ "item": id }))),
            );
        }
        for id in items.len()..self.item_rows {
            out.remove(format!("item-{id}"));
        }
        self.item_rows = items.len();

        let sale_count: u32 = get_or_default(key_path!("sale_count")).unwrap_or_default();
        let revenue: u64 = get_or_default(key_path!("revenue_total")).unwrap_or_default();
        out.element(text("summary").parent("main").text(match sale_count {
            0 => "No sales yet".to_string(),
            1 => format!("1 sale, {} in revenue", money(revenue)),
            n => format!("{n} sales, {} in revenue", money(revenue)),
        }));

        let shown: Vec<u32> = (sale_count.saturating_sub(RECENT_SALES)..sale_count)
            .rev()
            .collect();
        if shown != self.sale_rows {
            for i in &self.sale_rows {
                out.remove(format!("sale-{i}"));
            }
            for &i in &shown {
                let Ok(sale) = state_get::<Sale>(key_path!("sales", i)) else {
                    continue;
                };
                let count: u32 = sale.entries.iter().map(|e| e.quantity).sum();
                out.element(text(format!("sale-{i}")).parent("sales").text(format!(
                    "{}: {} for {count} items",
                    date(sale.date),
                    money(sale.revenue.into())
                )));
            }
            self.sale_rows = shown;
        }
    }

    /// Shows the cart; `reset_paid` also puts its total in the "paid" field.
    fn show_cart(&mut self, out: &mut Outbox, reset_paid: bool) {
        let items = items();
        let mut total = 0u64;
        let mut rows = 0;
        for &(id, quantity) in &self.cart {
            let Some(item) = items.get(id as usize) else {
                continue;
            };
            let subtotal = u64::from(item.price) * u64::from(quantity);
            total += subtotal;
            let row_id = format!("cart-{rows}");
            out.element(row(&row_id).parent("cart").justify("between"));
            out.element(
                text(format!("{row_id}-label"))
                    .parent(&row_id)
                    .text(format!("{quantity} × {}, {}", item.name, money(subtotal))),
            );
            out.element(
                button(format!("{row_id}-remove"))
                    .parent(&row_id)
                    .variant("plain")
                    .label(format!("Remove {}", item.name))
                    .on_press(Handler::action("removeFromCart").payload(json!({ "index": rows }))),
            );
            rows += 1;
        }
        for i in rows..self.cart_rows {
            out.remove(format!("cart-{i}"));
        }
        self.cart_rows = rows;
        out.element(
            text("cart_total")
                .parent("cart_card")
                .before("paid")
                .text(format!("Total: {}", money(total))),
        );
        if reset_paid {
            out.signal(json!({ "paid": total }));
        }
    }
}
