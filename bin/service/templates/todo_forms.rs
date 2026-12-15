//! The to-do list template's forms: the entries its state module takes, for apps that edit entries
//! themselves.

use rigatonn_wasm_shared::{
    schema::{EntrySchema, KeySchema, KindSchema, PathSchema, Schema},
    schema_app,
};

struct Entries;

impl Schema for Entries {
    fn schema() -> EntrySchema {
        let by_id = |kind: &str| KindSchema::new(kind).key(KeySchema::new("id").required());
        EntrySchema {
            kinds: vec![
                by_id("task")
                    .key(KeySchema::new("title").required())
                    .key(KeySchema::new("due")),
                by_id("done"),
                by_id("reopen"),
                by_id("drop"),
            ],
            state: vec![PathSchema::new("tasks.*.added").datetime()],
        }
    }
}

schema_app!(Entries);
