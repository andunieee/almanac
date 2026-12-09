//! The desktop app. Its data is under `DATA_DIR`, or the platform's data directory; Bluetooth is
//! off with `RIGATONN_BLUETOOTH=0`, e.g. where there's no adapter.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use freya::prelude::*;

const ICON: &[u8] = include_bytes!("../../icons/web/icon-512.png");

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    launch(
        LaunchConfig::new().with_window(
            WindowConfig::new(rigatonn_app::app)
                .with_title("Rigatonn")
                .with_app_id("com.rigatonn.app")
                .with_icon(LaunchConfig::window_icon(ICON))
                .with_size(900., 760.)
                .with_min_size(360., 480.),
        ),
    );
    // the sync node's threads would keep the process alive
    std::process::exit(0);
}
