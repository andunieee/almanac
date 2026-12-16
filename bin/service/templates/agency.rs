//! Agency: projects for clients, the time each person spent and the work they did on each, and
//! what each project costs and earns. `client` entries add a client (an `id` of your choosing, a
//! `name`); `person` ones someone who works on projects (`id`, `name`, and what an hour of
//! theirs `costs`); `project` ones a project for a `client` (`id`, `name`, the `rate` it bills an
//! hour, if it bills by the hour, and its `budget`); `time` ones say a `person` spent `hours` on a
//! `project`, maybe on a `task`; `work` ones `what` a `person` got done on a `project`; `expense`
//! ones what a `project` cost besides time (`amount`, `note`); `invoice` ones what it was billed
//! (`amount`); `payment` ones what was paid for it (`amount`); and `close` ones close a
//! `project`. Amounts are in your currency, like `1200.50`, and hours may be fractions, like
//! `1.5`. To change something, edit the entry that said it.
//!
//! The state keeps, with amounts in cents and time in minutes:
//!
//! - `projects.<id>`: `name`, `client`, `rate`, `budget`, whether it's `open`, the `minutes`
//!   spent on it and what they `cost`, what it could bill for them (`billable`), its `expenses`,
//!   what it `invoiced` and was `paid`, its `profit` (invoiced, less cost and expenses),
//!   `people.<person>` (their `minutes` and `cost`), and its `work` (`when`, `by`, `what`);
//! - `people.<id>`: `name`, what an hour of theirs `costs`, the `minutes` they spent and what
//!   they `cost`, and `projects.<project>`: their minutes on each;
//! - `clients.<id>`: `name`, how many `projects` they have, what they were `invoiced`, `paid`, and
//!   what they `owe`;
//! - `months.<yyyy-mm>`: `minutes`, `cost`, `expenses`, `invoiced` and `paid`;
//! - `profit`: of all projects;
//! - `names.<clients, people or projects>.<id>`: what each is called.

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
    projects: i64,
    invoiced: i64,
    paid: i64,
    owes: i64,
}

#[derive(Serialize)]
struct Person {
    name: String,
    costs: i64,
    minutes: i64,
    cost: i64,
}

#[derive(Serialize)]
struct Project {
    name: String,
    client: String,
    rate: Option<i64>,
    budget: Option<i64>,
    open: bool,
    minutes: i64,
    cost: i64,
    billable: i64,
    expenses: i64,
    invoiced: i64,
    paid: i64,
    profit: i64,
}

#[derive(Serialize)]
struct Work {
    when: u64,
    by: String,
    what: String,
}

fn apply(entry: &Entry) -> Result<(), Stop> {
    match entry.kind.as_str() {
        "client" => {
            let (id, name) = (needs(entry, "id")?, needs(entry, "name")?);
            add(entry, "clients", &id, &name)?;
            let client = Client {
                name,
                projects: 0,
                invoiced: 0,
                paid: 0,
                owes: 0,
            };
            state_set(key_path!("clients", id.as_str()), client)?;
        }
        "person" => {
            let (id, name) = (needs(entry, "id")?, needs(entry, "name")?);
            add(entry, "people", &id, &name)?;
            let person = Person {
                name,
                costs: cents(entry, "costs").unwrap_or(0),
                minutes: 0,
                cost: 0,
            };
            state_set(key_path!("people", id.as_str()), person)?;
        }
        "project" => {
            let (id, name) = (needs(entry, "id")?, needs(entry, "name")?);
            let client = one_of(entry, "client", "clients")?;
            let whose: String = state_get(key_path!("names", "clients", client.as_str()))?;
            add(entry, "projects", &id, &format!("{name} ({whose})"))?;
            state_incr(key_path!("clients", client.as_str(), "projects"), 1)?;
            let project = Project {
                name,
                client,
                rate: cents(entry, "rate").filter(|r| *r > 0),
                budget: cents(entry, "budget").filter(|b| *b > 0),
                open: true,
                minutes: 0,
                cost: 0,
                billable: 0,
                expenses: 0,
                invoiced: 0,
                paid: 0,
                profit: 0,
            };
            state_set(key_path!("projects", id.as_str()), project)?;
        }
        "time" => {
            let project = open(entry)?;
            let person = one_of(entry, "person", "people")?;
            let minutes = (number(entry, "hours").map(|h| (h * 60.).round() as i64))
                .filter(|m| *m > 0)
                .ok_or_else(|| Stop::skip("`hours` must be some hours, like 1.5"))?;
            let costs: i64 = state_get(key_path!("people", person.as_str(), "costs"))?;
            let cost = costs * minutes / 60;
            let (p, who) = (project.as_str(), person.as_str());
            state_incr(key_path!("projects", p, "minutes"), minutes)?;
            state_incr(key_path!("projects", p, "cost"), cost)?;
            state_incr(key_path!("projects", p, "profit"), -cost)?;
            state_incr(key_path!("projects", p, "people", who, "minutes"), minutes)?;
            state_incr(key_path!("projects", p, "people", who, "cost"), cost)?;
            if let Ok(rate) = state_get::<i64>(key_path!("projects", p, "rate")) {
                state_incr(key_path!("projects", p, "billable"), rate * minutes / 60)?;
            }
            state_incr(key_path!("people", who, "minutes"), minutes)?;
            state_incr(key_path!("people", who, "cost"), cost)?;
            state_incr(key_path!("people", who, "projects", p), minutes)?;
            state_incr(key_path!("profit"), -cost)?;
            let month = month(entry.when());
            state_incr(key_path!("months", month.as_str(), "minutes"), minutes)?;
            state_incr(key_path!("months", month.as_str(), "cost"), cost)?;
        }
        "work" => {
            let project = one_of(entry, "project", "projects")?;
            let by = one_of(entry, "person", "people")?;
            let what = needs(entry, "what")?;
            let work = Work {
                when: entry.when(),
                by,
                what,
            };
            state_push(key_path!("projects", project.as_str(), "work"), work)?;
        }
        "expense" => {
            let project = one_of(entry, "project", "projects")?;
            let amount = amount(entry, "amount")?;
            state_incr(key_path!("projects", project.as_str(), "expenses"), amount)?;
            state_incr(key_path!("projects", project.as_str(), "profit"), -amount)?;
            state_incr(key_path!("profit"), -amount)?;
            let month = month(entry.when());
            state_incr(key_path!("months", month.as_str(), "expenses"), amount)?;
        }
        "invoice" | "payment" => {
            let project = one_of(entry, "project", "projects")?;
            let amount = amount(entry, "amount")?;
            let client: String = state_get(key_path!("projects", project.as_str(), "client"))?;
            let (field, owes) = match entry.kind.as_str() {
                "invoice" => ("invoiced", amount),
                _ => ("paid", -amount),
            };
            state_incr(key_path!("projects", project.as_str(), field), amount)?;
            state_incr(key_path!("clients", client.as_str(), field), amount)?;
            state_incr(key_path!("clients", client.as_str(), "owes"), owes)?;
            let month = month(entry.when());
            state_incr(key_path!("months", month.as_str(), field), amount)?;
            if field == "invoiced" {
                state_incr(key_path!("projects", project.as_str(), "profit"), amount)?;
                state_incr(key_path!("profit"), amount)?;
            }
        }
        "close" => {
            let project = open(entry)?;
            state_set(key_path!("projects", project.as_str(), "open"), false)?;
        }
        other => return Err(Stop::skip(format!("unknown kind {other}"))),
    }
    Ok(())
}

/// The project the entry is about, which must be open.
fn open(entry: &Entry) -> Result<String, Stop> {
    let project = one_of(entry, "project", "projects")?;
    match state_get::<bool>(key_path!("projects", project.as_str(), "open"))? {
        true => Ok(project),
        false => Err(Stop::skip(format!("project {project} is closed"))),
    }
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
