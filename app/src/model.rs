//! What the UI shows, as Rust last gave it, fetched again whenever it changes.

use std::sync::Arc;

use app_core::{
    AppError, AppView, EntryView, Input, PeersView, ProgramView, RibolitaApp, VersionView,
};
use freya::prelude::*;
use futures_channel::mpsc;
use futures_util::StreamExt;

/// Entries the raw log shows, the newest ones.
const ENTRY_LIMIT: u32 = 300;

/// The views, all fetched at once.
#[derive(Clone, PartialEq)]
pub struct Snapshot {
    pub view: AppView,
    pub programs: Vec<ProgramView>,
    pub peers: PeersView,
    pub entries: Vec<EntryView>,
    /// bumped on every refresh, so what's fetched on demand (histories) is fetched again
    pub generation: u64,
}

/// The app, and what it showed last. Provided to the whole UI as context.
#[derive(Clone)]
pub struct Model {
    pub app: Arc<RibolitaApp>,
    snapshot: State<Option<Snapshot>>,
}

impl PartialEq for Model {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.app, &other.app)
    }
}

/// Fetched again after each of these, which the app reports from its own threads.
pub type Changes = mpsc::UnboundedReceiver<()>;

/// Opens the app's data under `data_dir` (or the platform's place for it); the device goes by
/// `device_name` until it's renamed. The receiver hears when the views changed on their own.
pub fn open(
    data_dir: Option<String>,
    device_name: String,
    bluetooth: bool,
) -> Result<(Arc<RibolitaApp>, Changes), String> {
    let (tx, rx) = mpsc::unbounded();
    let listener = move || {
        let _ = tx.unbounded_send(());
    };
    let app = RibolitaApp::open(data_dir, device_name, bluetooth, Arc::new(listener))
        .map_err(|e| e.to_string())?;
    Ok((app, rx))
}

impl Model {
    pub fn new(app: Arc<RibolitaApp>, snapshot: State<Option<Snapshot>>) -> Self {
        let model = Model { app, snapshot };
        model.refresh();
        model
    }

    /// Refreshes whenever the app says something changed, for as long as it's awaited.
    pub async fn follow(&self, mut changes: Changes) {
        while changes.next().await.is_some() {
            // a burst of changes is one refresh
            while changes.try_recv().is_ok() {}
            self.refresh();
        }
    }

    pub fn refresh(&self) {
        let app = &self.app;
        let generation = self
            .snapshot
            .peek()
            .as_ref()
            .map_or(0, |s| s.generation + 1);
        let snapshot = Snapshot {
            view: app.view(),
            programs: app.programs(),
            peers: app.peers(),
            entries: app.entries(ENTRY_LIMIT).unwrap_or_default(),
            generation,
        };
        let mut state = self.snapshot;
        state.set(Some(snapshot));
    }

    /// The views, subscribing to them.
    pub fn read(&self) -> ReadRef<'_, Option<Snapshot>> {
        self.snapshot.read()
    }

    pub fn input(&self, id: &str, input: Input) {
        self.app.input(id.to_string(), input);
        // only the program's view changes right away; the rest follows when the state does
        let view = self.app.view();
        let mut state = self.snapshot;
        if let Some(snapshot) = state.write().as_mut() {
            snapshot.view = view;
        }
    }

    /// None when it went, what went wrong otherwise.
    fn attempt(&self, f: impl FnOnce(&RibolitaApp) -> Result<(), AppError>) -> Option<String> {
        let result = f(&self.app);
        self.refresh();
        result.err().map(|e| e.to_string())
    }

    pub fn history(&self, id: &str) -> Vec<VersionView> {
        self.app.history(id.to_string()).unwrap_or_default()
    }

    pub fn edit_entry(&self, id: &str, kind: &str, values: &str) -> Option<String> {
        self.attempt(|a| a.edit_entry(id.into(), kind.into(), values.into()))
    }

    pub fn delete_entry(&self, id: &str) -> Option<String> {
        self.attempt(|a| a.delete_entry(id.into()))
    }

    pub fn revert_entry(&self, id: &str, version: &str) -> Option<String> {
        self.attempt(|a| a.revert_entry(id.into(), version.into()))
    }

    pub fn select_program(&self, id: &str) -> Option<String> {
        self.attempt(|a| a.select_program(id.into()))
    }

    pub fn import_program(&self, name: String, wasm: Vec<u8>) -> Option<String> {
        self.attempt(|a| a.import_program(name, wasm).map(|_| ()))
    }

    pub fn found_builtin(&self) -> Option<String> {
        self.attempt(|a| a.found_builtin(String::new()).map(|_| ()))
    }

    /// Fails if the new module rejects entries too, saying how many.
    pub fn update_program(&self, id: &str, wasm: Vec<u8>) -> Option<String> {
        self.attempt(|a| rejected(a.update_program(id.into(), wasm)?, "Updated"))
    }

    /// Fails if entries aren't in effect under the new rule, saying how many.
    pub fn set_rule(&self, id: &str, rule: &str) -> Option<String> {
        self.attempt(|a| rejected(a.set_rule(id.into(), rule.into())?, "Changed"))
    }

    pub fn add_member(&self, id: &str, peer: &str, name: &str) -> Option<String> {
        self.attempt(|a| a.add_member(id.into(), peer.into(), name.into()))
    }

    pub fn remove_member(&self, id: &str, peer: &str) -> Option<String> {
        self.attempt(|a| a.remove_member(id.into(), peer.into()))
    }

    pub fn hand_over(&self, id: &str, peer: &str) -> Option<String> {
        self.attempt(|a| a.hand_over(id.into(), peer.into()))
    }

    pub fn rename_program(&self, id: &str, name: &str) -> Option<String> {
        self.attempt(|a| a.rename_program(id.into(), name.into()))
    }

    pub fn remove_program(&self, id: &str) -> Option<String> {
        self.attempt(|a| a.remove_program(id.into()))
    }

    pub fn fetch_program(&self, peer: &str, id: &str) -> Option<String> {
        self.attempt(|a| a.fetch_program(peer.into(), id.into()))
    }

    pub fn add_peer(&self, address: &str) -> Option<String> {
        self.attempt(|a| a.add_peer(address.into()))
    }

    /// Renames this device.
    pub fn rename(&self, name: &str) -> Option<String> {
        self.attempt(|a| a.rename(name.into()))
    }

    /// Names a peer in the ledgers this device leads.
    pub fn name_peer(&self, id: &str, name: &str) -> Option<String> {
        self.attempt(|a| a.name_peer(id.into(), name.into()))
    }

    pub fn forget_peer(&self, id: &str) -> Option<String> {
        self.attempt(|a| a.forget_peer(id.into()))
    }

    pub fn block_peer(&self, id: &str, blocked: bool) -> Option<String> {
        self.attempt(|a| a.block_peer(id.into(), blocked))
    }

    pub fn sync_now(&self) -> Option<String> {
        self.attempt(|a| a.sync_now())
    }
}

/// A change went through, but `rejected` entries aren't in effect under it.
fn rejected(rejected: u32, done: &str) -> Result<(), AppError> {
    match rejected {
        0 => Ok(()),
        n => Err(AppError::Failed(format!(
            "{done}, but {n} of the entries aren't in effect under it."
        ))),
    }
}

pub fn use_model() -> Model {
    use_consume::<Model>()
}
