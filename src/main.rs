// A Windows release build is a windowed app: no console window behind it.
// Debug builds keep the console, for `cargo run`'s output.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod immich;
mod import;
mod metadata;
mod player;
mod project;
mod settings;
#[cfg(test)]
mod test_support;
mod thumbs;
mod video;

fn main() -> iced::Result {
    app::run()
}
