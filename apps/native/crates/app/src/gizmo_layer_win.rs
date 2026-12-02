//! Windows: the viewer's on-canvas gizmo marks are drawn by the shell's GPUI
//! overlay (`pm_shell::overlay`), which a canvas element paints over the
//! viewer hole every frame — the marks follow the pointer whatever a frame
//! costs, as the CALayers do on macOS. The data model (`Placement`, `Shape`,
//! `Mark`, `segments`) is portable and verbatim; only `layer_of` and
//! `GizmoLayer` differ: the "layer" is the window Host's shared overlay.
use pm_engine_service::OverlayLine;
use pm_shell::overlay::{Draw, Look};
use std::cell::RefCell;
use std::rc::Rc;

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
}
/// The lines grouped by colour, in the viewer view's points (y down).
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
/// What the overlay draws, bottom to top: keylines under the lines, the
/// lines (1 pt, grouped by colour), then the marks over them.
pub fn drawing(lines: &[OverlayLine], marks: &[Mark], at: Placement) -> Vec<(Look, Vec<Draw>)> {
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
            };
            let half = f64::from(mark.size) / 2.;
            let rect = [
                (x - half) as f32,
                (y - half) as f32,
                (2. * half) as f32,
                (2. * half) as f32,
            ];
            let draw = match mark.shape {
                Shape::Square | Shape::Circle => Draw::Rounded(rect),
                Shape::To(to) => {
                    let (x1, y1) = place(to);
                    if !(x1.is_finite() && y1.is_finite()) {
                        continue;
                    }
                    Draw::Line([x as f32, y as f32, x1 as f32, y1 as f32])
                }
                Shape::Arrow([dx, dy]) => {
                    // Screen direction, x right and y down as drawn.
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
    for (color, segments) in segments(lines, at) {
        let look = Look {
            fill: None,
            stroke: Some(color),
            width: 1.,
        };
        for segment in segments {
            push(
                &mut groups,
                look,
                Draw::Line(segment.map(|v| v as f32)),
            );
        }
    }
    add(false, &mut groups);
    groups
}
/// The on-canvas gizmo "layer": the window's shared overlay state.
pub struct GizmoLayer {
    overlay: Rc<RefCell<pm_shell::overlay::Overlay>>,
}
impl GizmoLayer {
    /// Attach to the window's overlay (`parent` is its Host).
    pub fn new(parent: Rc<RefCell<pm_shell::Host>>) -> Self {
        Self {
            overlay: parent.borrow().overlay.clone(),
        }
    }
    /// Whether the layer is on `parent`.
    pub fn on(&self, parent: &Rc<RefCell<pm_shell::Host>>) -> bool {
        Rc::ptr_eq(&self.overlay, &parent.borrow().overlay)
    }
    /// Replace the drawn marks.
    pub fn set(&mut self, lines: &[OverlayLine], marks: &[Mark], at: Placement, _scale: f64) {
        self.overlay.borrow_mut().gizmo = Some(drawing(lines, marks, at));
    }
    /// Remove the layer's marks.
    pub fn clear(&mut self) {
        self.overlay.borrow_mut().gizmo = None;
    }
}
/// The window's Host behind the viewer view's handle (`host.viewer_view()`
/// is the HWND on Windows); the gizmo paints on its overlay.
pub fn layer_of(object: &isize) -> Option<Rc<RefCell<pm_shell::Host>>> {
    pm_shell::host_for_native(&pm_shell::NativeWindow(
        windows::Win32::Foundation::HWND(*object as *mut _),
    ))
}
