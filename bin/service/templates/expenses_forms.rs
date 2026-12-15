//! The shared expenses template's forms: the entries its state module takes, for apps that edit
//! entries themselves.

use rigatonn_wasm_shared::{
    schema::{EntrySchema, KeySchema, KindSchema, Schema},
    schema_app,
};

struct Entries;

impl Schema for Entries {
    fn schema() -> EntrySchema {
        EntrySchema {
            kinds: vec![
                KindSchema::new("expense")
                    .key(KeySchema::new("amount").required())
                    .key(KeySchema::new("paid_by").required())
                    .key(KeySchema::new("split"))
                    .key(KeySchema::new("category"))
                    .key(KeySchema::new("note")),
                KindSchema::new("transfer")
                    .key(KeySchema::new("amount").required())
                    .key(KeySchema::new("from").required())
                    .key(KeySchema::new("to").required()),
            ],
            state: Vec::new(),
        }
    }
}

schema_app!(Entries);
