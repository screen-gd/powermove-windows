//! Windows stand-in for the `gpui_macos` paths shared code reaches:
//! `use crate::gpui_macos_win as gpui_macos;` keeps those call sites working.
//! Tracing (`feel`, `launch`) is inert; child-window and drop hooks map to
//! Windows behavior, and native text exposes the shared event vocabulary.
pub mod feel {
    /// The feel/trace feed is macOS-side for now.
    pub fn enabled() -> bool {
        false
    }
    /// Host seconds, the same clock shape as `feel::now` on macOS.
    pub fn now() -> f64 {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed().as_secs_f64()
    }
    pub fn note(_now: f64, _kind: &str) {}
    pub fn note_now(_kind: &str) {}
    pub fn observe<F, G>(_frame: F, _input: G) {}
}
pub mod launch {
    pub fn enabled() -> bool {
        false
    }
    pub fn mark(_label: &str) {}
    pub fn arm_present(_label: &str) {}
}
pub mod child_window {
    /// Sheets are never held: Windows has no inactive-app sheet queue yet.
    pub fn would_hold() -> bool {
        false
    }
    /// No deferred-until-shown child windows: the work runs at once.
    pub fn when_shown(work: impl FnOnce() + 'static) {
        work();
    }
    /// Sheets are in-window overlays on Windows: they draw whenever the
    /// editor paints, so there is no inactive-app queue to hold them in.
    pub fn hold_sheets_while_inactive(_hold: bool) {}
    /// Raise `window` only while this app owns the foreground: a sheet or
    /// alert finishing may raise its owner, but never steals activation
    /// from another app (AppKit's `orderFront` while already active).
    pub fn raise_if_active(window: &crate::platform::Native) {
        use windows::Win32::UI::WindowsAndMessaging::{
            BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId,
            SetForegroundWindow,
        };
        unsafe {
            let foreground = GetForegroundWindow();
            let mut pid = 0u32;
            let _ = GetWindowThreadProcessId(foreground, Some(&mut pid));
            if pid == std::process::id() {
                let _ = BringWindowToTop(window.0);
                let _ = SetForegroundWindow(window.0);
            }
        }
    }
}
/// A held file-drop session (`ReceivedDrop` on macOS). Windows drops arrive
/// finished, so the guard is a no-op token.
    #[derive(Debug)]
    pub struct ReceivedDrop;
    impl ReceivedDrop {
        /// Session drops don't exist yet; callers get a token to hold.
        pub fn for_paths(_paths: &[std::path::PathBuf]) -> Option<Self> {
            Some(Self)
        }
        /// This drop owns `path` (a session drop, not an external one).
        /// Windows drops arrive complete — nothing is a session drop.
        pub fn owns(&self, _path: &std::path::Path) -> bool {
            false
        }
        /// Keep `paths` claimed by this drop. Windows drops are already
        /// landed when they arrive; there is nothing in flight to keep.
        pub fn keep(&self, _paths: &[std::path::PathBuf]) {}
    }
/// Drops arrive finished on Windows: nothing is mid-flight to clear.
pub fn clear_incoming_drops(_dir: &std::path::Path) -> std::io::Result<()> {
    Ok(())
}

/// The native text event stream (verbatim variants from macOS). Windows
/// editing uses `pm_shell::CanvasTextInput`, so there is no `NativeTextSlot`.
pub mod native_text {
    #[derive(Clone, Debug, PartialEq)]
    pub enum TextEvent {
        Changed(String),
        Committed(String),
        Cancelled,
        /// Canvas only: the selected UTF-16 range changed.
        Selection { start: usize, end: usize },
        /// Canvas only: an editing chord the host handles.
        Key(&'static str),
        /// Canvas only: the editor lost first responder.
        Blurred,
        /// Return in a composer, with the text as typed.
        Submitted(String),
    }
}
