//! Two apps on this machine, through the interface the UI uses: one adds the other by its
//! ticket, the leader of a ledger makes the other a member, which joins it, entries and their
//! versions sync both ways, and the member follows the leader's program and rule; and they find
//! each other on the local network (`just test-ui`, with the counter built in).

use app_core::{AppListener, Input, PROGRAM_NAME, RibolitaApp, Widget};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

struct Quiet;

impl AppListener for Quiet {
    fn changed(&self) {}
}

fn open(dir: &std::path::Path) -> Arc<RibolitaApp> {
    RibolitaApp::open(Some(dir.to_string_lossy().into()), false, Arc::new(Quiet)).unwrap()
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn press(app: &RibolitaApp, label: &str) {
    let view = app.view();
    let id = view
        .ui
        .elements
        .iter()
        .find(|(_, w)| matches!(w, Widget::Button { label: l, .. } if l == label))
        .unwrap_or_else(|| panic!("no button {label}"))
        .0
        .clone();
    app.input(id, Input::Press);
}

#[test]
fn two_devices_sync() {
    if PROGRAM_NAME != "Counter" {
        eprintln!("skipped: this build has {PROGRAM_NAME} in it, not the counter");
        return;
    }
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = (open(dir_a.path()), open(dir_b.path()));
    // each founds a ledger of its own the first time
    let counter = a.programs().remove(0);
    assert!(counter.leads && counter.name == "Counter");
    assert_ne!(counter.id, b.programs()[0].id);

    press(&a, "+ 1");
    wait_for("the entry", || a.entries(10).unwrap().len() == 1);

    // b adds a by its ticket, once a knows its own addresses; a doesn't share its ledger yet
    wait_for("a's addresses", || {
        let ticket: iroh_tickets::endpoint::EndpointTicket = a.peers().ticket.parse().unwrap();
        !ticket.endpoint_addr().is_empty()
    });
    b.add_peer(a.peers().ticket, "A".into()).unwrap();
    wait_for("a to know b", || a.peers().known.len() == 1);
    let peers = b.peers();
    let on_b = &peers.known[0];
    assert!(on_b.connected && on_b.kept && on_b.label == "A");
    assert!(on_b.offers.is_empty());

    // once b is a member, b can join it, and gets its entries
    let b_id = b.peers().node_id;
    a.add_member(counter.id.clone(), b_id.clone(), "Bea".into())
        .unwrap();
    assert!(
        a.add_member(counter.id.clone(), b_id.clone(), "".into())
            .is_err()
    );
    wait_for("b to see the offer", || {
        b.peers().known[0].offers.iter().any(|o| o.id == counter.id)
    });
    b.fetch_program(a.peers().node_id, counter.id.clone())
        .unwrap();
    wait_for("b to join it", || {
        b.programs().iter().any(|p| p.id == counter.id)
    });
    b.select_program(counter.id.clone()).unwrap();
    wait_for("b to get a's entry", || b.entries(10).unwrap().len() == 1);
    let joined = b
        .programs()
        .into_iter()
        .find(|p| p.id == counter.id)
        .unwrap();
    assert!(!joined.leads);
    assert_eq!(joined.members[0].name, "Bea");
    assert!(joined.members[0].is_me);
    assert_eq!(b.peers().known[0].shared, vec!["Counter".to_string()]);
    // only the leader changes it
    assert!(b.rename_program(counter.id.clone(), "Mine".into()).is_err());

    // an edit on b is a new version, which a gets
    let entry = &b.entries(10).unwrap()[0];
    assert!(!entry.author_is_me);
    b.edit_entry(
        entry.id.clone(),
        "increase".into(),
        r#"{"amount": 5}"#.into(),
    )
    .unwrap();
    wait_for("a to get the edit", || {
        a.entries(10).unwrap()[0].versions == 2
    });
    let history = a.history(entry.id.clone()).unwrap();
    assert_eq!(history.len(), 2);
    let (edit, original) = (&history[0], &history[1]);
    assert!(edit.current && !edit.author_is_me && !edit.from_is_me);
    assert!(original.author_is_me && original.from_is_me);
    wait_for("a to redraw", || {
        a.view()
            .ui
            .elements
            .values()
            .any(|w| matches!(w, Widget::Text { text, .. } if text == "Count: 5"))
    });

    // a reverts to the original, which b gets
    a.revert_entry(entry.id.clone(), original.key.clone())
        .unwrap();
    wait_for("b to get the revert", || {
        b.entries(10).unwrap()[0].versions == 3
    });
    assert_eq!(b.entries(10).unwrap()[0].values, original.values);

    // a runs another program: b follows, keeping the entries
    let newer = format!("{};; newer", ribolita::testing::COUNTER_WAT).into_bytes();
    assert_eq!(a.update_program(counter.id.clone(), newer).unwrap(), 0);
    let updated = a
        .programs()
        .into_iter()
        .find(|p| p.id == counter.id)
        .unwrap();
    assert_ne!(updated.module, counter.module);
    wait_for("b to follow", || {
        b.programs()
            .iter()
            .any(|p| p.id == counter.id && p.module == updated.module)
    });
    assert_eq!(b.entries(10).unwrap().len(), 1);

    // and its rule: only the leader writes now
    a.set_rule(counter.id.clone(), "author.leader".into())
        .unwrap();
    assert!(a.set_rule(counter.id.clone(), "author.".into()).is_err());
    wait_for("b to follow the rule", || {
        b.programs()
            .iter()
            .any(|p| p.id == counter.id && p.rule == "author.leader")
    });
    let entry = &b.entries(10).unwrap()[0];
    assert!(b.delete_entry(entry.id.clone()).is_err());

    // a hands it over to b, which leads it from then on
    a.hand_over(counter.id.clone(), b_id).unwrap();
    wait_for("b to lead it", || {
        b.programs().iter().any(|p| p.id == counter.id && p.leads)
    });
    b.delete_entry(entry.id.clone()).unwrap();
    wait_for("a to get the delete", || a.entries(10).unwrap()[0].deleted);
}

#[test]
fn finds_devices_on_the_local_network() {
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = (open(dir_a.path()), open(dir_b.path()));
    let a_id = a.peers().node_id;

    // b is told about a, and what a has, without being given anything
    wait_for("b to find a", || {
        b.peers().nearby.iter().any(|n| n.id == a_id)
    });
    let peers = b.peers();
    let found = peers.nearby.iter().find(|n| n.id == a_id).unwrap();
    assert_eq!(found.around, vec!["local network".to_string()]);
    assert_eq!(found.others, 1);

    // adding it by its id alone, as picking it does, reaches it, and it's no longer suggested
    b.add_peer(a_id.clone(), String::new()).unwrap();
    wait_for("b to connect to a", || {
        b.peers().known.first().is_some_and(|p| p.connected)
    });
    let peers = b.peers();
    assert!(peers.nearby.iter().all(|n| n.id != a_id));
    assert_eq!(peers.known[0].around, vec!["local network".to_string()]);
}
