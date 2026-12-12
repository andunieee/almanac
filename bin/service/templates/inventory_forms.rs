//! The inventory template's forms: the entries its state module takes, for apps that edit entries
//! themselves.

use rigatonn_wasm_shared::{
    form::{Form, FormSchema, KeyForm, KindForm},
    form_app,
};

struct Entries;

impl Form for Entries {
    fn schema() -> FormSchema {
        let by_sku = |kind: &str| KindForm::new(kind).key(KeyForm::new("sku").required());
        FormSchema {
            kinds: vec![
                by_sku("item")
                    .key(KeyForm::new("name").required())
                    .key(KeyForm::new("price").required()),
                by_sku("stock").key(KeyForm::new("n").required()),
                by_sku("sale").key(KeyForm::new("n")),
            ],
        }
    }
}

form_app!(Entries);
