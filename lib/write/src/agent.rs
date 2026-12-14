//! A model working with tools in a conversation ([`converse`]): it answers with calls to tools,
//! gets what they said, and so on, until it answers without calling any.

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
}

/// The tools a model works with, and what they work on.
pub trait Tools {
    fn tools(&self) -> Vec<Tool>;

    /// Uses one: what it says back, or the error it says back.
    fn call(
        &mut self,
        call: &Call,
    ) -> impl std::future::Future<Output = Result<String, String>> + Send;

    /// A line for whoever follows the work, about a tool the model used.
    fn step(&self, call: &Call, content: &str, error: bool) -> String;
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
                Ok(content) => (content, false),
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
