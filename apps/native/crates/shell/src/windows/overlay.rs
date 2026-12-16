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
use pm_design::{AgentGlow, Tokens, motion::Animated};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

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
    /// The same gizmo list owned through a lock, so the engine's render
    /// thread can publish it in sync with the frame it depicts.
    pub gizmo_shared: Option<Arc<std::sync::Mutex<Option<Vec<(Look, Vec<Draw>)>>>>>,
    /// The frame outline: (color, width) drawn just outside the picture.
    pub frame: Option<(u32, f32)>,
    /// The quick-ease graph's playback needle (x, top, width, height), drawn
    /// above the sheet that owns the graph.
    pub easing: Option<[f32; 4]>,
    /// The agent glow under the viewer's picture, when one is fading or on.
    pub agent_glow: Option<AgentGlowState>,
}

/// The shell-owned half of the agent glow: GPUI image, one opacity spring,
/// and the drift clock. It advances only while the viewer paints it.
pub struct AgentGlowState {
    pub image: Option<Arc<gpui::RenderImage>>,
    pub opacity: Animated,
    pub start: Instant,
    pub last: Instant,
    pub reduced: bool,
    pub glow: AgentGlow,
}

/// The immutable values one viewer paint needs after `agent_glow_frame` has
/// advanced the spring.
pub struct AgentGlowFrame {
    pub image: Arc<gpui::RenderImage>,
    pub opacity: f32,
    pub animate: bool,
    pub elapsed: f32,
    pub reduced: bool,
    pub glow: AgentGlow,
}

impl Overlay {
    /// Advance the glow to `now`. A finished fade-out drops its cached image
    /// here, so nothing polls or animates after the glow is gone.
    pub fn agent_glow_frame(&mut self, now: Instant) -> Option<AgentGlowFrame> {
        let state = self.agent_glow.as_mut()?;
        let dt = now.saturating_duration_since(state.last).as_secs_f32();
        state.last = now;
        let moving = state.opacity.step(dt);
        let opacity = state.opacity.get().clamp(0., 1.);
        if state.opacity.target[0] == 0. && !moving && opacity == 0. {
            self.agent_glow = None;
            return None;
        }
        let image = state.image.clone()?;
        let drifting = state.opacity.target[0] > 0. && opacity > 0. && !state.reduced;
        Some(AgentGlowFrame {
            image,
            opacity,
            animate: moving || drifting,
            elapsed: now.saturating_duration_since(state.start).as_secs_f32(),
            reduced: state.reduced,
            glow: state.glow,
        })
    }
}

impl Host {
    /// Set the agent glow's texture and fade target. `image` is `None` while
    /// its blob is being made; the shell keeps the fade state either way.
    pub fn set_agent_glow(
        &self,
        image: Option<Arc<gpui::RenderImage>>,
        target: f32,
        spring: pm_design::motion::Spring,
        reduced: bool,
        now: Instant,
    ) {
        if image.is_none() && target == 0. {
            let existed = self.overlay.borrow_mut().agent_glow.take().is_some();
            if existed {
                self.repaint();
            }
            return;
        }
        let glow = self.tokens.agent_glow();
        let changed = {
            let mut overlay = self.overlay.borrow_mut();
            let state = overlay.agent_glow.get_or_insert_with(|| AgentGlowState {
                image: None,
                opacity: Animated::unit(0.),
                start: now,
                last: now,
                reduced,
                glow,
            });
            let mut changed = !match (&state.image, &image) {
                (Some(old), Some(new)) => Arc::ptr_eq(old, new),
                (None, None) => true,
                _ => false,
            };
            state.image = image;
            if state.reduced != reduced {
                state.reduced = reduced;
                changed = true;
            }
            if state.glow != glow {
                state.glow = glow;
                changed = true;
            }
            if state.opacity.target[0] != target || state.opacity.spring != spring {
                let was_off = state.opacity.target[0] != 1.;
                state.opacity.to(target, spring);
                state.last = now;
                if target == 1. && was_off {
                    state.start = now;
                }
                changed = true;
            }
            changed
        };
        if changed {
            self.repaint();
        }
    }
}

/// Disjoint viewer-surround rectangles outside the picture: top and bottom
/// across the viewer, then the middle side strips. Clipping the glow to these
/// keeps a transparent picture free of its colour.
pub(crate) fn surround_strips(
    outer: crate::layout::Rect,
    inner: crate::layout::Rect,
) -> [Option<crate::layout::Rect>; 4] {
    let outer_right = outer.x + outer.w;
    let outer_bottom = outer.y + outer.h;
    let inner_left = inner.x.clamp(outer.x, outer_right);
    let inner_right = (inner.x + inner.w).clamp(outer.x, outer_right);
    let inner_top = inner.y.clamp(outer.y, outer_bottom);
    let inner_bottom = (inner.y + inner.h).clamp(outer.y, outer_bottom);
    let strip = |x, y, right, bottom| {
        (right > x && bottom > y).then_some(crate::layout::Rect {
            x,
            y,
            w: right - x,
            h: bottom - y,
        })
    };
    [
        strip(outer.x, outer.y, outer_right, inner_top),
        strip(outer.x, inner_bottom, outer_right, outer_bottom),
        strip(outer.x, inner_top, inner_left, inner_bottom),
        strip(inner_right, inner_top, outer_right, inner_bottom),
    ]
}

/// The four blob top-lefts in window points. With full motion each corner
/// follows its own slow Lissajous path inside `sway`; Reduce Motion parks it
/// exactly in its corner.
pub(crate) fn agent_glow_corners(
    rect: crate::layout::Rect,
    side: f32,
    elapsed: f32,
    glow: &AgentGlow,
    reduced: bool,
) -> [(f32, f32); 4] {
    const SIGNS: [(f32, f32); 4] = [(-1., -1.), (1., -1.), (-1., 1.), (1., 1.)];
    const PERIODS: [f32; 4] = [1.0, 1.23, 0.87, 1.41];
    let mut out = [(0., 0.); 4];
    for (index, ((sx, sy), period)) in SIGNS.into_iter().zip(PERIODS).enumerate() {
        let mut x = if sx < 0. { rect.x } else { rect.x + rect.w } - side / 2.;
        let mut y = if sy < 0. { rect.y } else { rect.y + rect.h } - side / 2.;
        if !reduced {
            let reach = side / 2. * glow.sway;
            let length = (glow.drift as f32 * period).max(0.1);
            let corner = index as f32;
            let wave = |scale: f32, phase: f32| {
                (std::f32::consts::TAU * (elapsed / (length * scale) + phase)).sin()
            };
            x += -sx * reach * wave(0.5, 0.17 * corner);
            y += -sy * reach * wave(0.37, 0.41 * corner);
        }
        out[index] = (x, y);
    }
    out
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

/// A soft black halo around a mark, as Core Animation's shadow is on macOS.
/// The GPUI painter approximates its blur with expanded translucent coats.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Halo {
    pub opacity: f32,
    pub radius: f32,
    pub offset: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub fill: Option<[f32; 4]>,
    pub stroke: Option<[f32; 4]>,
    pub width: f32,
    pub halo: Option<Halo>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Draw {
    /// Square-cornered rect (x, top, w, h).
    Rect([f32; 4]),
    /// Rounded-full rect (x, top, w, h) — the circular handles.
    Rounded([f32; 4]),
    /// Stroke segment (x0, y0, x1, y1).
    Line([f32; 4]),
    /// Filled triangle (x0, y0, x1, y1, x2, y2) — the axis arrow heads.
    Triangle([f32; 6]),
    /// A closed quadrilateral (four points): a transform handle turned with
    /// its box.
    Quad([f32; 8]),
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

/// The quick-ease needle, painted after sheets: the macOS feed's easing
/// layer sits over the graph popup while the ordinary tracks layers are
/// masked out of it. Windows paints the ordinary overlay under the sheet,
/// so only this needle needs the foreground pass.
pub fn easing_element(host: Rc<RefCell<Host>>, tokens: Tokens) -> impl gpui::Element {
    gpui::div()
        .absolute()
        .size_full()
        .child(
            canvas(
                move |_, _, _| (),
                move |_, _, window, cx| {
                    let overlay = host.borrow().overlay.clone();
                    if let Some(line) = overlay.borrow().easing {
                        window.paint_quad(
                            PaintQuad::new(bounds(line[0], line[1], line[2], line[3]))
                                .background(color(tokens.colors.accent)),
                        );
                    }
                },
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

/// A small constant-alpha stand-in for Core Animation's blurred shadow:
/// three widening coats read as a soft edge without a shadow shader.
fn halo_alpha(halo: Halo, coat: usize) -> Rgba {
    rgba_f([0., 0., 0., halo.opacity * (0.34 - coat as f32 * 0.09)])
}

fn paint_round_halo(
    window: &mut gpui::Window,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    halo: Halo,
) {
    for coat in 0..3 {
        let grow = halo.radius * (coat + 1) as f32 / 3.;
        window.paint_quad(
            PaintQuad::new(bounds(
                x - grow,
                y + halo.offset - grow,
                w + 2. * grow,
                h + 2. * grow,
            ))
            .corner_radii(Corners::all(px((w.min(h) + 2. * grow) / 2.)))
            .background(halo_alpha(halo, coat)),
        );
    }
}

fn paint_poly(
    window: &mut gpui::Window,
    points: &[(f32, f32)],
    fill: Option<Rgba>,
    stroke: Option<(Rgba, f32)>,
) {
    if points.len() < 2 {
        return;
    }
    if let Some(color) = fill {
        let mut path = PathBuilder::fill();
        path.move_to(point(px(points[0].0), px(points[0].1)));
        for &(x, y) in &points[1..] {
            path.line_to(point(px(x), px(y)));
        }
        path.close();
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    }
    if let Some((color, width)) = stroke {
        let mut path = PathBuilder::stroke(px(width.max(1.)));
        path.move_to(point(px(points[0].0), px(points[0].1)));
        for &(x, y) in &points[1..] {
            path.line_to(point(px(x), px(y)));
        }
        path.close();
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    }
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

    // The gizmo over the viewer hole. A frame-synced publisher owns the
    // shared list when one is attached; the direct list remains for simple
    // shell-owned overlays.
    let gizmo = o
        .gizmo_shared
        .as_ref()
        .and_then(|shared| shared.lock().ok()?.clone())
        .or_else(|| o.gizmo.clone());
    if let (Some(parts), Some(r)) = (gizmo.as_ref(), viewer) {
        let (ox, oy) = (r.x as f32, r.y as f32);
        for (look, draws) in parts {
            for d in draws {
                match *d {
                    Draw::Rect([x, y, w, h]) | Draw::Rounded([x, y, w, h]) => {
                        if let Some(halo) = look.halo {
                            paint_round_halo(window, ox + x, oy + y, w, h, halo);
                        }
                        let radius = if matches!(*d, Draw::Rounded(_)) {
                            w.min(h) / 2.
                        } else {
                            0.
                        };
                        let mut q = PaintQuad::new(bounds(ox + x, oy + y, w, h))
                            .corner_radii(Corners::all(px(radius)));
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
                        if let (Some(s), Some(halo)) = (look.stroke, look.halo) {
                            paint_poly(
                                window,
                                &[(ox + x0, oy + y0), (ox + x1, oy + y1)],
                                None,
                                Some((halo_alpha(halo, 1), look.width + halo.radius)),
                            );
                        }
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
                        paint_poly(
                            window,
                            &[
                                (ox + x0, oy + y0),
                                (ox + x1, oy + y1),
                                (ox + x2, oy + y2),
                            ],
                            Some(look.fill.map(rgba_f).unwrap_or(rgba_f([1., 1., 1., 1.]))),
                            None,
                        );
                    }
                    Draw::Quad([x0, y0, x1, y1, x2, y2, x3, y3]) => {
                        let points = [
                            (ox + x0, oy + y0),
                            (ox + x1, oy + y1),
                            (ox + x2, oy + y2),
                            (ox + x3, oy + y3),
                        ];
                        if let Some(halo) = look.halo {
                            paint_poly(
                                window,
                                &points,
                                Some(halo_alpha(halo, 1)),
                                look.stroke.map(|_| (halo_alpha(halo, 1), look.width + halo.radius)),
                            );
                        }
                        paint_poly(
                            window,
                            &points,
                            look.fill.map(rgba_f),
                            look.stroke.map(|s| (rgba_f(s), look.width)),
                        );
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

#[cfg(test)]
mod agent_glow_tests {
    use super::*;
    use std::time::Duration;

    fn glow() -> AgentGlow {
        Tokens::new(pm_design::Scheme::Dark, pm_design::Accessibility::default()).agent_glow()
    }

    fn one_pixel() -> Arc<gpui::RenderImage> {
        Arc::new(gpui::RenderImage::new([image::Frame::new(
            image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 0, 0, 255])),
        )]))
    }

    #[::core::prelude::v1::test]
    fn reduced_agent_glow_corners_are_exact_and_full_motion_drifts_inside_sway() {
        let rect = crate::layout::Rect {
            x: 10.,
            y: 20.,
            w: 200.,
            h: 100.,
        };
        let glow = glow();
        let side = 40.;
        let exact = agent_glow_corners(rect, side, 3.25, &glow, true);
        assert_eq!(exact, [(-10., 0.), (190., 0.), (-10., 100.), (190., 100.)]);

        let first = agent_glow_corners(rect, side, 0., &glow, false);
        let later = agent_glow_corners(rect, side, 1.7, &glow, false);
        assert_ne!(first, later);
        let reach = side / 2. * glow.sway;
        for (index, ((x, y), (base_x, base_y))) in first.iter().zip(exact).enumerate() {
            let dx = x - base_x;
            let dy = y - base_y;
            assert!(
                dx.abs() <= reach + 0.001 && dy.abs() <= reach + 0.001,
                "corner {index} escaped sway: {dx}, {dy}"
            );
        }
    }

    #[::core::prelude::v1::test]
    fn surround_strips_cover_the_surround_without_entering_the_picture() {
        let outer = crate::layout::Rect {
            x: 10.,
            y: 20.,
            w: 200.,
            h: 100.,
        };
        let inner = crate::layout::Rect {
            x: 60.,
            y: 40.,
            w: 100.,
            h: 50.,
        };
        let strips = surround_strips(outer, inner);
        assert_eq!(
            strips[0],
            Some(crate::layout::Rect {
                x: 10.,
                y: 20.,
                w: 200.,
                h: 20.
            })
        );
        assert_eq!(
            strips[1],
            Some(crate::layout::Rect {
                x: 10.,
                y: 90.,
                w: 200.,
                h: 30.
            })
        );
        assert_eq!(
            strips[2],
            Some(crate::layout::Rect {
                x: 10.,
                y: 40.,
                w: 50.,
                h: 50.
            })
        );
        assert_eq!(
            strips[3],
            Some(crate::layout::Rect {
                x: 160.,
                y: 40.,
                w: 50.,
                h: 50.
            })
        );
    }

    #[::core::prelude::v1::test]
    fn agent_glow_frame_fades_and_drops_its_cache_when_off() {
        let start = Instant::now();
        let mut overlay = Overlay::default();
        let mut opacity = Animated::unit(0.);
        opacity.to(1., pm_design::motion::Spring::settling(0.1));
        overlay.agent_glow = Some(AgentGlowState {
            image: Some(one_pixel()),
            opacity,
            start,
            last: start,
            reduced: true,
            glow: glow(),
        });

        let frame = overlay
            .agent_glow_frame(start + Duration::from_millis(20))
            .expect("glow frame");
        assert!(frame.opacity > 0.);
        assert!(frame.opacity < 1.);
        assert!(frame.animate);

        let state = overlay.agent_glow.as_mut().expect("glow state");
        state.opacity.snap([1.]);
        state.opacity.to(0., pm_design::motion::Spring::settling(0.2));
        let _ = overlay.agent_glow_frame(start + Duration::from_millis(220));
        assert!(
            overlay
                .agent_glow_frame(start + Duration::from_millis(500))
                .is_none()
        );
        assert!(overlay.agent_glow.is_none());
    }
}
