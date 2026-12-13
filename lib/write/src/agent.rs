//! A model working with tools until it's done: it's given a task, answers with calls to tools,
//! gets what they said, and so on, until a tool says it's done or it's out of replies. Or, in a
//! conversation ([`converse`]), until it answers without calling any.

use crate::llm::{Call, Client, Outcome, Provider, Tool, Turn, Usage};

/// Most of a tool's answer the model gets back.
const MAX_RESULT: usize = 12_000;

/// What the work went through, for whoever asked for it to follow.
#[derive(Debug, Clone)]
pub enum Event {
    /// what the model said
    Said(String),
    /// a tool it used, and what came of it
    Step(String),
    /// what a request to the model took, to charge for it
    Used(Usage),
    /// what it made (as the tool that finished it says), or why it didn't
    Done(Result<String, String>),
}

/// What a tool came to.
pub enum Tooled {
    /// what it says back to the model
    Said(String),
    /// the work is done: what it made
    Done(String),
}

/// The tools a model works with, and what they work on.
pub trait Tools {
    fn tools(&self) -> Vec<Tool>;

    /// Uses one: what it says back, or the error it says back.
    fn call(
        &mut self,
        call: &Call,
    ) -> impl std::future::Future<Output = Result<Tooled, String>> + Send;

    /// A line for whoever follows the work, about a tool the model used.
    fn step(&self, call: &Call, content: &str, error: bool) -> String;

    /// Why the work isn't done, when the model stops without finishing it.
    fn unfinished(&self) -> String;
}

/// Works on `task` with `tools` until a tool says it's done, for at most `turns` replies.
/// Tells `events` everything, ending with [`Event::Done`], and returns what that says.
pub async fn run(
    client: &Client,
    provider: &Provider,
    system: &str,
    task: String,
    tools: &mut (impl Tools + Send),
    turns: usize,
    events: &(impl Fn(Event) + Sync),
) -> Result<String, String> {
    let result = work(client, provider, system, task, tools, turns, events).await;
    events(Event::Done(result.clone()));
    result
}

async fn work(
    client: &Client,
    provider: &Provider,
    system: &str,
    task: String,
    tools: &mut (impl Tools + Send),
    turns: usize,
    events: &(impl Fn(Event) + Sync),
) -> Result<String, String> {
    let mut history = vec![Turn::User(task)];
    let conversation = crate::random_hex(8);
    let schema = tools.tools();
    for _ in 0..turns {
        let reply = client
            .complete(provider, &conversation, system, &history, &schema)
            .await?;
        events(Event::Used(reply.usage));
        if !reply.text.trim().is_empty() {
            events(Event::Said(reply.text.trim().to_string()));
        }
        if reply.calls.is_empty() {
            return Err(tools.unfinished());
        }
        let calls = reply.calls.clone();
        history.push(Turn::Assistant {
            text: reply.text,
            calls: reply.calls,
        });
        let mut outcomes = Vec::new();
        let mut done = None;
        for call in calls {
            let (content, error) = match tools.call(&call).await {
                Ok(Tooled::Said(content)) => (content, false),
                Ok(Tooled::Done(made)) => {
                    let content = format!("Done: {made}.");
                    done = Some(made);
                    (content, false)
                }
                Err(err) => (err, true),
            };
            events(Event::Step(tools.step(&call, &content, error)));
            outcomes.push(Outcome {
                id: call.id.clone(),
                content: cut(&content),
                error,
            });
        }
        history.push(Turn::Results(outcomes));
        if let Some(made) = done {
            // its last words, on what it made (with the tools: Anthropic wants them once
            // they were used)
            if let Ok(reply) = client
                .complete(provider, &conversation, system, &history, &schema)
                .await
            {
                events(Event::Used(reply.usage));
                if !reply.text.trim().is_empty() {
                    events(Event::Said(reply.text.trim().to_string()));
                }
            }
            return Ok(made);
        }
    }
    Err(format!("The model didn't finish in {turns} replies."))
}

/// Goes on with a conversation: the model answers the last of `history` (the user's), using
/// `tools` as it likes, until it answers without using any, for at most `turns` replies. What it
/// says and does goes to `history`, for the next message to follow, and to `events` as it
/// happens. `conversation` is the same for every message of one.
#[allow(clippy::too_many_arguments)]
pub async fn converse(
    client: &Client,
    provider: &Provider,
    conversation: &str,
    system: &str,
    history: &mut Vec<Turn>,
    tools: &mut (impl Tools + Send),
    turns: usize,
    events: &(impl Fn(Event) + Sync),
) -> Result<(), String> {
    let schema = tools.tools();
    for _ in 0..turns {
        let reply = client
            .complete(provider, conversation, system, history, &schema)
            .await?;
        events(Event::Used(reply.usage));
        if !reply.text.trim().is_empty() {
            events(Event::Said(reply.text.trim().to_string()));
        }
        let calls = reply.calls.clone();
        history.push(Turn::Assistant {
            text: reply.text,
            calls: reply.calls,
        });
        if calls.is_empty() {
            return Ok(());
        }
        let mut outcomes = Vec::new();
        for call in calls {
            let (content, error) = match tools.call(&call).await {
                Ok(Tooled::Said(content) | Tooled::Done(content)) => (content, false),
                Err(err) => (err, true),
            };
            events(Event::Step(tools.step(&call, &content, error)));
            outcomes.push(Outcome {
                id: call.id.clone(),
                content: cut(&content),
                error,
            });
        }
        history.push(Turn::Results(outcomes));
    }
    Err(format!("The model didn't finish in {turns} replies."))
}

pub fn cut(text: &str) -> String {
    if text.len() <= MAX_RESULT {
        return text.to_string();
    }
    let mut end = MAX_RESULT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n… (cut: {} bytes in all)", &text[..end], text.len())
}

/// Runs blocking work (wasm, rustc, the database) off the async runtime.
pub async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
}
