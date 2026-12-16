//! Two apps on this machine, through the interface the UI uses: one adds the other by its
//! ticket, and is added back, the leader of a ledger makes the other a member (only once both
//! added each other), which joins it, entries and their
//! versions sync both ways, and the member follows the leader's state module; the members
//! a leader adds, by the names it gives them, reach every member; and they find each other on
//! the local network (`just test-views`).

use rigatonn_app_core::{
    AppListener, Input, LedgerView, RigatonnApp, Role, Widget,
    testing::{self, state, view},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

struct Quiet;

impl AppListener for Quiet {
    fn changed(&self) {}
}

fn open(dir: &std::path::Path, name: &str) -> Arc<RigatonnApp> {
    let dir = Some(dir.to_string_lossy().into());
    RigatonnApp::open(dir, name.into(), false, Arc::new(Quiet)).unwrap()
}

/// Opens an app called `name` in `dir`, which leads a ledger, Score, running the counter example
/// with its view: founded in its data before it opens, as apps don't found ledgers.
fn open_leading(dir: &std::path::Path, name: &str) -> (Arc<RigatonnApp>, LedgerView) {
    let views = vec![("Counter", view("counter"))];
    testing::found(dir, "Score", state("counter"), views);
    let app = open(dir, name);
    let counter = app.ledgers().remove(0);
    (app, counter)
}

fn ledger(app: &RigatonnApp, id: &str) -> Option<LedgerView> {
    app.ledgers().into_iter().find(|l| l.id == id)
}

/// Waits until `app` can be added by its ticket: it knows its own addresses.
fn ticket(app: &RigatonnApp) -> String {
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

fn press(app: &RigatonnApp, label: &str) {
    let shown = app.view();
    let id = shown
        .tree
        .elements
        .iter()
        .find(|(_, w)| matches!(w, Widget::Button { label: l, .. } if l == label))
        .unwrap_or_else(|| panic!("no button {label}"))
        .0
        .clone();
    app.view_engine().expect("a view").input(&id, Input::Press);
}

#[test]
fn two_devices_sync() {
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    // each leads a ledger of its own, as its only member, and its view runs
    let (a, counter) = open_leading(dir_a.path(), "Al's laptop");
    let (b, b_counter) = open_leading(dir_b.path(), "phone");
    assert!(counter.leads && counter.name == "Score" && counter.selected);
    assert_eq!(counter.views, ["Counter"]);
    assert_eq!(counter.leader, "Al's laptop");
    assert_eq!(counter.members.len(), 1);
    assert_ne!(counter.id, b_counter.id);
    let shown = a.view();
    assert_eq!(shown.ledger.as_deref(), Some("Score"));
    assert_eq!(shown.view_name.as_deref(), Some("Counter"));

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

    // b added a, but a didn't add b: neither can make the other a member yet
    let b_id = b.peers().node_id;
    wait_for("a to hear b added it", || a.peers().known[0].added_you);
    let on_a = &a.peers().known[0];
    assert!(!on_a.added && on_a.addable.is_empty());
    assert!(b.peers().known[0].addable.is_empty());
    assert!(
        a.add_member(counter.id.clone(), b_id.clone(), "".into())
            .is_err()
    );

    // once a adds b back, each could add the other to the Score it leads
    a.add_peer(b_id.clone()).unwrap();
    wait_for("b to hear a added it", || b.peers().known[0].added_you);
    let addable = &a.peers().known[0].addable;
    assert_eq!(addable.len(), 1);
    assert_eq!((&addable[0].id, &*addable[0].name), (&counter.id, "Score"));
    assert_ne!(b.peers().known[0].addable[0].id, counter.id);

    // once b is a member, b joins it, and gets its entries
    assert!(a.name_peer(b_id.clone(), "Bea".into()).is_err());
    a.add_member(counter.id.clone(), b_id.clone(), "".into())
        .unwrap();
    assert!(a.peers().known[0].addable.is_empty());
    assert!(
        a.add_member(counter.id.clone(), b_id.clone(), "".into())
            .is_err()
    );
    wait_for("b to join it", || ledger(&b, &counter.id).is_some());
    b.select_ledger(counter.id.clone()).unwrap();
    wait_for("b to get a's entry", || b.entries(10).unwrap().len() == 1);
    let joined = ledger(&b, &counter.id).unwrap();
    assert_eq!(joined.state, counter.state);
    assert!(!joined.leads);
    assert_eq!(joined.members[1].name, "Bea's phone");
    assert!(joined.members[1].is_me && joined.members[0].leader);
    assert_eq!(b.peers().known[0].shared, vec!["Score".to_string()]);

    // the leader names it, which b sees too
    assert!(a.peers().known[0].nameable);
    a.name_peer(b_id.clone(), "Bea".into()).unwrap();
    wait_for("b to see its name", || {
        ledger(&b, &counter.id).unwrap().members[1].name == "Bea"
    });
    assert_eq!(a.peers().known[0].name, "Bea");
    assert_eq!(a.peers().known[0].calls_itself, "Bea's phone");
    // only the leader changes it
    assert!(b.rename_ledger(counter.id.clone(), "Mine".into()).is_err());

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
            .tree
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

    // a adds another view, which b gets, and can switch to; then a takes it out
    let again = Role::View("Again".into());
    assert!(
        b.set_module(counter.id.clone(), again.clone(), Some(view("counter")))
            .is_err()
    );
    a.set_module(counter.id.clone(), again.clone(), Some(view("counter")))
        .unwrap();
    wait_for("b to get the view", || {
        ledger(&b, &counter.id).unwrap().views == ["Counter", "Again"]
    });
    assert!(b.select_view(counter.id.clone(), "Other".into()).is_err());
    b.select_view(counter.id.clone(), "Again".into()).unwrap();
    let shown = b.view();
    assert_eq!(shown.view_name.as_deref(), Some("Again"));
    assert_eq!(shown.views, ["Counter", "Again"]);
    a.set_module(counter.id.clone(), again, None).unwrap();
    wait_for("b to drop it", || {
        b.view().view_name.as_deref() == Some("Counter")
    });

    // a runs another build, which rejects every entry: b follows, keeping the entry, and sees
    // it rejected
    let strict = rigatonn::testing::COUNTER_WAT.replace("(i32.const 100)", "(i32.const 1)");
    assert!(
        b.update_state(counter.id.clone(), strict.clone().into_bytes())
            .is_err()
    );
    assert_eq!(
        a.update_state(counter.id.clone(), strict.into_bytes())
            .unwrap(),
        1
    );
    let updated = ledger(&a, &counter.id).unwrap();
    assert!(updated.state != counter.state && updated.views == ["Counter"]);
    wait_for("b to follow", || {
        ledger(&b, &counter.id).unwrap().state == updated.state
    });
    wait_for("b to see it rejected", || {
        b.entries(10).unwrap()[0].failure.is_some()
    });
    assert_eq!(b.entries(10).unwrap().len(), 1);

    let entry = &b.entries(10).unwrap()[0];

    // a offers it to b, which leads it once it takes it; a stays a member
    a.hand_over(counter.id.clone(), b_id).unwrap();
    wait_for("b to be offered it", || {
        ledger(&b, &counter.id).unwrap().offered_to_me
    });
    assert!(!ledger(&b, &counter.id).unwrap().leads);
    assert!(ledger(&a, &counter.id).unwrap().leads);
    b.take_over(counter.id.clone()).unwrap();
    assert!(ledger(&b, &counter.id).unwrap().leads);
    wait_for("a to follow", || !ledger(&a, &counter.id).unwrap().leads);
    let led = ledger(&b, &counter.id).unwrap();
    assert_eq!((led.leader.as_str(), led.members.len()), ("Bea", 2));
    b.delete_entry(entry.id.clone()).unwrap();
    wait_for("a to get the delete", || a.entries(10).unwrap()[0].deleted);
}

/// The leader adds c, which only it is connected to: b, a member already, sees c by the name
/// the leader gave it, and connects to it, so they sync directly.
#[test]
fn members_reach_every_member() {
    let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let (a, counter) = open_leading(dirs[0].path(), "a");
    let (b, c) = (open(dirs[1].path(), "b"), open(dirs[2].path(), "c"));
    let counter = counter.id;
    let id = |app: &RigatonnApp| app.peers().node_id;
    // a and each of the others add each other before either is a member
    let added_each_other = |other: &RigatonnApp| {
        a.add_peer(id(other)).unwrap();
        wait_for("a and it to add each other", || {
            a.peers()
                .known
                .iter()
                .any(|p| p.id == id(other) && !p.addable.is_empty())
        });
    };
    b.add_peer(ticket(&a)).unwrap();
    wait_for("a to know b", || a.peers().known.len() == 1);
    added_each_other(&b);
    a.add_member(counter.clone(), id(&b), "".into()).unwrap();
    wait_for("b to join", || ledger(&b, &counter).is_some());

    c.add_peer(ticket(&a)).unwrap();
    wait_for("a to know c", || a.peers().known.len() == 2);
    added_each_other(&c);
    a.add_member(counter.clone(), id(&c), "Cy".into()).unwrap();
    wait_for("b to see c", || {
        b.peers()
            .known
            .iter()
            .any(|p| p.id == id(&c) && p.name == "Cy" && p.kept)
    });
    // c joins from a, then b and c find each other through the network
    wait_for("c to join", || ledger(&c, &counter).is_some());
    wait_for("b and c to connect", || {
        b.peers()
            .known
            .iter()
            .any(|p| p.id == id(&c) && p.connected)
    });

    c.remove_ledger(counter.clone()).unwrap();
    assert!(c.peers().known.is_empty());
}

#[test]
fn finds_devices_on_the_local_network() {
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, _) = open_leading(dir_a.path(), "a");
    let b = open(dir_b.path(), "b");
    let a_id = a.peers().node_id;

    // b is told about a, and what a has (as it changes), without being given anything
    wait_for("b to find a, with its ledger", || {
        b.peers()
            .nearby
            .iter()
            .any(|n| n.id == a_id && n.others == 1)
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
