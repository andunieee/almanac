//! Tenant control: buildings, their units, the tenants who lease them, what each lease owes and
//! has paid, and what each building earns and costs. `building` entries add a building (an `id`
//! of your choosing, a `name`, maybe an `address`); `unit` ones a unit of a `building` (by its
//! id: `id`, `name`, the `rent` it's let for); `tenant` ones a tenant (`id`, `name`, `phone`,
//! `email`); `lease` ones let a `unit` to a `tenant` (`id`, the date it `starts`, maybe the date
//! it `ends`, and its monthly `rent`, the unit's if it's not given). `charge` entries say what a
//! `lease` owes (its rent, unless an `amount` is given, and what `for`); `payment` ones what it
//! paid (`amount`); `expense` ones what a `building` cost (`amount`, a `category` like repairs or
//! taxes, maybe the `unit`, a `note`); and `move_out` ones end a `lease`, freeing its unit.
//! Amounts are in your currency, like `1200.50`. To change something, edit the entry that said
//! it.
//!
//! The state keeps, with amounts in cents:
//!
//! - `buildings.<id>`: `name`, `address`, how many `units` it has and how many are `leased`, and
//!   what it earned (`income`) and cost (`expenses`);
//! - `units.<id>`: `name`, `building`, `rent`, and the `lease` it's let with, if it is;
//! - `tenants.<id>`: `name`, `phone`, `email`, and their `lease`;
//! - `leases.<id>`: `unit`, `tenant`, `rent`, `starts`, `ends`, whether it's `active`, what it was
//!   `charged`, what it `paid`, and what it `owes`;
//! - `months.<yyyy-mm>`: `income` and `expenses`, and `categories.<category>`: expenses;
//! - `owed`: what all leases owe;
//! - `names.<buildings, units, tenants or leases>.<id>`: what each is called.

use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    state::{Entry, Stop},
    state_app, state_get, state_incr, state_set,
};
use rmpv::Value;
use serde::Serialize;

#[derive(Serialize)]
struct Building {
    name: String,
    address: Option<String>,
    units: i64,
    leased: i64,
    income: i64,
    expenses: i64,
}

#[derive(Serialize)]
struct Unit {
    name: String,
    building: String,
    rent: i64,
    lease: Option<String>,
}

#[derive(Serialize)]
struct Tenant {
    name: String,
    phone: Option<String>,
    email: Option<String>,
    lease: Option<String>,
}

#[derive(Serialize)]
struct Lease {
    unit: String,
    tenant: String,
    rent: i64,
    starts: u64,
    ends: Option<u64>,
    active: bool,
    charged: i64,
    paid: i64,
    owes: i64,
}

fn apply(entry: &Entry) -> Result<(), Stop> {
    match entry.kind.as_str() {
        "building" => {
            let (id, name) = (needs(entry, "id")?, needs(entry, "name")?);
            add(entry, "buildings", &id, &name)?;
            let building = Building {
                name,
                address: text(entry, "address"),
                units: 0,
                leased: 0,
                income: 0,
                expenses: 0,
            };
            state_set(key_path!("buildings", id.as_str()), building)?;
        }
        "unit" => {
            let (id, name) = (needs(entry, "id")?, needs(entry, "name")?);
            let building = one_of(entry, "building", "buildings")?;
            let rent = cents(entry, "rent").unwrap_or(0);
            let called: String = state_get(key_path!("names", "buildings", building.as_str()))?;
            add(entry, "units", &id, &format!("{name}, {called}"))?;
            state_incr(key_path!("buildings", building.as_str(), "units"), 1)?;
            let unit = Unit {
                name,
                building,
                rent,
                lease: None,
            };
            state_set(key_path!("units", id.as_str()), unit)?;
        }
        "tenant" => {
            let (id, name) = (needs(entry, "id")?, needs(entry, "name")?);
            add(entry, "tenants", &id, &name)?;
            let tenant = Tenant {
                name,
                phone: text(entry, "phone"),
                email: text(entry, "email"),
                lease: None,
            };
            state_set(key_path!("tenants", id.as_str()), tenant)?;
        }
        "lease" => {
            let id = needs(entry, "id")?;
            let unit = one_of(entry, "unit", "units")?;
            let tenant = one_of(entry, "tenant", "tenants")?;
            if let Ok(lease) = state_get::<String>(key_path!("units", unit.as_str(), "lease")) {
                return Err(Stop::skip(format!(
                    "unit {unit} is let already, with {lease}"
                )));
            }
            let rent = match cents(entry, "rent") {
                Some(rent) => rent,
                None => state_get(key_path!("units", unit.as_str(), "rent"))?,
            };
            let unit_called: String = state_get(key_path!("names", "units", unit.as_str()))?;
            let tenant_called: String = state_get(key_path!("names", "tenants", tenant.as_str()))?;
            add(
                entry,
                "leases",
                &id,
                &format!("{unit_called} · {tenant_called}"),
            )?;
            let building: String = state_get(key_path!("units", unit.as_str(), "building"))?;
            state_incr(key_path!("buildings", building.as_str(), "leased"), 1)?;
            state_set(key_path!("units", unit.as_str(), "lease"), id.as_str())?;
            state_set(key_path!("tenants", tenant.as_str(), "lease"), id.as_str())?;
            let lease = Lease {
                unit,
                tenant,
                rent,
                starts: time(entry, "starts").unwrap_or(entry.when()),
                ends: time(entry, "ends"),
                active: true,
                charged: 0,
                paid: 0,
                owes: 0,
            };
            state_set(key_path!("leases", id.as_str()), lease)?;
        }
        "charge" => {
            let lease = one_of(entry, "lease", "leases")?;
            let amount = match cents(entry, "amount") {
                Some(amount) => amount,
                None => state_get(key_path!("leases", lease.as_str(), "rent"))?,
            };
            if amount <= 0 {
                return Err(Stop::skip("a charge must be for some amount"));
            }
            state_incr(key_path!("leases", lease.as_str(), "charged"), amount)?;
            state_incr(key_path!("leases", lease.as_str(), "owes"), amount)?;
            state_incr(key_path!("owed"), amount)?;
        }
        "payment" => {
            let lease = one_of(entry, "lease", "leases")?;
            let amount = amount(entry, "amount")?;
            let unit: String = state_get(key_path!("leases", lease.as_str(), "unit"))?;
            let building: String = state_get(key_path!("units", unit.as_str(), "building"))?;
            state_incr(key_path!("leases", lease.as_str(), "paid"), amount)?;
            state_incr(key_path!("leases", lease.as_str(), "owes"), -amount)?;
            state_incr(key_path!("owed"), -amount)?;
            state_incr(key_path!("buildings", building.as_str(), "income"), amount)?;
            let month = month(entry.when());
            state_incr(key_path!("months", month.as_str(), "income"), amount)?;
        }
        "expense" => {
            let building = one_of(entry, "building", "buildings")?;
            if text(entry, "unit").is_some() {
                let unit = one_of(entry, "unit", "units")?;
                let of: String = state_get(key_path!("units", unit.as_str(), "building"))?;
                if of != building {
                    return Err(Stop::skip(format!("unit {unit} isn't in {building}")));
                }
            }
            let amount = amount(entry, "amount")?;
            let category = text(entry, "category").map_or("other".into(), |c| c.to_lowercase());
            state_incr(
                key_path!("buildings", building.as_str(), "expenses"),
                amount,
            )?;
            let month = month(entry.when());
            state_incr(key_path!("months", month.as_str(), "expenses"), amount)?;
            state_incr(key_path!("categories", category.as_str()), amount)?;
        }
        "move_out" => {
            let lease = one_of(entry, "lease", "leases")?;
            if !state_get::<bool>(key_path!("leases", lease.as_str(), "active"))? {
                return Err(Stop::skip(format!("lease {lease} has ended already")));
            }
            let unit: String = state_get(key_path!("leases", lease.as_str(), "unit"))?;
            let tenant: String = state_get(key_path!("leases", lease.as_str(), "tenant"))?;
            let building: String = state_get(key_path!("units", unit.as_str(), "building"))?;
            let ends = time(entry, "ends").unwrap_or(entry.when());
            state_set(key_path!("leases", lease.as_str(), "active"), false)?;
            state_set(key_path!("leases", lease.as_str(), "ends"), ends)?;
            state_set(key_path!("units", unit.as_str(), "lease"), None::<String>)?;
            state_set(
                key_path!("tenants", tenant.as_str(), "lease"),
                None::<String>,
            )?;
            state_incr(key_path!("buildings", building.as_str(), "leased"), -1)?;
        }
        other => return Err(Stop::skip(format!("unknown kind {other}"))),
    }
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

/// An amount of money at `key`, like `1200` or `1200.50`, in cents.
fn cents(entry: &Entry, key: &str) -> Option<i64> {
    let amount = match entry.get_raw_value(key)? {
        Value::Integer(i) => i.as_f64()?,
        Value::F32(f) => f64::from(*f),
        Value::F64(f) => *f,
        Value::String(s) => s.as_str()?.trim().parse().ok()?,
        _ => return None,
    };
    Some((amount * 100.).round() as i64)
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
