//! Two apps on this machine, through the interface the UI uses: one adds the other by its
//! ticket, entries and their versions sync both ways, and a program one has can be fetched by
//! the other (`just test-ui`, with the counter built in).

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
    assert_eq!(a.programs().len(), 1);
    assert_eq!(a.programs()[0].id, b.programs()[0].id);

    press(&a, "+ 1");
    wait_for("the entry", || a.entries(10).unwrap().len() == 1);

    // b adds a by its ticket, once a knows its own addresses
    wait_for("a's addresses", || {
        let ticket: iroh_tickets::endpoint::EndpointTicket = a.peers().ticket.parse().unwrap();
        !ticket.endpoint_addr().is_empty()
    });
    b.add_peer(a.peers().ticket, "A".into(), None).unwrap();
    wait_for("b to get a's entry", || b.entries(10).unwrap().len() == 1);
    let peers = b.peers();
    assert_eq!(peers.known.len(), 1);
    let on_b = &peers.known[0];
    assert!(on_b.connected && on_b.kept && on_b.label == "A");
    assert_eq!(on_b.shared, vec!["Counter".to_string()]);
    // a met b
    wait_for("a to know b", || a.peers().known.len() == 1);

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

    // a program only a has is offered to b, which can fetch it
    let other = format!("{};; another", ribolita::testing::COUNTER_WAT).into_bytes();
    let id = a.import_program("Other".into(), other).unwrap();
    wait_for("b to see the offer", || {
        b.peers().known[0]
            .offers
            .iter()
            .any(|o| o.id == id && !o.update)
    });
    b.fetch_program(b.peers().known[0].id.clone(), id.clone())
        .unwrap();
    wait_for("b to get it", || b.programs().iter().any(|p| p.id == id));
    let fetched = b.programs().into_iter().find(|p| p.id == id).unwrap();
    assert_eq!(fetched.name, "Other");
    assert!(!fetched.selected);
    wait_for("b to have nothing more to get", || {
        b.peers().known[0].offers.is_empty()
    });

    // a updates the built-in program: its entries stay, and b can get the new module
    let counter = a
        .programs()
        .into_iter()
        .find(|p| p.name == "Counter")
        .unwrap();
    let newer = format!("{};; newer", ribolita::testing::COUNTER_WAT).into_bytes();
    assert_eq!(a.update_program(counter.id.clone(), newer).unwrap(), 0);
    let updated = a
        .programs()
        .into_iter()
        .find(|p| p.id == counter.id)
        .unwrap();
    assert_ne!(updated.module, counter.module);
    assert_eq!(updated.entries, counter.entries);
    wait_for("b to see the update", || {
        b.peers().known[0]
            .offers
            .iter()
            .any(|o| o.id == counter.id && o.update)
    });
    b.fetch_program(b.peers().known[0].id.clone(), counter.id.clone())
        .unwrap();
    wait_for("b to update it", || {
        b.programs()
            .iter()
            .any(|p| p.id == counter.id && p.module == updated.module)
    });
    assert_eq!(b.programs().len(), 2);
}
