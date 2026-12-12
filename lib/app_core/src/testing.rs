//! For tests: the examples' state modules and UIs, built for WASM on first use, and ledgers
//! founded in an app's data.

pub use rigatonn_node::testing::{forms, state, ui};

/// Founds a ledger, `name`, running `wasm` with the UIs `uis` (their names and WASM), in the
/// data of an app that isn't open, which then leads it, as founding it in the app does.
pub fn found(data_dir: &std::path::Path, name: &str, wasm: Vec<u8>, uis: Vec<(&str, Vec<u8>)>) {
    use rigatonn_node::net;
    let secret = net::load_or_create_secret(data_dir).expect("the app's key");
    let (library, _) = crate::Library::open(&data_dir.join("ledgers"), net::author_of(&secret))
        .expect("the app's ledgers");
    let ledger = library.found(name, "", wasm).expect("founding the ledger");
    for (ui, wasm) in uis {
        library
            .set_module(&ledger.id, &rigatonn::Role::Ui(ui.into()), Some(wasm))
            .expect("adding a UI");
    }
}
