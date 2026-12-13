//! views drawn as text, one line per element, for people at a terminal and models trying a view out:
//! text, `[Button] (#id)`, `Label: ⟨value⟩ (#id)` for controls, cards as `┌ Title (#id)`.

use hypereffect::Component;
use hypereffect::client::{Client, ResolvedTree};
use serde_json::Value;

/// What `client` shows, as text.
pub fn render(client: &Client) -> String {
    let mut out = String::new();
    for tree in client.tree() {
        for line in lines(client, &tree, 0) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

/// Writes a control's value to the signal it's bound to. Returns its change handler.
pub fn set(client: &mut Client, id: &str, json: &str) -> Result<&'static str, String> {
    let element = client.get(id).ok_or_else(|| format!("no element {id}"))?;
    let value: Value = serde_json::from_str(json).unwrap_or_else(|_| Value::String(json.into()));
    let path = element.attrs.get("bind").and_then(Value::as_str);
    match (element.component, path) {
        (
            Component::Tabs
            | Component::Input
            | Component::Checkbox
            | Component::Select
            | Component::Slider,
            Some(path),
        ) => {
            client.write(path, value);
            Ok("onChange")
        }
        (
            Component::Tabs
            | Component::Input
            | Component::Checkbox
            | Component::Select
            | Component::Slider,
            None,
        ) => Err(format!("{id} isn't bound to a signal")),
        (other, _) => Err(format!("{id} is a {other}, which has no value")),
    }
}

/// An element drawn as text, one line per leaf.
pub fn lines(client: &Client, el: &ResolvedTree, depth: usize) -> Vec<String> {
    let attr = |name: &str| el.attrs.get(name).cloned().unwrap_or(Value::Null);
    let text = |name: &str| match attr(name) {
        Value::Null => String::new(),
        Value::String(s) => s,
        other => other.to_string(),
    };
    if attr("visible") == Value::Bool(false) {
        return Vec::new();
    }
    let indent = "  ".repeat(depth);
    let id = &el.id;
    let disabled = if attr("disabled") == Value::Bool(true) {
        " disabled"
    } else {
        ""
    };
    let bound = || {
        attr("bind")
            .as_str()
            .and_then(|path| client.value(path))
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_default()
    };
    let children = |depth| -> Vec<String> {
        el.children
            .iter()
            .flat_map(|child| lines(client, child, depth))
            .collect()
    };
    match el.component {
        Component::Column | Component::Tab => children(depth),
        Component::Row => {
            let parts: Vec<String> = children(0).iter().map(|l| l.trim().to_string()).collect();
            vec![format!("{indent}{}", parts.join("  "))]
        }
        Component::Card | Component::Dialog => {
            if el.component == Component::Dialog && attr("open") != Value::Bool(true) {
                return Vec::new();
            }
            let mut out = vec![format!("{indent}┌ {} (#{id})", text("title"))];
            out.extend(children(depth + 1));
            out
        }
        Component::List => {
            let out = children(depth);
            if out.is_empty() && !text("empty").is_empty() {
                return vec![format!("{indent}({})", text("empty"))];
            }
            out
        }
        Component::Tabs => {
            let selected = bound();
            let mut out = Vec::new();
            for (i, tab) in el.children.iter().enumerate() {
                let on = tab.id == selected || (selected.is_empty() && i == 0);
                let label = tab
                    .attrs
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or(&tab.id);
                out.push(format!(
                    "{indent}{} {label} (#{})",
                    if on { "▸" } else { " " },
                    tab.id
                ));
                if on {
                    out.extend(lines(client, tab, depth + 1));
                }
            }
            out
        }
        Component::Text => vec![format!("{indent}{}", text("text"))],
        Component::Notice => vec![format!("{indent}! {}", text("text"))],
        Component::Badge => vec![format!("{indent}({})", text("text"))],
        Component::Image => vec![format!("{indent}[image: {}]", text("alt"))],
        Component::Divider => vec![format!("{indent}────────")],
        Component::Progress => vec![format!("{indent}{} {}", text("label"), text("value"))],
        Component::Button => vec![format!("{indent}[{}] (#{id}{disabled})", text("label"))],
        Component::File => vec![format!(
            "{indent}[file: {}] (#{id}{disabled})",
            text("label")
        )],
        Component::Input => {
            let mut out = vec![format!(
                "{indent}{}: ⟨{}⟩ (#{id}{disabled})",
                text("label"),
                bound()
            )];
            if !text("error").is_empty() {
                out.push(format!("{indent}  ! {}", text("error")));
            }
            out
        }
        Component::Checkbox => {
            let on = bound() == "true";
            vec![format!(
                "{indent}[{}] {} (#{id}{disabled})",
                if on { "x" } else { " " },
                text("label")
            )]
        }
        Component::Select | Component::Slider => {
            vec![format!(
                "{indent}{}: {} (#{id}{disabled})",
                text("label"),
                bound()
            )]
        }
    }
}
