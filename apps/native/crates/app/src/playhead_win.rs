//! Windows `crate::playhead`: the timeline's playhead and skimmer, which are
//! Core Animation layers on macOS, write into the window's shared overlay
//! (`pm_shell::overlay::Overlay`) that the shell's GPUI view paints every
//! frame. Geometry, colours, the trail spring and fade are the macOS code's
//! verbatim; only the layer plumbing differs. Positions are window points,
//! y down — where the CALayer code counted y up, the maths is mirrored.
use pm_shell::overlay::{self, Overlay};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

/// v1's trail: width per point/second of head speed, spring response (s),
/// widest trail (pt) and its opacity at the head.
const TRAIL_GAIN: f64 = 0.3;
const TRAIL_RESPONSE: f64 = 0.15;
const TRAIL_MAX: f64 = 150.;
const TRAIL_ALPHA: f64 = 0.22;

/// The trail's width (pt, signed by direction) as a critically damped spring
/// toward the head's measured speed. Closed form, so uneven ticks stay
/// stable — verbatim from `playhead.rs`.
#[derive(Default)]
struct Trail {
    at: Option<(f64, Instant)>,
    width: f64,
    velocity: f64,
}
impl Trail {
    fn step(&mut self, x: f64, now: Instant) -> f64 {
        let Some((last, then)) = self.at.replace((x, now)) else {
            return 0.;
        };
        let dt = now.duration_since(then).as_secs_f64().min(0.25);
        if dt <= 0. {
            return self.width;
        }
        let target = (TRAIL_GAIN * (x - last) / dt).clamp(-TRAIL_MAX, TRAIL_MAX);
        let omega = 2. / TRAIL_RESPONSE;
        let decay = (-omega * dt).exp();
        let error = self.width - target;
        let b = self.velocity + omega * error;
        self.width = target + (error + b * dt) * decay;
        self.velocity = (self.velocity - omega * b * dt) * decay;
        if self.width.abs() < 0.5 && target.abs() < 0.5 {
            (self.width, self.velocity) = (0., 0.);
        }
        self.width
    }
    fn reset(&mut self) {
        *self = Self::default();
    }
}

type Rect = gpui::Bounds<gpui::Pixels>;

/// The quick-ease popup geometry the macOS layer mask uses. Windows paints
/// its ordinary overlay under the sheet, so only `line` needs state here;
/// the popup and button remain part of the shared interface.
pub(crate) struct EasingOverlay {
    pub popup: Rect,
    pub button: Option<Rect>,
    pub line: Option<Rect>,
}

/// The playhead's accent hairline with its motion trail.
pub struct Playhead {
    overlay: Rc<RefCell<Overlay>>,
    spring: Trail,
    shown: Vec<pm_panel_timeline::graph_render::Mark>,
}

impl Playhead {
    /// `parent` is the window Host; the playhead lives on its overlay.
    pub fn new(overlay: Rc<RefCell<Overlay>>, _line: ()) -> Self {
        Self {
            overlay,
            spring: Trail::default(),
            shown: vec![],
        }
    }
    /// Colours are resolved in `place` from the tokens each call.
    pub fn style(&self, _t: &pm_design::Tokens, _scale: f64) {}
    /// The quick-ease graph's needle. The Windows overlay is already beneath
    /// the popup, so no track cutout is needed; only the needle goes into
    /// the foreground pass painted over the sheet.
    pub(crate) fn place_easing(&mut self, overlay: Option<EasingOverlay>) {
        self.overlay.borrow_mut().easing = overlay.and_then(|overlay| {
            let EasingOverlay { popup: _, button: _, line } = overlay;
            line.map(|line| {
                [
                    f32::from(line.left()),
                    f32::from(line.top()),
                    f32::from(line.size.width),
                    f32::from(line.size.height),
                ]
            })
        });
    }
    /// Place the line (`line` pt wide, `tall` pt down from `top`, at `x`)
    /// and the trail over the tracks below the ruler, right of
    /// `tracks_left`. The trail's speed is `travel`, the head's time in
    /// points (seconds × zoom), as v1: scrolling the view is not the head
    /// moving.
    #[allow(clippy::too_many_arguments)]
    pub fn place(
        &mut self,
        x: f64,
        travel: f64,
        tracks_left: f64,
        top: f64,
        line: f64,
        tall: f64,
        ruler: f64,
        moving: bool,
        t: &pm_design::Tokens,
    ) {
        // As the paused timeline draws it: the pin's point rests
        // `head_foot` above the foot of the ruler and the line starts just
        // inside the pin.
        let p = t.playhead();
        let (d, foot) = (p.head as f64, p.head_foot as f64);
        let above = (ruler - foot - d).clamp(0., tall);
        let pin_top = top + above;
        let mut o = self.overlay.borrow_mut();
        o.playhead = Some(overlay::Playhead {
            line: [
                (x - line / 2.) as f32,
                (pin_top + d - 1.) as f32,
                line as f32,
                (tall - above - (d - 1.)).max(0.) as f32,
            ],
            pin: [(x - d / 2.) as f32, pin_top as f32, d as f32, d as f32],
            color: p.color,
            halo: p.halo,
        });
        let width = if moving && !t.accessibility.reduce_motion {
            self.spring.step(travel, Instant::now())
        } else {
            self.spring.reset();
            0.
        };
        let span = width.abs();
        if span < 0.5 {
            o.trail = None;
            return;
        }
        // The glow stays over the tracks, never across the layer names.
        let left = if width > 0. { x - span } else { x };
        let (left, span) = (left.max(tracks_left), span - (tracks_left - left).max(0.));
        if span < 0.5 {
            o.trail = None;
            return;
        }
        o.trail = Some(overlay::Trail {
            left: left as f32,
            right: (left + span) as f32,
            top: (top + ruler) as f32,
            bottom: (top + tall) as f32,
            color: p.color,
            alpha: TRAIL_ALPHA as f32,
            reversed: width < 0.,
        });
    }
    /// The Value Graph's readouts on the head (v1 drawGraphTime): a 6 pt dot
    /// on each curve in its ink and its value right of the head, in the
    /// smallest type. `marks` are in window points, y down.
    pub fn marks(
        &mut self,
        marks: &[pm_panel_timeline::graph_render::Mark],
        _height: f64,
        _scale: f64,
        _t: &pm_design::Tokens,
    ) {
        if marks == self.shown.as_slice() {
            return;
        }
        self.shown = marks.to_vec();
        self.overlay.borrow_mut().marks = marks
            .iter()
            .map(|m| {
                (
                    m.x as f32,
                    m.y as f32,
                    m.color,
                    m.label.map(|baseline| (baseline as f32, m.text.clone())),
                )
            })
            .collect();
    }
    /// Scrolled out of the tracks: the line goes, and its trail with it.
    pub fn hide(&mut self) {
        let mut o = self.overlay.borrow_mut();
        o.playhead = None;
        o.trail = None;
        o.marks.clear();
        self.spring.reset();
        self.shown.clear();
    }
}

/// The timeline's skimmer drawn outside the panel: a hairline of text ink
/// down the ruler and tracks and its timecode in a chip on the ruler.
pub struct Skimmer {
    overlay: Rc<RefCell<Overlay>>,
}
impl Skimmer {
    /// `parent` is the window Host; the skimmer lives on its overlay.
    pub fn new(overlay: Rc<RefCell<Overlay>>, _t: &pm_design::Tokens) -> Self {
        Self { overlay }
    }
    /// Places it at `x` (window points) over a timeline body from `top` to
    /// `bottom` (window points, y down): the line the body's height, the
    /// chip on the ruler right of it.
    #[allow(clippy::too_many_arguments)]
    pub fn place(
        &mut self,
        x: f64,
        top: f64,
        bottom: f64,
        code: &str,
        _height: f64,
        _scale: f64,
        t: &pm_design::Tokens,
    ) {
        let m = t.metrics;
        let (border, size) = (m.border as f64, t.typography.minimum as f64);
        self.overlay.borrow_mut().skimmer = Some(overlay::Skimmer {
            line: [
                (x - border / 2.) as f32,
                top as f32,
                border as f32,
                (bottom - top).max(0.) as f32,
            ],
            chip: ((x + 2. * border) as f32, (top + border) as f32),
            chip_r: m.control_radius,
            chip_bg: t.colors.floating,
            chip_border: t.colors.separator,
            code: code.to_owned(),
            border: border as f32,
            gap: m.gap,
            text_size: size as f32,
            ink: t.colors.text,
        });
    }
    pub fn hide(&mut self) {
        self.overlay.borrow_mut().skimmer = None;
    }
}
