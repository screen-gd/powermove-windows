//! Windows: Quick Look is macOS-only; previews log `pending` until an
//! equivalent (Explorer preview or an in-app pane) exists.
use std::path::PathBuf;

/// Whether a Quick Look panel is up; never on Windows.
pub fn showing() -> bool {
    false
}
/// Toggle the panel for `files` (path, display name).
pub fn toggle(files: Vec<(PathBuf, String)>) {
    let _ = files;
    pm_shell::pending("quick look");
}
/// Show the panel at the first file.
pub fn show(files: Vec<(PathBuf, String)>) {
    let _ = files;
    pm_shell::pending("quick look");
}
/// Show the panel scrolled to `initial_index`.
pub fn show_at(files: Vec<(PathBuf, String)>, initial_index: usize) {
    let _ = (files, initial_index);
    pm_shell::pending("quick look");
}
