//! A schema's side (see [`almanac_common::schema`] for the whole picture): a module of its own,
//! which a ledger's config names besides its state module. It implements [`Schema`] and exports
//! it with [`schema_app!`](crate::schema_app):
//!
//! ```ignore
//! struct ShopSchema;
//!
//! impl Schema for ShopSchema {
//!     fn schema() -> EntrySchema {
//!         EntrySchema {
//!             kinds: vec![KindSchema::new("item").key(KeySchema::new("name").required())],
//!         }
//!     }
//! }
//!
//! almanac_wasm_shared::schema_app!(ShopSchema);
//! ```
//!
//! Like view handlers, these can read the state but not change it.

pub use almanac_common::schema::{
    EntrySchema, KeySchema, KindSchema, LabelRequest, PathKey, PathPattern, PathSchema,
    StateLabelRequest, SuggestRequest, Suggestion, TimeShown,
};
pub use rmpv::Value;

/// What entries a ledger's state module takes, for apps that make and edit them themselves.
pub trait Schema {
    /// The kinds of entries it takes.
    fn schema() -> EntrySchema;

    /// Values to suggest for one, best first: all of them, which apps filter as it's typed.
    fn suggest(_request: &SuggestRequest) -> Vec<Suggestion> {
        Vec::new()
    }

    /// What to call a value, if it has a name: what it refers to, for the values of keys that
    /// are [references](KeySchema::reference).
    fn label(_request: &LabelRequest) -> Option<String> {
        None
    }

    /// What to call a value in the state, if it has a name: what it refers to, for the values
    /// at paths that are [references](PathSchema::reference).
    fn state_label(_request: &StateLabelRequest) -> Option<String> {
        None
    }
}

/// Answers the host's call, in MessagePack with structs as maps.
#[doc(hidden)]
pub fn reply(value: &impl serde::Serialize) {
    let encoded = rmp_serde::to_vec_named(value).expect("schema answers always serialize");
    unsafe { crate::schema_reply(encoded.as_ptr(), encoded.len()) }
}

/// Reads what the host passed to a call, in MessagePack, and frees it.
///
/// # Safety
///
/// `ptr` and `len` must be what the host passed to the export, and be used only once.
#[doc(hidden)]
pub unsafe fn take<T: serde::de::DeserializeOwned>(ptr: *mut u8, len: usize) -> Option<T> {
    let bytes = unsafe { core::slice::from_raw_parts(ptr, len) };
    let parsed = rmp_serde::from_slice(bytes);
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

/// Exports a [`Schema`] as the module's schema, with the `init` export (which sets up the
/// logger). The host calls `schema_describe()`, `schema_suggest(ptr, len)` with a
/// [`SuggestRequest`], `schema_label(ptr, len)` with a list of [`LabelRequest`]s and
/// `schema_state_label(ptr, len)` with a list of [`StateLabelRequest`]s, in MessagePack,
/// allocated with the module's `malloc` and freed here.
#[macro_export]
macro_rules! schema_app {
    ($schema:ty) => {
        mod __almanac_schema {
            use super::*;
            use $crate::schema::{Schema, reply, take};

            static LOGGER: $crate::logger::Logger = $crate::logger::Logger;

            #[unsafe(no_mangle)]
            pub extern "C" fn init() {
                let _ = $crate::log::set_logger(&LOGGER);
                $crate::log::set_max_level($crate::log::LevelFilter::Info);
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn schema_describe() {
                reply(&<$schema as Schema>::schema());
            }

            /// # Safety
            ///
            /// `ptr` and `len` must be a buffer the host allocated for this call.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn schema_suggest(ptr: *mut u8, len: usize) {
                if let Some(request) = unsafe { take(ptr, len) } {
                    reply(&<$schema as Schema>::suggest(&request));
                }
            }

            /// # Safety
            ///
            /// `ptr` and `len` must be a buffer the host allocated for this call.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn schema_label(ptr: *mut u8, len: usize) {
                if let Some(requests) =
                    unsafe { take::<Vec<$crate::schema::LabelRequest>>(ptr, len) }
                {
                    let labels: Vec<_> = requests.iter().map(<$schema as Schema>::label).collect();
                    reply(&labels);
                }
            }

            /// # Safety
            ///
            /// `ptr` and `len` must be a buffer the host allocated for this call.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn schema_state_label(ptr: *mut u8, len: usize) {
                if let Some(requests) =
                    unsafe { take::<Vec<$crate::schema::StateLabelRequest>>(ptr, len) }
                {
                    let labels: Vec<_> = requests
                        .iter()
                        .map(<$schema as Schema>::state_label)
                        .collect();
                    reply(&labels);
                }
            }
        }
    };
}
