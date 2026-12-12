//! The accounts with providers of models, through the interface the UI uses: the one provider
//! dictation had before becomes an account, two accounts of one provider live side by side, each
//! use picks a model (typed, when an account doesn't list them), and a ledger's leader shares an
//! account with a member, which joins its pool, until the leader stops sharing it.

use rigatonn_app_core::{
    AiView, AppListener, RigatonnApp, Role,
    testing::{state, ui},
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

fn block<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

fn pick<'a>(ai: &'a AiView, what: &str) -> (&'a str, &'a str) {
    let used = ai.uses.iter().find(|u| u.id == what).unwrap();
    (used.account.as_deref().unwrap_or(""), &used.model)
}

/// No provider answers here, so it lists no models.
const NOBODY: &str = "http://127.0.0.1:1/v1";

#[test]
fn accounts_picks_and_sharing() {
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(
        dir_a.path().join("assistant.json"),
        r#"{"provider":"ppq","base_url":"https://api.ppq.ai/v1","wire":"openai",
            "api_key":"old-key","model":"gpt-x","models":["gpt-x","gpt-y"]}"#,
    )
    .unwrap();
    let (a, b) = (open(dir_a.path(), "a"), open(dir_b.path(), "b"));

    // the provider dictation had is an account every use takes, but speech, which it can't do
    let ai = a.ai();
    assert!(!dir_a.path().join("assistant.json").exists());
    assert_eq!(ai.accounts.len(), 1);
    let old = ai.accounts[0].clone();
    assert_eq!(old.label, "PayPerQ (ppq.ai)");
    assert!(old.has_key && old.listed && old.shared_by.is_empty());
    assert_eq!(old.suggestions, ["gpt-x", "gpt-y"]);
    assert!(ai.uses.iter().all(|u| if u.id == "speech" {
        u.account.is_none()
    } else {
        u.account.as_ref() == Some(&old.id) && u.model == "gpt-x"
    }));

    // a second account, which lists no models: saved all the same, its model typed
    let note = block(a.save_account(
        "".into(),
        "lab".into(),
        "custom".into(),
        NOBODY.into(),
        "openai".into(),
        "lab-key".into(),
    ))
    .unwrap();
    assert!(note.contains("type the one to use"), "{note}");
    let lab = a.ai().accounts[1].clone();
    assert!(!lab.listed && lab.label == "lab");
    assert!(
        a.pick_model("views".into(), lab.id.clone(), "  ".into())
            .is_err()
    );
    a.pick_model("views".into(), lab.id.clone(), "llama-70b".into())
        .unwrap();
    let ai = a.ai();
    assert_eq!(pick(&ai, "views"), (lab.id.as_str(), "llama-70b"));
    assert_eq!(pick(&ai, "states"), (old.id.as_str(), "gpt-x"));
    assert_eq!(ai.accounts[1].suggestions, ["llama-70b"]);

    // a leads a ledger, and shares the lab account with its members
    let id = a.found_ledger("Score".into(), state("counter")).unwrap();
    a.set_module(id.clone(), Role::Ui("Counter".into()), Some(ui("counter")))
        .unwrap();
    a.share_account(id.clone(), lab.id.clone(), true).unwrap();
    let score = a.ledgers().into_iter().find(|l| l.id == id).unwrap();
    assert_eq!(score.ai, [lab.id.clone()]);
    // its own, shared or not, is listed once
    assert_eq!(a.ai().accounts.len(), 2);

    // b joins, and has it too, with the model a used last suggested
    b.add_peer(a.peers().ticket).unwrap();
    a.add_member(id.clone(), b.peers().node_id, "Bea".into())
        .unwrap();
    wait_for("b to join", || b.ledgers().iter().any(|l| l.id == id));
    let ai = b.ai();
    assert_eq!(ai.accounts.len(), 1);
    let lent = &ai.accounts[0];
    assert_eq!(
        (lent.id.as_str(), lent.label.as_str()),
        (lab.id.as_str(), "lab")
    );
    assert_eq!(lent.shared_by, ["Score"]);
    assert_eq!(lent.suggestions, ["llama-70b"]);
    assert!(lent.has_key);
    b.pick_model("dictation".into(), lab.id.clone(), "llama-70b".into())
        .unwrap();
    // b keeps its pick, not the key, which stays in the ledger's config
    let saved = std::fs::read_to_string(dir_b.path().join("ai.json")).unwrap();
    assert!(saved.contains("llama-70b") && !saved.contains("lab-key"));
    assert!(b.remove_account(lab.id.clone()).is_ok());
    assert_eq!(
        b.ai().accounts.len(),
        1,
        "shared accounts are the leader's to drop"
    );

    // once a stops sharing it, b's dictation has no model
    a.share_account(id.clone(), lab.id.clone(), false).unwrap();
    wait_for("b to stop having it", || b.ai().accounts.is_empty());
    b.select_ledger(id.clone()).unwrap();
    let err = block(b.dictate("one more".into(), rigatonn_app_core::DictateMode::Add));
    assert!(err.unwrap_err().to_string().contains("Pick a model"));

    // removing an account stops the ledgers a leads sharing it
    a.share_account(id.clone(), lab.id.clone(), true).unwrap();
    a.remove_account(lab.id.clone()).unwrap();
    let score = a.ledgers().into_iter().find(|l| l.id == id).unwrap();
    assert!(score.ai.is_empty());
    assert!(
        a.ai()
            .uses
            .iter()
            .all(|u| u.account.as_ref() != Some(&lab.id))
    );
    assert!(a.share_account(id, lab.id, true).is_err());
}
