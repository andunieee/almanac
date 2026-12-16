mod app;
mod book;
mod model;
mod node;
mod settings;
#[cfg(test)]
mod ui_tests;

use std::path::PathBuf;

const USAGE: &str = "usage: rigatonn-entries [--dir <data dir>] [--name <peer name>] \
                     [--ledger <id prefix>] [--invite <invite>]...";

fn main() -> anyhow::Result<()> {
    let mut dir = dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rigatonn-entries");
    let host = std::fs::read_to_string("/etc/hostname").unwrap_or_default();
    let mut name = rigatonn_common::default_name(&host, "entries");
    let (mut ledger, mut invites) = (None, Vec::new());
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| anyhow::anyhow!("{USAGE}"));
        match arg.as_str() {
            "--dir" => dir = PathBuf::from(value()?),
            "--name" => name = value()?,
            "--ledger" => ledger = Some(value()?),
            "--invite" => invites.push(value()?),
            _ => anyhow::bail!("{USAGE}"),
        }
    }

    let node = node::Node::open(&dir, &name)?;
    for invite in &invites {
        node.join(invite)?;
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
    let settings = settings::Settings::load(&dir);

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default().with_inner_size([1100.0, 700.0]),
        ..Default::default()
    };
    eframe::run_native(
        "rigatonn entries",
        options,
        Box::new(|cc| {
            node.set_ctx(cc.egui_ctx.clone());
            // the desktop's interface font, its monospace one for entries, and installed fonts
            // for other scripts, hinted and antialiased as the desktop does
            let rendering = fastframe_text::detect();
            let mut fonts = fastframe_fonts::FontSetup::default()
                .monospace(fastframe_fonts::Monospace::System)
                .definitions();
            rendering.apply_to(&mut fonts);
            cc.egui_ctx.set_fonts(fonts);
            let app = app::App::new(Some(node), book, settings).with_rendering(rendering);
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}
