//! A view's side (see the host's `view` module for the whole picture): a module of its own, which a
//! ledger's config names besides its state module.
//!
//! A view is a [hypereffect](https://andunieee.github.io/hypereffect/) server of the ledger's
//! state: it implements [`View`] and exports it with [`view_app!`](crate::view_app):
//!
//! ```ignore
//! #[derive(Default)]
//! struct CounterView;
//!
//! impl View for CounterView {
//!     fn hello(&mut self, out: &mut Outbox, _signals: &Map<String, Value>) {
//!         // send the signals and elements
//!     }
//!     fn action(&mut self, out: &mut Outbox, action: &Action) {
//!         // react to it, maybe add_entry(...)
//!     }
//! }
//!
//! rigatonn_wasm_shared::view_app!(CounterView);
//! ```
//!
//! The handlers can read the state but not change it; to change it, they ask for entries with
//! [`add_entry`], and hear back what became of them in [`View::entry`].

pub use hypereffect::{
    Action, Element, Handler, Map, Outbox, ServerMessage, Value, cel, json, ui::*,
};
pub use rigatonn_common::view::{EntryOutcome, EntryRequest, EntryResult, EntryValues};

/// A view, for one session with a renderer. A new one is made (with [`Default`]) for
/// every hello.
pub trait View: Default {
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
/// back through [`View::entry`].
pub fn add_entry(request: &EntryRequest) {
    let json = serde_json::to_vec(request).expect("entry requests always serialize");
    unsafe { crate::view_add_entry(json.as_ptr(), json.len()) }
}

/// Sends what a handler wrote to the renderer.
#[doc(hidden)]
pub fn flush(out: &mut Outbox) {
    let lines = out.take();
    if !lines.is_empty() {
        unsafe { crate::view_send(lines.as_ptr(), lines.len()) }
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

/// Exports a [`View`] as the module's view, with the `init` views export (which sets up the logger).
/// The host calls:
///
/// - `view_hello(ptr, len)` with the hello's signals as JSON, which starts a new session;
/// - `view_action(ptr, len)` with an [`Action`] as JSON;
/// - `view_state_changed()`, batched;
/// - `view_entry(ptr, len)` with an [`EntryResult`] as JSON.
///
/// The buffers are allocated with the module's `malloc` and freed here. Calls before the first
/// hello are ignored.
#[macro_export]
macro_rules! view_app {
    ($view:ty) => {
        mod __rigatonn_view {
            use super::*;
            use $crate::view::{Outbox, View, flush, take};

            static LOGGER: $crate::logger::Logger = $crate::logger::Logger;

            #[unsafe(no_mangle)]
            pub extern "C" fn init() {
                let _ = $crate::log::set_logger(&LOGGER);
                $crate::log::set_max_level($crate::log::LevelFilter::Debug);
            }

            thread_local! {
                static VIEW: ::std::cell::RefCell<Option<$view>> = const { ::std::cell::RefCell::new(None) };
            }

            fn with(f: impl FnOnce(&mut $view, &mut Outbox)) {
                let mut out = Outbox::new();
                VIEW.with_borrow_mut(|view| {
                    if let Some(view) = view {
                        f(view, &mut out)
                    }
                });
                flush(&mut out);
            }

            /// # Safety
            ///
            /// `ptr` and `len` must be a buffer the host allocated for this call.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn view_hello(ptr: *mut u8, len: usize) {
                let signals = unsafe { take(ptr, len) }.unwrap_or_default();
                VIEW.set(Some(<$view>::default()));
                with(|view, out| View::hello(view, out, &signals));
            }

            /// # Safety
            ///
            /// `ptr` and `len` must be a buffer the host allocated for this call.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn view_action(ptr: *mut u8, len: usize) {
                if let Some(action) = unsafe { take(ptr, len) } {
                    with(|view, out| View::action(view, out, &action));
                }
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn view_state_changed() {
                with(|view, out| View::state_changed(view, out));
            }

            /// # Safety
            ///
            /// `ptr` and `len` must be a buffer the host allocated for this call.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn view_entry(ptr: *mut u8, len: usize) {
                if let Some(result) = unsafe { take(ptr, len) } {
                    with(|view, out| View::entry(view, out, &result));
                }
            }
        }
    };
}
