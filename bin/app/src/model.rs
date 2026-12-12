//! What the UI shows, as Rust last gave it, fetched again whenever it changes.

use std::sync::Arc;

use freya::prelude::*;
use futures_channel::mpsc;
use futures_util::StreamExt;
use rigatonn_app_core::{
    AiView, AppError, AppView, DictateMode, EntryView, LedgerView, PeersView, RigatonnApp, Role,
    VersionView, WritingView,
};

/// Entries the raw log shows, the newest ones.
const ENTRY_LIMIT: u32 = 300;

/// The views, all fetched at once.
#[derive(Clone, PartialEq)]
pub struct Snapshot {
    pub view: AppView,
    pub ledgers: Vec<LedgerView>,
    pub peers: PeersView,
    pub entries: Vec<EntryView>,
    /// the accounts with providers of models, and the model each use takes
    pub ai: AiView,
    /// what a model writing a module is doing, or did last
    pub writing: WritingView,
    /// bumped on every refresh, so what's fetched on demand (histories) is fetched again
    pub generation: u64,
}

/// The app, and what it showed last. Provided to the whole UI as context.
#[derive(Clone)]
pub struct Model {
    pub app: Arc<RigatonnApp>,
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
) -> Result<(Arc<RigatonnApp>, Changes), String> {
    let (tx, rx) = mpsc::unbounded();
    let listener = move || {
        let _ = tx.unbounded_send(());
    };
    let app = RigatonnApp::open(data_dir, device_name, bluetooth, Arc::new(listener))
        .map_err(|e| e.to_string())?;
    Ok((app, rx))
}

impl Model {
    pub fn new(app: Arc<RigatonnApp>, snapshot: State<Option<Snapshot>>) -> Self {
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
            ledgers: app.ledgers(),
            peers: app.peers(),
            entries: app.entries(ENTRY_LIMIT).unwrap_or_default(),
            ai: app.ai(),
            writing: app.writing(),
            generation,
        };
        let mut state = self.snapshot;
        state.set(Some(snapshot));
    }

    /// The views, subscribing to them.
    pub fn read(&self) -> ReadRef<'_, Option<Snapshot>> {
        self.snapshot.read()
    }

    /// None when it went, what went wrong otherwise.
    fn attempt(&self, f: impl FnOnce(&RigatonnApp) -> Result<(), AppError>) -> Option<String> {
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

    pub fn select_ledger(&self, id: &str) -> Option<String> {
        self.attempt(|a| a.select_ledger(id.into()))
    }

    /// Founds a ledger, `name`, running the state module `wasm`, and opens it.
    pub fn found_ledger(&self, name: String, wasm: Vec<u8>) -> Option<String> {
        self.attempt(|a| a.found_ledger(name, wasm).map(|_| ()))
    }

    /// Fails if the new build rejects entries, saying how many.
    pub fn update_state(&self, id: &str, wasm: Vec<u8>) -> Option<String> {
        self.attempt(|a| rejected(a.update_state(id.into(), wasm)?, "Updated"))
    }

    pub fn select_ui(&self, ledger: &str, ui: &str) -> Option<String> {
        self.attempt(|a| a.select_ui(ledger.into(), ui.into()))
    }

    /// Names `wasm` for `role`, or takes what's there out.
    pub fn set_module(&self, id: &str, role: Role, wasm: Option<Vec<u8>>) -> Option<String> {
        self.attempt(|a| a.set_module(id.into(), role, wasm))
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

    pub fn take_over(&self, id: &str) -> Option<String> {
        self.attempt(|a| a.take_over(id.into()))
    }

    pub fn rename_ledger(&self, id: &str, name: &str) -> Option<String> {
        self.attempt(|a| a.rename_ledger(id.into(), name.into()))
    }

    pub fn remove_ledger(&self, id: &str) -> Option<String> {
        self.attempt(|a| a.remove_ledger(id.into()))
    }

    pub fn fetch_ledger(&self, peer: &str, id: &str) -> Option<String> {
        self.attempt(|a| a.fetch_ledger(peer.into(), id.into()))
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

    /// Adds an account (`id` empty) or changes one, asking it for its models. What came of
    /// asking, or what went wrong.
    pub async fn save_account(
        &self,
        id: &str,
        name: &str,
        preset: &str,
        base_url: &str,
        wire: &str,
        api_key: &str,
    ) -> Result<String, String> {
        let result = self
            .app
            .save_account(
                id.into(),
                name.into(),
                preset.into(),
                base_url.into(),
                wire.into(),
                api_key.into(),
            )
            .await;
        self.refresh();
        result.map_err(|e| e.to_string())
    }

    /// Asks an account for its models again.
    pub async fn list_models(&self, id: &str) -> Result<String, String> {
        let result = self.app.list_models(id.into()).await;
        self.refresh();
        result.map_err(|e| e.to_string())
    }

    pub fn remove_account(&self, id: &str) -> Option<String> {
        self.attempt(|a| a.remove_account(id.into()))
    }

    pub fn pick_model(&self, what: &str, account: &str, model: &str) -> Option<String> {
        self.attempt(|a| a.pick_model(what.into(), account.into(), model.into()))
    }

    /// Has a model write a module (`what`) for a ledger this device leads, or a new ledger.
    pub fn write_module(&self, ledger: &str, what: &str, name: &str, ask: &str) -> Option<String> {
        self.attempt(|a| a.write_module(ledger.into(), what.into(), name.into(), ask.into()))
    }

    pub fn share_account(&self, ledger: &str, account: &str, share: bool) -> Option<String> {
        self.attempt(|a| a.share_account(ledger.into(), account.into(), share))
    }

    /// What was said in `audio`, a recording in the format `file`'s extension says.
    pub async fn transcribe(&self, audio: Vec<u8>, file: String) -> Result<String, String> {
        self.app
            .transcribe(audio, file)
            .await
            .map_err(|e| e.to_string())
    }

    /// Has the model put what was said into the UI. What it says it did, or what
    /// went wrong.
    pub async fn dictate(&self, said: &str, mode: DictateMode) -> Result<String, String> {
        let result = self.app.dictate(said.into(), mode).await;
        self.refresh();
        result.map_err(|e| e.to_string())
    }
}

/// A change went through, but `rejected` entries aren't in effect under it (for the state module it
/// was about).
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
