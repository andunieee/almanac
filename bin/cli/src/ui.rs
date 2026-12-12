//! A text renderer for ledgers' UIs: prints their elements and reads what to do from stdin.

use anyhow::{Context, anyhow, bail};
use hypereffect::client::{Client, ResolvedTree};
use hypereffect::{Component, Map, RendererMessage};
use rigatonn::{RunEnvironment, Store, UiOutput, UiSession};
use serde_json::Value;
use std::io::{BufRead, Write};

const HELP: &str = "commands:
  show                  print the elements again
  set <id> <json>       change a control's value, as the user would
  press <id>            press a button
  submit <id>           confirm an input
  dismiss <id>          close a dialog
  quit";

/// Runs the ledger's UI called `name`.
pub fn run<S: Store + 'static>(env: &mut RunEnvironment<S>, name: &str) -> anyhow::Result<()> {
    let mut session = env
        .ui_session(name)?
        .ok_or_else(|| anyhow!("the ledger has no UI called {name}"))?;
    let mut client = Client::new();
    client.hello();
    let output = session.hello(&Map::new())?;
    drive(&mut session, env, &mut client, output)?;
    print(&mut client)?;
    eprintln!("{HELP}");

    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let words: Vec<&str> = line.split_whitespace().collect();
        let result = match words.as_slice() {
            [] => continue,
            ["quit" | "exit"] => break,
            ["show"] => Ok(()),
            ["set", id, json @ ..] => set(&mut client, id, &json.join(" "))
                .and_then(|event| trigger(&mut session, env, &mut client, id, event)),
            ["press", id] => trigger(&mut session, env, &mut client, id, "onPress"),
            ["submit", id] => trigger(&mut session, env, &mut client, id, "onSubmit"),
            ["dismiss", id] => trigger(&mut session, env, &mut client, id, "onDismiss"),
            _ => Err(anyhow!("{HELP}")),
        };
        match result {
            Ok(()) => print(&mut client)?,
            Err(err) => eprintln!("{err:#}"),
        }
    }
    Ok(())
}

/// Plays out a handler's output, and keeps the UI up to date with the state it changed.
fn drive<S: Store + 'static>(
    session: &mut UiSession<S>,
    env: &mut RunEnvironment<S>,
    client: &mut Client,
    output: UiOutput,
) -> anyhow::Result<()> {
    let mut output = output;
    loop {
        let changed = session.settle(
            env,
            output,
            &mut |message| client.apply(&message),
            &mut |err| eprintln!("the program says: {err}"),
        )?;
        if !changed {
            return Ok(());
        }
        output = session.state_changed()?;
    }
}

/// Writes a control's value to the signal it's bound to. Returns its change handler.
fn set(client: &mut Client, id: &str, json: &str) -> anyhow::Result<&'static str> {
    let element = client.get(id).with_context(|| format!("no element {id}"))?;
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
        ) => {
            bail!("{id} isn't bound to a signal")
        }
        (other, _) => bail!("{id} is a {other}, which has no value"),
    }
}

/// Runs an element's handler, and sends the action it fires, if any, to the program.
fn trigger<S: Store + 'static>(
    session: &mut UiSession<S>,
    env: &mut RunEnvironment<S>,
    client: &mut Client,
    id: &str,
    event: &str,
) -> anyhow::Result<()> {
    if !client.contains(id) {
        bail!("no element {id}");
    }
    let Some(line) = client.trigger(id, event) else {
        return Ok(());
    };
    let RendererMessage::Action(action) = RendererMessage::parse(line.trim_end())? else {
        return Ok(());
    };
    let output = session.action(&action)?;
    drive(session, env, client, output)
}

fn print(client: &mut Client) -> anyhow::Result<()> {
    for diagnostic in client.take_diagnostics() {
        eprintln!("renderer: {diagnostic}");
    }
    client.take_changes();
    let mut out = std::io::stdout().lock();
    for tree in client.tree() {
        for line in lines(client, &tree, 0) {
            writeln!(out, "{line}")?;
        }
    }
    writeln!(out)?;
    Ok(())
}

/// An element drawn as text, one line per leaf.
fn lines(client: &Client, el: &ResolvedTree, depth: usize) -> Vec<String> {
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
