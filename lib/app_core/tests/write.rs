//! A model (a scripted provider) writing a UI of a ledger the app leads, through the interface the
//! UI uses: the account is added and every use takes its model, the model compiles the UI and
//! saves it, and the ledger has it. Needs the wasm SDK `just wasm-sdk` builds, and is skipped
//! without it.

use rigatonn_app_core::{AppListener, RigatonnApp, testing::state};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

const UI: &str = include_str!("../../../wasm/uis/counter/src/lib.rs");

struct Quiet;

impl AppListener for Quiet {
    fn changed(&self) {}
}

/// An API at the address returned that answers each request with the next of `bodies`.
fn provider(bodies: Vec<Value>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for (body, stream) in bodies.into_iter().zip(listener.incoming()) {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut request = vec![0; length];
            reader.read_exact(&mut request).unwrap();
            let body = body.to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                 connection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    format!("http://127.0.0.1:{port}/v1")
}

fn call(name: &str, arguments: Value) -> Value {
    json!({ "choices": [{ "message": { "content": null, "tool_calls": [{
        "id": "c0", "type": "function",
        "function": { "name": name, "arguments": arguments.to_string() },
    }] } }] })
}

#[test]
fn a_model_writes_a_ui() {
    let sdk = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/wasm-sdk");
    if !sdk.join("externs").exists() {
        return eprintln!("skipped: no wasm SDK in {}", sdk.display());
    }
    // SAFETY: this test binary has no other test, nor threads yet, to read the environment
    unsafe { std::env::set_var("RIGATONN_WASM_SDK", &sdk) };
    let dir = tempfile::tempdir().unwrap();
    let data = Some(dir.path().to_string_lossy().into());
    let app = RigatonnApp::open(data, "desk".into(), false, Arc::new(Quiet)).unwrap();
    let id = app.found_ledger("Score".into(), state("counter")).unwrap();
    assert!(app.writing().unavailable.is_none());
    assert!(
        app.write_module(id.clone(), "ui".into(), "".into(), "show it".into())
            .is_err()
    );

    let url = provider(vec![
        json!({ "data": [{ "id": "scripted" }] }),
        call("compile", json!({ "source": UI })),
        call("save", json!({ "name": "Tally" })),
        json!({ "choices": [{ "message": { "content": "It shows the count." } }] }),
    ]);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime
        .block_on(app.save_account(
            "".into(),
            "".into(),
            "custom".into(),
            url,
            "openai".into(),
            "".into(),
        ))
        .unwrap();
    app.write_module(id.clone(), "ui".into(), "".into(), "show the count".into())
        .unwrap();
    assert!(app.writing().busy);
    let start = Instant::now();
    while app.writing().busy {
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "it's still writing"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let writing = app.writing();
    assert_eq!(writing.result, Some(Ok("the UI Tally".to_string())));
    assert!(
        writing
            .log
            .iter()
            .any(|l| l.step && l.text == "Compiled it")
    );
    assert!(
        writing
            .log
            .iter()
            .any(|l| !l.step && l.text == "It shows the count.")
    );
    let ledger = app.ledgers().into_iter().find(|l| l.id == id).unwrap();
    assert_eq!(ledger.uis, ["Tally"]);
    assert_eq!(
        std::fs::read_dir(dir.path().join("sources"))
            .unwrap()
            .count(),
        1
    );
}
