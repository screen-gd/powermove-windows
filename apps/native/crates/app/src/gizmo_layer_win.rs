//! Windows: the viewer's on-canvas outline and handles in the shell's GPUI
//! overlay. The data model and revision synchronization are the macOS
//! gizmo layer's: every drawing names the document revision it shows and
//! goes on screen with the first picture of that revision (`Lock`). The
//! rendering backend is a thread-safe draw list the overlay painter reads,
//! rather than Core Animation shape layers.
use pm_engine_service::OverlayLine;
use pm_shell::overlay::{Draw, Halo as DrawHalo, Look};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, Weak},
    time::Instant,
};

/// Where the lines go: the composition's rectangle in the viewer view's
/// coordinates (points, top-left origin), and that view's size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    /// The composition's top-left corner and size in the viewer view (pt).
    pub origin: [f64; 2],
    pub size: [f64; 2],
    /// The viewer view's size (pt); on Windows the view is y-down.
    pub view: [f64; 2],
}

/// What a mark is: a square or a circle `size` points across, or a stroke
/// to another place in the composition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    Square,
    Circle,
    /// A stroke to here (the composition's unit square), `width` points wide.
    To([f32; 2]),
    /// A solid arrow tip at `at`, `size` points long, pointing along this
    /// direction on screen (x right, y down): a 3D Move axis's tip.
    Arrow([f32; 2]),
    /// A square turned by this many radians on screen (x right, y down),
    /// its corners rounded by the second value (points): a transform handle
    /// that follows its box's rotation.
    Turned(f32, f32),
}
/// A mark of the gizmo that keeps its size on screen whatever the zoom
/// (viewer-chrome.md): a handle, the rotation knob, the anchor's rings, the
/// box's keyline. `at` is in the composition's unit square, as lines are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mark {
    pub shape: Shape,
    pub at: [f32; 2],
    /// Across (a square's side, a circle's diameter), in points.
    pub size: f32,
    pub fill: Option<[f32; 4]>,
    pub stroke: Option<[f32; 4]>,
    pub width: f32,
    /// Drawn under the lines (a keyline), else over them.
    pub under: bool,
    /// A soft dark halo around the mark, so a light mark reads on white
    /// footage without a heavy border.
    pub halo: Option<Halo>,
}
/// A soft black shadow round a mark, dropped `offset` points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Halo {
    pub opacity: f32,
    /// Blur radius, points.
    pub radius: f32,
    /// How far the shadow falls below the mark on screen, points.
    pub offset: f32,
}
/// The lines grouped by colour, in the viewer view's y-down points.
pub fn segments(lines: &[OverlayLine], at: Placement) -> Vec<([f32; 4], Vec<[f64; 4]>)> {
    let mut groups: Vec<([f32; 4], Vec<[f64; 4]>)> = vec![];
    for line in lines {
        let [x0, y0, x1, y1] = line.ends.map(f64::from);
        let point = |x: f64, y: f64| {
            (
                at.origin[0] + x * at.size[0],
                at.origin[1] + y * at.size[1],
            )
        };
        let (a, b) = (point(x0, y0), point(x1, y1));
        if ![a.0, a.1, b.0, b.1].iter().all(|v| v.is_finite()) {
            continue;
        }
        let segment = [a.0, a.1, b.0, b.1];
        match groups.iter_mut().find(|(c, _)| *c == line.color) {
            Some((_, s)) => s.push(segment),
            None => groups.push((line.color, vec![segment])),
        }
    }
    groups
}

/// `c` (points) moved onto the device-pixel grid so a stroke `width` points
/// wide centred on it covers whole pixels: crisp at any backing scale.
pub fn snap(c: f64, width: f64, scale: f64) -> f64 {
    let pixels = (stroke_width(width, scale) * scale).round().max(1.);
    if pixels as i64 % 2 == 1 {
        ((c * scale).floor() + 0.5) / scale
    } else {
        (c * scale).round() / scale
    }
}
/// A stroke `width` points wide; 0 is one device pixel (a hairline: 0.5 pt
/// on a 2x display).
pub fn stroke_width(width: f64, scale: f64) -> f64 {
    if width > 0. { width } else { 1. / scale }
}
/// A segment that is level or plumb on screen lands on whole pixels.
fn snap_line([x0, y0, x1, y1]: [f64; 4], width: f64, scale: f64) -> [f64; 4] {
    if (y0 - y1).abs() < 1e-6 {
        let y = snap(y0, width, scale);
        [x0, y, x1, y]
    } else if (x0 - x1).abs() < 1e-6 {
        let x = snap(x0, width, scale);
        [x, y0, x, y1]
    } else {
        [x0, y0, x1, y1]
    }
}
fn halo(halo: Halo) -> DrawHalo {
    DrawHalo {
        opacity: halo.opacity,
        radius: halo.radius,
        offset: halo.offset,
    }
}
/// What the overlay draws, bottom to top: keylines under the lines, the
/// lines (1 pt, grouped by colour), then the marks over them. Level and
/// plumb strokes and every square or circle land on the backing store's
/// pixel grid, so the box is crisp at any viewer zoom.
pub fn drawing(
    lines: &[OverlayLine],
    marks: &[Mark],
    at: Placement,
    scale: f64,
) -> Vec<(Look, Vec<Draw>)> {
    let scale = if scale.is_finite() && scale > 0. { scale } else { 1. };
    let mut groups: Vec<(Look, Vec<Draw>)> = vec![];
    fn push(groups: &mut Vec<(Look, Vec<Draw>)>, look: Look, draw: Draw) {
        match groups.iter_mut().find(|(l, _)| *l == look) {
            Some((_, draws)) => draws.push(draw),
            None => groups.push((look, vec![draw])),
        }
    }
    let place = |p: [f32; 2]| {
        (
            at.origin[0] + f64::from(p[0]) * at.size[0],
            at.origin[1] + f64::from(p[1]) * at.size[1],
        )
    };
    let add = |under: bool, groups: &mut Vec<(Look, Vec<Draw>)>| {
        for mark in marks.iter().filter(|m| m.under == under) {
            let (x, y) = place(mark.at);
            if !(x.is_finite() && y.is_finite()) {
                continue;
            }
            let look = Look {
                fill: mark.fill,
                stroke: mark.stroke,
                width: mark.width,
                halo: mark.halo.map(halo),
            };
            let half = f64::from(mark.size) / 2.;
            // Each edge on the grid for the mark's own stroke (a filled
            // mark without one: its edge on a pixel boundary).
            let edge_width = if mark.stroke.is_some() {
                f64::from(mark.width)
            } else {
                2.
            };
            let (left, right) = (
                snap(x - half, edge_width, scale),
                snap(x + half, edge_width, scale),
            );
            let (top, bottom) = (
                snap(y - half, edge_width, scale),
                snap(y + half, edge_width, scale),
            );
            let rect = [
                left as f32,
                top as f32,
                (right - left) as f32,
                (bottom - top) as f32,
            ];
            let draw = match mark.shape {
                Shape::Square => Draw::Rect(rect),
                Shape::Circle => Draw::Rounded(rect),
                Shape::To(to) => {
                    let (x1, y1) = place(to);
                    if !(x1.is_finite() && y1.is_finite()) {
                        continue;
                    }
                    Draw::Line(
                        snap_line([x, y, x1, y1], f64::from(mark.width), scale)
                            .map(|v| v as f32),
                    )
                }
                Shape::Turned(angle, _round) => {
                    // Windows screen coordinates are already x-right/y-down,
                    // so the mark turns in the direction the caller gives.
                    let (s, c) = f64::from(angle).sin_cos();
                    if !(s.is_finite() && c.is_finite()) {
                        continue;
                    }
                    if s.abs() < 1e-6 {
                        Draw::Rect(rect)
                    } else {
                        let corner = |u: f64, v: f64| (x + c * u - s * v, y + s * u + c * v);
                        let [a, b, d, e] =
                            [(-half, -half), (half, -half), (half, half), (-half, half)]
                                .map(|(u, v)| corner(u, v));
                        Draw::Quad([
                            a.0 as f32,
                            a.1 as f32,
                            b.0 as f32,
                            b.1 as f32,
                            d.0 as f32,
                            d.1 as f32,
                            e.0 as f32,
                            e.1 as f32,
                        ])
                    }
                }
                Shape::Arrow([dx, dy]) => {
                    let (dx, dy) = (f64::from(dx), f64::from(dy));
                    let l = dx.hypot(dy);
                    if !(l > 0. && l.is_finite()) {
                        continue;
                    }
                    let (ux, uy) = (dx / l, dy / l);
                    let s = 2. * half;
                    let (bx, by) = (x - ux * s, y - uy * s);
                    let (px, py) = (-uy * half, ux * half);
                    Draw::Triangle([
                        x as f32,
                        y as f32,
                        (bx + px) as f32,
                        (by + py) as f32,
                        (bx - px) as f32,
                        (by - py) as f32,
                    ])
                }
            };
            push(groups, look, draw);
        }
    };
    add(true, &mut groups);
    // A clear line carries geometry only (an outline drawn as marks).
    for (color, segments) in segments(lines, at).into_iter().filter(|(c, _)| c[3] > 0.) {
        let look = Look {
            fill: None,
            stroke: Some(color),
            width: 1.,
            halo: None,
        };
        for segment in segments {
            push(
                &mut groups,
                look,
                Draw::Line(snap_line(segment, 1., scale).map(|v| v as f32)),
            );
        }
    }
    add(false, &mut groups);
    groups
}

type SharedGizmo = Arc<Mutex<Option<Vec<(Look, Vec<Draw>)>>>>;

/// The on-canvas gizmo "layer": a thread-safe draw list mirrored into the
/// window overlay. Unlike the overlay itself this is `Send`, so the render
/// thread can publish a drawing inside the frame's present callback.
pub struct GizmoLayer {
    shared: SharedGizmo,
}
impl GizmoLayer {
    /// Attach to the window's overlay (`parent` is its Host).
    pub fn new(parent: std::rc::Rc<std::cell::RefCell<pm_shell::Host>>) -> Self {
        let parent = parent.borrow();
        let mut overlay = parent.overlay.borrow_mut();
        let shared = overlay
            .gizmo_shared
            .get_or_insert_with(|| Arc::new(Mutex::new(None)))
            .clone();
        Self { shared }
    }
    /// Whether the layer is on `parent`.
    pub fn on(&self, parent: &std::rc::Rc<std::cell::RefCell<pm_shell::Host>>) -> bool {
        parent
            .borrow()
            .overlay
            .borrow()
            .gizmo_shared
            .as_ref()
            .is_some_and(|shared| Arc::ptr_eq(shared, &self.shared))
    }
    /// Replace the drawn marks.
    pub fn set(&mut self, lines: &[OverlayLine], marks: &[Mark], at: Placement, scale: f64) {
        *self.shared.lock().unwrap() = Some(drawing(lines, marks, at, scale));
    }
    /// Remove the layer's marks.
    pub fn clear(&mut self) {
        *self.shared.lock().unwrap() = None;
    }
}

/// What document revision a drawing of the outline shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Depicts {
    /// None in particular (a cleared outline): shown at once.
    Now,
    Revision(u64),
    /// The revision the kernel gives this drag step, once it answers
    /// (`Lock::resolve`): the pointer's outline waits for it off the main
    /// thread.
    Step(u64),
}
/// One drawing of the outline: what [`GizmoLayer::set`] takes, and what it
/// shows.
pub struct Drawing {
    pub depicts: Depicts,
    pub lines: Vec<OverlayLine>,
    pub marks: Vec<Mark>,
    pub at: Option<Placement>,
    pub scale: f64,
    pub since: Instant,
}
/// A waiting drawing: its revision once known, and the step that gives it.
struct Waiting {
    revision: Option<u64>,
    step: Option<u64>,
    drawing: Drawing,
}
/// Drawings of revisions whose picture is not on screen yet wait here; the
/// viewer's present sync puts each on screen with the first picture of its
/// revision (`presented`, on the render thread). The newest drawing wins:
/// older ones waiting for a later picture are dropped.
#[derive(Clone, Default)]
pub struct Lock(Arc<Mutex<Locked>>);
#[derive(Default)]
struct Locked {
    layer: Option<GizmoLayer>,
    waiting: VecDeque<Waiting>,
    /// The newest revision whose picture has finished (`retired`): a
    /// drawing of it or an earlier one is shown at once.
    finished: Option<u64>,
    /// The revisions of the drawings shown, in order.
    #[cfg(test)]
    shown: Vec<Option<u64>>,
}
/// At most this many drawings wait (a drag far ahead of its pictures).
const WAITING: usize = 16;
impl Locked {
    /// `via`: what put it on screen, for the main trace's box timing.
    fn show(&mut self, revision: Option<u64>, d: &Drawing, via: &str) {
        #[cfg(test)]
        self.shown.push(revision);
        if crate::diag::enabled() {
            crate::diag::line(serde_json::json!({
                "gizmo_box": revision, "via": via, "at": pm_engine_service::trace::now(),
            }));
        }
        let Some(layer) = self.layer.as_mut() else {
            return;
        };
        match d.at {
            Some(at) if !d.lines.is_empty() || !d.marks.is_empty() => {
                layer.set(&d.lines, &d.marks, at, d.scale)
            }
            _ => layer.clear(),
        }
    }
    /// The newest waiting drawing whose revision is known and at most
    /// `revision` (any known one for `None`), now. A step not answered yet
    /// keeps waiting.
    fn show_through(&mut self, revision: Option<u64>, via: &str) {
        let mut due = None;
        while let Some(front) = self.waiting.front()
            && front
                .revision
                .is_some_and(|r| revision.is_none_or(|limit| r <= limit))
        {
            due = self.waiting.pop_front();
        }
        if let Some(w) = due {
            self.show(w.revision, &w.drawing, via);
        }
    }
    fn wait(&mut self, w: Waiting) {
        if self.waiting.len() == WAITING {
            self.waiting.pop_front();
        }
        self.waiting.push_back(w);
    }
}
impl Lock {
    /// Main thread: the layer under `parent` (the viewer's host can change).
    pub fn attach(&self, parent: std::rc::Rc<std::cell::RefCell<pm_shell::Host>>) {
        let mut l = self.0.lock().unwrap();
        if l.layer.as_ref().is_none_or(|layer| !layer.on(&parent)) {
            l.layer = Some(GizmoLayer::new(parent));
        }
    }
    /// Main thread: shown now when its picture has already finished (or it
    /// names none), else with that picture.
    pub fn draw(&self, d: Drawing) {
        let mut l = self.0.lock().unwrap();
        match d.depicts {
            Depicts::Now => {
                l.waiting.clear();
                l.show(None, &d, "now");
            }
            Depicts::Revision(r) if l.finished.is_none_or(|f| r <= f) => {
                l.waiting.clear();
                l.show(Some(r), &d, "now");
            }
            Depicts::Revision(r) => {
                l.waiting.retain(|w| w.revision.is_some_and(|w| w < r));
                l.wait(Waiting {
                    revision: Some(r),
                    step: None,
                    drawing: d,
                });
            }
            Depicts::Step(step) => {
                l.waiting.retain(|w| w.step.is_some() || w.revision.is_some());
                l.wait(Waiting {
                    revision: None,
                    step: Some(step),
                    drawing: d,
                });
            }
        }
    }
    /// Any thread (the kernel's answer to a drag step): the step's drawing
    /// shows `revision`. Older steps never answered (their pointer moves
    /// went out in this step) are dropped.
    pub fn resolve(&self, step: u64, revision: u64) {
        let mut l = self.0.lock().unwrap();
        l.waiting
            .retain(|w| w.revision.is_some() || w.step.is_none_or(|s| s >= step));
        for w in l.waiting.iter_mut().filter(|w| w.step == Some(step)) {
            w.revision = Some(revision);
        }
        let finished = l.finished;
        if finished.is_some_and(|f| revision <= f) {
            l.show_through(finished, "resolved");
        }
    }
    /// The kernel refused the step: its drawing never shows.
    pub fn abandon(&self, step: u64) {
        let mut l = self.0.lock().unwrap();
        l.waiting
            .retain(|w| w.revision.is_some() || w.step.is_none_or(|s| s > step));
    }
    /// Render thread, while presenting a picture of `revision`: the newest
    /// drawing of that revision or an earlier one.
    pub fn presented(&self, revision: u64) {
        self.0.lock().unwrap().show_through(Some(revision), "present");
    }
    /// Main thread: a picture of `revision` finished. Drawings it should
    /// have taken with it (no drawable, a playing frame) show now.
    pub fn retired(&self, revision: u64) {
        let mut l = self.0.lock().unwrap();
        l.finished = l.finished.max(Some(revision));
        let finished = l.finished;
        l.show_through(finished, "retired");
    }
    /// For the viewer's present sync: holds the lock weakly, so a retired
    /// viewer's last frame never keeps the overlay alive off the main thread.
    pub fn sync(&self) -> pm_engine_service::PresentSync {
        let lock: Weak<Mutex<Locked>> = Arc::downgrade(&self.0);
        Arc::new(move |stamp| {
            if let Some(lock) = lock.upgrade() {
                if crate::diag::enabled() {
                    crate::diag::line(serde_json::json!({
                        "gizmo_present": stamp.revision, "sequence": stamp.sequence,
                    }));
                }
                Lock(lock).presented(stamp.revision);
            }
        })
    }
    /// A new viewer: none of its pictures has finished yet.
    pub fn restart(&self) {
        let mut l = self.0.lock().unwrap();
        l.finished = None;
        l.show_through(None, "restart");
    }
    /// Since when the oldest drawing has waited.
    pub fn waiting_since(&self) -> Option<Instant> {
        self.0.lock().unwrap().waiting.front().map(|w| w.drawing.since)
    }
    /// Main thread: every waiting drawing's picture is overdue (a failed
    /// frame, a hidden viewer): the newest of a known revision shows now; a
    /// step the kernel never answered is dropped.
    pub fn flush(&self) {
        let mut l = self.0.lock().unwrap();
        l.show_through(None, "overdue");
        l.waiting.clear();
    }
    #[cfg(test)]
    pub(crate) fn shown(&self) -> Vec<Option<u64>> {
        self.0.lock().unwrap().shown.clone()
    }
}
/// The window's Host behind the viewer view's handle (`host.viewer_view()`
/// is the HWND on Windows); the gizmo paints on its overlay.
pub fn layer_of(object: &isize) -> Option<std::rc::Rc<std::cell::RefCell<pm_shell::Host>>> {
    pm_shell::host_for_native(&pm_shell::NativeWindow(
        windows::Win32::Foundation::HWND(*object as *mut _),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Keylines go under the lines and the marks over them, each mark its
    /// size in points wherever the composition is scaled.
    #[test]
    fn keylines_go_under_the_lines_and_marks_over_them() {
        let at = Placement {
            origin: [100., 50.],
            size: [400., 225.],
            view: [600., 400.],
        };
        let accent = [1., 0.5, 0., 1.];
        let dark = [0.05, 0.05, 0.05, 1.];
        let lines = [OverlayLine {
            ends: [0., 0., 1., 0.],
            color: accent,
        }];
        let mark = |shape, under, fill| Mark {
            shape,
            at: [0.5, 0.5],
            size: 7.,
            fill,
            stroke: Some(dark),
            width: 1.,
            under,
            halo: None,
        };
        let marks = [
            mark(Shape::Square, false, Some(accent)),
            mark(Shape::To([1., 0.5]), true, None),
        ];
        let groups = drawing(&lines, &marks, at, 1.);
        assert_eq!(groups.len(), 3);
        assert!(
            matches!(groups[0].1[0], Draw::Line([300., 162.5, 500., 162.5])),
            "keyline first"
        );
        assert_eq!(groups[1].0.stroke, Some(accent), "then the lines");
        assert!(matches!(groups[2].1[0], Draw::Rect(_)), "the handle last");
        assert_eq!(groups[2].0.fill, Some(accent));
    }
    /// A handle turned with its box is a turned square of the same size,
    /// and its halo reaches the overlay look.
    #[test]
    fn turned_handles_are_turned_squares_with_their_halo() {
        let at = Placement {
            origin: [0., 0.],
            size: [100., 100.],
            view: [100., 100.],
        };
        let halo = Some(Halo {
            opacity: 0.5,
            radius: 1.5,
            offset: 0.,
        });
        let mark = |turn| Mark {
            shape: Shape::Turned(turn, 0.),
            at: [0.5, 0.5],
            size: 8.,
            fill: Some([1., 1., 1., 1.]),
            stroke: None,
            width: 0.,
            under: false,
            halo,
        };
        let groups = drawing(&[], &[mark(std::f32::consts::FRAC_PI_4)], at, 2.);
        assert!(matches!(groups[0].1[0], Draw::Quad(_)));
        assert_eq!(groups[0].0.halo.map(|h| (h.opacity, h.radius)), Some((0.5, 1.5)));
    }
}
