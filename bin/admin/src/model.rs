//! What the UI shows, as the admin last gave it, fetched again whenever it changes, and the
//! ledger the UI shows.

use std::sync::Arc;

use freya::prelude::*;
use futures_channel::mpsc;
use futures_util::StreamExt;

use crate::{
    admin::{Admin, AiView, LedgerItem, LedgerView, PeersView},
    backup::BackupView,
};

/// The views, all fetched at once.
#[derive(Clone, PartialEq)]
pub struct Snapshot {
    pub ledgers: Vec<LedgerItem>,
    /// the one shown, if there's any
    pub ledger: Option<LedgerView>,
    pub ai: AiView,
    pub peers: PeersView,
    pub backup: BackupView,
}

/// The admin, what it showed last, and the ledger shown. Provided to the whole UI as context.
#[derive(Clone)]
pub struct Model {
    pub admin: Arc<Admin>,
    snapshot: State<Option<Snapshot>>,
    selected: State<Option<String>>,
}

impl PartialEq for Model {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.admin, &other.admin)
    }
}

/// Fetched again after each of these, which the admin reports from its own threads.
pub type Changes = mpsc::UnboundedReceiver<()>;

/// Opens the admin's data in `data_dir`, its node going by `name`. The receiver hears when the
/// views changed on their own.
pub fn open(data_dir: std::path::PathBuf, name: String) -> Result<(Arc<Admin>, Changes), String> {
    let (tx, rx) = mpsc::unbounded();
    let listener = Arc::new(move || {
        let _ = tx.unbounded_send(());
    });
    Ok((Admin::open(data_dir, name, listener)?, rx))
}

impl Model {
    pub fn new(
        admin: Arc<Admin>,
        snapshot: State<Option<Snapshot>>,
        selected: State<Option<String>>,
    ) -> Self {
        let model = Model {
            admin,
            snapshot,
            selected,
        };
        model.refresh();
        model
    }

    /// Refreshes whenever the admin says something changed, for as long as it's awaited.
    pub async fn follow(&self, mut changes: Changes) {
        while changes.next().await.is_some() {
            // a burst of changes is one refresh
            while changes.try_recv().is_ok() {}
            self.refresh();
        }
    }

    pub fn refresh(&self) {
        let admin = &self.admin;
        let ledgers = admin.ledgers();
        let mut selected = self.selected;
        // the one shown, or else the first, if it's gone
        let shown = selected
            .peek()
            .clone()
            .filter(|id| ledgers.iter().any(|l| &l.id == id))
            .or_else(|| ledgers.first().map(|l| l.id.clone()));
        if *selected.peek() != shown {
            selected.set(shown.clone());
        }
        let snapshot = Snapshot {
            ledger: shown.and_then(|id| admin.ledger_view(&id)),
            ledgers,
            ai: admin.ai(),
            peers: admin.peers(),
            backup: admin.backups.view(),
        };
        let mut state = self.snapshot;
        state.set(Some(snapshot));
    }

    /// The views, subscribing to them.
    pub fn read(&self) -> ReadRef<'_, Option<Snapshot>> {
        self.snapshot.read()
    }

    /// The ledger shown, if there's any.
    pub fn ledger(&self) -> Option<LedgerView> {
        self.read().as_ref().and_then(|s| s.ledger.clone())
    }

    /// Shows the ledger `id`.
    pub fn select(&self, id: &str) {
        let mut selected = self.selected;
        selected.set(Some(id.to_string()));
        self.refresh();
    }

    /// None when it went, what went wrong otherwise.
    pub fn attempt<T>(&self, f: impl FnOnce(&Arc<Admin>) -> Result<T, String>) -> Option<String> {
        let result = f(&self.admin);
        self.refresh();
        result.err()
    }
}

pub fn use_model() -> Model {
    use_consume::<Model>()
}
