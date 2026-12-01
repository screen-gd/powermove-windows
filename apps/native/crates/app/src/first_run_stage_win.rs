//! Windows: the first-run stage window (`pm_shell::stage`) is macOS-only.
//! Opening reports pending and falls back to the in-window welcome.
use pm_shell::welcome::Frame;
use pm_shell::welcome_view::OnAction;
use std::rc::Rc;

/// A presented stage window; on Windows it is never created.
#[derive(Clone)]
pub struct StageWindow {
    _private: (),
}
impl StageWindow {
    /// Bring the stage in front.
    pub fn activate(&self, _cx: &mut gpui::App) {}
    /// Reframe for the next stage page.
    pub fn set_frame(&self, _frame: Frame, _cx: &mut gpui::App) {}
    /// The stage finished; hand key status to the editor.
    pub fn hand_off(&self, _cx: &mut gpui::App) {}
}
/// Open the stage over `frame`; on Windows reports pending so the caller
/// falls back to the GPUI welcome view.
pub fn open(
    _frame: Frame,
    _on_action: OnAction,
    _intro: bool,
    _quits: bool,
    _on_sound: Rc<dyn Fn(&str, &mut gpui::App)>,
    _cx: &mut gpui::App,
) -> anyhow::Result<StageWindow> {
    pm_shell::pending("first-run stage");
    anyhow::bail!("the first-run stage is macOS-only for now")
}
/// Replay the intro stage (Help › Welcome).
pub fn replay(_cx: &mut gpui::App) {
    pm_shell::pending("first-run stage");
}
