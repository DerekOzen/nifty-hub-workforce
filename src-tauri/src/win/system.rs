//! OS details, launch at sign-in, and the per-user data folder.

use std::path::PathBuf;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE};
use winreg::RegKey;

pub const BUNDLE_ID: &str = "ai.niftyhub.workforce";
pub const PLATFORM: &str = "windows";
pub const RUN_VALUE: &str = "NiftyHubWorkforce";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// `%LOCALAPPDATA%\ai.niftyhub.workforce`, the same folder the uninstaller removes.
pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join(BUNDLE_ID)
}

pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "WINDOWS-PC".into())
}

/// "Windows 11 23H2" (the registry still says "Windows 10" on 11, so the build number decides).
pub fn os_version() -> String {
    let key = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", KEY_READ);
    let Ok(k) = key else { return "Windows".into() };
    let build: u32 = k.get_value::<String, _>("CurrentBuildNumber").ok().and_then(|b| b.parse().ok()).unwrap_or(0);
    let display: String = k.get_value("DisplayVersion").or_else(|_| k.get_value("ReleaseId")).unwrap_or_default();
    let major = if build >= 22000 { "Windows 11" } else { "Windows 10" };
    if display.is_empty() {
        format!("{major} (build {build})")
    } else {
        format!("{major} {display}")
    }
}

pub fn enable_autostart() {
    let Ok(exe) = std::env::current_exe() else { return };
    let value = format!("\"{}\" --autostart", exe.display());
    match RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN_KEY) {
        Ok((k, _)) => {
            if let Err(e) = k.set_value(RUN_VALUE, &value) {
                log::warn!("could not enable launch at sign-in: {e}");
            }
        }
        Err(e) => log::warn!("could not open the Run key: {e}"),
    }
}

pub fn disable_autostart() {
    if let Ok(k) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE) {
        let _ = k.delete_value(RUN_VALUE);
    }
}

/// Nothing extra to remove on Windows: the uninstaller removes the program files.
pub fn remove_app_files() {}
