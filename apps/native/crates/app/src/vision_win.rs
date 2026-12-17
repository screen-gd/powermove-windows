//! Windows' system vision detectors: Media OCR for text lines and Face
//! Analysis for faces, both on grayscale WinRT bitmaps. Boxes use the same
//! shape as the macOS Vision detectors: `[x0, y0, x1, y1]` fractions of the
//! frame from its top left.

use anyhow::Context as _;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::FaceAnalysis::FaceDetector;
use windows::Media::Ocr::OcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};

/// One recognized text line and its normalized box.
pub(crate) type Line = (String, [f64; 4]);

/// WinRT initialization on this thread, unbalanced only for initialization
/// this guard performed. A thread already initialized as an STA cannot join
/// the MTA, but Media OCR and Face Analysis can still be used from it.
struct Apartment(bool);

impl Apartment {
    /// Enters the multithreaded apartment for one detection call.
    fn enter() -> anyhow::Result<Self> {
        match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => Ok(Self(true)),
            // Already initialized as an STA by the caller: not ours to
            // release, and not a failure for these agile WinRT detectors.
            Err(error) if error.code() == RPC_E_CHANGED_MODE => Ok(Self(false)),
            Err(error) => Err(error.into()),
        }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { RoUninitialize() };
        }
    }
}

/// Checks that dimensions exactly describe one RGBA8 frame before any WinRT
/// object or detector is created.
fn valid_frame(pixels: &[u8], w: u32, h: u32) -> anyhow::Result<()> {
    anyhow::ensure!(
        w > 0
            && h > 0
            && w.checked_mul(h)
                .and_then(|n| n.checked_mul(4))
                .map(|n| n as usize)
                == Some(pixels.len()),
        "invalid RGBA8 frame"
    );
    anyhow::ensure!(
        w <= i32::MAX as u32 && h <= i32::MAX as u32,
        "RGBA8 frame is too large"
    );
    Ok(())
}

/// Copies an RGBA8 frame into a grayscale WinRT bitmap.
fn bitmap(pixels: &[u8], w: u32, h: u32) -> anyhow::Result<SoftwareBitmap> {
    let gray: Vec<u8> = pixels
        .chunks_exact(4)
        .map(|p| ((77 * p[0] as u32 + 150 * p[1] as u32 + 29 * p[2] as u32 + 128) >> 8) as u8)
        .collect();
    let buffer = CryptographicBuffer::CreateFromByteArray(&gray)?;
    Ok(SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Gray8,
        w as i32,
        h as i32,
    )?)
}

/// Converts a pixel box to fractions of the frame from the top left, clamped
/// to the frame and rejected when empty.
fn normalized([x, y, right, bottom]: [f64; 4], w: u32, h: u32) -> Option<[f64; 4]> {
    if w == 0 || h == 0 || ![x, y, right, bottom].into_iter().all(f64::is_finite) {
        return None;
    }
    let (w, h) = (f64::from(w), f64::from(h));
    let r = [
        (x / w).clamp(0., 1.),
        (y / h).clamp(0., 1.),
        (right / w).clamp(0., 1.),
        (bottom / h).clamp(0., 1.),
    ];
    (r[2] > r[0] && r[3] > r[1]).then_some(r)
}

/// Reads text lines from one RGBA8 frame with the OCR language pack of the
/// person's preferred Windows languages. Errors are returned rather than
/// reported as empty text so verification can say when OCR is unavailable.
pub(crate) fn read(pixels: &[u8], w: u32, h: u32) -> anyhow::Result<Vec<Line>> {
    valid_frame(pixels, w, h)?;
    let _apartment = Apartment::enter()?;
    let bitmap = bitmap(pixels, w, h)?;
    let engine = OcrEngine::TryCreateFromUserProfileLanguages().context(
        "Windows OCR unavailable. Install an OCR language pack for a preferred language",
    )?;
    let result = engine.RecognizeAsync(&bitmap)?.join()?;
    let lines = result.Lines()?;
    let mut out = vec![];
    for i in 0..lines.Size()? {
        let line = lines.GetAt(i)?;
        let words = line.Words()?;
        let mut union: Option<[f64; 4]> = None;
        for j in 0..words.Size()? {
            let b = words.GetAt(j)?.BoundingRect()?;
            let r = [
                f64::from(b.X),
                f64::from(b.Y),
                f64::from(b.X) + f64::from(b.Width),
                f64::from(b.Y) + f64::from(b.Height),
            ];
            union = Some(match union {
                Some(u) => [
                    u[0].min(r[0]),
                    u[1].min(r[1]),
                    u[2].max(r[2]),
                    u[3].max(r[3]),
                ],
                None => r,
            });
        }
        let text = line.Text()?.to_string();
        if !text.trim().is_empty()
            && let Some(boxes) = union.and_then(|r| normalized(r, w, h))
        {
            out.push((text, boxes));
        }
    }
    Ok(out)
}

/// Detects faces in one RGBA8 frame with Windows Face Analysis. An
/// unsupported detector or pixel format is an error, not silently zero faces.
pub(crate) fn faces(pixels: &[u8], w: u32, h: u32) -> anyhow::Result<Vec<[f64; 4]>> {
    valid_frame(pixels, w, h)?;
    let _apartment = Apartment::enter()?;
    let bitmap = bitmap(pixels, w, h)?;
    anyhow::ensure!(
        FaceDetector::IsSupported()?
            && FaceDetector::IsBitmapPixelFormatSupported(BitmapPixelFormat::Gray8)?,
        "Windows face detection unavailable"
    );
    let detector = FaceDetector::CreateAsync()?.join()?;
    let found = detector.DetectFacesAsync(&bitmap)?.join()?;
    let mut out = vec![];
    for i in 0..found.Size()? {
        let b = found.GetAt(i)?.FaceBox()?;
        if let Some(r) = normalized(
            [
                f64::from(b.X),
                f64::from(b.Y),
                f64::from(b.X) + f64::from(b.Width),
                f64::from(b.Y) + f64::from(b.Height),
            ],
            w,
            h,
        ) {
            out.push(r);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Paints the OCR fixture through the same GDI text stack Windows apps
    /// use: black Segoe UI on a white top-down DIB, returned as RGBA8.
    fn gdi_text_frame() -> (Vec<u8>, u32, u32) {
        use windows::Win32::Foundation::COLORREF;
        use windows::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
            CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH,
            DIB_RGB_COLORS, DeleteDC, DeleteObject, FF_SWISS, FW_NORMAL, GdiFlush, HGDIOBJ,
            OUT_DEFAULT_PRECIS, SelectObject, SetBkMode, SetTextColor, TRANSPARENT, TextOutW,
        };
        use windows::core::w;

        let (w, h) = (640u32, 240u32);
        unsafe {
            let dc = CreateCompatibleDC(None);
            assert!(!dc.is_invalid());
            let mut info = BITMAPINFO::default();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bmp =
                CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).expect("DIB");
            assert!(!bits.is_null());
            let old_bmp = SelectObject(dc, HGDIOBJ(bmp.0));
            std::slice::from_raw_parts_mut(bits.cast::<u32>(), (w * h) as usize).fill(0xFFFF_FFFF);
            let font = CreateFontW(
                -48,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                DEFAULT_PITCH.0 as u32 | FF_SWISS.0 as u32,
                w!("Segoe UI"),
            );
            let old_font = SelectObject(dc, HGDIOBJ(font.0));
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(0));
            let text: Vec<u16> = "HELLO WORLD".encode_utf16().collect();
            assert!(TextOutW(dc, 60, 150, &text).as_bool());
            assert!(GdiFlush().as_bool());
            let pixels = (w * h) as usize;
            let mut out = vec![0u8; pixels * 4];
            for (rgba, bgra) in out
                .chunks_exact_mut(4)
                .zip(std::slice::from_raw_parts(bits.cast::<u8>(), pixels * 4).chunks_exact(4))
            {
                rgba[0] = bgra[2];
                rgba[1] = bgra[1];
                rgba[2] = bgra[0];
                rgba[3] = 255;
            }
            SelectObject(dc, old_font);
            SelectObject(dc, old_bmp);
            let _ = DeleteObject(HGDIOBJ(font.0));
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            let _ = DeleteDC(dc);
            (out, w, h)
        }
    }

    #[test]
    fn pixel_boxes_normalize_like_the_macos_vision_boxes() {
        assert_eq!(
            normalized([10., 20., 50., 60.], 100, 80),
            Some([0.1, 0.25, 0.5, 0.75])
        );
        assert_eq!(
            normalized([-10., -20., 120., 90.], 100, 80),
            Some([0., 0., 1., 1.])
        );
        assert_eq!(normalized([10., 20., 10., 60.], 100, 80), None);
    }

    #[test]
    fn invalid_frames_are_errors() {
        let error = read(&[0; 15], 2, 2).unwrap_err().to_string();
        assert!(error.contains("invalid RGBA8 frame"), "{error}");
        let error = faces(&[], 0, 2).unwrap_err().to_string();
        assert!(error.contains("invalid RGBA8 frame"), "{error}");
    }

    #[test]
    fn blank_frames_have_no_faces() {
        let blank = vec![255; 320 * 240 * 4];
        assert_eq!(faces(&blank, 320, 240).unwrap(), Vec::<[f64; 4]>::new());
    }

    #[test]
    fn gdi_text_is_read_with_caption_and_overlay_boxes() {
        let (pixels, w, h) = gdi_text_frame();
        let captions = crate::captions_seen::read_checked(&pixels, w, h).expect("caption OCR");
        let line = captions
            .iter()
            .find(|(text, _)| {
                let upper = text.to_uppercase();
                upper.contains("HELLO") && upper.contains("WORLD")
            })
            .unwrap_or_else(|| panic!("OCR read {captions:?}"));
        let b = line.1;
        assert!((b[0] - 0.10).abs() < 0.03, "{b:?}");
        assert!(b[1] > 0.55, "{b:?}");
        assert!(b[2] > 0.45 && b[2] < 0.85, "{b:?}");
        assert!(b[3] < 0.95, "{b:?}");

        let overlays = crate::overlays::text_lines(&pixels, w, h).expect("overlay text detection");
        assert!(
            !overlays.is_empty(),
            "overlay text detection found no lines"
        );
        let o = overlays[0];
        assert!((o[0] - 0.10).abs() < 0.03, "{o:?}");
        assert!(o[1] > 0.55, "{o:?}");
        assert!(o[2] > 0.45 && o[2] < 0.85, "{o:?}");
        assert!(o[3] < 0.95, "{o:?}");
    }
}
