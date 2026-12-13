//! The admin app. Its data is under `DATA_DIR`, or `rigatonn-admin` in the platform's data
//! directory; it compiles programs with the wasm SDK it embeds, or the one `RIGATONN_WASM_SDK`
//! says.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use freya::prelude::*;

const ICON: &[u8] = include_bytes!("../../../icons/web/icon-512.png");

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    launch(
        LaunchConfig::new().with_window(
            WindowConfig::new(rigatonn_admin::app)
                .with_title("Rigatonn admin")
                .with_app_id("com.rigatonn.admin")
                .with_icon_bytes(ICON)
                .with_size(1280., 820.)
                .with_min_size(900., 560.),
        ),
    );
    // the sync node's threads would keep the process alive
    std::process::exit(0);
}
