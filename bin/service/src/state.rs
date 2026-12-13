//! What every request and task works with.

use crate::{config::Config, db::Db, jobs::Jobs};
use rigatonn_serve::{ledgers::Peer, llm::Client, reports::Reports as Views};
use std::{path::PathBuf, sync::Arc};

pub struct AppState {
    pub config: Config,
    pub db: Db,
    /// every user's ledgers, and the node that syncs them
    pub peer: Peer,
    pub views: Arc<Views>,
    pub llm: Arc<Client>,
    /// what asks Google who signed in
    pub http: reqwest::Client,
    /// models writing state modules and views
    pub jobs: Jobs,
    /// state modules compiled, by the hash of their source
    pub modules_dir: PathBuf,
    /// the peers to keep connected to, one ticket or node id per line
    pub peers_path: PathBuf,
}
