//! Ledgers' UIs: modules the config names (see [`crate::Config::uis`]), each a
//! [hypereffect](https://andunieee.github.io/hypereffect/) server of the ledger's state, with
//! the host the transport between it and a renderer.
//!
//! A UI exports `memory`, `malloc`, `init` and these handlers:
//!
//! - `ui_hello(ptr, len)`, called with the renderer's hello signals as JSON when a session
//!   starts: the UI sends its signals and elements then;
//! - `ui_action(ptr, len)`, called with a hypereffect [`Action`] as JSON when the user does
//!   something with an action handler;
//! - `ui_state_changed()`, called whenever the state may have changed, batched;
//! - `ui_entry(ptr, len)`, called with an [`EntryResult`] as JSON to report what became of an
//!   entry the UI asked for.
//!
//! The UI owns the buffers, which the host allocated with its `malloc`. The handlers answer by
//! calling `ui_send(ptr, len)` with hypereffect server messages, as lines, and
//! `ui_add_entry(ptr, len)` with an [`EntryRequest`] as JSON, as many times as they like. They
//! can read the state, but not change it: only entries do that, and those are added (if the
//! state module takes them) once the handler returns. A session is one long-lived instance, so the
//! UI can keep view state (a cart, the selected tab) in its memory between calls.
//!
//! The ledger's forms (see [`rigatonn_common::form`], [`crate::Config::forms`]) run in a session
//! of their own, from [`RunEnvironment::form_session`], in the same way.

use crate::run::{Compiled, RunEnvironment, RunError, give_rows, guest_bytes, stored_state};
use crate::store::Store;
use hypereffect::{Action, LineBuffer, Map, ServerMessage, Value};
use rigatonn_common::form::{self, FormSchema, SuggestRequest, Suggestion};
use rigatonn_common::rmp_json;
use rigatonn_common::ui::{EntryOutcome, EntryRequest, EntryResult, EntryValues};
use std::sync::Arc;
use wasmtime::{Caller, Instance, Linker, StoreLimits, StoreLimitsBuilder};

pub const HELLO_EXPORT: &str = "ui_hello";
/// What a UI exports, besides its other handlers.
pub(crate) const UI_EXPORTS: &[&str] = &["memory", "malloc", "init", HELLO_EXPORT];
/// What forms export, besides `form_suggest`.
pub(crate) const FORMS_EXPORTS: &[&str] = &["memory", "malloc", "init", form::SCHEMA_EXPORT];
pub const ACTION_EXPORT: &str = "ui_action";
pub const STATE_CHANGED_EXPORT: &str = "ui_state_changed";
pub const ENTRY_EXPORT: &str = "ui_entry";

/// A running instance of a UI's handlers, or the forms'.
pub struct UiSession<S: Store + 'static> {
    store: wasmtime::Store<UiData<S>>,
    instance: Instance,
    pub fuel_per_call: u64,
    /// set once the instance trapped: its memory can't be trusted anymore
    dead: bool,
}

struct UiData<S> {
    db: Arc<S>,
    output: UiOutput,
    /// set when a host function failed for reasons that aren't the module's fault
    host_error: Option<String>,
    limits: StoreLimits,
}

/// What a handler call produced.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct UiOutput {
    /// for the renderer
    pub messages: Vec<ServerMessage>,
    /// entries the UI asked for
    pub entries: Vec<EntryRequest>,
    /// what the module reported with `return_err` (or `return_skip`), and what it sent that
    /// wasn't valid
    pub errors: Vec<String>,
    /// what form handlers answered with `form_reply`
    pub replies: Vec<Vec<u8>>,
}

#[derive(thiserror::Error, Debug)]
pub enum UiError {
    /// the instance trapped (it panicked, ran out of fuel or memory, or broke a rule like
    /// writing to the state); start a new session, and drop what the renderer has of this one
    #[error("the UI crashed: {0:#}")]
    Crashed(wasmtime::Error),

    #[error("the UI crashed earlier; start a new session")]
    Dead,

    #[error(transparent)]
    Run(#[from] RunError),
}

impl<S: Store + 'static> RunEnvironment<S> {
    /// The names of the ledger's UIs, in its config's order.
    pub fn uis(&self) -> Vec<String> {
        self.uis.iter().map(|(name, _)| name.clone()).collect()
    }

    /// Starts an instance of the UI called `name`. `None` if the ledger has no such UI. Say
    /// [`UiSession::hello`] to it next.
    pub fn ui_session(&self, name: &str) -> Result<Option<UiSession<S>>, RunError> {
        match self.uis.iter().find(|(n, _)| n == name) {
            Some((_, ui)) => self.session(ui).map(Some),
            None => Ok(None),
        }
    }

    /// Starts an instance of the ledger's forms, to call [`UiSession::form_schema`] and
    /// [`UiSession::form_suggest`] on. `None` if it has none.
    pub fn form_session(&self) -> Result<Option<UiSession<S>>, RunError> {
        self.forms
            .as_ref()
            .map(|forms| self.session(forms))
            .transpose()
    }

    /// Starts an instance of `wasm` as a UI of the ledger (or as its forms, for
    /// [`Role::Forms`]) that its config doesn't name, to try it out: it reads the ledger's state
    /// as the others do. What becomes of the entries it asks for is up to the caller, which can
    /// leave them out of the ledger (by not settling its output).
    pub fn try_session(&self, wasm: &[u8], role: &crate::Role) -> Result<UiSession<S>, RunError> {
        let (what, exports) = match role {
            crate::Role::Forms => ("the forms", FORMS_EXPORTS),
            crate::Role::Ui(_) | crate::Role::View(_) => ("the UI", UI_EXPORTS),
        };
        let module = wasmtime::Module::new(&self.engine, wasm).map_err(RunError::Wasm)?;
        let has: Vec<&str> = module.exports().map(|e| e.name()).collect();
        if let Some(missing) = exports.iter().find(|name| !has.contains(*name)) {
            return Err(RunError::BadWasm(format!(
                "{what} doesn't export '{missing}'"
            )));
        }
        self.session(&Compiled {
            hash: crate::ModuleHash::of(wasm),
            module,
        })
    }

    /// An instance of `module` to call handlers of.
    fn session(&self, module: &Compiled) -> Result<UiSession<S>, RunError> {
        let mut store = wasmtime::Store::new(
            &self.engine,
            UiData {
                db: self.db.clone(),
                output: UiOutput::default(),
                host_error: None,
                limits: StoreLimitsBuilder::new()
                    .memory_size(crate::DEFAULT_MAX_MEMORY)
                    .build(),
            },
        );
        store.limiter(|data| &mut data.limits);
        store
            .set_fuel(self.fuel_per_entry)
            .map_err(RunError::Wasm)?;
        let linker = ui_linker::<S>(&self.engine)?;
        let instance = linker
            .instantiate(&mut store, &module.module)
            .map_err(RunError::Wasm)?;
        instance
            .get_typed_func::<(), ()>(&mut store, "init")
            .and_then(|init| init.call(&mut store, ()))
            .map_err(RunError::Wasm)?;
        Ok(UiSession {
            store,
            instance,
            fuel_per_call: self.fuel_per_entry,
            dead: false,
        })
    }

    /// Adds an entry a UI asked for. Rejections by the state module, and its being
    /// halted, are an outcome, not an error.
    pub fn add_requested(&mut self, request: &EntryRequest) -> Result<EntryOutcome, RunError> {
        let values = entry_values(&request.values);
        match self.add_with_report(request.kind.clone(), values, request.when, request.until) {
            Ok((entry, _)) => Ok(EntryOutcome::Id(entry.id.to_string())),
            Err(RunError::Rejected(reason)) => Ok(EntryOutcome::Error(reason)),
            Err(err @ (RunError::EndsBeforeItStarts { .. } | RunError::Halted { .. })) => {
                Ok(EntryOutcome::Error(err.to_string()))
            }
            Err(err) => Err(err),
        }
    }
}

/// Entry values from the JSON the UI works with.
pub fn entry_values(values: &EntryValues) -> Vec<(String, rmpv::Value)> {
    values
        .0
        .iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| (k.clone(), rmp_json::json_value_to_rmp_value(v)))
        .collect()
}

impl<S: Store + 'static> UiSession<S> {
    /// Starts a session with a renderer, which said hello with `signals`.
    pub fn hello(&mut self, signals: &Map<String, Value>) -> Result<UiOutput, UiError> {
        self.call_with_json(HELLO_EXPORT, signals)
    }

    /// Tells the UI what the user did.
    pub fn action(&mut self, action: &Action) -> Result<UiOutput, UiError> {
        self.call_with_json(ACTION_EXPORT, action)
    }

    /// Tells the UI the state may have changed.
    pub fn state_changed(&mut self) -> Result<UiOutput, UiError> {
        self.call(|instance, store| {
            match instance.get_typed_func::<(), ()>(&mut *store, STATE_CHANGED_EXPORT) {
                Ok(f) => f.call(&mut *store, ()),
                // the UI doesn't care
                Err(_) => Ok(()),
            }
        })
    }

    /// Tells the UI what became of an entry it asked for.
    pub fn entry(&mut self, result: &EntryResult) -> Result<UiOutput, UiError> {
        self.call_with_json(ENTRY_EXPORT, result)
    }

    /// The kinds of entries the state module takes, as the forms describe them.
    pub fn form_schema(&mut self) -> Result<FormSchema, UiError> {
        let output = self.call(|instance, store| {
            instance
                .get_typed_func::<(), ()>(&mut *store, form::SCHEMA_EXPORT)?
                .call(&mut *store, ())
        })?;
        reply(output)
    }

    /// Values to suggest for one being typed, best first; none if the forms don't
    /// suggest any.
    pub fn form_suggest(&mut self, request: &SuggestRequest) -> Result<Vec<Suggestion>, UiError> {
        if self
            .instance
            .get_export(&mut self.store, form::SUGGEST_EXPORT)
            .is_none()
        {
            return Ok(Vec::new());
        }
        reply(self.call_with_json(form::SUGGEST_EXPORT, request)?)
    }

    /// Plays out what a handler produced: messages go to `apply`, errors to `on_error`, and
    /// the entries the UI asked for are added, after which the UI is told how that
    /// went (which may produce more of everything). Returns whether any entry was added, in
    /// which case the state changed and the caller should call [`Self::state_changed`] (soon,
    /// or right away).
    pub fn settle(
        &mut self,
        env: &mut RunEnvironment<S>,
        output: UiOutput,
        apply: &mut dyn FnMut(ServerMessage),
        on_error: &mut dyn FnMut(String),
    ) -> Result<bool, UiError> {
        let mut added = false;
        let mut output = output;
        loop {
            output.errors.into_iter().for_each(&mut *on_error);
            output.messages.into_iter().for_each(&mut *apply);
            if output.entries.is_empty() {
                return Ok(added);
            }
            let mut next = UiOutput::default();
            for request in output.entries {
                let outcome = env.add_requested(&request)?;
                added |= matches!(outcome, EntryOutcome::Id(_));
                let answer = self.entry(&EntryResult {
                    kind: request.kind,
                    outcome,
                })?;
                next.messages.extend(answer.messages);
                next.entries.extend(answer.entries);
                next.errors.extend(answer.errors);
            }
            output = next;
        }
    }

    /// Runs a handler that takes JSON, if the module has it.
    fn call_with_json(
        &mut self,
        export: &str,
        value: &impl serde::Serialize,
    ) -> Result<UiOutput, UiError> {
        if self.instance.get_export(&mut self.store, export).is_none() {
            return Ok(UiOutput {
                errors: vec![format!("the module has no {export}")],
                ..Default::default()
            });
        }
        let json = serde_json::to_vec(value).map_err(|e| RunError::Store(e.into()))?;
        self.call(|instance, store| {
            let ptr = give_guest_from_instance(instance, &mut *store, &json)?;
            instance
                .get_typed_func::<(i32, i32), ()>(&mut *store, export)?
                .call(&mut *store, (ptr, json.len() as i32))
        })
    }

    /// Runs a handler and collects what it produced.
    fn call(
        &mut self,
        f: impl FnOnce(&Instance, &mut wasmtime::Store<UiData<S>>) -> wasmtime::Result<()>,
    ) -> Result<UiOutput, UiError> {
        if self.dead {
            return Err(UiError::Dead);
        }
        self.store
            .set_fuel(self.fuel_per_call)
            .map_err(RunError::Wasm)?;
        let result = f(&self.instance, &mut self.store);
        let data = self.store.data_mut();
        let output = std::mem::take(&mut data.output);
        if let Some(err) = data.host_error.take() {
            self.dead = true;
            return Err(RunError::Store(anyhow::anyhow!(err)).into());
        }
        match result {
            Ok(()) => Ok(output),
            Err(err) => {
                self.dead = true;
                Err(UiError::Crashed(err))
            }
        }
    }
}

/// The answer of a form handler, as JSON: the last reply, if it gave one.
fn reply<T: serde::de::DeserializeOwned>(output: UiOutput) -> Result<T, UiError> {
    let bytes = output.replies.last().ok_or_else(|| {
        let why = output.errors.join("; ");
        RunError::BadWasm(format!("the module didn't answer: {why}"))
    })?;
    serde_json::from_slice(bytes)
        .map_err(|e| RunError::BadWasm(format!("the module's answer isn't valid: {e}")).into())
}

/// Copies `bytes` into a buffer allocated with the guest's `malloc`, from outside a host call.
fn give_guest_from_instance<T>(
    instance: &Instance,
    store: &mut wasmtime::Store<T>,
    bytes: &[u8],
) -> wasmtime::Result<i32> {
    let malloc = instance.get_typed_func::<i32, i32>(&mut *store, "malloc")?;
    let ptr = malloc.call(&mut *store, bytes.len() as i32)?;
    let memory = instance
        .get_memory(&mut *store, "memory")
        .ok_or_else(|| wasmtime::Error::msg("wasm doesn't export 'memory'"))?;
    memory.write(&mut *store, ptr as u32 as usize, bytes)?;
    Ok(ptr)
}

fn ui_linker<S: Store + 'static>(engine: &wasmtime::Engine) -> Result<Linker<UiData<S>>, RunError> {
    let mut linker = Linker::new(engine);
    linker
        .func_wrap(
            "env",
            "state_get_internal",
            |mut caller: Caller<'_, UiData<S>>, ptr: i32, len: i32| -> wasmtime::Result<i32> {
                let prefix = guest_bytes(&mut caller, ptr, len)?;
                let rows = (|| {
                    let data = caller.data();
                    let rows = stored_state(&data.db.read()?, &prefix)?;
                    Ok::<_, anyhow::Error>(
                        rows.into_iter()
                            .map(|(mut key, value)| {
                                key.drain(..prefix.len());
                                (key, value)
                            })
                            .collect::<Vec<_>>(),
                    )
                })();
                match rows {
                    Ok(rows) => give_rows(&mut caller, &rows),
                    Err(err) => {
                        let msg = format!("{err:#}");
                        caller.data_mut().host_error = Some(msg.clone());
                        Err(wasmtime::Error::msg(msg))
                    }
                }
            },
        )
        .map_err(RunError::Linking)?
        .func_wrap(
            "env",
            "state_modify_internal",
            |_: Caller<'_, UiData<S>>,
             _: i32,
             _: i32,
             _: i32,
             _: i32,
             _: i32|
             -> wasmtime::Result<i32> {
                Err(wasmtime::Error::msg(
                    "the state can't be changed from the UI handlers: add an entry instead",
                ))
            },
        )
        .map_err(RunError::Linking)?
        .func_wrap(
            "env",
            "print_from_buffer",
            |mut caller: Caller<'_, UiData<S>>, ptr: i32, len: i32| -> wasmtime::Result<()> {
                let bytes = guest_bytes(&mut caller, ptr, len)?;
                eprintln!("[wasm ui] {}", String::from_utf8_lossy(&bytes));
                Ok(())
            },
        )
        .map_err(RunError::Linking)?
        .func_wrap(
            "env",
            "return_err",
            |mut caller: Caller<'_, UiData<S>>, ptr: i32, len: i32| -> wasmtime::Result<()> {
                let bytes = guest_bytes(&mut caller, ptr, len)?;
                let err = String::from_utf8_lossy(&bytes).into_owned();
                caller.data_mut().output.errors.push(err);
                Ok(())
            },
        )
        .map_err(RunError::Linking)?
        // what `process` skips with: the same module runs here, so it's there too, and means
        // the same in a handler as `return_err`
        .func_wrap(
            "env",
            "return_skip",
            |mut caller: Caller<'_, UiData<S>>, ptr: i32, len: i32| -> wasmtime::Result<()> {
                let bytes = guest_bytes(&mut caller, ptr, len)?;
                let err = String::from_utf8_lossy(&bytes).into_owned();
                caller.data_mut().output.errors.push(err);
                Ok(())
            },
        )
        .map_err(RunError::Linking)?
        .func_wrap(
            "env",
            "ui_send",
            |mut caller: Caller<'_, UiData<S>>, ptr: i32, len: i32| -> wasmtime::Result<()> {
                let mut bytes = guest_bytes(&mut caller, ptr, len)?;
                // a last line without its line feed is still a whole message
                bytes.push(b'\n');
                let output = &mut caller.data_mut().output;
                for line in LineBuffer::new().push(&bytes) {
                    match ServerMessage::parse(&line) {
                        Ok(message) => output.messages.push(message),
                        Err(err) => output
                            .errors
                            .push(format!("invalid UI message ({err}): {line}")),
                    }
                }
                Ok(())
            },
        )
        .map_err(RunError::Linking)?
        .func_wrap(
            "env",
            "form_reply",
            |mut caller: Caller<'_, UiData<S>>, ptr: i32, len: i32| -> wasmtime::Result<()> {
                let bytes = guest_bytes(&mut caller, ptr, len)?;
                caller.data_mut().output.replies.push(bytes);
                Ok(())
            },
        )
        .map_err(RunError::Linking)?
        .func_wrap(
            "env",
            "ui_add_entry",
            |mut caller: Caller<'_, UiData<S>>, ptr: i32, len: i32| -> wasmtime::Result<()> {
                let bytes = guest_bytes(&mut caller, ptr, len)?;
                let output = &mut caller.data_mut().output;
                match serde_json::from_slice::<EntryRequest>(&bytes) {
                    Ok(request) => output.entries.push(request),
                    Err(err) => output.errors.push(format!(
                        "invalid entry request ({err}): {}",
                        String::from_utf8_lossy(&bytes)
                    )),
                }
                Ok(())
            },
        )
        .map_err(RunError::Linking)?;
    Ok(linker)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MemStore, RunError};

    /// A UI whose handlers send a fixed message; whose hello asks for an entry; whose action
    /// handler echoes the action back (which isn't a valid message), reports an error, and
    /// tries to change the state when the action is long. It's a state module too, whose `process`
    /// tries to send a message, so every entry is rejected.
    const UI_WAT: &str = r#"
(module
  (import "env" "state_modify_internal" (func $modify (param i32 i32 i32 i32 i32) (result i32)))
  (import "env" "ui_send" (func $send (param i32 i32)))
  (import "env" "ui_add_entry" (func $add (param i32 i32)))
  (import "env" "return_err" (func $err (param i32 i32)))
  (memory (export "memory") 2)
  (global $heap (mut i32) (i32.const 4096))
  (data (i32.const 0) "remove {\"id\":\"s\"}\n")
  (data (i32.const 64) "\81c")
  (data (i32.const 80) "\01\00\00\00\00\00\01\00\00\00\01")
  (data (i32.const 128) "oops")
  (data (i32.const 160) "{\"kind\":\"k\"}")
  (func (export "malloc") (param $size i32) (result i32)
    (local $p i32)
    (local.set $p (global.get $heap))
    (global.set $heap (i32.add (global.get $heap) (local.get $size)))
    (local.get $p))
  (func (export "init"))
  (func (export "process") (param $ptr i32) (param $len i32)
    (call $send (i32.const 0) (i32.const 18)))
  (func (export "ui_hello") (param $ptr i32) (param $len i32)
    (call $add (i32.const 160) (i32.const 12)))
  (func (export "ui_state_changed")
    (call $send (i32.const 0) (i32.const 18)))
  (func (export "ui_entry") (param $ptr i32) (param $len i32)
    (call $send (local.get $ptr) (local.get $len)))
  (func (export "ui_action") (param $ptr i32) (param $len i32)
    (call $send (local.get $ptr) (local.get $len))
    (call $err (i32.const 128) (i32.const 4))
    (if (i32.gt_u (local.get $len) (i32.const 300))
      (then (drop (call $modify (i32.const 64) (i32.const 2) (i32.const 80) (i32.const 11) (i32.const 7)))))))
"#;

    /// A ledger running `state`, and `wat` as its UI `ui` if `ui`, and as its forms if
    /// `forms`.
    fn ledger(
        state: &str,
        wat: &str,
        ui: bool,
        forms: bool,
    ) -> Result<RunEnvironment<MemStore>, RunError> {
        let author = crate::Author::from_secret([1; 32]);
        let modules = crate::Modules::from_iter(
            [state, wat].map(|w| (crate::ModuleHash::of(w.as_bytes()), w.into())),
        );
        let chain = crate::testing::ledger_where(&author, state.as_bytes(), |c| {
            if ui {
                c.uis.push(crate::Module::new("ui", wat.as_bytes()));
            }
            if forms {
                c.forms = Some(crate::ModuleHash::of(wat.as_bytes()));
            }
        });
        RunEnvironment::join(std::path::Path::new(""), &modules, author, chain)
    }

    fn env() -> RunEnvironment<MemStore> {
        ledger(UI_WAT, UI_WAT, true, false).unwrap()
    }

    fn action(name: &str) -> Action {
        Action {
            name: name.into(),
            payload: None,
            signals: Map::new(),
        }
    }

    #[test]
    fn handlers_send_messages_and_report_errors() {
        let env = env();
        assert_eq!(env.uis(), vec!["ui".to_string()]);
        let mut ui = env.ui_session("ui").unwrap().unwrap();
        let output = ui.state_changed().unwrap();
        assert_eq!(output.messages, vec![ServerMessage::remove("s")]);
        assert!(output.errors.is_empty());

        let output = ui.action(&action("tap")).unwrap();
        assert!(output.messages.is_empty());
        assert_eq!(output.errors.len(), 2, "{:?}", output.errors);
        assert!(output.errors[0].starts_with("invalid UI message"));
        assert_eq!(output.errors[1], "oops");
        // still alive
        assert!(ui.state_changed().is_ok());
    }

    #[test]
    fn entries_are_added_and_reported_back() {
        let mut env = env();
        let mut ui = env.ui_session("ui").unwrap().unwrap();
        let output = ui.hello(&Map::new()).unwrap();
        assert_eq!(
            output.entries,
            vec![EntryRequest::new("k", EntryValues::new())]
        );

        let (mut messages, mut errors) = (Vec::new(), Vec::new());
        let added = ui
            .settle(&mut env, output, &mut |m| messages.push(m), &mut |e| {
                errors.push(e)
            })
            .unwrap();
        // `process` can't send messages, so the entry was rejected, and the state module heard
        assert!(!added);
        assert_eq!(messages, vec![]);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains(r#""kind":"k","error""#), "{errors:?}");
    }

    #[test]
    fn handlers_cant_change_the_state() {
        let env = env();
        let mut ui = env.ui_session("ui").unwrap().unwrap();
        let err = ui.action(&action(&"x".repeat(300))).unwrap_err();
        assert!(matches!(err, UiError::Crashed(_)), "{err}");
        assert!(matches!(ui.state_changed(), Err(UiError::Dead)));
        assert_eq!(env.state_json("").unwrap(), serde_json::Value::Null);
    }

    #[test]
    fn process_cant_send_messages() {
        let mut env = env();
        let err = env.add("k".into(), vec![], None).unwrap_err();
        assert!(matches!(err, RunError::Rejected(_)), "{err}");
    }

    #[test]
    fn ledgers_run_the_uis_their_config_names() {
        let counter = crate::testing::COUNTER_WAT;
        let env = ledger(counter, counter, false, false).unwrap();
        assert!(env.uis().is_empty());
        assert!(env.ui_session("ui").unwrap().is_none());
        assert!(env.form_session().unwrap().is_none());
        // a module named as a UI has to be one
        assert!(matches!(
            ledger(counter, counter, true, false),
            Err(RunError::BadWasm(_))
        ));
        let env = ledger(counter, UI_WAT, true, false).unwrap();
        assert!(env.ui_session("ui").unwrap().is_some());
        assert!(env.ui_session("other").unwrap().is_none());
    }

    #[test]
    fn entry_values_skip_nulls() {
        let values = EntryValues::new()
            .with("amount", 5)
            .with("note", serde_json::Value::Null);
        assert_eq!(
            entry_values(&values),
            vec![("amount".to_string(), rmpv::Value::from(5))]
        );
    }

    /// Forms that describe one kind of entries, `k`, whose `a` is 1 or 2, of which they suggest
    /// 1. It's a state module too, whose `process` takes everything.
    const FORM_WAT: &str = r#"
(module
  (import "env" "form_reply" (func $reply (param i32 i32)))
  (memory (export "memory") 2)
  (global $heap (mut i32) (i32.const 4096))
  (data (i32.const 0) "{\"kinds\":[{\"name\":\"k\",\"keys\":[{\"name\":\"a\",\"choices\":[1,2]}]}]}")
  (data (i32.const 128) "[{\"value\":1,\"label\":\"one\"}]")
  (func (export "malloc") (param $size i32) (result i32)
    (local $p i32)
    (local.set $p (global.get $heap))
    (global.set $heap (i32.add (global.get $heap) (local.get $size)))
    (local.get $p))
  (func (export "init"))
  (func (export "process") (param $ptr i32) (param $len i32))
  (func (export "form_schema")
    (call $reply (i32.const 0) (i32.const 62)))
  (func (export "form_suggest") (param $ptr i32) (param $len i32)
    (call $reply (i32.const 128) (i32.const 27))))
"#;

    #[test]
    fn forms_describe_entries_and_suggest_values() {
        let forms = ledger(FORM_WAT, FORM_WAT, false, true).unwrap();
        assert!(forms.ui_session("ui").unwrap().is_none());
        let mut form = forms.form_session().unwrap().unwrap();
        let schema = form.form_schema().unwrap();
        assert_eq!(
            schema.key("k", "a").unwrap().choices,
            Some(vec![1.into(), 2.into()])
        );

        let request = SuggestRequest {
            kind: "k".into(),
            key: "a".into(),
            ..Default::default()
        };
        assert_eq!(
            form.form_suggest(&request).unwrap(),
            vec![Suggestion::new(1).label("one")]
        );

        // ledgers without forms have no form session
        assert!(env().form_session().unwrap().is_none());
    }
}
