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

pub const MAX_WIDTH: u32 = 1600;
pub const JPEG_QUALITY: u8 = 60;
const HARD_CAP: usize = 4 * 1024 * 1024;

pub fn capture_cursor_monitor() -> anyhow::Result<CapturedImage> {
    let (w, h, bgra) = unsafe { grab()? };
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for px in bgra.chunks_exact(4) {
        rgb.extend_from_slice(&[px[2], px[1], px[0]]);
    }
    let mut img = image::RgbImage::from_raw(w, h, rgb).context("bad capture buffer")?;
    if w > MAX_WIDTH {
        let nh = ((h as u64 * MAX_WIDTH as u64) / w as u64).max(1) as u32;
        img = image::imageops::resize(&img, MAX_WIDTH, nh, image::imageops::FilterType::Triangle);
    }
    let mut quality = JPEG_QUALITY;
    loop {
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality).encode_image(&img)?;
        if out.len() <= HARD_CAP || quality <= 30 {
            return Ok(CapturedImage { jpeg: out, width: img.width(), height: img.height() });
        }
        quality -= 15;
    }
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
