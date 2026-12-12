//! The habits template's forms: the entries its state module takes, for apps that edit entries
//! themselves.

use rigatonn_wasm_shared::{
    form::{Form, FormSchema, KeyForm, KindForm},
    form_app,
};

struct Entries;

impl Form for Entries {
    fn schema() -> FormSchema {
        FormSchema {
            kinds: vec![KindForm::new("check").key(KeyForm::new("habit").required())],
        }
    }
}

form_app!(Entries);
