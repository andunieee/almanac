//! Orders of things that refer to others by their `id`: `country` entries add a country (an `id`
//! of your choosing and a `name`), `supplier` ones a supplier in a `country`, `product` ones what
//! a `supplier` makes, and `order` ones ask for products, in `shipments`, a list of
//! `{to: {country}, lines: [{product, n}]}`; `first` is the product to pack first, if it matters.
//! Adding an `id` again changes it. Its schema is the `orders` schema example.

use almanac_common::{key::KeyPart, key_path};
use almanac_wasm_shared::{
    state::{Entry, Stop},
    state_app, state_get, state_incr, state_set,
};
use rmpv::Value;

fn text<'a>(value: Option<&'a Value>, what: &str) -> Result<&'a str, Stop> {
    (value.and_then(Value::as_str)).ok_or_else(|| Stop::skip(format!("{what} is missing")))
}

fn list<'a>(value: &'a Value, what: &str) -> Result<&'a Vec<Value>, Stop> {
    (value.as_array()).ok_or_else(|| Stop::skip(format!("{what} must be a list")))
}

/// The id in `value`, if there's one of `kind` with it.
fn known<'a>(kind: &str, value: Option<&'a Value>) -> Result<&'a str, Stop> {
    let id = text(value, kind)?;
    match state_get::<String>(key_path!(kind, id, "name")) {
        Ok(_) => Ok(id),
        Err(_) => Err(Stop::skip(format!("there's no {kind} {id}"))),
    }
}

fn apply(entry: &Entry) -> Result<(), Stop> {
    let kind = entry.kind.as_str();
    let of = match kind {
        "country" => None,
        "supplier" => Some("country"),
        "product" => Some("supplier"),
        "order" => return order(entry),
        _ => return Err(Stop::skip(format!("what's a {kind}?"))),
    };
    let id = text(entry.get_raw_value("id"), "id")?;
    let name = text(entry.get_raw_value("name"), "name")?;
    if let Some(of) = of {
        let other = known(of, entry.get_raw_value(of))?;
        state_set(key_path!(kind, id, of), other)?;
    }
    state_set(key_path!(kind, id, "name"), name)?;
    Ok(())
}

fn order(entry: &Entry) -> Result<(), Stop> {
    if let Some(first) = entry.get_raw_value("first") {
        known("product", Some(first))?;
    }
    let shipments = entry.get_raw_value("shipments").unwrap_or(&Value::Nil);
    let mut asked = Vec::new();
    for shipment in list(shipments, "shipments")? {
        known("country", Some(&shipment["to"]["country"]))?;
        for line in list(&shipment["lines"], "lines")? {
            let n = line["n"].as_i64().ok_or("n must be a whole number")?;
            asked.push((known("product", Some(&line["product"]))?, n));
        }
    }
    for (product, n) in asked {
        state_incr(key_path!("ordered", product), n)?;
    }
    Ok(())
}

state_app!(apply);
