//! Captures every display into one image, then shares the Windows encoding settings.
//! macOS requires the Screen Recording permission; without it nothing is captured.

use agent_core::CapturedImage;
use anyhow::{bail, Context};

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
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

/// Captures every display and places each one where macOS arranges it (in points, so a Retina
/// screen and a normal screen line up), one image side by side.
pub fn capture_all_screens() -> anyhow::Result<CapturedImage> {
    if !has_permission() {
        bail!("Screen Recording permission is off");
    }
    let monitors = xcap::Monitor::all()?;
    let mut shots = Vec::new();
    for m in &monitors {
        let (x, y, w, h) = (m.x()?, m.y()?, m.width()?, m.height()?);
        if w == 0 || h == 0 {
            continue;
        }
        match m.capture_image() {
            Ok(img) => shots.push((x, y, w, h, img)),
            Err(e) => log::warn!("one display could not be captured: {e}"),
        }
    }
    if shots.is_empty() {
        bail!("no display could be captured");
    }
    let min_x = shots.iter().map(|s| s.0).min().context("no displays")?;
    let min_y = shots.iter().map(|s| s.1).min().context("no displays")?;
    let max_x = shots.iter().map(|s| s.0 + s.2 as i32).max().context("no displays")?;
    let max_y = shots.iter().map(|s| s.1 + s.3 as i32).max().context("no displays")?;
    let (cw, ch) = ((max_x - min_x) as u32, (max_y - min_y) as u32);
    if cw == 0 || ch == 0 || cw > 32768 || ch > 16384 {
        bail!("unexpected desktop size {cw}x{ch}");
    }
    let screens = shots.len();
    let mut canvas = image::RgbImage::new(cw, ch);
    for (x, y, w, h, img) in shots {
        let rgb = image::DynamicImage::ImageRgba8(img).to_rgb8();
        let scaled = if rgb.width() != w || rgb.height() != h {
            image::imageops::resize(&rgb, w, h, image::imageops::FilterType::Triangle)
        } else {
            rgb
        };
        image::imageops::replace(&mut canvas, &scaled, (x - min_x) as i64, (y - min_y) as i64);
    }
    crate::imaging::encode(canvas, screens)
}
