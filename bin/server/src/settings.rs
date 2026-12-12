//! What the server's admins set up, kept in `<data dir>/server.json`: who may administer it,
//! the users views can be open to, the API keys, and the views. The dashboard changes it; it's
//! plain JSON, so it can be edited by hand while the server is stopped.

use crate::ai::llm::{self, Account, Ai, Provider, Use};
use argon2::{
    Argon2, PasswordHash, PasswordHasher, PasswordVerifier,
    password_hash::{SaltString, rand_core::OsRng as PasswordRng},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
};

/// What models do on the server: it writes modules, and takes no dictation.
pub const USES: [Use; 3] = [Use::States, Use::Uis, Use::Views];

/// The built-in views, which can be turned off but not deleted: their ids, and what they are.
pub const BUILTIN_VIEWS: &[(&str, &str)] = &[
    (
        "query",
        "Browse the ledgers' states and entries, and query them",
    ),
    (
        "ask",
        "Ask a model about a ledger: it answers in a chat, and draws on a canvas beside it",
    ),
];

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Settings {
    /// keys that may use the dashboard, from any renderer
    #[serde(default)]
    pub admins: Vec<Admin>,
    #[serde(default)]
    pub users: Vec<User>,
    #[serde(default)]
    pub api_keys: Vec<ApiKey>,
    #[serde(default)]
    pub views: Vec<View>,
    /// signs the cookies of users who signed in to views
    #[serde(default)]
    pub secret: String,
    /// the accounts with providers of models, and the model each use takes
    #[serde(default, deserialize_with = "ai_or_older")]
    pub ai: Ai,
}

/// What `ai` was before there could be many accounts of one provider: providers told apart by
/// their URLs, each with the model last picked for it, and the one in use.
#[derive(Deserialize)]
struct Older {
    providers: Vec<Provider>,
    #[serde(default)]
    current: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Saved {
    Older(Older),
    Now(Ai),
}

fn ai_or_older<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Ai, D::Error> {
    Ok(match Saved::deserialize(d)? {
        Saved::Now(ai) => ai,
        Saved::Older(older) => {
            let mut ai = Ai::default();
            for provider in older.providers {
                let models = (!provider.models.is_empty()).then_some(provider.models);
                let account = Account {
                    id: String::new(),
                    name: String::new(),
                    preset: provider.provider,
                    base_url: provider.base_url.clone(),
                    wire: provider.wire,
                    api_key: provider.api_key,
                    model: String::new(),
                };
                let id = ai.save(account, models, "", &USES);
                if !provider.model.is_empty() {
                    ai.used(&id, &provider.model);
                }
                // what was in use takes every use
                if older.current.as_ref() == Some(&provider.base_url) && !provider.model.is_empty()
                {
                    for what in USES {
                        ai.pick(&[], what, &id, &provider.model).ok();
                    }
                }
            }
            ai
        }
    })
}

/// The id of the account at `base_url`, for what named providers by their URLs.
fn account_at<'a>(ai: &'a Ai, base_url: &str) -> Option<&'a str> {
    let base_url = llm::normalized(base_url);
    ai.accounts
        .iter()
        .find(|a| a.base_url == base_url)
        .map(|a| a.id.as_str())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Admin {
    /// the hyperb key (an iroh endpoint key), hex
    pub key: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct User {
    pub name: String,
    /// an argon2 hash
    pub password: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ApiKey {
    pub name: String,
    pub key: String,
    /// the ledgers it reaches (ids), all when missing
    #[serde(default)]
    pub ledgers: Option<Vec<String>>,
    /// it may add entries and change ledgers, not just read them
    #[serde(default)]
    pub write: bool,
    /// seconds since the unix epoch
    #[serde(default)]
    pub created: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct View {
    /// where it's served: `/v/<id>`
    pub id: String,
    /// what it is: a built-in view's id, or a wasm module's
    pub kind: ViewKind,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub title: String,
    /// the ledger it reads, by id; built-in views may read every one
    #[serde(default)]
    pub ledger: Option<String>,
    /// its own settings, which it reads
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    /// the users who may open it; anyone when missing (and there's no `link`)
    #[serde(default)]
    pub users: Option<Vec<String>>,
    /// opens it to anyone with its link, `/v/<id>#<link>`, instead of to `users`; a new one
    /// stops the old one from working
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// how long a sign-in (or a visit with the link) lasts, in days
    #[serde(default = "default_session_days")]
    pub session_days: u32,
}

fn default_session_days() -> u32 {
    7
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ViewKind {
    Builtin(String),
    /// the hash of its module, kept in `<data dir>/views/<hash>.wasm`
    Wasm(String),
    /// one of the views its ledger's config names, by its name, which its leader keeps
    Ledger(String),
}

impl View {
    pub fn builtin(&self) -> Option<&str> {
        match &self.kind {
            ViewKind::Builtin(id) => Some(id),
            ViewKind::Wasm(_) | ViewKind::Ledger(_) => None,
        }
    }

    pub fn title(&self) -> &str {
        match (self.title.trim().is_empty(), self.builtin()) {
            (false, _) => &self.title,
            (true, Some("query")) => "Ledgers",
            (true, Some("ask")) => "Ask about the ledger",
            (true, _) => &self.id,
        }
    }
}

/// Whether `id` can be a view's: lowercase letters, digits and dashes, not too long.
pub fn valid_view_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !id.starts_with('-')
}

pub use rigatonn_serve::random_hex;

pub fn hash_password(password: &str) -> Result<String, String> {
    let salt = SaltString::generate(&mut PasswordRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|e| e.to_string())
}

pub fn verify_password(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|hash| {
        Argon2::default()
            .verify_password(password.as_bytes(), &hash)
            .is_ok()
    })
}

/// The settings, as the server holds them: every change is saved right away.
pub struct Store {
    path: PathBuf,
    settings: Mutex<Settings>,
    /// goes up with every change, for sessions to notice
    generation: AtomicU64,
}

impl Store {
    /// Reads the settings, making up what's missing: the secret, the built-in views, and an
    /// API key (the one in `api.key`, which earlier versions kept, if there is one).
    pub fn open(data_dir: &Path) -> anyhow::Result<Self> {
        let path = data_dir.join("server.json");
        let mut settings: Settings = match std::fs::read(&path) {
            Ok(json) => serde_json::from_slice(&json)
                .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(err) => return Err(anyhow::anyhow!("{}: {err}", path.display())),
        };
        if settings.secret.is_empty() {
            settings.secret = random_hex(32);
        }
        // the server takes no dictation, which adding an account once picked a model for
        settings.ai.picks.remove(&Use::Dictation);
        // `ask` views named their model by its provider's URL, now by its account's id
        for view in &mut settings.views {
            if let Some((url, model)) = view.params.get("model").and_then(|m| m.split_once(' '))
                && url.contains("://")
            {
                let named = account_at(&settings.ai, url).map(|id| format!("{id} {model}"));
                match named {
                    Some(named) => view.params.insert("model".into(), named),
                    None => view.params.remove("model"),
                };
            }
        }
        for (at, (id, _)) in BUILTIN_VIEWS.iter().enumerate() {
            if !settings.views.iter().any(|v| v.builtin() == Some(id)) {
                // first, in their order
                settings.views.insert(
                    at.min(settings.views.len()),
                    View {
                        id: id.to_string(),
                        kind: ViewKind::Builtin(id.to_string()),
                        enabled: false,
                        title: String::new(),
                        ledger: None,
                        params: BTreeMap::new(),
                        // asking spends on a model: nobody may until the admin says who
                        users: (*id == "ask").then(Vec::new),
                        link: None,
                        session_days: default_session_days(),
                    },
                );
            }
        }
        if settings.api_keys.is_empty() {
            let old = std::fs::read_to_string(data_dir.join("api.key"))
                .map(|key| key.trim().to_string())
                .ok()
                .filter(|key| !key.is_empty());
            let key = old.unwrap_or_else(|| random_hex(32));
            println!("made an API key, in {}; its key is {key}", path.display());
            settings.api_keys.push(ApiKey {
                name: "default".into(),
                key,
                ledgers: None,
                write: true,
                created: rigatonn::now_secs(),
            });
        }
        let store = Store {
            path,
            settings: Mutex::new(settings),
            generation: AtomicU64::new(0),
        };
        store.save(&store.settings.lock().unwrap())?;
        Ok(store)
    }

    /// A copy of the settings as they are now.
    pub fn get(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    pub fn read(&self) -> MutexGuard<'_, Settings> {
        self.settings.lock().unwrap()
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// Changes the settings and saves them, unless `change` fails: then nothing changes.
    pub fn change<T>(
        &self,
        change: impl FnOnce(&mut Settings) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut settings = self.settings.lock().unwrap();
        let mut changed = settings.clone();
        let result = change(&mut changed)?;
        self.save(&changed).map_err(|e| e.to_string())?;
        *settings = changed;
        self.generation.fetch_add(1, Ordering::Relaxed);
        Ok(result)
    }

    /// Written aside and renamed, so a crash never leaves half a file; only its owner may read
    /// it, as it has the API keys.
    fn save(&self, settings: &Settings) -> anyhow::Result<()> {
        let json = serde_json::to_vec_pretty(settings)?;
        let partial = self.path.with_extension("json.partial");
        std::fs::write(&partial, json)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&partial, &self.path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_up_what_is_missing_and_keeps_changes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("api.key"), "abc\n").unwrap();
        let store = Store::open(dir.path()).unwrap();
        let settings = store.get();
        assert_eq!(settings.api_keys[0].key, "abc");
        assert_eq!(settings.views[0].builtin(), Some("query"));
        assert!(!settings.views[0].enabled && settings.secret.len() == 64);

        store
            .change(|s| {
                s.users.push(User {
                    name: "ana".into(),
                    password: hash_password("pw")?,
                });
                Ok(())
            })
            .unwrap();
        assert!(store.change(|_| Err::<(), _>("no".into())).is_err());
        let reopened = Store::open(dir.path()).unwrap().get();
        assert_eq!(reopened.secret, settings.secret);
        assert!(verify_password(&reopened.users[0].password, "pw"));
        assert!(!verify_password(&reopened.users[0].password, "nope"));
        assert_eq!(reopened.views.len(), BUILTIN_VIEWS.len());
        // asking spends on a model: nobody may until the admin says who
        assert_eq!(reopened.views[1].builtin(), Some("ask"));
        assert_eq!(reopened.views[1].users, Some(Vec::new()));
    }

    #[test]
    fn older_providers_become_accounts() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("server.json"),
            r#"{
                "ai": {
                    "providers": [
                        {"provider": "ppq", "base_url": "https://api.ppq.ai/v1", "wire": "openai",
                         "api_key": "k1", "model": "a", "models": ["a", "b"]},
                        {"provider": "openrouter", "base_url": "https://openrouter.ai/api/v1",
                         "wire": "openai", "api_key": "k2", "model": "c"}
                    ],
                    "current": "https://openrouter.ai/api/v1"
                },
                "views": [{"id": "ask", "kind": {"builtin": "ask"},
                           "params": {"model": "https://api.ppq.ai/v1 b"}}]
            }"#,
        )
        .unwrap();
        let settings = Store::open(dir.path()).unwrap().get();
        let ai = &settings.ai;
        assert_eq!(ai.accounts.len(), 2);
        let (ppq, router) = (&ai.accounts[0].id, &ai.accounts[1].id);
        assert_eq!(ai.models[ppq], ["a", "b"]);
        assert_eq!(ai.recent[ppq], ["a"]);
        assert!(ai.provider(&[], Use::Dictation).is_none());
        for what in USES {
            let provider = ai.provider(&[], what).unwrap();
            assert_eq!(
                (provider.api_key.as_str(), provider.model.as_str()),
                ("k2", "c")
            );
        }
        let ask = settings.views.iter().find(|v| v.id == "ask").unwrap();
        assert_eq!(ask.params["model"], format!("{ppq} b"));
        assert_ne!(ppq, router);
        // and it's saved in the new shape, which reads back the same
        assert_eq!(Store::open(dir.path()).unwrap().get().ai, *ai);
    }
}
