//! The view {{NAME}}: what the members' apps show of the ledger's state, and the entries they
//! ask for.

use rigatonn_common::{key::KeyPart, key_path};
use rigatonn_wasm_shared::{
    state_get,
    view::{Action, Map, Outbox, Value, View, cel, column, json, text},
    view_app,
};

/// How many entries of each kind there are, as the state module counts them.
fn counts() -> Value {
    state_get(key_path!("count")).unwrap_or_else(|_| json!({}))
}

#[derive(Default)]
struct LedgerView;

view_app!(LedgerView);

impl View for LedgerView {
    fn hello(&mut self, out: &mut Outbox, _signals: &Map<String, Value>) {
        out.signal(json!({ "counts": counts() }));
        out.element(column("main"));
        out.element(text("title").parent("main").variant("h1").text("{{NAME}}"));
        out.element(
            text("counts")
                .parent("main")
                .text(cel("'Entries by kind: ' + string(s.counts)")),
        );
    }

    fn action(&mut self, _out: &mut Outbox, _action: &Action) {}

    fn state_changed(&mut self, out: &mut Outbox) {
        out.signal(json!({ "counts": counts() }));
    }
}
