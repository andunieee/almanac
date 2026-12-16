//! Dental clinic: patients, dentists, the treatments each patient gets from each dentist, the
//! sessions they're done in, and what's paid for them, all linked to each other. `patient`
//! entries add a patient (an `id` of your choosing, `name`, the date they were `born`, `phone`,
//! `email`); `dentist` ones a dentist (`id`, `name`, `specialty`); `treatment` ones plan a
//! treatment for a `patient` by a `dentist` (`id`, the `procedure`, which `tooth`, its `price`,
//! and the treatment it `follows`, if it's part of a longer one, like a crown after a root
//! canal); `session` ones say a `patient` was seen by a `dentist` (`id`, how many `minutes`, a
//! `note`); `worked` ones what a `session` did on a `treatment` (a `note`), as many as it worked
//! on; `finish` ones say a `treatment` is done; `cancel` ones cancel it; and `payment` ones what a
//! `patient` paid (`amount`), maybe for a `treatment`. Amounts are in your currency, like
//! `1200.50`. To change something, edit the entry that said it.
//!
//! The state keeps, with amounts in cents:
//!
//! - `patients.<id>`: `name`, `born`, `phone`, `email`, their `treatments` and `sessions` (by
//!   id), what they were `billed`, `paid` and what they `owe`, and `dentists.<dentist>`: how many
//!   sessions they had with each;
//! - `dentists.<id>`: `name`, `specialty`, how many `sessions` they had and their `minutes`, what
//!   their treatments were `billed`, and `patients.<patient>`: how many sessions they had with
//!   each;
//! - `treatments.<id>`: `patient`, `dentist`, `procedure`, `tooth`, `price`, the treatment it
//!   `follows` and those that follow it (`followed_by`), whether it's `planned`, `started`,
//!   `finished` or `cancelled` (`status`), its `sessions` (`session`, `when`, `dentist`, `note`),
//!   what was `paid` for it and what's `owed`;
//! - `sessions.<id>`: `patient`, `dentist`, `when`, `minutes`, `note`, and the `treatments` it
//!   worked on (`treatment`, `note`);
//! - `months.<yyyy-mm>`: what was `billed` and `paid`, and how many `sessions` there were;
//! - `owed`: what all patients owe;
//! - `names.<patients, dentists, treatments or sessions>.<id>`: what each is called.

use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    state::{Entry, Stop},
    state_app, state_get, state_incr, state_push, state_set,
};
use rmpv::Value;
use serde::Serialize;

#[derive(Serialize)]
struct Patient {
    name: String,
    born: Option<u64>,
    phone: Option<String>,
    email: Option<String>,
    billed: i64,
    paid: i64,
    owes: i64,
}

#[derive(Serialize)]
struct Dentist {
    name: String,
    specialty: Option<String>,
    sessions: i64,
    minutes: i64,
    billed: i64,
}

#[derive(Serialize)]
struct Treatment {
    patient: String,
    dentist: String,
    procedure: String,
    tooth: Option<String>,
    price: i64,
    follows: Option<String>,
    status: &'static str,
    paid: i64,
    owed: i64,
}

#[derive(Serialize)]
struct Session {
    patient: String,
    dentist: String,
    when: u64,
    minutes: Option<i64>,
    note: Option<String>,
}

/// A session's work on a treatment, as the treatment keeps it.
#[derive(Serialize)]
struct Worked {
    session: String,
    when: u64,
    dentist: String,
    note: Option<String>,
}

/// And as the session keeps it.
#[derive(Serialize)]
struct WorkedOn {
    treatment: String,
    note: Option<String>,
}

fn apply(entry: &Entry) -> Result<(), Stop> {
    match entry.kind.as_str() {
        "patient" => {
            let (id, name) = (needs(entry, "id")?, needs(entry, "name")?);
            add(entry, "patients", &id, &name)?;
            let patient = Patient {
                name,
                born: time(entry, "born"),
                phone: text(entry, "phone"),
                email: text(entry, "email"),
                billed: 0,
                paid: 0,
                owes: 0,
            };
            state_set(key_path!("patients", id.as_str()), patient)?;
        }
        "dentist" => {
            let (id, name) = (needs(entry, "id")?, needs(entry, "name")?);
            add(entry, "dentists", &id, &name)?;
            let dentist = Dentist {
                name,
                specialty: text(entry, "specialty"),
                sessions: 0,
                minutes: 0,
                billed: 0,
            };
            state_set(key_path!("dentists", id.as_str()), dentist)?;
        }
        "treatment" => {
            let id = needs(entry, "id")?;
            let patient = one_of(entry, "patient", "patients")?;
            let dentist = one_of(entry, "dentist", "dentists")?;
            let procedure = needs(entry, "procedure")?;
            let tooth = text(entry, "tooth");
            let follows = match text(entry, "follows") {
                Some(_) => Some(one_of(entry, "follows", "treatments")?),
                None => None,
            };
            if let Some(follows) = &follows {
                let of: String = state_get(key_path!("treatments", follows.as_str(), "patient"))?;
                if of != patient {
                    return Err(Stop::skip(format!("{follows} is another patient's")));
                }
            }
            let whose: String = state_get(key_path!("names", "patients", patient.as_str()))?;
            let name = match &tooth {
                Some(tooth) => format!("{procedure} ({tooth}), {whose}"),
                None => format!("{procedure}, {whose}"),
            };
            add(entry, "treatments", &id, &name)?;
            let price = cents(entry, "price").filter(|p| *p > 0).unwrap_or(0);
            let (p, d) = (patient.as_str(), dentist.as_str());
            state_push(key_path!("patients", p, "treatments"), id.as_str())?;
            if let Some(follows) = &follows {
                let at = key_path!("treatments", follows.as_str(), "followed_by");
                state_push(at, id.as_str())?;
            }
            billed(entry, p, d, price)?;
            let treatment = Treatment {
                patient,
                dentist,
                procedure,
                tooth,
                price,
                follows,
                status: "planned",
                paid: 0,
                owed: price,
            };
            state_set(key_path!("treatments", id.as_str()), treatment)?;
        }
        "session" => {
            let id = needs(entry, "id")?;
            let patient = one_of(entry, "patient", "patients")?;
            let dentist = one_of(entry, "dentist", "dentists")?;
            let whose: String = state_get(key_path!("names", "patients", patient.as_str()))?;
            add(
                entry,
                "sessions",
                &id,
                &format!("{whose}, {}", day(entry.when())),
            )?;
            let minutes = number(entry, "minutes").map(|m| m.round() as i64);
            let (p, d) = (patient.as_str(), dentist.as_str());
            state_push(key_path!("patients", p, "sessions"), id.as_str())?;
            state_incr(key_path!("patients", p, "dentists", d), 1)?;
            state_incr(key_path!("dentists", d, "patients", p), 1)?;
            state_incr(key_path!("dentists", d, "sessions"), 1)?;
            state_incr(key_path!("dentists", d, "minutes"), minutes.unwrap_or(0))?;
            let month = month(entry.when());
            state_incr(key_path!("months", month.as_str(), "sessions"), 1)?;
            let session = Session {
                patient,
                dentist,
                when: entry.when(),
                minutes,
                note: text(entry, "note"),
            };
            state_set(key_path!("sessions", id.as_str()), session)?;
        }
        "worked" => {
            let session = one_of(entry, "session", "sessions")?;
            let (treatment, status) = going(entry)?;
            let s = session.as_str();
            let patient: String = state_get(key_path!("sessions", s, "patient"))?;
            let of: String = state_get(key_path!("treatments", treatment.as_str(), "patient"))?;
            if of != patient {
                return Err(Stop::skip(format!("{treatment} is another patient's")));
            }
            let note = text(entry, "note");
            let worked = Worked {
                session: session.clone(),
                when: state_get(key_path!("sessions", s, "when"))?,
                dentist: state_get(key_path!("sessions", s, "dentist"))?,
                note: note.clone(),
            };
            let t = treatment.as_str();
            state_push(key_path!("treatments", t, "sessions"), worked)?;
            let on = WorkedOn {
                treatment: treatment.clone(),
                note,
            };
            state_push(key_path!("sessions", s, "treatments"), on)?;
            if status == "planned" {
                state_set(key_path!("treatments", t, "status"), "started")?;
            }
        }
        "finish" => {
            let (treatment, _) = going(entry)?;
            state_set(
                key_path!("treatments", treatment.as_str(), "status"),
                "finished",
            )?;
        }
        "cancel" => {
            let (treatment, _) = going(entry)?;
            let t = treatment.as_str();
            state_set(key_path!("treatments", t, "status"), "cancelled")?;
            // what's left to pay isn't billed anymore
            let owed: i64 = state_get(key_path!("treatments", t, "owed"))?;
            let patient: String = state_get(key_path!("treatments", t, "patient"))?;
            let dentist: String = state_get(key_path!("treatments", t, "dentist"))?;
            state_set(key_path!("treatments", t, "owed"), 0)?;
            billed(entry, &patient, &dentist, -owed)?;
        }
        "payment" => {
            let patient = one_of(entry, "patient", "patients")?;
            let amount = amount(entry, "amount")?;
            if text(entry, "treatment").is_some() {
                let treatment = one_of(entry, "treatment", "treatments")?;
                let t = treatment.as_str();
                let of: String = state_get(key_path!("treatments", t, "patient"))?;
                if of != patient {
                    return Err(Stop::skip(format!("{treatment} is another patient's")));
                }
                state_incr(key_path!("treatments", t, "paid"), amount)?;
                state_incr(key_path!("treatments", t, "owed"), -amount)?;
            }
            state_incr(key_path!("patients", patient.as_str(), "paid"), amount)?;
            state_incr(key_path!("patients", patient.as_str(), "owes"), -amount)?;
            state_incr(key_path!("owed"), -amount)?;
            let month = month(entry.when());
            state_incr(key_path!("months", month.as_str(), "paid"), amount)?;
        }
        other => return Err(Stop::skip(format!("unknown kind {other}"))),
    }
    Ok(())
}

/// Bills a patient `amount` for a dentist's treatment (or takes it back, if it's negative).
fn billed(entry: &Entry, patient: &str, dentist: &str, amount: i64) -> Result<(), Stop> {
    state_incr(key_path!("patients", patient, "billed"), amount)?;
    state_incr(key_path!("patients", patient, "owes"), amount)?;
    state_incr(key_path!("dentists", dentist, "billed"), amount)?;
    state_incr(key_path!("owed"), amount)?;
    let month = month(entry.when());
    state_incr(key_path!("months", month.as_str(), "billed"), amount)?;
    Ok(())
}

/// The treatment the entry is about, and its status, which must be one it can go on from.
fn going(entry: &Entry) -> Result<(String, String), Stop> {
    let treatment = one_of(entry, "treatment", "treatments")?;
    let status: String = state_get(key_path!("treatments", treatment.as_str(), "status"))?;
    match status.as_str() {
        "finished" | "cancelled" => Err(Stop::skip(format!("{treatment} is {status}"))),
        _ => Ok((treatment, status)),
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

/// The year, month and day of unix seconds, in UTC.
fn civil(secs: u64) -> (i64, i64, i64) {
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// `yyyy-mm` of unix seconds, in UTC.
fn month(secs: u64) -> String {
    let (year, month, _) = civil(secs);
    format!("{year:04}-{month:02}")
}

/// `yyyy-mm-dd` of unix seconds, in UTC.
fn day(secs: u64) -> String {
    let (year, month, day) = civil(secs);
    format!("{year:04}-{month:02}-{day:02}")
}

state_app!(apply);
