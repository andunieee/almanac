//! The to-do list template's forms: the entries its state module takes, for apps that edit entries
//! themselves.

use rigatonn_wasm_shared::{
    form::{Form, FormSchema, KeyForm, KindForm},
    form_app,
};

struct Entries;

impl Form for Entries {
    fn schema() -> FormSchema {
        let by_id = |kind: &str| KindForm::new(kind).key(KeyForm::new("id").required());
        FormSchema {
            kinds: vec![
                by_id("task")
                    .key(KeyForm::new("title").required())
                    .key(KeyForm::new("due")),
                by_id("done"),
                by_id("reopen"),
                by_id("drop"),
            ],
        }
    }
}

form_app!(Entries);
