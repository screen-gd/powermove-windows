//! Windows: the viewer's on-canvas gizmo is a Core Animation layer on
//! macOS; on Windows the marks pending a GPUI overlay. The data model
//! (`Placement`, `Shape`, `Mark`, `segments`) is portable and verbatim.
use pm_engine_service::OverlayLine;

/// Where the lines go: the composition's rectangle in the viewer view's
/// coordinates (points, top-left origin), and that view's size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    /// The composition's top-left corner and size in the viewer view (pt).
    pub origin: [f64; 2],
    pub size: [f64; 2],
    /// The viewer view's size (pt): its layer is y-up.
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
/// The lines grouped by colour, in the viewer view's y-up layer points.
pub fn segments(lines: &[OverlayLine], at: Placement) -> Vec<([f32; 4], Vec<[f64; 4]>)> {
    let mut groups: Vec<([f32; 4], Vec<[f64; 4]>)> = vec![];
    for line in lines {
        let [x0, y0, x1, y1] = line.ends.map(f64::from);
        let point = |x: f64, y: f64| {
            (
                at.origin[0] + x * at.size[0],
                at.view[1] - (at.origin[1] + y * at.size[1]),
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

/// The on-canvas gizmo layer; never exists on Windows yet.
pub struct GizmoLayer {
    _private: (),
}
impl GizmoLayer {
    /// Attach under `parent` (unused on Windows).
    pub fn new(_parent: ()) -> Self {
        Self { _private: () }
    }
    /// Whether the layer is on `parent`; never true on Windows.
    pub fn on(&self, _parent: &()) -> bool {
        false
    }
    /// Replace the drawn marks.
    pub fn set(&mut self, _lines: &[OverlayLine], _marks: &[Mark], _at: Placement, _scale: f64) {
        pm_shell::pending("gizmo layer");
    }
    /// Remove the layer's marks.
    pub fn clear(&mut self) {}
}
/// The layer hosting the viewer picture; none until Windows has one.
pub fn layer_of(_object: &isize) -> Option<()> {
    None
}
