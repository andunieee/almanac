//! Veterinary clinic: clients, their animals, everything each animal has been through, and what
//! each client was billed and paid. `client` entries add a client (an `id` of your choosing,
//! `name`, `phone`, `email`); `pet` ones an animal of theirs (`id`, `name`, its `owner` by their
//! id, its `species` and `breed`, the date it was `born`); `visit` ones say a `pet` was seen,
//! `by` whom, why (`reason`), what was found (`diagnosis`) and done (`treatment`), maybe what it
//! weighs (`kg`), and its `price`; `vaccine` ones that a `pet` got a `vaccine`, maybe `due` again
//! on a date, with its `price`; `note` ones say anything else about a `pet` (`note`); and
//! `payment` ones what a `client` paid (`amount`). Amounts are in your currency, like `1200.50`.
//! To change something, edit the entry that said it.
//!
//! The state keeps, with amounts in cents:
//!
//! - `clients.<id>`: `name`, `phone`, `email`, how many `pets` they have, and what they were
//!   `billed`, `paid` and what they `owe`;
//! - `pets.<id>`: `name`, `owner`, `species`, `breed`, `born`, what it weighs (`kg`), how many
//!   `visits` it had and its `last_visit`, its `vaccines.<vaccine>` (when it was `given`, when
//!   it's `due`), and its `history`: what happened (`what`), `when`, `by` whom, and the `reason`,
//!   `diagnosis`, `treatment` or `note`;
//! - `months.<yyyy-mm>`: what was `billed` and `paid`, and how many `visits` there were;
//! - `owed`: what all clients owe;
//! - `names.<clients or pets>.<id>`: what each is called.

use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    state::{Entry, Stop},
    state_app, state_get, state_incr, state_push, state_set,
};
use rmpv::Value;
use serde::Serialize;

#[derive(Serialize)]
struct Client {
    name: String,
    phone: Option<String>,
    email: Option<String>,
    pets: i64,
    billed: i64,
    paid: i64,
    owes: i64,
}

#[derive(Serialize)]
struct Pet {
    name: String,
    owner: String,
    species: Option<String>,
    breed: Option<String>,
    born: Option<u64>,
    kg: Option<f64>,
    visits: i64,
    last_visit: Option<u64>,
}

/// Something that happened to a pet.
#[derive(Serialize)]
struct Record {
    when: u64,
    what: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    diagnosis: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    treatment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

impl Record {
    fn new(entry: &Entry, what: &'static str) -> Record {
        Record {
            when: entry.when(),
            what,
            by: text(entry, "by"),
            reason: None,
            diagnosis: None,
            treatment: None,
            note: text(entry, "note"),
        }
    }
}

fn apply(entry: &Entry) -> Result<(), Stop> {
    match entry.kind.as_str() {
        "client" => {
            let (id, name) = (needs(entry, "id")?, needs(entry, "name")?);
            add(entry, "clients", &id, &name)?;
            let client = Client {
                name,
                phone: text(entry, "phone"),
                email: text(entry, "email"),
                pets: 0,
                billed: 0,
                paid: 0,
                owes: 0,
            };
            state_set(key_path!("clients", id.as_str()), client)?;
        }
        "pet" => {
            let (id, name) = (needs(entry, "id")?, needs(entry, "name")?);
            let owner = one_of(entry, "owner", "clients")?;
            let whose: String = state_get(key_path!("names", "clients", owner.as_str()))?;
            add(entry, "pets", &id, &format!("{name} ({whose})"))?;
            state_incr(key_path!("clients", owner.as_str(), "pets"), 1)?;
            let pet = Pet {
                name,
                owner,
                species: text(entry, "species").map(|s| s.to_lowercase()),
                breed: text(entry, "breed"),
                born: time(entry, "born"),
                kg: None,
                visits: 0,
                last_visit: None,
            };
            state_set(key_path!("pets", id.as_str()), pet)?;
        }
        "visit" => {
            let pet = one_of(entry, "pet", "pets")?;
            if let Some(kg) = number(entry, "kg").filter(|kg| *kg > 0.) {
                state_set(key_path!("pets", pet.as_str(), "kg"), kg)?;
            }
            state_incr(key_path!("pets", pet.as_str(), "visits"), 1)?;
            state_set(key_path!("pets", pet.as_str(), "last_visit"), entry.when())?;
            let month = month(entry.when());
            state_incr(key_path!("months", month.as_str(), "visits"), 1)?;
            let record = Record {
                reason: text(entry, "reason"),
                diagnosis: text(entry, "diagnosis"),
                treatment: text(entry, "treatment"),
                ..Record::new(entry, "visit")
            };
            state_push(key_path!("pets", pet.as_str(), "history"), record)?;
            bill(entry, &pet)?;
        }
        "vaccine" => {
            let pet = one_of(entry, "pet", "pets")?;
            let vaccine = needs(entry, "vaccine")?;
            let at = key_path!("pets", pet.as_str(), "vaccines", vaccine.as_str());
            state_set(at, Vaccine::of(entry))?;
            let record = Record {
                treatment: Some(vaccine),
                ..Record::new(entry, "vaccine")
            };
            state_push(key_path!("pets", pet.as_str(), "history"), record)?;
            bill(entry, &pet)?;
        }
        "note" => {
            let pet = one_of(entry, "pet", "pets")?;
            needs(entry, "note")?;
            state_push(
                key_path!("pets", pet.as_str(), "history"),
                Record::new(entry, "note"),
            )?;
        }
        "payment" => {
            let client = one_of(entry, "client", "clients")?;
            let amount = amount(entry, "amount")?;
            state_incr(key_path!("clients", client.as_str(), "paid"), amount)?;
            state_incr(key_path!("clients", client.as_str(), "owes"), -amount)?;
            state_incr(key_path!("owed"), -amount)?;
            let month = month(entry.when());
            state_incr(key_path!("months", month.as_str(), "paid"), amount)?;
        }
        other => return Err(Stop::skip(format!("unknown kind {other}"))),
    }
    Ok(())
}

#[derive(Serialize)]
struct Vaccine {
    given: u64,
    due: Option<u64>,
}

impl Vaccine {
    fn of(entry: &Entry) -> Vaccine {
        Vaccine {
            given: entry.when(),
            due: time(entry, "due"),
        }
    }
}

/// Bills the pet's owner its `price`, if it has one.
fn bill(entry: &Entry, pet: &str) -> Result<(), Stop> {
    let Some(price) = cents(entry, "price").filter(|p| *p > 0) else {
        return Ok(());
    };
    let owner: String = state_get(key_path!("pets", pet, "owner"))?;
    state_incr(key_path!("clients", owner.as_str(), "billed"), price)?;
    state_incr(key_path!("clients", owner.as_str(), "owes"), price)?;
    state_incr(key_path!("owed"), price)?;
    let month = month(entry.when());
    state_incr(key_path!("months", month.as_str(), "billed"), price)?;
    Ok(())
}

/// The text at `key`, trimmed, if there's some: a number is taken as it's written.
fn text(entry: &Entry, key: &str) -> Option<String> {
    let text = match entry.get_raw_value(key)? {
        Value::String(s) => s.as_str()?.trim().to_string(),
        Value::Integer(i) => i.to_string(),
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
