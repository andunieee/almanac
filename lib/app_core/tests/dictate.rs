//! Dictation with the counter example, against a provider that answers what it's scripted to:
//! the model's calls work the state module's view as the user would, entries come of its presses, and
//! the model reads the view as it is afterwards.

use rigatonn::{Author, MemStore, Module, ModuleHash, RunEnvironment, testing::ledger_where};
use rigatonn_app_core::{
    DictateMode, Engine,
    dictate::dictate,
    llm::{Client, Provider, Wire},
    testing::{state, view},
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
};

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

fn calls(calls: &[(&str, Value)]) -> Value {
    let calls: Vec<Value> = calls
        .iter()
        .enumerate()
        .map(|(n, (name, arguments))| {
            json!({
                "id": format!("c{n}"),
                "type": "function",
                "function": { "name": name, "arguments": arguments.to_string() },
            })
        })
        .collect();
    json!({ "content": null, "tool_calls": calls })
}

fn counter() -> Arc<Engine<MemStore>> {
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
    Engine::start(
        Arc::new(Mutex::new(env)),
        Some("Counter".into()),
        || {},
        || {},
    )
}

fn run(
    engine: &Engine<MemStore>,
    provider: &Provider,
    said: &str,
    mode: DictateMode,
) -> Result<String, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let client = Client::new("test");
    runtime.block_on(dictate(
        &client,
        provider,
        engine,
        "Counter",
        said,
        mode,
        &|| {},
    ))
}

/// The tool results the model was sent last.
fn results(request: &Value) -> Vec<String> {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["content"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn the_model_adds_through_the_view() {
    let engine = counter();
    let (provider, requests) = provider(vec![
        calls(&[
            ("fill", json!({ "id": "amount", "value": 5 })),
            ("press", json!({ "id": "increase" })),
        ]),
        json!({ "content": "Added 5." }),
    ]);
    let done = run(&engine, &provider, "add five", DictateMode::Add).unwrap();
    assert_eq!(done, "Added 5.");

    let requests = requests.lock().unwrap();
    let first = requests[0]["messages"][1]["content"].as_str().unwrap();
    assert!(
        first.contains("field amount number \"Amount\" = \"1\""),
        "{first}"
    );
    assert!(first.contains("The user said: add five"), "{first}");
    // the press became an entry, which the state module counted before the model looked again
    let after = results(&requests[1]);
    assert_eq!(after.len(), 2);
    assert!(after[1].contains("text: \"Count: 5\""), "{}", after[1]);
    // only the last view is sent whole
    assert!(after[0].contains("a later call shows it"), "{}", after[0]);
}

#[test]
fn filling_in_leaves_submitting_to_the_user() {
    let engine = counter();
    let (provider, requests) = provider(vec![
        calls(&[
            ("fill", json!({ "id": "amount", "value": "7" })),
            ("press", json!({ "id": "increase" })),
            ("fill", json!({ "id": "nothing", "value": 1 })),
        ]),
        json!({ "content": "Filled in 7." }),
    ]);
    run(&engine, &provider, "seven", DictateMode::Fill).unwrap();

    let requests = requests.lock().unwrap();
    let tools: Vec<&str> = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(tools, ["fill"]);
    let after = results(&requests[1]);
    assert!(after[0].contains("= \"7\""), "{}", after[0]);
    assert!(after[1].contains("the user submits it"), "{}", after[1]);
    assert!(after[2].contains("no element nothing"), "{}", after[2]);
    // nothing was added
    assert!(after[2].contains("Count: 0") || after[0].contains("Count: 0"));
}
