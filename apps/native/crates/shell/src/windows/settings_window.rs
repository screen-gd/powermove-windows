//! Windows counterpart of `settings_window.rs` (the AppKit Settings window
//! chrome). Entry points log `pending` until the Settings window is drawn in
//! GPUI.
use crate::{NativeWindow, pending};

/// The settings window's AppKit chrome; opaque on Windows.
pub struct SettingsChrome;
impl SettingsChrome {
    /// Restyle the sidebar for the current appearance.
    pub fn update_sidebar_appearance(&self) {
        pending("settings chrome");
    }
    /// Focus the sidebar's search field.
    pub fn focus_search(&self) {
        pending("settings chrome");
    }
}

/// The settings page view (`NSView` on macOS).
pub struct NativeView;

/// The GPUI view the settings chrome shows over its scroll view.
pub fn gpui_view(_w: &mut gpui::Window) -> Option<NativeView> {
    pending("settings window");
    None
}
/// Whether `window` is the Settings window.
pub fn is_settings(_window: &NativeWindow) -> bool {
    false
}
/// The settings window's default size (points).
pub fn default_size() -> (f64, f64) {
    (980., 640.)
}
/// The section the window last showed, remembered across opens.
pub fn remembered_section() -> Option<String> {
    None
}
/// Remember `id` as the last-shown section.
pub fn remember_section(_id: &str) {}
