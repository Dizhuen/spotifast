//! Spotifast command.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(feature = "desktop")]
mod entrypoint;

#[cfg(feature = "desktop")]
fn main() -> eframe::Result<()> {
    entrypoint::run()
}

#[cfg(all(feature = "webos", not(feature = "desktop")))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    spotifast::platform::webos::shell::run_webos()
}
