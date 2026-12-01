//! Windows stand-ins for `crate::native_control` (AppKit controls). There are
//! no hosted native controls on Windows yet: every control is an entity that
//! renders nothing and reports through `pending`, so surfaces keep their
//! layout paths while the GPUI-drawn controls land.
use gpui::prelude::*;
use gpui::{AnyElement, Bounds, Context, EventEmitter, IntoElement, Pixels, Render, Window, div};
use serde_json::Value;
use std::rc::Rc;

use super::host::pending;

#[derive(Clone, Copy)]
pub enum Kind {
    Popup,
    PopupTrigger,
    Checkbox,
    Radio,
    Switch,
    Push,
    Segmented,
    Slider,
    Search,
    Text,
    Well,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub log: bool,
}
impl Range {
    /// From the slider's single option (`{"min","max","step","log"}`).
    pub fn of(options: &[Value]) -> Self {
        let o = options.first().cloned().unwrap_or(Value::Null);
        let n = |k: &str, d: f64| o[k].as_f64().filter(|v| v.is_finite()).unwrap_or(d);
        let (min, max) = (n("min", 0.), n("max", 1.));
        let log = o["log"] == true && min > 0. && max > min;
        Self {
            min,
            max: max.max(min),
            step: n("step", 0.).max(0.),
            log,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct BuildSnapshot {
    pub revision: Option<u64>,
    pub ready: Option<f32>,
    /// A row filters its label and snapshot together; standalone controls filter here.
    pub filter: Option<gpui::Filter>,
}

/// Shared boundary for live GPUI content and build snapshots.
/// Row-owned filters remain on the ancestor when `filter` is None.
pub(crate) fn reveal_paint(build: Option<BuildSnapshot>) -> (Vec<gpui::Filter>, f32) {
    let filters = build
        .and_then(|b| b.filter)
        .filter(|f| !f.is_identity())
        .into_iter()
        .collect();
    let alpha = if build.is_some_and(|b| b.revision.is_none() && b.ready.is_none()) {
        0.
    } else {
        1.
    };
    (filters, alpha)
}

#[derive(Default)]
pub(crate) struct BuildPixels;

impl BuildPixels {
    pub(crate) fn texture(
        &self,
        _revision: Option<u64>,
    ) -> Option<std::sync::Arc<gpui::RenderImage>> {
        None
    }
    pub(crate) fn captured(&self) -> bool {
        false
    }
    pub(crate) fn attempted(&self, _revision: u64) -> bool {
        false
    }
}

/// A WK build snapshot composited onto a panel ground. The snapshot source is
/// AppKit-side; Windows captures nothing yet.
pub fn snapshot_image_on_ground(
    _image: *mut std::ffi::c_void,
    _ground: u32,
) -> Option<std::sync::Arc<gpui::RenderImage>> {
    pending("snapshot_image_on_ground");
    None
}

pub struct ControlSpec<'a> {
    pub kind: Kind,
    pub label: &'a str,
    pub identifier: &'a str,
    pub value: &'a Value,
    pub options: Vec<Value>,
    pub disabled: bool,
    pub default: bool,
    pub destructive: bool,
    pub inline: bool,
    pub quiet: bool,
    pub pull: bool,
    pub tint: Option<u32>,
    pub symbol: Option<&'a str>,
    pub glass: bool,
    pub well: bool,
}

/// A hosted native control — none on Windows yet; an entity that lays out
/// and renders nothing.
pub struct NativeControl {
    width: f32,
    height: f32,
    stretch: bool,
    /// Whether the control shrinks to its content (macOS `fill` parity).
    pub fill: bool,
}

impl EventEmitter<Value> for NativeControl {}

impl NativeControl {
    pub fn new(
        spec: ControlSpec<'_>,
        _t: &pm_design::Tokens,
        _window: &Window,
        _cx: &mut Context<Self>,
    ) -> Self {
        pending("NativeControl");
        Self {
            width: 0.,
            height: match spec.kind {
                Kind::Slider | Kind::Switch => 16.,
                _ => 0.,
            },
            stretch: false,
            fill: false,
        }
    }
    /// A native search with the same height as the kit's header buttons.
    pub fn header_search(
        label: &str,
        id: &str,
        value: &str,
        t: &pm_design::Tokens,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::header_search_with_shortcut(label, id, value, "\u{2318}F", t, window, cx)
    }
    /// The search field in a sidebar whose focus shortcut differs from Find.
    pub fn header_search_with_shortcut(
        label: &str,
        id: &str,
        value: &str,
        _shortcut: &str,
        t: &pm_design::Tokens,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new(
            ControlSpec {
                kind: Kind::Search,
                label,
                identifier: id,
                value: &Value::String(value.to_owned()),
                options: vec![],
                disabled: false,
                default: false,
                destructive: false,
                inline: false,
                quiet: false,
                pull: false,
                tint: None,
                symbol: None,
                glass: false,
                well: false,
            },
            t,
            window,
            cx,
        )
    }
    pub fn set_build_snapshot(&mut self, _build: Option<BuildSnapshot>) -> bool {
        false
    }
    pub fn snapshot_pending(&self) -> bool {
        false
    }
    pub fn width(&self) -> f32 {
        self.width
    }
    pub fn height(&self) -> f32 {
        self.height
    }
    pub fn focus(&self) {
        pending("control focus");
    }
    pub fn set_tab_index(&mut self, _index: isize) {}
    pub fn use_header_well(&mut self) {}
    pub fn host_text(&mut self, _text: &str, _revision: u64) {}
    pub fn clear_search(&self) {}
    pub fn focus_on_paint(&self) {}
    pub fn set_height(&mut self, height: f32) {
        self.height = height;
    }
    pub fn borderless(&mut self) {}
    pub fn describe(&self, _label: &str) {}
    pub fn set_busy(&mut self, _busy: bool) {}
    pub fn placeholder(&self, _text: &str) {}
    pub fn is_popup(&self) -> bool {
        false
    }
    pub fn is_search(&self) -> bool {
        false
    }
    pub fn prominent(&mut self, width: f32) {
        self.width = width;
    }
    pub fn small(&mut self) {}
    pub fn wide(&mut self, width: f32) {
        self.width = width;
    }
    pub fn extra_large(&mut self) {}
    pub fn stretches(&self) -> bool {
        self.stretch
    }
    pub fn stretch(&mut self) {
        self.stretch = true;
    }
    pub fn focused(&self) -> bool {
        false
    }
    pub fn keep(&self, _window: &Window) {}
    /// Whether the control holds `key` (a modifier chord it consumed).
    pub fn key(&self, _key: &str) -> bool {
        false
    }
    pub fn retitle(&mut self, _title: &str, _cx: &mut Context<Self>) {}
    pub fn popup_width(&mut self, _width: Option<f32>, _minimum: Option<f32>) {}
    pub fn menu_open(&mut self, _open: bool) {}
    pub fn display(&mut self, _title: Option<&str>) {}
    pub fn fill_rows(&mut self, _source: Option<RowSource>) {}
    pub fn update(
        &mut self,
        _value: &Value,
        _options: &[Value],
        _disabled: bool,
        cx: &mut Context<Self>,
    ) {
        cx.notify();
    }
}

impl Render for NativeControl {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Rows a pop-up's menu lists when it opens.
pub type RowSource = Rc<dyn Fn() -> Vec<Value>>;

/// A pop-up's menu while it is open: the rows it shows and its chosen value.
/// On Windows nothing is tracked; `act` never fires.
pub struct PopupRows;

impl PopupRows {
    pub fn new(_options: &[Value]) -> Self {
        pending("PopupRows");
        Self
    }
    pub fn update(&self, _options: &[Value], _value: &Value) {}
    pub fn fill_rows(&self, _source: Option<RowSource>) {}
    pub fn menu_will_show(&self) {}
    pub fn act(&self) {}
}

/// The occlusion rect a native overlay asks the GPUI scene to respect.
/// Nothing native is drawn on Windows, so nothing is occluded.
pub fn occlude_native_overlay(_bounds: Bounds<Pixels>, _window: &Window) {}

/// The backdrop an AppKit control paints under itself on macOS. On Windows
/// the GPUI element's own `elevated`/`bg` styling carries it instead.
pub fn native_occlusion_backdrop() -> AnyElement {
    div().into_any_element()
}
