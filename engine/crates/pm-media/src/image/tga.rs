//! Truevision TGA stills on Windows (WIC has no TGA codec), decoded by the
//! `image` crate as ImageIO gives them on macOS: 8-bit RGBA in display
//! order (the origin bits applied), palette and 15/16-bit samples expanded,
//! alpha straight unless the TGA 2.0 extension area says premultiplied, and
//! ImageIO's sRGB profile (TGA has no color description). The attribute bit
//! of 15/16-bit samples is not alpha: ImageIO draws such files opaque.

use super::{ImageBackend, ImageColor, ImageFormat, Rgba, StillImage, pool_rgba};
use crate::error::{MediaError, Result};
use crate::pool::FramePool;
use pm_protocol::color::{AlphaMode, Transfer};
use std::path::Path;

/// The TGA 2.0 extension area's attributes type (3 straight alpha, 4
/// premultiplied), when the file has the footer and the area.
fn attributes_type(bytes: &[u8]) -> Option<u8> {
    let footer = bytes.get(bytes.len().checked_sub(26)?..)?;
    if &footer[8..26] != b"TRUEVISION-XFILE.\0" {
        return None;
    }
    let ext = u32::from_le_bytes(footer[..4].try_into().ok()?) as usize;
    // The extension area is 495 bytes; the attributes type is its last.
    (ext > 0).then_some(())?;
    bytes.get(ext + 494).copied()
}

pub fn read(path: &Path, pool: &FramePool) -> Result<StillImage> {
    let bytes = std::fs::read(path)?;
    let decoder = image::codecs::tga::TgaDecoder::new(std::io::Cursor::new(&bytes))
        .map_err(|e| MediaError::Image(format!("TGA: {e}")))?;
    let img = image::DynamicImage::from_decoder(decoder)
        .map_err(|e| MediaError::Image(format!("TGA: {e}")))?;
    // 15/16-bit pixels or palette entries.
    let sixteen = matches!(bytes.get(16), Some(15 | 16))
        || matches!(bytes.get(2), Some(1 | 9)) && matches!(bytes.get(7), Some(15 | 16));
    let alpha = img.color().has_alpha() && !sixteen;
    let mut rgba = img.to_rgba8();
    if !alpha {
        rgba.pixels_mut().for_each(|p| p.0[3] = 255);
    }
    let (w, h) = (rgba.width() as usize, rgba.height() as usize);
    let premultiplied = alpha && attributes_type(&bytes) == Some(4);
    let frame = pool_rgba(
        pool,
        w,
        h,
        Rgba::U8(rgba.as_raw()),
        premultiplied,
        8,
        "image TGA 8-bit".into(),
    )?;
    Ok(StillImage {
        frame,
        format: ImageFormat::Tga,
        backend: ImageBackend::ImageCrate,
        bit_depth: 8,
        float: false,
        color: ImageColor::plain(
            Transfer::DisplayE,
            match (alpha, premultiplied) {
                (false, _) => AlphaMode::Opaque,
                (true, true) => AlphaMode::Premultiplied,
                (true, false) => AlphaMode::Straight,
            },
        )
        .with_icc(super::heif::named_profile(1)),
        orientation: 1,
        oriented: true,
    })
}
