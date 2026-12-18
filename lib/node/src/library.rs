//! The ledgers a peer holds, the same way on every peer (apps and servers). Each is known by its
//! id, and has its own entries, states and config: they're independent of each other. A ledger
//! is founded here (this peer leads it) or joined from a member that has it, and its config is
//! changed by its leaders, here, or followed from peers that have another (see
//! [`almanac::supersedes`]).
//!
//! On disk, `<dir>/<id>/` holds the store (`store/`) and what the config names by hash, its
//! modules' WASM and its sources (`files/<hash>`). `<dir>/invites.json` has the nonces of the
//! invites the ledgers led here made that weren't used yet.

use crate::net::LedgerInfo;
use crate::session::SharedEnv;
use almanac::{
    ApplyReport, Author, Config, LedgerId, Lineage, Member, MemberRole, ModuleHash, Modules,
    Opening, Role, RunEnvironment, Store,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

pub struct Ledger<S: Store + 'static> {
    pub id: LedgerId,
    /// what its config names by hash (its modules' WASM, and its sources), which members get
    /// from each other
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

    /// Every config it had, which prove the one in effect is its leaders'.
    pub fn lineage(&self) -> Lineage {
        self.env().lineage().clone()
    }

    pub fn name(&self) -> String {
        let name = self.env().config().name.clone();
        if name.is_empty() {
            self.id.short()
        } else {
            name
        }
    }

    /// What its config names by hash: its modules' WASM, and its sources.
    pub fn modules(&self) -> Arc<Modules> {
        lock(&self.modules).clone()
    }

    pub fn info(&self) -> LedgerInfo {
        let config = self.config();
        LedgerInfo {
            id: self.id,
            name: self.name(),
            version: config.version,
            head: self.env().lineage().latest().hash(),
            size: self.modules().values().map(|w| w.len() as u64).sum(),
        }
    }
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

const INVITES: &str = "invites.json";

#[derive(serde::Serialize, serde::Deserialize)]
struct Pending {
    ledger: LedgerId,
    nonce: [u8; 16],
}

pub struct Library<S: Store + 'static> {
    dir: PathBuf,
    invites: Mutex<()>,
    /// who makes and signs the versions made here, and the configs of the ledgers it leads
    author: Author,
    ledgers: Mutex<BTreeMap<LedgerId, Arc<Ledger<S>>>>,
}

impl<S: Store + Send + 'static> Library<S> {
    /// Opens the ledgers under `dir`. Those that can't be opened are left out, and reported.
    pub fn open(dir: &Path, author: Author) -> anyhow::Result<(Library<S>, Vec<String>)> {
        Self::open_saying(dir, author, &|_, _| {})
    }

    /// Opens the ledgers as [`Self::open`] does, telling `said` what it's doing with each, by
    /// its name.
    pub fn open_saying(
        dir: &Path,
        author: Author,
        said: &dyn Fn(&str, Opening),
    ) -> anyhow::Result<(Library<S>, Vec<String>)> {
        std::fs::create_dir_all(dir)?;
        let library = Library {
            dir: dir.to_path_buf(),
            invites: Mutex::default(),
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
            match library.load(&path, said) {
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

    /// The nonce of a new invite to a ledger this peer leads, or is an admin of.
    pub fn invite(&self, id: &LedgerId) -> anyhow::Result<[u8; 16]> {
        let ledger = self.ledger(id)?;
        anyhow::ensure!(
            matches!(
                ledger.env().role(),
                Some(MemberRole::Leader | MemberRole::Admin)
            ),
            "only its leaders and admins invite to a ledger"
        );
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
        let _guard = lock(&self.invites);
        let mut pending = self.pending()?;
        pending.push(Pending { ledger: *id, nonce });
        self.keep_pending(&pending)?;
        Ok(nonce)
    }

    /// Uses up an invite: `key` becomes a member, called `name`.
    pub fn redeem(
        &self,
        id: &LedgerId,
        nonce: &[u8; 16],
        key: [u8; 32],
        name: &str,
    ) -> anyhow::Result<()> {
        let _guard = lock(&self.invites);
        let mut pending = self.pending()?;
        let before = pending.len();
        pending.retain(|p| p.ledger != *id || p.nonce != *nonce);
        anyhow::ensure!(pending.len() < before, "that invite isn't valid");
        if !self.ledger(id)?.config().is_member(&key) {
            let name = name.trim().to_string();
            let member = Member {
                key,
                name,
                role: MemberRole::Member,
            };
            self.reconfigure(id, |c| c.members.push(member), Modules::new())?;
        }
        self.keep_pending(&pending)
    }

    fn pending(&self) -> anyhow::Result<Vec<Pending>> {
        match std::fs::read(self.dir.join(INVITES)) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(err) => Err(err.into()),
        }
    }

    fn keep_pending(&self, pending: &[Pending]) -> anyhow::Result<()> {
        let tmp = self.dir.join(format!("{INVITES}.tmp"));
        std::fs::write(&tmp, serde_json::to_vec(pending)?)?;
        std::fs::rename(&tmp, self.dir.join(INVITES))?;
        Ok(())
    }

    fn load(&self, dir: &Path, said: &dyn Fn(&str, Opening)) -> anyhow::Result<Ledger<S>> {
        let store = dir.join("store");
        let config = RunEnvironment::<S>::config_in(&store)?
            .ok_or_else(|| anyhow::anyhow!("there's no ledger in it"))?;
        let name = match config.name.as_str() {
            "" => config.ledger.short(),
            name => name.to_string(),
        };
        let mut modules = Modules::new();
        for module in config.modules() {
            modules.insert(module, std::fs::read(file_path(dir, &module))?);
        }
        let said = |step| said(&name, step);
        let env = RunEnvironment::open_saying(&store, &modules, self.author.clone(), &said)?;
        Ok(Ledger {
            id: env.ledger_id(),
            modules: Mutex::new(Arc::new(modules)),
            env: Arc::new(Mutex::new(env)),
        })
    }

    fn ledger_dir(&self, id: &LedgerId) -> PathBuf {
        self.dir.join(id.to_hex())
    }

    /// Founds a new ledger, which this peer leads (as a member called `me`), running the
    /// state module `wasm`. Fails if it isn't a valid state module.
    pub fn found(&self, name: &str, me: &str, wasm: Vec<u8>) -> anyhow::Result<Arc<Ledger<S>>> {
        self.found_with(name, me, wasm, Modules::new(), |_| {})
    }

    /// Founds a new ledger as [`Self::found`] does, its first config changed by `change` before
    /// it's signed: to name other modules (whose WASM `modules` has), or keep their sources.
    pub fn found_with(
        &self,
        name: &str,
        me: &str,
        wasm: Vec<u8>,
        mut modules: Modules,
        change: impl FnOnce(&mut Config),
    ) -> anyhow::Result<Arc<Ledger<S>>> {
        let founder = Member {
            key: self.author.public(),
            name: me.trim().to_string(),
            role: MemberRole::Leader,
        };
        let state = ModuleHash::of(&wasm);
        modules.insert(state, wasm);
        let mut first = Config::first(founder, name, state);
        change(&mut first);
        first.check().map_err(anyhow::Error::msg)?;
        self.join(Lineage::founded(self.author.sign_config(first)), modules)
    }

    /// Adds a ledger from a member that has it: its lineage, and what its config names.
    pub fn join(&self, lineage: Lineage, modules: Modules) -> anyhow::Result<Arc<Ledger<S>>> {
        let config = almanac::verify_lineage(&lineage)?;
        let id = config.ledger;
        anyhow::ensure!(!self.contains(&id), "the ledger is here already");
        let modules = keep_named(modules, config);
        let dir = self.ledger_dir(&id);
        std::fs::create_dir_all(dir.join("store"))?;
        let result = (|| {
            for wasm in modules.values() {
                write_file(&dir, wasm)?;
            }
            let env =
                RunEnvironment::join(&dir.join("store"), &modules, self.author.clone(), lineage)?;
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

    /// Changes a ledger's config, as one of its leaders (or an admin, adding and taking out
    /// members); `modules` has the WASM of the modules it names
    /// that aren't here yet. Rebuilds its state, reporting the entries rejected under it.
    pub fn reconfigure(
        &self,
        id: &LedgerId,
        change: impl FnOnce(&mut Config),
        modules: Modules,
    ) -> anyhow::Result<ApplyReport> {
        let ledger = self.ledger(id)?;
        let mut env = ledger.env();
        for wasm in modules.values() {
            write_file(&self.ledger_dir(id), wasm)?;
        }
        let report = env.reconfigure(change, &modules);
        let config = env.config().clone();
        drop(env);
        self.keep_modules(&ledger, modules, &config);
        Ok(report?)
    }

    /// Runs another build of a ledger's state module, as its leader: its state is rebuilt with it.
    pub fn update_state(&self, id: &LedgerId, wasm: Vec<u8>) -> anyhow::Result<ApplyReport> {
        let module = ModuleHash::of(&wasm);
        self.reconfigure(id, |c| c.state = module, Modules::from([(module, wasm)]))
    }

    /// Names the module `wasm` for `role` in a ledger, as its leader, in place of what was there,
    /// or takes what's there out. Every member runs it from then on (or keeps it, a report).
    pub fn set_module(
        &self,
        id: &LedgerId,
        role: &Role,
        wasm: Option<Vec<u8>>,
    ) -> anyhow::Result<ApplyReport> {
        let module = wasm.as_deref().map(ModuleHash::of);
        let modules = wasm.map_or_else(Modules::new, |wasm| {
            Modules::from([(ModuleHash::of(&wasm), wasm)])
        });
        self.reconfigure(id, |c| c.set_module(role, module), modules)
    }

    /// The modules `config` names that `id` doesn't have.
    pub fn missing_modules(&self, id: &LedgerId, config: &Config) -> Vec<ModuleHash> {
        let here = self.get(id).map(|ledger| ledger.modules());
        config
            .modules()
            .into_iter()
            .filter(|m| !here.as_ref().is_some_and(|here| here.contains_key(m)))
            .collect()
    }

    /// Follows a ledger's configs from a peer, with what they name that isn't here yet, if
    /// they're the ones to keep (see [`almanac::supersedes`]). Returns `None` if they aren't.
    pub fn follow(
        &self,
        id: &LedgerId,
        lineage: Lineage,
        modules: Modules,
    ) -> anyhow::Result<Option<ApplyReport>> {
        let ledger = self.ledger(id)?;
        let mut env = ledger.env();
        for wasm in modules.values() {
            write_file(&self.ledger_dir(id), wasm)?;
        }
        let report = env.follow(lineage, &modules);
        let config = env.config().clone();
        drop(env);
        self.keep_modules(&ledger, modules, &config);
        Ok(report?)
    }

    /// Keeps what `config` names, `new` ones among it, and drops the rest, files included.
    fn keep_modules(&self, ledger: &Ledger<S>, new: Modules, config: &Config) {
        let mut modules = (*ledger.modules()).clone();
        modules.extend(new);
        let modules = keep_named(modules, config);
        let dir = self.ledger_dir(&ledger.id);
        let keep: Vec<PathBuf> = modules.keys().map(|m| file_path(&dir, m)).collect();
        *lock(&ledger.modules) = Arc::new(modules);
        let Ok(files) = std::fs::read_dir(dir.join(FILES)) else {
            return;
        };
        for file in files.flatten() {
            let path = file.path();
            if !keep.contains(&path) {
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

/// The modules of `modules` that `config` names.
fn keep_named(mut modules: Modules, config: &Config) -> Modules {
    let named = config.modules();
    modules.retain(|m, _| named.contains(m));
    modules
}

/// Where a ledger's directory keeps what its config names by hash.
const FILES: &str = "files";

fn file_path(dir: &Path, hash: &ModuleHash) -> PathBuf {
    dir.join(FILES).join(hash.to_hex())
}

/// Writes what a config names by hash atomically, so a crash never leaves a truncated one
/// behind.
fn write_file(dir: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let path = file_path(dir, &ModuleHash::of(bytes));
    std::fs::create_dir_all(dir.join(FILES))?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use almanac::{RedbStore, testing::COUNTER_WAT};

    fn author(n: u8) -> Author {
        Author::from_secret([n; 32])
    }

    fn counter() -> Vec<u8> {
        COUNTER_WAT.as_bytes().to_vec()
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
        assert!(library.found("x", "", b"not wasm".to_vec()).is_err());

        a.env().add("k".into(), vec![], None).unwrap();
        assert_eq!(a.env().state_json("c").unwrap(), 1);
        assert_eq!(b.env().state_json("c").unwrap(), serde_json::Value::Null);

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
        let ledger = leader.found("Counter", "", counter()).unwrap();
        let id = ledger.id;
        for _ in 0..3 {
            ledger.env().add("k".into(), vec![], None).unwrap();
        }
        assert!(member.join(ledger.lineage(), Modules::new()).is_err());
        let joined = member
            .join(ledger.lineage(), (*ledger.modules()).clone())
            .unwrap();
        assert!(
            member
                .join(ledger.lineage(), (*ledger.modules()).clone())
                .is_err()
        );
        // only the leader changes it
        assert!(member.reconfigure(&id, |_| {}, Modules::new()).is_err());

        // another build, which rejects every entry: only its module is left, and its file
        let strict = COUNTER_WAT.replace("(i32.const 100)", "(i32.const 1)");
        let report = leader
            .update_state(&id, strict.clone().into_bytes())
            .unwrap();
        assert_eq!(report.failed.len(), 3);
        assert_eq!(ledger.modules().len(), 1);
        let files = std::fs::read_dir(dirs.0.path().join(id.to_hex())).unwrap();
        assert_eq!(files.count(), 2);

        // the member needs its module to follow
        let module = ModuleHash::of(strict.as_bytes());
        assert_eq!(member.missing_modules(&id, &ledger.config()), vec![module]);
        assert!(
            member
                .follow(&id, ledger.lineage(), Modules::new())
                .is_err()
        );
        let new = Modules::from([(module, ledger.modules()[&module].clone())]);
        assert!(member.follow(&id, ledger.lineage(), new).unwrap().is_some());
        assert!(member.missing_modules(&id, &ledger.config()).is_empty());
        assert_eq!(joined.info(), ledger.info());
        drop((joined, member));

        // and keeps it
        let (member, problems) = Library::<RedbStore>::open(dirs.1.path(), author(2)).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        let joined = member.get(&id).unwrap();
        assert_eq!(joined.config().state, module);
        assert_eq!(joined.modules().len(), 1);
    }
}
