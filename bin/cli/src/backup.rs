//! Backups of the ledger in a bucket (see `almanac_backup`), and putting them back.

use crate::{files, here::Here};
use almanac::LedgerId;
use almanac_backup::{Backups, Config, Kept, Which};
use almanac_write::project;
use anyhow::{Context, bail, ensure};
use std::{io::Write, path::PathBuf};

/// A bucket of Amazon S3, Backblaze B2, or anything that speaks S3's protocol
#[derive(clap::Args)]
pub struct Bucket {
    #[arg(long, env = "ALMANAC_BACKUP_BUCKET")]
    bucket: String,
    /// the service's address, like `https://s3.us-west-004.backblazeb2.com` (default: Amazon's)
    #[arg(long, env = "ALMANAC_BACKUP_ENDPOINT", default_value = "")]
    url: String,
    #[arg(long, env = "ALMANAC_BACKUP_REGION", default_value = "us-east-1")]
    region: String,
    /// the API key's id
    #[arg(long, env = "ALMANAC_BACKUP_KEY_ID")]
    key_id: String,
    /// the API key's secret: others on this machine may see it if it's not given in the variable
    #[arg(long, env = "ALMANAC_BACKUP_SECRET", hide_env_values = true)]
    secret: String,
    /// where in the bucket
    #[arg(long, env = "ALMANAC_BACKUP_PREFIX", default_value = "almanac")]
    prefix: String,
    /// how many days' backups are kept
    #[arg(long, env = "ALMANAC_BACKUP_KEEP", default_value_t = 30)]
    keep: usize,
}

impl From<Bucket> for Config {
    fn from(b: Bucket) -> Config {
        Config {
            bucket: b.bucket,
            endpoint: b.url,
            region: b.region,
            key_id: b.key_id,
            secret: b.secret,
            prefix: b.prefix,
            keep: b.keep,
            ..Config::default()
        }
    }
}

pub fn backup(here: &Here, bucket: Bucket) -> anyhow::Result<()> {
    let peer = here.open()?;
    let ledger = peer.ledger()?;
    let backups = Backups::new(&bucket.into(), &peer.library.author().public())?;
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(backups.back_up(ledger, &mut Kept::new()))?;
    Ok(())
}

pub fn restore(
    dir: PathBuf,
    bucket: Bucket,
    which: Which,
    ledger: Option<LedgerId>,
) -> anyhow::Result<()> {
    let here = match dir.join(project::LEDGER_FILE).exists() {
        true => Here {
            root: std::path::absolute(&dir)?,
        },
        false => Here::make(&dir, None)?,
    };
    let _lock = here.lock()?;
    let peer = here.open()?;
    ensure!(peer.library.list().is_empty(), "the ledger is here already");
    let backups = Backups::new(&bucket.into(), &peer.library.author().public())?;
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        let found = backups.find(&which).await?;
        let id = match (ledger, found.list().as_slice()) {
            (Some(id), all) if all.contains(&id) => id,
            (None, [only]) => *only,
            (_, all) => {
                let all: Vec<String> = all.iter().map(LedgerId::to_hex).collect();
                bail!("say which with --ledger, of: {}", all.join(", "));
            }
        };
        found.ledgers(&peer.library, |of| *of == id).await
    })?;
    let ledger = peer.ledger().context("it wasn't restored")?;
    files::catch_up(&here, &ledger)?;
    writeln!(
        std::io::stderr(),
        "{} is in {}",
        ledger.name(),
        here.root.display()
    )?;
    Ok(())
}
