//! Windows region pick (the Mac's `region_pick` borderless child panel): a
//! layered owned window over the editor's client area. A click takes the
//! whole window; a drag takes the box. Once the area is chosen the caller
//! hands back the window's frozen GPUI frame, and the markup step shows that
//! picture under the pen. Attach burns the strokes into it; Cancel or Escape
//! answers nothing.
use super::host::NativeWindow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_ESCAPE, VK_RETURN, VK_Z,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

/// The pen: the system red, this wide in points.
pub const PEN_RGB: [u8; 3] = [255, 59, 48];
pub const PEN_WIDTH: f64 = 4.;
/// The longest edge a capture is read at: a Retina window reads at one
/// pixel a point past it, and is scaled down to it after that.
pub const MAX_EDGE: u32 = 2048;

/// The picture frozen when the area was chosen: RGBA, `scale` pixels to a
/// point of the window.
#[derive(Clone, Debug, PartialEq)]
pub struct Frozen {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub scale: f64,
}

/// What is attached: the area (the whole content when `whole`) and its
/// frozen picture with the markup burned in.
#[derive(Clone, Debug, PartialEq)]
pub struct Selection {
    pub rect: (f64, f64, f64, f64),
    pub whole: bool,
    pub image: Frozen,
    /// Whether the person drew on it.
    pub marked: bool,
}

/// A pick's answers, in order: `Chosen` once the area is chosen (when its
/// picture is read, so the caller freezes what it knows then too), then one
/// of the others.
#[derive(Clone, Debug, PartialEq)]
pub enum Picked {
    Chosen {
        rect: (f64, f64, f64, f64),
        whole: bool,
    },
    Attached(Selection),
    Cancelled,
    /// The window's pixels couldn't be read: what to tell the person.
    Failed(String),
}

/// The markup step's actions, by their index in the capsule.
const UNDO: usize = 0;
const CLEAR: usize = 1;
const CANCEL: usize = 2;
const ATTACH: usize = 3;

/// The frozen picture at the overlay box's physical size, premultiplied BGRA.
struct Preview {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
}

/// One overlay pick's shared state, owned by its window and the active-pick slot.
struct Pick {
    tx: async_channel::Sender<Picked>,
    /// The caller's receiver, weakly: `freeze` refuses another pick's late
    /// frame by comparing this channel identity.
    answers: async_channel::WeakReceiver<Picked>,
    tokens: pm_design::Tokens,
    start: Cell<POINT>,
    end: Cell<POINT>,
    down: Cell<bool>,
    /// This mouse drag is a markup stroke (it began on the picture).
    inking: Cell<bool>,
    /// The capsule action under the pointer, for its hover bezel.
    hover: Cell<Option<usize>>,
    /// The chosen area in content points; the markup step is on.
    chosen: Cell<Option<(f64, f64, f64, f64)>>,
    whole: Cell<bool>,
    frozen: RefCell<Option<Frozen>>,
    /// The frozen picture scaled and premultiplied for the overlay's pixels.
    preview: RefCell<Option<Preview>>,
    /// Polylines in content points.
    strokes: RefCell<Vec<Vec<(f64, f64)>>>,
    done: Cell<bool>,
    overlay: Cell<HWND>,
    owner: HWND,
    /// Client-coord pixels → content points: the window's DPI scale.
    scale: f64,
    client: Cell<(i32, i32)>,
    /// The capsule and its action hit boxes in overlay client pixels.
    capsule: Cell<RECT>,
    buttons: RefCell<Vec<(RECT, usize)>>,
}

thread_local! {
    /// The pick in progress (one at a time), kept until it answers.
    static PICKING: RefCell<Option<Rc<Pick>>> = const { RefCell::new(None) };
}

fn unreadable() -> String {
    "Powermove couldn't read its window. Try Capture Window again.".to_owned()
}

/// The mouse position packed in a Win32 mouse message's `lparam`.
fn mouse_point(lparam: LPARAM) -> POINT {
    POINT {
        x: (lparam.0 & 0xffff) as i16 as i32,
        y: ((lparam.0 >> 16) & 0xffff) as i16 as i32,
    }
}

/// `point` clipped to the client rectangle's pixel edges.
fn clip_point((x, y): (i32, i32), (w, h): (i32, i32)) -> (i32, i32) {
    (x.clamp(0, w.max(0)), y.clamp(0, h.max(0)))
}

/// The dragged box in physical pixels and content points, reversed drags
/// normalized and both ends clipped to the client. A click or tiny drag is a
/// zero-size point at its start.
fn drag_box(
    start: (i32, i32),
    end: (i32, i32),
    client: (i32, i32),
    scale: f64,
) -> (RECT, (f64, f64, f64, f64)) {
    let scale = scale.max(0.1);
    let a = clip_point(start, client);
    let b = clip_point(end, client);
    let (left, right) = (a.0.min(b.0), a.0.max(b.0));
    let (top, bottom) = (a.1.min(b.1), a.1.max(b.1));
    let (w, h) = (right - left, bottom - top);
    if (w as f64 / scale) < 3. && (h as f64 / scale) < 3. {
        (
            RECT {
                left: a.0,
                top: a.1,
                right: a.0,
                bottom: a.1,
            },
            (a.0 as f64 / scale, a.1 as f64 / scale, 0., 0.),
        )
    } else {
        (
            RECT {
                left,
                top,
                right,
                bottom,
            },
            (
                left as f64 / scale,
                top as f64 / scale,
                w as f64 / scale,
                h as f64 / scale,
            ),
        )
    }
}

/// The area a mouse-up chooses; a zero-size box means the whole client.
fn chosen_area(
    start: (i32, i32),
    end: (i32, i32),
    client: (i32, i32),
    scale: f64,
) -> ((f64, f64, f64, f64), bool) {
    let (_, rect) = drag_box(start, end, client, scale);
    if rect.2 <= 0. || rect.3 <= 0. {
        let scale = scale.max(0.1);
        (
            (0., 0., client.0 as f64 / scale, client.1 as f64 / scale),
            true,
        )
    } else {
        (rect, false)
    }
}

/// A content-points rectangle as physical pixel edges, clipped to the client.
fn points_pixels(
    (x, y, w, h): (f64, f64, f64, f64),
    scale: f64,
    client: (i32, i32),
) -> RECT {
    let x0 = (x * scale).round().clamp(0., client.0 as f64) as i32;
    let y0 = (y * scale).round().clamp(0., client.1 as f64) as i32;
    let x1 = ((x + w) * scale).round().clamp(0., client.0 as f64) as i32;
    let y1 = ((y + h) * scale).round().clamp(0., client.1 as f64) as i32;
    RECT {
        left: x0.min(x1),
        top: y0.min(y1),
        right: x0.max(x1),
        bottom: y0.max(y1),
    }
}

/// The physical crop of `frame` for a chosen content-points rectangle.
fn physical_crop(
    frame: (u32, u32),
    (x, y, w, h): (f64, f64, f64, f64),
    scale: f64,
) -> Option<(u32, u32, u32, u32)> {
    if ![x, y, w, h, scale].into_iter().all(f64::is_finite)
        || scale <= 0.
        || w <= 0.
        || h <= 0.
    {
        return None;
    }
    let (fw, fh) = (f64::from(frame.0), f64::from(frame.1));
    let x0 = (x * scale).round().clamp(0., fw);
    let y0 = (y * scale).round().clamp(0., fh);
    let x1 = ((x + w) * scale).round().clamp(x0, fw);
    let y1 = ((y + h) * scale).round().clamp(y0, fh);
    let (cw, ch) = (x1 - x0, y1 - y0);
    (cw >= 1. && ch >= 1.).then(|| (x0 as u32, y0 as u32, cw as u32, ch as u32))
}

/// Crops the physical GPUI frame to the chosen rectangle and scales it to
/// the capture size limit, preserving its aspect ratio.
fn freeze_frame(
    frame: image::RgbaImage,
    rect: (f64, f64, f64, f64),
    scale: f64,
) -> Result<Frozen, String> {
    let (x, y, w, h) =
        physical_crop((frame.width(), frame.height()), rect, scale).ok_or_else(unreadable)?;
    let whole = x == 0 && y == 0 && w == frame.width() && h == frame.height();
    let image = if whole {
        frame
    } else {
        image::imageops::crop_imm(&frame, x, y, w, h).to_image()
    };
    let edge = image.width().max(image.height());
    let image = if edge > MAX_EDGE {
        let fit = |v: u32| ((u64::from(v) * u64::from(MAX_EDGE)) / u64::from(edge)).max(1) as u32;
        image::imageops::resize(
            &image,
            fit(image.width()),
            fit(image.height()),
            image::imageops::FilterType::Triangle,
        )
    } else {
        image
    };
    let (width, height) = image.dimensions();
    Ok(Frozen {
        width,
        height,
        scale: f64::from(width) / rect.2,
        rgba: image.into_raw(),
    })
}

/// Scales the frozen RGBA picture once for its overlay box and stores it as
/// premultiplied BGRA. Zero-alpha pixels become one-alpha black so copying
/// the cache can never open a mouse hole.
fn freeze_preview(frozen: &Frozen, width: u32, height: u32) -> Option<Preview> {
    if width == 0
        || height == 0
        || frozen.width == 0
        || frozen.height == 0
        || frozen.rgba.len() < frozen.width as usize * frozen.height as usize * 4
    {
        return None;
    }
    let scaled = if (width, height) == (frozen.width, frozen.height) {
        frozen.rgba.clone()
    } else {
        let source: image::ImageBuffer<image::Rgba<u8>, &[u8]> =
            image::ImageBuffer::from_raw(frozen.width, frozen.height, frozen.rgba.as_slice())?;
        image::imageops::resize(
            &source,
            width,
            height,
            image::imageops::FilterType::Triangle,
        )
        .into_raw()
    };
    if scaled.len() < width as usize * height as usize * 4 {
        return None;
    }
    let mut bgra = Vec::with_capacity(width as usize * height as usize * 4);
    for px in scaled.chunks_exact(4) {
        let alpha = u16::from(px[3]);
        for channel in [px[2], px[1], px[0]] {
            bgra.push(((u16::from(channel) * alpha + 127) / 255) as u8);
        }
        bgra.push(if alpha == 0 { 1 } else { px[3] });
    }
    Some(Preview {
        width,
        height,
        bgra,
    })
}

/// Draws `strokes` (polylines in the picture's pixels) onto it with the
/// markup pen, `radius` pixels round, anti-aliased. Only the strokes' own
/// bounds are visited.
pub fn burn_strokes(image: &mut Frozen, strokes: &[Vec<(f64, f64)>], radius: f64) {
    let (width, height) = (image.width, image.height);
    if width == 0 || height == 0 || image.rgba.len() < width as usize * height as usize * 4 {
        return;
    }
    let points = strokes.iter().flatten();
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for &(x, y) in points {
        (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
    }
    let pad = radius + 2.;
    let bx0 = (x0 - pad).floor().max(0.);
    let by0 = (y0 - pad).floor().max(0.);
    let bx1 = (x1 + pad).ceil().min(f64::from(width));
    let by1 = (y1 + pad).ceil().min(f64::from(height));
    if !(bx0 < bx1 && by0 < by1) {
        return;
    }
    let (ox, oy) = (bx0 as u32, by0 as u32);
    let (bw, bh) = ((bx1 - bx0) as u32, (by1 - by0) as u32);
    // Coverage per pixel first, so overlapping stamps never darken.
    let mut cover = vec![0f32; bw as usize * bh as usize];
    let mut stamp = |cx: f64, cy: f64| {
        let (sx0, sx1) = ((cx - radius - 1.).floor().max(bx0), (cx + radius + 1.).ceil().min(bx1 - 1.));
        let (sy0, sy1) = ((cy - radius - 1.).floor().max(by0), (cy + radius + 1.).ceil().min(by1 - 1.));
        if sx0 > sx1 || sy0 > sy1 {
            return;
        }
        for y in sy0 as u32..=sy1 as u32 {
            for x in sx0 as u32..=sx1 as u32 {
                let d = ((f64::from(x) + 0.5 - cx).powi(2) + (f64::from(y) + 0.5 - cy).powi(2)).sqrt();
                let a = (radius + 0.5 - d).clamp(0., 1.) as f32;
                let c = &mut cover[(y - oy) as usize * bw as usize + (x - ox) as usize];
                *c = c.max(a);
            }
        }
    };
    for stroke in strokes {
        let Some(&first) = stroke.first() else { continue };
        stamp(first.0, first.1);
        for pair in stroke.windows(2) {
            let ((ax, ay), (bx, by)) = (pair[0], pair[1]);
            let steps = (((bx - ax).hypot(by - ay)) / (radius / 2.).max(0.5)).ceil().max(1.) as usize;
            for i in 1..=steps {
                let t = i as f64 / steps as f64;
                stamp(ax + (bx - ax) * t, ay + (by - ay) * t);
            }
        }
    }
    let pen = PEN_RGB.map(f64::from);
    for (i, a) in cover.into_iter().enumerate() {
        if a <= 0. {
            continue;
        }
        let (x, y) = (ox + i as u32 % bw, oy + i as u32 / bw);
        let at = (y as usize * width as usize + x as usize) * 4;
        let a = f64::from(a);
        let px = &mut image.rgba[at..at + 4];
        for c in 0..3 {
            px[c] = (f64::from(px[c]) * (1. - a) + pen[c] * a).round() as u8;
        }
        px[3] = (f64::from(px[3]) * (1. - a) + 255. * a).round() as u8;
    }
}

/// A token colour's red, green and blue channels.
fn rgb(color: u32) -> [u8; 3] {
    [
        ((color >> 16) & 255) as u8,
        ((color >> 8) & 255) as u8,
        (color & 255) as u8,
    ]
}

/// Source-over blends an unpremultiplied RGB colour into one premultiplied
/// BGRA layered-window pixel.
fn blend_pixel(px: &mut [u8], at: usize, color: [u8; 3], alpha: f64) {
    let alpha = alpha.clamp(0., 1.);
    if alpha <= 0. || at + 4 > px.len() {
        return;
    }
    let dst = &mut px[at..at + 4];
    let da = f64::from(dst[3]) / 255.;
    let out_a = alpha + da * (1. - alpha);
    let src = [color[2], color[1], color[0]];
    for c in 0..3 {
        let source = f64::from(src[c]) * alpha;
        dst[c] = (source + f64::from(dst[c]) * (1. - alpha)).round() as u8;
    }
    dst[3] = (out_a * 255.).round() as u8;
}

/// Coverage of a rounded rectangle at one pixel centre, anti-aliased over
/// about a pixel at its edge.
fn rounded_coverage(x: f64, y: f64, r: RECT, radius: f64) -> f64 {
    let (width, height) = ((r.right - r.left) as f64, (r.bottom - r.top) as f64);
    if width <= 0. || height <= 0. {
        return 0.;
    }
    let radius = radius.min(width / 2.).min(height / 2.).max(0.);
    let (cx, cy) = ((r.left + r.right) as f64 / 2., (r.top + r.bottom) as f64 / 2.);
    let qx = (x - cx).abs() - (width / 2. - radius);
    let qy = (y - cy).abs() - (height / 2. - radius);
    let outside = (qx.max(0.).powi(2) + qy.max(0.).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.);
    (0.5 - (outside + inside - radius)).clamp(0., 1.)
}

/// Blends a rounded rectangle into the layered-window pixels.
fn paint_rounded(
    px: &mut [u8],
    width: i32,
    height: i32,
    r: RECT,
    radius: f64,
    color: [u8; 3],
    alpha: f64,
) {
    let x0 = (r.left - 1).clamp(0, width);
    let x1 = (r.right + 1).clamp(0, width);
    let y0 = (r.top - 1).clamp(0, height);
    let y1 = (r.bottom + 1).clamp(0, height);
    for y in y0..y1 {
        for x in x0..x1 {
            let cover = rounded_coverage(x as f64 + 0.5, y as f64 + 0.5, r, radius);
            if cover > 0. {
                blend_pixel(px, ((y * width + x) * 4) as usize, color, alpha * cover);
            }
        }
    }
}

/// One round stamp of the markup pen into the preview, clipped to its box.
fn paint_stamp(
    px: &mut [u8],
    width: i32,
    height: i32,
    clip: RECT,
    (cx, cy): (f64, f64),
    radius: f64,
) {
    let x0 = ((cx - radius - 1.).floor() as i32).max(clip.left).max(0);
    let x1 = ((cx + radius + 1.).ceil() as i32).min(clip.right).min(width);
    let y0 = ((cy - radius - 1.).floor() as i32).max(clip.top).max(0);
    let y1 = ((cy + radius + 1.).ceil() as i32).min(clip.bottom).min(height);
    for y in y0..y1 {
        for x in x0..x1 {
            let d = ((x as f64 + 0.5 - cx).powi(2) + (y as f64 + 0.5 - cy).powi(2)).sqrt();
            let a = (radius + 0.5 - d).clamp(0., 1.);
            if a > 0. {
                blend_pixel(px, ((y * width + x) * 4) as usize, PEN_RGB, a);
            }
        }
    }
}

/// Preview polylines in content points as the red round pen, clipped to the
/// selected box. The final attach uses `burn_strokes`; this is display-only.
fn paint_strokes(
    px: &mut [u8],
    width: i32,
    height: i32,
    clip: RECT,
    strokes: &[Vec<(f64, f64)>],
    scale: f64,
) {
    let radius = (PEN_WIDTH / 2. * scale).max(1.);
    for stroke in strokes {
        let Some(first) = stroke.first() else { continue };
        let at = |p: (f64, f64)| (p.0 * scale, p.1 * scale);
        paint_stamp(px, width, height, clip, at(*first), radius);
        for pair in stroke.windows(2) {
            let (a, b) = (at(pair[0]), at(pair[1]));
            let steps = (((b.0 - a.0).hypot(b.1 - a.1)) / (radius / 2.).max(0.5))
                .ceil()
                .max(1.) as usize;
            for i in 1..=steps {
                let t = i as f64 / steps as f64;
                paint_stamp(
                    px,
                    width,
                    height,
                    clip,
                    (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t),
                    radius,
                );
            }
        }
    }
}

struct LabelSpan {
    text: &'static str,
    rect: RECT,
    action: Option<usize>,
}

struct CapsuleLayout {
    rect: RECT,
    spans: Vec<LabelSpan>,
}

/// Measures the capsule labels with the DPI-scaled Segoe UI font used to
/// draw them, falling back to a plain estimate if GDI is unavailable.
fn measure_labels(labels: &[&'static str], tokens: &pm_design::Tokens, scale: f64) -> Vec<i32> {
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return labels
                .iter()
                .map(|label| (label.chars().count() as f64 * 7. * scale).ceil() as i32)
                .collect();
        }
        let font = text_font(tokens, scale);
        let old_font = SelectObject(dc, HGDIOBJ(font.0));
        let widths = labels
            .iter()
            .map(|label| {
                let text: Vec<u16> = label.encode_utf16().collect();
                let mut size = SIZE::default();
                let _ = GetTextExtentPoint32W(dc, &text, &mut size);
                if size.cx > 0 {
                    size.cx
                } else {
                    (label.chars().count() as f64 * 7. * scale).ceil() as i32
                }
            })
            .collect();
        SelectObject(dc, old_font);
        let _ = DeleteObject(HGDIOBJ(font.0));
        let _ = DeleteDC(dc);
        widths
    }
}

/// The capsule's geometry and clickable spans. Before the area is chosen it
/// is only the hint; afterwards Undo, Clear, Cancel and Attach.
fn capsule_layout(
    pick: &Pick,
    width: i32,
    height: i32,
    widths: &[i32],
) -> CapsuleLayout {
    let scale = pick.scale;
    let chosen = pick.chosen.get();
    let labels: Vec<&'static str> = if chosen.is_some() {
        vec!["Undo", "Clear", "Cancel", "Attach"]
    } else {
        vec!["Click to capture the window, or drag over part of it"]
    };
    let pad_x = (12. * scale).round().max(4.) as i32;
    let button_x = (8. * scale).round().max(3.) as i32;
    let gap = (5. * scale).round().max(2.) as i32;
    let capsule_h = (36. * scale).round().max(18.) as i32;
    let spans_w: Vec<i32> = labels
        .iter()
        .enumerate()
        .map(|(i, _)| widths.get(i).copied().unwrap_or(0) + 2 * button_x)
        .collect();
    let capsule_w = spans_w.iter().sum::<i32>()
        + gap * (labels.len() as i32 - 1).max(0)
        + 2 * pad_x;
    let (x, y) = if let Some(rect) = chosen {
        if pick.whole.get() {
            (
                (width - capsule_w) / 2,
                height - capsule_h - (24. * scale).round() as i32,
            )
        } else {
            let r = points_pixels(rect, scale, (width, height));
            let below = r.bottom + (8. * scale).round() as i32;
            let y = if below + capsule_h > height {
                (r.bottom - capsule_h - (8. * scale).round() as i32).max(0)
            } else {
                below
            };
            (r.right - capsule_w, y)
        }
    } else {
        ((width - capsule_w) / 2, (24. * scale).round() as i32)
    };
    let x = x.clamp(0, (width - capsule_w).max(0));
    let y = y.clamp(0, (height - capsule_h).max(0));
    let rect = RECT {
        left: x,
        top: y,
        right: x + capsule_w,
        bottom: y + capsule_h,
    };
    let mut spans = Vec::with_capacity(labels.len());
    let mut at = x + pad_x;
    for (i, text) in labels.into_iter().enumerate() {
        let w = spans_w[i];
        let action = chosen.is_some().then_some(i);
        spans.push(LabelSpan {
            text,
            rect: RECT {
                left: at,
                top: y,
                right: at + w,
                bottom: y + capsule_h,
            },
            action,
        });
        at += w + gap;
    }
    CapsuleLayout { rect, spans }
}

/// The capsule labels' DPI-scaled font.
fn text_font(tokens: &pm_design::Tokens, scale: f64) -> HFONT {
    unsafe {
        CreateFontW(
            -(f64::from(tokens.typography.label) * scale).round().max(1.) as i32,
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
            ANTIALIASED_QUALITY,
            DEFAULT_PITCH.0 as u32 | FF_SWISS.0 as u32,
            w!("Segoe UI"),
        )
    }
}

/// Draws the capsule labels through GDI into a white-on-black mask, then
/// uses that coverage to blend the token ink into the premultiplied pixels.
fn paint_capsule_text(
    px: &mut [u8],
    width: i32,
    height: i32,
    layout: &CapsuleLayout,
    pick: &Pick,
) {
    let (w, h) = (
        layout.rect.right - layout.rect.left,
        layout.rect.bottom - layout.rect.top,
    );
    if w <= 0 || h <= 0 {
        return;
    }
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(
            Some(dc),
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        )
        .unwrap_or_default();
        if dib.is_invalid() || bits.is_null() {
            let _ = DeleteDC(dc);
            return;
        }
        let old_bmp = SelectObject(dc, HGDIOBJ(dib.0));
        let len = (w * h * 4) as usize;
        std::slice::from_raw_parts_mut(bits as *mut u8, len).fill(0);
        let font = text_font(&pick.tokens, pick.scale);
        let old_font = SelectObject(dc, HGDIOBJ(font.0));
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0x00FF_FFFF));
        for span in &layout.spans {
            let mut text: Vec<u16> = span.text.encode_utf16().collect();
            let mut at = RECT {
                left: span.rect.left - layout.rect.left,
                top: span.rect.top - layout.rect.top,
                right: span.rect.right - layout.rect.left,
                bottom: span.rect.bottom - layout.rect.top,
            };
            DrawTextW(
                dc,
                &mut text,
                &mut at,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }
        let _ = GdiFlush();
        let mask = std::slice::from_raw_parts(bits as *const u8, len);
        let frozen = pick.frozen.borrow().is_some();
        for span in &layout.spans {
            let ink = if span.action == Some(ATTACH) && !frozen {
                rgb(pick.tokens.colors.muted)
            } else {
                rgb(pick.tokens.colors.text)
            };
            let x0 = (span.rect.left - layout.rect.left).clamp(0, w);
            let x1 = (span.rect.right - layout.rect.left).clamp(0, w);
            let y0 = (span.rect.top - layout.rect.top).clamp(0, h);
            let y1 = (span.rect.bottom - layout.rect.top).clamp(0, h);
            for y in y0..y1 {
                for x in x0..x1 {
                    let m = ((y * w + x) * 4) as usize;
                    let coverage = mask[m].max(mask[m + 1]).max(mask[m + 2]) as f64 / 255.;
                    if coverage > 0. {
                        let (gx, gy) = (layout.rect.left + x, layout.rect.top + y);
                        if gx >= 0 && gx < width && gy >= 0 && gy < height {
                            blend_pixel(px, ((gy * width + gx) * 4) as usize, ink, coverage);
                        }
                    }
                }
            }
        }
        SelectObject(dc, old_font);
        SelectObject(dc, old_bmp);
        let _ = DeleteObject(HGDIOBJ(font.0));
        let _ = DeleteObject(HGDIOBJ(dib.0));
        let _ = DeleteDC(dc);
    }
}

/// Paints the overlay's per-pixel alpha: dim outside, the cached frozen
/// picture and pen inside the selected box, and the hint or action capsule on
/// top. `false` means the overlay could not be updated.
fn try_repaint(pick: &Pick) -> bool {
    let hwnd = pick.overlay.get();
    unsafe {
        let mut rc = RECT::default();
        if GetClientRect(hwnd, &mut rc).is_err() {
            return false;
        }
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        if w <= 0 || h <= 0 {
            return false;
        }
        let screen = GetDC(None);
        if screen.is_invalid() {
            return false;
        }
        let dc = CreateCompatibleDC(Some(screen));
        if dc.is_invalid() {
            let _ = ReleaseDC(None, screen);
            return false;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(
            Some(dc),
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        )
        .unwrap_or_default();
        if dib.is_invalid() || bits.is_null() {
            if !dib.is_invalid() {
                let _ = DeleteObject(dib.into());
            }
            let _ = DeleteDC(dc);
            let _ = ReleaseDC(None, screen);
            return false;
        }
        let old = SelectObject(dc, dib.into());
        let len = (w * h * 4) as usize;
        let px = std::slice::from_raw_parts_mut(bits as *mut u8, len);
        // Black at 35%, already premultiplied. No pixel is ever alpha-zero,
        // so the layered window has no invisible mouse holes.
        for chunk in px.chunks_exact_mut(4) {
            chunk[0] = 0;
            chunk[1] = 0;
            chunk[2] = 0;
            chunk[3] = 90;
        }

        let client = (w, h);
        let chosen = pick.chosen.get();
        let selected = chosen.map(|rect| points_pixels(rect, pick.scale, client)).or_else(|| {
            pick.down.get().then(|| {
                drag_box(
                    (pick.start.get().x, pick.start.get().y),
                    (pick.end.get().x, pick.end.get().y),
                    client,
                    pick.scale,
                )
                .0
            })
        });
        if let Some(r) = selected {
            for y in r.top.max(0)..r.bottom.min(h) {
                for x in r.left.max(0)..r.right.min(w) {
                    let i = ((y * w + x) * 4) as usize;
                    px[i] = 0;
                    px[i + 1] = 0;
                    px[i + 2] = 0;
                    px[i + 3] = 1;
                }
            }
            if chosen.is_some() {
                let preview = pick.preview.borrow();
                if let Some(preview) = preview.as_ref() {
                    let rows = (r.bottom - r.top).max(0) as u32;
                    let cols = (r.right - r.left).max(0) as u32;
                    if preview.width == cols && preview.height == rows {
                        let row_bytes = cols as usize * 4;
                        for row in 0..rows {
                            let y = r.top + row as i32;
                            if y < 0 || y >= h {
                                continue;
                            }
                            let source = row as usize * row_bytes;
                            let target = ((y * w + r.left) * 4) as usize;
                            px[target..target + row_bytes]
                                .copy_from_slice(&preview.bgra[source..source + row_bytes]);
                        }
                    }
                }
                drop(preview);
                let strokes = pick.strokes.borrow();
                paint_strokes(px, w, h, r, &strokes, pick.scale);
            }
            if !pick.whole.get() && r.right > r.left && r.bottom > r.top {
                for x in r.left.max(0)..r.right.min(w) {
                    for y in [r.top, r.bottom - 1] {
                        if y >= 0 && y < h {
                            blend_pixel(px, ((y * w + x) * 4) as usize, [255, 255, 255], 0.9);
                        }
                    }
                }
                for y in r.top.max(0)..r.bottom.min(h) {
                    for x in [r.left, r.right - 1] {
                        if x >= 0 && x < w {
                            blend_pixel(px, ((y * w + x) * 4) as usize, [255, 255, 255], 0.9);
                        }
                    }
                }
            }
        }

        let labels: Vec<&'static str> = if chosen.is_some() {
            vec!["Undo", "Clear", "Cancel", "Attach"]
        } else {
            vec!["Click to capture the window, or drag over part of it"]
        };
        let widths = measure_labels(&labels, &pick.tokens, pick.scale);
        let layout = capsule_layout(pick, w, h, &widths);
        pick.capsule.set(layout.rect);
        *pick.buttons.borrow_mut() = layout
            .spans
            .iter()
            .filter_map(|span| span.action.map(|action| (span.rect, action)))
            .collect();
        let radius = (f64::from(pick.tokens.metrics.capsule_radius) * pick.scale)
            .min((layout.rect.bottom - layout.rect.top) as f64 / 2.);
        paint_rounded(
            px,
            w,
            h,
            layout.rect,
            radius,
            rgb(pick.tokens.colors.floating),
            0.94,
        );
        if let Some(hover) = pick.hover.get()
            && let Some(span) = layout.spans.iter().find(|span| span.action == Some(hover))
        {
            let inset_pt = 3.;
            let inset = (inset_pt * pick.scale).round().max(1.) as i32;
            let inner = RECT {
                left: span.rect.left + inset,
                top: span.rect.top + inset,
                right: span.rect.right - inset,
                bottom: span.rect.bottom - inset,
            };
            let inner_radius = f64::from(pick.tokens.radius.nested(
                (radius / pick.scale) as f32,
                (f64::from(inset) / pick.scale) as f32,
            )) * pick.scale;
            paint_rounded(
                px,
                w,
                h,
                inner,
                inner_radius,
                rgb(pick.tokens.colors.hover),
                1.,
            );
        }
        paint_capsule_text(px, w, h, &layout, pick);

        let mut origin = POINT::default();
        let positioned = ClientToScreen(hwnd, &mut origin).as_bool();
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let updated = UpdateLayeredWindow(
            hwnd,
            Some(screen),
            Some(&origin),
            Some(&SIZE { cx: w, cy: h }),
            Some(dc),
            Some(&POINT::default()),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )
        .is_ok();
        let _ = SelectObject(dc, old);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(dc);
        let _ = ReleaseDC(None, screen);
        positioned && updated
    }
}

/// Repaints the overlay. If the platform cannot show it, the pick fails after
/// the overlay is torn down rather than remaining invisible over the editor.
fn repaint(pick: &Pick) {
    if !try_repaint(pick) && !pick.overlay.get().is_invalid() && !pick.done.get() {
        finish(
            pick,
            Picked::Failed(
                "Powermove couldn't draw its capture overlay. Try Capture Window again.".to_owned(),
            ),
        );
    }
}

/// Removes the active-pick entry only when it is this pick, without holding
/// the thread-local borrow across any windowing call.
fn take_active(pick: &Pick) -> Option<Rc<Pick>> {
    PICKING.with(|active| {
        let mut active = active.borrow_mut();
        if active
            .as_ref()
            .is_some_and(|current| std::ptr::eq(Rc::as_ptr(current), pick))
        {
            active.take()
        } else {
            None
        }
    })
}

/// Answers once and tears the overlay down. Its user-data `Rc` is balanced
/// by `WM_NCDESTROY`, which `DestroyWindow` runs synchronously here.
fn finish(pick: &Pick, picked: Picked) {
    if pick.done.replace(true) {
        return;
    }
    let active = take_active(pick);
    let hwnd = pick.overlay.replace(HWND::default());
    if !hwnd.is_invalid() {
        unsafe {
            if DestroyWindow(hwnd).is_err() {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
    }
    let _ = pick.tx.try_send(picked);
    // The editor takes the keyboard back (the overlay was the active one).
    unsafe {
        let _ = SetForegroundWindow(pick.owner);
    }
    drop(active);
}

/// Whether a physical client point is inside `rect`.
fn rect_has(rect: RECT, pt: POINT) -> bool {
    pt.x >= rect.left && pt.x < rect.right && pt.y >= rect.top && pt.y < rect.bottom
}

/// The capsule action at a physical client point once markup is on.
fn hit_action(pick: &Pick, pt: POINT) -> Option<usize> {
    pick.buttons
        .borrow()
        .iter()
        .copied()
        .find(|(r, _)| rect_has(*r, pt))
        .map(|(_, action)| action)
        .filter(|_| pick.chosen.get().is_some())
}

/// Whether a content point is inside the chosen area.
fn in_chosen(pick: &Pick, at: (f64, f64)) -> bool {
    let Some((x, y, w, h)) = pick.chosen.get() else {
        return false;
    };
    at.0 >= x && at.0 <= x + w && at.1 >= y && at.1 <= y + h
}

/// Removes the last stroke; whether there was one.
fn undo_stroke(strokes: &mut Vec<Vec<(f64, f64)>>) -> bool {
    strokes.pop().is_some()
}

/// Clears every stroke; whether anything was cleared.
fn clear_strokes(strokes: &mut Vec<Vec<(f64, f64)>>) -> bool {
    let had = !strokes.is_empty();
    strokes.clear();
    had
}

/// Attaches the frozen picture with the strokes burned in, once the picture
/// has been frozen. Before then Return and Attach wait quietly.
fn attach(pick: &Pick) {
    let (Some(rect), Some(mut image)) = (pick.chosen.get(), pick.frozen.borrow().clone()) else {
        return;
    };
    let x_scale = f64::from(image.width) / rect.2;
    let y_scale = f64::from(image.height) / rect.3;
    let strokes: Vec<Vec<(f64, f64)>> = pick
        .strokes
        .borrow()
        .iter()
        .filter(|stroke| !stroke.is_empty())
        .map(|stroke| {
            stroke
                .iter()
                .map(|p| ((p.0 - rect.0) * x_scale, (p.1 - rect.1) * y_scale))
                .collect()
        })
        .collect();
    let marked = !strokes.is_empty();
    if marked {
        let radius = (PEN_WIDTH / 2. * image.scale).max(1.);
        burn_strokes(&mut image, &strokes, radius);
    }
    finish(
        pick,
        Picked::Attached(Selection {
            rect,
            whole: pick.whole.get(),
            image,
            marked,
        }),
    );
}

/// Runs one capsule action hit in the overlay.
fn action(pick: &Pick, index: usize) {
    match index {
        UNDO => {
            let changed = undo_stroke(&mut pick.strokes.borrow_mut());
            if changed {
                repaint(pick);
            }
        }
        CLEAR => {
            let changed = clear_strokes(&mut pick.strokes.borrow_mut());
            if changed {
                repaint(pick);
            }
        }
        CANCEL => finish(pick, Picked::Cancelled),
        ATTACH => attach(pick),
        _ => {}
    }
}

/// The area is chosen: tell the caller at once, then wait for `freeze` to
/// hand back the picture read at that same moment.
fn choose(pick: &Pick) {
    if pick.chosen.get().is_some() {
        return;
    }
    let client = pick.client.get();
    let (rect, whole) = chosen_area(
        (pick.start.get().x, pick.start.get().y),
        (pick.end.get().x, pick.end.get().y),
        client,
        pick.scale,
    );
    pick.chosen.set(Some(rect));
    pick.whole.set(whole);
    let _ = pick.tx.try_send(Picked::Chosen { rect, whole });
    repaint(pick);
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Pick;
    if raw.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    if msg == WM_NCDESTROY {
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        // Balance the Rc leaked into GWLP_USERDATA. If the owner died first,
        // this is also the pick's cancellation answer.
        let pick = unsafe { Rc::from_raw(raw) };
        if !pick.done.replace(true) {
            let active = take_active(&pick);
            let _ = pick.tx.try_send(Picked::Cancelled);
            drop(active);
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // Keep the pick alive across reentrant windowing calls (ReleaseCapture,
    // DestroyWindow and the messages they synchronously send). The user-data
    // strong count still owns `raw` here; this temporary count is the guard.
    unsafe { Rc::increment_strong_count(raw) };
    let guard = unsafe { Rc::from_raw(raw) };
    let pick = guard.as_ref();
    match msg {
        WM_LBUTTONDOWN => {
            let pt = mouse_point(lparam);
            if let Some(index) = hit_action(pick, pt) {
                action(pick, index);
                return LRESULT(0);
            }
            if pick.chosen.get().is_some() && rect_has(pick.capsule.get(), pt) {
                return LRESULT(0);
            }
            pick.down.set(true);
            let at = (pt.x as f64 / pick.scale, pt.y as f64 / pick.scale);
            if pick.chosen.get().is_some() {
                let ink = in_chosen(pick, at);
                pick.inking.set(ink);
                if ink {
                    pick.strokes.borrow_mut().push(vec![at]);
                }
            } else {
                pick.inking.set(false);
                pick.start.set(pt);
                pick.end.set(pt);
            }
            let _ = unsafe { SetCapture(hwnd) };
            repaint(pick);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let pt = mouse_point(lparam);
            if pick.down.get() {
                if pick.chosen.get().is_some() {
                    if pick.inking.get() {
                        let at = (pt.x as f64 / pick.scale, pt.y as f64 / pick.scale);
                        let mut strokes = pick.strokes.borrow_mut();
                        if let Some(stroke) = strokes.last_mut() {
                            stroke.push(at);
                        }
                        drop(strokes);
                    }
                } else {
                    pick.end.set(pt);
                }
                repaint(pick);
            } else {
                let hover = hit_action(pick, pt);
                if hover != pick.hover.get() {
                    pick.hover.set(hover);
                    repaint(pick);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let pt = mouse_point(lparam);
            let _ = unsafe { ReleaseCapture() };
            if pick.chosen.get().is_some() {
                if pick.down.get() && pick.inking.get() {
                    let at = (pt.x as f64 / pick.scale, pt.y as f64 / pick.scale);
                    let mut strokes = pick.strokes.borrow_mut();
                    if let Some(stroke) = strokes.last_mut() {
                        stroke.push(at);
                    }
                    drop(strokes);
                    repaint(pick);
                }
            } else if pick.down.get() {
                pick.end.set(pt);
                choose(pick);
            }
            pick.down.set(false);
            pick.inking.set(false);
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => {
            finish(pick, Picked::Cancelled);
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 == VK_RETURN.0 as usize => {
            attach(pick);
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 == VK_Z.0 as usize => {
            let undo = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0
                && undo_stroke(&mut pick.strokes.borrow_mut());
            if undo {
                repaint(pick);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let _ = unsafe { SetCursor(Some(LoadCursorW(None, IDC_CROSS).unwrap_or_default())) };
            LRESULT(1)
        }
        WM_CLOSE => {
            finish(pick, Picked::Cancelled);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Cancels the pick in progress; whether there was one.
pub fn cancel() -> bool {
    let Some(pick) = PICKING.with(|p| p.borrow().clone()) else {
        return false;
    };
    finish(&pick, Picked::Cancelled);
    true
}

/// Whether `answers` is the active pick's own answer channel over `window`.
fn own_answers(
    pick: &Pick,
    window: &NativeWindow,
    answers: &async_channel::Receiver<Picked>,
) -> bool {
    pick.owner == window.0
        && pick
            .answers
            .upgrade()
            .is_some_and(|receiver| receiver.same_channel(answers))
}

/// Cancels the pick over `window`, if one is in progress there.
pub fn cancel_over(window: &NativeWindow) -> bool {
    let Some(pick) = PICKING.with(|p| p.borrow().clone()) else {
        return false;
    };
    if pick.owner != window.0 {
        return false;
    }
    finish(&pick, Picked::Cancelled);
    true
}

/// Cancels the pick over `window` only when it is the one answering on
/// `answers`, so a stale caller cannot cancel its replacement.
pub fn cancel_for(window: &NativeWindow, answers: &async_channel::Receiver<Picked>) -> bool {
    let Some(pick) = PICKING.with(|p| p.borrow().clone()) else {
        return false;
    };
    if !own_answers(&pick, window, answers) {
        return false;
    }
    finish(&pick, Picked::Cancelled);
    true
}

/// Freezes the active pick over `window` with the physical GPUI frame read
/// when its area was chosen. A stale pick's receiver or another owner is
/// refused, so a late frame can never land in a replacement pick.
pub fn freeze(
    window: &NativeWindow,
    answers: &async_channel::Receiver<Picked>,
    frame: Result<image::RgbaImage, String>,
) {
    let Some(pick) = PICKING.with(|p| p.borrow().clone()) else {
        return;
    };
    if pick.done.get() || pick.chosen.get().is_none() || !own_answers(&pick, window, answers) {
        return;
    }
    let rect = pick.chosen.get().unwrap();
    let frame = frame.and_then(|frame| freeze_frame(frame, rect, pick.scale));
    let frame = frame.and_then(|frozen| {
        let pixels = points_pixels(rect, pick.scale, pick.client.get());
        let width = (pixels.right - pixels.left).max(0) as u32;
        let height = (pixels.bottom - pixels.top).max(0) as u32;
        freeze_preview(&frozen, width, height)
            .map(|preview| (frozen, preview))
            .ok_or_else(unreadable)
    });
    match frame {
        Ok((frozen, preview)) => {
            *pick.preview.borrow_mut() = Some(preview);
            *pick.frozen.borrow_mut() = Some(frozen);
            repaint(&pick);
        }
        Err(message) => finish(&pick, Picked::Failed(message)),
    }
}

/// Starts a pick over `window`'s content; the receiver gets `Chosen`, then
/// the answer. A pick already in progress is cancelled first.
pub fn pick(window: &NativeWindow, tokens: &pm_design::Tokens) -> async_channel::Receiver<Picked> {
    let (tx, rx) = async_channel::bounded(2);
    unsafe {
        let mut rc = RECT::default();
        if GetClientRect(window.0, &mut rc).is_err() || rc.right <= 0 || rc.bottom <= 0 {
            let _ = tx.try_send(Picked::Cancelled);
            return rx;
        }
        cancel();
        let class = w!("PMRegionPick");
        let hinstance = HINSTANCE(
            GetWindowLongPtrW(window.0, GWLP_HINSTANCE) as *mut core::ffi::c_void,
        );
        let mut wc = WNDCLASSW::default();
        let registered = GetClassInfoW(Some(hinstance), class, &mut wc).is_ok()
            || {
                wc = WNDCLASSW {
                    lpfnWndProc: Some(wnd_proc),
                    hInstance: hinstance,
                    lpszClassName: class,
                    hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
                    ..Default::default()
                };
                RegisterClassW(&wc) != 0
            };
        if !registered {
            let _ = tx.try_send(Picked::Cancelled);
            return rx;
        }
        let mut origin = POINT::default();
        let _ = ClientToScreen(window.0, &mut origin);
        let (width, height) = (rc.right - rc.left, rc.bottom - rc.top);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            class,
            w!(""),
            WS_POPUP | WS_VISIBLE,
            origin.x,
            origin.y,
            width,
            height,
            Some(window.0),
            None,
            Some(hinstance),
            None,
        )
        .unwrap_or_default();
        if hwnd.is_invalid() {
            let _ = tx.try_send(Picked::Cancelled);
            return rx;
        }
        let pick = Rc::new(Pick {
            tx,
            answers: rx.downgrade(),
            tokens: tokens.clone(),
            start: Cell::new(POINT::default()),
            end: Cell::new(POINT::default()),
            down: Cell::new(false),
            inking: Cell::new(false),
            hover: Cell::new(None),
            chosen: Cell::new(None),
            whole: Cell::new(false),
            frozen: RefCell::new(None),
            preview: RefCell::new(None),
            strokes: RefCell::new(Vec::new()),
            done: Cell::new(false),
            overlay: Cell::new(hwnd),
            owner: window.0,
            scale: (GetDpiForWindow(window.0) as f64 / 96.).max(0.1),
            client: Cell::new((width, height)),
            capsule: Cell::new(RECT::default()),
            buttons: RefCell::new(Vec::new()),
        });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::into_raw(pick.clone()) as isize);
        PICKING.with(|p| *p.borrow_mut() = Some(pick.clone()));
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        repaint(&pick);
        rx
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_pick_drag_normalizes_reversed_and_clips_to_the_client() {
        let (_, rect) = drag_box((180, 80), (20, 10), (200, 100), 1.);
        assert_eq!(rect, (20., 10., 160., 70.));
        let (_, clipped) = drag_box((-20, 10), (250, 90), (200, 100), 1.);
        assert_eq!(clipped, (0., 10., 200., 80.));
    }

    #[test]
    fn region_pick_geometry_honours_dpi_and_a_click_is_the_whole_window() {
        let (_, rect) = drag_box((15, 15), (165, 90), (300, 150), 1.5);
        assert_eq!(rect, (10., 10., 100., 50.), "150% DPI physical to points");
        let (whole_rect, whole) = chosen_area((45, 45), (45, 45), (300, 150), 1.5);
        assert!(whole);
        assert_eq!(whole_rect, (0., 0., 200., 100.));
        let (tiny_rect, tiny_whole) = chosen_area((15, 15), (17, 17), (300, 150), 1.5);
        assert!(tiny_whole);
        assert_eq!(tiny_rect, (0., 0., 200., 100.));
    }

    #[test]
    fn region_pick_crop_keeps_its_origin_and_resize_preserves_aspect() {
        let (w, h) = (8u32, 4u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let at = ((y * w + x) * 4) as usize;
                rgba[at..at + 4].copy_from_slice(&[x as u8, y as u8, 7, 255]);
            }
        }
        let frame = image::RgbaImage::from_raw(w, h, rgba).unwrap();
        let frozen = freeze_frame(frame, (2., 1., 3., 2.), 1.).unwrap();
        assert_eq!((frozen.width, frozen.height), (3, 2));
        assert_eq!(frozen.rgba[0..4], [2, 1, 7, 255], "the crop starts at its origin");
        assert_eq!(frozen.scale, 1.);

        let frame = image::RgbaImage::from_raw(4096, 1024, vec![128u8; 4096 * 1024 * 4]).unwrap();
        let frozen = freeze_frame(frame, (0., 0., 4096., 1024.), 1.).unwrap();
        assert_eq!((frozen.width, frozen.height), (2048, 512));
        assert_eq!(frozen.scale, 0.5);
    }

    #[test]
    fn region_pick_markup_burns_red_and_leaves_neighbours_untouched() {
        let (w, h) = (20u32, 10u32);
        let mut image = Frozen {
            width: w,
            height: h,
            rgba: vec![0u8; (w * h * 4) as usize],
            scale: 1.,
        };
        for px in image.rgba.chunks_exact_mut(4) {
            px.copy_from_slice(&[20, 30, 40, 255]);
        }
        burn_strokes(&mut image, &[vec![(2., 5.), (30., 5.)]], 1.5);
        let at = |x: u32, y: u32| {
            let i = ((y * w + x) * 4) as usize;
            [image.rgba[i], image.rgba[i + 1], image.rgba[i + 2], image.rgba[i + 3]]
        };
        let [r, g, b] = PEN_RGB;
        assert_eq!(at(10, 5), [r, g, b, 255], "on the line: the pen");
        assert_eq!(at(19, 5), [r, g, b, 255], "to the picture's edge");
        assert_eq!(at(10, 0), [20, 30, 40, 255], "far off it: untouched");
        assert_eq!(at(0, 9), [20, 30, 40, 255]);
    }

    #[test]
    fn region_pick_undo_and_clear_only_remove_markup() {
        let mut strokes = vec![vec![(1., 1.), (2., 2.)], vec![(3., 3.)]];
        assert!(undo_stroke(&mut strokes));
        assert_eq!(strokes, vec![vec![(1., 1.), (2., 2.)]]);
        assert!(clear_strokes(&mut strokes));
        assert!(strokes.is_empty());
        assert!(!undo_stroke(&mut strokes));
        assert!(!clear_strokes(&mut strokes));
    }

    #[test]
    fn region_pick_choice_arrives_before_attach() {
        let (tx, rx) = async_channel::bounded(2);
        let pick = Pick {
            tx,
            answers: rx.downgrade(),
            tokens: pm_design::Tokens::new(
                pm_design::Scheme::Light,
                pm_design::Accessibility::default(),
            ),
            start: Cell::new(POINT { x: 10, y: 10 }),
            end: Cell::new(POINT { x: 40, y: 30 }),
            down: Cell::new(false),
            inking: Cell::new(false),
            hover: Cell::new(None),
            chosen: Cell::new(None),
            whole: Cell::new(false),
            frozen: RefCell::new(None),
            preview: RefCell::new(None),
            strokes: RefCell::new(vec![vec![(12., 12.), (20., 12.)]]),
            done: Cell::new(false),
            overlay: Cell::new(HWND::default()),
            owner: HWND::default(),
            scale: 1.,
            client: Cell::new((100, 80)),
            capsule: Cell::new(RECT::default()),
            buttons: RefCell::new(Vec::new()),
        };
        choose(&pick);
        assert_eq!(
            rx.try_recv(),
            Ok(Picked::Chosen {
                rect: (10., 10., 30., 20.),
                whole: false,
            }),
            "the choice is sent before markup"
        );
        assert!(rx.try_recv().is_err(), "Attach waits for the frozen picture");
        *pick.frozen.borrow_mut() = Some(Frozen {
            width: 30,
            height: 20,
            rgba: vec![255; 30 * 20 * 4],
            scale: 1.,
        });
        attach(&pick);
        let Ok(Picked::Attached(selection)) = rx.try_recv() else {
            panic!("the attachment follows the choice")
        };
        assert_eq!(selection.rect, (10., 10., 30., 20.));
        assert!(selection.marked);
        assert!(rx.try_recv().is_err(), "one final answer only");
    }
}
