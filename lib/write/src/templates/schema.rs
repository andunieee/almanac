//! The ledger's schema: the kinds of entries its state module takes, and their values, for apps
//! that make and edit entries themselves.

use rigatonn_wasm_shared::{
    schema::{EntrySchema, Schema},
    schema_app,
};

struct LedgerSchema;

impl Schema for LedgerSchema {
    fn schema() -> EntrySchema {
        EntrySchema {
            kinds: Vec::new(),
            state: Vec::new(),
        }
    }
}

schema_app!(LedgerSchema);
