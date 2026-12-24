//! Backs up every ledger here in a bucket (see [`almanac_backup`]) every so often, once it's told
//! of one, and puts them back from it. Where the bucket is, with its key, is in `backup.json`.

use almanac::{RedbStore, now_secs};
use almanac_backup::{Backups, Config, Kept, Which};
use almanac_node::{Library, library::lock};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

use crate::admin::{Listener, Publishing, ago, read_json, write_json};

const FILE: &str = "backup.json";

/// Where backups go, but for the key's secret, and how they're going.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BackupView {
    /// there's a bucket set
    pub on: bool,
    pub bucket: String,
    pub url: String,
    pub region: String,
    pub key_id: String,
    /// what came of backing up last, or of backing up now
    pub status: Publishing,
    /// when it last went well, as `3h ago`
    pub last: Option<String>,
}

/// A bucket, as it's typed.
pub struct BucketForm {
    pub bucket: String,
    pub url: String,
    pub region: String,
    pub key_id: String,
    /// empty to keep the one there was
    pub secret: String,
}

pub struct Keeper {
    data_dir: PathBuf,
    library: Arc<Library<RedbStore>>,
    listener: Listener,
    config: Mutex<Option<Config>>,
    status: Mutex<Publishing>,
    last: Mutex<Option<u64>>,
    wake: Notify,
}

impl Keeper {
    pub fn new(data_dir: &Path, library: Arc<Library<RedbStore>>, listener: Listener) -> Keeper {
        Keeper {
            config: Mutex::new(read_json(data_dir, FILE)),
            data_dir: data_dir.into(),
            library,
            listener,
            status: Mutex::default(),
            last: Mutex::default(),
            wake: Notify::new(),
        }
    }

    pub fn view(&self) -> BackupView {
        let config = lock(&self.config).clone();
        let on = config.is_some();
        let config = config.unwrap_or_default();
        BackupView {
            on,
            bucket: config.bucket,
            url: config.endpoint,
            region: config.region,
            key_id: config.key_id,
            status: lock(&self.status).clone(),
            last: lock(&self.last).map(ago),
        }
    }

    /// Backs up in the bucket `form` says from now on.
    pub fn set(&self, form: BucketForm) -> Result<(), String> {
        let trimmed = |text: String| text.trim().to_string();
        let old = lock(&self.config).clone().unwrap_or_default();
        let config = Config {
            bucket: trimmed(form.bucket),
            endpoint: trimmed(form.url),
            region: match form.region.trim() {
                "" => Config::default().region,
                region => region.into(),
            },
            key_id: trimmed(form.key_id),
            secret: match form.secret.trim() {
                "" => old.secret.clone(),
                secret => secret.into(),
            },
            ..old
        };
        if [&config.bucket, &config.key_id, &config.secret].contains(&&String::new()) {
            return Err("It takes a bucket, and an API key's id and secret.".into());
        }
        self.backups(&config)?;
        write_json(&self.data_dir, FILE, &Some(&config))?;
        *lock(&self.config) = Some(config);
        self.now();
        Ok(())
    }

    /// Stops backing up, and forgets the bucket, which keeps what it has.
    pub fn stop(&self) -> Result<(), String> {
        write_json(&self.data_dir, FILE, &None::<Config>)?;
        *lock(&self.config) = None;
        *lock(&self.status) = Publishing::Idle;
        self.now();
        Ok(())
    }

    pub fn now(&self) {
        self.wake.notify_one();
    }

    fn backups(&self, config: &Config) -> Result<Backups, String> {
        Backups::new(config, &self.library.author().public()).map_err(|e| format!("{e:#}"))
    }

    fn say(&self, status: Publishing) {
        *lock(&self.status) = status;
        (self.listener)();
    }

    /// Backs up what changed every so often, and whenever it's told to, for as long as it's
    /// awaited.
    pub async fn run(self: Arc<Self>) {
        let mut kept = Kept::new();
        let mut last = None;
        loop {
            let config = lock(&self.config).clone();
            let Some(config) = config else {
                self.wake.notified().await;
                continue;
            };
            if last.as_ref() != Some(&config) {
                kept.clear();
                last = Some(config.clone());
            }
            self.say(Publishing::Busy);
            let done = self.back_up(&config, &mut kept).await;
            if lock(&self.config).as_ref() == Some(&config) {
                if done.is_ok() {
                    *lock(&self.last) = Some(now_secs());
                }
                self.say(Publishing::Done(done));
            } else {
                self.say(Publishing::Idle);
            }
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(config.every.max(1))) => {}
                () = self.wake.notified() => {}
            }
        }
    }

    async fn back_up(&self, config: &Config, kept: &mut Kept) -> Result<String, String> {
        let backups = self.backups(config)?;
        let (mut changed, mut failed) = (0, Vec::new());
        for ledger in self.library.list() {
            let name = ledger.name();
            match backups.back_up(ledger, kept).await {
                Ok(new) => changed += usize::from(new),
                Err(err) => failed.push(format!("{name}: {err:#}")),
            }
        }
        match (failed.is_empty(), changed) {
            (false, _) => Err(failed.join("\n")),
            (true, 0) => Ok("Nothing changed since the last backup.".into()),
            (true, 1) => Ok("Backed up 1 ledger.".into()),
            (true, n) => Ok(format!("Backed up {n} ledgers.")),
        }
    }

    /// Puts back the ledgers in the bucket that aren't here: this device's, as they are in their
    /// newest backups, or those `which` says (a device's key, a day, or both).
    pub async fn restore(&self, which: &str) -> Result<String, String> {
        let fail = |e: anyhow::Error| format!("{e:#}");
        let config = lock(&self.config).clone();
        let backups = self.backups(&config.ok_or("Say where the bucket is first.")?)?;
        let which = Which::parse(which.split_whitespace().map(String::from)).map_err(fail)?;
        let before = self.library.list().len();
        let found = backups.find(&which).await.map_err(fail)?;
        let restored = found.ledgers(&self.library, |_| true).await;
        let ledgers = self.library.list();
        restored.map_err(fail)?;
        let me = self.library.author().public();
        let foreign: Vec<String> = (ledgers.iter())
            .filter(|l| !l.config().is_member(&me))
            .map(|l| l.name())
            .collect();
        let mut said = match ledgers.len() - before {
            0 => "Every ledger there is here already.".to_string(),
            1 => "Restored 1 ledger.".to_string(),
            n => format!("Restored {n} ledgers."),
        };
        if !foreign.is_empty() {
            said += &format!(
                " This device isn't a member of {}: it can be read here, but not synced or \
                 changed until one of its leaders invites it.",
                foreign.join(", ")
            );
        }
        Ok(said)
    }
}
