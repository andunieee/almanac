//! A model writing modules for the ledgers this device leads, or a new ledger's state module, with
//! the model picked for each (see [`crate::ai`]): `rigatonn_write` does the work, on a thread of
//! its own, and this keeps what it went through for the UI. Modules are compiled with a Rust
//! toolchain and a wasm SDK (`just wasm-sdk`), which only desktops have: the SDK is the one
//! `RIGATONN_WASM_SDK` says, or `wasm-sdk` in the app's data. The desktop app embeds one, so it
//! needs neither. The sources written are kept in `sources`, for the next change to start from.

use crate::{AppError, RigatonnApp, Shared, failed};
use rigatonn_node::library::lock;
use std::path::{Path, PathBuf};

/// What a model writing a module is doing, or did last.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WritingView {
    /// this device can write modules: why not, if it can't
    pub unavailable: Option<String>,
    /// a model is at it
    pub busy: bool,
    /// what it said, and the tools it used (`step`), in order
    pub log: Vec<WritingLine>,
    /// what it made, or why it didn't, once it's done
    pub result: Option<Result<String, String>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WritingLine {
    /// a tool it used, rather than something it said
    pub step: bool,
    pub text: String,
}

/// The wasm SDK modules are compiled with.
fn sdk(data_dir: &Path) -> PathBuf {
    std::env::var_os("RIGATONN_WASM_SDK")
        .map(PathBuf::from)
        .unwrap_or_else(|| data_dir.join("wasm-sdk"))
}

/// Whether there's an SDK, or the app embeds one.
fn sdk_ready(sdk: &Path) -> bool {
    #[cfg(not(target_os = "android"))]
    {
        rigatonn_write::compile::available(sdk)
    }
    #[cfg(target_os = "android")]
    {
        sdk.join("externs").exists()
    }
}

/// Makes sure this desktop can compile modules, which it needs to run.
#[cfg(not(target_os = "android"))]
pub(crate) fn ensure(data_dir: &Path) -> Result<(), AppError> {
    let sdk = sdk(data_dir);
    if sdk_ready(&sdk) {
        return Ok(());
    }
    Err(failed(format!(
        "The app needs a wasm SDK to compile modules, and there's none in {}: build one with \
         `just wasm-sdk`, or say where it is in RIGATONN_WASM_SDK.",
        sdk.display()
    )))
}

impl Shared {
    /// Why this device can't write modules, if it can't.
    fn unavailable(&self) -> Option<String> {
        if !crate::ai::does(rigatonn_llm::Use::States) {
            return Some("Modules are written on desktops, which compile them.".into());
        }
        let sdk = sdk(&self.data_dir);
        (!sdk_ready(&sdk)).then(|| {
            format!(
                "Writing modules takes a wasm SDK, which `just wasm-sdk` builds: put it in {}, or \
                 say where it is in RIGATONN_WASM_SDK.",
                sdk.display()
            )
        })
    }
}

impl RigatonnApp {
    /// What a model writing a module is doing, or did last.
    pub fn writing(&self) -> WritingView {
        WritingView {
            unavailable: self.shared.unavailable(),
            ..lock(&self.shared.writing).clone()
        }
    }

    /// Has a model write `what` (`ledger` for a new ledger called `name`, `state`, `ui` or `view`
    /// called `name`, or `forms`) for the ledger `ledger` this device leads, as `ask` says. It
    /// works away from the caller, telling the UI how it goes (see [`Self::writing`]).
    pub fn write_module(
        &self,
        ledger: String,
        what: String,
        name: String,
        ask: String,
    ) -> Result<(), AppError> {
        if let Some(why) = self.shared.unavailable() {
            return Err(failed(why));
        }
        desktop::write(&self.shared, ledger, what, name, ask)
    }
}

#[cfg(target_os = "android")]
mod desktop {
    use super::*;

    pub fn write(
        _: &std::sync::Arc<Shared>,
        _: String,
        _: String,
        _: String,
        _: String,
    ) -> Result<(), AppError> {
        Err(failed("Modules are written on desktops."))
    }
}

#[cfg(not(target_os = "android"))]
mod desktop {
    use super::*;
    use rigatonn_llm::Use;
    use rigatonn_node::net;
    use rigatonn_write::{
        agent::Event,
        ledger::{self, Sources, What, Writing},
    };
    use std::sync::Arc;

    pub fn write(
        shared: &Arc<Shared>,
        ledger: String,
        what: String,
        name: String,
        ask: String,
    ) -> Result<(), AppError> {
        let what = match what.as_str() {
            "ledger" => What::Ledger(name),
            "state" => What::State,
            "ui" => What::Ui(name),
            "forms" => What::Forms,
            "view" => What::View(name),
            _ => return Err(failed("There's no such module.")),
        };
        let ledger = match what {
            What::Ledger(_) => None,
            _ => Some(crate::parse_ledger(&ledger)?),
        };
        let uses: Use = what.uses();
        let provider = shared.provider_for(uses).ok_or_else(|| {
            failed(format!(
                "Pick a model for {} in the settings first.",
                uses.label().to_lowercase()
            ))
        })?;
        {
            let mut writing = lock(&shared.writing);
            if writing.busy {
                return Err(failed("A model is writing one already."));
            }
            *writing = WritingView {
                busy: true,
                ..WritingView::default()
            };
        }
        shared.listener.changed();
        let writing = Writing {
            library: shared.library.clone(),
            me: lock(&shared.name).clone(),
            sources: Sources(shared.data_dir.join("sources")),
            provider,
            client: shared.llm.clone(),
            sdk: sdk(&shared.data_dir),
        };
        let founds = matches!(what, What::Ledger(_));
        let (changes, hears) = (shared.clone(), shared.clone());
        let changed = move |id: &rigatonn::LedgerId| {
            if founds {
                changes.cmd(net::Cmd::LedgersChanged).ok();
                changes.select(changes.library.get(id), None);
            } else {
                changes.changed_config(id);
            }
        };
        let events = move |event: Event| {
            let mut writing = lock(&hears.writing);
            match event {
                Event::Said(text) => writing.log.push(WritingLine { step: false, text }),
                Event::Step(text) => writing.log.push(WritingLine { step: true, text }),
                Event::Used(_) => return,
                Event::Done(result) => {
                    writing.busy = false;
                    writing.result = Some(result);
                }
            }
            drop(writing);
            hears.listener.changed();
        };
        let started = std::thread::Builder::new()
            .name("writing".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build();
                match runtime {
                    Ok(runtime) => {
                        runtime.block_on(ledger::write(writing, ledger, what, ask, changed, events))
                    }
                    Err(err) => events(Event::Done(Err(format!("Couldn't start: {err}")))),
                }
            });
        if let Err(err) = started {
            lock(&shared.writing).busy = false;
            return Err(failed(format!("Couldn't start: {err}")));
        }
        Ok(())
    }
}
