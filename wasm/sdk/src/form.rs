//! The forms' side (see [`rigatonn_common::form`] for the whole picture): a module of its own,
//! which a ledger's config names besides its state module. It implements [`Form`] and exports it
//! with [`form_app!`](crate::form_app):
//!
//! ```ignore
//! struct ShopForm;
//!
//! impl Form for ShopForm {
//!     fn schema() -> FormSchema {
//!         FormSchema {
//!             kinds: vec![KindForm::new("item").key(KeyForm::new("name").required())],
//!         }
//!     }
//! }
//!
//! rigatonn_wasm_shared::form_app!(ShopForm);
//! ```
//!
//! Like UI handlers, these can read the state but not change it.

pub use rigatonn_common::form::{FormSchema, KeyForm, KindForm, SuggestRequest, Suggestion};
pub use serde_json::Value;

/// What entries a ledger's state module takes, for apps that make and edit them themselves.
pub trait Form {
    /// The kinds of entries it takes.
    fn schema() -> FormSchema;

    /// Values to suggest for one being typed, best first.
    fn suggest(_request: &SuggestRequest) -> Vec<Suggestion> {
        Vec::new()
    }
}

/// Answers the host's call.
#[doc(hidden)]
pub fn reply(value: &impl serde::Serialize) {
    let json = serde_json::to_vec(value).expect("form answers always serialize");
    unsafe { crate::form_reply(json.as_ptr(), json.len()) }
}

/// Exports a [`Form`] as the module's forms, with the `init` forms export (which sets up the
/// logger). The host calls `form_schema()`, and `form_suggest(ptr, len)` with a
/// [`SuggestRequest`] as JSON, allocated with the module's `malloc` and freed here.
#[macro_export]
macro_rules! form_app {
    ($form:ty) => {
        mod __rigatonn_form {
            use super::*;
            use $crate::form::{Form, reply};

            static LOGGER: $crate::logger::Logger = $crate::logger::Logger;

            #[unsafe(no_mangle)]
            pub extern "C" fn init() {
                let _ = $crate::log::set_logger(&LOGGER);
                $crate::log::set_max_level($crate::log::LevelFilter::Info);
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn form_schema() {
                reply(&<$form as Form>::schema());
            }

            /// # Safety
            ///
            /// `ptr` and `len` must be a buffer the host allocated for this call.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn form_suggest(ptr: *mut u8, len: usize) {
                if let Some(request) = unsafe { $crate::ui::take(ptr, len) } {
                    reply(&<$form as Form>::suggest(&request));
                }
            }
        }
    };
}
