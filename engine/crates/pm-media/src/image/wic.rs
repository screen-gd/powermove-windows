//! WIC (Windows Imaging Component): the Windows counterpart of `imageio.rs`,
//! with the same functions. WIC reads palette, YCbCr and CMYK TIFFs,
//! previews, and any other format Windows reads; animation frames (GIF,
//! APNG, animated WebP) come composited from the `image` crate. HEIF
//! (`heif.rs`, FFmpeg's HEVC decoder; WIC for other HEIF codecs), TGA
//! (`tga.rs`), Photoshop documents (`psd.rs`) and gain-map stills
//! (`gain_map.rs`) have their own readers behind these functions.
//!
//! As on macOS, RGB and gray images keep their stored samples (no color
//! matching) at 8, 16, or 32-bit, and images in other color models are
//! converted through their profile, relative colorimetric, into extended
//! linear sRGB in half float (`IccClass::ConvertedToSrgb`) by Little CMS
//! (ColorSync's role); CMYK without a profile is device CMYK.
use super::{
    Animation, ImageBackend, ImageColor, ImageFormat, Rgba, StillImage, icc, orient, pool_rgba,
};
use crate::error::{MediaError, Result};
use crate::pool::FramePool;
use pm_protocol::color::{AlphaMode, Transfer, may_unpremultiply};
use std::path::Path;
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{GUID, HSTRING, Interface, w};

pub use super::unit::rgba_unit;

fn wic_error(what: &str, e: windows::core::Error) -> MediaError {
    MediaError::Image(format!("WIC {what}: {e}"))
}

/// The imaging factory, on a thread that has joined the multithreaded
/// apartment (once per thread; a thread already in an apartment keeps it).
fn factory() -> Result<IWICImagingFactory> {
    thread_local! {
        static COM: () = {
            // SAFETY: initializes COM for this thread; never uninitialized
            // while the thread lives.
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        };
    }
    COM.with(|_| ());
    // SAFETY: plain COM activation of an in-process class.
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
        .map_err(|e| wic_error("factory", e))
}

fn decoder(factory: &IWICImagingFactory, path: &Path) -> Result<IWICBitmapDecoder> {
    let name = HSTRING::from(path.as_os_str());
    // SAFETY: a valid wide path and an owned decoder.
    unsafe {
        factory.CreateDecoderFromFilename(
            &name,
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )
    }
    .map_err(|e| MediaError::Image(format!("WIC cannot open {}: {e}", path.display())))
}

/// What WIC says about a pixel format.
struct FormatInfo {
    bits_per_pixel: u32,
    channels: u32,
    float: bool,
    alpha: bool,
}

fn format_info(factory: &IWICImagingFactory, format: &GUID) -> Result<FormatInfo> {
    // SAFETY: COM calls on owned interfaces with valid out pointers.
    unsafe {
        let info: IWICPixelFormatInfo2 = factory
            .CreateComponentInfo(format)
            .and_then(|c| c.cast())
            .map_err(|e| wic_error("pixel format", e))?;
        Ok(FormatInfo {
            bits_per_pixel: info.GetBitsPerPixel().unwrap_or(32),
            channels: info.GetChannelCount().unwrap_or(4),
            float: info.GetNumericRepresentation().ok()
                == Some(WICPixelFormatNumericRepresentationFloat),
            alpha: info.SupportsTransparency().is_ok_and(|b| b.as_bool()),
        })
    }
}

const CMYK: [GUID; 4] = [
    GUID_WICPixelFormat32bppCMYK,
    GUID_WICPixelFormat64bppCMYK,
    GUID_WICPixelFormat40bppCMYKAlpha,
    GUID_WICPixelFormat80bppCMYKAlpha,
];
const INDEXED: [GUID; 4] = [
    GUID_WICPixelFormat1bppIndexed,
    GUID_WICPixelFormat2bppIndexed,
    GUID_WICPixelFormat4bppIndexed,
    GUID_WICPixelFormat8bppIndexed,
];
const PREMULTIPLIED: [GUID; 6] = [
    GUID_WICPixelFormat32bppPBGRA,
    GUID_WICPixelFormat32bppPRGBA,
    GUID_WICPixelFormat64bppPRGBA,
    GUID_WICPixelFormat64bppPBGRA,
    GUID_WICPixelFormat64bppPRGBAHalf,
    GUID_WICPixelFormat128bppPRGBAFloat,
];

/// The EXIF orientation (1-8) the frame's metadata states, else 1.
fn orientation(frame: &IWICBitmapFrameDecode) -> u8 {
    // SAFETY: COM calls on owned interfaces with a valid out variant.
    unsafe {
        let Ok(reader) = frame.GetMetadataQueryReader() else {
            return 1;
        };
        let mut value = PROPVARIANT::default();
        if reader
            .GetMetadataByName(w!("System.Photo.Orientation"), &mut value)
            .is_err()
        {
            return 1;
        }
        // VT_UI2 (18): EXIF orientation is a SHORT.
        let raw = &value.Anonymous.Anonymous;
        if raw.vt.0 != 18 {
            return 1;
        }
        let o = raw.Anonymous.uiVal;
        if (1..=8).contains(&o) { o as u8 } else { 1 }
    }
}

/// The frame's embedded ICC profile.
fn icc_profile(factory: &IWICImagingFactory, frame: &IWICBitmapFrameDecode) -> Option<Vec<u8>> {
    // SAFETY: COM calls on owned interfaces; buffers are sized as WIC asks.
    unsafe {
        let mut count = 0;
        frame.GetColorContexts(&mut [], &mut count).ok()?;
        let mut contexts: Vec<Option<IWICColorContext>> = (0..count)
            .map(|_| factory.CreateColorContext().ok())
            .collect();
        frame.GetColorContexts(&mut contexts, &mut count).ok()?;
        contexts.into_iter().flatten().find_map(|c| {
            if c.GetType().ok()? != WICColorContextProfile {
                return None;
            }
            let mut size = 0;
            c.GetProfileBytes(&mut [], &mut size).ok()?;
            let mut bytes = vec![0u8; size as usize];
            c.GetProfileBytes(&mut bytes, &mut size).ok()?;
            (!bytes.is_empty()).then_some(bytes)
        })
    }
}

/// `source`'s pixels converted to `format`, tightly packed.
fn copy_pixels(
    factory: &IWICImagingFactory,
    source: &IWICBitmapSource,
    format: &GUID,
    bytes_per_pixel: usize,
) -> Result<(Vec<u8>, usize, usize)> {
    // SAFETY: COM calls on owned interfaces; the buffer holds `h` rows.
    unsafe {
        let (mut w, mut h) = (0, 0);
        source.GetSize(&mut w, &mut h).map_err(|e| wic_error("size", e))?;
        let converted: IWICBitmapSource = if source.GetPixelFormat().ok().as_ref() == Some(format) {
            source.clone()
        } else {
            let c = factory
                .CreateFormatConverter()
                .map_err(|e| wic_error("converter", e))?;
            c.Initialize(source, format, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)
                .map_err(|e| wic_error("conversion", e))?;
            c.cast().map_err(|e| wic_error("conversion", e))?
        };
        let stride = w as usize * bytes_per_pixel;
        let mut buf = vec![0u8; stride * h as usize];
        converted
            .CopyPixels(std::ptr::null(), stride as u32, &mut buf)
            .map_err(|e| wic_error("decode", e))?;
        Ok((buf, w as usize, h as usize))
    }
}

/// The pixel size an image is drawn at (after its orientation), read from
/// its header without decoding it.
pub fn pixel_size(path: &Path) -> Result<(u32, u32)> {
    match not_wic(path)? {
        Some(ImageFormat::Heif) => {
            if let Ok(size) = super::heif::pixel_size(path) {
                return Ok(size);
            }
        }
        Some(format) => {
            let s = read_still(path, &FramePool::new(0), format, false)?;
            return Ok((s.frame.format.width as u32, s.frame.format.height as u32));
        }
        None => {}
    }
    let factory = factory()?;
    let frame = first_frame(&factory, path)?;
    let (mut w, mut h) = (0, 0);
    // SAFETY: valid out pointers.
    unsafe { frame.GetSize(&mut w, &mut h) }.map_err(|e| wic_error("size", e))?;
    Ok(match orientation(&frame) {
        5..=8 => (h, w),
        _ => (w, h),
    })
}

fn first_frame(factory: &IWICImagingFactory, path: &Path) -> Result<IWICBitmapFrameDecode> {
    // SAFETY: COM call on an owned decoder.
    unsafe { decoder(factory, path)?.GetFrame(0) }.map_err(|e| wic_error("frame", e))
}

/// The bytes a whole decode of the image at `path` holds at most, from its
/// header (pixel size and bits per sample), without decoding it.
pub fn decoded_bytes_estimate(path: &Path) -> Result<usize> {
    if not_wic(path)?.is_some() {
        // At most 16 bits per sample (32 for a float PSD, a rare case).
        let (w, h) = pixel_size(path)?;
        return Ok(w as usize * h as usize * 4 * 2);
    }
    let factory = factory()?;
    let frame = first_frame(&factory, path)?;
    let (mut w, mut h) = (0, 0);
    // SAFETY: valid out pointers.
    let format = unsafe {
        frame.GetSize(&mut w, &mut h).map_err(|e| wic_error("size", e))?;
        frame.GetPixelFormat().map_err(|e| wic_error("pixel format", e))?
    };
    let info = format_info(&factory, &format)?;
    let depth = info.bits_per_pixel / info.channels.max(1);
    let sample = match depth {
        ..=8 => 1,
        9..=16 => 2,
        _ => 4,
    };
    Ok(w as usize * h as usize * 4 * sample)
}

/// [`decoded_bytes_estimate`] of the preview [`read_preview`] makes at
/// `edge` (its longest side), never more than the whole image's.
pub fn preview_bytes_estimate(path: &Path, edge: u32) -> Result<usize> {
    let whole = decoded_bytes_estimate(path)?;
    let (w, h) = pixel_size(path)?;
    let ratio = (f64::from(edge) / f64::from(w.max(h).max(1))).min(1.0);
    Ok((whole as f64 * ratio * ratio).ceil() as usize)
}

/// The composited frames and their delays of a GIF, APNG or animated WebP;
/// None for other formats and single images.
fn decoded_animation(path: &Path) -> Result<Option<Vec<image::Frame>>> {
    use image::AnimationDecoder;
    let open = || std::io::BufReader::new(std::fs::File::open(path).ok()?).into();
    let reader: Option<std::io::BufReader<std::fs::File>> = open();
    let Some(reader) = reader else {
        return Err(MediaError::invalid(format!("cannot open {}", path.display())));
    };
    let mut head = [0u8; 16];
    {
        use std::io::Read;
        std::fs::File::open(path)?.read(&mut head)?;
    }
    let frames = if head.starts_with(b"GIF8") {
        image::codecs::gif::GifDecoder::new(reader).map(|d| d.into_frames().collect_frames())
    } else if head.starts_with(b"\x89PNG") {
        match image::codecs::png::PngDecoder::new(reader) {
            Ok(d) if d.is_apng().unwrap_or(false) => d.apng().map(|d| d.into_frames().collect_frames()),
            _ => return Ok(None),
        }
    } else if head.starts_with(b"RIFF") && &head[8..12] == b"WEBP" {
        match image::codecs::webp::WebPDecoder::new(reader) {
            Ok(d) if d.has_animation() => Ok(d.into_frames().collect_frames()),
            _ => return Ok(None),
        }
    } else {
        return Ok(None);
    };
    let frames = frames
        .and_then(|f| f)
        .map_err(|e| MediaError::Image(format!("animation: {e}")))?;
    Ok((frames.len() > 1).then_some(frames))
}

/// The loop count the file states (GIF's NETSCAPE2.0 block, APNG's `acTL`,
/// WebP's `ANIM`), as ImageIO reports it.
fn loop_count(bytes: &[u8]) -> Option<u32> {
    let find = |tag: &[u8]| bytes.windows(tag.len()).position(|w| w == tag);
    if bytes.starts_with(b"GIF8") {
        let at = find(b"NETSCAPE2.0")? + 11;
        let block = bytes.get(at..at + 4)?;
        return (block[0] == 3 && block[1] == 1).then(|| u32::from(u16::from_le_bytes([block[2], block[3]])));
    }
    if bytes.starts_with(b"\x89PNG") {
        let at = find(b"acTL")? + 8;
        return Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    }
    let at = find(b"ANIM")? + 8 + 4;
    Some(u32::from(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?)))
}

/// Frame count and delays; None for a single image.
pub fn animation(path: &Path) -> Result<Option<Animation>> {
    let Some(frames) = decoded_animation(path)? else {
        return Ok(None);
    };
    let delays = frames
        .iter()
        .map(|f| {
            let (n, d) = f.delay().numer_denom_ms();
            let s = f64::from(n) / f64::from(d.max(1)) / 1000.0;
            // ImageIO's clamped delay for frames that state none.
            if s > 0.0 { s } else { 0.1 }
        })
        .collect();
    Ok(Some(Animation {
        frames: frames.len(),
        delays,
        loop_count: loop_count(&std::fs::read(path)?),
    }))
}

pub fn read_frame(
    path: &Path,
    index: usize,
    pool: &FramePool,
    format: ImageFormat,
) -> Result<StillImage> {
    if let Some(frames) = decoded_animation(path)? {
        let frame = frames
            .get(index)
            .ok_or_else(|| MediaError::invalid(format!("frame {index} of {}", frames.len())))?;
        let buffer = frame.buffer();
        let (w, h) = buffer.dimensions();
        let frame = pool_rgba(
            pool,
            w as usize,
            h as usize,
            Rgba::U8(buffer.as_raw()),
            false,
            8,
            format!("WIC animation frame {index}"),
        )?;
        return Ok(StillImage {
            frame,
            format,
            backend: ImageBackend::ImageIo,
            bit_depth: 8,
            float: false,
            color: ImageColor::plain(Transfer::DisplayE, AlphaMode::Straight),
            orientation: 1,
            oriented: true,
        });
    }
    if index == 0 && matches!(format, ImageFormat::Heif | ImageFormat::Tga | ImageFormat::Psd) {
        return read_still(path, pool, format, false);
    }
    read_frame_inner(path, index, pool, format, None)
}

/// [`read_frame`] of a still's first frame, reading a gain-map still as
/// HDR (`hdr`) or as its SDR base. HEIF, TGA and PSD have their own readers
/// (WIC has no TGA or Photoshop codec, and reads HEIF only with the Store's
/// extensions and without its profile or PQ/HLG codes); a JPEG or AVIF with
/// a gain map is read as HDR by [`super::gain_map`].
pub fn read_still(
    path: &Path,
    pool: &FramePool,
    format: ImageFormat,
    hdr: bool,
) -> Result<StillImage> {
    match format {
        ImageFormat::Tga => super::tga::read(path, pool),
        ImageFormat::Psd => super::psd::read(path, pool),
        // HEIF items in codecs other than HEVC are left to WIC, when its
        // extensions are installed.
        ImageFormat::Heif => super::heif::read(path, pool, hdr).or_else(|e| {
            read_frame_inner(path, 0, pool, format, None).map_err(|_| e)
        }),
        ImageFormat::Jpeg | ImageFormat::Avif if hdr && super::gain_map::has(path, format)? => {
            super::gain_map::read(path, pool, format)
        }
        _ => read_frame_inner(path, 0, pool, format, None),
    }
}

/// Whether the still carries a gain map (ISO 21496-1, Adobe's or Apple's)
/// that [`read_still`] applies.
pub fn has_gain_map(path: &Path) -> Result<bool> {
    super::gain_map::has(path, own_format(path)?.unwrap_or(ImageFormat::Other))
}

/// The format of a still with its own reader here (HEIF, TGA, PSD), from
/// its first bytes.
fn own_format(path: &Path) -> Result<Option<ImageFormat>> {
    let mut head = [0u8; 512];
    let n = {
        use std::io::Read;
        std::fs::File::open(path)?.read(&mut head)?
    };
    let format = super::sniff(&head[..n]);
    Ok(matches!(
        format,
        ImageFormat::Heif | ImageFormat::Tga | ImageFormat::Psd | ImageFormat::Jpeg | ImageFormat::Avif
    )
    .then_some(format))
}

/// Whether WIC is not this file's reader: HEIF, TGA and PSD.
fn not_wic(path: &Path) -> Result<Option<ImageFormat>> {
    Ok(own_format(path)?.filter(|f| matches!(f, ImageFormat::Heif | ImageFormat::Tga | ImageFormat::Psd)))
}

/// Decode a viewer-sized image without allocating the native-resolution
/// bitmap. Exact frames continue to use the original native-depth reader.
/// Stills with their own reader (HEIF, TGA, PSD) are decoded whole and
/// reduced.
pub fn read_preview(path: &Path, pool: &FramePool, max_edge: u32) -> Result<StillImage> {
    if let Some(format) = not_wic(path)? {
        let still = read_still(path, pool, format, false)?;
        return reduce(still, pool, max_edge.max(1));
    }
    read_frame_inner(path, 0, pool, ImageFormat::Other, Some(max_edge.max(1)))
}

/// A packed still reduced so its longest side is at most `edge`, by
/// averaging the source pixels each output pixel covers.
fn reduce(still: StillImage, pool: &FramePool, edge: u32) -> Result<StillImage> {
    let f = &still.frame;
    let (w, h) = (f.format.width, f.format.height);
    let scale = (f64::from(edge) / w.max(h).max(1) as f64).min(1.0);
    if scale >= 1.0 || f.format.layout != crate::frame::Layout::Rgba {
        return Ok(still);
    }
    let (ow, oh) = (
        ((w as f64 * scale).round() as usize).max(1),
        ((h as f64 * scale).round() as usize).max(1),
    );
    let src = rgba_unit(f)?;
    let mut out = vec![0f32; ow * oh * 4];
    for oy in 0..oh {
        let (y0, y1) = (oy * h / oh, ((oy + 1) * h / oh).max(oy * h / oh + 1));
        for ox in 0..ow {
            let (x0, x1) = (ox * w / ow, ((ox + 1) * w / ow).max(ox * w / ow + 1));
            let mut sum = [0f32; 4];
            for y in y0..y1 {
                for x in x0..x1 {
                    for c in 0..4 {
                        sum[c] += src[(y * w + x) * 4 + c];
                    }
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as f32;
            for c in 0..4 {
                out[(oy * ow + ox) * 4 + c] = sum[c] / n;
            }
        }
    }
    let premultiplied = f.format.rgba_premultiplied;
    let label = format!("{} preview", f.format.label);
    let frame = if still.float {
        pool_rgba(pool, ow, oh, Rgba::F32(&out), premultiplied, 32, label)?
    } else if still.bit_depth > 8 {
        let v: Vec<u16> = out.iter().map(|&v| (v.clamp(0.0, 1.0) * 65535.0).round() as u16).collect();
        pool_rgba(pool, ow, oh, Rgba::U16(&v), premultiplied, 16, label)?
    } else {
        let v: Vec<u8> = out.iter().map(|&v| (v.clamp(0.0, 1.0) * 255.0).round() as u8).collect();
        pool_rgba(pool, ow, oh, Rgba::U8(&v), premultiplied, 8, label)?
    };
    Ok(StillImage {
        frame,
        bit_depth: if still.float { 32 } else { still.bit_depth.min(16) },
        ..still
    })
}

fn read_frame_inner(
    path: &Path,
    index: usize,
    pool: &FramePool,
    format: ImageFormat,
    max_edge: Option<u32>,
) -> Result<StillImage> {
    let factory = factory()?;
    let decoder = decoder(&factory, path)?;
    // SAFETY: COM calls on owned interfaces with valid out pointers.
    let (frame, pixel_format, container) = unsafe {
        let count = decoder.GetFrameCount().map_err(|e| wic_error("frames", e))? as usize;
        if index >= count {
            return Err(MediaError::invalid(format!("frame {index} of {count}")));
        }
        let frame = decoder.GetFrame(index as u32).map_err(|e| wic_error("frame", e))?;
        let pixel_format = frame.GetPixelFormat().map_err(|e| wic_error("pixel format", e))?;
        let container = decoder.GetContainerFormat().unwrap_or_default();
        (frame, pixel_format, container)
    };
    let orientation = orientation(&frame);
    let info = format_info(&factory, &pixel_format)?;
    let icc_bytes = icc_profile(&factory, &frame);
    let mut source: IWICBitmapSource = frame.cast().map_err(|e| wic_error("frame", e))?;
    if let Some(edge) = max_edge {
        let (mut w, mut h) = (0u32, 0u32);
        // SAFETY: COM calls on owned interfaces with valid out pointers.
        unsafe {
            source.GetSize(&mut w, &mut h).map_err(|e| wic_error("size", e))?;
            let scale = (f64::from(edge) / f64::from(w.max(h).max(1))).min(1.0);
            if scale < 1.0 {
                let scaler = factory.CreateBitmapScaler().map_err(|e| wic_error("scaler", e))?;
                let (sw, sh) = (
                    ((f64::from(w) * scale).round() as u32).max(1),
                    ((f64::from(h) * scale).round() as u32).max(1),
                );
                scaler
                    .Initialize(&source, sw, sh, WICBitmapInterpolationModeFant)
                    .map_err(|e| wic_error("scaler", e))?;
                source = scaler.cast().map_err(|e| wic_error("scaler", e))?;
            }
        }
    }
    let bpc = (info.bits_per_pixel / info.channels.max(1)) as usize;
    let tiff = container == GUID_ContainerFormatTiff;
    let embedded = icc_bytes.is_some();
    let label = format!("WIC {}-bit", bpc.max(1));
    let premultiplied_source = PREMULTIPLIED.contains(&pixel_format);
    let (rgba, bits, float, premultiplied, icc_class, icc) = if CMYK.contains(&pixel_format) {
        let wide = bpc > 8;
        let cmyk_format = if wide { GUID_WICPixelFormat64bppCMYK } else { GUID_WICPixelFormat32bppCMYK };
        let (bytes, w, h) = copy_pixels(&factory, &source, &cmyk_format, if wide { 8 } else { 4 })?;
        let alpha = if info.alpha { Some(alpha_codes(&factory, &source)?) } else { None };
        match icc_bytes {
            // CMYK with a profile: through the profile into linear sRGB.
            Some(profile) => {
                let mut linear = cmyk_to_linear_srgb(&profile, &bytes, wide)?;
                if let Some(alpha) = &alpha {
                    for (px, a) in linear.chunks_exact_mut(4).zip(alpha) {
                        px[3] = f32::from(*a) / 65535.0;
                    }
                }
                let _ = (w, h);
                (
                    Unpacked::F16(linear.iter().map(|&v| half::f16::from_f32(v).to_bits()).collect()),
                    16,
                    true,
                    false,
                    Some(icc::IccClass::ConvertedToSrgb),
                    Some(profile),
                )
            }
            // CMYK without a profile: device CMYK, (1 − C)(1 − K) per channel.
            None => {
                let mut rgba = device_cmyk(&bytes, wide);
                if let Some(alpha) = &alpha {
                    for (px, a) in rgba.chunks_exact_mut(4).zip(alpha) {
                        px[3] = *a;
                    }
                }
                (Unpacked::U16(rgba), 16, false, false, None, None)
            }
        }
    } else if INDEXED.contains(&pixel_format) && !embedded {
        // Untagged palette entries are sRGB samples. TIFF's 16-bit map is
        // read from the file, as on macOS; other formats' 8-bit entries
        // widen to 16 bits.
        let table = if tiff && max_edge.is_none() {
            super::raster::tiff_palette(path)?
        } else {
            None
        };
        let rgba = match table {
            Some(table) => {
                let (indices, w, h) = copy_pixels(&factory, &source, &GUID_WICPixelFormat8bppIndexed, 1)?;
                let _ = (w, h);
                let mut out = Vec::with_capacity(indices.len() * 4);
                for i in indices {
                    let rgb = table
                        .get(usize::from(i))
                        .ok_or_else(|| MediaError::Image("palette index outside its table".into()))?;
                    out.extend_from_slice(rgb);
                    out.push(u16::MAX);
                }
                out
            }
            None => u16_samples(&copy_pixels(&factory, &source, &GUID_WICPixelFormat64bppRGBA, 8)?.0),
        };
        (Unpacked::U16(rgba), 16, false, false, None, None)
    } else if info.float {
        let format = if premultiplied_source { GUID_WICPixelFormat128bppPRGBAFloat } else { GUID_WICPixelFormat128bppRGBAFloat };
        let (bytes, _, _) = copy_pixels(&factory, &source, &format, 16)?;
        let class = icc_bytes.as_deref().map(icc::classify);
        (Unpacked::F32(f32_samples(&bytes)), 32, true, premultiplied_source, class, icc_bytes)
    } else if bpc > 8 {
        let format = if premultiplied_source { GUID_WICPixelFormat64bppPRGBA } else { GUID_WICPixelFormat64bppRGBA };
        let (bytes, _, _) = copy_pixels(&factory, &source, &format, 8)?;
        let class = icc_bytes.as_deref().map(icc::classify);
        (Unpacked::U16(u16_samples(&bytes)), 16, false, premultiplied_source, class, icc_bytes)
    } else {
        let format = if premultiplied_source { GUID_WICPixelFormat32bppPRGBA } else { GUID_WICPixelFormat32bppRGBA };
        let (bytes, _, _) = copy_pixels(&factory, &source, &format, 4)?;
        let class = icc_bytes.as_deref().map(icc::classify);
        (Unpacked::U8(bytes), 8, false, premultiplied_source, class, icc_bytes)
    };
    let (mut w, mut h) = (0u32, 0u32);
    // SAFETY: valid out pointers.
    unsafe { source.GetSize(&mut w, &mut h) }.map_err(|e| wic_error("size", e))?;
    let (w, h) = (w as usize, h as usize);
    let frame = match rgba {
        Unpacked::U8(v) => {
            let (v, ow, oh) = orient(&v, w, h, 4, orientation);
            pool_rgba(pool, ow, oh, Rgba::U8(&v), premultiplied, 8, label)?
        }
        Unpacked::U16(v) => {
            let (v, ow, oh) = orient(&v, w, h, 4, orientation);
            pool_rgba(pool, ow, oh, Rgba::U16(&v), premultiplied, 16, label)?
        }
        Unpacked::F16(v) => {
            let (v, ow, oh) = orient(&v, w, h, 4, orientation);
            pool_rgba(pool, ow, oh, Rgba::F16(&v), premultiplied, 16, label)?
        }
        Unpacked::F32(v) => {
            let (v, ow, oh) = orient(&v, w, h, 4, orientation);
            pool_rgba(pool, ow, oh, Rgba::F32(&v), premultiplied, 32, label)?
        }
    };
    Ok(StillImage {
        frame,
        format,
        backend: ImageBackend::ImageIo,
        bit_depth: bits,
        float,
        color: ImageColor {
            icc_bytes: icc.as_ref().map(|d| d.len()),
            icc,
            icc_class,
            ..ImageColor::plain(
                if float { Transfer::Linear } else { Transfer::DisplayE },
                match (info.alpha, premultiplied) {
                    (false, _) => AlphaMode::Opaque,
                    (true, true) => AlphaMode::Premultiplied,
                    (true, false) => AlphaMode::Straight,
                },
            )
        },
        orientation,
        oriented: true,
    })
}

enum Unpacked {
    U8(Vec<u8>),
    U16(Vec<u16>),
    F16(Vec<u16>),
    F32(Vec<f32>),
}

pub(super) fn u16_samples(bytes: &[u8]) -> Vec<u16> {
    bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
}

fn f32_samples(bytes: &[u8]) -> Vec<f32> {
    bytes.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

/// The alpha of `source` as 16-bit codes (straight, as stored).
fn alpha_codes(factory: &IWICImagingFactory, source: &IWICBitmapSource) -> Result<Vec<u16>> {
    let (bytes, _, _) = copy_pixels(factory, source, &GUID_WICPixelFormat64bppRGBA, 8)?;
    Ok(u16_samples(&bytes).chunks_exact(4).map(|px| px[3]).collect())
}

/// Device CMYK ink amounts (8 or 16-bit, little-endian) to 16-bit RGBA:
/// (1 − C)(1 − K) per channel, as macOS's device CMYK reading.
pub(super) fn device_cmyk(bytes: &[u8], wide: bool) -> Vec<u16> {
    let samples: Vec<f64> = if wide {
        u16_samples(bytes).into_iter().map(|v| f64::from(v) / 65535.0).collect()
    } else {
        bytes.iter().map(|&v| f64::from(v) / 255.0).collect()
    };
    samples
        .chunks_exact(4)
        .flat_map(|p| {
            let k = 1.0 - p[3];
            let v = |c: f64| ((1.0 - c) * k * 65535.0).round() as u16;
            [v(p[0]), v(p[1]), v(p[2]), u16::MAX]
        })
        .collect()
}

/// Extended linear sRGB (Rec.709 primaries, D65, linear), unclipped.
pub(super) fn linear_srgb() -> Result<lcms2::Profile> {
    let white = lcms2::CIExyY { x: 0.3127, y: 0.3290, Y: 1.0 };
    let primaries = lcms2::CIExyYTRIPLE {
        Red: lcms2::CIExyY { x: 0.64, y: 0.33, Y: 1.0 },
        Green: lcms2::CIExyY { x: 0.30, y: 0.60, Y: 1.0 },
        Blue: lcms2::CIExyY { x: 0.15, y: 0.06, Y: 1.0 },
    };
    let linear = lcms2::ToneCurve::new(1.0);
    lcms2::Profile::new_rgb(&white, &primaries, &[&linear, &linear, &linear])
        .map_err(|e| MediaError::Image(format!("linear sRGB profile: {e}")))
}

pub(super) fn icc(profile: &[u8]) -> Result<lcms2::Profile> {
    lcms2::Profile::new_icc(profile)
        .map_err(|e| MediaError::Image(format!("Little CMS cannot use this ICC profile: {e}")))
}

/// CMYK samples through their profile, relative colorimetric, into opaque
/// linear sRGB float RGBA.
pub(super) fn cmyk_to_linear_srgb(profile: &[u8], bytes: &[u8], wide: bool) -> Result<Vec<f32>> {
    let src = icc(profile)?;
    let dst = linear_srgb()?;
    let cmyk: Vec<[f64; 4]> = if wide {
        u16_samples(bytes)
            .chunks_exact(4)
            .map(|p| [p[0], p[1], p[2], p[3]].map(|v| f64::from(v) / 655.35))
            .collect()
    } else {
        bytes
            .chunks_exact(4)
            .map(|p| [p[0], p[1], p[2], p[3]].map(|v| f64::from(v) / 2.55))
            .collect()
    };
    let t = lcms2::Transform::<[f64; 4], [f32; 3]>::new(
        &src,
        lcms2::PixelFormat::CMYK_DBL,
        &dst,
        lcms2::PixelFormat::RGB_FLT,
        lcms2::Intent::RelativeColorimetric,
    )
    .map_err(|e| MediaError::Image(format!("Little CMS: {e}")))?;
    let mut rgb = vec![[0f32; 3]; cmyk.len()];
    t.transform_pixels(&cmyk, &mut rgb);
    Ok(rgb.into_iter().flat_map(|p| [p[0], p[1], p[2], 1.0]).collect())
}

/// Converts a still tagged with an ICC profile that is neither equivalent to
/// sRGB nor Display P3 through Little CMS, relative colorimetric, into
/// extended linear sRGB in float: the Windows counterpart of the macOS
/// ColorSync conversion, with the same alpha handling (see `imageio.rs`).
pub fn convert_to_linear_srgb(
    still: &StillImage,
    pool: &FramePool,
    alpha: AlphaMode,
) -> Result<StillImage> {
    let Some(profile) = still.color.icc.as_ref() else {
        return Err(MediaError::invalid("the still has no ICC profile"));
    };
    let f = &still.frame;
    if f.format.layout != crate::frame::Layout::Rgba {
        return Err(MediaError::unsupported(
            "ICC conversion of planar stills",
        ));
    }
    let (w, h) = (f.format.width, f.format.height);
    let stored = rgba_unit(f)?;
    let mut color = Vec::with_capacity(w * h);
    let mut alphas = Vec::with_capacity(w * h);
    let mut kept = Vec::with_capacity(w * h);
    for px in stored.chunks_exact(4) {
        let a = px[3];
        let (rgb, a, premultiply) = match alpha {
            AlphaMode::Opaque => ([px[0], px[1], px[2]], 1.0, false),
            AlphaMode::Straight => ([px[0], px[1], px[2]], a, true),
            AlphaMode::Premultiplied | AlphaMode::PremultipliedWithColor { .. } => {
                let matte = match alpha {
                    AlphaMode::PremultipliedWithColor { matte } => matte.map(|m| m as f32),
                    _ => [0.0; 3],
                };
                let removed = [0, 1, 2].map(|c| px[c] - (1.0 - a) * matte[c]);
                if may_unpremultiply(f64::from(a)) {
                    (removed.map(|v| v / a), a, true)
                } else {
                    (removed, a, false)
                }
            }
        };
        color.push(rgb);
        alphas.push(a);
        kept.push(!premultiply);
    }
    let src = icc(profile)?;
    let dst = linear_srgb()?;
    let mut out = vec![[0f32; 3]; color.len()];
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
            .map_err(|e| MediaError::Image(format!("Little CMS: {e}")))?
            .transform_pixels(&gray, &mut out);
        }
        lcms2::ColorSpaceSignature::RgbData => {
            lcms2::Transform::<[f32; 3], [f32; 3]>::new(
                &src,
                lcms2::PixelFormat::RGB_FLT,
                &dst,
                lcms2::PixelFormat::RGB_FLT,
                lcms2::Intent::RelativeColorimetric,
            )
            .map_err(|e| MediaError::Image(format!("Little CMS: {e}")))?
            .transform_pixels(&color, &mut out);
        }
        other => {
            return Err(MediaError::unsupported(format!(
                "an ICC profile in {other:?} on an RGB still"
            )));
        }
    }
    let mut rgba = Vec::with_capacity(w * h * 4);
    for (i, px) in out.iter().enumerate() {
        let a = alphas[i];
        let scale = if kept[i] { 1.0 } else { a };
        rgba.extend_from_slice(&[px[0] * scale, px[1] * scale, px[2] * scale, a]);
    }
    let opaque = matches!(alpha, AlphaMode::Opaque);
    let frame = pool_rgba(
        pool,
        w,
        h,
        Rgba::F32(&rgba),
        !opaque,
        32,
        format!("Little CMS extended linear sRGB from {}", f.format.label),
    )?;
    Ok(StillImage {
        frame,
        format: still.format,
        backend: still.backend,
        bit_depth: 32,
        float: true,
        color: ImageColor::plain(
            Transfer::Linear,
            if opaque {
                AlphaMode::Opaque
            } else {
                AlphaMode::Premultiplied
            },
        ),
        orientation: still.orientation,
        oriented: still.oriented,
    })
}
