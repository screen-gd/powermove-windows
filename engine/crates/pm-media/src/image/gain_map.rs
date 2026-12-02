//! Gain-map stills on Windows, read as ImageIO reads them on macOS: the
//! base image with its gain map applied at the headroom the map describes,
//! returned as BT.709 PQ codes (SDR white at 203 cd/m²) at 16 bits, with the
//! headroom as the content peak.
//!
//! Where the map and its metadata are:
//!
//! - HEIC and AVIF: an ISO 21496-1 `tmap` derived item (its data is the
//!   metadata; its `dimg` references are the base and the gain map), or, in
//!   HEIC, Apple's auxiliary HDR gain map with the headroom in the EXIF
//!   maker note.
//! - JPEG: the second image of the MPF segment, with ISO 21496-1 metadata
//!   in an APP2 segment (`urn:iso:std:iso:ts:21496:-1`), Adobe's XMP
//!   `hdrgm` (Ultra HDR), or Apple's XMP `HDRGainMap` with the headroom in
//!   the primary image's maker note.
//!
//! The map is applied in the base's color space after decoding the base to
//! linear BT.709 light (through its ICC profile with Little CMS, else its
//! H.273 description, else sRGB).

use super::avif::{self, Meta};
use super::heif::{self, Decoded};
use super::{ImageBackend, ImageColor, ImageFormat, Rgba, StillImage, orient, pool_rgba};
use crate::error::{MediaError, Result};
use crate::pool::FramePool;
use pm_protocol::color::{AlphaMode, Transfer};
use std::path::Path;

/// SDR white in PQ output, cd/m² (ImageIO's HDR decode, BT.2408).
const SDR_WHITE: f32 = 203.0;

const ISO_URN: &[u8] = b"urn:iso:std:iso:ts:21496:-1\0";

/// How a gain map turns the base into the HDR picture.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Model {
    /// ISO 21496-1 (and Adobe's `hdrgm`, which has the same terms). Logs
    /// are base 2.
    Iso {
        min: [f32; 3],
        max: [f32; 3],
        gamma: [f32; 3],
        base_offset: [f32; 3],
        alternate_offset: [f32; 3],
        base_headroom: f32,
        alternate_headroom: f32,
        /// The base is the HDR rendition (the map leads to SDR).
        backward: bool,
    },
    /// Apple's HDR gain map: `hdr = sdr × (1 + (headroom − 1) × map)`, the
    /// map sRGB-encoded.
    Apple { headroom: f32 },
}

impl Model {
    /// The peak over SDR white the HDR picture reaches.
    fn headroom(&self) -> f32 {
        match self {
            Model::Iso {
                alternate_headroom,
                base_headroom,
                backward,
                ..
            } => 2f32.powf(if *backward { *base_headroom } else { *alternate_headroom }),
            Model::Apple { headroom } => *headroom,
        }
    }
}

/// ISO 21496-1 `GainMapMetadata` (from its `minimum_version`): fractions,
/// one or three channels, with or without a common denominator.
pub(super) fn parse_iso(b: &[u8]) -> Option<Model> {
    let mut c = avif::Cursor::new(b);
    if c.u16().ok()? != 0 {
        return None;
    }
    let _writer = c.u16().ok()?;
    let flags = c.u8().ok()?;
    let channels = if flags & 0x80 != 0 { 3 } else { 1 };
    let backward = flags & 0x04 != 0;
    // With a common denominator, it comes first.
    let common = if flags & 0x08 != 0 {
        Some(c.u32().ok()?)
    } else {
        None
    };
    let mut read = |signed: bool, den: Option<u32>| -> Option<f32> {
        let n = c.u32().ok()?;
        let d = match den {
            Some(d) => d,
            None => c.u32().ok()?,
        };
        if d == 0 {
            return None;
        }
        let n = if signed { f64::from(n as i32) } else { f64::from(n) };
        Some((n / f64::from(d)) as f32)
    };
    let (mut min, mut max, mut gamma, mut base_offset, mut alternate_offset) =
        ([0f32; 3], [0f32; 3], [1f32; 3], [0f32; 3], [0f32; 3]);
    let (base_headroom, alternate_headroom);
    if let Some(d) = common {
        base_headroom = read(false, Some(d))?;
        alternate_headroom = read(false, Some(d))?;
        for i in 0..channels {
            min[i] = read(true, Some(d))?;
            max[i] = read(true, Some(d))?;
            gamma[i] = read(false, Some(d))?;
            base_offset[i] = read(true, Some(d))?;
            alternate_offset[i] = read(true, Some(d))?;
        }
    } else {
        base_headroom = read(false, None)?;
        alternate_headroom = read(false, None)?;
        for i in 0..channels {
            min[i] = read(true, None)?;
            max[i] = read(true, None)?;
            gamma[i] = read(false, None)?;
            base_offset[i] = read(true, None)?;
            alternate_offset[i] = read(true, None)?;
        }
    }
    if channels == 1 {
        for v in [&mut min, &mut max, &mut gamma, &mut base_offset, &mut alternate_offset] {
            v[1] = v[0];
            v[2] = v[0];
        }
    }
    gamma.iter().all(|g| *g > 0.0).then_some(Model::Iso {
        min,
        max,
        gamma,
        base_offset,
        alternate_offset,
        base_headroom,
        alternate_headroom,
        backward,
    })
}

/// An XMP property of `name` (`ns:Name`) as an attribute or an element;
/// per-channel values (an `rdf:Seq`) give three.
fn xmp_values(xmp: &str, name: &str) -> Option<Vec<f32>> {
    let attr = format!("{name}=\"");
    if let Some(at) = xmp.find(&attr) {
        let rest = &xmp[at + attr.len()..];
        return rest[..rest.find('"')?].trim().parse().ok().map(|v| vec![v]);
    }
    let open = format!("<{name}>");
    let at = xmp.find(&open)? + open.len();
    let body = &xmp[at..at + xmp[at..].find(&format!("</{name}>"))?];
    if body.contains("<rdf:li") {
        let values: Vec<f32> = body
            .split("<rdf:li>")
            .skip(1)
            .filter_map(|li| li.split("</rdf:li>").next()?.trim().parse().ok())
            .collect();
        return (!values.is_empty()).then_some(values);
    }
    body.trim().parse().ok().map(|v| vec![v])
}

/// Adobe's gain map XMP (`hdrgm`, Ultra HDR), with its defaults.
pub(super) fn parse_hdrgm(xmp: &str) -> Option<Model> {
    xmp.contains("hdrgm:Version").then_some(())?;
    let three = |name: &str, default: Option<f32>| -> Option<[f32; 3]> {
        match xmp_values(xmp, name) {
            Some(v) if v.len() >= 3 => Some([v[0], v[1], v[2]]),
            Some(v) => Some([v[0]; 3]),
            None => default.map(|d| [d; 3]),
        }
    };
    let one = |name: &str, default: Option<f32>| -> Option<f32> {
        xmp_values(xmp, name).map(|v| v[0]).or(default)
    };
    Some(Model::Iso {
        min: three("hdrgm:GainMapMin", Some(0.0))?,
        max: three("hdrgm:GainMapMax", None)?,
        gamma: three("hdrgm:Gamma", Some(1.0))?,
        base_offset: three("hdrgm:OffsetSDR", Some(1.0 / 64.0))?,
        alternate_offset: three("hdrgm:OffsetHDR", Some(1.0 / 64.0))?,
        base_headroom: one("hdrgm:HDRCapacityMin", Some(0.0))?,
        alternate_headroom: one("hdrgm:HDRCapacityMax", None)?,
        backward: xmp_values(xmp, "hdrgm:BaseRenditionIsHDR").is_some()
            || xmp.contains("hdrgm:BaseRenditionIsHDR=\"True\""),
    })
}

/// Apple's headroom from maker note tags 33 and 48 ("Applying Apple HDR
/// effect to your photos").
fn apple_headroom(m33: f32, m48: f32) -> f32 {
    let stops = if m33 < 1.0 {
        if m48 <= 0.01 {
            -20.0 * m48 + 1.8
        } else {
            -0.101 * m48 + 1.601
        }
    } else if m48 <= 0.01 {
        -70.0 * m48 + 3.0
    } else {
        -0.303 * m48 + 2.303
    };
    2f32.powf(stops.max(0.0))
}

/// Tags 33 and 48 of the Apple maker note inside a TIFF (EXIF) block.
fn apple_maker_note(tiff: &[u8]) -> Option<(f32, f32)> {
    let le = match tiff.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u32_at = |b: &[u8], o: usize, le: bool| -> Option<u32> {
        let v: [u8; 4] = b.get(o..o + 4)?.try_into().ok()?;
        Some(if le { u32::from_le_bytes(v) } else { u32::from_be_bytes(v) })
    };
    // (tag, type, count, value or offset) of an IFD's entries.
    let entries = |b: &[u8], ifd: usize, le: bool| -> Vec<(u16, u16, u32, u32, usize)> {
        let u16b = |o: usize| -> Option<u16> {
            let v: [u8; 2] = b.get(o..o + 2)?.try_into().ok()?;
            Some(if le { u16::from_le_bytes(v) } else { u16::from_be_bytes(v) })
        };
        let n = u16b(ifd).unwrap_or(0) as usize;
        (0..n.min(512))
            .filter_map(|k| {
                let e = ifd + 2 + 12 * k;
                Some((u16b(e)?, u16b(e + 2)?, u32_at(b, e + 4, le)?, u32_at(b, e + 8, le)?, e + 8))
            })
            .collect()
    };
    let ifd0 = u32_at(tiff, 4, le)? as usize;
    let exif = entries(tiff, ifd0, le).into_iter().find(|e| e.0 == 0x8769)?.3 as usize;
    let note = entries(tiff, exif, le).into_iter().find(|e| e.0 == 0x927C)?;
    let at = note.3 as usize;
    let mn = tiff.get(at..at + note.2 as usize)?;
    if !mn.starts_with(b"Apple iOS\0") {
        return None;
    }
    // "Apple iOS\0", version, byte order, then the IFD; offsets from the
    // note's start.
    let le = mn.get(12..14)? == b"II";
    let rational = |e: &(u16, u16, u32, u32, usize)| -> Option<f32> {
        let o = e.3 as usize;
        let n = u32_at(mn, o, le)?;
        let d = u32_at(mn, o + 4, le)?;
        let n = if e.1 == 10 { f64::from(n as i32) } else { f64::from(n) };
        (d != 0).then(|| (n / f64::from(d)) as f32)
    };
    let list = entries(mn, 14, le);
    let get = |tag: u16| list.iter().find(|e| e.0 == tag).and_then(|e| match e.1 {
        5 | 10 => rational(e),
        9 | 4 => Some(e.3 as i32 as f32),
        _ => None,
    });
    Some((get(33)?, get(48)?))
}

/// The gain map item of a HEIF or AVIF and its model: a `tmap` whose first
/// input is the primary (ISO 21496-1), else Apple's auxiliary map.
pub(super) fn heif_map(meta: &Meta) -> Option<(u32, Model)> {
    let primary = meta.primary;
    let iso = meta.types.iter().filter(|(_, t)| *t == b"tmap").find_map(|(&id, _)| {
        let inputs = meta.referenced(b"dimg", id);
        if inputs.len() != 2 || inputs[0] != primary {
            return None;
        }
        let data = meta.data(id).ok()?;
        // `tmap` version 0, then the metadata.
        (*data.first()? == 0).then_some(())?;
        Some((inputs[1], parse_iso(&data[1..])?))
    });
    iso.or_else(|| {
        let aux = heif::auxiliary(meta, primary, false, heif::APPLE_GAIN_MAP)?;
        let exif = meta
            .refs
            .iter()
            .filter(|(t, _, to)| t == b"cdsc" && to.contains(&primary))
            .map(|(_, from, _)| *from)
            .find(|f| meta.types.get(f) == Some(b"Exif"))?;
        let data = meta.data(exif).ok()?;
        let offset = u32::from_be_bytes(data.get(..4)?.try_into().ok()?) as usize;
        let (m33, m48) = apple_maker_note(data.get(4 + offset..)?)?;
        Some((aux, Model::Apple {
            headroom: apple_headroom(m33, m48),
        }))
    })
}

/// The JPEG segments (marker, body) before the first scan.
fn jpeg_segments(b: &[u8]) -> Vec<(u8, &[u8])> {
    let mut out = Vec::new();
    let mut at = 2;
    while at + 4 <= b.len() && b[at] == 0xFF {
        let marker = b[at + 1];
        if matches!(marker, 0xDA | 0xD9) {
            break;
        }
        let len = usize::from(u16::from_be_bytes([b[at + 2], b[at + 3]]));
        let Some(body) = b.get(at + 4..at + 2 + len) else {
            break;
        };
        out.push((marker, body));
        at += 2 + len;
    }
    out
}

/// The second image of a JPEG's MPF index (the gain map).
fn mpf_secondary(b: &[u8]) -> Option<&[u8]> {
    // The MPF segment's offsets count from its TIFF header.
    let mut at = 2;
    let (mpf, start) = loop {
        if at + 4 > b.len() || b[at] != 0xFF || matches!(b[at + 1], 0xDA | 0xD9) {
            return None;
        }
        let len = usize::from(u16::from_be_bytes([b[at + 2], b[at + 3]]));
        if b[at + 1] == 0xE2 && b.get(at + 4..at + 8) == Some(b"MPF\0") {
            break (b.get(at + 8..at + 2 + len)?, at + 8);
        }
        at += 2 + len;
    };
    let le = match mpf.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |o: usize| -> Option<u16> {
        let v: [u8; 2] = mpf.get(o..o + 2)?.try_into().ok()?;
        Some(if le { u16::from_le_bytes(v) } else { u16::from_be_bytes(v) })
    };
    let u32_at = |o: usize| -> Option<u32> {
        let v: [u8; 4] = mpf.get(o..o + 4)?.try_into().ok()?;
        Some(if le { u32::from_le_bytes(v) } else { u32::from_be_bytes(v) })
    };
    let ifd = u32_at(4)? as usize;
    let n = usize::from(u16_at(ifd)?);
    let entries = (0..n).find_map(|k| {
        let e = ifd + 2 + 12 * k;
        (u16_at(e)? == 0xB002).then(|| Some((u32_at(e + 4)?, u32_at(e + 8)?)))?
    })?;
    let (count, offset) = (entries.0 as usize / 16, entries.1 as usize);
    (count >= 2).then_some(())?;
    let e = offset + 16;
    let size = u32_at(e + 4)? as usize;
    let image = start + u32_at(e + 8)? as usize;
    let img = b.get(image..image.checked_add(size)?)?;
    img.starts_with(&[0xFF, 0xD8]).then_some(img)
}

/// The XMP packet of a JPEG's APP1 segments.
fn jpeg_xmp(b: &[u8]) -> Option<String> {
    const XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
    jpeg_segments(b)
        .into_iter()
        .find(|(m, s)| *m == 0xE1 && s.starts_with(XMP))
        .map(|(_, s)| String::from_utf8_lossy(&s[XMP.len()..]).into_owned())
}

/// A JPEG's gain map image and model.
fn jpeg_map(b: &[u8]) -> Option<(&[u8], Model)> {
    let map = mpf_secondary(b)?;
    let iso = jpeg_segments(map)
        .into_iter()
        .find(|(m, s)| *m == 0xE2 && s.starts_with(ISO_URN) && s.len() > ISO_URN.len() + 4)
        .and_then(|(_, s)| parse_iso(&s[ISO_URN.len()..]));
    let model = iso
        .or_else(|| parse_hdrgm(&jpeg_xmp(map)?))
        .or_else(|| {
            // Apple's map: its XMP names it; the headroom is in the
            // primary's maker note.
            jpeg_xmp(map)?.contains("HDRGainMap").then_some(())?;
            let exif = jpeg_segments(b)
                .into_iter()
                .find(|(m, s)| *m == 0xE1 && s.starts_with(b"Exif\0\0"))?
                .1;
            let (m33, m48) = apple_maker_note(&exif[6..])?;
            Some(Model::Apple {
                headroom: apple_headroom(m33, m48),
            })
        })?;
    Some((map, model))
}

/// Whether the still carries a gain map this reader applies.
pub fn has(path: &Path, format: ImageFormat) -> Result<bool> {
    Ok(match format {
        ImageFormat::Jpeg => jpeg_map(&std::fs::read(path)?).is_some(),
        ImageFormat::Avif | ImageFormat::Heif => {
            let file = std::fs::read(path)?;
            Meta::parse(&file).ok().and_then(|m| heif_map(&m)).is_some()
        }
        _ => false,
    })
}

/// The sRGB EOTF.
fn srgb_linear(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// Linear RGB in these H.273 primaries to BT.709.
fn to_709(primaries: u8) -> Option<[[f32; 3]; 3]> {
    match primaries {
        // Display P3 (and DCI-P3's gamut, read with a D65 white).
        11 | 12 => Some([
            [1.224_940, -0.224_940, 0.0],
            [-0.042_057, 1.042_057, 0.0],
            [-0.019_638, -0.078_636, 1.098_274],
        ]),
        9 => Some([
            [1.660_491, -0.587_641, -0.072_850],
            [-0.124_550, 1.132_900, -0.008_349],
            [-0.018_151, -0.100_579, 1.118_730],
        ]),
        _ => None,
    }
}

/// A base image's RGB (nonlinear 0..1, 4 per pixel) as linear BT.709
/// light, SDR white 1: through its ICC profile, else its H.273 primaries and
/// transfer, else sRGB.
fn linear_709(rgba: &[f32], icc: Option<&[u8]>, cicp: Option<[u8; 4]>) -> Result<Vec<[f32; 3]>> {
    let color: Vec<[f32; 3]> = rgba.chunks_exact(4).map(|p| [p[0], p[1], p[2]]).collect();
    if let Some(profile) = icc {
        let src = super::imageio::icc(profile)?;
        let dst = super::imageio::linear_srgb()?;
        let mut out = vec![[0f32; 3]; color.len()];
        let fail = |e: lcms2::Error| MediaError::Image(format!("Little CMS: {e}"));
        match src.color_space() {
            lcms2::ColorSpaceSignature::GrayData => {
                let gray: Vec<f32> = color.iter().map(|p| p[0]).collect();
                lcms2::Transform::<f32, [f32; 3]>::new(
                    &src,
                    lcms2::PixelFormat::GRAY_FLT,
                    &dst,
                    lcms2::PixelFormat::RGB_FLT,
                    lcms2::Intent::RelativeColorimetric,
                )
                .map_err(fail)?
                .transform_pixels(&gray, &mut out);
            }
            _ => {
                lcms2::Transform::<[f32; 3], [f32; 3]>::new(
                    &src,
                    lcms2::PixelFormat::RGB_FLT,
                    &dst,
                    lcms2::PixelFormat::RGB_FLT,
                    lcms2::Intent::RelativeColorimetric,
                )
                .map_err(fail)?
                .transform_pixels(&color, &mut out);
            }
        }
        return Ok(out);
    }
    let (primaries, transfer) = cicp.map_or((1, 13), |c| (c[0], c[1]));
    let eotf = |v: f32| match transfer {
        4 => v.max(0.0).powf(2.2),
        5 => v.max(0.0).powf(2.8),
        8 => v,
        _ => srgb_linear(v),
    };
    let m = to_709(primaries);
    Ok(color
        .into_iter()
        .map(|p| {
            let l = p.map(eotf);
            match m {
                Some(m) => [0, 1, 2].map(|r| m[r][0] * l[0] + m[r][1] * l[1] + m[r][2] * l[2]),
                None => l,
            }
        })
        .collect())
}

/// The PQ code (SMPTE ST 2084) of `nits`, 0..1.
fn pq(nits: f32) -> f32 {
    let (m1, m2) = (0.159_301_76_f64, 78.843_75_f64);
    let (c1, c2, c3) = (0.835_937_5_f64, 18.851_562_5_f64, 18.687_5_f64);
    let y = (f64::from(nits) / 10_000.0).clamp(0.0, 1.0).powf(m1);
    ((c1 + c2 * y) / (1.0 + c3 * y)).powf(m2) as f32
}

/// A gain map's samples, 0..1, 1 or 3 per pixel.
struct Map {
    width: usize,
    height: usize,
    channels: usize,
    px: Vec<f32>,
}

impl Map {
    /// Bilinear sample of channel `c` at the base pixel (x, y) of a `w`×`h`
    /// base.
    fn at(&self, x: usize, y: usize, w: usize, h: usize, c: usize) -> f32 {
        let c = c.min(self.channels - 1);
        let fx = ((x as f32 + 0.5) * self.width as f32 / w as f32 - 0.5).max(0.0);
        let fy = ((y as f32 + 0.5) * self.height as f32 / h as f32 - 0.5).max(0.0);
        let (x0, y0) = (fx.floor() as usize, fy.floor() as usize);
        let (x0, y0) = (x0.min(self.width - 1), y0.min(self.height - 1));
        let (x1, y1) = ((x0 + 1).min(self.width - 1), (y0 + 1).min(self.height - 1));
        let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
        let s = |x: usize, y: usize| self.px[(y * self.width + x) * self.channels + c];
        let top = s(x0, y0) * (1.0 - tx.min(1.0)) + s(x1, y0) * tx.min(1.0);
        let bottom = s(x0, y1) * (1.0 - tx.min(1.0)) + s(x1, y1) * tx.min(1.0);
        top * (1.0 - ty.min(1.0)) + bottom * ty.min(1.0)
    }
}

/// Applies `model`'s map to linear BT.709 `base` (`w`×`h`, oriented) at the
/// headroom the map describes; returns PQ RGBA codes with `alpha`.
fn apply(
    base: &[[f32; 3]],
    alpha: Option<&[f32]>,
    w: usize,
    h: usize,
    map: &Map,
    model: &Model,
) -> Vec<u16> {
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let mut rgb = base[i];
            for (c, v) in rgb.iter_mut().enumerate() {
                let g = map.at(x, y, w, h, c).clamp(0.0, 1.0);
                *v = match model {
                    Model::Iso {
                        min,
                        max,
                        gamma,
                        base_offset,
                        alternate_offset,
                        backward,
                        ..
                    } => {
                        // The HDR rendition is the base when the map leads
                        // to SDR.
                        let weight = if *backward { 0.0 } else { 1.0 };
                        let g = g.powf(1.0 / gamma[c]);
                        let log = min[c] * (1.0 - g) + max[c] * g;
                        (*v + base_offset[c]) * (log * weight).exp2() - alternate_offset[c]
                    }
                    Model::Apple { headroom } => *v * (1.0 + (headroom - 1.0) * srgb_linear(g)),
                };
            }
            for v in rgb {
                out.push((pq(v.max(0.0) * SDR_WHITE) * 65535.0).round() as u16);
            }
            out.push(alpha.map_or(u16::MAX, |a| (a[i] * 65535.0).round() as u16));
        }
    }
    out
}

/// The HDR still: PQ codes in pool memory with ImageIO's description.
fn hdr_still(
    pool: &FramePool,
    format: ImageFormat,
    codes: &[u16],
    w: usize,
    h: usize,
    alpha: bool,
    orientation: u8,
    model: &Model,
) -> Result<StillImage> {
    let frame = pool_rgba(
        pool,
        w,
        h,
        Rgba::U16(codes),
        false,
        16,
        "gain map applied, BT.709 PQ 16-bit".into(),
    )?;
    let mut color = ImageColor::plain(
        Transfer::DisplayE,
        if alpha {
            AlphaMode::Straight
        } else {
            AlphaMode::Opaque
        },
    );
    color.cicp = Some([1, 16, 0, 1]);
    color.mastering_peak = Some(f64::from(model.headroom() * SDR_WHITE)).filter(|p| *p > 203.0);
    color.gain_map = true;
    Ok(StillImage {
        frame,
        format,
        backend: ImageBackend::ImageIo,
        bit_depth: 16,
        float: false,
        color,
        orientation,
        oriented: true,
    })
}

/// A decoded HEIF/AVIF map, oriented as the base.
fn item_map(d: Decoded, orientation: u8) -> Map {
    let gray = d.rgba.chunks_exact(4).all(|p| p[0] == p[1] && p[1] == p[2]);
    let channels = if gray { 1 } else { 3 };
    let px: Vec<f32> = d
        .rgba
        .chunks_exact(4)
        .flat_map(|p| p[..channels].to_vec())
        .collect();
    let (px, width, height) = orient(&px, d.width, d.height, channels, orientation);
    Map {
        width,
        height,
        channels,
        px,
    }
}

/// Applies a HEIF's or AVIF's map; `item` decodes its items.
fn read_items(
    meta: &Meta,
    pool: &FramePool,
    format: ImageFormat,
    item: &dyn Fn(u32) -> Result<crate::dav1d::Av1Image>,
) -> Result<StillImage> {
    let (map_id, model) =
        heif_map(meta).ok_or_else(|| MediaError::invalid("the still has no gain map"))?;
    let base = heif::decode_with(meta, meta.primary, item)?;
    let o = base.facts.orientation;
    let linear = linear_709(&base.rgba, base.facts.icc.as_deref(), heif::signal(&base))?;
    let (linear, w, h) = orient(&linear, base.width, base.height, 1, o);
    let alpha: Option<Vec<f32>> = base.alpha.then(|| {
        let a: Vec<f32> = base.rgba.chunks_exact(4).map(|p| p[3]).collect();
        orient(&a, base.width, base.height, 1, o).0
    });
    let map = item_map(heif::decode_with(meta, map_id, item)?, o);
    let codes = apply(&linear, alpha.as_deref(), w, h, &map, &model);
    hdr_still(pool, format, &codes, w, h, alpha.is_some(), o, &model)
}

/// A HEIC with a gain map, as HDR.
pub(super) fn read_heif(meta: &Meta, pool: &FramePool) -> Result<StillImage> {
    read_items(meta, pool, ImageFormat::Heif, &|id| heif::item(meta, id))
}

/// A JPEG or AVIF with a gain map, as HDR.
pub fn read(path: &Path, pool: &FramePool, format: ImageFormat) -> Result<StillImage> {
    match format {
        ImageFormat::Avif => {
            let file = std::fs::read(path)?;
            let meta = Meta::parse(&file)?;
            read_items(&meta, pool, format, &|id| avif::image(&meta, id))
        }
        ImageFormat::Jpeg => read_jpeg(path, pool),
        ImageFormat::Heif => {
            let file = std::fs::read(path)?;
            read_heif(&Meta::parse(&file)?, pool)
        }
        _ => Err(MediaError::unsupported(format!("gain maps in {format:?}"))),
    }
}

fn read_jpeg(path: &Path, pool: &FramePool) -> Result<StillImage> {
    let bytes = std::fs::read(path)?;
    let (map_bytes, model) =
        jpeg_map(&bytes).ok_or_else(|| MediaError::invalid("the JPEG has no gain map"))?;
    let base = super::jpeg::read(path, pool)?;
    let (w, h) = (base.frame.format.width, base.frame.format.height);
    let rgba = super::unit::rgba_unit(&base.frame)?;
    let linear = linear_709(&rgba, base.color.icc.as_deref(), None)?;
    let img = image::load_from_memory_with_format(map_bytes, image::ImageFormat::Jpeg)
        .map_err(|e| MediaError::Image(format!("gain map JPEG: {e}")))?;
    let channels = if img.color().channel_count() >= 3 { 3 } else { 1 };
    let (mw, mh) = (img.width() as usize, img.height() as usize);
    let px: Vec<f32> = if channels == 3 {
        img.to_rgb8().into_raw().into_iter().map(|v| f32::from(v) / 255.0).collect()
    } else {
        img.to_luma8().into_raw().into_iter().map(|v| f32::from(v) / 255.0).collect()
    };
    // The base is oriented by its EXIF; the map follows it.
    let (px, width, height) = orient(&px, mw, mh, channels, base.orientation);
    let map = Map {
        width,
        height,
        channels,
        px,
    };
    let codes = apply(&linear, None, w, h, &map, &model);
    hdr_still(pool, ImageFormat::Jpeg, &codes, w, h, false, base.orientation, &model)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_metadata_with_and_without_a_common_denominator() {
        // One channel, separate denominators: headrooms 0 and log2(3),
        // min 0, max log2(3.75), gamma 1, offsets 1/64.
        let mut b = vec![0, 0, 0, 0, 0];
        for (n, d) in [(0u32, 1u32), (1585, 1000), (0, 1), (1907, 1000), (1, 1), (1, 64), (1, 64)] {
            b.extend_from_slice(&n.to_be_bytes());
            b.extend_from_slice(&d.to_be_bytes());
        }
        let Some(Model::Iso { max, alternate_headroom, gamma, .. }) = parse_iso(&b) else {
            panic!("not parsed");
        };
        assert!((alternate_headroom - 1.585).abs() < 1e-6 && (max[2] - 1.907).abs() < 1e-6);
        assert_eq!(gamma, [1.0; 3]);
        // A common denominator of 1000.
        let mut b = vec![0, 0, 0, 0, 0x08];
        for n in [1000u32, 0, 1585, 0, 1907, 1000, 16, 16] {
            b.extend_from_slice(&n.to_be_bytes());
        }
        let Some(Model::Iso { base_offset, .. }) = parse_iso(&b) else {
            panic!("not parsed");
        };
        assert!((base_offset[0] - 0.016).abs() < 1e-6);
    }

    #[test]
    fn hdrgm_attributes_and_sequences() {
        let xmp = r#"<rdf:Description hdrgm:Version="1.0" hdrgm:GainMapMax="2.3" hdrgm:HDRCapacityMax="2.3">
            <hdrgm:Gamma><rdf:Seq><rdf:li>1</rdf:li><rdf:li>2</rdf:li><rdf:li>3</rdf:li></rdf:Seq></hdrgm:Gamma>"#;
        let Some(Model::Iso { max, gamma, base_offset, .. }) = parse_hdrgm(xmp) else {
            panic!("not parsed");
        };
        assert_eq!((max, gamma), ([2.3; 3], [1.0, 2.0, 3.0]));
        assert_eq!(base_offset, [1.0 / 64.0; 3]);
    }

    #[test]
    fn pq_of_sdr_white_and_apple_headroom() {
        assert!((pq(203.0) - 0.580_7).abs() < 1e-3);
        assert!((apple_headroom(1.0, 0.0) - 8.0).abs() < 1e-4);
    }
}
