//! Inventory: items in stock, and what was sold. `item` entries describe one (a `sku`, its
//! `name` and `price` in cents; again to change them), `stock` entries add `n` of it, and
//! `sale` entries sell `n` (1 if it's not given), which there must be in stock.
//!
//! The state keeps `items.<sku>` (`{name, price, stock, sold}`), and the sales: `sales.total`
//! (in cents), `sales.count`, and `months.<yyyy-mm>` (`{total, count}`).

use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    state::{Entry, Stop},
    state_app, state_get, state_incr, state_set,
};

fn apply(entry: &Entry) -> Result<(), Stop> {
    let sku = entry
        .get_string("sku")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Stop::Skip("which item (its `sku`)?".into()))?;
    let known = state_get::<String>(key_path!("items", sku.as_str(), "name")).is_ok();
    let n = entry.get_i64("n").unwrap_or(1);
    match entry.kind.as_str() {
        "item" => {
            let name = entry
                .get_string("name")
                .filter(|n| !n.trim().is_empty())
                .ok_or_else(|| Stop::Skip("an item needs a name".into()))?;
            let price = entry
                .get_i64("price")
                .filter(|p| *p >= 0)
                .ok_or_else(|| Stop::Skip("its price is a number of cents".into()))?;
            state_set(key_path!("items", sku.as_str(), "name"), name)?;
            state_set(key_path!("items", sku.as_str(), "price"), price)?;
            if !known {
                state_set(key_path!("items", sku.as_str(), "stock"), 0)?;
                state_set(key_path!("items", sku.as_str(), "sold"), 0)?;
            }
        }
        _ if !known => return Err(Stop::Skip(format!("there's no item {sku}"))),
        _ if n <= 0 => return Err(Stop::Skip(format!("{n} isn't a quantity"))),
        "stock" => state_incr(key_path!("items", sku.as_str(), "stock"), n)?,
        "sale" => {
            let stock: i64 = state_get(key_path!("items", sku.as_str(), "stock")).unwrap_or(0);
            if stock < n {
                return Err(Stop::Skip(format!("there are only {stock} of {sku}")));
            }
            let price: i64 = state_get(key_path!("items", sku.as_str(), "price")).unwrap_or(0);
            state_incr(key_path!("items", sku.as_str(), "stock"), -n)?;
            state_incr(key_path!("items", sku.as_str(), "sold"), n)?;
            state_incr(key_path!("sales", "total"), price * n)?;
            state_incr(key_path!("sales", "count"), 1)?;
            let month = month(entry.when());
            state_incr(key_path!("months", month.as_str(), "total"), price * n)?;
            state_incr(key_path!("months", month.as_str(), "count"), 1)?;
        }
        other => return Err(Stop::Skip(format!("unknown kind {other}"))),
    }
    Ok(())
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
