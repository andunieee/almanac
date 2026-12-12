//! The counter template's forms: the entries its state module takes, for apps that edit entries
//! themselves.

use rigatonn_wasm_shared::{
    form::{Form, FormSchema, KeyForm, KindForm},
    form_app,
};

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
