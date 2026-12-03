//! Settings › General › Appearance (v1's `themeMode`): Match System, Light
//! or Dark for the whole app. The choice is the profile's (kept in the
//! kernel's state, so it lasts across launches) and is applied as the app's
//! own NSAppearance: every window, menu and sheet takes it, and each editor
//! rebuilds its scheme and tokens as it does when the Mac's appearance
//! changes (Settings' window and its icon sets with them). Match System
//! clears it, so the app follows the Mac live.
use pm_kernel::state::StateSnapshot;
use std::cell::RefCell;

/// What the profile asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    System,
    Light,
    Dark,
}

impl Mode {
    /// The profile's choice; anything else (unset, unknown) follows the Mac,
    /// as v1 did.
    pub fn of(state: &StateSnapshot) -> Mode {
        match state.settings.get("themeMode").and_then(pm_model::Value::as_str) {
            Some("light") => Mode::Light,
            Some("dark") => Mode::Dark,
            _ => Mode::System,
        }
    }
}

thread_local! {
    static APPLIED: RefCell<Option<Mode>> = const { RefCell::new(None) };
}

/// Applies the profile's appearance if it changed. Called at launch and on
/// every state change; a development override (`--appearance`) wins.
pub fn follow(state: &StateSnapshot, cx: &mut gpui::App) {
    if std::env::var_os("PM_NATIVE_APPEARANCE").is_some() {
        return;
    }
    let mode = Mode::of(state);
    if APPLIED.with(|a| a.replace(Some(mode))) == Some(mode) {
        return;
    }
    apply_later(mode, cx);
}

/// Sets the app's appearance: every editor window re-tokens to the new
/// scheme and repaints, as the Mac's NSAppearance switch recolours it.
#[cfg(windows)]
pub fn apply_later(mode: Mode, cx: &mut gpui::App) {
    let scheme = match mode {
        Mode::System => None,
        Mode::Light => Some(pm_design::Scheme::Light),
        Mode::Dark => Some(pm_design::Scheme::Dark),
    };
    // Deferred, as the Mac's performBlock: a command handler runs inside its
    // window's update, when re-entering the window fails "window not found".
    cx.defer(move |cx| pm_shell::apply_appearance(scheme, cx));
}
/// See the Windows variant's doc.
#[cfg(target_os = "macos")]
pub fn apply_later(mode: Mode, _cx: &mut gpui::App) {
    use objc2_foundation::NSRunLoop;
    let block = block2::RcBlock::new(move || apply_now(mode));
    let run_loop = NSRunLoop::mainRunLoop();
    unsafe {
        let _: () = objc2::msg_send![&run_loop, performBlock: &*block];
    }
}

#[cfg(target_os = "macos")]
fn apply_now(mode: Mode) {
    use objc2_app_kit::{
        NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication,
    };
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return;
    };
    let name = match mode {
        Mode::System => None,
        Mode::Light => Some(unsafe { NSAppearanceNameAqua }),
        Mode::Dark => Some(unsafe { NSAppearanceNameDarkAqua }),
    };
    let appearance = name.and_then(NSAppearance::appearanceNamed);
    NSApplication::sharedApplication(mtm).setAppearance(appearance.as_deref());
}

#[cfg(test)]
mod tests {
    use super::Mode;

    #[test]
    fn the_profiles_choice_and_match_system_otherwise() {
        let mut state = pm_kernel::state::StateSnapshot::default();
        assert_eq!(Mode::of(&state), Mode::System);
        for (value, mode) in [("light", Mode::Light), ("dark", Mode::Dark), ("system", Mode::System), ("sepia", Mode::System)] {
            std::sync::Arc::make_mut(&mut state.settings)
                .insert("themeMode".into(), pm_model::Value::from(value));
            assert_eq!(Mode::of(&state), mode, "{value}");
        }
    }
}
