//! The models peers use (from nostr-relay's relayd): accounts with providers, and the model one
//! works with ([`Ai`]), and one request with tools, or to turn speech into text. Most providers
//! speak OpenAI's chat completions, Anthropic speaks its messages API. The admin app keeps its
//! [`Ai`] in its data, and lends a ledger's members a model for dictation in its config.

use std::{sync::Arc, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub mod agent;
pub mod pool;

pub use pool::{Ai, Listed, Pick};
pub use reqwest;
pub use rigatonn_common::ai::{Account, Wire};

/// a model thinking through a long reply with many tools takes a while
const TIMEOUT: Duration = Duration::from_secs(300);
/// what Anthropic's API needs to be told, less for models that can't write as much; others decide
/// themselves
const MAX_TOKENS: u32 = 16000;
const ANTHROPIC_VERSION: &str = "2023-06-01";
/// most of an error body worth showing
const MAX_ERROR: usize = 600;
/// tries of a request the provider is too busy for, or failed for a moment
const ATTEMPTS: u32 = 4;
/// the wait before trying again, which doubles each time, unless the provider says how long
const FIRST_WAIT: Duration = Duration::from_secs(2);
const MAX_WAIT: Duration = Duration::from_secs(30);
/// OpenCode asks for one per conversation, the same on every request of it
const OPENCODE_SESSION: &str = "x-opencode-session";

pub struct Preset {
    pub id: &'static str,
    pub name: &'static str,
    pub base_url: &'static str,
    pub wire: Wire,
    /// where to get a key, for the setup screen
    pub hint: &'static str,
}

/// the providers offered when setting up. `custom` takes any URL
pub const PRESETS: &[Preset] = &[
    Preset {
        id: "openai",
        name: "OpenAI",
        base_url: "https://api.openai.com/v1",
        wire: Wire::OpenAi,
        hint: "A key from platform.openai.com.",
    },
    Preset {
        id: "anthropic",
        name: "Claude (Anthropic)",
        base_url: "https://api.anthropic.com/v1",
        wire: Wire::Anthropic,
        hint: "A key from console.anthropic.com.",
    },
    Preset {
        id: "xai",
        name: "Grok (xAI)",
        base_url: "https://api.x.ai/v1",
        wire: Wire::OpenAi,
        hint: "A key from console.x.ai.",
    },
    Preset {
        id: "gemini",
        name: "Gemini (Google)",
        base_url: "https://generativelanguage.googleapis.com/v1beta/openai",
        wire: Wire::OpenAi,
        hint: "A key from aistudio.google.com.",
    },
    Preset {
        id: "opencode-go",
        name: "OpenCode Go",
        // every Go text model also answers chat completions, translated by OpenCode
        base_url: "https://opencode.ai/inference/go/v1",
        wire: Wire::OpenAi,
        hint: "A key from opencode.ai/console with a Go subscription.",
    },
    Preset {
        id: "opencode-zen",
        name: "OpenCode Zen",
        base_url: "https://opencode.ai/zen/v1",
        wire: Wire::OpenAi,
        hint: "A key from opencode.ai.",
    },
    Preset {
        id: "ppq",
        name: "PayPerQ (ppq.ai)",
        base_url: "https://api.ppq.ai/v1",
        wire: Wire::OpenAi,
        hint: "A key from ppq.ai, paid for with bitcoin or card.",
    },
    Preset {
        id: "tinfoil",
        name: "Tinfoil",
        // straight to its enclaves; its proxy (in the compatible ones) checks them as it connects
        base_url: "https://inference.tinfoil.sh/v1",
        wire: Wire::OpenAi,
        hint: "A key from tinfoil.sh: the Inference API, in its dashboard.",
    },
    Preset {
        id: "openrouter",
        name: "OpenRouter",
        base_url: "https://openrouter.ai/api/v1",
        wire: Wire::OpenAi,
        hint: "A key from openrouter.ai.",
    },
    Preset {
        id: "groq",
        name: "Groq",
        base_url: "https://api.groq.com/openai/v1",
        wire: Wire::OpenAi,
        hint: "A key from console.groq.com.",
    },
    Preset {
        id: "deepseek",
        name: "DeepSeek",
        base_url: "https://api.deepseek.com/v1",
        wire: Wire::OpenAi,
        hint: "A key from platform.deepseek.com.",
    },
    Preset {
        id: "mistral",
        name: "Mistral",
        base_url: "https://api.mistral.ai/v1",
        wire: Wire::OpenAi,
        hint: "A key from console.mistral.ai.",
    },
    Preset {
        id: "together",
        name: "Together AI",
        base_url: "https://api.together.xyz/v1",
        wire: Wire::OpenAi,
        hint: "A key from api.together.ai.",
    },
    Preset {
        id: "ollama",
        name: "Ollama (on this machine)",
        base_url: "http://127.0.0.1:11434/v1",
        wire: Wire::OpenAi,
        hint: "No key needed.",
    },
    Preset {
        id: "custom",
        name: "Another URL",
        base_url: "",
        wire: Wire::OpenAi,
        hint: "Any API that speaks OpenAI's chat completions or Anthropic's messages.",
    },
];

pub fn preset(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id == id)
}

/// More APIs known to speak OpenAI's chat completions (and list their models), to suggest for
/// `custom`: what they're called, and their base URL.
pub const COMPATIBLE: &[(&str, &str)] = &[
    ("PayPerQ (ppq.ai)", "https://api.ppq.ai/v1"),
    ("OpenRouter", "https://openrouter.ai/api/v1"),
    ("OpenCode Zen", "https://opencode.ai/zen/v1"),
    ("OpenCode Go", "https://opencode.ai/inference/go/v1"),
    ("Requesty", "https://router.requesty.ai/v1"),
    ("Fireworks", "https://api.fireworks.ai/inference/v1"),
    ("Cerebras", "https://api.cerebras.ai/v1"),
    ("DeepInfra", "https://api.deepinfra.com/v1/openai"),
    ("Hyperbolic", "https://api.hyperbolic.xyz/v1"),
    ("SambaNova", "https://api.sambanova.ai/v1"),
    ("Chutes", "https://llm.chutes.ai/v1"),
    ("Venice", "https://api.venice.ai/api/v1"),
    ("Moonshot (Kimi)", "https://api.moonshot.ai/v1"),
    ("Z.ai (GLM)", "https://api.z.ai/api/paas/v4"),
    (
        "Alibaba Cloud (Qwen)",
        "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
    ),
    ("Tinfoil", "https://inference.tinfoil.sh/v1"),
    (
        "Tinfoil's proxy (on this machine)",
        "http://127.0.0.1:3301/v1",
    ),
    ("LM Studio (on this machine)", "http://127.0.0.1:1234/v1"),
    (
        "llama.cpp server (on this machine)",
        "http://127.0.0.1:8080/v1",
    ),
    ("vLLM (on this machine)", "http://127.0.0.1:8000/v1"),
];

/// The preset's name, or the host of an API of no preset.
pub fn provider_name(preset_id: &str, base_url: &str) -> String {
    match preset(preset_id) {
        Some(preset) if preset.id != "custom" => preset.name.to_string(),
        _ => reqwest::Url::parse(base_url)
            .ok()
            .and_then(|url| {
                let host = url.host_str()?.to_string();
                Some(
                    url.port()
                        .map_or(host.clone(), |port| format!("{host}:{port}")),
                )
            })
            .unwrap_or_else(|| base_url.to_string()),
    }
}

/// a model to ask, and where: an account's (see [`pool::provider`]) with one of its models
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Provider {
    /// the preset it was made from
    pub provider: String,
    /// what tells it from the others
    pub base_url: String,
    pub wire: Wire,
    pub api_key: String,
    pub model: String,
    /// what it listed the last time it was asked, when providers were kept this way (the app's
    /// one, and the server's)
    #[serde(default)]
    pub models: Vec<String>,
}

impl Provider {
    /// the preset's name, or the host of an API of no preset
    pub fn name(&self) -> String {
        provider_name(&self.provider, &self.base_url)
    }
}

/// A base URL as providers are told apart: no space or slash at the end.
pub fn normalized(base_url: &str) -> String {
    trimmed(base_url).to_string()
}

/// one step of a conversation, in no provider's format
#[derive(Debug, Clone)]
pub enum Turn {
    User(String),
    Assistant {
        text: String,
        calls: Vec<Call>,
    },
    /// what the tools of the assistant turn before answered
    Results(Vec<Outcome>),
}

#[derive(Debug, Clone)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub id: String,
    pub content: String,
    pub error: bool,
}

pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    /// JSON schema of the arguments
    pub parameters: Value,
}

pub struct Reply {
    pub text: String,
    pub calls: Vec<Call>,
    /// what the request took, as the provider counts it (zero when it doesn't say)
    pub usage: Usage,
    /// it stopped at the most it may write at once, maybe in the middle of a call
    pub truncated: bool,
}

/// The tokens a request read and wrote.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
}

pub struct Client {
    http: reqwest::Client,
}

fn trimmed(base_url: &str) -> &str {
    base_url.trim().trim_end_matches('/')
}

/// An HTTP client to build, that says it's `agent`, with the TLS providers are reached with:
/// what else models fetch is fetched with it too.
pub fn http_builder(agent: &str) -> reqwest::ClientBuilder {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    // ring has no post-quantum key exchange, which rustls warns about, but builds for Android
    // as it is (iroh uses it too); aws-lc-rs wants a C toolchain for every target
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .expect("ring has the default protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    reqwest::Client::builder()
        .user_agent(format!("{agent}/{}", env!("CARGO_PKG_VERSION")))
        .tls_backend_preconfigured(tls)
}

impl Client {
    /// A client that says it's `agent` (e.g. `rigatonn-server`).
    pub fn new(agent: &str) -> Self {
        let http = http_builder(agent)
            .timeout(TIMEOUT)
            .build()
            .expect("the http client builds");
        Client { http }
    }

    fn authorized(
        &self,
        request: reqwest::RequestBuilder,
        wire: Wire,
        key: &str,
    ) -> reqwest::RequestBuilder {
        match wire {
            Wire::OpenAi if key.is_empty() => request,
            Wire::OpenAi => request.bearer_auth(key),
            Wire::Anthropic => request
                .header("x-api-key", key)
                .header("anthropic-version", ANTHROPIC_VERSION),
        }
    }

    /// Sends `request`, again a few times while the provider is busy or failing for a moment.
    async fn send(&self, mut request: reqwest::RequestBuilder) -> Result<Value, String> {
        let (mut wait, mut attempt) = (FIRST_WAIT, 1);
        loop {
            let again = request.try_clone().filter(|_| attempt < ATTEMPTS);
            let (failure, asked) = match request.send().await {
                Err(err) if err.is_connect() => {
                    (format!("couldn't reach the provider: {err}"), None)
                }
                Err(err) => return Err(format!("couldn't reach the provider: {err}")),
                Ok(response) => {
                    let status = response.status();
                    let asked = response
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok()?.trim().parse().ok())
                        .map(Duration::from_secs);
                    let body = response
                        .text()
                        .await
                        .map_err(|err| format!("couldn't read the answer: {err}"))?;
                    if status.is_success() {
                        return serde_json::from_str(&body).map_err(|err| {
                            format!("the provider answered something that isn't JSON: {err}")
                        });
                    }
                    let failure = error_message(status, &body);
                    if !passing(status) {
                        return Err(failure);
                    }
                    (failure, asked)
                }
            };
            let Some(again) = again else {
                return Err(failure);
            };
            tokio::time::sleep(asked.unwrap_or(wait).min(MAX_WAIT)).await;
            wait *= 2;
            attempt += 1;
            request = again;
        }
    }

    /// the ids of the models the key can use, sorted
    pub async fn models(
        &self,
        base_url: &str,
        wire: Wire,
        key: &str,
    ) -> Result<Vec<String>, String> {
        let url = match wire {
            Wire::OpenAi => format!("{}/models", trimmed(base_url)),
            Wire::Anthropic => format!("{}/models?limit=1000", trimmed(base_url)),
        };
        let body = self
            .send(self.authorized(self.http.get(url), wire, key))
            .await?;
        let listed = body["data"]
            .as_array()
            .or_else(|| body["models"].as_array())
            .ok_or("the provider listed no models")?;
        let mut models: Vec<String> = listed
            .iter()
            .filter_map(|m| m["id"].as_str().or_else(|| m["name"].as_str()))
            // listed next to the chat models, and can't chat
            .filter(|id| !id.contains("embedding") && !id.contains("decision"))
            // gemini lists `models/gemini-...` and is called with the bare name
            .map(|id| id.strip_prefix("models/").unwrap_or(id).to_string())
            .collect();
        models.sort();
        models.dedup();
        Ok(models)
    }

    /// what was said in `audio` (a recording in the format `file`'s extension says, e.g.
    /// `said.wav`), as the transcription model `config` hears it
    pub async fn transcribe(
        &self,
        config: &Provider,
        audio: Vec<u8>,
        file: &str,
    ) -> Result<String, String> {
        if config.wire == Wire::Anthropic {
            return Err("Anthropic's API doesn't turn speech into text".into());
        }
        let form = reqwest::multipart::Form::new()
            .text("model", config.model.clone())
            .text("response_format", "json")
            .part(
                "file",
                reqwest::multipart::Part::bytes(audio).file_name(file.to_string()),
            );
        let request = self
            .http
            .post(format!(
                "{}/audio/transcriptions",
                trimmed(&config.base_url)
            ))
            .multipart(form);
        let body = self
            .send(self.authorized(request, config.wire, &config.api_key))
            .await?;
        let text = body["text"]
            .as_str()
            .ok_or("the provider answered no text")?
            .trim();
        if text.is_empty() {
            return Err("Nothing was heard.".into());
        }
        Ok(text.to_string())
    }

    /// one answer of the model to the conversation so far. `conversation` names it, the same
    /// for every request of one conversation
    pub async fn complete(
        &self,
        config: &Provider,
        conversation: &str,
        system: &str,
        history: &[Turn],
        tools: &[Tool],
    ) -> Result<Reply, String> {
        let request = |url: String| {
            let request = self.http.post(url);
            match reqwest::Url::parse(&config.base_url) {
                Ok(url) if url.host_str() == Some("opencode.ai") => {
                    request.header(OPENCODE_SESSION, conversation)
                }
                _ => request,
            }
        };
        match config.wire {
            Wire::OpenAi => {
                let mut body = openai::request(&config.model, system, history, tools);
                // OpenAI caches prefixes by itself, and routes requests with one key to where the
                // conversation's prefix was cached. Others may refuse what they don't know
                if !conversation.is_empty()
                    && reqwest::Url::parse(&config.base_url)
                        .is_ok_and(|url| url.host_str() == Some("api.openai.com"))
                {
                    body["prompt_cache_key"] = conversation.into();
                }
                let request =
                    request(format!("{}/chat/completions", trimmed(&config.base_url))).json(&body);
                openai::reply(
                    self.send(self.authorized(request, config.wire, &config.api_key))
                        .await?,
                )
            }
            Wire::Anthropic => {
                let mut most = MAX_TOKENS;
                loop {
                    let body = anthropic::request(&config.model, most, system, history, tools);
                    let request =
                        request(format!("{}/messages", trimmed(&config.base_url))).json(&body);
                    match self
                        .send(self.authorized(request, config.wire, &config.api_key))
                        .await
                    {
                        Err(err) if anthropic::most_tokens(&err).is_some_and(|m| m < most) => {
                            most = anthropic::most_tokens(&err).unwrap_or(most);
                        }
                        answer => return anthropic::reply(answer?),
                    }
                }
            }
        }
    }
}

/// a status that may be gone if the request is made again: too many requests, an overloaded or
/// failing server
fn passing(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504 | 529)
}

/// the status and what the provider said about it, briefly
fn error_message(status: reqwest::StatusCode, body: &str) -> String {
    let said = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            let error = &v["error"];
            error["message"]
                .as_str()
                .or(error.as_str())
                .or(v["message"].as_str())
                .map(String::from)
        })
        .unwrap_or_else(|| body.trim().to_string());
    let mut said: String = said.chars().take(MAX_ERROR).collect();
    if said.is_empty() {
        said = status
            .canonical_reason()
            .unwrap_or("no reason given")
            .to_string();
    }
    format!("the provider answered {}: {said}", status.as_u16())
}

mod openai {
    use super::*;

    pub fn request(model: &str, system: &str, history: &[Turn], tools: &[Tool]) -> Value {
        let mut messages = vec![json!({ "role": "system", "content": system })];
        for turn in history {
            match turn {
                Turn::User(text) => messages.push(json!({ "role": "user", "content": text })),
                Turn::Assistant { text, calls } if calls.is_empty() => {
                    messages.push(json!({ "role": "assistant", "content": text }))
                }
                Turn::Assistant { text, calls } => messages.push(json!({
                    "role": "assistant",
                    "content": if text.is_empty() { Value::Null } else { text.as_str().into() },
                    "tool_calls": calls.iter().map(|call| json!({
                        "id": call.id,
                        "type": "function",
                        "function": { "name": call.name, "arguments": call.arguments.to_string() },
                    })).collect::<Vec<_>>(),
                })),
                Turn::Results(outcomes) => {
                    for outcome in outcomes {
                        messages.push(json!({ "role": "tool", "tool_call_id": outcome.id, "content": outcome.content }));
                    }
                }
            }
        }
        json!({
            "model": model,
            "messages": messages,
            "tools": tools.iter().map(|tool| json!({
                "type": "function",
                "function": { "name": tool.name, "description": tool.description, "parameters": tool.parameters },
            })).collect::<Vec<_>>(),
        })
    }

    pub fn reply(body: Value) -> Result<Reply, String> {
        let message = &body["choices"][0]["message"];
        if message.is_null() {
            return Err("the provider's answer has no message".into());
        }
        // content is a string, or with some providers a list of parts
        let text = match &message["content"] {
            Value::String(text) => text.clone(),
            Value::Array(parts) => parts
                .iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join(""),
            _ => String::new(),
        };
        let calls = message["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(n, call)| {
                let arguments = &call["function"]["arguments"];
                Call {
                    id: call["id"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .map(String::from)
                        .unwrap_or(format!("call_{n}")),
                    name: call["function"]["name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    // a string of JSON, or with some providers the object itself
                    arguments: match arguments {
                        Value::String(json) if json.trim().is_empty() => json!({}),
                        Value::String(json) => {
                            serde_json::from_str(json).unwrap_or(Value::String(json.clone()))
                        }
                        Value::Null => json!({}),
                        other => other.clone(),
                    },
                }
            })
            .collect();
        let usage = Usage {
            input: body["usage"]["prompt_tokens"].as_u64().unwrap_or(0),
            output: body["usage"]["completion_tokens"].as_u64().unwrap_or(0),
        };
        Ok(Reply {
            text,
            calls,
            usage,
            truncated: body["choices"][0]["finish_reason"] == "length",
        })
    }
}

mod anthropic {
    use super::*;

    pub fn request(
        model: &str,
        max_tokens: u32,
        system: &str,
        history: &[Turn],
        tools: &[Tool],
    ) -> Value {
        let mut messages: Vec<Value> = Vec::new();
        let mut push = |role: &str, content: Vec<Value>| {
            // consecutive turns of one role are one message, as the API wants them to alternate
            if let Some(last) = messages.last_mut()
                && last["role"] == role
            {
                last["content"]
                    .as_array_mut()
                    .expect("content is a list")
                    .extend(content);
                return;
            }
            messages.push(json!({ "role": role, "content": content }));
        };
        for turn in history {
            match turn {
                Turn::User(text) => push("user", vec![json!({ "type": "text", "text": text })]),
                Turn::Assistant { text, calls } => {
                    let mut content = Vec::new();
                    if !text.is_empty() || calls.is_empty() {
                        let text = if text.is_empty() {
                            "…"
                        } else {
                            text.as_str()
                        };
                        content.push(json!({ "type": "text", "text": text }));
                    }
                    for call in calls {
                        let input = if call.arguments.is_object() {
                            call.arguments.clone()
                        } else {
                            json!({})
                        };
                        content.push(json!({ "type": "tool_use", "id": call.id, "name": call.name, "input": input }));
                    }
                    push("assistant", content);
                }
                Turn::Results(outcomes) => push(
                    "user",
                    outcomes
                        .iter()
                        .map(|outcome| {
                            json!({
                                "type": "tool_result",
                                "tool_use_id": outcome.id,
                                "content": outcome.content,
                                "is_error": outcome.error,
                            })
                        })
                        .collect(),
                ),
            }
        }

        // the conversation so far is the next request's too: let it be cached where it ends, for
        // the next to read up to there and write only what follows
        if let Some(last) = messages
            .last_mut()
            .and_then(|m| m["content"].as_array_mut())
            .and_then(|content| content.last_mut())
        {
            last["cache_control"] = json!({ "type": "ephemeral" });
        }

        let mut tools: Vec<Value> = tools
            .iter()
            .map(|tool| json!({ "name": tool.name, "description": tool.description, "input_schema": tool.parameters }))
            .collect();
        // the tools are the same for every conversation, and the system prompt for every request
        // of one: let them be cached apart, so another conversation reads the tools at least
        if let Some(last) = tools.last_mut() {
            last["cache_control"] = json!({ "type": "ephemeral" });
        }
        json!({
            "model": model,
            "max_tokens": max_tokens,
            "system": [{ "type": "text", "text": system, "cache_control": { "type": "ephemeral" } }],
            "messages": messages,
            "tools": tools,
        })
    }

    pub fn reply(body: Value) -> Result<Reply, String> {
        let content = body["content"]
            .as_array()
            .ok_or("the provider's answer has no content")?;
        let mut text = String::new();
        let mut calls = Vec::new();
        for block in content {
            match block["type"].as_str() {
                Some("text") => text.push_str(block["text"].as_str().unwrap_or_default()),
                Some("tool_use") => calls.push(Call {
                    id: block["id"].as_str().unwrap_or_default().to_string(),
                    name: block["name"].as_str().unwrap_or_default().to_string(),
                    arguments: block["input"].clone(),
                }),
                _ => {}
            }
        }
        let usage = &body["usage"];
        // what was read from the cache, or written to it, was read too
        let input = [
            "input_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
        ]
        .iter()
        .filter_map(|n| usage[n].as_u64())
        .sum();
        let usage = Usage {
            input,
            output: usage["output_tokens"].as_u64().unwrap_or(0),
        };
        Ok(Reply {
            text,
            calls,
            usage,
            truncated: body["stop_reason"] == "max_tokens",
        })
    }

    /// The most the model may write at once, as the API says refusing a request for more (e.g.
    /// `max_tokens: 16000 > 8192, which is the maximum allowed number of output tokens for …`).
    pub fn most_tokens(error: &str) -> Option<u32> {
        let (_, asked) = error.split_once("max_tokens: ")?;
        let (_, most) = asked.split_once("> ")?;
        most.split(|c: char| !c.is_ascii_digit())
            .next()?
            .parse()
            .ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn history() -> Vec<Turn> {
        vec![
            Turn::User("which views?".into()),
            Turn::Assistant {
                text: String::new(),
                calls: vec![Call {
                    id: "c1".into(),
                    name: "read_state".into(),
                    arguments: json!({}),
                }],
            },
            Turn::Results(vec![Outcome {
                id: "c1".into(),
                content: "[]".into(),
                error: false,
            }]),
            // a turn that failed leaves a user message after the results
            Turn::User("and now?".into()),
        ]
    }

    /// Answers one request with `body`, and hands over what was asked.
    fn answer(body: &'static str) -> (String, std::thread::JoinHandle<String>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let asked = std::thread::spawn(move || {
            let mut stream = listener.incoming().next().unwrap().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let (mut head, mut length) = (String::new(), 0);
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
                head.push_str(&line);
            }
            let mut request = vec![0; length];
            reader.read_exact(&mut request).unwrap();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                 connection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            head + &String::from_utf8_lossy(&request)
        });
        (url, asked)
    }

    #[tokio::test]
    async fn transcribes() {
        let (url, asked) = answer(r#"{"text":" 12.50 for lunch "}"#);
        let provider = Provider {
            provider: "custom".into(),
            base_url: url,
            wire: Wire::OpenAi,
            api_key: "k".into(),
            model: "whisper-1".into(),
            models: Vec::new(),
        };
        let heard = Client::new("test")
            .transcribe(&provider, b"RIFF".to_vec(), "said.wav")
            .await;
        assert_eq!(heard.unwrap(), "12.50 for lunch");
        let asked = asked.join().unwrap();
        assert!(
            asked.starts_with("POST /v1/audio/transcriptions "),
            "{asked}"
        );
        assert!(asked.contains("whisper-1") && asked.contains("filename=\"said.wav\""));
    }

    #[test]
    fn openai_shape() {
        let request = openai::request("m", "sys", &history(), &[]);
        let roles: Vec<_> = request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["role"].clone())
            .collect();
        assert_eq!(roles, vec!["system", "user", "assistant", "tool", "user"]);
        assert_eq!(
            request["messages"][2]["tool_calls"][0]["function"]["arguments"],
            "{}"
        );
        assert_eq!(request["messages"][3]["tool_call_id"], "c1");

        let reply = openai::reply(json!({"choices":[{"message":{"content":null,"tool_calls":[
            {"id":"x","type":"function","function":{"name":"count_events","arguments":"{\"relay\":\"a\"}"}},
            {"type":"function","function":{"name":"system_status","arguments":""}}
        ]}}],"usage":{"prompt_tokens":120,"completion_tokens":7}}))
        .unwrap();
        assert_eq!(
            reply.usage,
            Usage {
                input: 120,
                output: 7
            }
        );
        assert_eq!(reply.calls[0].arguments, json!({"relay":"a"}));
        assert_eq!(reply.calls[1].id, "call_1");
        assert_eq!(reply.calls[1].arguments, json!({}));
    }

    #[test]
    fn anthropic_alternates() {
        let request = anthropic::request("m", 16000, "sys", &history(), &[]);
        let messages = request["messages"].as_array().unwrap();
        let roles: Vec<_> = messages.iter().map(|m| m["role"].clone()).collect();
        assert_eq!(roles, vec!["user", "assistant", "user"]);
        let last = messages[2]["content"].as_array().unwrap();
        assert_eq!(last[0]["type"], "tool_result");
        assert_eq!(last[1]["text"], "and now?");
        assert_eq!(messages[1]["content"][0]["type"], "tool_use");
        // the conversation is cached up to its end, and nowhere before it
        assert_eq!(last[1]["cache_control"]["type"], "ephemeral");
        assert!(last[0].get("cache_control").is_none());
        assert!(messages[1]["content"][0].get("cache_control").is_none());

        let reply = anthropic::reply(json!({
            "content": [{"type": "text", "text": "hi"}],
            "usage": {"input_tokens": 10, "cache_read_input_tokens": 90, "output_tokens": 3},
        }))
        .unwrap();
        assert_eq!(
            reply.usage,
            Usage {
                input: 100,
                output: 3
            }
        );
    }

    #[test]
    fn truncation_is_told() {
        let reply = anthropic::reply(json!({
            "content": [{"type": "tool_use", "id": "t", "name": "write_file", "input": {}}],
            "stop_reason": "max_tokens",
        }))
        .unwrap();
        assert!(reply.truncated);
        let reply =
            openai::reply(json!({"choices":[{"message":{"content":"a"},"finish_reason":"stop"}]}))
                .unwrap();
        assert!(!reply.truncated);
        assert_eq!(
            anthropic::most_tokens(
                "the provider answered 400: max_tokens: 16000 > 8192, which is the maximum \
                 allowed number of output tokens for claude-3-5-haiku-20241022"
            ),
            Some(8192)
        );
        assert_eq!(
            anthropic::most_tokens("the provider answered 400: bad"),
            None
        );
    }

    #[test]
    fn errors_say_why() {
        let status = reqwest::StatusCode::UNAUTHORIZED;
        assert_eq!(
            error_message(
                status,
                r#"{"error":{"message":"Incorrect API key provided"}}"#
            ),
            "the provider answered 401: Incorrect API key provided"
        );
        assert_eq!(
            error_message(status, ""),
            "the provider answered 401: Unauthorized"
        );
    }
}
