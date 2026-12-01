//! Windows placeholders for the Mac DOM hosts (WebKit panels). No extension
//! document runs on Windows yet; every method reports `pending` once and
//! returns a neutral value so the shell keeps working without panels.
use crate::{
    CanvasFrame, CaptureTicket, DomPanelHost, Generation, PageFace, PanelId, PanelSlot, PanelSpec,
    Rect, Result, SyncHandler, Trust,
};
use serde_json::Value;
use std::collections::BTreeSet;
use std::rc::Rc;

/// A capture that can never complete: extension documents don't run here.
pub(crate) fn unsupported_ticket<T>() -> crate::CaptureTicket<T> {
    let (sender, ticket) = crate::capture::ticket();
    drop(sender);
    ticket
}

fn pending(name: &'static str) {
    use std::cell::RefCell;
    use std::collections::BTreeSet;
    thread_local! {
        static SEEN: RefCell<BTreeSet<&'static str>> = RefCell::new(BTreeSet::new());
    }
    SEEN.with(|s| {
        if s.borrow_mut().insert(name) {
            eprintln!("windows-port: pending {name}");
        }
    });
}

/// A deferred window call: a sheet's begin, or its cancellation.
pub type SheetCall = Box<dyn FnOnce()>;
#[derive(Clone, Copy)]
pub struct SheetGate {
    /// `(parent, sheet)` are window handles (`HWND` as `isize`); pending.
    pub begin: fn(isize, isize, SheetCall, SheetCall) -> bool,
    pub forget: fn(isize),
}
static SHEET_GATE: std::sync::OnceLock<SheetGate> = std::sync::OnceLock::new();
/// Sets the [`SheetGate`] every extension sheet goes through (once per app).
pub fn set_sheet_gate(gate: SheetGate) {
    let _ = SHEET_GATE.set(gate);
}

/// Per-extension web storage. No stores exist on Windows yet.
#[derive(Default)]
pub struct StoreDataStores {
    _private: (),
}

/// Warm-panel snapshots shared across hosts; empty on Windows.
#[derive(Clone, Default)]
pub struct PanelSnapshotCache {
    _private: (),
}

/// The most panels kept warm in the background (mac's value, shared).
pub const WARM_PANEL_LIMIT: usize = 3;

/// A V8-owned DOM panel document. On Windows it holds no window or web view:
/// construction succeeds, every operation reports `pending` and no-ops.
pub struct MacDomHost {
    generation: Generation,
    _private: (),
}

impl MacDomHost {
    /// A store extension's document.
    pub fn new_store_remote_dom<M>(
        _mtm: M,
        _session: &pm_store_host::adapter::StoreSession,
        _handler: Rc<dyn SyncHandler>,
        _stores: &mut StoreDataStores,
        _page_bundle: &str,
    ) -> Result<Self> {
        pending("extension dom host");
        Ok(Self {
            generation: 0,
            _private: (),
        })
    }
    /// A dedicated document for `page_bundle`.
    pub fn new_remote_dom<M>(
        _mtm: M,
        _trust: Trust,
        _handler: Rc<dyn SyncHandler>,
        _stores: &mut StoreDataStores,
        _page_bundle: &str,
    ) -> Result<Self> {
        pending("extension dom host");
        Ok(Self {
            generation: 0,
            _private: (),
        })
    }
    pub fn update_native_style(
        &self,
        _light: &pm_design::Tokens,
        _dark: &pm_design::Tokens,
        _scheme: pm_design::Scheme,
    ) -> Result<()> {
        pending("dom host native style");
        Ok(())
    }
    pub fn update_renderer_style(&mut self, _css: &str, _scheme: pm_design::Scheme) {
        pending("dom host renderer style");
    }
    pub fn set_native_style(&self, _css: &str, _scheme: pm_design::Scheme) -> Result<()> {
        pending("dom host native style");
        Ok(())
    }
    pub fn inspect_capture(
        &self,
        _generation: Generation,
        _selector: &str,
        _value: bool,
    ) -> Result<CaptureTicket<Value>> {
        pending("dom host inspect");
        Ok(unsupported_ticket())
    }
    pub fn read_contribution(&self, _panel: &str) -> Result<CaptureTicket<Value>> {
        pending("dom host contribution");
        Ok(unsupported_ticket())
    }
    pub fn capture_png(&self, _generation: Generation) -> Result<CaptureTicket<Vec<u8>>> {
        pending("dom host capture");
        Ok(unsupported_ticket())
    }
    pub fn capture_rect_png(&self, _rect: Rect) -> Result<CaptureTicket<Vec<u8>>> {
        pending("dom host capture");
        Ok(unsupported_ticket())
    }
    pub fn add_fonts(&mut self, _faces: &[PageFace]) -> Result<()> {
        pending("dom host fonts");
        Ok(())
    }
    pub fn present_canvas(&mut self, _panel: PanelId, _frame: &CanvasFrame) -> Result<()> {
        pending("dom host canvas");
        Ok(())
    }
    /// `(parent, editor)` are window handles (`HWND` as `isize`); pending.
    pub fn enable_panel_renderers(
        &mut self,
        _parent: &isize,
        _editor: &isize,
        _snapshots: PanelSnapshotCache,
    ) {
        pending("panel renderers");
    }
    pub fn set_panel_document_revision(&mut self, _revision: Option<(u64, u64)>) {}
    pub fn present_panel_renderers(&mut self, _placements: &[(String, Rect, Rect)]) -> bool {
        false
    }
    pub fn present_dock_panel_renderers(
        &mut self,
        _placements: &[(String, Rect, Rect)],
        _fades: &[(String, [f64; 2])],
        _fill: Option<[f64; 4]>,
        _radius: f64,
    ) -> bool {
        false
    }
    /// The NSView the a11y tree mirrors; none on Windows.
    pub fn accessibility_view(&self) -> isize {
        0
    }
    /// Install below GPUI's drawing view; no window web view on Windows.
    pub fn install_below(&self, _container: &isize, _gpui: &isize) {
        pending("dom host install");
    }
    /// Embedded page probes never exist on Windows.
    pub fn panel_probe(&self, _id: &str) -> Option<&MacDomHost> {
        None
    }
    pub fn panel_bitmap_ready(&self, _id: &str, _body: Rect) -> bool {
        false
    }
    pub fn warm_panels(&self) -> Vec<(String, std::time::Instant)> {
        Vec::new()
    }
    pub fn evict_warm_panel(&mut self, _id: &str) {}
    pub fn next_panel_expiry(&self) -> Option<std::time::Instant> {
        None
    }
    pub fn service_panel_renderers(&mut self) {}
    pub fn panel_is_attached(&self) -> bool {
        false
    }
    pub fn detach_panel_view(&mut self) {}
    pub fn present_panel_view(&mut self, _id: &str, _body: Rect, _clip: Rect) -> Result<()> {
        Ok(())
    }
    pub fn set_corner_radius(&mut self, _radius: f64) {}
    pub fn set_regions_with_transparent_overlays(
        &mut self,
        _panels: Vec<Rect>,
        _overlays: Vec<Rect>,
    ) -> Result<()> {
        Ok(())
    }
    pub fn set_content_regions(&mut self, _content: Option<Vec<Rect>>) -> Result<()> {
        Ok(())
    }
    pub fn ground_covers(&self, _x: f64, _y: f64) -> bool {
        false
    }
    pub fn set_bodies(&mut self, _bodies: Vec<(String, Rect)>) {}
    pub fn set_body_fades(&mut self, _fades: Vec<(Rect, [f64; 2])>) {}
    pub fn set_fill(&mut self, _fill: Option<[f64; 4]>) {}
    pub fn forget_panel_snapshot(&mut self, _id: &str) {}
    pub fn finish_panel_build(&mut self, _id: &str) {}
    /// WK snapshot captures are AppKit-side; Windows always reports none.
    pub fn panel_build_snapshot(
        &mut self,
        _id: &str,
        _revision: u64,
        _live_alpha: f32,
    ) -> (bool, Option<(Rect, *mut std::ffi::c_void)>) {
        (false, None)
    }
    pub fn panel_layout_applied(&self, _id: &str, _rect: Rect) -> bool {
        false
    }
    pub fn place_panels(
        &mut self,
        _panels: Vec<(String, Rect)>,
        _freeze: &BTreeSet<String>,
    ) -> Result<()> {
        Ok(())
    }
    pub fn panel_layouts_settled(&self) -> bool {
        true
    }
    pub fn panel_uses_snapshot(&self, _id: &str) -> bool {
        false
    }
    pub fn panel_safe_stage(&self, _stage: Rect) -> Vec<Rect> {
        Vec::new()
    }
    pub fn present(&mut self, _viewport: Rect) -> Result<()> {
        Ok(())
    }
    pub fn composition_dirty(&self) -> bool {
        false
    }
    pub fn begin_background_job(&mut self, _park: bool) -> Result<()> {
        Ok(())
    }
    pub fn end_background_job(&mut self) {}
}

impl DomPanelHost for MacDomHost {
    fn generation(&self) -> Generation {
        self.generation
    }
    fn create(&mut self, _panel: PanelSpec) -> Result<()> {
        Ok(())
    }
    fn attach(&mut self, _panel: PanelId, _slot: PanelSlot) -> Result<()> {
        Ok(())
    }
    fn detach(&mut self, _panel: PanelId) -> Result<()> {
        Ok(())
    }
    fn destroy(&mut self, _panel: PanelId) -> Result<()> {
        Ok(())
    }
    fn apply(&mut self, _generation: Generation, _panel: PanelId, _batch: Value) -> Result<()> {
        Ok(())
    }
    fn focus(&mut self, _panel: PanelId, _node: Option<u64>) -> Result<()> {
        Ok(())
    }
}
