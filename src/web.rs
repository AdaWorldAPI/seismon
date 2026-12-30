//! The program in a web page.
//!
//! The page has a canvas with the id `game`, and serves the unpacked game files at `id1/` beside
//! itself, one by one, so that only what a level needs is loaded. What to do comes from the page's
//! address: `?map=start` starts a level, and `?connect=wss://game.example.org` joins a server.

use std::path::PathBuf;

use seismon::app::{ClientAppConfig, build_client_app, stuff_cmds};
use web_sys::UrlSearchParams;

pub fn main() {
    let search = web_sys::window().and_then(|window| window.location().search().ok());
    let asked = search.and_then(|search| UrlSearchParams::new_with_str(&search).ok());
    // Only these, as anybody can send somebody a link.
    let commands = ["name", "map", "connect"]
        .into_iter()
        .filter_map(|cmd| Some((cmd, asked.as_ref()?.get(cmd)?)))
        .filter(|(_, arg)| arg.chars().all(|c| c.is_ascii_alphanumeric() || "_-.:/".contains(c)))
        .flat_map(|(cmd, arg)| [format!("+{cmd}"), arg])
        .collect::<Vec<_>>();

    build_client_app(ClientAppConfig {
        commands: stuff_cmds(&commands),
        log_filter: Some("warn,wgpu=error".into()),
        ..ClientAppConfig::new(PathBuf::new())
    })
    .run();
}
