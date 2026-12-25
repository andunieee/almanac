//! The admin app. Its data is under `DATA_DIR`, or `almanac-admin` in the platform's data
//! directory; it compiles programs with the wasm SDK it embeds, or the one `ALMANAC_WASM_SDK`
//! says. Given a setup's address or file (`almanac-admin mechanic.example.com`), it opens on
//! founding a ledger from it.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use freya::prelude::*;

const ICON: &[u8] = include_bytes!("../../../icons/web/icon-512.png");

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    if let Some(setup) = std::env::args().nth(1) {
        almanac_admin::SETUP.set(setup).ok();
    }
    launch(
        LaunchConfig::new().with_window(
            WindowConfig::new(almanac_admin::app)
                .with_title("Almanac admin")
                .with_app_id("com.almanac.admin")
                .with_icon_bytes(ICON)
                .with_size(1280., 820.)
                .with_min_size(640., 560.),
        ),
    );
    // the sync node's threads would keep the process alive
    std::process::exit(0);
}
