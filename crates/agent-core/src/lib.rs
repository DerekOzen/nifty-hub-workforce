//! Platform-independent core of the Nifty Hub Workforce desktop agent.
//!
//! Everything here builds and is tested on any OS. The Windows-specific parts (foreground window,
//! idle time, UI Automation, screen capture, Credential Manager, DPAPI, tray) live in `src-tauri`.

pub mod api;
pub mod crypto;
pub mod domain;
pub mod engine;
pub mod policy;
pub mod segments;
pub mod store;
pub mod transport;

pub use engine::{Agent, CapturedImage, ClockOnResult, DeviceInfo, Foreground, Platform, Prompt, Sample, Status, TrayState};
