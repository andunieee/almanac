//! Everything the Ribolita app does, behind the interface its Kotlin UI calls (generated with
//! UniFFI). It runs one program, built in (see `build.rs`), resolves the hypereffect elements
//! the program sends into widgets for the UI to draw, and keeps the program's log in sync with
//! other devices. The UI only draws [`AppView`]s, and reports what the user does with
//! [`RibolitaApp::input`].

mod engine;
pub mod view;

pub use engine::Engine;
pub use view::{Input, UiView, Widget};

use ribolita::{RedbStore, RunEnvironment};
use ribolita_common::entry::Author;
use ribolita_node::net;
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
};
use tokio::sync::mpsc::UnboundedSender;

uniffi::setup_scaffolding!();

include!(concat!(env!("OUT_DIR"), "/embedded.rs"));

type Env = RunEnvironment<RedbStore>;

/// Something went wrong; the exception's message says what.
#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum AppError {
    #[error("{0}")]
    Failed(String),
}

impl From<anyhow::Error> for AppError {
    fn from(err: anyhow::Error) -> Self {
        AppError::Failed(format!("{err:#}"))
    }
}

/// Told when the app's view changed on its own: the state changed, or peers came and went. It
/// should fetch [`RibolitaApp::view`] again soon, on its UI thread; it's called from others.
#[uniffi::export(with_foreign)]
pub trait AppListener: Send + Sync {
    fn changed(&self);
}

/// What the UI draws.
#[derive(uniffi::Record)]
pub struct AppView {
    /// the program's elements
    pub ui: UiView,
    /// what went wrong lately, if anything
    pub status: String,
    pub sync: SyncView,
}

#[derive(uniffi::Record)]
pub struct SyncView {
    /// this device's id, which other devices connect to
    pub node_id: String,
    pub peers: Vec<String>,
}

#[derive(uniffi::Object)]
pub struct RibolitaApp {
    engine: Arc<Engine<RedbStore>>,
    node_id: String,
    node_cmd: UnboundedSender<net::Cmd>,
    peers: Arc<Mutex<Vec<String>>>,
}

#[uniffi::export]
impl RibolitaApp {
    /// Opens the built-in program's data (under `data_dir`, or the platform's place for it)
    /// and starts its UI and sync node.
    #[uniffi::constructor]
    pub fn open(
        data_dir: Option<String>,
        listener: Arc<dyn AppListener>,
    ) -> Result<Arc<Self>, AppError> {
        let data_dir = data_dir.map(PathBuf::from).unwrap_or_else(default_data_dir);
        let secret = net::load_or_create_secret(&data_dir)?;
        let program_id = slug(PROGRAM_NAME);
        let env = open_env(&data_dir, &program_id, net::author_of(&secret))?;
        let env = Arc::new(Mutex::new(env));

        let (node, events) = net::spawn(
            net::SingleProgram {
                program: program_id,
                env: env.clone(),
            },
            secret,
        );
        let sync = node.cmd_tx.clone();
        let redraw = listener.clone();
        let engine = Engine::start(
            env,
            move || {
                sync.send(net::Cmd::Sync { program: None }).ok();
            },
            move || redraw.changed(),
        );
        let peers = Arc::new(Mutex::new(Vec::new()));
        {
            let (engine, peers) = (engine.clone(), peers.clone());
            thread::Builder::new()
                .name("node-events".into())
                .spawn(move || handle_node_events(events, &engine, &peers, &*listener))
                .map_err(anyhow::Error::from)?;
        }
        Ok(Arc::new(RibolitaApp {
            engine,
            node_id: node.node_id,
            node_cmd: node.cmd_tx,
            peers,
        }))
    }

    /// The name of the program built in.
    pub fn program_name(&self) -> String {
        PROGRAM_NAME.to_string()
    }

    pub fn view(&self) -> AppView {
        let (ui, status) = self.engine.view();
        AppView {
            ui,
            status,
            sync: SyncView {
                node_id: self.node_id.clone(),
                peers: self.peers.lock().unwrap_or_else(|p| p.into_inner()).clone(),
            },
        }
    }

    /// What the user did with the element `id`. Fetch the view again afterwards.
    pub fn input(&self, id: String, input: Input) {
        self.engine.input(&id, input);
    }

    /// Connects to another device or a server (by its node id) and keeps the program in sync
    /// with it. Servers want the program's API key as `token`; devices don't need one.
    pub fn connect(&self, peer: String, token: Option<String>) -> Result<(), AppError> {
        let peer = peer.trim().to_string();
        if peer.is_empty() {
            return Err(AppError::Failed("Which peer? Enter its node id.".into()));
        }
        let token = token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let cmd = net::Cmd::Connect {
            peer,
            program: slug(PROGRAM_NAME),
            token,
        };
        self.node_cmd
            .send(cmd)
            .map_err(|_| AppError::Failed("The sync node is gone.".into()))
    }
}

/// Redraws when entries arrive from peers, and keeps the list of peers.
fn handle_node_events(
    events: mpsc::Receiver<net::Event>,
    engine: &Engine<RedbStore>,
    peers: &Mutex<Vec<String>>,
    listener: &dyn AppListener,
) {
    let peers = || peers.lock().unwrap_or_else(|p| p.into_inner());
    for event in events {
        match event {
            net::Event::Synced {
                peer,
                received,
                report,
                ..
            } if received > 0 => {
                eprintln!("synced {received} entries from {peer}");
                for (id, err) in report.failed {
                    eprintln!("entry {id} from {peer} was rejected: {err}");
                }
                engine.state_changed();
            }
            net::Event::Synced { .. } => {}
            net::Event::PeerConnected(id) => {
                peers().push(id);
                listener.changed();
            }
            net::Event::PeerDisconnected(id) => {
                peers().retain(|peer| *peer != id);
                listener.changed();
            }
            net::Event::Error(msg) => eprintln!("sync: {msg}"),
        }
    }
}

fn default_data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("DATA_DIR") {
        return PathBuf::from(dir);
    }
    dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ribolita")
}

/// Opens the program's database. It's keyed by program name, not by module, so a new build of
/// the program keeps its entries; when the module changed, the state is rebuilt from them.
fn open_env(data_dir: &Path, program_id: &str, author: Author) -> anyhow::Result<Env> {
    let db_dir = data_dir.join("programs").join(program_id);
    std::fs::create_dir_all(&db_dir)?;
    let mut env = Env::new(&db_dir, WASM, author)?;

    let mut hasher = DefaultHasher::new();
    WASM.hash(&mut hasher);
    let hash = format!("{:016x}", hasher.finish());
    let hash_path = db_dir.join("program.hash");
    if std::fs::read_to_string(&hash_path).ok().as_deref() != Some(hash.as_str()) {
        let report = env.replay()?;
        eprintln!(
            "program changed, replayed {} entries ({} rejected)",
            report.applied,
            report.failed.len()
        );
        std::fs::write(&hash_path, hash)?;
    }
    Ok(env)
}

/// The id a program is synced under (on servers too): its name, lowercased, with anything but
/// letters and digits turned into dashes.
fn slug(program_name: &str) -> String {
    program_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}
