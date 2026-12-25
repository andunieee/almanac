//! What every request and task works with.

use crate::{buckets::Buckets, config::Config, db::Db, programs::Programs};
use almanac_serve::{ledgers::Peer, llm::Client, reports::Reports as Views, write::fetch::Fetch};
use std::{path::PathBuf, sync::Arc};

pub struct AppState {
    pub config: Config,
    pub db: Db,
    /// every user's ledgers, and the node that syncs them
    pub peer: Peer,
    pub views: Arc<Views>,
    pub llm: Arc<Client>,
    /// what the model reads on the web, only where the config lets it
    pub fetch: Fetch,
    /// what asks Google who signed in
    pub http: reqwest::Client,
    /// the ledgers' programs as they're being written, and the conversations about them
    pub programs: Programs,
    /// how backing up in the users' own buckets is going
    pub buckets: Buckets,
    /// state modules compiled, by the hash of their source
    pub modules_dir: PathBuf,
}
