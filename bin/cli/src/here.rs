use almanac::MdbxStore;
use almanac_node::{Ledger, Library, net};
use almanac_write::project;
use anyhow::anyhow;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub type Lib = Library<MdbxStore>;

/// Where this peer keeps its key and the ledger, in the ledger's directory.
pub const STORE: &str = ".almanac";

const IGNORED: [&str; 2] = [".almanac/", "dictation.toml"];

/// A ledger's directory: its files, and this peer's store of it.
pub struct Here {
    pub root: PathBuf,
}

impl Here {
    /// The nearest directory with a `ledger.toml`, from the current one up.
    pub fn find() -> anyhow::Result<Here> {
        let cwd = std::env::current_dir()?;
        let root = (cwd.ancestors())
            .find(|dir| dir.join(project::LEDGER_FILE).is_file())
            .ok_or_else(|| {
                anyhow!("this isn't a ledger's directory: make one with `alm init`, or `alm join` one")
            })?;
        Ok(Here {
            root: root.to_path_buf(),
        })
    }

    /// `dir` made a new ledger's directory: its store, and git to keep its files' history.
    pub fn make(dir: &Path, name: Option<String>) -> anyhow::Result<Here> {
        anyhow::ensure!(
            !dir.join(project::LEDGER_FILE).exists(),
            "{} is a ledger's already",
            dir.display()
        );
        std::fs::create_dir_all(dir.join(STORE))?;
        let here = Here {
            root: std::path::absolute(dir)?,
        };
        if let Some(name) = name {
            std::fs::write(here.store().join("name"), name.trim())?;
        }
        let ignore = here.root.join(".gitignore");
        let mut ignored = std::fs::read_to_string(&ignore).unwrap_or_default();
        for line in IGNORED {
            if !ignored.lines().any(|l| l.trim() == line) {
                if !ignored.is_empty() && !ignored.ends_with('\n') {
                    ignored.push('\n');
                }
                ignored.push_str(line);
                ignored.push('\n');
            }
        }
        std::fs::write(ignore, ignored)?;
        crate::files::init_git(&here.root)?;
        Ok(here)
    }

    pub fn store(&self) -> PathBuf {
        self.root.join(STORE)
    }

    /// What this peer goes by among the others: what it was told at `init` or `join`, or the
    /// host's name.
    pub fn name(&self) -> String {
        std::fs::read_to_string(self.store().join("name"))
            .map(|n| n.trim().to_string())
            .ok()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| {
                almanac_common::default_name(&gethostname::gethostname().to_string_lossy(), "alm")
            })
    }

    pub fn open(&self) -> anyhow::Result<Peer> {
        let secret = net::load_or_create_secret(&self.store())?;
        let (library, problems) =
            Library::open(&self.store().join("ledgers"), net::author_of(&secret))?;
        for problem in problems {
            writeln!(std::io::stderr(), "{problem}")?;
        }
        Ok(Peer {
            library: Arc::new(library),
            secret,
        })
    }

    /// Keeps others from changing the ledger here until it's dropped: `alm sync`, which holds
    /// it while it runs, or the commands that change it.
    pub fn lock(&self) -> anyhow::Result<std::fs::File> {
        std::fs::create_dir_all(self.store())?;
        let file = std::fs::File::create(self.store().join("lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => Err(anyhow!(
                "`alm sync`, or another command changing the ledger, is running here: changes wait \
                 for `alm sync` to stop"
            )),
            Err(std::fs::TryLockError::Error(err)) => Err(err.into()),
        }
    }

    pub fn syncing(&self) -> bool {
        let Ok(file) = std::fs::File::create(self.store().join("lock")) else {
            return false;
        };
        matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock))
    }
}

pub struct Peer {
    pub library: Arc<Lib>,
    pub secret: iroh::SecretKey,
}

impl Peer {
    pub fn ledger(&self) -> anyhow::Result<Arc<Ledger<MdbxStore>>> {
        match self.library.list().as_slice() {
            [only] => Ok(only.clone()),
            [] => Err(anyhow!(
                "the ledger isn't founded yet: write its programs, and `alm apply` them"
            )),
            _ => Err(anyhow!("there's more than one ledger in {STORE}")),
        }
    }
}
