//! The counter template's forms: the entries its state module takes, for apps that edit entries
//! themselves.

use rigatonn_wasm_shared::{
    schema::{EntrySchema, KeySchema, KindSchema, Schema},
    schema_app,
};

struct Entries;

impl Schema for Entries {
    fn schema() -> EntrySchema {
        EntrySchema {
            kinds: vec![
                KindSchema::new("increase").key(KeySchema::new("amount")),
                KindSchema::new("decrease").key(KeySchema::new("amount")),
            ],
            state: Vec::new(),
        }
    }
}

schema_app!(Entries);
