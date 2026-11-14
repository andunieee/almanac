//! The programs the app holds. Each is known by its hash, and has its own entries and state:
//! they're independent of each other, even different builds of the same program.
//!
//! On disk, `programs/<hash>/` holds the module (`program.wasm`), the name it goes by
//! (`name`) and its store (`store/`).

use ribolita::{ProgramHash, RedbStore, RunEnvironment};
use ribolita_common::entry::PeerPrefix;
use ribolita_node::SharedEnv;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

pub type Env = RunEnvironment<RedbStore>;

pub struct Program {
    pub hash: ProgramHash,
    pub name: Mutex<String>,
    pub wasm: Arc<Vec<u8>>,
    pub env: SharedEnv<RedbStore>,
}

impl Program {
    pub fn name(&self) -> String {
        lock(&self.name).clone()
    }

    pub fn env(&self) -> MutexGuard<'_, Env> {
        lock(&self.env)
    }
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub struct Library {
    dir: PathBuf,
    /// who the versions made here are attributed to
    peer: PeerPrefix,
    programs: Mutex<BTreeMap<ProgramHash, Arc<Program>>>,
}

impl Library {
    /// Opens the programs under `dir`. Those that can't be opened are left out, and reported.
    pub fn open(dir: &Path, peer: PeerPrefix) -> anyhow::Result<(Library, Vec<String>)> {
        std::fs::create_dir_all(dir)?;
        let library = Library {
            dir: dir.to_path_buf(),
            peer,
            programs: Mutex::default(),
        };
        let mut problems = Vec::new();
        for item in std::fs::read_dir(dir)? {
            let path = item?.path();
            let Some(hash) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.parse::<ProgramHash>().ok())
            else {
                continue;
            };
            match library.load(hash, &path) {
                Ok(program) => {
                    lock(&library.programs).insert(hash, Arc::new(program));
                }
                Err(err) => {
                    problems.push(format!("couldn't open program {}: {err:#}", hash.short()))
                }
            }
        }
        Ok((library, problems))
    }

    fn load(&self, hash: ProgramHash, dir: &Path) -> anyhow::Result<Program> {
        let wasm = std::fs::read(dir.join("program.wasm"))?;
        anyhow::ensure!(
            ProgramHash::of(&wasm) == hash,
            "program.wasm doesn't match its hash"
        );
        let name = std::fs::read_to_string(dir.join("name"))
            .map(|n| n.trim().to_string())
            .unwrap_or_else(|_| hash.short());
        let store = dir.join("store");
        std::fs::create_dir_all(&store)?;
        let mut env = Env::new(&store, &wasm, self.peer)?;
        // what a crash may have left unapplied
        env.catch_up()?;
        Ok(Program {
            hash,
            name: Mutex::new(name),
            wasm: Arc::new(wasm),
            env: Arc::new(Mutex::new(env)),
        })
    }

    fn program_dir(&self, hash: &ProgramHash) -> PathBuf {
        self.dir.join(hash.to_hex())
    }

    /// Adds a program, or returns it if it's here already. Fails if it isn't a valid program.
    pub fn install(&self, name: &str, wasm: Vec<u8>) -> anyhow::Result<Arc<Program>> {
        let hash = ProgramHash::of(&wasm);
        if let Some(program) = self.get(&hash) {
            return Ok(program);
        }
        let dir = self.program_dir(&hash);
        std::fs::create_dir_all(&dir)?;
        let result = (|| {
            let tmp = dir.join("program.wasm.tmp");
            std::fs::write(&tmp, &wasm)?;
            std::fs::rename(&tmp, dir.join("program.wasm"))?;
            let name = name.trim();
            let name = if name.is_empty() {
                hash.short()
            } else {
                name.to_string()
            };
            std::fs::write(dir.join("name"), &name)?;
            self.load(hash, &dir)
        })();
        match result {
            Ok(program) => {
                let program = Arc::new(program);
                lock(&self.programs).insert(hash, program.clone());
                Ok(program)
            }
            Err(err) => {
                std::fs::remove_dir_all(&dir).ok();
                Err(err)
            }
        }
    }

    pub fn get(&self, hash: &ProgramHash) -> Option<Arc<Program>> {
        lock(&self.programs).get(hash).cloned()
    }

    pub fn contains(&self, hash: &ProgramHash) -> bool {
        lock(&self.programs).contains_key(hash)
    }

    /// Every program, by name.
    pub fn list(&self) -> Vec<Arc<Program>> {
        let mut programs: Vec<Arc<Program>> = lock(&self.programs).values().cloned().collect();
        programs.sort_by_key(|p| (p.name().to_lowercase(), p.hash));
        programs
    }

    pub fn rename(&self, hash: &ProgramHash, name: &str) -> anyhow::Result<()> {
        let program = self
            .get(hash)
            .ok_or_else(|| anyhow::anyhow!("no such program"))?;
        let name = name.trim();
        anyhow::ensure!(!name.is_empty(), "the name can't be empty");
        std::fs::write(self.program_dir(hash).join("name"), name)?;
        *lock(&program.name) = name.to_string();
        Ok(())
    }

    /// Drops a program with its entries and state.
    pub fn remove(&self, hash: &ProgramHash) -> anyhow::Result<()> {
        let removed = lock(&self.programs).remove(hash);
        anyhow::ensure!(removed.is_some(), "no such program");
        drop(removed);
        std::fs::remove_dir_all(self.program_dir(hash))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ribolita::testing::COUNTER_WAT;

    #[test]
    fn holds_independent_programs() {
        let dir = tempfile::tempdir().unwrap();
        let peer = PeerPrefix([1; 8]);
        let (library, problems) = Library::open(dir.path(), peer).unwrap();
        assert!(problems.is_empty());

        let a = library
            .install("Alpha", COUNTER_WAT.as_bytes().to_vec())
            .unwrap();
        // another build of the same program is another program
        let other = format!("{COUNTER_WAT};; v2").into_bytes();
        let b = library.install("", other).unwrap();
        assert_ne!(a.hash, b.hash);
        assert_eq!(b.name(), b.hash.short());
        assert!(library.install("x", b"not wasm".to_vec()).is_err());

        a.env().add("k".into(), vec![], None).unwrap();
        assert_eq!(a.env().state_json("c").unwrap(), 1);
        assert_eq!(b.env().state_json("c").unwrap(), serde_json::Value::Null);

        library.rename(&b.hash, "Beta").unwrap();
        let (a_hash, b_hash) = (a.hash, b.hash);
        drop((a, b));
        drop(library);

        let (library, problems) = Library::open(dir.path(), peer).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        let names: Vec<String> = library.list().iter().map(|p| p.name()).collect();
        assert_eq!(names, vec!["Alpha", "Beta"]);
        assert_eq!(
            library.get(&a_hash).unwrap().env().state_json("c").unwrap(),
            1
        );

        library.remove(&b_hash).unwrap();
        assert!(!library.contains(&b_hash));
        assert!(!dir.path().join(b_hash.to_hex()).exists());
    }
}
