//! The inventory template's forms: the entries its state module takes, for apps that edit entries
//! themselves.

use rigatonn_wasm_shared::{
    schema::{EntrySchema, KeySchema, KindSchema, Schema},
    schema_app,
};

struct Entries;

impl Schema for Entries {
    fn schema() -> EntrySchema {
        let by_sku = |kind: &str| KindSchema::new(kind).key(KeySchema::new("sku").required());
        EntrySchema {
            kinds: vec![
                by_sku("item")
                    .key(KeySchema::new("name").required())
                    .key(KeySchema::new("price").required()),
                by_sku("stock").key(KeySchema::new("n").required()),
                by_sku("sale").key(KeySchema::new("n")),
            ],
            state: Vec::new(),
        }
    }
}

schema_app!(Entries);
