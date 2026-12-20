//! Mac rendering hosts for V8-owned DOM panels. No extension logic runs here.
//! See docs/native/compat-host.md for the shell and remote-DOM integration contract.
mod canvas;
mod capture;
pub use capture::CaptureTicket;
mod contract;
pub use canvas::CanvasFrame;
mod remote_dom;
mod transport;
pub use contract::*;
pub use remote_dom::*;
pub use transport::*;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod dom_win;
#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::*;
#[cfg(target_os = "macos")]
pub use mac::{
    MacDomHost, PanelSnapshotCache, SheetCall, SheetGate, StoreDataStores, set_sheet_gate,
};
#[cfg(target_os = "macos")]
mod panel_cache;
#[cfg(any(target_os = "macos", windows))]
mod panel_document;
#[cfg(any(target_os = "macos", windows))]
mod panel_renderers;
#[cfg(any(target_os = "macos", windows))]
pub use panel_renderers::WARM_PANEL_LIMIT;
#[cfg(target_os = "macos")]
mod panel_slot;
#[cfg(target_os = "macos")]
pub mod visual;
#[cfg(windows)]
pub mod visual_win;

pub mod native_style;
