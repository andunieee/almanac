//! The programs the app holds. Each is known by its id, and has its own entries and state:
//! they're independent of each other. A program's module can be updated, which keeps its
//! entries and rebuilds its state from them.
//!
//! On disk, `programs/<id>/` holds the module (`program.wasm`), the name it goes by (`name`)
//! and its store (`store/`).

use ribolita::{ApplyReport, Author, ModuleHash, ProgramId, RedbStore, RunEnvironment};
use ribolita_node::SharedEnv;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

pub type Env = RunEnvironment<RedbStore>;

pub struct Program {
    pub id: ProgramId,
    pub name: Mutex<String>,
    module: Mutex<(ModuleHash, Arc<Vec<u8>>)>,
    pub env: SharedEnv<RedbStore>,
}

impl Program {
    pub fn name(&self) -> String {
        lock(&self.name).clone()
    }

    /// The hash of the module it runs.
    pub fn module(&self) -> ModuleHash {
        lock(&self.module).0
    }

    pub fn wasm(&self) -> Arc<Vec<u8>> {
        lock(&self.module).1.clone()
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
    /// who makes and signs the versions made here
    author: Author,
    programs: Mutex<BTreeMap<ProgramId, Arc<Program>>>,
}

impl Library {
    /// Opens the programs under `dir`. Those that can't be opened are left out, and reported.
    pub fn open(dir: &Path, author: Author) -> anyhow::Result<(Library, Vec<String>)> {
        std::fs::create_dir_all(dir)?;
        let library = Library {
            dir: dir.to_path_buf(),
            author,
            programs: Mutex::default(),
        };
        let mut problems = Vec::new();
        for item in std::fs::read_dir(dir)? {
            let path = item?.path();
            let Some(id) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.parse::<ProgramId>().ok())
            else {
                continue;
            };
            match library.load(id, &path) {
                Ok(program) => {
                    lock(&library.programs).insert(id, Arc::new(program));
                }
                Err(err) => problems.push(format!("couldn't open program {}: {err:#}", id.short())),
            }
        }
        Ok((library, problems))
    }

    fn load(&self, id: ProgramId, dir: &Path) -> anyhow::Result<Program> {
        let wasm = std::fs::read(dir.join("program.wasm"))?;
        let name = std::fs::read_to_string(dir.join("name"))
            .map(|n| n.trim().to_string())
            .unwrap_or_else(|_| id.short());
        let store = dir.join("store");
        std::fs::create_dir_all(&store)?;
        let mut env = Env::new(&store, &wasm, self.author.clone())?;
        // the directory says which program it is: a new store makes up an id of its own, and
        // those from before programs had ids are known by their module's hash, as the
        // directory was
        if env.program_id() != id {
            env.set_program_id(id)?;
        }
        // what a crash may have left unapplied
        env.catch_up()?;
        Ok(Program {
            id,
            name: Mutex::new(name),
            module: Mutex::new((ModuleHash::of(&wasm), Arc::new(wasm))),
            env: Arc::new(Mutex::new(env)),
        })
    }

    fn program_dir(&self, id: &ProgramId) -> PathBuf {
        self.dir.join(id.to_hex())
    }

    /// Adds a new program. Fails if it isn't a valid program.
    pub fn install(&self, name: &str, wasm: Vec<u8>) -> anyhow::Result<Arc<Program>> {
        self.create(ProgramId::random(), name, wasm)
    }

    /// Adds program `id` (e.g. one downloaded from a peer), or, if it's here already, updates
    /// it to `wasm`.
    pub fn adopt(&self, id: ProgramId, name: &str, wasm: Vec<u8>) -> anyhow::Result<Arc<Program>> {
        match self.get(&id) {
            Some(program) => {
                self.update(&id, wasm)?;
                Ok(program)
            }
            None => self.create(id, name, wasm),
        }
    }

    fn create(&self, id: ProgramId, name: &str, wasm: Vec<u8>) -> anyhow::Result<Arc<Program>> {
        let dir = self.program_dir(&id);
        std::fs::create_dir_all(&dir)?;
        let result = (|| {
            write_wasm(&dir, &wasm)?;
            let name = name.trim();
            let name = if name.is_empty() {
                id.short()
            } else {
                name.to_string()
            };
            std::fs::write(dir.join("name"), &name)?;
            self.load(id, &dir)
        })();
        match result {
            Ok(program) => {
                let program = Arc::new(program);
                lock(&self.programs).insert(id, program.clone());
                Ok(program)
            }
            Err(err) => {
                std::fs::remove_dir_all(&dir).ok();
                Err(err)
            }
        }
    }

    /// Runs a program's entries with another module, rebuilding its state. Fails, changing
    /// nothing, if it isn't a valid program; entries it rejects are reported.
    pub fn update(&self, id: &ProgramId, wasm: Vec<u8>) -> anyhow::Result<ApplyReport> {
        let program = self
            .get(id)
            .ok_or_else(|| anyhow::anyhow!("no such program"))?;
        let hash = ModuleHash::of(&wasm);
        let mut env = program.env();
        if hash == env.module_hash() {
            return Ok(ApplyReport::default());
        }
        env.set_module(&wasm)?;
        // if this is interrupted, the store notices it was built by another module when it's
        // opened again, and rebuilds the state then
        write_wasm(&self.program_dir(id), &wasm)?;
        *lock(&program.module) = (hash, Arc::new(wasm));
        Ok(env.replay()?)
    }

    pub fn get(&self, id: &ProgramId) -> Option<Arc<Program>> {
        lock(&self.programs).get(id).cloned()
    }

    pub fn contains(&self, id: &ProgramId) -> bool {
        lock(&self.programs).contains_key(id)
    }

    /// Every program, by name.
    pub fn list(&self) -> Vec<Arc<Program>> {
        let mut programs: Vec<Arc<Program>> = lock(&self.programs).values().cloned().collect();
        programs.sort_by_key(|p| (p.name().to_lowercase(), p.id));
        programs
    }

    pub fn rename(&self, id: &ProgramId, name: &str) -> anyhow::Result<()> {
        let program = self
            .get(id)
            .ok_or_else(|| anyhow::anyhow!("no such program"))?;
        let name = name.trim();
        anyhow::ensure!(!name.is_empty(), "the name can't be empty");
        std::fs::write(self.program_dir(id).join("name"), name)?;
        *lock(&program.name) = name.to_string();
        Ok(())
    }

    /// Drops a program with its entries and state.
    pub fn remove(&self, id: &ProgramId) -> anyhow::Result<()> {
        let removed = lock(&self.programs).remove(id);
        anyhow::ensure!(removed.is_some(), "no such program");
        drop(removed);
        std::fs::remove_dir_all(self.program_dir(id))?;
        Ok(())
    }
}

/// Writes `program.wasm` atomically, so a crash never leaves a truncated module behind.
fn write_wasm(dir: &Path, wasm: &[u8]) -> std::io::Result<()> {
    let tmp = dir.join("program.wasm.tmp");
    std::fs::write(&tmp, wasm)?;
    std::fs::rename(&tmp, dir.join("program.wasm"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ribolita::testing::COUNTER_WAT;

    #[test]
    fn holds_independent_programs() {
        let dir = tempfile::tempdir().unwrap();
        let author = Author::from_secret([1; 32]);
        let (library, problems) = Library::open(dir.path(), author.clone()).unwrap();
        assert!(problems.is_empty());

        let a = library
            .install("Alpha", COUNTER_WAT.as_bytes().to_vec())
            .unwrap();
        // the same module installed again is another program
        let b = library
            .install("", COUNTER_WAT.as_bytes().to_vec())
            .unwrap();
        assert_ne!(a.id, b.id);
        assert_eq!(b.name(), b.id.short());
        assert!(library.install("x", b"not wasm".to_vec()).is_err());

        a.env().add("k".into(), vec![], None).unwrap();
        assert_eq!(a.env().state_json("c").unwrap(), 1);
        assert_eq!(b.env().state_json("c").unwrap(), serde_json::Value::Null);

        library.rename(&b.id, "Beta").unwrap();
        let (a_id, b_id) = (a.id, b.id);
        drop((a, b));
        drop(library);

        let (library, problems) = Library::open(dir.path(), author.clone()).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        let names: Vec<String> = library.list().iter().map(|p| p.name()).collect();
        assert_eq!(names, vec!["Alpha", "Beta"]);
        let a = library.get(&a_id).unwrap();
        assert_eq!(a.env().state_json("c").unwrap(), 1);
        assert_eq!(a.env().program_id(), a_id);

        library.remove(&b_id).unwrap();
        assert!(!library.contains(&b_id));
        assert!(!dir.path().join(b_id.to_hex()).exists());
    }

    #[test]
    fn updates_keep_the_entries() {
        let dir = tempfile::tempdir().unwrap();
        let author = Author::from_secret([1; 32]);
        let (library, _) = Library::open(dir.path(), author.clone()).unwrap();
        let program = library
            .install("Counter", COUNTER_WAT.as_bytes().to_vec())
            .unwrap();
        let id = program.id;
        for _ in 0..3 {
            program.env().add("k".into(), vec![], None).unwrap();
        }

        assert!(library.update(&id, b"not wasm".to_vec()).is_err());
        assert_eq!(program.wasm().as_slice(), COUNTER_WAT.as_bytes());

        // rejects every entry
        let strict = COUNTER_WAT.replace("(i32.const 100)", "(i32.const 1)");
        let report = library.update(&id, strict.clone().into_bytes()).unwrap();
        assert_eq!(report.failed.len(), 3);
        assert_eq!(program.module(), ModuleHash::of(strict.as_bytes()));
        assert_eq!(
            program.env().state_json("c").unwrap(),
            serde_json::Value::Null
        );
        drop(program);
        drop(library);

        // back to the first module, as a peer would hand it over
        let (library, _) = Library::open(dir.path(), author.clone()).unwrap();
        assert_eq!(
            library.get(&id).unwrap().wasm().as_slice(),
            strict.as_bytes()
        );
        let program = library
            .adopt(id, "ignored", COUNTER_WAT.as_bytes().to_vec())
            .unwrap();
        assert_eq!(program.name(), "Counter");
        assert_eq!(program.env().state_json("c").unwrap(), 3);
        assert_eq!(library.list().len(), 1);
    }
}
