//! Photoshop documents (PSD, PSB) on Windows (WIC has no Photoshop codec):
//! the flattened composite image the file stores after its layers, which is
//! what ImageIO returns on macOS. Layers are not read.
//!
//! RGB and grayscale at 8, 16 or 32 bits (32 is float), indexed and bitmap
//! documents at 8 and 1 bit keep their samples, with the document's ICC
//! profile (image resource 1039), else ImageIO's sRGB one. CMYK goes through its profile into
//! extended linear sRGB by Little CMS (device CMYK without one), as CMYK
//! TIFFs do. Raw and PackBits composites are read; Lab, duotone and
//! multichannel documents, and ZIP-compressed composites, are refused.
//!
//! When the document is transparent (a negative layer count: "the first
//! alpha channel contains the transparency data for the merged result"),
//! the channel after the color channels is the composite's alpha, and the
//! composite's color is matted against white.

use super::{ImageBackend, ImageColor, ImageFormat, Rgba, StillImage, icc, pool_rgba};
use crate::error::{MediaError, Result};
use crate::pool::FramePool;
use pm_protocol::color::{AlphaMode, Transfer};
use std::path::Path;

fn invalid(what: impl Into<String>) -> MediaError {
    MediaError::invalid(format!("PSD: {}", what.into()))
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(n).filter(|&e| e <= self.b.len());
        let end = end.ok_or_else(|| invalid("truncated"))?;
        let s = &self.b[self.at..end];
        self.at = end;
        Ok(s)
    }
    fn uint(&mut self, n: usize) -> Result<u64> {
        Ok(self.take(n)?.iter().fold(0, |v, &b| (v << 8) | u64::from(b)))
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(self.uint(2)? as u16)
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(self.uint(4)? as u32)
    }
    /// A section: its length (`wide`: 8 bytes, PSB) then its body.
    fn section(&mut self, wide: bool) -> Result<&'a [u8]> {
        let n = self.uint(if wide { 8 } else { 4 })?;
        self.take(usize::try_from(n).map_err(|_| invalid("section length"))?)
    }
}

/// The ICC profile among the image resources (ID 1039).
fn profile(resources: &[u8]) -> Option<Vec<u8>> {
    let mut r = Reader { b: resources, at: 0 };
    while r.at + 12 <= resources.len() {
        if r.take(4).ok()? != b"8BIM" {
            return None;
        }
        let id = r.u16().ok()?;
        // A Pascal name padded to an even size.
        let n = usize::from(*r.b.get(r.at)?);
        r.take((n + 2) & !1).ok()?;
        let size = r.u32().ok()? as usize;
        let data = r.take(size).ok()?;
        if size % 2 == 1 {
            r.take(1).ok()?;
        }
        if id == 1039 {
            return Some(data.to_vec());
        }
    }
    None
}

/// PackBits rows into `out` (`row` bytes each).
fn unpack_bits(src: &[u8], row: usize, out: &mut Vec<u8>) -> Result<()> {
    let start = out.len();
    let mut i = 0;
    while i < src.len() && out.len() - start < row {
        let n = src[i] as i8;
        i += 1;
        if n >= 0 {
            let len = n as usize + 1;
            let run = src.get(i..i + len).ok_or_else(|| invalid("truncated PackBits run"))?;
            out.extend_from_slice(run);
            i += len;
        } else if n != -128 {
            let v = *src.get(i).ok_or_else(|| invalid("truncated PackBits run"))?;
            out.extend(std::iter::repeat_n(v, 1 - n as isize as usize));
            i += 1;
        }
    }
    if out.len() - start != row {
        return Err(invalid("a PackBits row of the wrong length"));
    }
    Ok(())
}

pub fn read(path: &Path, pool: &FramePool) -> Result<StillImage> {
    let bytes = std::fs::read(path)?;
    let mut r = Reader { b: &bytes, at: 0 };
    if r.take(4)? != b"8BPS" {
        return Err(invalid("no signature"));
    }
    let wide = match r.u16()? {
        1 => false,
        2 => true,
        v => return Err(invalid(format!("version {v}"))),
    };
    r.take(6)?;
    let channels = usize::from(r.u16()?);
    let h = r.u32()? as usize;
    let w = r.u32()? as usize;
    let depth = r.u16()?;
    let mode = r.u16()?;
    if w == 0 || h == 0 || w.checked_mul(h).is_none_or(|n| n > 1 << 28) {
        return Err(invalid(format!("a {w}×{h} image")));
    }
    let color_data = r.section(false)?;
    let resources = r.section(false)?;
    let layers = r.section(wide)?;
    // The layer info's count, negative when the merged result is transparent.
    let transparent = {
        let mut l = Reader { b: layers, at: 0 };
        l.uint(if wide { 8 } else { 4 })
            .and_then(|_| l.u16())
            .is_ok_and(|n| (n as i16) < 0)
    };
    let color_channels = match (mode, depth) {
        (0, 1) | (1, 8 | 16 | 32) | (2, 8) => 1,
        (3, 8 | 16 | 32) => 3,
        (4, 8 | 16) => 4,
        _ => {
            return Err(MediaError::unsupported(format!(
                "Photoshop documents in color mode {mode} at {depth} bits"
            )));
        }
    };
    if channels < color_channels {
        return Err(invalid(format!("{channels} channels in color mode {mode}")));
    }
    let alpha = transparent && channels > color_channels && mode != 0 && mode != 2;
    let used = color_channels + usize::from(alpha);
    // Channel planes, as stored (big-endian samples).
    let row = (w * usize::from(depth)).div_ceil(8);
    let compression = r.u16()?;
    let planes: Vec<Vec<u8>> = match compression {
        0 => (0..used)
            .map(|_| r.take(row * h).map(<[u8]>::to_vec))
            .collect::<Result<_>>()?,
        1 => {
            let count = if wide { 4 } else { 2 };
            let lengths: Vec<usize> = (0..channels * h)
                .map(|_| r.uint(count).map(|v| v as usize))
                .collect::<Result<_>>()?;
            let mut planes = Vec::with_capacity(used);
            for c in 0..used {
                let mut plane = Vec::with_capacity(row * h);
                for y in 0..h {
                    let src = r.take(lengths[c * h + y])?;
                    unpack_bits(src, row, &mut plane)?;
                }
                planes.push(plane);
            }
            planes
        }
        c => {
            return Err(MediaError::unsupported(format!(
                "Photoshop composites with compression {c}"
            )));
        }
    };
    let icc = profile(resources);
    let n = w * h;
    let label = format!("Photoshop composite {depth}-bit");
    let u16_at = |p: &[u8], i: usize| u16::from_be_bytes([p[2 * i], p[2 * i + 1]]);
    let matte = |a: bool| {
        if a {
            AlphaMode::PremultipliedWithColor { matte: [1.0; 3] }
        } else {
            AlphaMode::Opaque
        }
    };
    let still = |frame, bits: u8, float: bool, color: ImageColor| StillImage {
        frame,
        format: ImageFormat::Psd,
        backend: ImageBackend::ImageIo,
        bit_depth: bits,
        float,
        color,
        orientation: 1,
        oriented: true,
    };
    if mode == 4 {
        // CMYK samples count ink inversely (0 is full ink).
        let wide_samples = depth == 16;
        let mut ink = Vec::with_capacity(n * 4 * usize::from(depth / 8));
        for i in 0..n {
            for p in &planes[..4] {
                if wide_samples {
                    ink.extend_from_slice(&(u16::MAX - u16_at(p, i)).to_le_bytes());
                } else {
                    ink.push(255 - p[i]);
                }
            }
        }
        let alpha_of = |i: usize| -> f32 {
            match alpha {
                false => 1.0,
                true if wide_samples => f32::from(u16_at(&planes[4], i)) / 65535.0,
                true => f32::from(planes[4][i]) / 255.0,
            }
        };
        return Ok(match icc {
            Some(profile) => {
                let mut linear = super::imageio::cmyk_to_linear_srgb(&profile, &ink, wide_samples)?;
                for (i, px) in linear.chunks_exact_mut(4).enumerate() {
                    px[3] = alpha_of(i);
                }
                let half: Vec<u16> = linear.iter().map(|&v| half::f16::from_f32(v).to_bits()).collect();
                let frame = pool_rgba(pool, w, h, Rgba::F16(&half), alpha, 16, label)?;
                let mut color = ImageColor::plain(Transfer::Linear, matte(alpha)).with_icc(Some(profile));
                color.icc_class = Some(icc::IccClass::ConvertedToSrgb);
                still(frame, 16, true, color)
            }
            None => {
                let mut rgba = super::imageio::device_cmyk(&ink, wide_samples);
                for (i, px) in rgba.chunks_exact_mut(4).enumerate() {
                    px[3] = (alpha_of(i) * 65535.0).round() as u16;
                }
                let frame = pool_rgba(pool, w, h, Rgba::U16(&rgba), alpha, 16, label)?;
                still(frame, 16, false, ImageColor::plain(Transfer::DisplayE, matte(alpha)))
            }
        });
    }
    // The color planes of each pixel: RGB, or gray repeated.
    let pick = |c: usize| if color_channels == 3 { c } else { 0 };
    let a_plane = alpha.then(|| color_channels);
    let frame = match depth {
        1 => {
            // Bitmap: 1 is black.
            let mut px = Vec::with_capacity(n * 4);
            for y in 0..h {
                for x in 0..w {
                    let bit = planes[0][y * row + x / 8] >> (7 - x % 8) & 1;
                    let v = if bit == 1 { 0 } else { 255 };
                    px.extend_from_slice(&[v, v, v, 255]);
                }
            }
            pool_rgba(pool, w, h, Rgba::U8(&px), false, 8, label)?
        }
        8 if mode == 2 => {
            if color_data.len() < 768 {
                return Err(invalid("an indexed document without its color table"));
            }
            let mut px = Vec::with_capacity(n * 4);
            for &k in &planes[0] {
                let k = usize::from(k);
                px.extend_from_slice(&[color_data[k], color_data[256 + k], color_data[512 + k], 255]);
            }
            pool_rgba(pool, w, h, Rgba::U8(&px), false, 8, label)?
        }
        8 => {
            let mut px = Vec::with_capacity(n * 4);
            for i in 0..n {
                for c in 0..3 {
                    px.push(planes[pick(c)][i]);
                }
                px.push(a_plane.map_or(255, |a| planes[a][i]));
            }
            pool_rgba(pool, w, h, Rgba::U8(&px), alpha, 8, label)?
        }
        16 => {
            let mut px = Vec::with_capacity(n * 4);
            for i in 0..n {
                for c in 0..3 {
                    px.push(u16_at(&planes[pick(c)], i));
                }
                px.push(a_plane.map_or(u16::MAX, |a| u16_at(&planes[a], i)));
            }
            pool_rgba(pool, w, h, Rgba::U16(&px), alpha, 16, label)?
        }
        _ => {
            let f = |p: &[u8], i: usize| f32::from_be_bytes([p[4 * i], p[4 * i + 1], p[4 * i + 2], p[4 * i + 3]]);
            let mut px = Vec::with_capacity(n * 4);
            for i in 0..n {
                for c in 0..3 {
                    px.push(f(&planes[pick(c)], i));
                }
                px.push(a_plane.map_or(1.0, |a| f(&planes[a], i)));
            }
            pool_rgba(pool, w, h, Rgba::F32(&px), alpha, 32, label)?
        }
    };
    let float = depth == 32;
    let bits = match depth {
        1 | 8 => 8,
        d => d as u8,
    };
    let transfer = if float { Transfer::Linear } else { Transfer::DisplayE };
    // Untagged RGB, indexed and bitmap documents get ImageIO's sRGB profile
    // (32-bit float ones are linear).
    let icc = icc.or_else(|| (mode != 1 && !float).then(|| super::heif::named_profile(1)).flatten());
    let color = ImageColor::plain(transfer, matte(alpha)).with_icc(icc);
    Ok(still(frame, bits, float, color))
}
