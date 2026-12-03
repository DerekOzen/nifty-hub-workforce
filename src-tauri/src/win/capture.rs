//! Captures the monitor the cursor is on with GDI, scales to at most 1600 px wide and encodes
//! JPEG quality 60.

use agent_core::CapturedImage;
use anyhow::{bail, Context};
use std::ffi::c_void;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, GetMonitorInfoW, MonitorFromPoint, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, MONITORINFO, MONITOR_DEFAULTTONEAREST, SRCCOPY,
};
use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

pub fn capture_cursor_monitor() -> anyhow::Result<CapturedImage> {
    let (w, h, bgra) = unsafe { grab()? };
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for px in bgra.chunks_exact(4) {
        rgb.extend_from_slice(&[px[2], px[1], px[0]]);
    }
    let img = image::RgbImage::from_raw(w, h, rgb).context("bad capture buffer")?;
    crate::imaging::encode(img)
}

unsafe fn grab() -> anyhow::Result<(u32, u32, Vec<u8>)> {
    // Physical pixels, whatever the display scaling.
    let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    let mut pt = POINT::default();
    GetCursorPos(&mut pt)?;
    let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !GetMonitorInfoW(mon, &mut mi).as_bool() {
        bail!("GetMonitorInfo failed");
    }
    let r = mi.rcMonitor;
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || h <= 0 || w > 16384 || h > 16384 {
        bail!("unexpected monitor size {w}x{h}");
    }

    let screen = GetDC(None);
    if screen.is_invalid() {
        bail!("GetDC failed");
    }
    let mem = CreateCompatibleDC(Some(screen));
    let bmp = CreateCompatibleBitmap(screen, w, h);
    let old = SelectObject(mem, bmp.into());
    let blt = BitBlt(mem, 0, 0, w, h, Some(screen), r.left, r.top, SRCCOPY | CAPTUREBLT);

    let mut bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down rows
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
    let lines = GetDIBits(mem, bmp, 0, h as u32, Some(buf.as_mut_ptr() as *mut c_void), &mut bi, DIB_RGB_COLORS);

    SelectObject(mem, old);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(mem);
    ReleaseDC(None, screen);

    blt.context("BitBlt failed")?;
    if lines == 0 {
        bail!("GetDIBits returned no data");
    }
    Ok((w as u32, h as u32, buf))
}

/// Windows needs no screen-capture permission.
pub fn has_permission() -> bool {
    true
}
pub fn request_permission() {}
