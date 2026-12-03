//! Windows: update checks (Sparkle) and the What's-New sheet are macOS-only.
//! Version reporting is real; checks and presentation log `pending`.
use crate::platform::Native;
use gpui::App;
use std::path::PathBuf;

pub const RELEASES_PAGE: &str = "https://github.com/iterative-computer/powermove/releases";
pub const PRODUCTION_ID: &str = "com.zellzoi.powermove";

/// The running build's version; on macOS this reads the bundle's
/// CFBundleShortVersionString, here the crate version baked at build time.
pub fn current_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}
/// Post-launch update check and What's-New presentation. Windows ships no
/// updater yet: no check runs, and the menu hides "Check for Updates…".
pub fn after_launch(_profile: PathBuf, _window: Native, _cx: &mut App) {}
/// "Check for Updates..." — no Windows updater; unreachable (menu hides it).
pub fn check_now(_profile: PathBuf, _window: Native, _cx: &mut App) {}
/// "What's New" on demand.
pub fn show_whats_new(_profile: PathBuf, _window: Native, _cx: &mut App) {
    pm_shell::pending("whats new sheet");
}
