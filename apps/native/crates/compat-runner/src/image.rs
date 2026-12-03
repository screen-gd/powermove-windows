//! Encoded images an extension holds (`new Image()`, `<img>`, `createImageBitmap`).
//! Decoded once on the realm's worker into straight-alpha sRGB, colour-managed and
//! oriented the way WebKit shows the file. SVG stays vector: it is rasterized by
//! resvg at the size it is drawn, never stretched from its intrinsic size.
use crate::{Error, Result};
use pm_recorder::ImageData;
use resvg::{tiny_skia, usvg};
use std::sync::{Arc, OnceLock};

/// The recorder's canvas limit, so any decoded image can be drawn.
const MAX_PIXELS: u64 = 67_108_864;
/// The largest SVG raster side, as for SVG stills in the engine.
const MAX_SVG_SIDE: f64 = 8192.;

pub(crate) struct Encoded {
    pub bytes: Arc<[u8]>,
    pub mime: String,
    pub width: u32,
    pub height: u32,
    /// Bytes this image holds (encoded and, for a raster, decoded).
    pub cost: u64,
    kind: Kind,
}
enum Kind {
    Raster(Arc<ImageData>),
    /// Large rasters (> 256 KiB decoded) decode lazily on first `.pixels()`
    /// call so `<img>` elements that only send `bytes` to WebKit never hold
    /// multi-megabyte RGBA buffers in Rust memory.
    LazyRaster(OnceLock<Arc<ImageData>>),
    Svg(Box<usvg::Tree>),
}

fn is_svg(bytes: &[u8], mime: &str) -> bool {
    if mime == "image/svg+xml" {
        return true;
    }
    let head = &bytes[..bytes.len().min(1024)];
    let text = String::from_utf8_lossy(head);
    let text = text.trim_start_matches('\u{feff}').trim_start();
    text.starts_with('<') && text.contains("<svg")
}

/// `width × height × 4` bytes, refusing more pixels than a canvas can hold.
pub(crate) fn rgba_bytes(width: u64, height: u64) -> Result<u64> {
    width
        .checked_mul(height)
        .filter(|pixels| *pixels <= MAX_PIXELS)
        .map(|pixels| pixels * 4)
        .ok_or_else(|| Error::Host("The image is too large to draw.".into()))
}

impl Encoded {
    /// A decoded picture with no encoded form (a video's frame).
    pub fn frame(pixels: ImageData) -> Self {
        Self {
            bytes: Arc::from(&[][..]),
            mime: "image/png".into(),
            width: pixels.width(),
            height: pixels.height(),
            cost: u64::from(pixels.width()) * u64::from(pixels.height()) * 4,
            kind: Kind::Raster(Arc::new(pixels)),
        }
    }
    /// Decodes `bytes`. `admit` sees what the image will hold before anything
    /// large is allocated, and may refuse it.
    pub fn load(bytes: &[u8], mime: &str, admit: impl FnOnce(u64) -> Result<()>) -> Result<Self> {
        let invalid = || Error::Host("The source image cannot be decoded.".into());
        if bytes.is_empty() {
            return Err(invalid());
        }
        let encoded = bytes.len() as u64;
        if is_svg(bytes, mime) {
            let tree = usvg::Tree::from_data(bytes, &svg_options()).map_err(|_| invalid())?;
            let size = tree.size();
            let side = |v: f32| {
                let v = f64::from(v).round();
                (v.is_finite() && v <= f64::from(u32::MAX)).then_some(v as u32)
            };
            let (Some(width), Some(height)) = (side(size.width()), side(size.height())) else {
                return Err(invalid());
            };
            // Rasters of it are charged when drawn (`raster_size`).
            admit(encoded)?;
            return Ok(Self {
                bytes: bytes.into(),
                mime: "image/svg+xml".into(),
                width,
                height,
                cost: encoded,
                kind: Kind::Svg(Box::new(tree)),
            });
        }
        let (width, height) = raster_size(bytes).ok_or_else(invalid)?;
        let decoded = rgba_bytes(width, height)?;
        let cost = decoded + encoded;
        admit(cost)?;
        let kind = if decoded >= 4 * 1024 {
            Kind::LazyRaster(OnceLock::new())
        } else {
            let pixels = decode_raster(bytes, width, height).ok_or_else(invalid)?;
            Kind::Raster(Arc::new(pixels))
        };
        Ok(Self {
            bytes: bytes.into(),
            mime: sniff(bytes).unwrap_or(mime).into(),
            width: width as u32,
            height: height as u32,
            cost,
            kind,
        })
    }
    /// The raster an SVG gets at `scale` times its intrinsic size (capped at
    /// 8192 px a side), as `(width, height)`; its bytes are `rgba_bytes`.
    pub fn raster_size(&self, scale: f64) -> Option<(u32, u32)> {
        let Kind::Svg(tree) = &self.kind else {
            return None;
        };
        let size = tree.size();
        let (w, h) = (f64::from(size.width()), f64::from(size.height()));
        let scale = scale.max(1. / w.min(h).max(1.));
        let scale = scale.min(MAX_SVG_SIDE / w.max(h));
        Some((
            (w * scale).round().clamp(1., MAX_SVG_SIDE) as u32,
            (h * scale).round().clamp(1., MAX_SVG_SIDE) as u32,
        ))
    }
    /// The intrinsic size in CSS pixels, unrounded.
    pub fn natural(&self) -> (f64, f64) {
        match &self.kind {
            Kind::Svg(tree) => (
                f64::from(tree.size().width()),
                f64::from(tree.size().height()),
            ),
            Kind::Raster(_) | Kind::LazyRaster(_) => (f64::from(self.width), f64::from(self.height)),
        }
    }
    /// Pixels to draw: a raster's own, or an SVG rendered at `size` (from
    /// `raster_size`, already admitted by the caller).
    pub fn pixels(&self, size: Option<(u32, u32)>) -> Result<Arc<ImageData>> {
        match (&self.kind, size) {
            (Kind::Raster(pixels), _) => Ok(pixels.clone()),
            (Kind::LazyRaster(cell), _) => {
                if let Some(pixels) = cell.get() {
                    return Ok(pixels.clone());
                }
                let pixels = decode_raster(&self.bytes, u64::from(self.width), u64::from(self.height))
                    .ok_or_else(|| Error::Host("The source image cannot be decoded.".into()))?;
                Ok(cell.get_or_init(|| Arc::new(pixels)).clone())
            }
            (Kind::Svg(tree), Some((pw, ph))) => {
                let (w, h) = self.natural();
                let mut pixmap = tiny_skia::Pixmap::new(pw, ph)
                    .ok_or(Error::Host("SVG raster is too large".into()))?;
                let transform = tiny_skia::Transform::from_scale(
                    (f64::from(pw) / w) as f32,
                    (f64::from(ph) / h) as f32,
                );
                resvg::render(tree, transform, &mut pixmap.as_mut());
                let mut bytes = pixmap.take();
                demultiply(&mut bytes);
                Ok(Arc::new(
                    ImageData::from_rgba(pw, ph, bytes).map_err(crate::recorder::host_error)?,
                ))
            }
            (Kind::Svg(_), None) => Err(Error::Invalid("SVG raster size")),
        }
    }
    pub fn is_vector(&self) -> bool {
        matches!(self.kind, Kind::Svg(_))
    }
}

/// A snapshot's JPEG at `quality` (main's snapshot uses 0.74), through ImageIO.
#[cfg(target_os = "macos")]
pub(crate) fn jpeg(pixels: &ImageData, quality: f64) -> Result<Vec<u8>> {
    use objc2_core_foundation::{CFData, CFDictionary, CFMutableData, CFNumber, CFString, CFType};
    use objc2_core_graphics::{
        CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGImageAlphaInfo,
        kCGColorSpaceSRGB,
    };
    use objc2_image_io::{CGImageDestination, kCGImageDestinationLossyCompressionQuality};
    let failed = || Error::Host("The snapshot could not be encoded".into());
    let (width, height) = (pixels.width() as usize, pixels.height() as usize);
    // JPEG has no alpha: composite over black, as a canvas's toDataURL does.
    let mut rgb: Vec<u8> = pixels.bytes().to_vec();
    for px in rgb.chunks_exact_mut(4) {
        let a = u32::from(px[3]);
        for c in &mut px[..3] {
            *c = ((u32::from(*c) * a + 127) / 255) as u8;
        }
        px[3] = 255;
    }
    // SAFETY: a constant colour space name.
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB })).ok_or_else(failed)?;
    // SAFETY: `rgb` is width*height*4 bytes and outlives the context.
    let context = unsafe {
        CGBitmapContextCreate(
            rgb.as_mut_ptr().cast(),
            width,
            height,
            8,
            width * 4,
            Some(&space),
            CGImageAlphaInfo::NoneSkipLast.0,
        )
    }
    .ok_or_else(failed)?;
    let image = CGBitmapContextCreateImage(Some(&context)).ok_or_else(failed)?;
    let data = CFMutableData::new(None, 0).ok_or_else(failed)?;
    let kind = CFString::from_static_str("public.jpeg");
    // SAFETY: a fresh mutable data, one image, documented option types.
    unsafe {
        let destination =
            CGImageDestination::with_data(&data, &kind, 1, None).ok_or_else(failed)?;
        let quality = CFNumber::new_f64(quality);
        let options = CFDictionary::<CFString, CFType>::from_slices(
            &[kCGImageDestinationLossyCompressionQuality],
            &[quality.as_ref()],
        );
        destination.add_image(&image, Some(options.as_ref()));
        if !destination.finalize() {
            return Err(failed());
        }
    }
    let data: &CFData = &data;
    Ok(data.to_vec())
}
/// A snapshot's JPEG at `quality`, through WIC.
#[cfg(windows)]
pub(crate) fn jpeg(pixels: &ImageData, quality: f64) -> Result<Vec<u8>> {
    use windows::Win32::Foundation::{E_FAIL, HGLOBAL};
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::StructuredStorage::{CreateStreamOnHGlobal, PROPBAG2};
    use windows::Win32::System::Com::{STREAM_SEEK_END, STREAM_SEEK_SET};
    use windows::Win32::System::Variant::{VARIANT, VT_R4};
    use windows::core::{PWSTR, w};
    let (width, height) = (pixels.width(), pixels.height());
    // JPEG has no alpha: composite over black, as a canvas's toDataURL does.
    let bgr: Vec<u8> = pixels
        .bytes()
        .chunks_exact(4)
        .flat_map(|px| {
            let a = u32::from(px[3]);
            let c = |v: u8| ((u32::from(v) * a + 127) / 255) as u8;
            [c(px[2]), c(px[1]), c(px[0])]
        })
        .collect();
    let encode = || -> windows::core::Result<Vec<u8>> {
        let factory = wic::factory().ok_or(E_FAIL)?;
        // SAFETY: COM calls on owned interfaces; `bgr` holds `height` rows of
        // `width * 3` bytes, and `out` the stream's whole length.
        unsafe {
            let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true)?;
            let encoder = factory.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let (mut frame, mut options) = (None, None);
            encoder.CreateNewFrame(&mut frame, &mut options)?;
            let (frame, options) = (frame.ok_or(E_FAIL)?, options.ok_or(E_FAIL)?);
            let name = PROPBAG2 {
                pstrName: PWSTR(w!("ImageQuality").as_ptr().cast_mut()),
                ..Default::default()
            };
            let mut value: VARIANT = std::mem::zeroed();
            (*value.Anonymous.Anonymous).vt = VT_R4;
            (*value.Anonymous.Anonymous).Anonymous.fltVal = quality.clamp(0., 1.) as f32;
            options.Write(1, &name, &value)?;
            frame.Initialize(&options)?;
            frame.SetSize(width, height)?;
            let mut format = GUID_WICPixelFormat24bppBGR;
            frame.SetPixelFormat(&mut format)?;
            if format != GUID_WICPixelFormat24bppBGR {
                return Err(E_FAIL.into());
            }
            frame.WritePixels(height, width * 3, &bgr)?;
            frame.Commit()?;
            encoder.Commit()?;
            let mut size = 0u64;
            stream.Seek(0, STREAM_SEEK_END, Some(&mut size))?;
            stream.Seek(0, STREAM_SEEK_SET, None)?;
            let mut out = vec![0u8; size as usize];
            let mut read = 0u32;
            stream
                .Read(out.as_mut_ptr().cast(), out.len() as u32, Some(&mut read))
                .ok()?;
            out.truncate(read as usize);
            Ok(out)
        }
    };
    encode().map_err(|_| Error::Host("The snapshot could not be encoded".into()))
}
#[cfg(not(any(target_os = "macos", windows)))]
pub(crate) fn jpeg(_: &ImageData, _: f64) -> Result<Vec<u8>> {
    Err(Error::Host("JPEG snapshots need ImageIO".into()))
}

fn sniff(bytes: &[u8]) -> Option<&'static str> {
    let at = |offset: usize, magic: &[u8]| bytes.get(offset..offset + magic.len()) == Some(magic);
    Some(if at(0, b"\x89PNG") {
        "image/png"
    } else if at(0, b"\xff\xd8\xff") {
        "image/jpeg"
    } else if at(0, b"GIF8") {
        "image/gif"
    } else if at(0, b"RIFF") && at(8, b"WEBP") {
        "image/webp"
    } else if at(0, b"BM") {
        "image/bmp"
    } else if at(4, b"ftypavif") {
        "image/avif"
    } else if at(4, b"ftypheic") {
        "image/heic"
    } else if at(0, b"II*\0") || at(0, b"MM\0*") {
        "image/tiff"
    } else {
        return None;
    })
}

fn demultiply(bytes: &mut [u8]) {
    for px in bytes.chunks_exact_mut(4) {
        let a = u32::from(px[3]);
        if a != 0 && a != 255 {
            for c in &mut px[..3] {
                *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
}

fn svg_options() -> usvg::Options<'static> {
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    let fontdb = FONTS
        .get_or_init(|| {
            let mut db = usvg::fontdb::Database::new();
            db.load_system_fonts();
            Arc::new(db)
        })
        .clone();
    usvg::Options {
        // As an SVG drawn through `<img>`: embedded images render, nothing external loads.
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: usvg::ImageHrefResolver::default_data_resolver(),
            resolve_string: Box::new(|_, _| None),
        },
        fontdb,
        ..usvg::Options::default()
    }
}

/// ImageIO decodes every format WebKit shows, applies EXIF orientation and the
/// embedded colour profile, and draws into sRGB as a canvas sees it.
/// A raster's displayed size from its header, before any pixel is decoded
/// (orientations 5–8 swap the sides).
#[cfg(target_os = "macos")]
fn raster_size(bytes: &[u8]) -> Option<(u64, u64)> {
    use objc2_core_foundation::{CFData, CFDictionary, CFNumber, CFString, CFType};
    use objc2_image_io::{
        CGImageSource, kCGImagePropertyOrientation, kCGImagePropertyPixelHeight,
        kCGImagePropertyPixelWidth,
    };
    let data = CFData::from_bytes(bytes);
    // SAFETY: no options; the data outlives the source.
    let source = unsafe { CGImageSource::with_data(&data, None) }?;
    // SAFETY: index 0, no options.
    let properties = unsafe { source.properties_at_index(0, None) }?;
    // SAFETY: ImageIO's property dictionaries have CFString keys.
    let properties: &CFDictionary<CFString, CFType> = unsafe { properties.cast_unchecked() };
    let number = |key: &CFString| -> Option<i64> {
        properties.get(key)?.downcast_ref::<CFNumber>()?.as_i64()
    };
    // SAFETY: constant keys.
    let (w, h, orientation) = unsafe {
        (
            number(kCGImagePropertyPixelWidth)?,
            number(kCGImagePropertyPixelHeight)?,
            number(kCGImagePropertyOrientation).unwrap_or(1),
        )
    };
    let (w, h) = (u64::try_from(w).ok()?, u64::try_from(h).ok()?);
    (w > 0 && h > 0).then_some(if (5..=8).contains(&orientation) {
        (h, w)
    } else {
        (w, h)
    })
}
#[cfg(windows)]
fn raster_size(bytes: &[u8]) -> Option<(u64, u64)> {
    let factory = wic::factory()?;
    let frame = wic::first_frame(&factory, bytes)?;
    let (mut w, mut h) = (0, 0);
    // SAFETY: valid out pointers.
    unsafe { frame.GetSize(&mut w, &mut h) }.ok()?;
    let (w, h) = (u64::from(w), u64::from(h));
    (w > 0 && h > 0).then_some(if (5..=8).contains(&wic::orientation(&frame)) {
        (h, w)
    } else {
        (w, h)
    })
}
#[cfg(not(any(target_os = "macos", windows)))]
fn raster_size(_: &[u8]) -> Option<(u64, u64)> {
    None
}

#[cfg(target_os = "macos")]
fn decode_raster(bytes: &[u8], expected_width: u64, expected_height: u64) -> Option<ImageData> {
    use objc2_core_foundation::{CFBoolean, CFData, CFDictionary, CFString};
    use objc2_core_graphics::CGImage;
    use objc2_image_io::{
        CGImageSource, kCGImageSourceCreateThumbnailFromImageAlways,
        kCGImageSourceCreateThumbnailWithTransform,
    };
    let data = CFData::from_bytes(bytes);
    // SAFETY: no options dictionary; the data outlives the source.
    let source = unsafe { CGImageSource::with_data(&data, None) }?;
    // SAFETY: CFString keys and CFBoolean values, as ImageIO documents.
    let yes = CFBoolean::new(true);
    let options = unsafe {
        let keys: [&CFString; 2] = [
            kCGImageSourceCreateThumbnailFromImageAlways,
            kCGImageSourceCreateThumbnailWithTransform,
        ];
        CFDictionary::<CFString, CFBoolean>::from_slices(&keys, &[yes, yes])
    };
    // A "thumbnail" with no size limit is the whole image with its orientation applied.
    // SAFETY: the options dictionary has the documented key and value types.
    let image = unsafe { source.thumbnail_at_index(0, Some(options.as_ref())) }?;
    let (width, height) = (CGImage::width(Some(&image)), CGImage::height(Some(&image)));
    // The header admitted this size; a stream that decodes larger is refused.
    if width == 0
        || height == 0
        || width as u64 > expected_width.max(expected_height)
        || height as u64 > expected_width.max(expected_height)
    {
        return None;
    }
    rgba_of(&image)
}

/// A CGImage's straight RGBA8 pixels in sRGB (drawn through a bitmap
/// context, so its own colour space is converted).
#[cfg(target_os = "macos")]
pub(crate) fn rgba_of(image: &objc2_core_graphics::CGImage) -> Option<ImageData> {
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_core_graphics::{
        CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
        kCGColorSpaceSRGB,
    };
    let (width, height) = (CGImage::width(Some(image)), CGImage::height(Some(image)));
    if width == 0 || height == 0 {
        return None;
    }
    rgba_bytes(width as u64, height as u64).ok()?;
    let mut pixels = vec![0u8; width * height * 4];
    // SAFETY: a constant colour space name.
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    // SAFETY: `pixels` is width*height*4 bytes and outlives the context.
    let context = unsafe {
        CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(),
            width,
            height,
            8,
            width * 4,
            Some(&space),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    }?;
    let rect = CGRect::new(
        CGPoint::new(0., 0.),
        CGSize::new(width as f64, height as f64),
    );
    CGContext::draw_image(Some(&context), rect, Some(image));
    drop(context);
    demultiply(&mut pixels);
    ImageData::from_rgba(width as u32, height as u32, pixels).ok()
}

#[cfg(windows)]
fn decode_raster(bytes: &[u8], expected_width: u64, expected_height: u64) -> Option<ImageData> {
    let factory = wic::factory()?;
    let frame = wic::first_frame(&factory, bytes)?;
    let (width, height, pixels) = wic::srgb_rgba(&factory, &frame)?;
    let (width, height, pixels) = orient(width, height, pixels, wic::orientation(&frame));
    // The header admitted this size; a stream that decodes larger is refused.
    let most = expected_width.max(expected_height);
    if width == 0 || height == 0 || u64::from(width) > most || u64::from(height) > most {
        return None;
    }
    ImageData::from_rgba(width, height, pixels).ok()
}
#[cfg(not(any(target_os = "macos", windows)))]
fn decode_raster(_: &[u8], _: u64, _: u64) -> Option<ImageData> {
    None
}

/// `pixels` (`width × height` RGBA) turned upright for EXIF `orientation`,
/// as ImageIO's transform applies it.
#[cfg(windows)]
fn orient(width: u32, height: u32, pixels: Vec<u8>, orientation: u8) -> (u32, u32, Vec<u8>) {
    if !(2..=8).contains(&orientation) {
        return (width, height, pixels);
    }
    let (w, h) = (width as usize, height as usize);
    let (ow, oh) = if orientation >= 5 { (h, w) } else { (w, h) };
    let mut out = vec![0u8; pixels.len()];
    for y in 0..oh {
        for x in 0..ow {
            // The stored pixel shown at (x, y).
            let (sx, sy) = match orientation {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (y, h - 1 - x),
                7 => (w - 1 - y, h - 1 - x),
                _ => (w - 1 - y, x),
            };
            let (to, from) = ((y * ow + x) * 4, (sy * w + sx) * 4);
            out[to..to + 4].copy_from_slice(&pixels[from..from + 4]);
        }
    }
    (ow as u32, oh as u32, out)
}

/// WIC (the Windows Imaging Component), ImageIO's counterpart: every format
/// Windows decodes, read from memory, its embedded profile converted to sRGB.
#[cfg(windows)]
pub(crate) mod wic {
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    };
    use windows::Win32::System::Variant::VT_UI2;
    use windows::core::{Interface, w};

    /// Joins this thread to the multithreaded apartment once (a thread
    /// already in an apartment keeps it).
    pub(crate) fn com() {
        thread_local! {
            // SAFETY: never uninitialized while the thread lives.
            static COM: () = { let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }; };
        }
        COM.with(|_| ());
    }

    pub(super) fn factory() -> Option<IWICImagingFactory> {
        com();
        // SAFETY: plain COM activation of an in-process class.
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }.ok()
    }

    /// The first frame of the image in `bytes` (a GIF's first, as ImageIO's
    /// index 0). The frame reads `bytes` in place, so it must not outlive them.
    pub(super) fn first_frame(
        factory: &IWICImagingFactory,
        bytes: &[u8],
    ) -> Option<IWICBitmapFrameDecode> {
        // SAFETY: COM calls on owned interfaces; callers drop the frame before `bytes`.
        unsafe {
            let stream = factory.CreateStream().ok()?;
            stream.InitializeFromMemory(bytes).ok()?;
            let decoder = factory
                .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
                .ok()?;
            decoder.GetFrame(0).ok()
        }
    }

    /// The EXIF orientation (1-8) the frame's metadata states, else 1.
    pub(super) fn orientation(frame: &IWICBitmapFrameDecode) -> u8 {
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
            let raw = &value.Anonymous.Anonymous;
            if raw.vt != VT_UI2 {
                return 1;
            }
            let o = raw.Anonymous.uiVal;
            if (1..=8).contains(&o) { o as u8 } else { 1 }
        }
    }

    /// The frame's embedded ICC profile, as a colour context.
    fn profile(
        factory: &IWICImagingFactory,
        frame: &IWICBitmapFrameDecode,
    ) -> Option<IWICColorContext> {
        // SAFETY: COM calls on owned interfaces; the array holds `count` contexts.
        unsafe {
            let mut count = 0;
            frame.GetColorContexts(&mut [], &mut count).ok()?;
            let mut contexts: Vec<Option<IWICColorContext>> = (0..count)
                .map(|_| factory.CreateColorContext().ok())
                .collect();
            frame.GetColorContexts(&mut contexts, &mut count).ok()?;
            contexts
                .into_iter()
                .flatten()
                .find(|c| c.GetType().ok() == Some(WICColorContextProfile))
        }
    }

    /// The frame's straight RGBA8 pixels in sRGB, as stored (not yet
    /// oriented): through its embedded profile when it has one.
    pub(super) fn srgb_rgba(
        factory: &IWICImagingFactory,
        frame: &IWICBitmapFrameDecode,
    ) -> Option<(u32, u32, Vec<u8>)> {
        // SAFETY: COM calls on owned interfaces; the buffer holds `height` rows.
        unsafe {
            let (mut width, mut height) = (0, 0);
            frame.GetSize(&mut width, &mut height).ok()?;
            if width == 0 || height == 0 {
                return None;
            }
            super::rgba_bytes(u64::from(width), u64::from(height)).ok()?;
            let mut source: IWICBitmapSource = frame.cast().ok()?;
            if let Some(embedded) = profile(factory, frame) {
                let srgb = factory.CreateColorContext().ok()?;
                srgb.InitializeFromExifColorSpace(1).ok()?;
                let transform = factory.CreateColorTransformer().ok()?;
                if transform
                    .Initialize(&source, &embedded, &srgb, &GUID_WICPixelFormat32bppBGRA)
                    .is_ok()
                {
                    source = transform.cast().ok()?;
                }
            }
            let converter = factory.CreateFormatConverter().ok()?;
            converter
                .Initialize(
                    &source,
                    &GUID_WICPixelFormat32bppRGBA,
                    WICBitmapDitherTypeNone,
                    None,
                    0.,
                    WICBitmapPaletteTypeCustom,
                )
                .ok()?;
            let stride = width as usize * 4;
            let mut pixels = vec![0u8; stride * height as usize];
            converter
                .CopyPixels(std::ptr::null(), stride as u32, &mut pixels)
                .ok()?;
            Some((width, height, pixels))
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../../engine/fixtures")
                .join(name),
        )
        .unwrap()
    }
    fn load(bytes: &[u8]) -> Encoded {
        Encoded::load(bytes, "", |_| Ok(())).unwrap()
    }

    #[test]
    fn rasters_decode_through_wic_to_straight_srgb() {
        for name in [
            "still-red.png",
            "still-alpha.png",
            "still-jpeg-rgb-baseline.jpg",
            "still-jpeg-rgb-progressive.jpg",
        ] {
            let image = load(&fixture(name));
            let pixels = image.pixels(None).unwrap();
            assert_eq!(
                (pixels.width(), pixels.height()),
                (image.width, image.height),
                "{name}"
            );
            assert_eq!(
                pixels.bytes().len(),
                image.width as usize * image.height as usize * 4
            );
        }
        let red = load(&fixture("still-red.png")).pixels(None).unwrap();
        // Colour-managed through its embedded profile: red within a step.
        let px = &red.bytes()[..4];
        assert!(
            px[0] >= 250 && px[1] <= 4 && px[2] <= 4 && px[3] == 255,
            "{px:?}"
        );
        assert!(Encoded::load(b"not an image", "image/png", |_| Ok(())).is_err());
    }

    #[test]
    fn orientations_turn_the_stored_pixels_upright() {
        // A 2 x 1 image: red, then green.
        let stored = vec![255, 0, 0, 255, 0, 255, 0, 255];
        let pixel = |o: u8, i: usize| orient(2, 1, stored.clone(), o).2[i * 4..][..3].to_vec();
        assert_eq!(orient(2, 1, stored.clone(), 6).0, 1);
        // 6: turned clockwise, the first stored pixel goes on top.
        assert_eq!(pixel(6, 0), [255, 0, 0]);
        // 8: turned counter-clockwise, it goes to the bottom.
        assert_eq!(pixel(8, 0), [0, 255, 0]);
        assert_eq!(pixel(2, 0), [0, 255, 0]);
        assert_eq!(pixel(1, 0), [255, 0, 0]);
    }

    #[test]
    fn a_snapshot_encodes_as_a_jpeg_over_black() {
        let pixels = ImageData::from_rgba(4, 2, [255, 0, 0, 128].repeat(8)).unwrap();
        let bytes = jpeg(&pixels, 0.74).unwrap();
        assert!(bytes.starts_with(&[0xff, 0xd8, 0xff]));
        let decoded = load(&bytes);
        assert_eq!(
            (decoded.width, decoded.height, decoded.mime.as_str()),
            (4, 2, "image/jpeg")
        );
        let px = decoded.pixels(None).unwrap().bytes()[..4].to_vec();
        assert!(
            px[0] > 110 && px[0] < 145 && px[1] < 20 && px[3] == 255,
            "{px:?}"
        );
    }
}
