//! Windows shell of the DOM host. The document runs in a WebView2
//! (`dom_win`), and visible contributions render in their own clipped
//! WebView2 child windows of the editor, as the Mac's panel renderers do.
pub use crate::dom_win::MacDomHost;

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

/// Per-extension web storage. InPrivate mode scopes every document instead.
#[derive(Default)]
pub struct StoreDataStores {
    _private: (),
}

/// Warm-panel snapshots shared across hosts; empty on Windows, where a
/// detached panel keeps its live renderer warm instead of a bitmap.
#[derive(Clone, Default)]
pub struct PanelSnapshotCache {
    _private: (),
}
