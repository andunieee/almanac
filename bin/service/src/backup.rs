//! Backups of the service in a bucket (see `almanac_backup`): every ledger, and with them who they
//! belong to, their users' keys, views and usage, and the programs being written. Sessions aren't
//! there: after a restore, users sign in again.

use crate::{config::Config, db::Db, state::AppState};
use almanac::MdbxStore;
use almanac_backup::{
    Backups, Which,
    text::{self, Line},
};
use almanac_node::{Library, net};
use std::sync::Arc;

/// What backups have of the data dir, besides the ledgers and the database.
const FILES: &[&str] = &["views", "drafts"];

pub fn spawn(state: &Arc<AppState>) -> anyhow::Result<()> {
    let Some(config) = &state.config.backup else {
        println!("no backups set up (ALMANAC_SERVICE_BACKUP_BUCKET)");
        return Ok(());
    };
    let library = state.peer.library.clone();
    let backups = Backups::new(config, &library.author().public())?;
    let state = state.clone();
    backups.spawn(library, move || {
        let rows = state.db.rows()?.into_iter();
        let mut lines: Vec<Line> = rows.map(|(table, row)| Line::Row { table, row }).collect();
        lines.extend(text::files(&state.config.data_dir, FILES)?);
        Ok(lines)
    });
    Ok(())
}

/// Puts what was backed up in the data dir, which must have no users yet.
pub async fn restore(config: &Config, args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let backup = (config.backup.as_ref())
        .ok_or_else(|| anyhow::anyhow!("no ALMANAC_SERVICE_BACKUP_BUCKET"))?;
    let data_dir = &config.data_dir;
    std::fs::create_dir_all(data_dir)?;
    let author = net::author_of(&net::load_or_create_secret(data_dir)?);
    let backups = Backups::new(backup, &author.public())?;
    let found = backups.find(&Which::parse(args)?).await?;

    let db = Db::open(&data_dir.join("service.db"))?;
    // a restore that didn't get to every ledger goes on with the others
    if db.is_empty()? {
        let node = found.node().await?;
        text::restore_files(data_dir, &node)?;
        db.restore_rows(node.into_iter().filter_map(|line| match line {
            Line::Row { table, row } => Some((table, row)),
            _ => None,
        }))?;
    } else {
        println!("there are users already, which are left as they are");
    }
    let (library, problems) = Library::<MdbxStore>::open(&data_dir.join("ledgers"), author)?;
    for problem in problems {
        eprintln!("{problem}");
    }
    let owned = |id: &almanac::LedgerId| matches!(db.ledger_owner(&id.to_hex()), Ok(Some(_)));
    found.ledgers(&library, owned).await
}
