//! Windows: the AppKit pane popouts and their menus are macOS-only. The
//! portable bookkeeping (`PaneScenes`, looks, the flat-view snapshot) is
//! verbatim; the pane sync methods are pending.
use crate::session::Controller;
use gpui::Context;
use pm_engine_service::studio::{Axis, Preview};
use pm_scene3d::navigation::Vec3;

/// Studio 3D views beyond the first: none can open on Windows yet.
pub struct Pane;

/// Whether the scene worker should run for `views` panes. A single view never
/// enters it, including while a closed extra pane winds down.
#[derive(Default)]
pub(crate) struct PaneScenes;
impl PaneScenes {
    /// See the macOS variant.
    pub(crate) fn wants_scene(&mut self, views: usize) -> bool {
        views != 1
    }
}

/// What a pane looks through: the shot, or a flat view along an axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Shot,
    Axis(Axis),
}
#[allow(dead_code)]
const LOOKS: [(Look, &str); 7] = [
    (Look::Shot, "Shot Camera"),
    (Look::Axis(Axis::Top), "Top"),
    (Look::Axis(Axis::Front), "Front"),
    (Look::Axis(Axis::Right), "Right"),
    (Look::Axis(Axis::Left), "Left"),
    (Look::Axis(Axis::Back), "Back"),
    (Look::Axis(Axis::Bottom), "Bottom"),
];
/// Default looks for the extra panes: two views add Top; four add Top,
/// Front and Right (the usual product-shot set).
#[allow(dead_code)]
fn default_look(index: usize, count: usize) -> Look {
    match (count, index) {
        (2, _) => Look::Axis(Axis::Top),
        (_, 0) => Look::Axis(Axis::Top),
        (_, 1) => Look::Axis(Axis::Front),
        _ => Look::Axis(Axis::Right),
    }
}

impl Controller {
    pub(crate) fn sync_studio_panes(&mut self, _cx: &mut Context<Self>) {
        pm_shell::pending("studio panes");
    }
    pub(crate) fn publish_studio_panes(&self, _p: &pm_kernel::Published) {}
    pub(crate) fn sync_studio_pane_clock(
        &mut self,
        _clock: &pm_protocol::clock::ClockSample,
    ) {
    }
    pub(crate) fn close_studio_panes(&mut self) {}
}

/// What a flat (Top, Front, ...) view draws: the composition with its 2D
/// layers off, as After Effects shows 2D layers only through the shot. A
/// layer or group a 3D layer wears as a material stays, so the material
/// still shows; groups stay so 3D layers inside them do.
pub(crate) fn flat_view_snapshot(p: &pm_kernel::Published) -> pm_kernel::document::Snapshot {
    use pm_model::{PathPart, Patch};
    let snapshot = p.snapshot.clone();
    let Some(root) = snapshot.root() else {
        return snapshot;
    };
    let comp = snapshot.render_comp();
    let main = comp.is_empty()
        || root
            .get("compId")
            .map(|n| n.to_value())
            .is_none_or(|v| v.as_str().is_none_or(|id| id == comp));
    let path: Vec<PathPart> = if main {
        vec![PathPart::Key("layers".into())]
    } else {
        vec![
            PathPart::Key("comps".into()),
            PathPart::Key(comp.as_str().into()),
            PathPart::Key("layers".into()),
        ]
    };
    let Some(layers) = root.lookup(&path).map(|n| n.to_value()) else {
        return snapshot;
    };
    let Ok(layers) = pm_scene3d::from_model(&layers) else {
        return snapshot;
    };
    let Some(layers) = layers.as_array() else {
        return snapshot;
    };
    // A layer's group (or parent) chain, to find what sits inside what.
    let by_id: std::collections::HashMap<_, _> = layers
        .iter()
        .rev()
        .filter_map(|layer| Some((layer["id"].as_str()?, layer)))
        .collect();
    let up = |id: &str| by_id.get(id).and_then(|layer| layer["group"].as_str());
    let is_3d = |l: &serde_json::Value| {
        pm_scene3d::schema::role(l).is_some() || pm_scene3d::extrusion::enabled(l)
    };
    // Groups holding 3D layers stay on, so those layers do.
    let mut holds_3d: std::collections::HashSet<&str> = Default::default();
    for l in layers.iter().filter(|l| is_3d(l)) {
        let mut at = l["group"].as_str();
        let mut guard = 0;
        while let Some(g) = at {
            if !holds_3d.insert(g) || guard > 64 {
                break;
            }
            at = up(g);
            guard += 1;
        }
    }
    let hidden = |l: &serde_json::Value| {
        !is_3d(l)
            && l["on"] != false
            && !(l["type"] == "group" && holds_3d.contains(l["id"].as_str().unwrap_or("")))
    };
    // Turn off the outermost 2D layer or group only: a group's children keep
    // their own switches, so a group worn as a material still captures (a
    // capture draws its hidden root).
    let mut patches = vec![];
    for (i, l) in layers.iter().enumerate() {
        if !hidden(l) {
            continue;
        }
        let mut inside_hidden = false;
        let mut at = l["group"].as_str();
        let mut guard = 0;
        while let Some(g) = at {
            if by_id.get(g).is_some_and(|layer| hidden(layer)) || guard > 64 {
                inside_hidden = true;
                break;
            }
            at = up(g);
            guard += 1;
        }
        if !inside_hidden {
            let mut at = path.clone();
            at.push(PathPart::Index(i as f64));
            at.push(PathPart::Key("on".into()));
            patches.push(Patch::set(at, pm_model::Value::Bool(false)));
        }
    }
    if patches.is_empty() {
        return snapshot;
    }
    let mut document = (*snapshot.document).clone();
    if document.apply(&patches).is_err() {
        return snapshot;
    }
    pm_kernel::document::Snapshot {
        document: std::sync::Arc::new(document),
        ..snapshot
    }
}
