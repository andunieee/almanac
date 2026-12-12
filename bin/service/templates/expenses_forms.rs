//! The shared expenses template's forms: the entries its program takes, for apps that edit entries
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
                KindForm::new("expense")
                    .key(KeyForm::new("amount").required())
                    .key(KeyForm::new("paid_by").required())
                    .key(KeyForm::new("split"))
                    .key(KeyForm::new("category"))
                    .key(KeyForm::new("note")),
                KindForm::new("transfer")
                    .key(KeyForm::new("amount").required())
                    .key(KeyForm::new("from").required())
                    .key(KeyForm::new("to").required()),
            ],
        }
    }
}

form_app!(Entries);
