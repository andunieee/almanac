//! Cattle ranching: every animal, what happened to it and what it weighs, and what the ranch
//! produces, spends and earns. `animal` entries add one (its tag as `id`, maybe a `name`, its
//! `sex`, `breed`, the date it was `born`, its `mother` by her tag, and the `price` it was
//! bought for, if it was); `weight` ones weigh an `animal` (`kg`); `event` ones say `what`
//! happened to it (a vaccination, a treatment, a pregnancy check...), with a `note` and maybe a
//! `cost`; `move` ones put it in a `pasture`; `product` ones say what the ranch produced (`what`,
//! like milk, a whole `quantity` of its `unit`s, like liters); `sale` ones what was sold, an
//! `animal` or a `quantity` of a product (`what`), for an `amount`; `death` ones that an `animal`
//! died (`cause`); and `cost` ones what the ranch spent (`amount`, a `category` like feed or
//! labor, a `note`, maybe the `animal` it was for). Amounts are in your currency, like
//! `1200.50`. To change something, edit the entry that said it.
//!
//! The state keeps, with amounts in cents:
//!
//! - `animals.<tag>`: `name`, `sex`, `breed`, `born`, `mother`, whether it's `alive`, `sold` or
//!   `dead` (`status`), its `pasture`, last weight (`kg`, `weighed`), its `calves`, what it
//!   `cost` and brought in (`income`), and its `events` (`when`, `what`, `note`);
//! - `herd`: how many animals are `alive`, `sold` and `dead`, and `pastures.<pasture>`: how many
//!   are in each;
//! - `products.<what>`: its `unit`, how much was `produced` and `sold`, and its `income`;
//! - `categories.<category>`: what was spent on each;
//! - `months.<yyyy-mm>`: `income` and `costs`;
//! - `income`, `costs` and `profit`, in all;
//! - `names.animals.<tag>`: what each animal is called.

use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    state::{Entry, Stop},
    state_app, state_get, state_incr, state_push, state_set,
};
use rmpv::Value;
use serde::Serialize;

#[derive(Serialize)]
struct Animal {
    name: Option<String>,
    sex: Option<String>,
    breed: Option<String>,
    born: Option<u64>,
    mother: Option<String>,
    status: &'static str,
    pasture: Option<String>,
    kg: Option<i64>,
    weighed: Option<u64>,
    calves: i64,
    cost: i64,
    income: i64,
}

#[derive(Serialize)]
struct Event {
    when: u64,
    what: String,
    note: Option<String>,
}

fn apply(entry: &Entry) -> Result<(), Stop> {
    match entry.kind.as_str() {
        "animal" => {
            let tag = needs(entry, "id")?;
            let name = text(entry, "name");
            let called = name
                .as_ref()
                .map_or(tag.clone(), |n| format!("{n} ({tag})"));
            let mother = match text(entry, "mother") {
                Some(_) => Some(one_of(entry, "mother", "animals")?),
                None => None,
            };
            add(entry, "animals", &tag, &called)?;
            let born = time(entry, "born");
            let animal = Animal {
                name,
                sex: text(entry, "sex").map(|s| s.to_lowercase()),
                breed: text(entry, "breed"),
                born,
                mother: mother.clone(),
                status: "alive",
                pasture: None,
                kg: None,
                weighed: None,
                calves: 0,
                cost: 0,
                income: 0,
            };
            state_set(key_path!("animals", tag.as_str()), animal)?;
            state_incr(key_path!("herd", "alive"), 1)?;
            if let Some(mother) = mother {
                state_incr(key_path!("animals", mother.as_str(), "calves"), 1)?;
                let note = Some(format!("calf {called}"));
                event(&mother, born.unwrap_or(entry.when()), "calved", note)?;
            }
            if let Some(price) = cents(entry, "price").filter(|p| *p > 0) {
                spent(entry, price, "purchases", Some(&tag))?;
            }
        }
        "weight" => {
            let animal = alive(entry, "animal")?;
            let kg = (whole(entry, "kg").filter(|kg| *kg > 0))
                .ok_or_else(|| Stop::skip("`kg` must be a whole number of kilograms"))?;
            state_set(key_path!("animals", animal.as_str(), "kg"), kg)?;
            state_set(
                key_path!("animals", animal.as_str(), "weighed"),
                entry.when(),
            )?;
            event(&animal, entry.when(), "weighed", Some(format!("{kg} kg")))?;
        }
        "event" => {
            let animal = alive(entry, "animal")?;
            let what = needs(entry, "what")?;
            event(&animal, entry.when(), &what, text(entry, "note"))?;
            if let Some(cost) = cents(entry, "cost").filter(|c| *c > 0) {
                let category = what.to_lowercase();
                spent(entry, cost, &category, Some(&animal))?;
            }
        }
        "move" => {
            let animal = alive(entry, "animal")?;
            let pasture = needs(entry, "pasture")?;
            let path = key_path!("animals", animal.as_str(), "pasture");
            if let Ok(from) = state_get::<String>(path) {
                state_incr(key_path!("pastures", from.as_str()), -1)?;
            }
            state_set(path, pasture.as_str())?;
            state_incr(key_path!("pastures", pasture.as_str()), 1)?;
            event(
                &animal,
                entry.when(),
                "moved",
                Some(format!("to {pasture}")),
            )?;
        }
        "product" => {
            let what = needs(entry, "what")?.to_lowercase();
            let quantity = quantity(entry)?;
            if let Some(unit) = text(entry, "unit") {
                state_set(key_path!("products", what.as_str(), "unit"), unit.as_str())?;
            }
            state_incr(key_path!("products", what.as_str(), "produced"), quantity)?;
        }
        "sale" => {
            let amount = amount(entry, "amount")?;
            if text(entry, "animal").is_some() {
                let animal = alive(entry, "animal")?;
                gone(&animal, "sold")?;
                state_incr(key_path!("animals", animal.as_str(), "income"), amount)?;
                event(&animal, entry.when(), "sold", text(entry, "note"))?;
            } else {
                let what = (text(entry, "what").map(|w| w.to_lowercase()))
                    .ok_or_else(|| Stop::skip("a sale is of an `animal`, or of `what`"))?;
                let quantity = quantity(entry)?;
                state_incr(key_path!("products", what.as_str(), "sold"), quantity)?;
                state_incr(key_path!("products", what.as_str(), "income"), amount)?;
            }
            state_incr(key_path!("income"), amount)?;
            state_incr(key_path!("profit"), amount)?;
            let month = month(entry.when());
            state_incr(key_path!("months", month.as_str(), "income"), amount)?;
        }
        "death" => {
            let animal = alive(entry, "animal")?;
            gone(&animal, "dead")?;
            event(&animal, entry.when(), "died", text(entry, "cause"))?;
        }
        "cost" => {
            let amount = amount(entry, "amount")?;
            let animal = match text(entry, "animal") {
                Some(_) => Some(one_of(entry, "animal", "animals")?),
                None => None,
            };
            let category = text(entry, "category").map_or("other".into(), |c| c.to_lowercase());
            spent(entry, amount, &category, animal.as_deref())?;
        }
        other => return Err(Stop::skip(format!("unknown kind {other}"))),
    }
    Ok(())
}

/// Something the ranch spent, maybe on an animal.
fn spent(entry: &Entry, amount: i64, category: &str, animal: Option<&str>) -> Result<(), Stop> {
    if let Some(animal) = animal {
        state_incr(key_path!("animals", animal, "cost"), amount)?;
    }
    state_incr(key_path!("categories", category), amount)?;
    state_incr(key_path!("costs"), amount)?;
    state_incr(key_path!("profit"), -amount)?;
    let month = month(entry.when());
    state_incr(key_path!("months", month.as_str(), "costs"), amount)?;
    Ok(())
}

fn event(animal: &str, when: u64, what: &str, note: Option<String>) -> Result<(), Stop> {
    let what = what.to_string();
    state_push(
        key_path!("animals", animal, "events"),
        Event { when, what, note },
    )?;
    Ok(())
}

/// The tag at `key`, of an animal that's alive.
fn alive(entry: &Entry, key: &str) -> Result<String, Stop> {
    let animal = one_of(entry, key, "animals")?;
    let status: String = state_get(key_path!("animals", animal.as_str(), "status"))?;
    match status.as_str() {
        "alive" => Ok(animal),
        status => Err(Stop::skip(format!("{animal} is {status}"))),
    }
}

/// An animal leaves the herd: `sold` or `dead`.
fn gone(animal: &str, status: &str) -> Result<(), Stop> {
    state_set(key_path!("animals", animal, "status"), status)?;
    state_incr(key_path!("herd", "alive"), -1)?;
    state_incr(key_path!("herd", status), 1)?;
    if let Ok(pasture) = state_get::<String>(key_path!("animals", animal, "pasture")) {
        state_incr(key_path!("pastures", pasture.as_str()), -1)?;
    }
    Ok(())
}

fn quantity(entry: &Entry) -> Result<i64, Stop> {
    (whole(entry, "quantity").filter(|q| *q > 0))
        .ok_or_else(|| Stop::skip("`quantity` must be a whole number"))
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

/// The number at `key`, rounded.
fn whole(entry: &Entry, key: &str) -> Option<i64> {
    number(entry, key).map(|n| n.round() as i64)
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
        return Err(Stop::skip(format!(
            "there's an {} {id} already",
            entry.kind
        )));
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
