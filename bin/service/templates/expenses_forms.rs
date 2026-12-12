//! The shared expenses template's forms: the entries its state module takes, for apps that edit
//! entries themselves.

use rigatonn_wasm_shared::{
    form::{Form, FormSchema, KeyForm, KindForm},
    form_app,
};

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
