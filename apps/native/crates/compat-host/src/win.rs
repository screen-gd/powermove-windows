//! Windows shell of the DOM host. The document runs in a WebView2
//! (`dom_win`); what stays pending is the in-window panel pixel path
//! (renderers) and a few captures, which report `pending` once and answer
//! with their neutral values.
pub use crate::dom_win::MacDomHost;

/// A capture that can never complete: the renderer path doesn't run here.
pub(crate) fn unsupported_ticket<T>() -> crate::CaptureTicket<T> {
    let (sender, ticket) = crate::capture::ticket();
    drop(sender);
    ticket
}

pub(crate) fn pending(name: &'static str) {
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

/// Per-extension web storage. InPrivate mode scopes every document instead.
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
