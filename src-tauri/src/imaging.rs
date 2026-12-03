//! Shared screenshot encoding: at most 1600 px wide, JPEG quality 60, hard cap 4 MB.

use agent_core::CapturedImage;

pub const MAX_WIDTH: u32 = 1600;
pub const JPEG_QUALITY: u8 = 60;
const HARD_CAP: usize = 4 * 1024 * 1024;

pub fn encode(mut img: image::RgbImage) -> anyhow::Result<CapturedImage> {
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        anyhow::bail!("empty capture");
    }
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
