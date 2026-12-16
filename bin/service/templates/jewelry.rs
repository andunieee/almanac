//! Custom jewelry: each piece as a project, from its design to its delivery, and each customer's
//! history with you. `customer` entries add a customer (an `id` of your choosing, `name`,
//! `phone`, `email`, their ring `size`, and `notes`, like what they like); `piece` ones a piece
//! for a `customer` (`id`, `name`, `what` it is, like a ring, its `metal` and `stones`, the
//! `price` agreed, and the date it's `due`); `stage` ones say what `stage` a `piece` is at
//! (design, approved, making, setting, finishing, ready or delivered), with a `note`; `material`
//! ones `what` went into it, and what it `cost`; `labor` ones the `hours` spent on it, `by` whom,
//! and what they `cost`; `payment` ones what was paid for it (`amount`), and `cancel` ones cancel
//! it. Amounts are in your currency, like `1200.50`, and hours may be fractions, like `1.5`. To
//! change something, edit the entry that said it.
//!
//! The state keeps, with amounts in cents and time in minutes:
//!
//! - `customers.<id>`: `name`, `phone`, `email`, `size`, `notes`, their `pieces` (by id), what
//!   they `paid` and what they `owe`;
//! - `pieces.<id>`: `name`, `customer`, `what`, `metal`, `stones`, `price`, `due`, its `stage`,
//!   when it was `delivered`, its `history` (`when`, `stage`, `note`), what its `materials` and
//!   `labor` cost, the `minutes` spent on it, what was `paid` and what's `owed`, and its `margin`
//!   (its price, less materials and labor);
//! - `stages.<stage>`: how many pieces are at each;
//! - `months.<yyyy-mm>`: what was `paid` and what pieces `cost`;
//! - `owed`: what all customers owe;
//! - `names.<customers or pieces>.<id>`: what each is called.

use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    state::{Entry, Stop},
    state_app, state_get, state_incr, state_push, state_set,
};
use rmpv::Value;
use serde::Serialize;

/// The stages a piece goes through, in order.
const STAGES: &[&str] = &[
    "design",
    "approved",
    "making",
    "setting",
    "finishing",
    "ready",
    "delivered",
];

#[derive(Serialize)]
struct Customer {
    name: String,
    phone: Option<String>,
    email: Option<String>,
    size: Option<String>,
    notes: Option<String>,
    paid: i64,
    owes: i64,
}

#[derive(Serialize)]
struct Piece {
    name: String,
    customer: String,
    what: Option<String>,
    metal: Option<String>,
    stones: Option<String>,
    price: i64,
    due: Option<u64>,
    stage: &'static str,
    delivered: Option<u64>,
    materials: i64,
    labor: i64,
    minutes: i64,
    paid: i64,
    owed: i64,
    margin: i64,
}

#[derive(Serialize)]
struct Step {
    when: u64,
    stage: String,
    note: Option<String>,
}

fn apply(entry: &Entry) -> Result<(), Stop> {
    match entry.kind.as_str() {
        "customer" => {
            let (id, name) = (needs(entry, "id")?, needs(entry, "name")?);
            add(entry, "customers", &id, &name)?;
            let customer = Customer {
                name,
                phone: text(entry, "phone"),
                email: text(entry, "email"),
                size: text(entry, "size"),
                notes: text(entry, "notes"),
                paid: 0,
                owes: 0,
            };
            state_set(key_path!("customers", id.as_str()), customer)?;
        }
        "piece" => {
            let (id, name) = (needs(entry, "id")?, needs(entry, "name")?);
            let customer = one_of(entry, "customer", "customers")?;
            let whose: String = state_get(key_path!("names", "customers", customer.as_str()))?;
            add(entry, "pieces", &id, &format!("{name} for {whose}"))?;
            let price = cents(entry, "price").filter(|p| *p > 0).unwrap_or(0);
            state_push(
                key_path!("customers", customer.as_str(), "pieces"),
                id.as_str(),
            )?;
            state_incr(key_path!("customers", customer.as_str(), "owes"), price)?;
            state_incr(key_path!("owed"), price)?;
            state_incr(key_path!("stages", STAGES[0]), 1)?;
            let piece = Piece {
                name,
                customer,
                what: text(entry, "what").map(|w| w.to_lowercase()),
                metal: text(entry, "metal"),
                stones: text(entry, "stones"),
                price,
                due: time(entry, "due"),
                stage: STAGES[0],
                delivered: None,
                materials: 0,
                labor: 0,
                minutes: 0,
                paid: 0,
                owed: price,
                margin: price,
            };
            state_set(key_path!("pieces", id.as_str()), piece)?;
            let step = Step {
                when: entry.when(),
                stage: STAGES[0].into(),
                note: text(entry, "note"),
            };
            state_push(key_path!("pieces", id.as_str(), "history"), step)?;
        }
        "stage" => {
            let (piece, from) = going(entry)?;
            let stage = needs(entry, "stage")?.to_lowercase();
            if !STAGES.contains(&stage.as_str()) {
                let stages = STAGES.join(", ");
                return Err(Stop::skip(format!("a stage is one of {stages}")));
            }
            moved(entry, &piece, &from, &stage)?;
            if stage == "delivered" {
                state_set(
                    key_path!("pieces", piece.as_str(), "delivered"),
                    entry.when(),
                )?;
            }
        }
        "material" | "labor" => {
            // what went into a piece may be told once it's delivered
            let piece = one_of(entry, "piece", "pieces")?;
            let p = piece.as_str();
            let cost = match entry.kind.as_str() {
                "material" => {
                    needs(entry, "what")?;
                    amount(entry, "cost")?
                }
                _ => {
                    let minutes = (number(entry, "hours").map(|h| (h * 60.).round() as i64))
                        .filter(|m| *m > 0)
                        .ok_or_else(|| Stop::skip("`hours` must be some hours, like 1.5"))?;
                    state_incr(key_path!("pieces", p, "minutes"), minutes)?;
                    cents(entry, "cost").filter(|c| *c > 0).unwrap_or(0)
                }
            };
            let field = if entry.kind == "material" {
                "materials"
            } else {
                "labor"
            };
            state_incr(key_path!("pieces", p, field), cost)?;
            state_incr(key_path!("pieces", p, "margin"), -cost)?;
            let month = month(entry.when());
            state_incr(key_path!("months", month.as_str(), "cost"), cost)?;
        }
        "payment" => {
            let piece = one_of(entry, "piece", "pieces")?;
            let amount = amount(entry, "amount")?;
            let customer: String = state_get(key_path!("pieces", piece.as_str(), "customer"))?;
            state_incr(key_path!("pieces", piece.as_str(), "paid"), amount)?;
            state_incr(key_path!("pieces", piece.as_str(), "owed"), -amount)?;
            state_incr(key_path!("customers", customer.as_str(), "paid"), amount)?;
            state_incr(key_path!("customers", customer.as_str(), "owes"), -amount)?;
            state_incr(key_path!("owed"), -amount)?;
            let month = month(entry.when());
            state_incr(key_path!("months", month.as_str(), "paid"), amount)?;
        }
        "cancel" => {
            let (piece, from) = going(entry)?;
            moved(entry, &piece, &from, "cancelled")?;
            // what's left to pay isn't owed anymore
            let owed: i64 = state_get(key_path!("pieces", piece.as_str(), "owed"))?;
            let customer: String = state_get(key_path!("pieces", piece.as_str(), "customer"))?;
            state_set(key_path!("pieces", piece.as_str(), "owed"), 0)?;
            state_incr(key_path!("customers", customer.as_str(), "owes"), -owed)?;
            state_incr(key_path!("owed"), -owed)?;
        }
        other => return Err(Stop::skip(format!("unknown kind {other}"))),
    }
    Ok(())
}

/// The piece the entry is about, and its stage, which must be one it can go on from.
fn going(entry: &Entry) -> Result<(String, String), Stop> {
    let piece = one_of(entry, "piece", "pieces")?;
    let stage: String = state_get(key_path!("pieces", piece.as_str(), "stage"))?;
    match stage.as_str() {
        "delivered" | "cancelled" => Err(Stop::skip(format!("{piece} is {stage}"))),
        _ => Ok((piece, stage)),
    }
}

/// Moves a piece from one stage to another.
fn moved(entry: &Entry, piece: &str, from: &str, to: &str) -> Result<(), Stop> {
    state_set(key_path!("pieces", piece, "stage"), to)?;
    state_incr(key_path!("stages", from), -1)?;
    state_incr(key_path!("stages", to), 1)?;
    let step = Step {
        when: entry.when(),
        stage: to.into(),
        note: text(entry, "note"),
    };
    state_push(key_path!("pieces", piece, "history"), step)?;
    Ok(())
}

/// The text at `key`, trimmed, if there's some: a number is taken as it's written.
fn text(entry: &Entry, key: &str) -> Option<String> {
    let text = match entry.get_raw_value(key)? {
        Value::String(s) => s.as_str()?.trim().to_string(),
        Value::Integer(i) => i.to_string(),
        Value::F64(f) => f.to_string(),
        _ => return None,
    };
    (!text.is_empty()).then_some(text)
}

fn needs(entry: &Entry, key: &str) -> Result<String, Stop> {
    text(entry, key).ok_or_else(|| Stop::skip(format!("it needs a `{key}`")))
}

/// The number at `key`, like `12` or `12.5`.
fn number(entry: &Entry, key: &str) -> Option<f64> {
    match entry.get_raw_value(key)? {
        Value::Integer(i) => i.as_f64(),
        Value::F32(f) => Some(f64::from(*f)),
        Value::F64(f) => Some(*f),
        Value::String(s) => s.as_str()?.trim().parse().ok(),
        _ => None,
    }
}

/// An amount of money at `key`, like `1200` or `1200.50`, in cents.
fn cents(entry: &Entry, key: &str) -> Option<i64> {
    number(entry, key).map(|n| (n * 100.).round() as i64)
}

/// The amount of money at `key`, in cents, which must be some.
fn amount(entry: &Entry, key: &str) -> Result<i64, Stop> {
    (cents(entry, key).filter(|c| *c > 0))
        .ok_or_else(|| Stop::skip(format!("`{key}` must be an amount, like 1200.50")))
}

/// A time at `key`, in seconds since the unix epoch.
fn time(entry: &Entry, key: &str) -> Option<u64> {
    entry.get_raw_value(key)?.as_u64()
}

/// Names something new, of `things`, which entries refer to by its `id`.
fn add(entry: &Entry, things: &str, id: &str, name: &str) -> Result<(), Stop> {
    if known(things, id) {
        return Err(Stop::skip(format!("there's a {} {id} already", entry.kind)));
    }
    state_set(key_path!("names", things, id), name)?;
    Ok(())
}

fn known(things: &str, id: &str) -> bool {
    state_get::<String>(key_path!("names", things, id)).is_ok()
}

/// The id at `key`, of one of `things` there is.
fn one_of(entry: &Entry, key: &str, things: &str) -> Result<String, Stop> {
    let id = needs(entry, key)?;
    match known(things, &id) {
        true => Ok(id),
        false => Err(Stop::skip(format!("there's no {key} {id}"))),
    }
}

/// `yyyy-mm` of unix seconds, in UTC.
fn month(secs: u64) -> String {
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}")
}

state_app!(apply);
