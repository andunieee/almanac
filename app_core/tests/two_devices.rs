//! Two apps on this machine, through the interface the UI uses: one adds the other by its
//! ticket, the leader of a ledger makes the other a member, which joins it, entries and their
//! versions sync both ways, and the member follows the leader's program and rule; the members a
//! leader adds, by the names it gives them, reach every member; and they find each other on the
//! local network (`just test-ui`, with the counter built in).

use app_core::{AppListener, Input, PROGRAM_NAME, RibolitaApp, Widget};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

struct Quiet;

impl AppListener for Quiet {
    fn changed(&self) {}
}

fn open(dir: &std::path::Path, name: &str) -> Arc<RibolitaApp> {
    let dir = Some(dir.to_string_lossy().into());
    RibolitaApp::open(dir, name.into(), false, Arc::new(Quiet)).unwrap()
}

/// Waits until `app` can be added by its ticket: it knows its own addresses.
fn ticket(app: &RibolitaApp) -> String {
    wait_for("its addresses", || {
        let ticket: iroh_tickets::endpoint::EndpointTicket = app.peers().ticket.parse().unwrap();
        !ticket.endpoint_addr().is_empty()
    });
    app.peers().ticket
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
    let (a, b) = (
        open(dir_a.path(), "Al's laptop"),
        open(dir_b.path(), "phone"),
    );
    // each founds a ledger of its own the first time, as its only member
    let counter = a.programs().remove(0);
    assert!(counter.leads && counter.name == "Counter");
    assert_eq!(counter.leader, "Al's laptop");
    assert_eq!(counter.members.len(), 1);
    assert_ne!(counter.id, b.programs()[0].id);

    press(&a, "+ 1");
    wait_for("the entry", || a.entries(10).unwrap().len() == 1);

    // b adds a by its ticket; a doesn't share its ledger yet. Each knows what the other calls
    // itself, and b renames itself
    b.add_peer(ticket(&a)).unwrap();
    wait_for("a to know b", || a.peers().known.len() == 1);
    let peers = b.peers();
    let on_b = &peers.known[0];
    assert!(on_b.connected && on_b.kept && on_b.name == "Al's laptop");
    assert!(on_b.offers.is_empty() && !on_b.nameable);
    assert!(b.rename("  ".into()).is_err());
    b.rename("Bea's phone".into()).unwrap();
    assert_eq!(b.peers().name, "Bea's phone");
    wait_for("a to hear b's name", || {
        a.peers().known[0].name == "Bea's phone"
    });

    // connected, they share nothing: each could add the other to the Counter it leads
    let addable = &a.peers().known[0].addable;
    assert_eq!(addable.len(), 1);
    assert_eq!(
        (&addable[0].id, &*addable[0].name),
        (&counter.id, "Counter")
    );
    assert_ne!(b.peers().known[0].addable[0].id, counter.id);

    // once b is a member, b joins it, and gets its entries
    let b_id = b.peers().node_id;
    assert!(a.name_peer(b_id.clone(), "Bea".into()).is_err());
    a.add_member(counter.id.clone(), b_id.clone(), "".into())
        .unwrap();
    assert!(a.peers().known[0].addable.is_empty());
    assert!(
        a.add_member(counter.id.clone(), b_id.clone(), "".into())
            .is_err()
    );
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
    assert_eq!(joined.members[1].name, "Bea's phone");
    assert!(joined.members[1].is_me && joined.members[0].leader);
    assert_eq!(b.peers().known[0].shared, vec!["Counter".to_string()]);

    // the leader names it, which b sees too
    assert!(a.peers().known[0].nameable);
    a.name_peer(b_id.clone(), "Bea".into()).unwrap();
    wait_for("b to see its name", || {
        b.programs()
            .iter()
            .any(|p| p.id == counter.id && p.members[1].name == "Bea")
    });
    assert_eq!(a.peers().known[0].name, "Bea");
    assert_eq!(a.peers().known[0].calls_itself, "Bea's phone");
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
    assert_eq!(
        (edit.author_name.as_str(), edit.from_name.as_str()),
        ("Bea", "Bea")
    );
    assert!(original.author_is_me && original.from_is_me);
    assert_eq!(original.author_name, "Al's laptop");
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

    // a hands it over to b, which leads it from then on; a stays a member
    assert!(
        a.remove_member(counter.id.clone(), a.peers().node_id)
            .is_err()
    );
    a.hand_over(counter.id.clone(), b_id).unwrap();
    wait_for("b to lead it", || {
        b.programs().iter().any(|p| p.id == counter.id && p.leads)
    });
    let led = b
        .programs()
        .into_iter()
        .find(|p| p.id == counter.id)
        .unwrap();
    assert_eq!((led.leader.as_str(), led.members.len()), ("Bea", 2));
    b.delete_entry(entry.id.clone()).unwrap();
    wait_for("a to get the delete", || a.entries(10).unwrap()[0].deleted);
}

/// The leader adds c, which only it is connected to: b, a member already, sees c by the name
/// the leader gave it, and connects to it, so they sync directly.
#[test]
fn members_reach_every_member() {
    let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let (a, b, c) = (
        open(dirs[0].path(), "a"),
        open(dirs[1].path(), "b"),
        open(dirs[2].path(), "c"),
    );
    let counter = a.programs().remove(0).id;
    let id = |app: &RibolitaApp| app.peers().node_id;
    a.add_member(counter.clone(), id(&b), "".into()).unwrap();
    b.add_peer(ticket(&a)).unwrap();
    wait_for("b to join", || b.programs().iter().any(|p| p.id == counter));

    c.add_peer(ticket(&a)).unwrap();
    wait_for("a to know c", || a.peers().known.len() == 2);
    a.add_member(counter.clone(), id(&c), "Cy".into()).unwrap();
    wait_for("b to see c", || {
        b.peers()
            .known
            .iter()
            .any(|p| p.id == id(&c) && p.name == "Cy" && p.kept)
    });
    // c joins from a, then b and c find each other through the network
    wait_for("c to join", || c.programs().iter().any(|p| p.id == counter));
    wait_for("b and c to connect", || {
        b.peers()
            .known
            .iter()
            .any(|p| p.id == id(&c) && p.connected)
    });
}

#[test]
fn finds_devices_on_the_local_network() {
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = (open(dir_a.path(), "a"), open(dir_b.path(), "b"));
    let a_id = a.peers().node_id;

    // b is told about a, and what a has, without being given anything
    wait_for("b to find a", || {
        b.peers().nearby.iter().any(|n| n.id == a_id)
    });
    let peers = b.peers();
    let found = peers.nearby.iter().find(|n| n.id == a_id).unwrap();
    assert_eq!(found.around, vec!["local network".to_string()]);
    assert_eq!((found.name.as_str(), found.others), ("a", 1));

    // adding it by its id alone, as picking it does, reaches it, and it's no longer suggested
    b.add_peer(a_id.clone()).unwrap();
    wait_for("b to connect to a", || {
        b.peers().known.first().is_some_and(|p| p.connected)
    });
    let peers = b.peers();
    assert!(peers.nearby.iter().all(|n| n.id != a_id));
    assert_eq!(peers.known[0].around, vec!["local network".to_string()]);
}
