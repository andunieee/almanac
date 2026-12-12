//! A model writing a module of a ledger the peer leads, or the state module of a new ledger, and
//! the module put in place once it's saved: the ledger founded, or its config changed. The
//! source of each module written is kept, for the next change to start from.

use crate::{
    LedgerStore,
    agent::Event,
    forms,
    llm::{Client, Provider, Use},
    states, uis, views,
};
use rigatonn::{LedgerId, ModuleHash, Role};
use rigatonn_node::Library;
use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicU64},
};

/// What to write.
#[derive(Clone, Debug, PartialEq)]
pub enum What {
    /// a new ledger, by this name, with the state module written
    Ledger(String),
    /// another state module for the ledger
    State,
    /// a UI of the ledger, by this name: a change to it if it has one, a new one otherwise
    Ui(String),
    /// the ledger's forms
    Forms,
    /// a view the ledger's config names, as a UI
    View(String),
}

impl What {
    /// The use whose model writes it.
    pub fn uses(&self) -> Use {
        match self {
            What::Ledger(_) | What::State => Use::States,
            What::Ui(_) | What::Forms => Use::Uis,
            What::View(_) => Use::Views,
        }
    }
}

/// The sources of the modules written here, by the hash of their module.
#[derive(Clone)]
pub struct Sources(pub PathBuf);

impl Sources {
    fn path(&self, hash: &ModuleHash) -> PathBuf {
        self.0.join(format!("{}.rs", hash.to_hex()))
    }

    pub fn keep(&self, wasm: &[u8], source: &str) -> Result<(), String> {
        std::fs::create_dir_all(&self.0).map_err(|e| e.to_string())?;
        std::fs::write(self.path(&ModuleHash::of(wasm)), source).map_err(|e| e.to_string())
    }

    pub fn get(&self, hash: &ModuleHash) -> Option<String> {
        std::fs::read_to_string(self.path(hash)).ok()
    }
}

/// Where to write it, and with what.
pub struct Writing<S: LedgerStore> {
    pub library: Arc<Library<S>>,
    /// what the peer goes by among a new ledger's members
    pub me: String,
    pub sources: Sources,
    pub provider: Provider,
    pub client: Arc<Client>,
    /// the wasm SDK modules are compiled with
    pub sdk: PathBuf,
}

/// Has the model write `what` for `ledger` (none for a new ledger), as `ask` says, telling
/// `events` how it goes. `changed` hears of the ledger it founded or whose config it changed,
/// for the peers to hear too.
pub async fn write<S: LedgerStore>(
    writing: Writing<S>,
    ledger: Option<LedgerId>,
    what: What,
    ask: String,
    changed: impl Fn(&LedgerId) + Send + Sync + 'static,
    events: impl Fn(Event) + Send + Sync,
) {
    let Writing {
        library,
        me,
        sources,
        provider,
        client,
        sdk,
    } = writing;
    let found = match (&what, ledger) {
        (What::Ledger(_), _) => None,
        (_, None) => return events(Event::Done(Err("Which ledger?".into()))),
        (_, Some(id)) => match library.get(&id) {
            Some(ledger) if ledger.env().leads() => Some(ledger),
            Some(_) => {
                let err = "Only its leader changes a ledger's modules.";
                return events(Event::Done(Err(err.into())));
            }
            None => return events(Event::Done(Err("That ledger isn't here.".into()))),
        },
    };
    let config = found.as_ref().map(|l| l.config());
    let kept = sources.clone();
    let source_of = move |hash: Option<ModuleHash>| hash.and_then(|h| kept.get(&h));
    let ask = ask.trim().to_string();
    if ask.is_empty() {
        return events(Event::Done(Err("Say what it's to do.".into())));
    }
    if let What::Ledger(name) = &what
        && name.trim().is_empty()
    {
        return events(Event::Done(Err("The new ledger needs a name.".into())));
    }
    match what {
        What::Ledger(name) => {
            let save = move |saved: states::Saved| {
                let ledger = library
                    .found(name.trim(), &me, saved.wasm.clone())
                    .map_err(|e| format!("Couldn't found a ledger with it: {e:#}"))?;
                sources.keep(&saved.wasm, &saved.source)?;
                changed(&ledger.id);
                Ok(format!("the ledger {}", ledger.name()))
            };
            let job = states::Job::<S> {
                ask,
                revise: None,
                ledger: None,
                fuel: Arc::new(AtomicU64::new(0)),
            };
            states::run(job, provider, client, sdk, save, events).await
        }
        What::State => {
            let ledger = found.expect("there's a ledger");
            let id = ledger.id;
            let save = move |saved: states::Saved| {
                let report = library
                    .update_state(&id, saved.wasm.clone())
                    .map_err(|e| format!("Couldn't run it: {e:#}"))?;
                sources.keep(&saved.wasm, &saved.source)?;
                changed(&id);
                Ok(match report.rejected.len() {
                    0 => "the ledger's new state module".to_string(),
                    n => format!("the ledger's new state module, which rejects {n} of its entries"),
                })
            };
            let job = states::Job {
                ask,
                revise: source_of(config.map(|c| c.state)),
                ledger: Some(ledger),
                fuel: Arc::new(AtomicU64::new(0)),
            };
            states::run(job, provider, client, sdk, save, events).await
        }
        What::Ui(name) => {
            let ledger = found.expect("there's a ledger");
            let id = ledger.id;
            let name = name.trim().to_string();
            let had = config.and_then(|c| c.ui(&name).map(|m| m.module));
            let revise = source_of(had).map(|source| (name.clone(), source));
            let save = move |saved: uis::Saved| {
                let name = if name.is_empty() {
                    saved.name
                } else {
                    name.clone()
                };
                library
                    .set_module(&id, &Role::Ui(name.clone()), Some(saved.wasm.clone()))
                    .map_err(|e| format!("Couldn't add it: {e:#}"))?;
                sources.keep(&saved.wasm, &saved.source)?;
                changed(&id);
                Ok(format!("the UI {name}"))
            };
            let job = uis::Job {
                ask,
                ledger,
                revise,
            };
            uis::run(job, provider, client, sdk, save, events).await
        }
        What::Forms => {
            let ledger = found.expect("there's a ledger");
            let id = ledger.id;
            let config = config.expect("there's a config");
            let job = forms::Job {
                ask,
                revise: source_of(config.forms),
                state_source: source_of(Some(config.state)),
                ledger,
            };
            let save = move |saved: forms::Saved| {
                library
                    .set_module(&id, &Role::Forms, Some(saved.wasm.clone()))
                    .map_err(|e| format!("Couldn't add them: {e:#}"))?;
                sources.keep(&saved.wasm, &saved.source)?;
                changed(&id);
                Ok("the ledger's forms".to_string())
            };
            forms::run(job, provider, client, sdk, save, events).await
        }
        What::View(name) => {
            let ledger = found.expect("there's a ledger");
            let id = ledger.id;
            let name = name.trim().to_string();
            if name.is_empty() {
                return events(Event::Done(Err("The view needs a name.".into())));
            }
            let had = config.and_then(|c| c.view(&name).map(|m| m.module));
            let revise = source_of(had).map(|source| (name.clone(), source));
            let job = views::Job {
                ask,
                ledger,
                revise,
                id: name.clone(),
            };
            let save = move |saved: views::Saved| {
                library
                    .set_module(&id, &Role::View(name.clone()), Some(saved.wasm.clone()))
                    .map_err(|e| format!("Couldn't add it: {e:#}"))?;
                sources.keep(&saved.wasm, &saved.source)?;
                changed(&id);
                Ok(())
            };
            views::run(job, provider, client, sdk, save, events).await
        }
    }
}
