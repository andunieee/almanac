//! A text renderer for ledgers' views: prints their elements and reads what to do from stdin.

use crate::text_view;
use anyhow::{anyhow, bail};
use hypereffect::client::Client;
use hypereffect::{Map, RendererMessage};
use rigatonn::{RunEnvironment, Store, ViewOutput, ViewSession};
use std::io::{BufRead, Write};

const HELP: &str = "commands:
  show                  print the elements again
  set <id> <json>       change a control's value, as the user would
  press <id>            press a button
  submit <id>           confirm an input
  dismiss <id>          close a dialog
  quit";

/// Runs the ledger's view called `name`.
pub fn run<S: Store + 'static>(env: &mut RunEnvironment<S>, name: &str) -> anyhow::Result<()> {
    let mut session = env
        .view_session(name)?
        .ok_or_else(|| anyhow!("the ledger has no view called {name}"))?;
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
            ["set", id, json @ ..] => text_view::set(&mut client, id, &json.join(" "))
                .map_err(|e| anyhow!(e))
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

/// Plays out a handler's output, and keeps the view up to date with the state it changed.
fn drive<S: Store + 'static>(
    session: &mut ViewSession<S>,
    env: &mut RunEnvironment<S>,
    client: &mut Client,
    output: ViewOutput,
) -> anyhow::Result<()> {
    let mut output = output;
    loop {
        let changed = session.settle(
            env,
            output,
            &mut |message| client.apply(&message),
            &mut |err| eprintln!("the view says: {err}"),
        )?;
        if !changed {
            return Ok(());
        }
        output = session.state_changed()?;
    }
}

/// Runs an element's handler, and sends the action it fires, if any, to the state module.
fn trigger<S: Store + 'static>(
    session: &mut ViewSession<S>,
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
    writeln!(std::io::stdout().lock(), "{}", text_view::render(client))?;
    Ok(())
}
