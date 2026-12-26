//! The app with a ledger running the counter example (`just test-app`), headless: what it draws comes from Rust,
//! and clicks and typing go back to it. With `SNAPSHOTS` set to a folder, each screen is saved
//! there as a PNG too.

use std::time::{Duration, Instant};

use freya::prelude::*;
use freya_testing::{TestingNode, TestingRunner};
use almanac_app::Options;
use almanac_app_core::testing;

const WAIT: Duration = Duration::from_secs(5);

/// The label or paragraph (selectable text) saying exactly `text` (or containing it, with
/// `substring`).
fn find(test: &TestingRunner, text: &str, substring: bool) -> Option<TestingNode> {
    test.find(|node, element| {
        let said = Label::try_downcast(element)
            .map(|l| l.text.to_string())
            .or_else(|| {
                Paragraph::try_downcast(element)
                    .map(|p| p.spans.iter().map(|s| s.text.as_ref()).collect::<String>())
            })?;
        let found = if substring {
            said.contains(text)
        } else {
            said == text
        };
        found.then_some(node)
    })
}

fn shows(test: &TestingRunner, text: &str) -> bool {
    find(test, text, false).is_some()
}

fn wait_for(test: &mut TestingRunner, text: &str, substring: bool) {
    let start = Instant::now();
    while find(test, text, substring).is_none() {
        assert!(start.elapsed() < WAIT, "nothing shows {text:?}");
        test.poll(Duration::from_millis(10), Duration::from_millis(50));
    }
}

fn center(node: &TestingNode) -> (f64, f64) {
    let area = node.layout().area;
    let c = area.center();
    (c.x as f64, c.y as f64)
}

fn click(test: &mut TestingRunner, text: &str) {
    let node = find(test, text, false).unwrap_or_else(|| panic!("nothing says {text:?}"));
    test.click_at(center(&node));
    test.poll(Duration::from_millis(10), Duration::from_millis(50));
}

/// Replaces what the field labelled `name` holds with `text`.
fn type_into(test: &mut TestingRunner, name: &str, old: &str, text: &str) {
    let field = find(test, name, false).unwrap_or_else(|| panic!("no field {name:?}"));
    let (x, y) = center(&field);
    // the input is under its label
    let below = field.layout().area.height() as f64 / 2. + 20.;
    test.click_at((x, y + below));
    test.press_key(Key::Named(NamedKey::End));
    for _ in 0..old.chars().count() {
        test.press_key(Key::Named(NamedKey::Backspace));
    }
    test.write_text(text);
    test.poll(Duration::from_millis(10), Duration::from_millis(50));
}

fn snapshot(test: &mut TestingRunner, name: &str) {
    if let Some(dir) = std::env::var_os("SNAPSHOTS") {
        test.render_to_file(std::path::Path::new(&dir).join(format!("{name}.png")));
    }
}

#[test]
fn counts_through_rust() {
    let dir = tempfile::tempdir().unwrap();
    testing::found(
        dir.path(),
        "Score",
        testing::state("counter"),
        vec![("Counter", testing::view("counter"))],
    );
    let options = Options {
        data_dir: Some(dir.path().to_string_lossy().into_owned()),
        bluetooth: Some(false),
        name: Some("Desk".into()),
        language: Some(almanac_app::Language::English),
    };
    let (mut test, _) = TestingRunner::new(
        almanac_app::app,
        (720., 1400.).into(),
        move |runner| runner.provide_root_context(move || options.clone()),
        1.,
    );
    test.sync_and_update();

    wait_for(&mut test, "Count: 0", false);
    snapshot(&mut test, "view");
    // the state module adds an entry, and redraws for it a moment later
    click(&mut test, "+ 1");
    wait_for(&mut test, "Count: 1", false);

    type_into(&mut test, "Amount", "1", "5");
    wait_for(&mut test, "+ 5", false);
    click(&mut test, "+ 5");
    wait_for(&mut test, "Count: 6", false);

    // a local patch, without the view
    click(&mut test, "Reset amount");
    wait_for(&mut test, "+ 1", false);

    // what the state module rejects comes back to it
    type_into(&mut test, "Amount", "1", "2.5");
    wait_for(&mut test, "+ 2.5", false);
    click(&mut test, "+ 2.5");
    wait_for(
        &mut test,
        "Couldn't change the counter: amount must be an integer",
        false,
    );

    // the entries, newest first, each a line that opens; the filters are folded away
    click(&mut test, "Entries");
    wait_for(&mut test, "amount: 5", false);
    snapshot(&mut test, "entries");
    assert!(!shows(&test, "Kinds"));
    click(&mut test, "▸ Filters");
    wait_for(&mut test, "Newest first", false);
    click(&mut test, "▾ Filters");
    click(&mut test, "amount: 5");
    click(&mut test, "Edit");
    let values = find(&test, "Values (JSON)", false).expect("the values field");
    let (x, y) = center(&values);
    test.click_at((x, y + 40.));
    // a multiline field: clear it all
    for _ in 0..40 {
        test.press_key(Key::Named(NamedKey::Delete));
        test.press_key(Key::Named(NamedKey::Backspace));
    }
    test.write_text("{\"amount\": 10}");
    test.poll(Duration::from_millis(10), Duration::from_millis(50));
    click(&mut test, "Save as a new version");
    wait_for(&mut test, "amount: 10", false);
    click(&mut test, "History");
    wait_for(&mut test, "v1: increase (current)", false);
    snapshot(&mut test, "history");

    // a deleted entry shows again, as it was, when the filters ask for deleted ones
    click(&mut test, "Delete");
    let start = Instant::now();
    while shows(&test, "amount: 10") {
        assert!(start.elapsed() < WAIT, "the deleted entry still shows");
        test.poll(Duration::from_millis(10), Duration::from_millis(50));
    }
    click(&mut test, "▸ Filters");
    click(&mut test, "Show deleted");
    wait_for(&mut test, "amount: 10", false);
    wait_for(&mut test, " · deleted", true);
    click(&mut test, "Hide deleted");
    click(&mut test, "▾ Filters");

    // the peers, where the leader invites devices
    click(&mut test, "Peers");
    wait_for(&mut test, "Desk", false);
    snapshot(&mut test, "peers");
    assert!(!shows(&test, "Join a ledger"));
    click(&mut test, "Make an invite");
    wait_for(&mut test, "New invite", false);
    // this device renames itself
    click(&mut test, "Rename");
    type_into(&mut test, "Name", "Desk", "Big desk");
    click(&mut test, "Save");
    wait_for(&mut test, "Big desk", false);

    click(&mut test, "Settings");
    wait_for(&mut test, "Score (open)", false);
    snapshot(&mut test, "ledgers");
    assert!(shows(&test, "Update state module…"));
    assert!(shows(&test, "Led by Big desk. This device is one of its leaders."));
    assert!(shows(&test, "No other members."));
    // the rule, members taken out and new ledgers are the admin app's
    assert!(!shows(&test, "Rule") && !shows(&test, "New ledger…"));

    // joining another ledger: Rust checks what's entered
    click(&mut test, "Join a ledger");
    wait_for(&mut test, "Paste", false);
    click(&mut test, "Join");
    wait_for(&mut test, "isn't an invite", true);
    click(&mut test, "‹ Back");
    wait_for(&mut test, "Score (open)", false);
}
