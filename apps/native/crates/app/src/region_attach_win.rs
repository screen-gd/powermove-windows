//! The Windows picker's GPUI readback: the frame already painted for the
//! editor, handed to the shell pick at the moment its area was chosen.
use gpui::Window;

/// Freezes the shell pick with the window's existing rendered scene; no
/// extra frame is drawn for the capture.
pub(crate) fn freeze(
    editor: &pm_shell::NativeWindow,
    answers: &async_channel::Receiver<pm_shell::region_pick::Picked>,
    window: &mut Window,
) {
    pm_shell::region_pick::freeze(
        editor,
        answers,
        window.render_to_image().map_err(|_| {
            "Powermove couldn't read its window. Try Capture Window again.".to_owned()
        }),
    );
}
