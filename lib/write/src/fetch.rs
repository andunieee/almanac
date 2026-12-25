//! What a model reaches on the web with the `fetch` tool ([`Fetch`]): anything, any way, on a
//! computer of the user's own, or only some addresses, read with GET, on a server many share.

use crate::llm::{
    Call, Tool,
    agent::arguments,
    http_builder,
    reqwest::{Method, Url, header::HeaderMap, redirect},
};
use crate::programs;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

/// how long a request may take, all of it
const TIMEOUT: Duration = Duration::from_secs(30);
/// most of a body read, of which the model gets [`crate::llm::agent::cut`]'s worth from `from`
const MAX_BODY: usize = 4 * 1024 * 1024;
/// most redirects followed
const MAX_REDIRECTS: usize = 5;

/// Where a model's requests may go.
#[derive(Clone, Debug)]
pub enum Reach {
    /// any address, with any method, headers and body
    Anywhere,
    /// only addresses under these (`https://example.com/docs/`: that page, and those below it),
    /// with GET
    Under(Vec<Url>),
}

impl Reach {
    /// Whether `url` is somewhere it may go: under one of [`Reach::Under`]'s, with the same
    /// scheme, host and port, and a path in its directory.
    pub fn allows(&self, url: &Url) -> bool {
        if !matches!(url.scheme(), "http" | "https") {
            return false;
        }
        match self {
            Reach::Anywhere => true,
            Reach::Under(bases) => bases.iter().any(|base| {
                let dir = match base.path().ends_with('/') {
                    true => base.path().to_string(),
                    false => format!("{}/", base.path()),
                };
                url.origin() == base.origin()
                    && (url.path() == base.path() || url.path().starts_with(&dir))
            }),
        }
    }
}

/// The web as a model reaches it.
#[derive(Clone)]
pub struct Fetch {
    http: crate::llm::reqwest::Client,
    reach: Arc<Reach>,
}

impl Fetch {
    /// Fetching as `agent` (e.g. `almanac-service`), where `reach` lets it, redirects too.
    pub fn new(agent: &str, reach: Reach) -> Fetch {
        let reach = Arc::new(reach);
        let policy = {
            let reach = reach.clone();
            redirect::Policy::custom(move |attempt| {
                if attempt.previous().len() >= MAX_REDIRECTS {
                    attempt.error("too many redirects")
                } else if reach.allows(attempt.url()) {
                    attempt.follow()
                } else {
                    let to = attempt.url().to_string();
                    attempt.error(format!("it redirects to {to}, which isn't allowed"))
                }
            })
        };
        let http = http_builder(agent)
            .timeout(TIMEOUT)
            .redirect(policy)
            .build()
            .expect("the http client builds");
        Fetch { http, reach }
    }

    pub fn tool(&self) -> Tool {
        let from = json!({ "type": "integer", "description": "the byte of the body to start from, to read on where a long one was cut; 0 by default" });
        match &*self.reach {
            Reach::Anywhere => Tool {
                name: "fetch",
                description: "Makes an HTTP request, and says the status, the content type and \
                    the body (from byte `from`, cut if it's long), or how big it is if it isn't \
                    text.",
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "url": { "type": "string" },
                        "method": { "type": "string", "description": "GET by default" },
                        "headers": { "type": "object", "additionalProperties": { "type": "string" } },
                        "body": { "type": "string" },
                        "from": from,
                    },
                    "required": ["url"],
                }),
            },
            Reach::Under(_) => Tool {
                name: "fetch",
                description: "Reads an address with GET, and says the status, the content type \
                    and the body (from byte `from`, cut if it's long), or how big it is if it \
                    isn't text. Only some addresses can be read: the skill's, and those this \
                    server allows.",
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "url": { "type": "string" },
                        "from": from,
                    },
                    "required": ["url"],
                }),
            },
        }
    }

    /// Makes the request `call` asks for, saying what came back.
    pub async fn call(&self, call: &Call) -> Result<String, String> {
        let args: FetchArgs = arguments(call)?;
        let given = args.url.trim();
        let url = Url::parse(given).map_err(|e| format!("{given} isn't an address: {e}"))?;
        if !self.reach.allows(&url) {
            return Err(format!(
                "{url} isn't one of the addresses that can be read."
            ));
        }
        if let Some(text) = programs::skill_file(&url) {
            return Ok(said("HTTP 200 OK, text/markdown", text, true, args.from));
        }
        let mut request = match &*self.reach {
            Reach::Anywhere => {
                let method = args.method.as_deref().unwrap_or("GET").trim();
                let method = Method::from_bytes(method.to_ascii_uppercase().as_bytes())
                    .map_err(|_| format!("{method} isn't an HTTP method."))?;
                let mut request = self.http.request(method, url.clone());
                for (name, value) in args.headers.into_iter().flatten() {
                    let value = match value {
                        Value::String(value) => value,
                        value => value.to_string(),
                    };
                    request = request.header(name.as_str(), value);
                }
                if let Some(body) = args.body {
                    request = request.body(body);
                }
                request
            }
            Reach::Under(_) => self.http.get(url.clone()),
        };
        request = request.header("accept", "text/markdown, text/*;q=0.9, */*;q=0.8");
        let mut response = request
            .send()
            .await
            .map_err(|e| format!("Couldn't fetch {url}: {e}"))?;
        let status = response.status();
        let kind = content_type(response.headers());
        let mut body = Vec::new();
        let mut whole = true;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| format!("Couldn't read {url}: {e}"))?
        {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_BODY {
                body.truncate(MAX_BODY);
                whole = false;
                break;
            }
        }
        let head = format!("HTTP {status}, {kind}");
        let said = match std::str::from_utf8(&body) {
            Ok(text) => said(&head, text, whole, args.from),
            Err(_) => format!("{head}, {} bytes, which isn't text.", body.len()),
        };
        match status.is_success() {
            true => Ok(said),
            false => Err(said),
        }
    }

    /// A line for whoever follows the work, about a request made.
    pub fn step(call: &Call, content: &str, error: bool) -> String {
        let url = call.arguments["url"].as_str().unwrap_or_default();
        let method = call.arguments["method"]
            .as_str()
            .unwrap_or("GET")
            .to_ascii_uppercase();
        let line = content.lines().next().unwrap_or_default();
        match (error, method.as_str()) {
            (false, "GET") => format!("Fetched {url}"),
            (false, method) => format!("Sent {method} to {url}"),
            (true, method) => format!("{method} {url}: {line}"),
        }
    }
}

/// What the model is told of a body that's text, from byte `from`.
fn said(head: &str, text: &str, whole: bool, from: Option<u64>) -> String {
    let from = (from.unwrap_or(0) as usize).min(text.len());
    let from = (0..=from)
        .rev()
        .find(|&i| text.is_char_boundary(i))
        .unwrap_or(0);
    let mut said = format!("{head}, {} bytes", text.len());
    if !whole {
        said.push_str(" (the first of more)");
    }
    if from > 0 {
        said.push_str(&format!(", from byte {from}"));
    }
    said.push_str(":\n\n");
    said.push_str(&text[from..]);
    said
}

#[derive(Deserialize)]
struct FetchArgs {
    url: String,
    method: Option<String>,
    headers: Option<serde_json::Map<String, Value>>,
    body: Option<String>,
    from: Option<u64>,
}

fn content_type(headers: &HeaderMap) -> String {
    headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("no content type")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reach_under_keeps_to_its_directories() {
        let base = Url::parse("https://raw.example.com/almanac/skills/").unwrap();
        let reach = Reach::Under(vec![base]);
        let allows = |url: &str| reach.allows(&Url::parse(url).unwrap());
        assert!(allows("https://raw.example.com/almanac/skills/SKILL.md"));
        assert!(allows("https://raw.example.com/almanac/skills/a/b.md"));
        assert!(!allows("https://raw.example.com/almanac/skills/../secrets"));
        assert!(!allows("https://raw.example.com/almanac/skillsx"));
        assert!(!allows("http://raw.example.com/almanac/skills/SKILL.md"));
        assert!(!allows(
            "https://raw.example.com.evil/almanac/skills/SKILL.md"
        ));
        assert!(!allows(
            "https://raw.example.com:444/almanac/skills/SKILL.md"
        ));
        assert!(Reach::Anywhere.allows(&Url::parse("http://localhost:7400/x").unwrap()));
        assert!(!Reach::Anywhere.allows(&Url::parse("file:///etc/passwd").unwrap()));
    }
}
