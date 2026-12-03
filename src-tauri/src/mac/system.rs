//! macOS details, launch at login (a LaunchAgent), the data folder and self-removal.

use std::path::PathBuf;
use std::process::Command;

pub const BUNDLE_ID: &str = "ai.niftyhub.workforce";
pub const PLATFORM: &str = "macos";

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

/// `~/Library/Application Support/ai.niftyhub.workforce`
pub fn data_dir() -> PathBuf {
    home().join("Library/Application Support").join(BUNDLE_ID)
}

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then_some(s)
}

pub fn computer_name() -> String {
    run("/usr/sbin/scutil", &["--get", "ComputerName"])
        .or_else(|| run("/bin/hostname", &["-s"]))
        .unwrap_or_else(|| "MAC".into())
}

/// "macOS 15.1"
pub fn os_version() -> String {
    match run("/usr/bin/sw_vers", &["-productVersion"]) {
        Some(v) => format!("macOS {v}"),
        None => "macOS".into(),
    }
}

fn launch_agent() -> PathBuf {
    home().join("Library/LaunchAgents").join(format!("{BUNDLE_ID}.plist"))
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Starts the app at login. Only for an installed app bundle, never for a dev build.
pub fn enable_autostart() {
    let Ok(exe) = std::env::current_exe() else { return };
    let exe = exe.display().to_string();
    if !exe.contains(".app/Contents/MacOS/") {
        return;
    }
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{BUNDLE_ID}</string>
  <key>ProgramArguments</key>
  <array><string>{}</string><string>--autostart</string></array>
  <key>RunAtLoad</key><true/>
  <key>ProcessType</key><string>Interactive</string>
</dict>
</plist>
"#,
        xml_escape(&exe)
    );
    let path = launch_agent();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(&path, plist) {
        log::warn!("could not enable launch at login: {e}");
    }
}

pub fn disable_autostart() {
    let _ = std::fs::remove_file(launch_agent());
}

/// Removes the app bundle itself (macOS has no uninstaller). Best effort: if the Mac doesn't allow
/// it, the employee can drag the app to the Bin; all data is already gone.
pub fn remove_app_files() {
    let Ok(exe) = std::env::current_exe() else { return };
    if let Some(bundle) = exe.ancestors().find(|p| p.extension().map(|e| e == "app").unwrap_or(false)) {
        if let Err(e) = std::fs::remove_dir_all(bundle) {
            log::warn!("could not remove the app bundle: {e}");
        }
    }
}
