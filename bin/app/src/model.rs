//! What the UI shows, as Rust last gave it, fetched again whenever it changes.

use std::{cell::Cell, collections::HashSet, rc::Rc, sync::Arc};

use freya::prelude::*;
use futures_channel::{mpsc, oneshot};
use futures_util::StreamExt;
use almanac_app_core::{
    AppError, AppView, AskView, DictateMode, FoundEntry, LedgerView, PeersView, AlmanacApp, Role,
    StateRead, VersionView,
};
use almanac_i18n::{Language, t};

/// The views, all fetched at once.
#[derive(Clone, PartialEq)]
pub struct Snapshot {
    pub view: AppView,
    pub ledgers: Vec<LedgerView>,
    pub peers: PeersView,
    pub ask: AskView,
    /// the ids of the ledgers being joined, until they first synced
    pub joining: Vec<String>,
    /// bumped on every refresh, so what's fetched on demand (queries) is fetched again
    pub generation: u64,
}

/// The app, and what it showed last. Provided to the whole UI as context.
#[derive(Clone)]
pub struct Model {
    pub app: Arc<AlmanacApp>,
    snapshot: State<Option<Snapshot>>,
    refreshing: Rc<Cell<Refreshing>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Refreshing {
    Idle,
    Running,
    /// something changed while it ran: it runs again after
    Again,
}

impl PartialEq for Model {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.app, &other.app)
    }
}

/// Fetched again after each of these, which the app reports from its own threads.
pub type Changes = mpsc::UnboundedReceiver<()>;

/// Opens the app's data under `data_dir` (or the platform's place for it), on a thread of its
/// own, telling `said` what it's doing; the device goes by `device_name` until it's renamed. The
/// receiver hears when the views changed on their own.
pub async fn open(
    data_dir: Option<String>,
    device_name: String,
    bluetooth: bool,
    said: impl Fn(String) + Send + 'static,
) -> Result<(Arc<AlmanacApp>, Changes), String> {
    let (tx, rx) = mpsc::unbounded();
    let listener = move || {
        let _ = tx.unbounded_send(());
    };
    let (opened, app) = oneshot::channel();
    std::thread::spawn(move || {
        let listener = Arc::new(listener);
        let app = AlmanacApp::open_saying(data_dir, device_name, bluetooth, listener, &said);
        let _ = opened.send(app.map_err(|e| e.to_string()));
    });
    let app = app.await.map_err(|_| t!("stopped-opening"))??;
    Ok((app, rx))
}

impl Model {
    pub fn new(app: Arc<AlmanacApp>, snapshot: State<Option<Snapshot>>) -> Self {
        let model = Model {
            app,
            snapshot,
            refreshing: Rc::new(Cell::new(Refreshing::Idle)),
        };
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

    /// Fetches the views on a thread of their own: a ledger being synced may keep them waiting,
    /// and the UI mustn't.
    pub fn refresh(&self) {
        if self.refreshing.get() != Refreshing::Idle {
            self.refreshing.set(Refreshing::Again);
            return;
        }
        self.refreshing.set(Refreshing::Running);
        let model = self.clone();
        spawn_global(async move {
            loop {
                let (tx, rx) = oneshot::channel();
                let app = model.app.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(Snapshot {
                        view: app.view(),
                        ledgers: app.ledgers(),
                        peers: app.peers(),
                        ask: app.ask_view(),
                        joining: app.joining(),
                        generation: 0,
                    });
                });
                if let Ok(mut snapshot) = rx.await {
                    snapshot.generation = model
                        .snapshot
                        .peek()
                        .as_ref()
                        .map_or(0, |s| s.generation + 1);
                    let mut state = model.snapshot;
                    state.set(Some(snapshot));
                }
                if model.refreshing.get() == Refreshing::Again {
                    model.refreshing.set(Refreshing::Running);
                } else {
                    model.refreshing.set(Refreshing::Idle);
                    break;
                }
            }
        });
    }

    /// The views, subscribing to them.
    pub fn read(&self) -> ReadRef<'_, Option<Snapshot>> {
        self.snapshot.read()
    }

    /// None when it went, what went wrong otherwise.
    fn attempt(&self, f: impl FnOnce(&AlmanacApp) -> Result<(), AppError>) -> Option<String> {
        let result = f(&self.app);
        self.refresh();
        result.err().map(|e| e.to_string())
    }

    pub fn select_ledger(&self, id: &str) -> Option<String> {
        self.attempt(|a| a.select_ledger(id.into()))
    }

    /// Fails if the new build rejects entries, saying how many.
    pub fn update_state(&self, id: &str, wasm: Vec<u8>) -> Option<String> {
        self.attempt(|a| rejected(a.update_state(id.into(), wasm)?))
    }

    pub fn select_view(&self, ledger: &str, view: &str) -> Option<String> {
        self.attempt(|a| a.select_view(ledger.into(), view.into()))
    }

    /// Names `wasm` for `role`, or takes what's there out.
    pub fn set_module(&self, id: &str, role: Role, wasm: Option<Vec<u8>>) -> Option<String> {
        self.attempt(|a| a.set_module(id.into(), role, wasm))
    }

    pub fn set_role(&self, id: &str, peer: &str, role: &str) -> Option<String> {
        self.attempt(|a| a.set_role(id.into(), peer.into(), role.into()))
    }

    pub fn remove_member(&self, id: &str, peer: &str) -> Option<String> {
        self.attempt(|a| a.remove_member(id.into(), peer.into()))
    }

    pub fn choose_inference(&self, id: &str, index: u32) -> Option<String> {
        self.attempt(|a| a.choose_inference(id.into(), index))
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

    pub fn invite(&self) -> Result<almanac_app_core::InviteView, String> {
        let invite = self.app.invite().map_err(|e| e.to_string());
        self.refresh();
        invite
    }

    pub fn join(&self, code: &str) -> Option<String> {
        self.attempt(|a| a.join(code.into()))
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

    /// Has the app speak `language`, or else the device's.
    pub fn pick_language(&self, language: Option<Language>) -> Option<String> {
        self.attempt(|a| a.pick_language(language))
    }

    pub fn sync_now(&self) -> Option<String> {
        self.attempt(|a| a.sync_now())
    }

    /// The selected ledger's state at a dotted path, and how some of its values show.
    pub fn state_at(&self, path: &str) -> Result<StateRead, String> {
        self.app.state_at(path.into()).map_err(|e| e.to_string())
    }

    /// The paths of the selected ledger's state left unfolded, as [`crate::state`] writes them.
    pub fn unfolded(&self) -> HashSet<String> {
        self.app.unfolded().into_iter().collect()
    }

    pub fn set_unfolded(&self, paths: &HashSet<String>) {
        let mut paths: Vec<String> = paths.iter().cloned().collect();
        paths.sort();
        self.app.set_unfolded(paths).ok();
    }

    /// The selected ledger's entries of some kinds, between two days (see
    /// [`AlmanacApp::find_entries`]), found on a thread of their own.
    pub async fn find_entries(
        &self,
        kinds: &str,
        from: &str,
        to: &str,
        limit: u32,
        newest_first: bool,
        deleted: bool,
        skip: u32,
    ) -> Result<Vec<FoundEntry>, String> {
        let (tx, rx) = oneshot::channel();
        let (app, kinds, from, to) = (self.app.clone(), kinds.into(), from.into(), to.into());
        std::thread::spawn(move || {
            let found = app.find_entries(kinds, from, to, limit, newest_first, deleted, skip);
            let _ = tx.send(found.map_err(|e| e.to_string()));
        });
        rx.await.unwrap_or_else(|_| Err(t!("stopped-halfway")))
    }

    /// The kinds of the selected ledger's newest entries, the most common first, found on a
    /// thread of their own.
    pub async fn entry_kinds(&self) -> Vec<String> {
        let (tx, rx) = oneshot::channel();
        let app = self.app.clone();
        std::thread::spawn(move || tx.send(app.entry_kinds()));
        rx.await.unwrap_or_default()
    }

    /// Every version of an entry, newest first.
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

    /// Asks the model about the selected ledger; it answers in the background.
    pub fn ask(&self, said: &str) -> Option<String> {
        self.attempt(|a| a.ask(said.into()))
    }

    /// Stops the model answering.
    pub fn stop_ask(&self) {
        self.app.stop_ask();
    }

    /// Forgets the conversation with the model, to start another.
    pub fn new_ask(&self) {
        self.app.new_ask();
        self.refresh();
    }

    /// What was said in `audio`, a recording in the format `file`'s extension says.
    pub async fn transcribe(&self, audio: Vec<u8>, file: String) -> Result<String, String> {
        self.app
            .transcribe(audio, file)
            .await
            .map_err(|e| e.to_string())
    }

    /// Has the model put what was said into the view. What it says it did, or what
    /// went wrong.
    pub async fn dictate(&self, said: &str, mode: DictateMode) -> Result<String, String> {
        let result = self.app.dictate(said.into(), mode).await;
        self.refresh();
        result.map_err(|e| e.to_string())
    }
}

/// The state module was updated, but `rejected` entries aren't in effect under it.
fn rejected(rejected: u32) -> Result<(), AppError> {
    match rejected {
        0 => Ok(()),
        n => Err(AppError::Failed(t!("updated-rejected", count = n))),
    }
}

pub fn use_model() -> Model {
    use_consume::<Model>()
}
