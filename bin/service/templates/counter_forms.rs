//! The counter template's forms: the entries its program takes, for apps that edit entries
//! themselves.

use rigatonn_wasm_shared::{
    form::{Form, FormSchema, KeyForm, KindForm},
    form_app,
    logger::Logger,
};

static LOGGER: Logger = Logger;

#[unsafe(no_mangle)]
pub extern "C" fn init() {
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(log::LevelFilter::Info);
}

struct Entries;

impl Form for Entries {
    fn schema() -> FormSchema {
        FormSchema {
            kinds: vec![
                KindForm::new("increase").key(KeyForm::new("amount")),
                KindForm::new("decrease").key(KeyForm::new("amount")),
            ],
        }
    }
}

form_app!(Entries);
