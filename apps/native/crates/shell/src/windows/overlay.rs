//! The canvas and timeline overlays the engine drives while playing: the
//! playhead with its motion trail and marks, the skimmer with its timecode
//! chip, the gizmo (handles, keyline, anchor, rotation knob, axis arrows)
//! and the frame outline around the presented picture. On macOS these are
//! native layers; here they're one state block the GPUI view paints from a
//! `canvas()` element layered over the scene, under the toolbar and sheets.
//! All positions are window points, y down; colors are 0xRRGGBB (a leading
//! alpha byte in a stored colour is honoured).
use gpui::{
    canvas, linear_color_stop, linear_gradient, point, px, rgb, size, Bounds, ColorExt, Corners,
    Edges, Font, FontFeatures, FontWeight, PaintQuad, ParentElement, PathBuilder, Pixels, Rgba,
    Styled, TextAlign, TextRun,
};
use pm_design::Tokens;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use crate::Host;

#[derive(Default)]
pub struct Overlay {
    /// The playhead: accent hairline, pin and panel-coloured halo, plus the
    /// time-mark dots/labels from the graph editor.
    pub playhead: Option<Playhead>,
    /// The playhead's motion trail while moving.
    pub trail: Option<Trail>,
    /// Timeline time-mark dots (x, y, color) with optional (baseline, text)
    /// labels, in window points.
    pub marks: Vec<(f32, f32, u32, Option<(f32, String)>)>,
    /// The skimmer hairline and timecode chip while hovering the ruler.
    pub skimmer: Option<Skimmer>,
    /// The timeline's live time in the slot its header keeps for it.
    pub timecode: Option<Timecode>,
    /// Gizmo look/draw-list pairs in viewer-view points (y down).
    pub gizmo: Option<Vec<(Look, Vec<Draw>)>>,
    /// The frame outline: (color, width) drawn just outside the picture.
    pub frame: Option<(u32, f32)>,
}

pub struct Playhead {
    /// Hairline rect (x, top, width, height).
    pub line: [f32; 4],
    /// The pin's bounding box (x, top, w, h); pentagon like v1.
    pub pin: [f32; 4],
    pub color: u32,
    /// The halo behind the head: (color, alpha) — a soft seam of canvas
    /// colour either side of the line.
    pub halo: (u32, f32),
}

pub struct Trail {
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
    pub color: u32,
    /// Whole-trail fade while playing; 1 while paused and scrubbing.
    pub alpha: f32,
    pub reversed: bool,
}

pub struct Skimmer {
    /// Hairline (x, top, width, height).
    pub line: [f32; 4],
    /// Chip top-left (x, y); the painter sizes it to the measured text.
    pub chip: (f32, f32),
    pub chip_r: f32,
    pub chip_bg: u32,
    pub chip_border: u32,
    pub code: String,
    /// Chip border width and the text gap inside it.
    pub border: f32,
    pub gap: f32,
    pub text_size: f32,
    pub ink: u32,
}

/// The timeline header's time, as the macOS feed's timecode layer: tabular
/// figures in the timecode font, left-aligned in a box the width of
/// `00:00:00:00`, on a clear ground. The playback feed places it every tick.
#[derive(Clone, Debug, PartialEq)]
pub struct Timecode {
    /// The box (x, top, w, h), window points; the text sits centred in its height.
    pub rect: [f32; 4],
    pub code: String,
    pub text_size: f32,
    pub weight: f32,
    pub ink: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub fill: Option<[f32; 4]>,
    pub stroke: Option<[f32; 4]>,
    pub width: f32,
}

pub enum Draw {
    /// Rounded-full rect (x, top, w, h) — the handle squares/circles.
    Rounded([f32; 4]),
    /// Stroke segment (x0, y0, x1, y1).
    Line([f32; 4]),
    /// Filled triangle (x0, y0, x1, y1, x2, y2) — the axis arrow heads.
    Triangle([f32; 6]),
}

/// A stored colour: 0xRRGGBB is opaque; a leading byte is alpha when set.
fn color(c: u32) -> Rgba {
    let a = (c >> 24) & 0xff;
    rgb(c).opacity(if a == 0 { 1. } else { a as f32 / 255. })
}
fn rgba_f(c: [f32; 4]) -> Rgba {
    rgb(((c[0].clamp(0., 1.) * 255.) as u32) << 16
        | ((c[1].clamp(0., 1.) * 255.) as u32) << 8
        | (c[2].clamp(0., 1.) * 255.) as u32)
    .opacity(c[3].clamp(0., 1.))
}

fn bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(x), px(y)), size(px(w.max(0.)), px(h.max(0.))))
}

/// The pin pentagon (v1's 11 pt pin: shoulders at six elevenths, then a
/// point resting on the ruler's foot).
fn pin_path(x: f32, top: f32, w: f32, h: f32) -> Option<gpui::Path<Pixels>> {
    let mut b = PathBuilder::fill();
    b.move_to(point(px(x), px(top)));
    b.line_to(point(px(x + w), px(top)));
    b.line_to(point(px(x + w), px(top + h * (6. / 11.))));
    b.line_to(point(px(x + w / 2.), px(top + h)));
    b.line_to(point(px(x), px(top + h * (6. / 11.))));
    b.close();
    b.build().ok()
}

/// The overlay element: reads `host.overlay` at paint time, paints over the
/// whole window under the chrome and sheets the caller adds after it.
pub fn element(host: Rc<RefCell<Host>>, tokens: Tokens) -> impl gpui::Element {
    gpui::div()
        .absolute()
        .size_full()
        .child(
            canvas(
                move |_, _, _| (),
                move |_, _, window, cx| paint(&host, tokens, window, cx),
            )
            .size_full(),
        )
}

fn text(
    s: &str,
    size: f32,
    c: Rgba,
    at: (f32, f32),
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) {
    let line = window.text_system().shape_line(
        s.to_owned().into(),
        px(size),
        &[TextRun {
            len: s.len(),
            font: window.text_style().font(),
            color: gpui::rgb_to_hsla(c),
            ..Default::default()
        }],
    );
    let _ = line.paint(
        point(px(at.0), px(at.1)),
        px(size * 1.35),
        TextAlign::Left,
        None,
        window,
        cx,
    );
}

fn paint(
    host: &Rc<RefCell<Host>>,
    tokens: Tokens,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) {
    let (overlay, viewer, image_size) = {
        let h = host.borrow();
        let scale = window.scale_factor();
        let image = if let Some(gpu) = h.presented_gpu.borrow().as_ref() {
            Some((
                gpu.size.width.0 as f32 / scale,
                gpu.size.height.0 as f32 / scale,
            ))
        } else {
            h.presented_frame.borrow().as_ref().map(|f| {
                let size = f.size(0);
                (size.width.0 as f32 / scale, size.height.0 as f32 / scale)
            })
        };
        (h.overlay.clone(), h.viewer_rect.get(), image)
    };
    let o = overlay.borrow();

    // The frame outline sits just outside the composition frame.
    if let (Some((c, w)), Some(r), Some((iw, ih))) = (o.frame, viewer, image_size) {
        if iw > 0. && ih > 0. {
            let scale = (r.w / iw).min(r.h / ih);
            let (pw, ph) = (iw * scale, ih * scale);
            window.paint_quad(
                PaintQuad::new(bounds(
                    (r.x + (r.w - pw) / 2. - w) as f32,
                    (r.y + (r.h - ph) / 2. - w) as f32,
                    (pw + 2. * w) as f32,
                    (ph + 2. * w) as f32,
                ))
                .border_widths(Edges::all(px(w)))
                .border_color(color(c)),
            );
        }
    }

    // The gizmo over the viewer hole.
    if let (Some(parts), Some(r)) = (&o.gizmo, viewer) {
        let (ox, oy) = (r.x as f32, r.y as f32);
        for (look, draws) in parts {
            for d in draws {
                match *d {
                    Draw::Rounded([x, y, w, h]) => {
                        let mut q = PaintQuad::new(bounds(ox + x, oy + y, w, h))
                            .corner_radii(Corners::all(px(w.min(h) / 2.)));
                        if let Some(f) = look.fill {
                            q = q.background(rgba_f(f));
                        }
                        if let Some(s) = look.stroke {
                            q = q
                                .border_widths(Edges::all(px(look.width)))
                                .border_color(rgba_f(s));
                        }
                        window.paint_quad(q);
                    }
                    Draw::Line([x0, y0, x1, y1]) => {
                        if let Some(s) = look.stroke {
                            let mut p = PathBuilder::stroke(px(look.width.max(1.)));
                            p.move_to(point(px(ox + x0), px(oy + y0)));
                            p.line_to(point(px(ox + x1), px(oy + y1)));
                            if let Ok(path) = p.build() {
                                window.paint_path(path, rgba_f(s));
                            }
                        }
                    }
                    Draw::Triangle([x0, y0, x1, y1, x2, y2]) => {
                        let mut p = PathBuilder::fill();
                        p.move_to(point(px(ox + x0), px(oy + y0)));
                        p.line_to(point(px(ox + x1), px(oy + y1)));
                        p.line_to(point(px(ox + x2), px(oy + y2)));
                        p.close();
                        if let Ok(path) = p.build() {
                            window.paint_path(
                                path,
                                look.fill.map(rgba_f).unwrap_or(rgba_f([1., 1., 1., 1.])),
                            );
                        }
                    }
                }
            }
        }
    }

    // The motion trail under the playhead.
    if let Some(t) = &o.trail {
        let shown = color(t.color).opacity(0.18 * t.alpha);
        let (a, b) = if t.reversed {
            (
                linear_color_stop(rgb(t.color).opacity(0.), 0.),
                linear_color_stop(shown, 1.),
            )
        } else {
            (
                linear_color_stop(shown, 0.),
                linear_color_stop(rgb(t.color).opacity(0.), 1.),
            )
        };
        window.paint_quad(
            PaintQuad::new(bounds(t.left, t.top, t.right - t.left, t.bottom - t.top))
                .background(linear_gradient(90., a, b)),
        );
    }

    // The playhead: halo seam, hairline, pin.
    if let Some(p) = &o.playhead {
        let (halo, alpha) = p.halo;
        if alpha > 0. {
            window.paint_quad(
                PaintQuad::new(bounds(
                    p.line[0] - 1.,
                    p.pin[1] + p.pin[3],
                    p.line[2] + 2.,
                    p.line[1] + p.line[3] - p.pin[1] - p.pin[3],
                ))
                .background(color(halo).opacity(alpha)),
            );
        }
        window.paint_quad(
            PaintQuad::new(bounds(p.line[0], p.line[1], p.line[2], p.line[3]))
                .background(color(p.color)),
        );
        if let Some(path) = pin_path(p.pin[0], p.pin[1], p.pin[2], p.pin[3]) {
            window.paint_path(path, color(p.color));
        }
    }

    // Time marks and their labels.
    let size = tokens.text_size.xs;
    for (x, y, c, label) in &o.marks {
        window.paint_quad(
            PaintQuad::new(bounds(x - 3., y - 3., 6., 6.))
                .corner_radii(Corners::all(px(3.)))
                .background(color(*c)),
        );
        if let Some((baseline, label)) = label {
            text(
                label,
                size,
                color(tokens.colors.muted),
                (x + 7., baseline - size),
                window,
                cx,
            );
        }
    }

    // The timeline's time, under the skimmer's chip.
    if let Some(t) = &o.timecode {
        let [x, top, w, h] = t.rect;
        let line = window.text_system().shape_line(
            t.code.clone().into(),
            px(t.text_size),
            &[TextRun {
                len: t.code.len(),
                font: Font {
                    family: pm_design::TEXT_FONT.into(),
                    weight: FontWeight(t.weight),
                    features: FontFeatures(Arc::new(vec![("tnum".into(), 1)])),
                    ..window.text_style().font()
                },
                color: gpui::rgb_to_hsla(color(t.ink)),
                ..Default::default()
            }],
        );
        window.with_content_mask(
            Some(gpui::ContentMask {
                bounds: bounds(x, top, w, h),
                ..Default::default()
            }),
            |window| {
                let _ = line.paint(
                    point(px(x), px(top)),
                    px(h),
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            },
        );
    }

    // The skimmer hairline and timecode chip.
    if let Some(s) = &o.skimmer {
        window.paint_quad(
            PaintQuad::new(bounds(s.line[0], s.line[1], s.line[2], s.line[3]))
                .background(color(s.ink).opacity(0.8)),
        );
        let line = window.text_system().shape_line(
            s.code.clone().into(),
            px(s.text_size),
            &[TextRun {
                len: s.code.len(),
                font: window.text_style().font(),
                color: gpui::rgb_to_hsla(color(s.ink)),
                ..Default::default()
            }],
        );
        let width = f32::from(line.width);
        let line_tall = s.text_size * 1.618;
        window.paint_quad(
            PaintQuad::new(bounds(
                s.chip.0,
                s.chip.1,
                width + s.gap + 2. * s.border,
                line_tall + 2. * s.border,
            ))
            .corner_radii(Corners::all(px(s.chip_r)))
            .background(color(s.chip_bg))
            .border_widths(Edges::all(px(s.border)))
            .border_color(color(s.chip_border)),
        );
        let _ = line.paint(
            point(
                px(s.chip.0 + s.border + s.gap / 2.),
                px(s.chip.1 + s.border + (line_tall - s.text_size) / 2.),
            ),
            px(line_tall),
            TextAlign::Left,
            None,
            window,
            cx,
        );
    }
}
