//! A model (a scripted provider) writing a UI of a ledger the peer leads: it compiles it and saves
//! it, which names it in the ledger's config and keeps its source, and the next change to it
//! starts from that source. Needs the wasm SDK `just wasm-sdk` builds, and is skipped without it.

use rigatonn::{Author, MdbxStore, ModuleHash};
use rigatonn_node::Library;
use rigatonn_write::{
    agent::Event,
    compile::Toolchain,
    ledger::{self, Sources, What, Writing},
    llm::{Client, Provider, Wire},
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    sync::{Arc, Mutex},
};

const UI: &str = include_str!("../../../wasm/uis/counter/src/lib.rs");

/// A provider speaking OpenAI's chat completions that answers `replies` in order, and keeps the
/// requests it got.
fn provider(replies: Vec<Value>) -> (Provider, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let got = requests.clone();
    std::thread::spawn(move || {
        for (reply, stream) in replies.into_iter().zip(listener.incoming()) {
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
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            got.lock()
                .unwrap()
                .push(serde_json::from_slice(&body).unwrap());
            let reply = json!({ "choices": [{ "message": reply }] }).to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                 connection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
        }
    });
    let provider = Provider {
        provider: "custom".into(),
        base_url: format!("http://127.0.0.1:{port}/v1"),
        wire: Wire::OpenAi,
        api_key: String::new(),
        model: "scripted".into(),
        models: Vec::new(),
    };
    (provider, requests)
}

fn call(name: &str, arguments: Value) -> Value {
    json!({ "content": null, "tool_calls": [{
        "id": "c0", "type": "function",
        "function": { "name": name, "arguments": arguments.to_string() },
    }] })
}

fn said(text: &str) -> Value {
    json!({ "content": text })
}

#[tokio::test(flavor = "multi_thread")]
async fn writes_a_ui_into_the_config() {
    let sdk = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/wasm-sdk");
    if let Err(err) = Toolchain::new(&sdk) {
        return eprintln!("skipped: {err}");
    }
    let dir = tempfile::tempdir().unwrap();
    let (library, _) =
        Library::<MdbxStore>::open(&dir.path().join("ledgers"), Author::from_secret([3; 32]))
            .unwrap();
    let library = Arc::new(library);
    let counter = library
        .found("Score", "", rigatonn_node::testing::state("counter"))
        .unwrap();
    let sources = Sources(dir.path().join("sources"));
    let id = counter.id;

    let run = |replies: Vec<Value>, what: What| {
        let (provider, requests) = provider(replies);
        let writing = Writing {
            library: library.clone(),
            me: "me".into(),
            sources: sources.clone(),
            provider,
            client: Arc::new(Client::new("test")),
            sdk: sdk.clone(),
        };
        let changed = Arc::new(Mutex::new(Vec::new()));
        let done = Arc::new(Mutex::new(None));
        let (heard, finished) = (changed.clone(), done.clone());
        async move {
            ledger::write(
                writing,
                Some(id),
                what,
                "show the count, and buttons to change it".into(),
                move |id| heard.lock().unwrap().push(*id),
                move |event| {
                    if let Event::Done(result) = event {
                        *finished.lock().unwrap() = Some(result);
                    }
                },
            )
            .await;
            let result = done.lock().unwrap().take().expect("it's done");
            let changed = changed.lock().unwrap().clone();
            (result, changed, requests.lock().unwrap().clone())
        }
    };

    let (result, changed, _) = run(
        vec![
            call("compile", json!({ "source": UI })),
            call("save", json!({ "name": "Tally" })),
            said("It shows the count."),
        ],
        What::Ui(String::new()),
    )
    .await;
    assert_eq!(result, Ok("the UI Tally".to_string()));
    assert_eq!(changed, vec![counter.id]);
    let module = counter.config().ui("Tally").expect("the UI").module;
    assert_eq!(sources.get(&module).as_deref(), Some(UI));
    assert_eq!(module, ModuleHash::of(&counter.modules()[&module]));

    // a change to it starts from its source; a model that stops early changes nothing
    let (result, changed, requests) =
        run(vec![said("I'd rather not.")], What::Ui("Tally".into())).await;
    assert!(result.unwrap_err().contains("without writing a UI"));
    assert!(changed.is_empty());
    let task = requests[0]["messages"][1]["content"].as_str().unwrap();
    assert!(task.contains("It's a change to its UI Tally"), "{task}");
    assert!(task.contains("fn counter() -> i64"), "{task}");
}
