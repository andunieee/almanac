//! A UI's side (see the host's `ui` module for the whole picture): a module of its own, which a
//! ledger's config names besides its state module.
//!
//! A UI is a [hypereffect](https://andunieee.github.io/hypereffect/) server of the ledger's
//! state: it implements [`Ui`] and exports it with [`ui_app!`](crate::ui_app):
//!
//! ```ignore
//! #[derive(Default)]
//! struct CounterUi;
//!
//! impl Ui for CounterUi {
//!     fn hello(&mut self, out: &mut Outbox, _signals: &Map<String, Value>) {
//!         // send the signals and elements
//!     }
//!     fn action(&mut self, out: &mut Outbox, action: &Action) {
//!         // react to it, maybe add_entry(...)
//!     }
//! }
//!
//! rigatonn_wasm_shared::ui_app!(CounterUi);
//! ```
//!
//! The handlers can read the state but not change it; to change it, they ask for entries with
//! [`add_entry`], and hear back what became of them in [`Ui::entry`].

pub use hypereffect::{
    Action, Element, Handler, Map, Outbox, ServerMessage, Value, cel, json, ui::*,
};
pub use rigatonn_common::ui::{EntryOutcome, EntryRequest, EntryResult, EntryValues};

/// A UI, for one session with a renderer. A new one is made (with [`Default`]) for
/// every hello.
pub trait Ui: Default {
    /// The renderer connected: send the initial signals and elements.
    fn hello(&mut self, out: &mut Outbox, signals: &Map<String, Value>);

    /// The user did something with an action handler. Its contents are user input.
    fn action(&mut self, out: &mut Outbox, action: &Action);

    /// The state may have changed: entries were added, here or elsewhere.
    fn state_changed(&mut self, _out: &mut Outbox) {}

    /// What became of an entry asked for with [`add_entry`].
    fn entry(&mut self, _out: &mut Outbox, _result: &EntryResult) {}
}

/// Asks the host to add an entry once the current handler returns. What became of it comes
/// back through [`Ui::entry`].
pub fn add_entry(request: &EntryRequest) {
    let json = serde_json::to_vec(request).expect("entry requests always serialize");
    unsafe { crate::ui_add_entry(json.as_ptr(), json.len()) }
}

/// Sends what a handler wrote to the renderer.
#[doc(hidden)]
pub fn flush(out: &mut Outbox) {
    let lines = out.take();
    if !lines.is_empty() {
        unsafe { crate::ui_send(lines.as_ptr(), lines.len()) }
    }
}

/// Reads JSON the host passed to an export, and frees its buffer.
///
/// # Safety
///
/// `ptr` and `len` must be what the host passed to the export, and be used only once.
#[doc(hidden)]
pub unsafe fn take<T: serde::de::DeserializeOwned>(ptr: *mut u8, len: usize) -> Option<T> {
    let bytes = unsafe { core::slice::from_raw_parts(ptr, len) };
    let parsed = serde_json::from_slice(bytes);
    if len > 0 {
        // the host allocated it with our `malloc`, which uses an alignment of 1
        unsafe { std::alloc::dealloc(ptr, std::alloc::Layout::from_size_align_unchecked(len, 1)) };
    }
    match parsed {
        Ok(value) => Some(value),
        Err(err) => {
            let err = format!("bad input from the host: {err}");
            unsafe { crate::return_err(err.as_ptr(), err.len()) };
            None
        }
    }
}

/// Exports a [`Ui`] as the module's UI, with the `init` UIs export (which sets up the logger).
/// The host calls:
///
/// - `ui_hello(ptr, len)` with the hello's signals as JSON, which starts a new session;
/// - `ui_action(ptr, len)` with an [`Action`] as JSON;
/// - `ui_state_changed()`, batched;
/// - `ui_entry(ptr, len)` with an [`EntryResult`] as JSON.
///
/// The buffers are allocated with the module's `malloc` and freed here. Calls before the first
/// hello are ignored.
#[macro_export]
macro_rules! ui_app {
    ($ui:ty) => {
        mod __rigatonn_ui {
            use super::*;
            use $crate::ui::{Outbox, Ui, flush, take};

            static LOGGER: $crate::logger::Logger = $crate::logger::Logger;

            #[unsafe(no_mangle)]
            pub extern "C" fn init() {
                let _ = $crate::log::set_logger(&LOGGER);
                $crate::log::set_max_level($crate::log::LevelFilter::Debug);
            }

            thread_local! {
                static UI: ::std::cell::RefCell<Option<$ui>> = const { ::std::cell::RefCell::new(None) };
            }

            fn with(f: impl FnOnce(&mut $ui, &mut Outbox)) {
                let mut out = Outbox::new();
                UI.with_borrow_mut(|ui| {
                    if let Some(ui) = ui {
                        f(ui, &mut out)
                    }
                });
                flush(&mut out);
            }

            /// # Safety
            ///
            /// `ptr` and `len` must be a buffer the host allocated for this call.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn ui_hello(ptr: *mut u8, len: usize) {
                let signals = unsafe { take(ptr, len) }.unwrap_or_default();
                UI.set(Some(<$ui>::default()));
                with(|ui, out| Ui::hello(ui, out, &signals));
            }

            /// # Safety
            ///
            /// `ptr` and `len` must be a buffer the host allocated for this call.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn ui_action(ptr: *mut u8, len: usize) {
                if let Some(action) = unsafe { take(ptr, len) } {
                    with(|ui, out| Ui::action(ui, out, &action));
                }
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn ui_state_changed() {
                with(|ui, out| Ui::state_changed(ui, out));
            }

            /// # Safety
            ///
            /// `ptr` and `len` must be a buffer the host allocated for this call.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn ui_entry(ptr: *mut u8, len: usize) {
                if let Some(result) = unsafe { take(ptr, len) } {
                    with(|ui, out| Ui::entry(ui, out, &result));
                }
            }
        }
    };
}
