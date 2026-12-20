//! Windows Settings chrome: the sidebar, search field and back/forward the
//! AppKit `SettingsChrome` provides (`shell/src/settings_window.rs`), all in
//! GPUI inside the window `builtins.rs` already opens (`WindowKind::Normal`).
//! `SettingsChrome` is the shared state `SurfaceWindow`'s render draws and
//! the event channel `settings_window::install` drains — the same contract
//! the AppKit chrome keeps.
use crate::NativeWindow;
use crate::win::host::Host;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn st() -> pm_design::Settings {
    crate::scale().settings
}
/// The sidebar's width (fixed; the sidebar does not collapse).
pub fn sidebar_width() -> f32 {
    st().sidebar
}
/// A section row's height.
pub fn sidebar_row() -> f32 {
    st().sidebar_row
}
/// The tile's side in a sidebar row.
pub fn sidebar_tile() -> f32 {
    st().sidebar_tile
}
/// The selection's inset from the sidebar's sides.
pub fn sidebar_inset() -> f32 {
    st().sidebar_inset
}
/// The selection's corner, concentric with the tile's.
pub fn selection_radius() -> f32 {
    st().selection_radius()
}
/// The inset around a tile inside the selected row, on every side.
pub fn tile_inset() -> f32 {
    st().tile_inset()
}

/// The window's default size (points); the height is remembered by GPUI.
pub fn default_size() -> (f64, f64) {
    let s = st();
    (s.window_width as f64, s.window_default_height as f64)
}
pub fn min_size() -> (f64, f64) {
    let s = st();
    (s.window_width as f64, s.window_height as f64)
}

/// One row of the sidebar.
#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    pub id: String,
    pub title: String,
    pub account_name: Option<String>,
    /// The signed-in account's email, under its name on the account row.
    pub account_email: Option<String>,
    /// A search is on and nothing in this section matches it.
    pub dim: bool,
}

/// What the person did in the window's chrome.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Select(String),
    Search(String),
    Escape,
    Back,
    Forward,
}

/// The sidebar's named groups. The app's own pages come first, unnamed; a
/// section not listed here belongs with them.
pub fn group_of(id: &str) -> Option<&'static str> {
    match id {
        "providers" | "agents" | "transcription" => Some("Agents & Providers"),
        "extensions" | "privacy" | "about" => Some("Powermove"),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    Section(Section),
    /// The air under the account row.
    Gap,
    /// A group's name.
    Header(&'static str),
}

/// The rows the sidebar lists for `sections`: the account, then each group
/// under its name.
pub fn rows(sections: &[Section]) -> Vec<Row> {
    let mut rows = vec![];
    let mut group = None;
    for (i, s) in sections.iter().enumerate() {
        if i > 0 && sections[i - 1].id == "account" {
            rows.push(Row::Gap);
        }
        if s.id != "account" {
            let next = group_of(&s.id);
            if next.is_some() && next != group {
                rows.push(Row::Header(next.unwrap_or_default()));
            }
            group = next;
        }
        rows.push(Row::Section(s.clone()));
    }
    rows
}

/// The chrome's mutable state, read by `SurfaceWindow`'s render.
#[derive(Default)]
pub struct State {
    pub sections: Vec<Section>,
    pub active: String,
    pub search: String,
    /// `focus_search` asked for the field: the next paint focuses it once.
    pub want_search_focus: bool,
}

/// The Settings window's chrome handle: shared sidebar state plus the event
/// channel `install` drains into `settings_intent` (the AppKit chrome's
/// `tx` contract, verbatim).
pub struct SettingsChrome {
    pub state: Rc<RefCell<State>>,
    tx: async_channel::Sender<Event>,
}
impl SettingsChrome {
    pub fn new(tx: async_channel::Sender<Event>) -> Self {
        Self {
            state: Rc::new(RefCell::new(State::default())),
            tx,
        }
    }
    /// The sidebar as the page now is (`chrome.show`).
    pub fn show(&self, sections: &[Section], active: &str) {
        let mut s = self.state.borrow_mut();
        s.sections = sections.to_vec();
        s.active = active.to_owned();
    }
    /// The field's text as the panel last said it (`chrome.set_search`).
    pub fn set_search(&self, query: &str) {
        self.state.borrow_mut().search = query.to_owned();
    }
    /// An act in the chrome: a section pick, a search, Escape, Back/Forward.
    pub fn send(&self, event: Event) {
        let _ = self.tx.try_send(event);
    }
    /// Focus the sidebar's search field (the next paint takes it).
    pub fn focus_search(&self) {
        self.state.borrow_mut().want_search_focus = true;
    }
    /// Appearance changed: GPUI rows read tokens each paint, so nothing to do.
    pub fn update_sidebar_appearance(&self) {}
}

thread_local! {
    /// The Settings window's HWND (there is at most one, PM-375).
    static SETTINGS_HWND: Cell<isize> = const { Cell::new(0) };
    /// The editor host whose commands and pop-ups serve Settings.
    static OWNER: RefCell<Option<std::rc::Weak<RefCell<Host>>>> = const { RefCell::new(None) };
    /// The section the window last showed, remembered across opens.
    static SECTION: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The settings window's view: on Windows it is the GPUI window itself, so
/// `gpui_view` yields its HWND for `is_settings`/`install` bookkeeping.
pub struct NativeView(pub NativeWindow);

/// The GPUI view the settings chrome draws: the window's own root. The HWND
/// is remembered for `is_settings`.
pub fn gpui_view(w: &mut gpui::Window) -> Option<NativeView> {
    let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(w).ok()?.as_raw() else {
        return None;
    };
    let hwnd = windows::Win32::Foundation::HWND(handle.hwnd.get() as *mut _);
    SETTINGS_HWND.with(|h| h.set(handle.hwnd.get()));
    Some(NativeView(NativeWindow(hwnd)))
}

/// Associate the Settings window with its owning editor host: controls in
/// the window use that host for commands and pop-ups although the window
/// itself has no host registration.
pub fn bind_owner(view: &NativeView, host: &Rc<RefCell<Host>>) {
    SETTINGS_HWND.with(|h| h.set(view.0 .0 .0 as isize));
    OWNER.with(|owner| *owner.borrow_mut() = Some(Rc::downgrade(host)));
}

/// Remove the owner association once this host's Settings window closes;
/// another host's newer association is left untouched.
pub fn unbind_owner(host: &Rc<RefCell<Host>>) {
    OWNER.with(|owner| {
        let current = owner.borrow().as_ref().and_then(|weak| weak.upgrade());
        if current.is_none_or(|current| Rc::ptr_eq(&current, host)) {
            owner.borrow_mut().take();
            SETTINGS_HWND.with(|h| h.set(0));
        }
    });
}

/// The owning editor host when `window` is the live Settings window. A dead
/// weak owner is cleared here so a later open never follows a stale window.
pub(crate) fn owner(window: &gpui::Window) -> Option<Rc<RefCell<Host>>> {
    let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw() else {
        return None;
    };
    if SETTINGS_HWND.with(|h| h.get()) != handle.hwnd.get() {
        return None;
    }
    let host = OWNER.with(|owner| owner.borrow().as_ref().and_then(|weak| weak.upgrade()));
    if host.is_none() {
        OWNER.with(|owner| owner.borrow_mut().take());
        SETTINGS_HWND.with(|h| h.set(0));
    }
    host
}

/// Whether `window` is the Settings window.
pub fn is_settings(window: &NativeWindow) -> bool {
    SETTINGS_HWND.with(|h| h.get()) == window.0 .0 as isize
}
/// The Settings window's HWND for captures (`None` while none is open).
pub fn settings_hwnd() -> Option<NativeWindow> {
    let raw = SETTINGS_HWND.with(|h| h.get());
    (raw != 0).then(|| NativeWindow(windows::Win32::Foundation::HWND(raw as *mut _)))
}

/// The section the window last showed, remembered across opens.
/// `PM_NATIVE_SETTINGS_PAGE` pins it for review captures.
pub fn remembered_section() -> Option<String> {
    #[cfg(debug_assertions)]
    if let Ok(page) = std::env::var("PM_NATIVE_SETTINGS_PAGE") {
        return Some(page);
    }
    SECTION.with(|s| s.borrow().clone())
}
/// Remember `id` as the last-shown section.
pub fn remember_section(id: &str) {
    SECTION.with(|s| *s.borrow_mut() = Some(id.to_owned()));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Settings ownership and pop-up fallback are keyed by the exact HWND,
    /// not by any window-like value.
    #[test]
    fn settings_window_identity_uses_the_exact_hwnd() {
        let hwnd = windows::Win32::Foundation::HWND(42_isize as *mut _);
        SETTINGS_HWND.with(|cell| cell.set(42));
        assert!(is_settings(&NativeWindow(hwnd)));
        assert_eq!(settings_hwnd(), Some(NativeWindow(hwnd)));
        let other = windows::Win32::Foundation::HWND(43_isize as *mut _);
        assert!(!is_settings(&NativeWindow(other)));
        SETTINGS_HWND.with(|cell| cell.set(0));
    }

    /// The sidebar keeps the account first and starts a named group only at
    /// its first row.
    #[test]
    fn settings_sidebar_rows_group_sections_once() {
        let section = |id: &str| Section {
            id: id.into(),
            title: id.into(),
            account_name: None,
            account_email: None,
            dim: false,
        };
        let rows = rows(&[
            section("account"),
            section("general"),
            section("providers"),
            section("agents"),
        ]);
        assert!(matches!(rows[1], Row::Gap));
        assert!(matches!(rows[3], Row::Header("Agents & Providers")));
        assert_eq!(
            rows.iter().filter(|row| matches!(row, Row::Header(_))).count(),
            1
        );
    }
}
