//! A ledger founded in the admin, its programs published as they're written, and its members
//! and leader changed. It compiles programs with the wasm SDK the admin embeds.

use rigatonn_admin::admin::{Admin, LedgerView, Publishing};
use std::{
    future::Future,
    sync::Arc,
    time::{Duration, Instant},
};

fn block_on<T>(work: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(work)
}

/// Publishes the ledger's files, and what came of it.
fn publish(admin: &Arc<Admin>, id: &str) -> Result<String, String> {
    block_on(admin.publish(id));
    let start = Instant::now();
    loop {
        if let Publishing::Done(result) = admin.ledger_view(id).unwrap().publishing {
            return result;
        }
        assert!(
            start.elapsed() < Duration::from_secs(300),
            "it never published"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn files(ledger: &LedgerView) -> Vec<(&str, bool)> {
    ledger
        .files
        .iter()
        .map(|f| (f.name.as_str(), f.published))
        .collect()
}

#[test]
fn programs_are_published_as_they_are_written() {
    let dir = tempfile::tempdir().unwrap();
    let admin = Admin::open(dir.path().into(), "Desk".into(), Arc::new(|| {})).unwrap();
    let id = block_on(admin.found("Flat".into())).unwrap();

    // only its state module runs at first: the others are to be written
    let ledger = admin.ledger_view(&id).unwrap();
    assert!(ledger.leads && ledger.unpublished);
    assert_eq!(
        files(&ledger),
        [
            ("state.rs", true),
            ("schema.rs", false),
            ("view_main.rs", false),
            ("report_main.rs", false)
        ]
    );
    assert_eq!(publish(&admin, &id).unwrap(), "Compiled 3 and published.");
    let ledger = admin.ledger_view(&id).unwrap();
    assert!(!ledger.unpublished && ledger.files.iter().all(|f| f.published));

    // what doesn't compile isn't published, and what was can be had back
    admin
        .edit(&id, "view_main.rs", "fn broken( {".into())
        .unwrap();
    let failed = publish(&admin, &id).unwrap_err();
    assert!(failed.starts_with("view_main.rs: "), "{failed}");
    admin.discard(&id).unwrap();
    assert!(!admin.ledger_view(&id).unwrap().unpublished);

    // only what changed is compiled again
    admin.add_file(&id, "report", "By month").unwrap();
    admin.delete_file(&id, "schema.rs").unwrap();
    assert!(admin.delete_file(&id, "state.rs").is_err());
    assert_eq!(publish(&admin, &id).unwrap(), "Compiled 1 and published.");
    assert_eq!(
        files(&admin.ledger_view(&id).unwrap()),
        [
            ("state.rs", true),
            ("view_main.rs", true),
            ("report_by_month.rs", true),
            ("report_main.rs", true)
        ]
    );
    assert_eq!(
        publish(&admin, &id).unwrap(),
        "It's published as it is already."
    );

    // its members, who join with its invites, used once, and the one it offers to lead
    let key = "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6";
    let invite: rigatonn_node::Invite = admin.invite(&id).unwrap().parse().unwrap();
    let bytes: [u8; 32] = rigatonn_common::entry::from_hex(key)
        .unwrap()
        .try_into()
        .unwrap();
    let redeem = || {
        admin
            .library()
            .redeem(&invite.ledger, &invite.nonce, bytes, "Bea")
    };
    redeem().unwrap();
    assert!(redeem().is_err());
    admin.offer_lead(&id, Some(key)).unwrap();
    assert_eq!(admin.set_rule(&id, "author.member"), Ok(0));
    assert!(admin.set_rule(&id, "entry.kind ==").is_err());
    let ledger = admin.ledger_view(&id).unwrap();
    assert_eq!(ledger.offered_to.as_deref(), Some("Bea"));
    assert_eq!(ledger.rule, "author.member");
    assert!(admin.remove_member(&id, &ledger.members[0].key).is_err());
    admin.remove_member(&id, key).unwrap();
    let ledger = admin.ledger_view(&id).unwrap();
    assert_eq!((ledger.members.len(), ledger.offered_to), (1, None));
}
