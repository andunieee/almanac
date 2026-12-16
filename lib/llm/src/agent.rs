//! A model working with tools in a conversation ([`converse`]): it answers with calls to tools,
//! gets what they said, and so on, until it answers without calling any.

use crate::{Call, Client, Outcome, Provider, Tool, Turn, Usage};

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

    /// Shortens what the model was told before, ahead of asking it again.
    fn forget(&self, _history: &mut [Turn]) {}
}

/// Goes on with a conversation: the model answers the last of `history` (the user's), using
/// `tools` as it likes, until it answers without using any, for at most `turns` replies. What it
/// says and does goes to `history`, for the next message to follow, and to `events` as it
/// happens. `conversation` is the same for every message of one. Returns its last reply's text.
#[allow(clippy::too_many_arguments)]
pub async fn converse(
    client: &Client,
    provider: &Provider,
    conversation: &str,
    system: &str,
    history: &mut Vec<Turn>,
    tools: &mut impl Tools,
    turns: usize,
    events: &impl Fn(Event),
) -> Result<String, String> {
    let schema = tools.tools();
    for _ in 0..turns {
        let reply = client
            .complete(provider, conversation, system, history, &schema)
            .await?;
        events(Event::Used(reply.usage));
        let said = reply.text.trim().to_string();
        if !said.is_empty() {
            events(Event::Said(said.clone()));
        }
        if reply.truncated {
            history.push(Turn::Assistant {
                text: reply.text,
                calls: Vec::new(),
            });
            return Err(
                "The model's reply was cut off: it reached the most it may write at once.".into(),
            );
        }
        if reply.calls.is_empty() {
            history.push(Turn::Assistant {
                text: reply.text,
                calls: Vec::new(),
            });
            return Ok(said);
        }
        let mut outcomes = Vec::new();
        for call in &reply.calls {
            let (content, error) = match tools.call(call).await {
                Ok(content) => (content, false),
                Err(err) => (err, true),
            };
            events(Event::Step(tools.step(call, &content, error)));
            outcomes.push(Outcome {
                id: call.id.clone(),
                content: cut(&content),
                error,
            });
        }
        // both at once: a conversation dropped while a tool works has no calls without results
        history.push(Turn::Assistant {
            text: reply.text,
            calls: reply.calls,
        });
        history.push(Turn::Results(outcomes));
        tools.forget(history);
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
