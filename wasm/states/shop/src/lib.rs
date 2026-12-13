//! A shop: `item` entries add an item with a `name` and a `price` (in cents), and `sale` entries
//! sell some of them (`item` values, `{id, quantity}`), for what was `actual_paid`. Its view is the
//! `shop` view example, and its schema the `shop` schema example.

use rigatonn_common::{key::KeyPart, key_path, value};
use rmpv::Value;

use rigatonn_wasm_shared::{
    StateError,
    state::{Entry, Stop},
    state_app, state_get, state_incr, state_push, state_set,
};

#[derive(Debug, serde::Deserialize, serde::Serialize, Default)]
#[allow(dead_code)]
struct State {
    sales: Vec<Sale>,
    items: Vec<Item>,
    next_item: u32,
    /// how many sales there are, so the view can read the last few without reading them all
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

fn update(entry: &Entry) -> Result<(), Stop> {
    match entry.kind.as_str() {
        "item" => {
            let mut price: Option<u32> = None;
            let mut name: Option<String> = None;

            for (tag, value) in &entry.values {
                match tag.as_str() {
                    "price" => match value {
                        Value::Integer(p) => {
                            price = Some(p.as_u64().ok_or_else(|| format!("invalid price"))? as u32)
                        }
                        _ => {
                            return Err(Stop::skip(format!(
                                "the price must be a whole number of cents"
                            )));
                        }
                    },
                    "name" => match value {
                        Value::String(s) => {
                            name = s.as_str().map(str::to_string);
                        }
                        _ => return Err(Stop::skip(format!("invalid name type"))),
                    },
                    other => return Err(Stop::skip(format!("unexpected item field '{other}'"))),
                }
            }

            match (price, name) {
                (Some(price), Some(name)) if !name.trim().is_empty() => {
                    let next_item: u32 = get_or_default(key_path!("next_item"))?;
                    state_set(key_path!("items", next_item), Item { price, name })?;
                    state_set(key_path!("next_item"), next_item + 1)?;
                }
                (None, _) => {
                    return Err(Stop::skip(format!(
                        "invalid item registration: missing price"
                    )));
                }
                _ => {
                    return Err(Stop::skip(format!(
                        "invalid item registration: missing name"
                    )));
                }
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
                                            .ok_or_else(|| format!("id must be integer"))?
                                            as u32;
                                    }
                                    Some("quantity") => {
                                        sale_entry.quantity = v
                                            .as_u64()
                                            .ok_or_else(|| format!("quantity must be integer"))?
                                            as u32
                                    }
                                    _ => return Err(Stop::skip(format!("unexpected field"))),
                                }
                            }
                            if let Ok(item) =
                                state_get::<Item>(key_path!("items", sale_entry.item_ref))
                            {
                                sale.revenue = item
                                    .price
                                    .checked_mul(sale_entry.quantity)
                                    .and_then(|total| sale.revenue.checked_add(total))
                                    .ok_or_else(|| format!("sale total overflows"))?;
                            } else {
                                return Err(Stop::skip(format!("item not found")));
                            }

                            sale.entries.push(sale_entry);
                        }
                        _ => return Err(Stop::skip(format!("item must be mapping"))),
                    },
                    "actual_paid" => {
                        actual_paid = Some(
                            value
                                .as_u64()
                                .ok_or_else(|| format!("actual_paid must be integer"))?
                                as u32,
                        );
                    }
                    _ => return Err(Stop::skip(format!("unexpected value"))),
                }
            }

            if let Some(actual) = actual_paid {
                sale.discount = sale
                    .revenue
                    .checked_sub(actual)
                    .ok_or_else(|| format!("paid more than the total amount"))?;
                sale.revenue = actual;
                state_incr(key_path!("revenue_total"), sale.revenue as i64)?;
                state_incr(key_path!("sale_count"), 1)?;
                state_push(key_path!("sales"), sale)?;
            } else {
                return Err(Stop::skip(format!("invalid sale declaration")));
            }
        }
        _ => {}
    };

    Ok(())
}

state_app!(update);
