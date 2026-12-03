//! Once a second: which application is in front, how long since the last input, and whether the
//! desktop is locked or a secure desktop (UAC) is showing.
//!
//! Window titles are never read: no GetWindowText call exists anywhere in this program.

use super::uia::Uia;
use agent_core::{Foreground, Sample};
use std::collections::HashMap;
use std::ffi::c_void;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, FALSE, HANDLE, HWND, LPARAM, TRUE};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, UOI_NAME,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{EnumChildWindows, GetForegroundWindow, GetWindowThreadProcessId};

const CHROMIUM_BROWSERS: &[&str] = &["chrome.exe", "msedge.exe", "brave.exe", "vivaldi.exe", "opera.exe", "chromium.exe"];
const FIREFOX_BROWSERS: &[&str] = &["firefox.exe"];

pub struct Sampler {
    uia: Option<Uia>,
    names: HashMap<String, String>,
}

impl Sampler {
    /// Must be created on the thread that will call `sample` (COM is initialised per thread).
    pub fn new() -> Self {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let uia = match Uia::new() {
            Ok(u) => Some(u),
            Err(e) => {
                log::warn!("UI Automation unavailable, websites will be recorded as the browser only: {e}");
                None
            }
        };
        Self { uia, names: HashMap::new() }
    }

    pub fn sample(&mut self, lock_event: bool) -> Sample {
        let idle_seconds = idle_seconds();
        let locked = lock_event || !input_desktop_is_default();
        if locked {
            return Sample { foreground: None, idle_seconds, locked: true };
        }
        Sample { foreground: self.foreground(), idle_seconds, locked: false }
    }

    fn foreground(&mut self) -> Option<Foreground> {
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.is_invalid() {
                return None;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 {
                return None;
            }
            let mut path = process_path(pid)?;
            let mut target = hwnd;
            if file_name(&path).eq_ignore_ascii_case("ApplicationFrameHost.exe") {
                // Store (UWP) apps are hosted: the real app is a child window in another process.
                if let Some((child, child_pid)) = hosted_child(hwnd, pid) {
                    if let Some(p) = process_path(child_pid) {
                        path = p;
                        target = child;
                    }
                }
            }
            let exe = file_name(&path).to_string();
            let app_name = self.app_name(&path, &exe);
            let lower = exe.to_ascii_lowercase();
            let browser = if CHROMIUM_BROWSERS.contains(&lower.as_str()) {
                Some(false)
            } else if FIREFOX_BROWSERS.contains(&lower.as_str()) {
                Some(true)
            } else {
                None
            };
            let (domain, domain_uncertain) = match (browser, self.uia.as_mut()) {
                (Some(firefox), Some(u)) => match u.address(target, firefox) {
                    Ok(d) => (d, false),
                    Err(()) => (None, true),
                },
                // A browser we can't read at all: never assume it is safe to capture.
                (Some(_), None) => (None, true),
                (None, _) => (None, false),
            };
            Some(Foreground { app_name, app_identifier: exe, domain, domain_uncertain })
        }
    }

    fn app_name(&mut self, path: &str, exe: &str) -> String {
        if let Some(n) = self.names.get(path) {
            return n.clone();
        }
        let name = file_description(path).unwrap_or_else(|| exe.to_string());
        let name = strip_exe(&name).to_string();
        if self.names.len() > 512 {
            self.names.clear();
        }
        self.names.insert(path.to_string(), name.clone());
        name
    }
}

fn strip_exe(name: &str) -> &str {
    if name.len() > 4 && name[name.len() - 4..].eq_ignore_ascii_case(".exe") {
        &name[..name.len() - 4]
    } else {
        name
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Lock screen, sign-in screen or a UAC prompt is showing.
pub fn is_locked() -> bool {
    !input_desktop_is_default()
}

pub fn idle_seconds() -> u64 {
    unsafe {
        let mut lii = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        if GetLastInputInfo(&mut lii).as_bool() {
            (GetTickCount().wrapping_sub(lii.dwTime) / 1000) as u64
        } else {
            0
        }
    }
}

/// True only when the normal user desktop is receiving input. The lock screen, sign-in screen
/// and UAC prompts run on the "Winlogon" secure desktop, which a user process cannot open.
pub fn input_desktop_is_default() -> bool {
    unsafe {
        let Ok(desk) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) else {
            return false;
        };
        let mut buf = [0u16; 128];
        let mut needed = 0u32;
        let ok = GetUserObjectInformationW(
            HANDLE(desk.0),
            UOI_NAME,
            Some(buf.as_mut_ptr() as *mut c_void),
            (buf.len() * 2) as u32,
            Some(&mut needed),
        )
        .is_ok();
        let _ = CloseDesktop(desk);
        if !ok {
            return false;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end]).eq_ignore_ascii_case("Default")
    }
}

fn process_path(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        r.ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

struct ChildSearch {
    host_pid: u32,
    found: Option<(HWND, u32)>,
}

unsafe extern "system" fn child_cb(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
    let s = &mut *(lparam.0 as *mut ChildSearch);
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != 0 && pid != s.host_pid {
        s.found = Some((hwnd, pid));
        return FALSE;
    }
    TRUE
}

fn hosted_child(hwnd: HWND, host_pid: u32) -> Option<(HWND, u32)> {
    let mut s = ChildSearch { host_pid, found: None };
    unsafe {
        let _ = EnumChildWindows(Some(hwnd), Some(child_cb), LPARAM(&mut s as *mut ChildSearch as isize));
    }
    s.found
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The friendly product name from the executable's version resource ("Google Chrome").
pub(crate) fn file_description(path: &str) -> Option<String> {
    unsafe {
        let wpath = wide(path);
        let size = GetFileVersionInfoSizeW(PCWSTR(wpath.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(PCWSTR(wpath.as_ptr()), None, size, data.as_mut_ptr() as *mut c_void).ok()?;

        let mut codes: Vec<String> = Vec::new();
        let mut ptr: *mut c_void = std::ptr::null_mut();
        let mut len = 0u32;
        let tkey = wide("\\VarFileInfo\\Translation");
        if VerQueryValueW(data.as_ptr() as *const c_void, PCWSTR(tkey.as_ptr()), &mut ptr, &mut len).as_bool() && len >= 4 && !ptr.is_null() {
            let p = ptr as *const u16;
            codes.push(format!("{:04x}{:04x}", *p, *p.add(1)));
        }
        codes.extend(["040904b0", "040904e4", "000004b0"].iter().map(|s| s.to_string()));

        for field in ["FileDescription", "ProductName"] {
            for code in &codes {
                let key = wide(&format!("\\StringFileInfo\\{code}\\{field}"));
                let mut vptr: *mut c_void = std::ptr::null_mut();
                let mut vlen = 0u32;
                if VerQueryValueW(data.as_ptr() as *const c_void, PCWSTR(key.as_ptr()), &mut vptr, &mut vlen).as_bool() && vlen > 1 && !vptr.is_null() {
                    let s = std::slice::from_raw_parts(vptr as *const u16, vlen as usize);
                    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
                    let v = String::from_utf16_lossy(&s[..end]).trim().to_string();
                    if !v.is_empty() {
                        return Some(v);
                    }
                }
            }
        }
        None
    }
}
