//! Shared screenshot encoding: at most 1600 px wide for one screen (3200 px when several screens
//! are side by side), JPEG quality 60, hard cap 4 MB.

use agent_core::CapturedImage;

pub const MAX_WIDTH_ONE_SCREEN: u32 = 1600;
pub const MAX_WIDTH_MULTI_SCREEN: u32 = 3200;
pub const JPEG_QUALITY: u8 = 60;
const HARD_CAP: usize = 4 * 1024 * 1024;

pub fn encode(mut img: image::RgbImage, screens: usize) -> anyhow::Result<CapturedImage> {
    let max_width = if screens > 1 { MAX_WIDTH_MULTI_SCREEN } else { MAX_WIDTH_ONE_SCREEN };
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        anyhow::bail!("empty capture");
    }
    if w > max_width {
        let nh = ((h as u64 * max_width as u64) / w as u64).max(1) as u32;
        img = image::imageops::resize(&img, max_width, nh, image::imageops::FilterType::Triangle);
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
