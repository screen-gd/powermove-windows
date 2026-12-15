//! Shell contracts run headlessly; AppKit/GPUI presentation is macOS-only.
pub mod agent_launcher;
pub mod strings;
#[cfg(any(target_os = "macos", windows))]
pub mod synthetic_click;
#[cfg(any(target_os = "macos", windows))]
pub mod synthetic_key;
/// Settings › General › "Open projects in": Separate windows (the default,
/// owner 2026-11-25) or Tabs. The app sets it from the setting at launch and
/// whenever it changes; the next project opened follows it.
static TABS_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Projects open as tabs of the window in use (else each in a window of its own).
pub fn tabs_mode() -> bool {
    TABS_MODE.load(std::sync::atomic::Ordering::Relaxed)
}
/// Sets the mode for the projects opened from now on.
pub fn set_tabs_mode(tabs: bool) {
    TABS_MODE.store(tabs, std::sync::atomic::Ordering::Relaxed);
}
pub mod input;
pub mod drag;
pub mod agent_menu;
pub mod area;
#[cfg(any(target_os = "macos", windows))]
pub mod brand;
pub mod control_plane;
pub use control_plane::{
    EditorChromeState, EditorControlPlane, FloatingPanelRect, PanelHeaderOverride,
    StatusBarOverride, ToolbarOverride, UiSnapshot, WorkspaceSummary, capture_ui_snapshot,
    restore_ui_snapshot,
};
pub mod interface_mod;
pub use interface_mod::{ChromeOverrides, INTERFACE_MOD_VERSION, PersistedInterfaceMod};
#[cfg(any(target_os = "macos", windows))]
pub mod ease;
#[cfg(any(target_os = "macos", windows))]
pub mod grade;
#[cfg(any(target_os = "macos", windows))]
pub mod integration;
pub mod keyboard;
pub mod keymap;
#[cfg(any(target_os = "macos", windows))]
pub mod kit;
pub mod layout;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
#[path = "windows/mod.rs"]
mod win;
#[cfg(windows)]
pub(crate) use win::native;
#[cfg(windows)]
pub use win::host::{NativeWindow, editor_hwnds, pending};
#[cfg(windows)]
pub use win::overlay;
#[cfg(windows)]
pub use win::platform_alt_held;
#[cfg(windows)]
pub use win::native_control;
#[cfg(windows)]
pub(crate) use win::toolbar as win_toolbar;
#[cfg(windows)]
pub use win::toolbar::{
    CAPTION, CLOSE_HOVER, caption_button, caption_max, caption_min,
};
#[cfg(windows)]
pub use win::text;
#[cfg(windows)]
pub use win::host::{for_native as host_for_native, for_window as host_for_window};
#[cfg(windows)]
pub use win::{apply_appearance, dialog_hwnds, register_dialog};
#[cfg(windows)]
pub use win::sheet;
#[cfg(windows)]
pub use win::popup;
#[cfg(windows)]
pub use win::chooser;
#[cfg(windows)]
pub(crate) use win as platform;
#[cfg(target_os = "macos")]
pub(crate) use macos as platform;
/// The tokens that do not change with the appearance (sizes, text steps,
/// ink steps, fixed art colours): readable on any thread, without AppKit.
pub fn scale() -> &'static pm_design::Tokens {
    static SCALE: std::sync::OnceLock<pm_design::Tokens> = std::sync::OnceLock::new();
    SCALE.get_or_init(|| pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default()))
}
pub mod host_model;
pub mod menu;
pub mod menu_input;
#[cfg(any(target_os = "macos", windows))]
pub mod motion;
pub mod pill;
#[cfg(target_os = "macos")]
pub mod slot_stage;
#[cfg(target_os = "macos")]
mod native;
#[cfg(target_os = "macos")]
pub mod native_control;
#[cfg(target_os = "macos")]
pub mod native_symbol;
#[cfg(target_os = "macos")]
pub mod glass_bar;
#[cfg(any(target_os = "macos", windows))]
pub mod scopes;
pub mod session;
#[cfg(target_os = "macos")]
pub mod region_pick;
#[cfg(target_os = "macos")]
pub mod window_capture;
#[cfg(target_os = "macos")]
pub mod settings_window;
#[cfg(windows)]
#[path = "windows/settings_window.rs"]
pub mod settings_window;
#[cfg(any(target_os = "macos", windows))]
pub mod icons;
pub mod symbol;
pub mod telemetry;
#[cfg(target_os = "macos")]
pub mod text;
pub mod theme;
pub mod transient;
pub mod ui_ink;
pub mod typing;
#[cfg(any(target_os = "macos", windows))]
pub mod view;
pub mod welcome;
#[cfg(target_os = "macos")]
pub mod welcome_view;
#[cfg(windows)]
#[path = "windows/welcome_view.rs"]
pub mod welcome_view;
pub mod workspace;
#[cfg(target_os = "macos")]
pub use macos::open_editor_tab;
#[cfg(windows)]
pub use win::open_editor_tab;
pub use host_model::{front_restoring, restore_arranging, set_front_restoring};
#[cfg(target_os = "macos")]
pub use native::{composer_passes, window_shown};
#[cfg(target_os = "macos")]
pub use native::agent_chooser::Spec as ChooserSpec;
#[cfg(windows)]
pub use host_model::Spec as ChooserSpec;
#[cfg(windows)]
pub use win::{
    ScreenPixels, agent_menu_windows, any_host, apply_tabs_mode, bring_forward,
    canvas_text::CanvasTextInput,
    capture_agent_picker, capture_window_image, end_sheets,
    check_palette_typing, check_view3d, editor_window_tabbing, flush_typing,
    front_window_id, history_titles, live_window_ids, native_color, popover_frame,
    quit_blocker_window, region_pick, request_close, resize_from_top,
    screen_pixels,
    send_menu_command, set_extension_menus, set_quit_hook, set_viewer_menu, set_viewer_preference,
    settings,
    show_in_tab_group, system_accent, viewer_preference, viewer_slot,
    viewer_window, window_backdrop, window_shown,
};
#[cfg(target_os = "macos")]
pub use native::{
    ExtensionAddMenuItem, ExtensionMenuItem, ExtensionMenuSection, ExtensionToolbarItem,
    ExtensionToolbarMod, bring_forward, install_menus, on_menus_installed,
    quit_blocker_window, set_extension_menus, set_quit_hook, show_in_tab_group,
};
#[cfg(target_os = "macos")]
pub(crate) use macos::open_settings;
#[cfg(windows)]
pub(crate) use win::open_settings;
#[cfg(target_os = "macos")]
pub use macos::{
    Finish, Gate, OpenUrls, left_button_held, open_editor, run, run_gated, run_integrated,
    set_synthetic_button_held,
    run_with_device, smoke, tokens,
};
#[cfg(windows)]
pub use win::{
    Finish, Gate, OpenUrls, forward_to_running, instance_key, left_button_held,
    listen_for_instances,
    open_editor, run, run_gated, run_integrated, run_with_device, set_synthetic_button_held, smoke, tokens,
};
#[cfg(all(target_os = "macos", debug_assertions))]
pub use macos::capture_app;
#[cfg(all(windows, debug_assertions))]
pub use win::capture_app;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub use native::{ToolbarControlProbe, ToolsGeometry, probe_toolbar_with_controls, tools_geometry, probe_toolbar_source};
#[cfg(target_os = "macos")]
pub use native::{
    AgentStatus, viewer_preference, set_viewer_preference, apply_tabs_mode, editor_window_tabbing, front_window_id,
    live_window_ids, opens_in_place, project_menu_entries,
    ADD, Command, ExportActivity, FlowchartRow, TaskStatus, Host, MenuEntry, SHAPES, accent_color, agent_menu_windows,
    capture_agent_picker, check_palette_typing, check_view3d, document_subtitle, flush_typing, history_titles, native_color, popover_frame, popover_frame_with_controls, request_close, resize_from_top,
    send_menu_command, system_accent, viewer_slot, viewer_window, window_backdrop,
    zoom_limit,
};

#[cfg(windows)]
pub use win::native::{
    ADD, ADD_3D, AgentStatus, Command, ExportActivity, ExtensionAddMenuItem,
    ExtensionMenuItem, ExtensionMenuSection, ExtensionToolbarItem, ExtensionToolbarMod,
    FlowchartRow, Host, MenuEntry, SHAPES, TaskStatus, document_subtitle,
    opens_in_place, project_menu_entries, zoom_limit,
};
#[cfg(all(test, target_os = "macos"))]
mod utility_capture_tests;

/// Runs `f` inside an autoreleasepool on macOS; a plain call on Windows (the
/// pool argument it hands `f` is unit there).
#[cfg(target_os = "macos")]
pub(crate) fn autoreleasepool<R>(f: impl FnOnce(()) -> R) -> R {
    objc2::rc::autoreleasepool(|_| f(()))
}
/// Runs `f` inside an autoreleasepool on macOS; a plain call on Windows (the
/// pool argument it hands `f` is unit there).
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn autoreleasepool<R>(f: impl FnOnce(()) -> R) -> R {
    f(())
}

/// The renderer a headless capture test attaches: Metal on macOS. Windows
/// has no headless renderer (gpui_windows draws into HWND swapchains), so
/// tests that need pixels stay macOS-only; layout-only tests get `None`.
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn headless_renderer() -> Option<Box<dyn gpui::PlatformHeadlessRenderer>> {
    Some(Box::new(gpui_apple::metal_renderer::MetalHeadlessRenderer::new()))
}
/// See the macOS variant.
#[cfg(all(test, windows))]
#[allow(dead_code)]
pub(crate) fn headless_renderer() -> Option<Box<dyn gpui::PlatformHeadlessRenderer>> {
    None
}

// Keep pure model and headless dock regressions available under `cargo test --lib`.
// The standalone native-window harnesses are intentionally separate.
#[cfg(test)]
extern crate self as pm_shell;
#[cfg(test)]
#[path = "../tests/models.rs"]
mod regression_models;
#[cfg(test)]
#[path = "../tests/shell2.rs"]
mod regression_shell2;
#[cfg(test)]
#[path = "../tests/shell3.rs"]
mod regression_shell3;
#[cfg(test)]
#[path = "../tests/docking_electron.rs"]
mod regression_docking_electron;
#[cfg(test)]
#[path = "../tests/docking_main.rs"]
mod regression_docking_main;
#[cfg(test)]
#[path = "../tests/docking_feel.rs"]
mod regression_docking_feel;
#[cfg(test)]
#[path = "../tests/dock_scroll.rs"]
mod regression_dock_scroll;
#[cfg(target_os = "macos")]
pub mod stage;
#[cfg(target_os = "macos")]
pub mod wave;
