//! Captures every screen at once with GDI (the whole virtual desktop, laid out the way Windows
//! arranges the screens), then encodes it with the shared settings.

use agent_core::CapturedImage;
use anyhow::{bail, Context};
use std::ffi::c_void;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, SRCCOPY,
};
use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CMONITORS, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN};

pub fn capture_all_screens() -> anyhow::Result<CapturedImage> {
    let (w, h, bgra, screens) = unsafe { grab()? };
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for px in bgra.chunks_exact(4) {
        rgb.extend_from_slice(&[px[2], px[1], px[0]]);
    }
    let img = image::RgbImage::from_raw(w, h, rgb).context("bad capture buffer")?;
    crate::imaging::encode(img, screens)
}

unsafe fn grab() -> anyhow::Result<(u32, u32, Vec<u8>, usize)> {
    // Physical pixels, whatever the display scaling.
    let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    let screens = GetSystemMetrics(SM_CMONITORS).max(1) as usize;
    let (left, top) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
    let (w, h) = (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
    if w <= 0 || h <= 0 || w > 32768 || h > 16384 {
        bail!("unexpected desktop size {w}x{h}");
    }
    let r = RECT { left, top, right: left + w, bottom: top + h };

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
    Ok((w as u32, h as u32, buf, screens))
}

/// Windows needs no screen-capture permission.
pub fn has_permission() -> bool {
    true
}
pub fn request_permission() {}
