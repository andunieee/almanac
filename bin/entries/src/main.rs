mod app;
mod book;
mod model;
mod node;
#[cfg(test)]
mod ui_tests;

use std::path::PathBuf;

const USAGE: &str = "usage: rigatonn-entries [--dir <data dir>] [--name <peer name>] \
                     [--ledger <id prefix>] [--peer <id or ticket>]...";

fn main() -> anyhow::Result<()> {
    let mut dir = dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rigatonn-entries");
    let mut name = std::fs::read_to_string("/etc/hostname")
        .map(|n| n.trim().to_string())
        .unwrap_or_else(|_| "entries".into());
    let (mut ledger, mut peers) = (None, Vec::new());
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| anyhow::anyhow!("{USAGE}"));
        match arg.as_str() {
            "--dir" => dir = PathBuf::from(value()?),
            "--name" => name = value()?,
            "--ledger" => ledger = Some(value()?),
            "--peer" => peers.push(value()?),
            _ => anyhow::bail!("{USAGE}"),
        }
    }

    let node = node::Node::open(&dir, &name)?;
    for peer in &peers {
        node.connect(peer)?;
    }
    let ledgers = node.library.list();
    let ledger = match &ledger {
        Some(prefix) => Some(
            ledgers
                .into_iter()
                .find(|l| l.id.to_hex().starts_with(prefix.as_str()))
                .ok_or_else(|| anyhow::anyhow!("there's no ledger {prefix} here"))?,
        ),
        None => ledgers.into_iter().next(),
    };
    let book = ledger.map(book::Book::open);

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default().with_inner_size([1100.0, 700.0]),
        ..Default::default()
    };
    eframe::run_native(
        "rigatonn entries",
        options,
        Box::new(|cc| {
            node.set_ctx(cc.egui_ctx.clone());
            Ok(Box::new(app::App::new(Some(node), book)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}
