//! A schema's side (see [`rigatonn_common::schema`] for the whole picture): a module of its own,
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
//! rigatonn_wasm_shared::schema_app!(ShopSchema);
//! ```
//!
//! Like view handlers, these can read the state but not change it.

pub use rigatonn_common::schema::{
    EntrySchema, KeySchema, KindSchema, LabelRequest, SuggestRequest, Suggestion,
};
pub use serde_json::Value;

/// What entries a ledger's state module takes, for apps that make and edit them themselves.
pub trait Schema {
    /// The kinds of entries it takes.
    fn schema() -> EntrySchema;

    /// Values to suggest for one being typed, best first.
    fn suggest(_request: &SuggestRequest) -> Vec<Suggestion> {
        Vec::new()
    }

    /// What to call a value, if it has a name: what it refers to, for the values of keys that
    /// are [references](KeySchema::reference).
    fn label(_request: &LabelRequest) -> Option<String> {
        None
    }
}

/// Answers the host's call.
#[doc(hidden)]
pub fn reply(value: &impl serde::Serialize) {
    let json = serde_json::to_vec(value).expect("schema answers always serialize");
    unsafe { crate::schema_reply(json.as_ptr(), json.len()) }
}

/// Exports a [`Schema`] as the module's schema, with the `init` export (which sets up the
/// logger). The host calls `schema_describe()`, `schema_suggest(ptr, len)` with a
/// [`SuggestRequest`] as JSON, and `schema_label(ptr, len)` with a list of [`LabelRequest`]s,
/// allocated with the module's `malloc` and freed here.
#[macro_export]
macro_rules! schema_app {
    ($schema:ty) => {
        mod __rigatonn_schema {
            use super::*;
            use $crate::schema::{Schema, reply};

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
                if let Some(request) = unsafe { $crate::view::take(ptr, len) } {
                    reply(&<$schema as Schema>::suggest(&request));
                }
            }

            /// # Safety
            ///
            /// `ptr` and `len` must be a buffer the host allocated for this call.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn schema_label(ptr: *mut u8, len: usize) {
                if let Some(requests) =
                    unsafe { $crate::view::take::<Vec<$crate::schema::LabelRequest>>(ptr, len) }
                {
                    let labels: Vec<_> = requests.iter().map(<$schema as Schema>::label).collect();
                    reply(&labels);
                }
            }
        }
    };
}
