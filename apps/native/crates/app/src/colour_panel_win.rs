//! Windows: `NSColorPanel` is macOS-only. `font_families` answers from
//! DirectWrite (empty until wired); pickers resolve `None` via `pending`.
use crate::platform::Native;

/// Installed font family names for the font picker.
pub fn font_families() -> Vec<String> {
    pm_shell::pending("font families");
    Vec::new()
}
/// The colour panel choosing `initial`; resolves `None` (cancelled) for now.
pub fn choose(
    _initial: Option<u32>,
    _parent: Option<Native>,
) -> async_channel::Receiver<Option<String>> {
    pm_shell::pending("colour panel");
    let (tx, rx) = async_channel::bounded(1);
    let _ = tx.try_send(None);
    rx
}
/// The screen sampler's pick; resolves `None` for now.
pub fn sample() -> async_channel::Receiver<Option<String>> {
    pm_shell::pending("colour sampler");
    let (tx, rx) = async_channel::bounded(1);
    let _ = tx.try_send(None);
    rx
}
