//! HEIF/HEIC stills on Windows: the counterpart of ImageIO's HEIF reading,
//! independent of the Store's HEIF and HEVC extensions (WIC decodes HEIF only
//! with both installed, and then without the file's profile or its PQ/HLG
//! codes). The item structure is parsed as AVIF's is ([`avif::Meta`]); HEVC
//! items, and `grid`s of them, are decoded by the linked FFmpeg's HEVC
//! decoder and converted from Y′CbCr to RGB at the file's depth, as ImageIO
//! gives them: 8-bit RGBA for 8-bit items, 16-bit otherwise.
//!
//! Color: a `colr` ICC profile is kept as the still's profile; an `nclx`
//! (else the bitstream's VUI) gives the matrix and range, and a PQ or HLG
//! transfer keeps its codes with their H.273 description (BT.2100, as
//! ImageIO reads an HDR HEIC). Geometry: `clap` as AVIF's, and `irot`/`imir`
//! applied to the pixels (ImageIO's output is oriented). An auxiliary alpha
//! item is the alpha channel. A gain map (an ISO 21496-1 `tmap` item, or
//! Apple's auxiliary HDR gain map) is applied by [`super::gain_map`] when
//! the HDR rendition is read.
//!
//! Items in other codecs (JPEG or AV1 in a HEIF brand) are left to WIC.

use super::avif::{self, Meta, Property};
use super::{ImageBackend, ImageColor, ImageFormat, Rgba, StillImage, orient, pool_rgba};
use crate::dav1d::Av1Image;
use crate::error::{MediaError, Result};
use crate::pool::FramePool;
use crate::sys::ffmpeg as ff;
use pm_protocol::color::{AlphaMode, Transfer};
use std::path::Path;

fn invalid(what: impl Into<String>) -> MediaError {
    MediaError::invalid(format!("HEIF: {}", what.into()))
}

/// The URN of Apple's auxiliary HDR gain map image.
pub(super) const APPLE_GAIN_MAP: &[u8] = b"urn:com:apple:photo:2020:aux:hdrgainmap";

/// Whether the primary item (or a `grid`'s first tile) is coded as HEVC:
/// the items this reader decodes.
pub(super) fn decodable(meta: &Meta) -> bool {
    let id = meta.primary;
    match meta.types.get(&id) {
        Some(b"hvc1") => true,
        Some(b"grid") => meta
            .referenced(b"dimg", id)
            .first()
            .is_some_and(|t| meta.types.get(t) == Some(b"hvc1")),
        _ => false,
    }
}

/// Decodes one HEVC still: `config` is the item's `hvcC` record, `data` its
/// length-prefixed NAL units. The planes are copied out tightly packed.
pub(super) fn decode_hevc(config: &[u8], data: &[u8]) -> Result<Av1Image> {
    struct Guard {
        ctx: *mut ff::AVCodecContext,
        pkt: *mut ff::AVPacket,
        frame: *mut ff::AVFrame,
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            // SAFETY: each pointer is null or owned by this guard.
            unsafe {
                ff::av_frame_free(&mut self.frame);
                ff::av_packet_free(&mut self.pkt);
                ff::avcodec_free_context(&mut self.ctx);
            }
        }
    }
    let fail = |what: &str, e: i32| MediaError::decode(format!("HEVC {what}: {}", crate::ff::err_str(e)));
    crate::ff::init();
    // SAFETY: plain FFmpeg decoding; buffers are allocated by FFmpeg with
    // its input padding, and every frame plane holds `height` rows of
    // `linesize` bytes.
    unsafe {
        let codec = ff::avcodec_find_decoder(ff::AV_CODEC_ID_HEVC);
        if codec.is_null() {
            return Err(MediaError::unsupported("FFmpeg has no HEVC decoder"));
        }
        let g = Guard {
            ctx: ff::avcodec_alloc_context3(codec),
            pkt: ff::av_packet_alloc(),
            frame: ff::av_frame_alloc(),
        };
        if g.ctx.is_null() || g.pkt.is_null() || g.frame.is_null() {
            return Err(MediaError::OutOfMemory(0));
        }
        let padding = ff::AV_INPUT_BUFFER_PADDING_SIZE as usize;
        let ext = ff::av_mallocz(config.len() + padding) as *mut u8;
        if ext.is_null() {
            return Err(MediaError::OutOfMemory(config.len()));
        }
        std::ptr::copy_nonoverlapping(config.as_ptr(), ext, config.len());
        (*g.ctx).extradata = ext;
        (*g.ctx).extradata_size = config.len() as i32;
        (*g.ctx).thread_count = 1;
        let r = ff::avcodec_open2(g.ctx, codec, std::ptr::null_mut());
        if r < 0 {
            return Err(fail("open", r));
        }
        let size = i32::try_from(data.len()).map_err(|_| invalid("item too large"))?;
        let r = ff::av_new_packet(g.pkt, size);
        if r < 0 {
            return Err(fail("packet", r));
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), (*g.pkt).data, data.len());
        (*g.pkt).flags |= ff::AV_PKT_FLAG_KEY as i32;
        let r = ff::avcodec_send_packet(g.ctx, g.pkt);
        if r < 0 {
            return Err(fail("decode", r));
        }
        ff::avcodec_send_packet(g.ctx, std::ptr::null());
        let r = ff::avcodec_receive_frame(g.ctx, g.frame);
        if r < 0 {
            return Err(fail("decode", r));
        }
        let f = &*g.frame;
        let desc = ff::av_pix_fmt_desc_get(f.format);
        if desc.is_null() {
            return Err(invalid("unknown pixel format"));
        }
        let d = &*desc;
        let planar = d.flags & ff::AV_PIX_FMT_FLAG_PLANAR as u64 != 0;
        let rgb = d.flags & ff::AV_PIX_FMT_FLAG_RGB as u64 != 0;
        let gray = d.nb_components == 1;
        if rgb || (!planar && !gray) || d.nb_components > 3 {
            return Err(MediaError::unsupported("HEVC still in a packed or RGB pixel format"));
        }
        let bits = d.comp[0].depth as u8;
        let bps = if bits > 8 { 2 } else { 1 };
        let (w, h) = (f.width as usize, f.height as usize);
        let log2_chroma = (!gray).then_some((d.log2_chroma_w, d.log2_chroma_h));
        let mut img = Av1Image {
            width: w,
            height: h,
            bits,
            log2_chroma,
            full_range: f.color_range == ff::AVCOL_RANGE_JPEG,
            cicp: Some([
                f.color_primaries as u8,
                f.color_trc as u8,
                f.colorspace as u8,
            ]),
            chroma_location: None,
            planes: Vec::new(),
        };
        for i in 0..if gray { 1 } else { 3 } {
            let (pw, ph) = img.plane_size(i);
            let mut plane = Vec::with_capacity(pw * ph * bps);
            for y in 0..ph {
                let row = f.data[i].offset(y as isize * f.linesize[i] as isize);
                plane.extend_from_slice(std::slice::from_raw_parts(row, pw * bps));
            }
            img.planes.push(plane);
        }
        Ok(img)
    }
}

/// The picture of HEIF item `id`: an HEVC image, or a `grid` of them.
pub(super) fn item(meta: &Meta, id: u32) -> Result<Av1Image> {
    let hevc = |id: u32| -> Result<Av1Image> {
        if meta.types.get(&id) != Some(b"hvc1") {
            return Err(MediaError::unsupported(format!(
                "HEIF item {id} is not HEVC"
            )));
        }
        let config = meta
            .properties_of(id)
            .find_map(|p| match p {
                Property::Hvcc(c) => Some(c.clone()),
                _ => None,
            })
            .ok_or_else(|| invalid(format!("item {id} has no hvcC")))?;
        decode_hevc(&config, &meta.data(id)?)
    };
    match meta.types.get(&id) {
        Some(b"grid") => avif::grid(meta, id, &hevc),
        _ => hevc(id),
    }
}

/// The color and geometry properties of an item (a grid's own, else its
/// first tile's).
#[derive(Default)]
pub(super) struct Facts {
    pub nclx: Option<[u8; 4]>,
    pub icc: Option<Vec<u8>>,
    pub orientation: u8,
    clap: Option<[i64; 8]>,
}

pub(super) fn facts(meta: &Meta, id: u32) -> Facts {
    let mut f = Facts::default();
    let (mut angle, mut axis) = (None, None);
    let tile = meta.referenced(b"dimg", id).first().copied();
    for item in std::iter::once(id).chain(tile.filter(|_| meta.types.get(&id) == Some(b"grid"))) {
        for p in meta.properties_of(item) {
            match p {
                Property::Nclx(v) if f.nclx.is_none() => f.nclx = Some(*v),
                Property::Icc(v) if f.icc.is_none() => f.icc = Some(v.clone()),
                Property::Irot(a) if item == id => angle = Some(*a),
                Property::Imir(a) if item == id => axis = Some(*a),
                Property::Clap(c) if item == id => f.clap = Some(*c),
                _ => {}
            }
        }
    }
    f.orientation = avif::orientation(angle, axis);
    f
}

/// The auxiliary item of `kind` (alpha, or an auxiliary type's URN) that
/// describes `id`.
pub(super) fn auxiliary(meta: &Meta, id: u32, alpha: bool, urn: &[u8]) -> Option<u32> {
    meta.refs
        .iter()
        .filter(|(t, _, to)| t == b"auxl" && to.contains(&id))
        .map(|(_, from, _)| *from)
        .find(|a| {
            meta.properties_of(*a).any(|p| match p {
                Property::AuxAlpha => alpha,
                Property::Aux(u) => !alpha && u == urn,
                _ => false,
            })
        })
}

/// Y′CbCr (or gray) samples to nonlinear RGB 0..1, written per pixel by
/// `put(index, [r, g, b])`. `matrix` and the range are H.273's; chroma is
/// upsampled linearly, co-sited horizontally and centered vertically
/// (`chroma_sample_loc_type` 0, HEVC's and AV1's default).
pub(super) fn to_rgb(img: &Av1Image, matrix: u8, mut put: impl FnMut(usize, [f32; 3])) {
    let (w, h) = (img.width, img.height);
    let bps = img.bytes_per_sample();
    let max = ((1u32 << img.bits) - 1) as f32;
    let sample = |plane: &[u8], i: usize| -> f32 {
        if bps == 1 {
            f32::from(plane[i])
        } else {
            f32::from(u16::from_le_bytes([plane[2 * i], plane[2 * i + 1]]))
        }
    };
    let scale = (1u32 << (img.bits.max(8) - 8)) as f32;
    let y_of = |v: f32| {
        if img.full_range {
            v / max
        } else {
            (v / scale - 16.0) / 219.0
        }
    };
    let c_of = |v: f32| {
        if img.full_range {
            (v - (max + 1.0) / 2.0) / max
        } else {
            (v / scale - 128.0) / 224.0
        }
    };
    let (kr, kb) = match matrix {
        1 => (0.2126, 0.0722),
        9 | 10 => (0.2627, 0.0593),
        4 => (0.30, 0.11),
        7 => (0.212, 0.087),
        _ => (0.299, 0.114),
    };
    let kg = 1.0 - kr - kb;
    let Some((lx, ly)) = img.log2_chroma else {
        for i in 0..w * h {
            let v = y_of(sample(&img.planes[0], i));
            put(i, [v, v, v]);
        }
        return;
    };
    let (cw, ch) = img.plane_size(1);
    // Chroma position of luma column x (co-sited) and row y (centered).
    let at = |x: usize, y: usize, p: &[u8]| -> f32 {
        let fx = x as f32 / (1 << lx) as f32;
        let fy = if ly == 0 {
            y as f32
        } else {
            (y as f32 + 0.5) / (1 << ly) as f32 - 0.5
        };
        let (x0, y0) = (fx.floor().max(0.0), fy.floor().max(0.0));
        let (tx, ty) = ((fx - x0).clamp(0.0, 1.0), (fy - y0).clamp(0.0, 1.0));
        let (x0, y0) = (x0 as usize, y0 as usize);
        let (x1, y1) = ((x0 + 1).min(cw - 1), (y0 + 1).min(ch - 1));
        let (x0, y0) = (x0.min(cw - 1), y0.min(ch - 1));
        let s = |x: usize, y: usize| sample(p, y * cw + x);
        let top = s(x0, y0) * (1.0 - tx) + s(x1, y0) * tx;
        let bottom = s(x0, y1) * (1.0 - tx) + s(x1, y1) * tx;
        top * (1.0 - ty) + bottom * ty
    };
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let yv = sample(&img.planes[0], i);
            let (cb, cr) = (at(x, y, &img.planes[1]), at(x, y, &img.planes[2]));
            let rgb = if matrix == 0 {
                // GBR: Y′ is G, Cb is B, Cr is R.
                let full = |v: f32| if img.full_range { v / max } else { (v / scale - 16.0) / 219.0 };
                [full(cr), full(yv), full(cb)]
            } else {
                let (yy, cb, cr) = (y_of(yv), c_of(cb), c_of(cr));
                let r = yy + 2.0 * (1.0 - kr) * cr;
                let b = yy + 2.0 * (1.0 - kb) * cb;
                let g = (yy - kr * r - kb * b) / kg;
                [r, g, b]
            };
            put(i, rgb);
        }
    }
}

/// An alpha item's samples at full range, 0..1.
pub(super) fn alpha_unit(a: &Av1Image) -> Vec<f32> {
    let max = ((1u32 << a.bits) - 1) as f32;
    let scale = (1u32 << (a.bits.max(8) - 8)) as f32;
    let n = a.width * a.height;
    (0..n)
        .map(|i| {
            let v = if a.bytes_per_sample() == 1 {
                f32::from(a.planes[0][i])
            } else {
                f32::from(u16::from_le_bytes([a.planes[0][2 * i], a.planes[0][2 * i + 1]]))
            };
            let u = if a.full_range { v / max } else { (v / scale - 16.0) / 219.0 };
            u.clamp(0.0, 1.0)
        })
        .collect()
}

/// A decoded HEIF primary image: RGBA 0..1 in its own encoding, unoriented,
/// with its facts.
pub(super) struct Decoded {
    pub width: usize,
    pub height: usize,
    pub bits: u8,
    /// Nonlinear RGB with alpha, 4 per pixel.
    pub rgba: Vec<f32>,
    pub alpha: bool,
    pub premultiplied: bool,
    pub facts: Facts,
    /// The bitstream's VUI primaries, transfer and matrix.
    pub vui: Option<[u8; 3]>,
}

/// Decodes the HEIF image `id` (the primary, or a gain map) with its alpha.
pub(super) fn decode(meta: &Meta, id: u32) -> Result<Decoded> {
    decode_with(meta, id, &|id| item(meta, id))
}

/// [`decode`] with `item` decoding the items (AVIF's AV1 ones too).
pub(super) fn decode_with(
    meta: &Meta,
    id: u32,
    item: &dyn Fn(u32) -> Result<Av1Image>,
) -> Result<Decoded> {
    let mut color = item(id)?;
    let facts = facts(meta, id);
    let alpha_id = auxiliary(meta, id, true, &[]);
    let mut alpha = alpha_id.map(item).transpose()?;
    if let Some(a) = &alpha
        && (a.width, a.height) != (color.width, color.height)
    {
        return Err(invalid("the alpha plane's size differs from the image's"));
    }
    if let Some((w, h)) = facts
        .clap
        .and_then(|c| avif::clean_aperture(&c, color.width, color.height))
    {
        avif::crop(&mut color, w, h);
        if let Some(a) = alpha.as_mut() {
            avif::crop(a, w, h);
        }
    }
    let premultiplied = alpha_id.is_some_and(|a| {
        meta.referenced(b"prem", id).contains(&a) || meta.referenced(b"prem", a).contains(&id)
    });
    let matrix = facts
        .nclx
        .map(|n| n[2])
        .or(color.cicp.map(|c| c[2]))
        .filter(|&m| m != 2)
        .unwrap_or(6);
    if let Some(n) = facts.nclx {
        // `nclx`'s range flag overrides the bitstream's.
        color.full_range = n[3] != 0;
    }
    let (w, h) = (color.width, color.height);
    let mut rgba = vec![1.0f32; w * h * 4];
    to_rgb(&color, matrix, |i, rgb| {
        rgba[i * 4..i * 4 + 3].copy_from_slice(&rgb.map(|v| v.clamp(0.0, 1.0)));
    });
    if let Some(a) = &alpha {
        for (px, v) in rgba.chunks_exact_mut(4).zip(alpha_unit(a)) {
            px[3] = v;
        }
    }
    Ok(Decoded {
        width: w,
        height: h,
        bits: color.bits,
        rgba,
        alpha: alpha.is_some(),
        premultiplied,
        facts,
        vui: color.cicp,
    })
}

/// The H.273 primaries and transfer the still states, for RGB samples:
/// `nclx`, else the bitstream's VUI (none when an ICC profile overrides
/// them).
pub(super) fn signal(d: &Decoded) -> Option<[u8; 4]> {
    if d.facts.icc.is_some() {
        return None;
    }
    let [p, t, ..] = d.facts.nclx.or(d.vui.map(|c| [c[0], c[1], c[2], 1]))?;
    Some([p, t, 0, 1])
}
/// Reads the primary image of a HEIF; with a gain map, as HDR when `hdr`.
pub fn read(path: &Path, pool: &FramePool, hdr: bool) -> Result<StillImage> {
    let file = std::fs::read(path)?;
    let meta = Meta::parse(&file)?;
    if !decodable(&meta) {
        return Err(MediaError::unsupported("a HEIF whose primary item is not HEVC"));
    }
    let mapped = super::gain_map::heif_map(&meta).is_some();
    if mapped && hdr {
        return super::gain_map::read_heif(&meta, pool);
    }
    let d = decode(&meta, meta.primary)?;
    let cicp = signal(&d);
    // PQ and HLG keep their codes, described by H.273 (ImageIO's BT.2100
    // reading); other transfers are SDR, read through the profile (or as
    // the description says, sRGB when it is sRGB's).
    let coded = cicp.filter(|c| matches!(c[1], 16 | 18) && !d.alpha);
    let described = cicp.filter(|c| {
        !matches!((c[0], c[1]), (1 | 2, 13 | 2) | (2, _))
            && crate::interpret::still_cicp(*c).is_some()
    });
    let wide = d.bits > 8 || coded.is_some();
    let label = format!("FFmpeg HEVC {}-bit", d.bits);
    let o = d.facts.orientation;
    let premultiplied = d.premultiplied;
    let frame = if wide {
        let codes: Vec<u16> = d.rgba.iter().map(|&v| (v * 65535.0).round() as u16).collect();
        let (v, ow, oh) = orient(&codes, d.width, d.height, 4, o);
        pool_rgba(pool, ow, oh, Rgba::U16(&v), premultiplied, 16, label)?
    } else {
        let codes: Vec<u8> = d.rgba.iter().map(|&v| (v * 255.0).round() as u8).collect();
        let (v, ow, oh) = orient(&codes, d.width, d.height, 4, o);
        pool_rgba(pool, ow, oh, Rgba::U8(&v), premultiplied, 8, label)?
    };
    let alpha = match (d.alpha, premultiplied) {
        (false, _) => AlphaMode::Opaque,
        (true, true) => AlphaMode::Premultiplied,
        (true, false) => AlphaMode::Straight,
    };
    // ImageIO gives an untagged or sRGB/Display P3 HEIF its named color
    // space, whose ICC data is the still's profile.
    let icc = d.facts.icc.clone().or_else(|| {
        let c = cicp.unwrap_or([2, 2, 0, 1]);
        (coded.is_none() && described.is_none_or(|c| c[0] == 12 && matches!(c[1], 13 | 2)))
            .then(|| named_profile(c[0]))
            .flatten()
    });
    let mut color = ImageColor::plain(Transfer::DisplayE, alpha).with_icc(icc.clone());
    color.cicp = coded.or(described.filter(|_| icc.is_none()));
    color.gain_map = mapped;
    Ok(StillImage {
        frame,
        format: ImageFormat::Heif,
        backend: ImageBackend::ImageIo,
        bit_depth: if wide { 16 } else { 8 },
        float: false,
        color,
        orientation: o,
        oriented: true,
    })
}

/// The ICC profile of the color space ImageIO names for SDR HEIF primaries:
/// Display P3 (H.273 12), else sRGB; both with the sRGB curve. ImageIO's
/// untagged TGA and Photoshop RGB stills get the sRGB one too.
pub(super) fn named_profile(primaries: u8) -> Option<Vec<u8>> {
    let profile = if primaries == 12 {
        let white = lcms2::CIExyY { x: 0.3127, y: 0.3290, Y: 1.0 };
        let p = lcms2::CIExyYTRIPLE {
            Red: lcms2::CIExyY { x: 0.680, y: 0.320, Y: 1.0 },
            Green: lcms2::CIExyY { x: 0.265, y: 0.690, Y: 1.0 },
            Blue: lcms2::CIExyY { x: 0.150, y: 0.060, Y: 1.0 },
        };
        let curve = lcms2::ToneCurve::new_parametric(4, &[2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045]).ok()?;
        lcms2::Profile::new_rgb(&white, &p, &[&curve, &curve, &curve]).ok()?
    } else {
        lcms2::Profile::new_srgb()
    };
    profile.icc().ok()
}

/// The displayed size of a HEIF's primary image from its `ispe` (or grid
/// description) and rotation, without decoding it.
pub fn pixel_size(path: &Path) -> Result<(u32, u32)> {
    let file = std::fs::read(path)?;
    let meta = Meta::parse(&file)?;
    let id = meta.primary;
    let (w, h) = meta
        .properties_of(id)
        .find_map(|p| match p {
            Property::Ispe(w, h) => Some((*w, *h)),
            _ => None,
        })
        .ok_or_else(|| invalid("the primary item has no size"))?;
    Ok(match facts(&meta, id).orientation {
        5..=8 => (h, w),
        _ => (w, h),
    })
}
