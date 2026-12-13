//! Runs one of a ledger's views: its handlers send hypereffect messages that the renderer resolves
//! into widgets, and the actions the user fires go back to them, and may become entries.

use crate::view::{Input, Renderer, ViewTree};
use hypereffect::client::{PickedFile, ResolvedTree};
use hypereffect::{Action, Log, Map, ServerMessage, Value};
use rigatonn::{RunEnvironment, Store, ViewError, ViewOutput, ViewSession};
use rigatonn_node::SharedEnv;
use std::{
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

/// How long state changes are collected before the view redraws for them.
const REFRESH_DELAY: Duration = Duration::from_millis(100);
/// Restarts of a crashed view before giving up on it.
const MAX_RESTARTS: u32 = 3;

/// Engines started so far: each counts its revisions from its own place, so two never share one.
static ENGINES: AtomicU64 = AtomicU64::new(0);

type Callback = Box<dyn Fn() + Send + Sync>;

pub struct Engine<S: Store + 'static> {
    env: SharedEnv<S>,
    /// the view it runs, by name; none if the ledger has none
    view: Option<String>,
    inner: Mutex<Inner<S>>,
    /// wakes the thread that redraws for state changes
    refresh: mpsc::Sender<()>,
    /// called after entries were added here, e.g. to sync them
    on_local_change: Callback,
    /// called when the view changed on its own (not right after [`Engine::input`])
    on_redraw: Callback,
    /// goes up whenever the view sent something to draw
    revision: AtomicU64,
}

struct Inner<S: Store + 'static> {
    session: Option<ViewSession<S>>,
    renderer: Renderer,
    /// what went wrong lately, for the user
    status: String,
    restarts: u32,
}

impl<S: Store + Send + Sync + 'static> Engine<S> {
    /// Starts the ledger's view called `view`, if there's one. The callbacks are called without any
    /// lock held, from whatever thread is around.
    pub fn start(
        env: SharedEnv<S>,
        view: Option<String>,
        on_local_change: impl Fn() + Send + Sync + 'static,
        on_redraw: impl Fn() + Send + Sync + 'static,
    ) -> Arc<Self> {
        let (refresh, requests) = mpsc::channel();
        let engine = Arc::new(Engine {
            env,
            view,
            inner: Mutex::new(Inner {
                session: None,
                renderer: Renderer::new(),
                status: String::new(),
                restarts: 0,
            }),
            refresh,
            on_local_change: Box::new(on_local_change),
            on_redraw: Box::new(on_redraw),
            revision: AtomicU64::new(ENGINES.fetch_add(1, Ordering::Relaxed) << 32),
        });
        let weak = Arc::downgrade(&engine);
        thread::Builder::new()
            .name("view-refresh".into())
            .spawn(move || refresh_loop(weak, requests))
            .expect("spawning the refresh thread");
        engine.lock().open_session();
        engine
    }

    fn lock(&self) -> Guard<'_, S> {
        Guard {
            inner: self.inner.lock().unwrap_or_else(|p| p.into_inner()),
            engine: self,
        }
    }

    /// The view as it should be drawn now, and what went wrong lately.
    pub fn view(&self) -> (ViewTree, String) {
        let mut inner = self.lock();
        let view = inner.inner.renderer.view();
        (view, inner.inner.status.clone())
    }

    /// Takes what the user did with the element `id`. The view reflects it right away.
    pub fn input(&self, id: &str, input: Input) {
        // from outside the view (dictation, say): what's drawn changed even if the view
        // didn't send anything
        self.revision.fetch_add(1, Ordering::Relaxed);
        let mut guard = self.lock();
        if let Some(action) = guard.inner.renderer.input(id, input) {
            guard.handle(action);
        }
    }

    /// The whole tree, resolved, for a renderer that draws it as it is.
    pub fn tree(&self) -> Vec<ResolvedTree> {
        self.lock().inner.renderer.tree()
    }

    /// The signal at `path`.
    pub fn signal(&self, path: &str) -> Option<Value> {
        self.lock().inner.renderer.signal(path)
    }

    /// Writes the signal at `path`, as the user editing a bound control does.
    pub fn write(&self, path: &str, value: Value) {
        self.lock().inner.renderer.write_signal(path, value);
    }

    /// Runs the handler of element `id` for `event` (`onPress`, `onChange`...), and sends the
    /// view the action it fires.
    pub fn act(&self, id: &str, event: &str) {
        let mut guard = self.lock();
        if let Some(action) = guard.inner.renderer.trigger(id, event) {
            guard.handle(action);
        }
    }

    /// The user picked `files` in the file control `id`: the view hears its `onChange`.
    pub fn pick_files(&self, id: &str, files: Vec<PickedFile>) {
        let mut guard = self.lock();
        if let Some(action) = guard.inner.renderer.pick_files(id, files) {
            guard.handle(action);
        }
    }

    /// What the view logged, since the last call.
    pub fn take_logs(&self) -> Vec<Log> {
        self.lock().inner.renderer.take_logs()
    }

    /// Changes whenever the view sent something to draw; no other engine's ever is the same.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }

    /// The state may have changed (entries were added here, or arrived from a peer): the
    /// view redraws soon, once for everything that changes until then.
    pub fn state_changed(&self) {
        self.refresh.send(()).ok();
    }

    /// Has the view redraw for the current state right away.
    pub fn refresh(&self) {
        self.lock().refresh();
    }
}

fn refresh_loop<S: Store + Send + Sync + 'static>(
    engine: Weak<Engine<S>>,
    requests: mpsc::Receiver<()>,
) {
    while requests.recv().is_ok() {
        thread::sleep(REFRESH_DELAY);
        while requests.try_recv().is_ok() {}
        let Some(engine) = engine.upgrade() else {
            return;
        };
        engine.refresh();
        (engine.on_redraw)();
    }
}

/// The engine, locked.
struct Guard<'a, S: Store + 'static> {
    inner: MutexGuard<'a, Inner<S>>,
    engine: &'a Engine<S>,
}

impl<S: Store + Send + Sync + 'static> Guard<'_, S> {
    fn note(&mut self, message: impl Into<String>) {
        let message = message.into();
        eprintln!("view: {message}");
        self.inner.status = message;
    }

    fn open_session(&mut self) {
        let engine = self.engine;
        let Some(view) = &engine.view else {
            return self.note("This ledger has no view.");
        };
        let session = engine
            .env
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .view_session(view);
        match session {
            Ok(Some(session)) => {
                self.inner.session = Some(session);
                self.inner.renderer = Renderer::new();
                if let Some(output) = self.with_session(|session, _| session.hello(&Map::new())) {
                    self.play(output);
                }
            }
            Ok(None) => self.note(format!("The ledger has no view called {view}.")),
            Err(err) => self.note(format!("Couldn't start the view: {err}")),
        }
    }

    fn refresh(&mut self) {
        if let Some(output) = self.with_session(|session, _| session.state_changed()) {
            self.play(output);
        }
    }

    /// Runs `f` with the session and the environment, if there's a session. Crashes end it.
    fn with_session<T>(
        &mut self,
        f: impl FnOnce(&mut ViewSession<S>, &mut RunEnvironment<S>) -> Result<T, ViewError>,
    ) -> Option<T> {
        let result = {
            let engine = self.engine;
            let session = self.inner.session.as_mut()?;
            let mut env = engine.env.lock().unwrap_or_else(|p| p.into_inner());
            f(session, &mut env)
        };
        match result {
            Ok(value) => Some(value),
            Err(err) => {
                self.crashed(err);
                None
            }
        }
    }

    /// Draws what a handler produced, adding the entries it asked for.
    fn play(&mut self, output: ViewOutput) {
        let mut errors = Vec::new();
        let added = {
            let Inner {
                session, renderer, ..
            } = &mut *self.inner;
            let Some(session) = session.as_mut() else {
                return;
            };
            let mut env = self.engine.env.lock().unwrap_or_else(|p| p.into_inner());
            session.settle(
                &mut env,
                output,
                &mut |message: ServerMessage| renderer.apply(&message),
                &mut |err| errors.push(err),
            )
        };
        self.engine.revision.fetch_add(1, Ordering::Relaxed);
        for diagnostic in self.inner.renderer.take_diagnostics() {
            eprintln!("view: bad message from the view: {diagnostic}");
        }
        for err in errors {
            self.note(err);
        }
        match added {
            Ok(true) => self.local_change(),
            Ok(false) => {}
            Err(err) => self.crashed(err),
        }
    }

    fn local_change(&self) {
        (self.engine.on_local_change)();
        self.engine.state_changed();
    }

    fn handle(&mut self, action: Action) {
        if let Some(output) = self.with_session(|session, _| session.action(&action)) {
            self.play(output);
        }
    }

    /// Starts over with a fresh instance, as the old one's memory can't be trusted.
    fn crashed(&mut self, err: ViewError) {
        self.inner.session = None;
        self.inner.renderer = Renderer::new();
        self.engine.revision.fetch_add(1, Ordering::Relaxed);
        self.inner.restarts += 1;
        if self.inner.restarts > MAX_RESTARTS {
            self.note(format!("The view keeps crashing: {err}"));
            return;
        }
        self.note(format!("The view crashed and was restarted: {err}"));
        self.open_session();
    }
}
