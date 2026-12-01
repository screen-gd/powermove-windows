//! Windows: `UNUserNotificationCenter` is macOS-only. The sink and hooks the
//! builtins/runtime need exist; delivery logs `pending`.
use gpui::App;
use pm_services::surface_backing::authorization::Authorization;
use std::sync::Arc;

/// Notification permission; nothing is wired on Windows yet.
pub fn status() -> Authorization {
    pm_shell::pending("notification status");
    Authorization::NotDetermined
}
/// Where the agent runtime drops completion notices; dropped on Windows.
pub fn sink(_window_key: u64) -> Arc<pm_builtins::NoticeSink> {
    Arc::new(|_notice| {
        pm_shell::pending("agent notice");
    })
}
/// Installs the app delegate's notification center hook.
pub fn install(_cx: &mut App) {
    pm_shell::pending("notifications install");
}
/// Toast for a finished export.
pub fn export_finished(_success: bool, _body: &str, _cx: &mut App) {
    pm_shell::pending("export notification");
}
