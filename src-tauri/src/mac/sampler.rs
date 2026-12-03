//! Once a second: which app is in front, seconds since the last input, and whether the screen is
//! locked. Window titles are never read.
//!
//! Browser sites come from the browser itself via AppleScript ("URL of active tab"), which gives
//! the open page's address, not what is being typed in the address bar. The address is reduced to
//! its registrable domain immediately. If macOS hasn't allowed Automation for that browser, or the
//! browser can't be asked (Firefox), the site counts as unknown: the browser is recorded without a
//! domain and no screenshot is taken while it is in front.

use agent_core::domain::{self, DomainInfo};
use agent_core::{Foreground, Sample};
use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
use core_foundation::string::CFString;
use objc2_app_kit::NSWorkspace;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventSourceSecondsSinceLastEventType(state_id: i32, event_type: u32) -> f64;
    fn CGSessionCopyCurrentDictionary() -> CFDictionaryRef;
}

const COMBINED_SESSION_STATE: i32 = 0;
const ANY_INPUT_EVENT: u32 = u32::MAX;
const URL_CACHE: Duration = Duration::from_secs(2);
const SCRIPT_TIMEOUT: Duration = Duration::from_millis(1500);

/// Browsers that answer "URL of the current tab" over AppleScript: (bundle id, expression).
const SCRIPTABLE: &[(&str, &str)] = &[
    ("com.google.Chrome", "URL of active tab of front window"),
    ("com.google.Chrome.beta", "URL of active tab of front window"),
    ("com.microsoft.edgemac", "URL of active tab of front window"),
    ("com.brave.Browser", "URL of active tab of front window"),
    ("com.vivaldi.Vivaldi", "URL of active tab of front window"),
    ("com.operasoftware.Opera", "URL of active tab of front window"),
    ("company.thebrowser.Browser", "URL of active tab of front window"),
    ("com.apple.Safari", "URL of current tab of front window"),
    ("com.apple.SafariTechnologyPreview", "URL of current tab of front window"),
];
/// Browsers whose current site can't be read: always "unknown".
const UNSCRIPTABLE: &[&str] = &["org.mozilla.firefox", "org.mozilla.firefoxdeveloperedition", "org.torproject.torbrowser"];

pub fn idle_seconds() -> u64 {
    let s = unsafe { CGEventSourceSecondsSinceLastEventType(COMBINED_SESSION_STATE, ANY_INPUT_EVENT) };
    if s.is_finite() && s > 0.0 {
        s as u64
    } else {
        0
    }
}

fn dict_bool(dict: &CFDictionary, key: &'static str) -> Option<bool> {
    let k = CFString::from_static_string(key);
    let v = dict.find(k.as_CFTypeRef())?;
    let t = unsafe { CFType::wrap_under_get_rule(*v) };
    t.downcast::<CFBoolean>().map(bool::from)
}

/// Lock screen showing, or this user's session isn't the one on screen (fast user switching).
pub fn is_locked() -> bool {
    unsafe {
        let raw = CGSessionCopyCurrentDictionary();
        if raw.is_null() {
            return true;
        }
        let dict: CFDictionary = CFDictionary::wrap_under_create_rule(raw);
        let locked = dict_bool(&dict, "CGSSessionScreenIsLocked").unwrap_or(false);
        let on_console = dict_bool(&dict, "kCGSSessionOnConsoleKey").unwrap_or(true);
        locked || !on_console
    }
}

struct CachedSite {
    pid: i32,
    at: Instant,
    site: Result<Option<DomainInfo>, ()>,
}

pub struct Sampler {
    cache: Option<CachedSite>,
}

impl Sampler {
    pub fn new() -> Self {
        Self { cache: None }
    }

    pub fn sample(&mut self, lock_event: bool) -> Sample {
        let idle_seconds = idle_seconds();
        if lock_event || is_locked() {
            return Sample { foreground: None, idle_seconds, locked: true };
        }
        Sample { foreground: self.foreground(), idle_seconds, locked: false }
    }

    fn foreground(&mut self) -> Option<Foreground> {
        let (app_name, bundle_id, exe, pid) = objc2::rc::autoreleasepool(|_| {
            let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
            let name = app.localizedName().map(|s| s.to_string()).unwrap_or_default();
            let bundle = app.bundleIdentifier().map(|s| s.to_string());
            let exe = app.executableURL().and_then(|u| u.lastPathComponent()).map(|s| s.to_string());
            Some((name, bundle, exe, app.processIdentifier()))
        })?;
        let app_identifier = bundle_id.clone().or(exe).unwrap_or_else(|| app_name.clone());
        let app_name = if app_name.is_empty() { app_identifier.clone() } else { app_name };

        let (domain, domain_uncertain) = match bundle_id.as_deref() {
            Some(b) if UNSCRIPTABLE.contains(&b) => (None, true),
            Some(b) => match SCRIPTABLE.iter().find(|(id, _)| *id == b) {
                Some((id, expr)) => match self.site(pid, id, expr) {
                    Ok(d) => (d, false),
                    Err(()) => (None, true),
                },
                None => (None, false),
            },
            None => (None, false),
        };
        Some(Foreground { app_name, app_identifier, domain, domain_uncertain })
    }

    fn site(&mut self, pid: i32, bundle_id: &str, expr: &str) -> Result<Option<DomainInfo>, ()> {
        if let Some(c) = &self.cache {
            if c.pid == pid && c.at.elapsed() < URL_CACHE {
                return c.site.clone();
            }
        }
        let site = ask_browser(bundle_id, expr).map(|url| domain::parse_address(&url));
        self.cache = Some(CachedSite { pid, at: Instant::now(), site: site.clone() });
        site
    }
}

/// Asks a running browser for its current tab's address. Err when macOS hasn't allowed it, the
/// browser has no window, or it doesn't answer in time.
fn ask_browser(bundle_id: &str, expr: &str) -> Result<String, ()> {
    let script = format!("tell application id \"{bundle_id}\" to get {expr}");
    let mut child = Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| ())?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return Err(());
                }
                let mut out = String::new();
                child.stdout.take().ok_or(())?.read_to_string(&mut out).map_err(|_| ())?;
                return Ok(out.trim().to_string());
            }
            Ok(None) if start.elapsed() < SCRIPT_TIMEOUT => std::thread::sleep(Duration::from_millis(40)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(());
            }
        }
    }
}
