//! What the service keeps besides the ledgers, in `<data dir>/service.db` (SQLite): its users,
//! their sessions and API keys, which ledgers are whose, the sources of the state modules compiled
//! for them, their views, and their usage.
//!
//! Secrets are kept as SHA-256 hashes: a session's token and an API key are only known to whom
//! they're given, once.

use crate::billing::{Metric, month_of};
use almanac_backup::Config as Bucket;
use rusqlite::{
    Connection, OptionalExtension, params, params_from_iter,
    types::{Value, ValueRef},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Mutex, MutexGuard},
};

pub type UserId = i64;

/// A row of a table, by column.
pub type Row = serde_json::Map<String, serde_json::Value>;

/// The tables backups have, each after those it refers to.
const BACKED_UP: &[&str] = &[
    "users", "api_keys", "ledgers", "sources", "views", "usage", "buckets",
];

pub struct Db {
    conn: Mutex<Connection>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct User {
    pub id: UserId,
    /// the Google account's email they sign in with too, if they linked one
    pub google: Option<String>,
    /// the most they'll spend in a month, in US dollars
    pub limit: f64,
    pub created: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ApiKey {
    pub id: i64,
    pub name: String,
    /// its first characters, to tell it apart
    pub prefix: String,
    /// the ledgers it reaches (ids), all of its user's when missing
    pub ledgers: Option<Vec<String>>,
    /// it may add entries and change ledgers, not just read them
    pub write: bool,
    pub created: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct View {
    /// where it's served: `/v/<id>`
    pub id: String,
    pub user: UserId,
    pub ledger: String,
    pub kind: ViewKind,
    pub title: String,
    /// its own settings, which it reads
    pub params: BTreeMap<String, String>,
    pub access: Access,
    /// opens it to anyone with its link, `/v/<id>#<link>`, when its access is `link`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    pub enabled: bool,
    pub created: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase", tag = "type", content = "module")]
pub enum ViewKind {
    /// the built-in query view, which browses the ledger's states and entries
    Query,
    /// a wasm module, by its hash
    Wasm(String),
    /// one of the views its ledger's config names, by its name, which its leader keeps
    Ledger(String),
}

/// Who may open a view.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    /// anyone
    Public,
    /// anyone with its link
    Link,
    /// its owner, signed in to the dashboard
    Private,
}

/// The hash a secret is kept as.
pub fn hash_secret(secret: &str) -> String {
    almanac_common::entry::to_hex(&Sha256::digest(secret.as_bytes()))
}

impl Db {
    pub fn open(path: &Path) -> anyhow::Result<Db> {
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS users (
                 id INTEGER PRIMARY KEY,
                 -- the secret they sign in with, hashed
                 secret TEXT NOT NULL UNIQUE,
                 -- the Google account they sign in with too: its subject, and its email
                 google_sub TEXT UNIQUE,
                 google_email TEXT,
                 limit_usd REAL NOT NULL,
                 created INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS sessions (
                 token TEXT PRIMARY KEY,
                 user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                 expires INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS api_keys (
                 id INTEGER PRIMARY KEY,
                 user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                 name TEXT NOT NULL,
                 hash TEXT NOT NULL UNIQUE,
                 prefix TEXT NOT NULL,
                 ledgers TEXT,
                 write INTEGER NOT NULL,
                 created INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS ledgers (
                 id TEXT PRIMARY KEY,
                 user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                 created INTEGER NOT NULL,
                 -- when its bytes were last measured: it's charged for those since
                 sampled INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS sources (
                 user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                 module TEXT NOT NULL,
                 source TEXT NOT NULL,
                 PRIMARY KEY (user_id, module)
             );
             CREATE TABLE IF NOT EXISTS views (
                 id TEXT PRIMARY KEY,
                 user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                 json TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS usage (
                 user_id INTEGER NOT NULL,
                 month TEXT NOT NULL,
                 ledger TEXT NOT NULL,
                 metric TEXT NOT NULL,
                 amount INTEGER NOT NULL,
                 PRIMARY KEY (user_id, month, ledger, metric)
             );
             -- where users have their ledgers backed up, with the key to it
             CREATE TABLE IF NOT EXISTS buckets (
                 user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
                 json TEXT NOT NULL
             );",
        )?;
        Ok(Db {
            conn: Mutex::new(conn),
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    // backups

    /// Every row of the tables backups have, with its table.
    pub fn rows(&self) -> anyhow::Result<Vec<(String, Row)>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut all = Vec::new();
        for table in BACKED_UP {
            let mut statement = tx.prepare(&format!("SELECT * FROM {table}"))?;
            let columns: Vec<String> = (statement.column_names().iter())
                .map(|c| c.to_string())
                .collect();
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let mut values = Row::new();
                for (i, column) in columns.iter().enumerate() {
                    let value = match row.get_ref(i)? {
                        ValueRef::Null => serde_json::Value::Null,
                        ValueRef::Integer(n) => n.into(),
                        ValueRef::Real(n) => n.into(),
                        ValueRef::Text(text) => std::str::from_utf8(text)?.into(),
                        ValueRef::Blob(_) => anyhow::bail!("{table}.{column} has bytes"),
                    };
                    values.insert(column.clone(), value);
                }
                all.push((table.to_string(), values));
            }
        }
        Ok(all)
    }

    /// Whether it has no users.
    pub fn is_empty(&self) -> anyhow::Result<bool> {
        let none = "SELECT NOT EXISTS (SELECT 1 FROM users)";
        Ok(self.conn().query_row(none, [], |r| r.get(0))?)
    }

    /// Puts back what [`Db::rows`] gave. Ledgers aren't charged for the time they were gone.
    pub fn restore_rows(
        &self,
        rows: impl IntoIterator<Item = (String, Row)>,
    ) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for (table, row) in rows {
            anyhow::ensure!(
                BACKED_UP.contains(&table.as_str()),
                "there's no table {table} here"
            );
            let columns: Vec<String> = (row.keys())
                .map(|c| format!("\"{}\"", c.replace('"', "\"\"")))
                .collect();
            let values = (row.values())
                .map(|value| {
                    Ok(match value {
                        serde_json::Value::Null => Value::Null,
                        serde_json::Value::String(text) => Value::Text(text.clone()),
                        serde_json::Value::Number(n) => match n.as_i64() {
                            Some(n) => Value::Integer(n),
                            None => Value::Real(n.as_f64().unwrap_or_default()),
                        },
                        other => anyhow::bail!("{table} can't have {other}"),
                    })
                })
                .collect::<anyhow::Result<Vec<Value>>>()?;
            let places = vec!["?"; values.len()].join(", ");
            let columns = columns.join(", ");
            let insert = format!("INSERT INTO {table} ({columns}) VALUES ({places})");
            tx.execute(&insert, params_from_iter(values))?;
        }
        tx.execute(
            "UPDATE ledgers SET sampled = ?",
            [almanac::now_secs() as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    // users

    /// Makes a user who signs in with `secret`, and with a Google account (its subject and its
    /// email) if one is given; fails if that one is someone else's.
    pub fn add_user(
        &self,
        secret: &str,
        google: Option<(&str, &str)>,
        limit: f64,
    ) -> anyhow::Result<User> {
        let created = almanac::now_secs();
        let conn = self.conn();
        conn.execute(
            "INSERT INTO users (secret, google_sub, google_email, limit_usd, created)
             VALUES (?, ?, ?, ?, ?)",
            params![
                hash_secret(secret),
                google.map(|g| g.0),
                google.map(|g| g.1),
                limit,
                created as i64
            ],
        )?;
        Ok(User {
            id: conn.last_insert_rowid(),
            google: google.map(|g| g.1.to_string()),
            limit,
            created,
        })
    }

    fn user_row(row: &rusqlite::Row) -> rusqlite::Result<User> {
        Ok(User {
            id: row.get(0)?,
            google: row.get(1)?,
            limit: row.get(2)?,
            created: row.get::<_, i64>(3)? as u64,
        })
    }

    fn user_where(
        &self,
        condition: &str,
        value: impl rusqlite::ToSql,
    ) -> anyhow::Result<Option<User>> {
        Ok(self
            .conn()
            .query_row(
                &format!(
                    "SELECT id, google_email, limit_usd, created FROM users WHERE {condition}"
                ),
                [value],
                Self::user_row,
            )
            .optional()?)
    }

    pub fn user(&self, id: UserId) -> anyhow::Result<Option<User>> {
        self.user_where("id = ?", id)
    }

    /// The user who signs in with `secret`.
    pub fn user_by_secret(&self, secret: &str) -> anyhow::Result<Option<User>> {
        self.user_where("secret = ?", hash_secret(secret))
    }

    /// The user who signs in with the Google account whose subject is `sub`.
    pub fn user_by_google(&self, sub: &str) -> anyhow::Result<Option<User>> {
        self.user_where("google_sub = ?", sub)
    }

    /// Makes `secret` the one `user` signs in with, in place of the one they had.
    pub fn set_secret(&self, user: UserId, secret: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE users SET secret = ? WHERE id = ?",
            params![hash_secret(secret), user],
        )?;
        Ok(())
    }

    /// Links a Google account (its subject and its email) to `user`; fails if it's someone
    /// else's.
    pub fn set_google(&self, user: UserId, sub: &str, email: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE users SET google_sub = ?, google_email = ? WHERE id = ?",
            params![sub, email, user],
        )?;
        Ok(())
    }

    pub fn set_limit(&self, user: UserId, limit: f64) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE users SET limit_usd = ? WHERE id = ?",
            params![limit, user],
        )?;
        Ok(())
    }

    // sessions

    pub fn add_session(&self, token: &str, user: UserId, expires: u64) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO sessions (token, user_id, expires) VALUES (?, ?, ?)",
            params![hash_secret(token), user, expires as i64],
        )?;
        Ok(())
    }

    /// Whose session `token` is, if it's still good.
    pub fn session(&self, token: &str) -> anyhow::Result<Option<UserId>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT user_id FROM sessions WHERE token = ? AND expires > ?",
                params![hash_secret(token), almanac::now_secs() as i64],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn remove_session(&self, token: &str) -> anyhow::Result<()> {
        self.conn()
            .execute("DELETE FROM sessions WHERE token = ?", [hash_secret(token)])?;
        Ok(())
    }

    /// Ends every session of `user` but the one with `token`.
    pub fn remove_other_sessions(&self, user: UserId, token: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "DELETE FROM sessions WHERE user_id = ? AND token != ?",
            params![user, hash_secret(token)],
        )?;
        Ok(())
    }

    // API keys

    pub fn add_api_key(
        &self,
        user: UserId,
        name: &str,
        key: &str,
        ledgers: Option<&[String]>,
        write: bool,
    ) -> anyhow::Result<ApiKey> {
        let created = almanac::now_secs();
        let prefix: String = key.chars().take(8).collect();
        let ledgers_json = ledgers.map(|l| serde_json::to_string(l).unwrap_or_default());
        let conn = self.conn();
        conn.execute(
            "INSERT INTO api_keys (user_id, name, hash, prefix, ledgers, write, created)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![
                user,
                name,
                hash_secret(key),
                prefix,
                ledgers_json,
                write,
                created as i64
            ],
        )?;
        Ok(ApiKey {
            id: conn.last_insert_rowid(),
            name: name.into(),
            prefix,
            ledgers: ledgers.map(<[String]>::to_vec),
            write,
            created,
        })
    }

    fn key_row(row: &rusqlite::Row) -> rusqlite::Result<ApiKey> {
        let ledgers: Option<String> = row.get(3)?;
        Ok(ApiKey {
            id: row.get(0)?,
            name: row.get(1)?,
            prefix: row.get(2)?,
            ledgers: ledgers.and_then(|l| serde_json::from_str(&l).ok()),
            write: row.get(4)?,
            created: row.get::<_, i64>(5)? as u64,
        })
    }

    pub fn api_keys(&self, user: UserId) -> anyhow::Result<Vec<ApiKey>> {
        let conn = self.conn();
        let mut statement = conn.prepare(
            "SELECT id, name, prefix, ledgers, write, created FROM api_keys
             WHERE user_id = ? ORDER BY id",
        )?;
        let keys = statement
            .query_map([user], Self::key_row)?
            .collect::<Result<_, _>>()?;
        Ok(keys)
    }

    /// Whose key `key` is, and the key.
    pub fn api_key(&self, key: &str) -> anyhow::Result<Option<(UserId, ApiKey)>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT id, name, prefix, ledgers, write, created, user_id FROM api_keys
                 WHERE hash = ?",
                [hash_secret(key)],
                |row| Ok((row.get(6)?, Self::key_row(row)?)),
            )
            .optional()?)
    }

    pub fn remove_api_key(&self, user: UserId, id: i64) -> anyhow::Result<bool> {
        Ok(self.conn().execute(
            "DELETE FROM api_keys WHERE user_id = ? AND id = ?",
            params![user, id],
        )? > 0)
    }

    // ledgers

    /// Makes `ledger` the user's, unless it's someone else's. Says whether it's theirs.
    pub fn claim_ledger(&self, user: UserId, ledger: &str) -> anyhow::Result<bool> {
        let conn = self.conn();
        let now = almanac::now_secs() as i64;
        conn.execute(
            "INSERT OR IGNORE INTO ledgers (id, user_id, created, sampled) VALUES (?, ?, ?, ?)",
            params![ledger, user, now, now],
        )?;
        let owner: UserId =
            conn.query_row("SELECT user_id FROM ledgers WHERE id = ?", [ledger], |r| {
                r.get(0)
            })?;
        Ok(owner == user)
    }

    pub fn ledger_owner(&self, ledger: &str) -> anyhow::Result<Option<UserId>> {
        Ok(self
            .conn()
            .query_row("SELECT user_id FROM ledgers WHERE id = ?", [ledger], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn ledgers_of(&self, user: UserId) -> anyhow::Result<Vec<String>> {
        let conn = self.conn();
        let mut statement =
            conn.prepare("SELECT id FROM ledgers WHERE user_id = ? ORDER BY created")?;
        let ids = statement
            .query_map([user], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(ids)
    }

    /// Every ledger that's someone's, and whose.
    pub fn all_ledgers(&self) -> anyhow::Result<Vec<(String, UserId)>> {
        let conn = self.conn();
        let mut statement = conn.prepare("SELECT id, user_id FROM ledgers")?;
        let all = statement
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        Ok(all)
    }

    /// When the ledger's bytes were last measured, and now that they are: the seconds between.
    pub fn sampled(&self, ledger: &str, now: u64) -> anyhow::Result<u64> {
        let conn = self.conn();
        let last: Option<i64> = conn
            .query_row("SELECT sampled FROM ledgers WHERE id = ?", [ledger], |r| {
                r.get(0)
            })
            .optional()?;
        conn.execute(
            "UPDATE ledgers SET sampled = ? WHERE id = ?",
            params![now as i64, ledger],
        )?;
        Ok(last.map_or(0, |last| now.saturating_sub(last as u64)))
    }

    pub fn remove_ledger(&self, ledger: &str) -> anyhow::Result<()> {
        let conn = self.conn();
        conn.execute("DELETE FROM ledgers WHERE id = ?", [ledger])?;
        let views: Vec<String> = conn
            .prepare("SELECT id, json FROM views")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .filter_map(Result::ok)
            .filter(|(_, json)| {
                serde_json::from_str::<View>(json).is_ok_and(|v| v.ledger == ledger)
            })
            .map(|(id, _)| id)
            .collect();
        for id in views {
            conn.execute("DELETE FROM views WHERE id = ?", [id])?;
        }
        Ok(())
    }

    // sources

    pub fn save_source(&self, user: UserId, module: &str, source: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO sources (user_id, module, source) VALUES (?, ?, ?)",
            params![user, module, source],
        )?;
        Ok(())
    }

    /// The source of `module`, if it was compiled here for the user.
    pub fn source(&self, user: UserId, module: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT source FROM sources WHERE user_id = ? AND module = ?",
                params![user, module],
                |r| r.get(0),
            )
            .optional()?)
    }

    // views

    /// Adds or replaces a view; fails if its id is someone else's.
    pub fn put_view(&self, view: &View) -> anyhow::Result<()> {
        let conn = self.conn();
        let owner: Option<UserId> = conn
            .query_row("SELECT user_id FROM views WHERE id = ?", [&view.id], |r| {
                r.get(0)
            })
            .optional()?;
        if owner.is_some_and(|o| o != view.user) {
            anyhow::bail!("there's a view at /v/{} already", view.id);
        }
        conn.execute(
            "INSERT OR REPLACE INTO views (id, user_id, json) VALUES (?, ?, ?)",
            params![view.id, view.user, serde_json::to_string(view)?],
        )?;
        Ok(())
    }

    pub fn view(&self, id: &str) -> anyhow::Result<Option<View>> {
        let json: Option<String> = self
            .conn()
            .query_row("SELECT json FROM views WHERE id = ?", [id], |r| r.get(0))
            .optional()?;
        Ok(json.and_then(|j| serde_json::from_str(&j).ok()))
    }

    pub fn views_of(&self, user: UserId) -> anyhow::Result<Vec<View>> {
        let conn = self.conn();
        let mut statement = conn.prepare("SELECT json FROM views WHERE user_id = ? ORDER BY id")?;
        let views = statement
            .query_map([user], |r| r.get::<_, String>(0))?
            .filter_map(Result::ok)
            .filter_map(|j| serde_json::from_str(&j).ok())
            .collect();
        Ok(views)
    }

    /// The modules every view runs, to keep them.
    pub fn view_modules(&self) -> anyhow::Result<Vec<String>> {
        let conn = self.conn();
        let mut statement = conn.prepare("SELECT json FROM views")?;
        let modules = statement
            .query_map([], |r| r.get::<_, String>(0))?
            .filter_map(Result::ok)
            .filter_map(|j| serde_json::from_str::<View>(&j).ok())
            .filter_map(|v| match v.kind {
                ViewKind::Wasm(hash) => Some(hash),
                ViewKind::Query | ViewKind::Ledger(_) => None,
            })
            .collect();
        Ok(modules)
    }

    pub fn remove_view(&self, user: UserId, id: &str) -> anyhow::Result<bool> {
        Ok(self.conn().execute(
            "DELETE FROM views WHERE user_id = ? AND id = ?",
            params![user, id],
        )? > 0)
    }

    // buckets

    pub fn set_bucket(&self, user: UserId, bucket: Option<&Bucket>) -> anyhow::Result<()> {
        let conn = self.conn();
        match bucket {
            Some(bucket) => conn.execute(
                "INSERT OR REPLACE INTO buckets (user_id, json) VALUES (?, ?)",
                params![user, serde_json::to_string(bucket)?],
            )?,
            None => conn.execute("DELETE FROM buckets WHERE user_id = ?", [user])?,
        };
        Ok(())
    }

    pub fn bucket(&self, user: UserId) -> anyhow::Result<Option<Bucket>> {
        let json: Option<String> = self
            .conn()
            .query_row("SELECT json FROM buckets WHERE user_id = ?", [user], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(json.map(|json| serde_json::from_str(&json)).transpose()?)
    }

    /// Who has a bucket.
    pub fn with_buckets(&self) -> anyhow::Result<Vec<UserId>> {
        let conn = self.conn();
        let mut statement = conn.prepare("SELECT user_id FROM buckets")?;
        let users = statement
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(users)
    }

    // usage

    /// Counts `amount` more of `metric` for the user, this month, on `ledger` (empty when it's
    /// on none).
    pub fn add_usage(
        &self,
        user: UserId,
        ledger: &str,
        metric: Metric,
        amount: i64,
    ) -> anyhow::Result<()> {
        if amount == 0 {
            return Ok(());
        }
        let month = month_of(almanac::now_secs());
        self.conn().execute(
            "INSERT INTO usage (user_id, month, ledger, metric, amount) VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (user_id, month, ledger, metric) DO UPDATE SET amount = amount + ?5",
            params![user, month, ledger, metric.name(), amount],
        )?;
        Ok(())
    }

    /// The user's usage in `month`, each metric's total.
    pub fn usage(&self, user: UserId, month: &str) -> anyhow::Result<Vec<(Metric, i64)>> {
        let conn = self.conn();
        let mut statement = conn.prepare(
            "SELECT metric, SUM(amount) FROM usage WHERE user_id = ? AND month = ?
             GROUP BY metric",
        )?;
        let usage = statement
            .query_map(params![user, month], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?
            .filter_map(Result::ok)
            .filter_map(|(m, n)| Some((Metric::parse(&m)?, n)))
            .collect();
        Ok(usage)
    }

    /// The user's usage in `month` by ledger, each metric's total.
    pub fn usage_by_ledger(
        &self,
        user: UserId,
        month: &str,
    ) -> anyhow::Result<BTreeMap<String, Vec<(Metric, i64)>>> {
        let conn = self.conn();
        let mut statement = conn
            .prepare("SELECT ledger, metric, amount FROM usage WHERE user_id = ? AND month = ?")?;
        let mut by = BTreeMap::<String, Vec<(Metric, i64)>>::new();
        for row in statement.query_map(params![user, month], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })? {
            let (ledger, metric, amount) = row?;
            if let Some(metric) = Metric::parse(&metric) {
                by.entry(ledger).or_default().push((metric, amount));
            }
        }
        Ok(by)
    }

    /// The months the user used anything in, newest first.
    pub fn months(&self, user: UserId) -> anyhow::Result<Vec<String>> {
        let conn = self.conn();
        let mut statement =
            conn.prepare("SELECT DISTINCT month FROM usage WHERE user_id = ? ORDER BY month DESC")?;
        let months = statement
            .query_map([user], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(months)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("service.db")).unwrap();
        (dir, db)
    }

    #[test]
    fn ledgers_and_views_are_their_owners() {
        let (_dir, db) = db();
        let ana = db.add_user("ana's", None, 10.0).unwrap();
        let bo = db.add_user("bo's", None, 10.0).unwrap();

        assert!(db.claim_ledger(ana.id, "l1").unwrap());
        assert!(!db.claim_ledger(bo.id, "l1").unwrap());
        assert_eq!(db.ledger_owner("l1").unwrap(), Some(ana.id));
        assert_eq!(db.ledgers_of(bo.id).unwrap(), Vec::<String>::new());

        let view = View {
            id: "ana-sales".into(),
            user: ana.id,
            ledger: "l1".into(),
            kind: ViewKind::Query,
            title: String::new(),
            params: BTreeMap::new(),
            access: Access::Public,
            link: None,
            enabled: true,
            created: 0,
        };
        db.put_view(&view).unwrap();
        assert!(
            db.put_view(&View {
                user: bo.id,
                ..view.clone()
            })
            .is_err()
        );
        db.remove_ledger("l1").unwrap();
        assert!(db.view("ana-sales").unwrap().is_none());
    }

    #[test]
    fn users_sign_in_with_their_secret_or_their_google_account() {
        let (_dir, db) = db();
        let ana = db.add_user("ana's", None, 10.0).unwrap();
        let bo = db.add_user("bo's", Some(("g-bo", "bo@x")), 10.0).unwrap();
        assert!(db.add_user("ana's", None, 10.0).is_err());
        assert!(db.add_user("other", Some(("g-bo", "bo@x")), 10.0).is_err());
        assert_eq!(db.user_by_secret("ana's").unwrap(), Some(ana.clone()));
        assert_eq!(db.user_by_secret("nobody's").unwrap(), None);
        assert_eq!(db.user_by_google("g-bo").unwrap(), Some(bo.clone()));
        assert_eq!(bo.google.as_deref(), Some("bo@x"));

        db.set_secret(ana.id, "ana's new").unwrap();
        assert_eq!(db.user_by_secret("ana's").unwrap(), None);
        assert_eq!(db.user_by_secret("ana's new").unwrap().unwrap().id, ana.id);
        assert!(db.set_google(ana.id, "g-bo", "bo@x").is_err());
        db.set_google(ana.id, "g-ana", "ana@x").unwrap();
        let found = db.user_by_google("g-ana").unwrap().unwrap();
        assert_eq!((found.id, found.google), (ana.id, Some("ana@x".into())));
    }

    #[test]
    fn secrets_are_kept_hashed() {
        let (_dir, db) = db();
        let ana = db.add_user("ana's", None, 10.0).unwrap();
        db.add_session("token", ana.id, almanac::now_secs() + 60)
            .unwrap();
        assert_eq!(db.session("token").unwrap(), Some(ana.id));
        assert_eq!(db.session("other").unwrap(), None);
        db.add_session("stale", ana.id, almanac::now_secs() - 1)
            .unwrap();
        assert_eq!(db.session("stale").unwrap(), None);
        db.add_session("elsewhere", ana.id, almanac::now_secs() + 60)
            .unwrap();
        db.remove_other_sessions(ana.id, "token").unwrap();
        assert_eq!(db.session("elsewhere").unwrap(), None);
        assert_eq!(db.session("token").unwrap(), Some(ana.id));

        let key = db
            .add_api_key(
                ana.id,
                "ci",
                "abcdef0123456789",
                Some(&["l1".into()]),
                false,
            )
            .unwrap();
        assert_eq!(key.prefix, "abcdef01");
        let (user, found) = db.api_key("abcdef0123456789").unwrap().unwrap();
        assert_eq!((user, found), (ana.id, key.clone()));
        let kept: String = db
            .conn()
            .query_row("SELECT hash FROM api_keys", [], |r| r.get(0))
            .unwrap();
        assert!(!kept.contains("abcdef"));
        let kept: String = db
            .conn()
            .query_row("SELECT secret FROM users", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kept, hash_secret("ana's"));
        assert!(db.remove_api_key(ana.id, key.id).unwrap());
        assert!(db.api_key("abcdef0123456789").unwrap().is_none());
    }

    #[test]
    fn usage_adds_up() {
        let (_dir, db) = db();
        let ana = db.add_user("ana's", None, 10.0).unwrap();
        db.add_usage(ana.id, "l1", Metric::Fuel, 5).unwrap();
        db.add_usage(ana.id, "l1", Metric::Fuel, 7).unwrap();
        db.add_usage(ana.id, "l2", Metric::Fuel, 1).unwrap();
        db.add_usage(ana.id, "", Metric::Compiles, 2).unwrap();
        let month = month_of(almanac::now_secs());
        let mut usage = db.usage(ana.id, &month).unwrap();
        usage.sort_by_key(|(m, _)| m.name());
        assert_eq!(usage, vec![(Metric::Compiles, 2), (Metric::Fuel, 13)]);
        assert_eq!(
            db.usage_by_ledger(ana.id, &month).unwrap()["l1"],
            vec![(Metric::Fuel, 12)]
        );
        assert_eq!(db.months(ana.id).unwrap(), vec![month]);
    }
}
