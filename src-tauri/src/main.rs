// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(any(windows, target_os = "macos"))]
mod app;
#[cfg(any(windows, target_os = "macos"))]
mod imaging;
#[cfg(any(windows, target_os = "macos"))]
mod logger;

// Each platform module exposes the same API: capture, events, sampler, secrets, system.
#[cfg(windows)]
#[path = "win/mod.rs"]
mod os;
#[cfg(target_os = "macos")]
#[path = "mac/mod.rs"]
mod os;

#[cfg(any(windows, target_os = "macos"))]
fn main() {
    app::run();
}

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {
    eprintln!("Nifty Hub Workforce runs on Windows and macOS. The shared logic lives in crates/agent-core.");
}
