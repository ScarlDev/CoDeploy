mod config;
mod model;
mod pty_manager;
mod ui;

use std::path::PathBuf;

fn main() -> gtk4::glib::ExitCode {
    let config_path = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(config::default_config_path);

    ui::run(config_path)
}
