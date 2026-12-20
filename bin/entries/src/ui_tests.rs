//! Drives the app headlessly over a ledger running almanac's shop example, which it builds
//! for WASM first. Set SHOT_DIR to also save a screenshot at some steps.

use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

use eframe::egui::{Event, Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

use crate::app::App;
use crate::book::Book;
use crate::node::Library;

/// The shop example's state module, built once.
fn shop() -> &'static [u8] {
    static WASM: OnceLock<Vec<u8>> = OnceLock::new();
    WASM.get_or_init(|| build("state_shop"))
}

/// The shop example's forms, built once.
fn shop_forms() -> &'static [u8] {
    static WASM: OnceLock<Vec<u8>> = OnceLock::new();
    WASM.get_or_init(|| build("schema_shop"))
}

/// Founds a ledger, Shop, running the shop example with its forms, in `library`.
fn found_shop(library: &Library, me: &str) -> std::sync::Arc<crate::book::Ledger> {
    let ledger = library.found("Shop", me, shop().to_vec()).unwrap();
    library
        .set_module(
            &ledger.id,
            &almanac::Role::Schema,
            Some(shop_forms().to_vec()),
        )
        .unwrap();
    ledger
}

/// The WASM of a crate of the workspace's, built for its tests.
fn build(package: &str) -> Vec<u8> {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/examples");
    let output = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args(["build", "--release", "-p", package])
        .args([
            "--message-format=json",
            "--target",
            "wasm32-unknown-unknown",
        ])
        .arg("--target-dir")
        .arg(&target)
        .current_dir(&workspace)
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .stderr(std::process::Stdio::inherit())
        .output()
        .expect("running cargo to build an example");
    assert!(output.status.success(), "building {package} failed");
    // where cargo put it, which its config may decide
    let wasm = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|message| message["reason"] == "compiler-artifact")
        .filter_map(|message| message["filenames"].as_array().cloned())
        .flatten()
        .filter_map(|file| file.as_str().map(PathBuf::from))
        .find(|file| file.extension().is_some_and(|ext| ext == "wasm"))
        .unwrap_or_else(|| panic!("cargo didn't say where {package}'s .wasm is"));
    std::fs::read(wasm).unwrap()
}

fn harness(dir: &std::path::Path) -> Harness<'static, App> {
    let author = almanac::Author::from_secret([7; 32]);
    let (library, _) = Library::open(dir, author).unwrap();
    let ledger = found_shop(&library, "me");
    let book = Book::open(ledger);
    Harness::builder()
        .with_size((1100.0, 420.0))
        .with_accessibility_check(false)
        .build_eframe(move |_| App::new(None, Some(book), Default::default()))
}

fn keys(h: &mut Harness<'_, App>, keys: &[Key]) {
    for k in keys {
        h.key_press(*k);
        h.run();
    }
}

fn ctrl(h: &mut Harness<'_, App>, key: Key) {
    h.key_press_modifiers(Modifiers::COMMAND, key);
    h.run();
}

fn type_text(h: &mut Harness<'_, App>, text: &str) {
    for c in text.chars() {
        h.event(Event::Text(c.to_string()));
        h.run();
    }
}

fn shot(h: &mut Harness<'_, App>, name: &str) {
    if let Ok(dir) = std::env::var("SHOT_DIR") {
        h.render()
            .unwrap()
            .save(format!("{dir}/{name}.png"))
            .unwrap();
    }
}

/// Adds an item through a new entry: its kind, then the values the form asks for.
fn add_item(h: &mut Harness<'_, App>, name: &str, price: &str) {
    ctrl(h, Key::Enter);
    type_text(h, "it");
    keys(h, &[Key::Enter]);
    type_text(h, name);
    keys(h, &[Key::Enter]);
    type_text(h, price);
    keys(h, &[Key::Enter]);
    ctrl(h, Key::Enter);
}

#[test]
fn entries_of_a_ledger() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(dir.path());
    h.run();

    // items, through the forms that describe them
    add_item(&mut h, "Rigatoni", "827");
    add_item(&mut h, "Penne", "390");
    let rows = h.state().rows();
    assert_eq!(rows.len(), 2, "{}", h.state().status());
    assert_eq!(
        rows[0].entry.get("name"),
        Some(&rmpv::Value::from("Rigatoni"))
    );
    assert_eq!(rows[0].entry.get("price"), Some(&rmpv::Value::from(827)));

    // a sale: the forms suggest items by name, and what they add up to
    ctrl(&mut h, Key::Enter);
    type_text(&mut h, "sa");
    keys(&mut h, &[Key::Enter]);
    type_text(&mut h, "pen");
    let suggested = h.state().suggestions();
    assert_eq!(
        suggested.first(),
        Some(&(
            r#"{"id":1,"quantity":1}"#.to_string(),
            Some("Penne $3.90".to_string())
        ))
    );
    shot(&mut h, "1-forms-suggestions");
    keys(&mut h, &[Key::ArrowDown, Key::Enter]);
    assert_eq!(
        h.state().suggestions().first(),
        Some(&("390".to_string(), Some("the total, $3.90".to_string())))
    );
    keys(&mut h, &[Key::ArrowDown, Key::Enter]);
    ctrl(&mut h, Key::Enter);
    assert_eq!(h.state().rows().len(), 3, "{}", h.state().status());
    assert!(h.state().rows().iter().all(|r| r.failure.is_none()));

    // the item it sold shows by its name, which the schema says
    h.run();
    assert_eq!(h.state().row_names(2), [Some("Penne".to_string()), None]);

    // the state module rejects a bad value while it's typed
    keys(&mut h, &[Key::End, Key::ArrowLeft]);
    type_text(&mut h, "x");
    let ctx = h.ctx.clone();
    h.state_mut().check_now(&ctx);
    h.run();
    assert!(
        h.state()
            .edit_errors()
            .iter()
            .any(|e| e.contains("actual_paid")),
        "{:?}",
        h.state().edit_errors()
    );
    shot(&mut h, "2-rejected-while-typing");
    keys(&mut h, &[Key::Escape]);

    // deleting the first item renumbers the next, which the sale refers to: it asks first
    ctrl(&mut h, Key::Home);
    h.key_press_modifiers(Modifiers::SHIFT, Key::Delete);
    h.run();
    let consequences = h
        .state()
        .confirming()
        .unwrap_or_else(|| panic!("it didn't ask: {}", h.state().status()))
        .to_vec();
    assert_eq!(consequences.len(), 1);
    assert!(consequences[0].contains("sale /"), "{consequences:?}");
    assert!(
        consequences[0].contains("item not found"),
        "{consequences:?}"
    );
    shot(&mut h, "3-confirm");
    keys(&mut h, &[Key::Escape]);
    assert!(h.state().confirming().is_none());
    assert_eq!(h.state().rows().len(), 3);

    // and does it when told to: the sale stays, rejected
    h.key_press_modifiers(Modifiers::SHIFT, Key::Delete);
    h.run();
    keys(&mut h, &[Key::Enter]);
    let rows = h.state().rows();
    assert_eq!(rows.len(), 2, "{}", h.state().status());
    assert_eq!(rows[1].failure.as_deref(), Some("item not found"));
    shot(&mut h, "4-rejected-entry");

    // search
    ctrl(&mut h, Key::F);
    type_text(&mut h, "penne");
    assert_eq!(h.state().search_matches(), 1);
    keys(&mut h, &[Key::Escape]);

    // filtering, by text and by a field
    ctrl(&mut h, Key::L);
    type_text(&mut h, "penne");
    assert_eq!(h.state().shown().len(), 1, "{:?}", h.state().shown());
    keys(&mut h, &[Key::Escape]);
    assert_eq!(h.state().shown().len(), 2);
    ctrl(&mut h, Key::L);
    type_text(&mut h, "item/ price=390");
    assert_eq!(h.state().shown(), [r#"item / name="Penne" price=390"#]);
    shot(&mut h, "6-filtered");

    // what's changed while filtered stays in sight, once it's saved
    keys(&mut h, &[Key::Enter, Key::ArrowRight, Key::ArrowRight]);
    type_text(&mut h, "400");
    keys(&mut h, &[Key::Enter]);
    assert_eq!(h.state().shown(), [r#"item / name="Penne" price=390"#]);
    ctrl(&mut h, Key::Enter);
    assert_eq!(h.state().shown(), [r#"item / name="Penne" price=400"#]);
}

#[test]
fn inserts_after_an_entry() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(dir.path());
    h.run();
    add_item(&mut h, "Rigatoni", "827");

    // right after the entry it's inserted after, in the same second, unless its time is changed
    ctrl(&mut h, Key::Home);
    ctrl(&mut h, Key::Enter);
    type_text(&mut h, "it");
    keys(&mut h, &[Key::Enter]);
    type_text(&mut h, "Penne");
    keys(&mut h, &[Key::Enter]);
    type_text(&mut h, "390");
    keys(&mut h, &[Key::Enter]);
    ctrl(&mut h, Key::Enter);
    let rows = h.state().rows();
    assert_eq!(rows.len(), 2, "{}", h.state().status());
    assert_eq!(rows[1].entry.get("name"), Some(&rmpv::Value::from("Penne")));
    assert_eq!(rows[1].when, rows[0].when);
    assert!(rows[0].id < rows[1].id);
}

#[test]
fn several_entries_pending_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(dir.path());
    h.run();
    add_item(&mut h, "Rigatoni", "827");

    // a change to an entry waits to be saved
    keys(&mut h, &[Key::Home, Key::ArrowRight, Key::ArrowRight]);
    type_text(&mut h, "900");
    keys(&mut h, &[Key::Enter]);
    assert_eq!(
        h.state().rows()[0].entry.get("price"),
        Some(&rmpv::Value::from(827))
    );
    assert!(h.query_by_label("Discard").is_some());

    // while a new one is started after it
    h.get_by_label("+ Insert entry after this").click();
    h.run();
    type_text(&mut h, "it");
    keys(&mut h, &[Key::Enter]);
    type_text(&mut h, "Penne");
    keys(&mut h, &[Key::Enter]);
    type_text(&mut h, "390");
    keys(&mut h, &[Key::Enter]);
    assert_eq!(h.state().rows().len(), 1);

    // each is saved on its own
    keys(&mut h, &[Key::ArrowUp]);
    ctrl(&mut h, Key::Enter);
    let rows = h.state().rows();
    assert_eq!(rows.len(), 1, "{}", h.state().status());
    assert_eq!(rows[0].entry.get("price"), Some(&rmpv::Value::from(900)));
    assert!(h.query_by_label("Discard").is_none());
    keys(&mut h, &[Key::ArrowDown]);
    assert!(h.query_by_label("Discard").is_some());
    ctrl(&mut h, Key::Enter);
    assert_eq!(h.state().rows().len(), 2, "{}", h.state().status());

    // and discarded on its own
    keys(
        &mut h,
        &[Key::ArrowUp, Key::Home, Key::ArrowRight, Key::ArrowRight],
    );
    type_text(&mut h, "1000");
    keys(&mut h, &[Key::Enter]);
    h.get_by_label("Discard").click();
    h.run();
    assert!(h.query_by_label("Discard").is_none());
    assert_eq!(
        h.state().rows()[0].entry.get("price"),
        Some(&rmpv::Value::from(900))
    );

    // what's being typed stays pending when another entry is started
    type_text(&mut h, "1000");
    h.get_by_label("+ Insert entry after this").click();
    h.run();
    keys(&mut h, &[Key::Escape, Key::ArrowUp]);
    assert!(h.query_by_label("Discard").is_some());
    ctrl(&mut h, Key::Enter);
    assert_eq!(
        h.state().rows()[0].entry.get("price"),
        Some(&rmpv::Value::from(1000))
    );
}

/// Waits up to 30 seconds for `done`.
fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !done() {
        assert!(start.elapsed().as_secs() < 30, "timed out waiting: {what}");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// A ledger made elsewhere (a almanac app, which runs the same node) is joined once its
/// leader makes this peer a member, and they sync.
#[test]
fn joins_a_ledger_and_syncs() {
    use crate::book::Change;
    use crate::model::{Entry, Field};

    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let leader = crate::node::Node::open(a.path(), "leader").unwrap();
    let member = crate::node::Node::open(b.path(), "member").unwrap();
    let ledger = found_shop(&leader.library, "leader");
    let invite = almanac_node::Invite {
        ledger: ledger.id,
        nonce: leader.library.invite(&ledger.id).unwrap(),
        leader: leader.id(),
        relay: None,
    };

    // the member joins with the leader's invite, once it reaches it
    eventually("the leader's address", || !leader.ticket().is_empty());
    member.connect(&leader.ticket()).unwrap();
    eventually("reaching the leader", || member.connected() == 1);
    member.join(&invite.to_string()).unwrap();
    eventually("joining", || member.library.contains(&ledger.id));
    assert!(member.join(&invite.to_string()).is_err());

    let item = Entry {
        kind: "item".into(),
        fields: vec![
            Field {
                key: "name".into(),
                value: "Rigatoni".into(),
            },
            Field {
                key: "price".into(),
                value: 827.into(),
            },
        ],
    };
    Book::open(ledger.clone())
        .apply(&Change::Add(item.clone(), None))
        .unwrap();
    leader.changed_here(ledger.id);
    let there = Book::open(member.library.get(&ledger.id).unwrap());
    assert!(there.schema.kind("sale").is_some());
    eventually("the entry", || there.rows().unwrap().len() == 1);
    assert_eq!(there.rows().unwrap()[0].entry, item);
    assert!(member.take_changed());
}

#[test]
fn without_a_ledger_it_waits_to_join_one() {
    let dir = tempfile::tempdir().unwrap();
    let node = crate::node::Node::open(dir.path(), "new").unwrap();
    let id = node.id().to_string();
    let mut h = Harness::builder()
        .with_size((900.0, 300.0))
        .with_accessibility_check(false)
        .build_eframe(move |_| App::new(Some(node), None, Default::default()));
    h.run();
    h.get_by_label(&id);
    assert!(h.query_by_label("Found").is_none());
    shot(&mut h, "5-welcome");
}
