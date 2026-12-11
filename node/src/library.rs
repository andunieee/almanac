//! The ledgers a peer holds, the same way on every peer (apps and servers). Each is known by its
//! id, and has its own entries, states and config: they're independent of each other. A ledger
//! is founded here (this peer leads it) or joined from a member that has it, and its config is
//! changed by its leader, here, or followed from peers that have a newer one.
//!
//! On disk, `<dir>/<id>/` holds the store (`store/`) and the modules of the programs the config
//! names (`<module hash>.wasm`).

use crate::net::LedgerInfo;
use crate::session::SharedEnv;
use rigatonn::{
    ApplyReport, Author, Config, LedgerId, Member, ModuleHash, Modules, Program, ProgramId,
    RunEnvironment, SignedConfig, Store,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

pub struct Ledger<S: Store + 'static> {
    pub id: LedgerId,
    /// the WASM of the programs it runs, which members get from each other
    modules: Mutex<Arc<Modules>>,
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

    /// The WASM of the modules its programs run.
    pub fn modules(&self) -> Arc<Modules> {
        lock(&self.modules).clone()
    }

    pub fn info(&self) -> LedgerInfo {
        let config = self.config();
        LedgerInfo {
            id: self.id,
            name: self.name(),
            version: config.version,
            programs: config.programs.iter().map(|p| p.name.clone()).collect(),
            size: self.modules().values().map(|w| w.len() as u64).sum(),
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
        let config = RunEnvironment::<S>::config_in(&store)?
            .ok_or_else(|| anyhow::anyhow!("there's no ledger in it"))?;
        let mut modules = Modules::new();
        for program in &config.programs {
            let wasm = std::fs::read(wasm_path(dir, &program.module))?;
            modules.insert(program.module, wasm);
        }
        let env = RunEnvironment::open(&store, &modules, self.author.clone())?;
        Ok(Ledger {
            id: env.ledger_id(),
            modules: Mutex::new(Arc::new(modules)),
            env: Arc::new(Mutex::new(env)),
        })
    }

    fn ledger_dir(&self, id: &LedgerId) -> PathBuf {
        self.dir.join(id.to_hex())
    }

    /// Founds a new ledger, which this peer leads (as a member called `me`), running
    /// `programs` (their names and WASM). Fails if one isn't a valid program.
    pub fn found(
        &self,
        name: &str,
        me: &str,
        programs: Vec<(String, Vec<u8>)>,
    ) -> anyhow::Result<Arc<Ledger<S>>> {
        let founder = Member {
            key: self.author.public(),
            name: me.trim().to_string(),
        };
        let mut config_programs = Vec::new();
        let mut modules = Modules::new();
        for (program, wasm) in programs {
            config_programs.push(Program::new(&program, &wasm));
            modules.insert(ModuleHash::of(&wasm), wasm);
        }
        let first = Config::first(founder, name, config_programs);
        first.check().map_err(anyhow::Error::msg)?;
        self.join(vec![self.author.sign_config(first)], modules)
    }

    /// Adds a ledger from a member that has it: its configs, and the modules of the programs
    /// they name.
    pub fn join(
        &self,
        chain: Vec<SignedConfig>,
        modules: Modules,
    ) -> anyhow::Result<Arc<Ledger<S>>> {
        let config = rigatonn::verify_chain(&chain)?;
        let id = config.ledger;
        anyhow::ensure!(!self.contains(&id), "the ledger is here already");
        let modules = keep_named(modules, config);
        let dir = self.ledger_dir(&id);
        std::fs::create_dir_all(dir.join("store"))?;
        let result = (|| {
            for wasm in modules.values() {
                write_wasm(&dir, wasm)?;
            }
            let env =
                RunEnvironment::join(&dir.join("store"), &modules, self.author.clone(), chain)?;
            anyhow::Ok(Ledger {
                id,
                modules: Mutex::new(Arc::new(modules)),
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

    fn ledger(&self, id: &LedgerId) -> anyhow::Result<Arc<Ledger<S>>> {
        self.get(id)
            .ok_or_else(|| anyhow::anyhow!("no such ledger"))
    }

    /// Changes a ledger's config, as its leader; `modules` has the WASM of the programs it
    /// names that aren't here yet. Rebuilds its states, reporting the entries rejected under
    /// it.
    pub fn reconfigure(
        &self,
        id: &LedgerId,
        change: impl FnOnce(&mut Config),
        modules: Modules,
    ) -> anyhow::Result<ApplyReport> {
        let ledger = self.ledger(id)?;
        let mut env = ledger.env();
        for wasm in modules.values() {
            write_wasm(&self.ledger_dir(id), wasm)?;
        }
        let report = env.reconfigure(change, &modules);
        let config = env.config().clone();
        drop(env);
        self.keep_modules(&ledger, modules, &config);
        Ok(report?)
    }

    /// Takes over a ledger whose leader offers this peer to lead it.
    pub fn take_over(&self, id: &LedgerId) -> anyhow::Result<ApplyReport> {
        Ok(self.ledger(id)?.env().take_over()?)
    }

    /// Adds a program to a ledger, as its leader, which builds its state from the entries.
    pub fn add_program(
        &self,
        id: &LedgerId,
        name: &str,
        wasm: Vec<u8>,
    ) -> anyhow::Result<(ProgramId, ApplyReport)> {
        let program = Program::new(name, &wasm);
        let added = program.id;
        let modules = Modules::from([(program.module, wasm)]);
        let report = self.reconfigure(id, |c| c.programs.push(program), modules)?;
        Ok((added, report))
    }

    /// Runs another build of a ledger's program, as its leader: its state is rebuilt with it.
    pub fn update_program(
        &self,
        id: &LedgerId,
        program: &ProgramId,
        wasm: Vec<u8>,
    ) -> anyhow::Result<ApplyReport> {
        let module = ModuleHash::of(&wasm);
        anyhow::ensure!(
            self.ledger(id)?.config().program(program).is_some(),
            "the ledger has no such program"
        );
        let change = |c: &mut Config| {
            if let Some(p) = c.programs.iter_mut().find(|p| p.id == *program) {
                p.module = module;
            }
        };
        self.reconfigure(id, change, Modules::from([(module, wasm)]))
    }

    /// Takes a program out of a ledger, as its leader, with its state.
    pub fn remove_program(&self, id: &LedgerId, program: &ProgramId) -> anyhow::Result<()> {
        let config = self.ledger(id)?.config();
        anyhow::ensure!(
            config.program(program).is_some(),
            "the ledger has no such program"
        );
        anyhow::ensure!(
            config.programs.len() > 1,
            "a ledger runs at least one program"
        );
        let change = |c: &mut Config| c.programs.retain(|p| p.id != *program);
        self.reconfigure(id, change, Modules::new())?;
        Ok(())
    }

    /// The modules the programs of `config` run that `id` doesn't have.
    pub fn missing_modules(&self, id: &LedgerId, config: &Config) -> Vec<ModuleHash> {
        self.get(id)
            .map(|ledger| ledger.env().missing_modules(config))
            .unwrap_or_else(|| config.programs.iter().map(|p| p.module).collect())
    }

    /// Follows a ledger's newer configs from a peer, with the modules of their programs that
    /// aren't here yet. Returns `None` if they aren't newer.
    pub fn follow(
        &self,
        id: &LedgerId,
        chain: Vec<SignedConfig>,
        modules: Modules,
    ) -> anyhow::Result<Option<ApplyReport>> {
        let ledger = self.ledger(id)?;
        let mut env = ledger.env();
        for wasm in modules.values() {
            write_wasm(&self.ledger_dir(id), wasm)?;
        }
        let report = env.follow(chain, &modules);
        let config = env.config().clone();
        drop(env);
        self.keep_modules(&ledger, modules, &config);
        Ok(report?)
    }

    /// Keeps the modules the programs of `config` run, `new` ones among them, and drops the
    /// others, files included.
    fn keep_modules(&self, ledger: &Ledger<S>, new: Modules, config: &Config) {
        let mut modules = (*ledger.modules()).clone();
        modules.extend(new);
        let modules = keep_named(modules, config);
        let dir = self.ledger_dir(&ledger.id);
        let keep: Vec<PathBuf> = modules.keys().map(|m| wasm_path(&dir, m)).collect();
        *lock(&ledger.modules) = Arc::new(modules);
        let Ok(files) = std::fs::read_dir(&dir) else {
            return;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().is_some_and(|e| e == "wasm") && !keep.contains(&path) {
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

    /// Drops a ledger with its entries and states, here: they stay on the peers that have them.
    pub fn remove(&self, id: &LedgerId) -> anyhow::Result<()> {
        let removed = lock(&self.ledgers).remove(id);
        anyhow::ensure!(removed.is_some(), "no such ledger");
        drop(removed);
        std::fs::remove_dir_all(self.ledger_dir(id))?;
        Ok(())
    }
}

/// The modules of `modules` the programs of `config` run.
fn keep_named(mut modules: Modules, config: &Config) -> Modules {
    modules.retain(|m, _| config.programs.iter().any(|p| p.module == *m));
    modules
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
    use rigatonn::{RedbStore, testing::COUNTER_WAT};

    fn author(n: u8) -> Author {
        Author::from_secret([n; 32])
    }

    fn counter() -> Vec<(String, Vec<u8>)> {
        vec![("Counter".into(), COUNTER_WAT.as_bytes().to_vec())]
    }

    #[test]
    fn holds_independent_ledgers() {
        let dir = tempfile::tempdir().unwrap();
        let (library, problems) = Library::<RedbStore>::open(dir.path(), author(1)).unwrap();
        assert!(problems.is_empty());

        let a = library.found("Alpha", "", counter()).unwrap();
        // the same module founded again is another ledger
        let b = library.found("", "", counter()).unwrap();
        assert_ne!(a.id, b.id);
        assert_eq!(b.name(), b.id.short());
        assert!(
            library
                .found("x", "", vec![("x".into(), b"not wasm".to_vec())])
                .is_err()
        );
        assert!(library.found("x", "", vec![]).is_err());

        let program = a.config().programs[0].id;
        a.env().add(&program, "k".into(), vec![], None).unwrap();
        assert_eq!(a.env().state_json(&program, "c").unwrap(), 1);
        let b_program = b.config().programs[0].id;
        assert_eq!(
            b.env().state_json(&b_program, "c").unwrap(),
            serde_json::Value::Null
        );

        library
            .reconfigure(&b.id, |c| c.name = "Beta".into(), Modules::new())
            .unwrap();
        let (a_id, b_id) = (a.id, b.id);
        drop((a, b));
        drop(library);

        let (library, problems) = Library::<RedbStore>::open(dir.path(), author(1)).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        let names: Vec<String> = library.list().iter().map(|l| l.name()).collect();
        assert_eq!(names, vec!["Alpha", "Beta"]);
        let a = library.get(&a_id).unwrap();
        assert_eq!(a.env().state_json(&program, "c").unwrap(), 1);
        assert_eq!(a.env().ledger_id(), a_id);

        library.remove(&b_id).unwrap();
        assert!(!library.contains(&b_id));
        assert!(!dir.path().join(b_id.to_hex()).exists());
    }

    #[test]
    fn members_follow_the_leaders_programs() {
        let dirs = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (leader, _) = Library::<RedbStore>::open(dirs.0.path(), author(1)).unwrap();
        let (member, _) = Library::<RedbStore>::open(dirs.1.path(), author(2)).unwrap();
        let ledger = leader.found("Counter", "", counter()).unwrap();
        let (id, counter) = (ledger.id, ledger.config().programs[0].id);
        for _ in 0..3 {
            ledger
                .env()
                .add(&counter, "k".into(), vec![], None)
                .unwrap();
        }
        assert!(member.join(ledger.chain(), Modules::new()).is_err());
        let joined = member
            .join(ledger.chain(), (*ledger.modules()).clone())
            .unwrap();
        assert!(
            member
                .join(ledger.chain(), (*ledger.modules()).clone())
                .is_err()
        );
        // only the leader changes it
        assert!(member.reconfigure(&id, |_| {}, Modules::new()).is_err());

        // a second program, which rejects every entry
        let strict = COUNTER_WAT.replace("(i32.const 100)", "(i32.const 1)");
        let (second, report) = leader
            .add_program(&id, "Strict", strict.clone().into_bytes())
            .unwrap();
        assert_eq!(report.failed.len(), 3);
        assert_eq!(ledger.modules().len(), 2);

        // the member needs its module to follow
        assert_eq!(
            member.missing_modules(&id, &ledger.config()),
            vec![ModuleHash::of(strict.as_bytes())]
        );
        assert!(member.follow(&id, ledger.chain(), Modules::new()).is_err());
        assert!(joined.config().programs.len() == 1);
        let module = ModuleHash::of(strict.as_bytes());
        let new = Modules::from([(module, ledger.modules()[&module].clone())]);
        assert!(member.follow(&id, ledger.chain(), new).unwrap().is_some());
        assert_eq!(joined.info(), ledger.info());

        // the counter runs the strict module too: one module is left, and its file
        leader
            .update_program(&id, &counter, strict.clone().into_bytes())
            .unwrap();
        assert_eq!(ledger.modules().len(), 1);
        let files = std::fs::read_dir(dirs.0.path().join(id.to_hex())).unwrap();
        assert_eq!(files.count(), 2);
        assert!(leader.remove_program(&id, &second).is_ok());
        assert!(leader.remove_program(&id, &counter).is_err());
        assert!(member.missing_modules(&id, &ledger.config()).is_empty());
        member.follow(&id, ledger.chain(), Modules::new()).unwrap();
        drop((joined, member));

        // and keeps it
        let (member, problems) = Library::<RedbStore>::open(dirs.1.path(), author(2)).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        let joined = member.get(&id).unwrap();
        assert_eq!(joined.config().programs.len(), 1);
        assert_eq!(joined.modules().len(), 1);
    }
}
