//! A state module's side: a function that applies an entry to the state, exported with
//! [`state_app!`](crate::state_app):
//!
//! ```ignore
//! fn apply(entry: &Entry) -> Result<(), Stop> {
//!     let item = entry.get_string("item").ok_or("which item?")?;
//!     state_incr(key_path!("items", item.as_str()), 1)?;
//!     Ok(())
//! }
//!
//! almanac_wasm_shared::state_app!(apply);
//! ```
//!
//! The host runs it on every entry of the ledger, in the order the events happened. It changes
//! the state through [`state_set`](crate::state_set) and the like; those changes only stay if it
//! returns `Ok`. When it doesn't, the [`Stop`] says what to do instead.

pub use almanac_common::entry::Entry;

use crate::StateError;

/// What a state module says to do with an entry instead of applying it.
#[derive(Debug, Clone, PartialEq)]
pub enum Stop {
    /// The entry is wrong: it's left out, with no effect on the state, and the next ones go on.
    Skip(String),
    /// The state module is: it halts right before the entry, until the entry changes, or the
    /// state module does.
    Halt(String),
}

impl Stop {
    pub fn skip(why: impl ToString) -> Stop {
        Stop::Skip(why.to_string())
    }

    pub fn halt(why: impl ToString) -> Stop {
        Stop::Halt(why.to_string())
    }
}

/// A state that fails is the state module's problem: it halts.
impl From<StateError> for Stop {
    fn from(err: StateError) -> Self {
        Stop::Halt(err.to_string())
    }
}

/// Anything else said is about the entry: it's skipped.
impl From<String> for Stop {
    fn from(why: String) -> Self {
        Stop::Skip(why)
    }
}

impl From<&str> for Stop {
    fn from(why: &str) -> Self {
        Stop::Skip(why.to_string())
    }
}

/// Applies the entry in `bytes`, as the host passed it to `process`, with `apply`, and tells
/// the host what to do instead if it didn't.
#[doc(hidden)]
pub fn process(bytes: &[u8], apply: impl FnOnce(&Entry) -> Result<(), Stop>) {
    let stop = match rmp_serde::from_slice::<Entry>(bytes) {
        Ok(entry) => apply(&entry).err(),
        Err(err) => Some(Stop::halt(format!(
            "the host sent an entry that isn't one: {err}"
        ))),
    };
    match stop {
        None => {}
        Some(Stop::Skip(why)) => unsafe { crate::return_skip(why.as_ptr(), why.len()) },
        Some(Stop::Halt(why)) => unsafe { crate::return_err(why.as_ptr(), why.len()) },
    }
}

/// Exports a function from `&Entry` to `Result<(), Stop>` as the module's state, with the `init`
/// export (which sets up the logger) and `process`, which the host calls with each entry encoded
/// with MessagePack, in a buffer it allocated with the module's `malloc`, which the module frees.
#[macro_export]
macro_rules! state_app {
    ($apply:path) => {
        mod __almanac_state {
            use super::*;

            static LOGGER: $crate::logger::Logger = $crate::logger::Logger;

            #[unsafe(no_mangle)]
            pub extern "C" fn init() {
                let _ = $crate::log::set_logger(&LOGGER);
                $crate::log::set_max_level($crate::log::LevelFilter::Info);
            }

            /// # Safety
            ///
            /// `ptr` must be valid for `len` bytes: the buffer the host allocated for the entry,
            /// which is freed here.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn process(ptr: *mut u8, len: usize) {
                let bytes = unsafe { ::core::slice::from_raw_parts(ptr, len) };
                $crate::state::process(bytes, $apply);
                if len > 0 {
                    // the host allocated it with our `malloc`, which uses an alignment of 1
                    let layout = unsafe { ::std::alloc::Layout::from_size_align_unchecked(len, 1) };
                    unsafe { ::std::alloc::dealloc(ptr, layout) };
                }
            }
        }
    };
}
