//! The whole loop with the counter example (`just test-views`): its view sends its elements, buttons
//! fire actions that become entries, and the view redraws for the state they changed.

use rigatonn::{Author, MemStore, Module, ModuleHash, RunEnvironment, testing::ledger_where};
use rigatonn_app_core::{
    Engine, Input, Widget,
    testing::{state, view},
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(3);

fn label(widget: &Widget) -> Option<&str> {
    match widget {
        Widget::Text { text, .. } | Widget::Notice { text, .. } => Some(text),
        Widget::Button { label, .. } => Some(label),
        Widget::Input { label, .. } => label.as_deref(),
        _ => None,
    }
}

/// The id of the element labelled `text` that `kind` accepts.
fn id(engine: &Engine<MemStore>, text: &str, kind: fn(&Widget) -> bool) -> String {
    let (view, _) = engine.view();
    view.elements
        .iter()
        .find(|(_, w)| kind(w) && label(w) == Some(text))
        .unwrap_or_else(|| panic!("nothing labelled {text}"))
        .0
        .clone()
}

fn button(w: &Widget) -> bool {
    matches!(w, Widget::Button { .. })
}

fn field(w: &Widget) -> bool {
    matches!(w, Widget::Input { .. })
}

fn shows(engine: &Engine<MemStore>, text: &str) -> bool {
    let (view, status) = engine.view();
    status == text || view.elements.values().any(|w| label(w) == Some(text))
}

fn wait_for(engine: &Engine<MemStore>, text: &str) -> bool {
    let start = Instant::now();
    while start.elapsed() < WAIT {
        if shows(engine, text) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn counter_round_trip() {
    let (wasm, view) = (state("counter"), view("counter"));
    let author = Author::from_secret([1; 32]);
    let chain = ledger_where(&author, &wasm, |c| {
        c.views.push(Module::new("Counter", &view))
    });
    let modules = [&wasm, &view]
        .map(|w| (ModuleHash::of(w), w.clone()))
        .into();
    let env = RunEnvironment::<MemStore>::join(std::path::Path::new(""), &modules, author, chain)
        .unwrap();
    let env = Arc::new(Mutex::new(env));
    let local_changes = Arc::new(AtomicUsize::new(0));
    let redraws = Arc::new(AtomicUsize::new(0));
    let (counted, redrawn) = (local_changes.clone(), redraws.clone());
    let engine = Engine::start(
        env.clone(),
        Some("Counter".into()),
        move || {
            counted.fetch_add(1, Ordering::SeqCst);
        },
        move || {
            redrawn.fetch_add(1, Ordering::SeqCst);
        },
    );

    assert!(shows(&engine, "Count: 0"));

    // an action the view turns into an entry, then redraws for
    engine.input(&id(&engine, "+ 1", button), Input::Press);
    assert!(wait_for(&engine, "Count: 1"));
    assert_eq!(local_changes.load(Ordering::SeqCst), 1);
    assert!(redraws.load(Ordering::SeqCst) >= 1);

    let amount = id(&engine, "Amount", field);
    // typing changes what's drawn without the state module, so renderers must hear of it too
    let revision = engine.revision();
    engine.input(&amount, Input::Text { value: "5".into() });
    assert_ne!(engine.revision(), revision);
    engine.input(&id(&engine, "+ 5", button), Input::Press);
    assert!(wait_for(&engine, "Count: 6"));

    // a local patch: the renderer handles it without the view
    engine.input(&id(&engine, "Reset amount", button), Input::Press);
    id(&engine, "+ 1", button);

    // an entry the state module rejects comes back to the view
    engine.input(
        &amount,
        Input::Text {
            value: "2.5".into(),
        },
    );
    engine.input(&id(&engine, "+ 2.5", button), Input::Press);
    assert!(wait_for(
        &engine,
        "Couldn't change the counter: amount must be an integer"
    ));
    assert_eq!(local_changes.load(Ordering::SeqCst), 2);

    // no amount, no buttons
    engine.input(&amount, Input::Text { value: "".into() });
    let (view, _) = engine.view();
    assert!(matches!(
        view.elements[&id(&engine, "+", button)],
        Widget::Button { enabled: false, .. }
    ));

    let state = env.lock().unwrap().state_json("").unwrap();
    assert_eq!(state, serde_json::json!({ "counter": 6 }));
}
