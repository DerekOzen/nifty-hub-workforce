//! Captures the display the pointer is on, then shares the Windows encoding (1600 px, JPEG 60).
//! macOS requires the Screen Recording permission; without it nothing is captured.

use agent_core::CapturedImage;
use anyhow::{bail, Context};
use std::ffi::c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
    fn CGEventCreate(source: *const c_void) -> *mut c_void;
    fn CGEventGetLocation(event: *mut c_void) -> CGPoint;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: *const c_void);
}

pub fn has_permission() -> bool {
    unsafe { CGPreflightScreenCaptureAccess() }
}

/// Shows macOS's own prompt the first time and adds the app to the Screen Recording list.
pub fn request_permission() {
    unsafe {
        CGRequestScreenCaptureAccess();
    }
}

fn cursor() -> Option<(i32, i32)> {
    unsafe {
        let ev = CGEventCreate(std::ptr::null());
        if ev.is_null() {
            return None;
        }
        let p = CGEventGetLocation(ev);
        CFRelease(ev as *const c_void);
        Some((p.x as i32, p.y as i32))
    }
}

pub fn capture_cursor_monitor() -> anyhow::Result<CapturedImage> {
    if !has_permission() {
        bail!("Screen Recording permission is off");
    }
    let monitor = match cursor().and_then(|(x, y)| xcap::Monitor::from_point(x, y).ok()) {
        Some(m) => m,
        None => xcap::Monitor::all()?
            .into_iter()
            .find(|m| m.is_primary().unwrap_or(false))
            .context("no display found")?,
    };
    let rgba = monitor.capture_image()?;
    let rgb = image::DynamicImage::ImageRgba8(rgba).to_rgb8();
    crate::imaging::encode(rgb)
}
