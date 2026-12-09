//! The ledgers a peer holds, the same way on every peer (apps and servers). Each is known by its
//! id, and has its own entries, state and config: they're independent of each other. A ledger
//! is founded here (this peer leads it) or joined from a member that has it, and its config is
//! changed by its leader, here, or followed from peers that have a newer one.
//!
//! On disk, `<dir>/<id>/` holds the store (`store/`) and the module the config names
//! (`<module hash>.wasm`).

use crate::net::LedgerInfo;
use crate::session::SharedEnv;
use ribolita::{
    ApplyReport, Author, Config, LedgerId, Member, ModuleHash, RunEnvironment, SignedConfig, Store,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

pub struct Ledger<S: Store + 'static> {
    pub id: LedgerId,
    wasm: Mutex<Arc<Vec<u8>>>,
    pub env: SharedEnv<S>,
}

impl<S: Store + 'static> Ledger<S> {
    pub fn env(&self) -> MutexGuard<'_, RunEnvironment<S>> {
        lock(&self.env)
    }

    pub fn config(&self) -> Config {
        self.env().config().clone()
    }

    pub fn chain(&self) -> Vec<SignedConfig> {
        self.env().chain().to_vec()
    }

    pub fn name(&self) -> String {
        let name = self.env().config().name.clone();
        if name.is_empty() {
            self.id.short()
        } else {
            name
        }
    }

    /// The WASM of the module it runs.
    pub fn wasm(&self) -> Arc<Vec<u8>> {
        lock(&self.wasm).clone()
    }

    pub fn info(&self) -> LedgerInfo {
        let config = self.config();
        LedgerInfo {
            id: self.id,
            name: self.name(),
            version: config.version,
            program: config.program,
            size: self.wasm().len() as u64,
        }
    }
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub struct Library<S: Store + 'static> {
    dir: PathBuf,
    /// who makes and signs the versions made here, and the configs of the ledgers it leads
    author: Author,
    ledgers: Mutex<BTreeMap<LedgerId, Arc<Ledger<S>>>>,
}

impl<S: Store + Send + 'static> Library<S> {
    /// Opens the ledgers under `dir`. Those that can't be opened are left out, and reported.
    pub fn open(dir: &Path, author: Author) -> anyhow::Result<(Library<S>, Vec<String>)> {
        std::fs::create_dir_all(dir)?;
        let library = Library {
            dir: dir.to_path_buf(),
            author,
            ledgers: Mutex::default(),
        };
        let mut problems = Vec::new();
        for item in std::fs::read_dir(dir)? {
            let path = item?.path();
            let Some(id) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.parse::<LedgerId>().ok())
            else {
                continue;
            };
            match library.load(&path) {
                Ok(ledger) => {
                    lock(&library.ledgers).insert(id, Arc::new(ledger));
                }
                Err(err) => problems.push(format!("couldn't open ledger {}: {err:#}", id.short())),
            }
        }
        Ok((library, problems))
    }

    pub fn author(&self) -> &Author {
        &self.author
    }

    fn load(&self, dir: &Path) -> anyhow::Result<Ledger<S>> {
        let store = dir.join("store");
        let program = RunEnvironment::<S>::program_in(&store)?
            .ok_or_else(|| anyhow::anyhow!("there's no ledger in it"))?;
        let wasm = std::fs::read(wasm_path(dir, &program))?;
        let mut env = RunEnvironment::new(&store, &wasm, self.author.clone())?;
        // what a crash may have left unapplied
        env.catch_up()?;
        Ok(Ledger {
            id: env.ledger_id(),
            wasm: Mutex::new(Arc::new(wasm)),
            env: Arc::new(Mutex::new(env)),
        })
    }

    fn ledger_dir(&self, id: &LedgerId) -> PathBuf {
        self.dir.join(id.to_hex())
    }

    /// Founds a new ledger, which this peer leads (as a member called `me`), running `wasm`.
    /// Fails if it isn't a valid program.
    pub fn found(&self, name: &str, me: &str, wasm: Vec<u8>) -> anyhow::Result<Arc<Ledger<S>>> {
        let founder = Member {
            key: self.author.public(),
            name: me.trim().to_string(),
        };
        let first = Config::first(founder, name, ModuleHash::of(&wasm));
        self.join(vec![self.author.sign_config(first)], wasm)
    }

    /// Adds a ledger from a member that has it: its configs, and the program they name.
    pub fn join(&self, chain: Vec<SignedConfig>, wasm: Vec<u8>) -> anyhow::Result<Arc<Ledger<S>>> {
        let id = ribolita::verify_chain(&chain)?.ledger;
        anyhow::ensure!(!self.contains(&id), "the ledger is here already");
        let dir = self.ledger_dir(&id);
        std::fs::create_dir_all(dir.join("store"))?;
        let result = (|| {
            write_wasm(&dir, &wasm)?;
            let env = RunEnvironment::join(&dir.join("store"), &wasm, self.author.clone(), chain)?;
            anyhow::Ok(Ledger {
                id,
                wasm: Mutex::new(Arc::new(wasm)),
                env: Arc::new(Mutex::new(env)),
            })
        })();
        match result {
            Ok(ledger) => {
                let ledger = Arc::new(ledger);
                lock(&self.ledgers).insert(id, ledger.clone());
                Ok(ledger)
            }
            Err(err) => {
                std::fs::remove_dir_all(&dir).ok();
                Err(err)
            }
        }
    }

    /// Changes a ledger's config, as its leader; `wasm` is the program it names from now on,
    /// if that's another one. Rebuilds its state, reporting the entries rejected under it.
    pub fn reconfigure(
        &self,
        id: &LedgerId,
        change: impl FnOnce(&mut Config),
        wasm: Option<Vec<u8>>,
    ) -> anyhow::Result<ApplyReport> {
        let ledger = self
            .get(id)
            .ok_or_else(|| anyhow::anyhow!("no such ledger"))?;
        let mut env = ledger.env();
        let wasm = wasm.filter(|w| ModuleHash::of(w) != env.module_hash());
        if let Some(wasm) = &wasm {
            write_wasm(&self.ledger_dir(id), wasm)?;
        }
        let report = env.reconfigure(change, wasm.as_deref())?;
        drop(env);
        self.swap_wasm(&ledger, wasm);
        Ok(report)
    }

    /// Follows a ledger's newer configs from a peer, with the program they name if that's
    /// another one. Returns `None` if they aren't newer.
    pub fn follow(
        &self,
        id: &LedgerId,
        chain: Vec<SignedConfig>,
        wasm: Option<Vec<u8>>,
    ) -> anyhow::Result<Option<ApplyReport>> {
        let ledger = self
            .get(id)
            .ok_or_else(|| anyhow::anyhow!("no such ledger"))?;
        let mut env = ledger.env();
        let wasm = wasm.filter(|w| ModuleHash::of(w) != env.module_hash());
        if let Some(wasm) = &wasm {
            write_wasm(&self.ledger_dir(id), wasm)?;
        }
        let report = env.follow(chain, wasm.as_deref())?;
        drop(env);
        if report.is_some() {
            self.swap_wasm(&ledger, wasm);
        }
        Ok(report)
    }

    /// Runs `wasm` from now on, if there's one, and drops the modules it doesn't run.
    fn swap_wasm(&self, ledger: &Ledger<S>, wasm: Option<Vec<u8>>) {
        if let Some(wasm) = wasm {
            *lock(&ledger.wasm) = Arc::new(wasm);
        }
        let keep = wasm_path(&self.ledger_dir(&ledger.id), &ledger.env().module_hash());
        let Ok(files) = std::fs::read_dir(self.ledger_dir(&ledger.id)) else {
            return;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().is_some_and(|e| e == "wasm") && path != keep {
                std::fs::remove_file(path).ok();
            }
        }
    }

    pub fn get(&self, id: &LedgerId) -> Option<Arc<Ledger<S>>> {
        lock(&self.ledgers).get(id).cloned()
    }

    pub fn contains(&self, id: &LedgerId) -> bool {
        lock(&self.ledgers).contains_key(id)
    }

    /// Every ledger, by name.
    pub fn list(&self) -> Vec<Arc<Ledger<S>>> {
        let mut ledgers: Vec<Arc<Ledger<S>>> = lock(&self.ledgers).values().cloned().collect();
        ledgers.sort_by_key(|l| (l.name().to_lowercase(), l.id));
        ledgers
    }

    /// Drops a ledger with its entries and state, here: they stay on the peers that have them.
    pub fn remove(&self, id: &LedgerId) -> anyhow::Result<()> {
        let removed = lock(&self.ledgers).remove(id);
        anyhow::ensure!(removed.is_some(), "no such ledger");
        drop(removed);
        std::fs::remove_dir_all(self.ledger_dir(id))?;
        Ok(())
    }
}

fn wasm_path(dir: &Path, module: &ModuleHash) -> PathBuf {
    dir.join(format!("{module}.wasm"))
}

/// Writes a module atomically, so a crash never leaves a truncated one behind.
fn write_wasm(dir: &Path, wasm: &[u8]) -> std::io::Result<()> {
    let path = wasm_path(dir, &ModuleHash::of(wasm));
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, wasm)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ribolita::{RedbStore, testing::COUNTER_WAT};

    fn author(n: u8) -> Author {
        Author::from_secret([n; 32])
    }

    #[test]
    fn holds_independent_ledgers() {
        let dir = tempfile::tempdir().unwrap();
        let (library, problems) = Library::<RedbStore>::open(dir.path(), author(1)).unwrap();
        assert!(problems.is_empty());

        let a = library
            .found("Alpha", "", COUNTER_WAT.as_bytes().to_vec())
            .unwrap();
        // the same module founded again is another ledger
        let b = library
            .found("", "", COUNTER_WAT.as_bytes().to_vec())
            .unwrap();
        assert_ne!(a.id, b.id);
        assert_eq!(b.name(), b.id.short());
        assert!(library.found("x", "", b"not wasm".to_vec()).is_err());

        a.env().add("k".into(), vec![], None).unwrap();
        assert_eq!(a.env().state_json("c").unwrap(), 1);
        assert_eq!(b.env().state_json("c").unwrap(), serde_json::Value::Null);

        library
            .reconfigure(&b.id, |c| c.name = "Beta".into(), None)
            .unwrap();
        let (a_id, b_id) = (a.id, b.id);
        drop((a, b));
        drop(library);

        let (library, problems) = Library::<RedbStore>::open(dir.path(), author(1)).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        let names: Vec<String> = library.list().iter().map(|l| l.name()).collect();
        assert_eq!(names, vec!["Alpha", "Beta"]);
        let a = library.get(&a_id).unwrap();
        assert_eq!(a.env().state_json("c").unwrap(), 1);
        assert_eq!(a.env().ledger_id(), a_id);

        library.remove(&b_id).unwrap();
        assert!(!library.contains(&b_id));
        assert!(!dir.path().join(b_id.to_hex()).exists());
    }

    #[test]
    fn members_follow_the_leaders_program() {
        let dirs = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (leader, _) = Library::<RedbStore>::open(dirs.0.path(), author(1)).unwrap();
        let (member, _) = Library::<RedbStore>::open(dirs.1.path(), author(2)).unwrap();
        let ledger = leader
            .found("Counter", "", COUNTER_WAT.as_bytes().to_vec())
            .unwrap();
        let id = ledger.id;
        for _ in 0..3 {
            ledger.env().add("k".into(), vec![], None).unwrap();
        }
        let joined = member.join(ledger.chain(), ledger.wasm().to_vec()).unwrap();
        assert!(member.join(ledger.chain(), ledger.wasm().to_vec()).is_err());
        // only the leader changes it
        assert!(member.reconfigure(&id, |_| {}, None).is_err());

        // rejects every entry
        let strict = COUNTER_WAT.replace("(i32.const 100)", "(i32.const 1)");
        let report = leader
            .reconfigure(&id, |_| {}, Some(strict.clone().into_bytes()))
            .unwrap();
        assert_eq!(report.failed.len(), 3);
        assert_eq!(ledger.wasm().as_slice(), strict.as_bytes());
        // the old module's file is gone
        let files = std::fs::read_dir(dirs.0.path().join(id.to_hex())).unwrap();
        assert_eq!(files.count(), 2);

        // the member needs the new program to follow
        assert!(member.follow(&id, ledger.chain(), None).is_err());
        assert!(
            member
                .follow(&id, ledger.chain(), Some(ledger.wasm().to_vec()))
                .unwrap()
                .is_some()
        );
        assert_eq!(joined.info(), ledger.info());
        drop((joined, member));

        // and keeps it
        let (member, problems) = Library::<RedbStore>::open(dirs.1.path(), author(2)).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(
            member.get(&id).unwrap().wasm().as_slice(),
            strict.as_bytes()
        );
    }
}
