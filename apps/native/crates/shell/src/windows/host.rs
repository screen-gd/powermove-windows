//! Windows `Host`: the per-window bridge the GPUI editor talks to, mirroring
//! the AppKit `native::Host`. The Win32 chrome (toolbar, tab strip, menus,
//! sheets, native panels) is not built yet; methods that need it call
//! [`pending`], which logs `windows-port: pending <name>` once per name.
use crate::host_model::{
    Command, ExportActivity, MenuEntry, MenuState, NativePanelGeometry, TaskStatus,
};
use pm_design::Tokens;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    IsZoomed, SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow, SetWindowPos,
};

thread_local! {
    static HOSTS: RefCell<HashMap<isize, std::rc::Weak<RefCell<Host>>>> = RefCell::new(HashMap::new());
}

/// The HWNDs of installed editor windows, for off-thread helpers
/// (`FlashWindowEx`, dialogs) that can't see the thread-local registry.
static EDITOR_HWNDS: std::sync::Mutex<Vec<isize>> = std::sync::Mutex::new(Vec::new());
/// Every installed editor HWND (registration survives Host drops).
pub fn editor_hwnds() -> Vec<HWND> {
    EDITOR_HWNDS
        .lock()
        .map(|list| list.iter().map(|&h| HWND(h as *mut _)).collect())
        .unwrap_or_default()
}
/// The Host for an HWND, same lookup `for_window` does with a GPUI window.
pub fn for_hwnd(hwnd: HWND) -> Option<Rc<RefCell<Host>>> {
    HOSTS.with(|hosts| hosts.borrow().get(&(hwnd.0 as isize)).and_then(|w| w.upgrade()))
}
/// The Host behind a `NativeWindow` handle.
pub fn for_native(window: &NativeWindow) -> Option<Rc<RefCell<Host>>> {
    for_hwnd(window.0)
}
/// Every live Host (editors, dialogs), unordered.
pub(crate) fn all() -> Vec<Rc<RefCell<Host>>> {
    HOSTS.with(|hosts| {
        hosts
            .borrow()
            .values()
            .filter_map(|weak| weak.upgrade())
            .collect()
    })
}

/// The Host that installed this window's chrome (`Host::install`), for
/// app-side callers that hold only the GPUI window.
pub fn for_window(window: &gpui::Window) -> Option<Rc<RefCell<Host>>> {
    let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window)
        .ok()?
        .as_raw()
    else {
        return None;
    };
    HOSTS.with(|hosts| {
        hosts
            .borrow()
            .get(&handle.hwnd.get())
            .and_then(|weak| weak.upgrade())
    })
}

/// Logs `windows-port: pending <name>` once per name: the gaps stay visible
/// until the Win32 chrome behind each lands.
pub fn pending(name: &'static str) {
    thread_local! {
        static SEEN: RefCell<HashSet<&'static str>> = RefCell::new(HashSet::new());
    }
    if SEEN.with(|s| s.borrow_mut().insert(name)) {
        eprintln!("windows-port: pending {name}");
    }
}

/// The window's HWND, standing in for macOS's `Retained<NSWindow>` so callers
/// can hand `host.window` to platform helpers on either OS.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NativeWindow(pub HWND);

/// Converts a physical `RECT` to the logical (point) frame the session stores,
/// as `Host::frame` reports on macOS (positions are platform-scaled).
pub struct Host {
    hwnd: HWND,
    /// Same role as macOS's `Host.window`: the native handle callers pass to
    /// windows/dialog helpers.
    pub window: NativeWindow,
    /// Logical points per physical pixel (the window's DPI scale).
    scale: f64,
    sender: async_channel::Sender<Command>,
    window_id: Cell<u64>,
    /// Document title and state line (`set_document_metadata`).
    document: RefCell<(String, String)>,
    /// The pages open in the strip (Settings, the Store): id and title, and
    /// the one showing over the project, if any.
    pages: RefCell<(Vec<(String, String)>, Option<usize>)>,
    /// Home is showing over the project (`set_home`).
    home: Cell<bool>,
    pub tokens: Tokens,
    pub viewer_rect: Rc<Cell<Option<crate::layout::Rect>>>,
    /// Studio 3D views: 1, 2 or 4 panes.
    pub viewer_split: Cell<u8>,
    pub viewer_tiles: Rc<RefCell<Vec<crate::layout::Rect>>>,
    /// Whether the viewer slot's bottom corners are its panel's.
    pub viewer_corners: Cell<[bool; 2]>,
    pub splitter_focus: bool,
    pub keyboard_control_focus: Cell<bool>,
    pub extension_toolbar_context: Cell<bool>,
    pub canvas_focus: Cell<bool>,
    /// The project this window showed when the app last ran.
    pub restored_project: Option<(String, bool)>,
    /// This window was in front when the app last ran.
    pub restored_front: bool,
    /// The pages open in this window's strip at the last quit.
    pub restored_pages: Vec<String>,
    /// The restored project's name as the window last showed it.
    pub restored_name: Option<String>,
    /// The crop the viewer's raster shows of the composition (macOS layer
    /// staging writes it; Windows keeps the flag for parity).
    pub viewer_crop: Rc<Cell<Option<[u32; 4]>>>,
    /// The GPUI content view stand-in (an `NSView *` on macOS, a raw handle
    /// value on Windows) native panels install under.
    pub gpui: isize,
    /// Studio panes flying out/in while the layout animates.
    pub studio_flying: Rc<Cell<bool>>,
    /// Extension-contributed palette/menu choices.
    pub contributed_choices: Vec<crate::transient::Choice>,
    /// Native panels (extension pages) shown through the window.
    pub native_panels: Rc<RefCell<Vec<(String, crate::layout::Rect)>>>,
    /// Their clip rects, same order.
    pub native_panel_clips: Rc<RefCell<Vec<(String, crate::layout::Rect)>>>,
    /// Their fade progress (open/close), same order.
    pub native_panel_fades: Rc<RefCell<Vec<(String, [f64; 2])>>>,
    /// Page-contributed native styling, applied per theme.
    pub native_style: Option<Rc<dyn Fn(&Tokens)>>,
    /// Whether a hosted page still settles (a sheet, an upload).
    pub native_pending: Option<Rc<dyn Fn() -> bool>>,
    /// Presents hosted-page geometry at (w, h); whether it kept the region.
    pub native_present: Option<Rc<dyn Fn(f64, f64) -> bool>>,
    /// Accessibility stand-ins for hosted pages (window handles on Windows).
    pub native_accessibility: Vec<isize>,
    /// The viewer's latest presented frame as a GPUI image: on Windows phase
    /// 1 the engine hands frames to the app as CPU pictures
    /// (`PresentedFrame`), which the shell view paints in the viewer hole.
    pub presented_frame: RefCell<Option<std::sync::Arc<gpui::RenderImage>>>,
    /// The viewer's latest presented frame as shared GPU handles, painted
    /// through `surface()` when the engine's GPU presentation is on (the
    /// same adapter reported to `prefer_gpu_present`); `presented_frame`
    /// holds the CPU fallback.
    pub presented_gpu: RefCell<Option<gpui::WindowsSharedFrame>>,
    /// The toolbar's export pill (a `set_export_progress`), if one runs.
    pub export_activity: RefCell<Option<ExportActivity>>,
    /// The toolbar's task pill (a `set_task`), if one runs.
    pub task: RefCell<Option<TaskStatus>>,
    /// The agent button's status (a `set_agent_status`).
    pub agent_status: RefCell<crate::host_model::AgentStatus>,
    /// Bumped per `begin_agent_undo`: the version a pending undo is checked
    /// against, so a newer begin supersedes the older snapshot.
    pub agent_undo_version: Cell<u64>,
    /// Settings › Shortcuts is taking a key: the next key-down is sent as
    /// `shortcuts.recorded` instead of running anything.
    pub recording: Cell<bool>,
    /// Whether the agent button shows (project open, panel visible).
    pub agent_button_context: Cell<(bool, bool)>,
    /// Asks of the GPUI pop-up surface (`crate::win::popup`), drained by
    /// the editor's render pass.
    pub popup_requests: RefCell<Vec<crate::win::popup::Request>>,
    /// Palette recents (`PowermovePaletteRecents`): in-memory on Windows.
    pub palette_recents: RefCell<Vec<String>>,
    /// The last `publish_menu_state`, for the Alt menubar row.
    pub menu_state: RefCell<Option<MenuState>>,
    /// The Alt/F10 menubar row is showing.
    pub menubar_open: Cell<bool>,
    /// The profile this window presents (`set_model_picker_profile`).
    pub model_picker_profile: RefCell<Option<std::path::PathBuf>>,
    /// `set_receiving_drops` level (gpui_windows always accepts drops;
    /// tracked so callers read back what they asked).
    pub receiving_drops: usize,
    /// Each menu title's anchor point (window px) while the row is up,
    /// recorded during paint for Alt+letter opens.
    pub menubar_anchors: RefCell<Vec<(String, f32, f32)>>,
    /// The sheet overlay currently presented on this window (a Mac sheet:
    /// one at a time, attached under the toolbar).
    pub sheet: RefCell<Option<crate::win::sheet::Open>>,
    /// The canvas/timeline overlays' shared state (playhead, trail, marks,
    /// skimmer, gizmo, frame outline), painted by the shell view.
    pub overlay: Rc<RefCell<super::overlay::Overlay>>,
    /// The toolbar's Edit-Points mode (`toolEditPoints`/`toolBend`/`toolCut`).
    pub vector_points: Cell<bool>,
    /// The shape tool variant the toolbar's shape segment shows.
    pub shape_variant: RefCell<String>,
    /// The viewer's caption label (`set_viewer_label`).
    pub viewer_label: RefCell<String>,
    /// The live-region text a screen reader announces next paint
    /// (`v4_native::announce`; VoiceOver on macOS, a UIA Status node's
    /// changing name here).
    pub announce: RefCell<String>,
}

impl Host {
    pub fn install(
        w: &gpui::Window,
        t: Tokens,
    ) -> (Rc<RefCell<Self>>, async_channel::Receiver<Command>) {
        let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(w)
            .expect("gpui window handle")
            .as_raw()
        else {
            panic!("Windows required")
        };
        let hwnd = HWND(handle.hwnd.get() as *mut _);
        let scale = unsafe { GetDpiForWindow(hwnd) } as f64 / 96.;
        let (sender, rx) = async_channel::unbounded();
        let host = Rc::new(RefCell::new(Self {
            hwnd,
            window: NativeWindow(hwnd),
            scale,
            sender,
            window_id: Cell::new(0),
            document: RefCell::new((String::new(), String::new())),
            pages: RefCell::new((Vec::new(), None)),
            home: Cell::new(false),
            tokens: t,
            viewer_rect: Rc::new(Cell::new(None)),
            viewer_split: Cell::new(1),
            viewer_tiles: Rc::new(RefCell::new(Vec::new())),
            viewer_corners: Cell::new([true, true]),
            splitter_focus: false,
            keyboard_control_focus: Cell::new(false),
            extension_toolbar_context: Cell::new(false),
            canvas_focus: Cell::new(false),
            restored_project: None,
            restored_front: false,
            restored_pages: Vec::new(),
            restored_name: None,
            viewer_crop: Rc::new(Cell::new(None)),
            gpui: hwnd.0 as isize,
            studio_flying: Rc::new(Cell::new(false)),
            contributed_choices: Vec::new(),
            native_panels: Rc::new(RefCell::new(Vec::new())),
            native_panel_clips: Rc::new(RefCell::new(Vec::new())),
            native_panel_fades: Rc::new(RefCell::new(Vec::new())),
            native_style: None,
            native_pending: None,
            native_present: None,
            native_accessibility: Vec::new(),
            presented_frame: RefCell::new(None),
            presented_gpu: RefCell::new(None),
            export_activity: RefCell::new(None),
            task: RefCell::new(None),
            agent_status: RefCell::new(crate::host_model::AgentStatus::default()),
            agent_undo_version: Cell::new(0),
            recording: Cell::new(false),
            agent_button_context: Cell::new((false, false)),
            popup_requests: RefCell::new(Vec::new()),
            palette_recents: RefCell::new(Vec::new()),
            menu_state: RefCell::new(None),
            menubar_open: Cell::new(false),
            model_picker_profile: RefCell::new(None),
            overlay: Rc::new(RefCell::new(super::overlay::Overlay::default())),
            vector_points: Cell::new(false),
            shape_variant: RefCell::new(String::new()),
            viewer_label: RefCell::new(String::new()),
            announce: RefCell::new(String::new()),
            receiving_drops: 1,
            menubar_anchors: RefCell::new(vec![]),
            sheet: RefCell::new(None),
        }));
        HOSTS.with(|hosts| {
            hosts
                .borrow_mut()
                .insert(handle.hwnd.get(), Rc::downgrade(&host));
        });
        if let Ok(mut list) = EDITOR_HWNDS.lock()
            && !list.contains(&handle.hwnd.get())
        {
            list.push(handle.hwnd.get());
        }
        (host, rx)
    }

    /// The window's frame in logical points `[x, y, w, h]`, top-left origin.
    pub fn frame(&self) -> [f64; 4] {
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut rect) }.is_err() {
            return [0.; 4];
        }
        let s = self.scale;
        [
            rect.left as f64 / s,
            rect.top as f64 / s,
            (rect.right - rect.left) as f64 / s,
            (rect.bottom - rect.top) as f64 / s,
        ]
    }

    /// The window's title as the system has it.
    pub fn title(&self) -> String {
        unsafe {
            let len = GetWindowTextLengthW(self.hwnd);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; len as usize + 1];
            let n = GetWindowTextW(self.hwnd, &mut buf);
            String::from_utf16_lossy(&buf[..n as usize])
        }
    }

    /// The window's DPI scale (logical points per physical pixel).
    pub fn scale(&self) -> f64 {
        self.scale
    }

    pub fn focus(&self) {
        unsafe {
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    pub fn is_key(&self) -> bool {
        unsafe { GetForegroundWindow() == self.hwnd }
    }

    /// Whether the window is maximised (the caption button shows Restore).
    pub fn is_zoomed(&self) -> bool {
        unsafe { IsZoomed(self.hwnd).as_bool() }
    }

    /// Fullscreen when the window covers its monitor's full bounds.
    pub fn is_fullscreen(&self) -> bool {
        unsafe {
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST), &mut info)
                .as_bool()
            {
                return false;
            }
            let mut rect = RECT::default();
            if GetWindowRect(self.hwnd, &mut rect).is_err() {
                return false;
            }
            let m = info.rcMonitor;
            rect.left <= m.left
                && rect.top <= m.top
                && rect.right >= m.right
                && rect.bottom >= m.bottom
                && !IsZoomed(self.hwnd).as_bool()
        }
    }

    pub fn set_window_id(&self, id: u64) {
        self.window_id.set(id);
    }

    /// The pointer in content coordinates (points, top-left origin).
    pub fn pointer(&self) -> (f32, f32) {
        let mut p = POINT::default();
        let mut rect = RECT::default();
        unsafe {
            let _ = GetCursorPos(&mut p);
            let _ = GetWindowRect(self.hwnd, &mut rect);
        }
        (
            (p.x - rect.left) as f32 / self.scale as f32,
            (p.y - rect.top) as f32 / self.scale as f32,
        )
    }

    /// Queues a command for this window's editor, as a menu item would.
    pub fn send_command(&self, name: &str, args: Vec<serde_json::Value>) {
        // The Quit item's "command" goes to the app's quit hook (`pmQuit:` on
        // the Mac), which hands the quit to its coordinator.
        if name == crate::menu::QUIT_COMMAND {
            crate::win::run_quit_hook();
            return;
        }
        let _ = self.sender.try_send(Command {
            name: name.into(),
            args,
            token: None,
        });
    }

    pub fn update_tokens(&mut self, t: Tokens) {
        self.tokens = t;
    }

    pub fn shown_project_name(&self) -> Option<String> {
        let title = self.document.borrow().0.clone();
        (!title.is_empty() && title != "Untitled" && title != "Home").then_some(title)
    }

    /// The strip's pages and the one showing (as `set_pages` stored them).
    pub fn pages(&self) -> (Vec<(String, String)>, Option<usize>) {
        self.pages.borrow().clone()
    }

    pub fn page_ids(&self) -> Vec<String> {
        self.pages
            .borrow()
            .0
            .iter()
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// No tab groups yet: a single window is tab 0 of no leader.
    pub fn tab_index(&self) -> usize {
        0
    }

    pub fn tab_leader(&self) -> Option<u64> {
        None
    }

    /// Title and state line (and the proxy path, pending): the system title
    /// bar shows the document title.
    pub fn set_document_metadata(
        &self,
        title: &str,
        subtitle: &str,
        _edited: bool,
        _path: Option<&std::path::Path>,
    ) {
        *self.document.borrow_mut() = (title.to_owned(), subtitle.to_owned());
    }

    pub fn apply_frame(&self, frame: [f64; 4], _fullscreen: bool) {
        let s = self.scale;
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                (frame[0] * s).round() as i32,
                (frame[1] * s).round() as i32,
                (frame[2] * s).round() as i32,
                (frame[3] * s).round() as i32,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
    }

    /// Places the window a little below-right of `from`, as a new document
    /// window cascades.
    pub fn cascade_from(&self, from: [f64; 4]) {
        let mut frame = from;
        frame[0] += 24.;
        frame[1] += 24.;
        self.apply_frame(frame, false);
    }

    // --- Win32 chrome pending ------------------------------------------------

    pub fn focus_canvas(&mut self) {
        self.canvas_focus.set(true);
        self.keyboard_control_focus.set(false);
        self.splitter_focus = false;
    }

    /// Whether the toolbar took the keyboard.
    pub fn focus_toolbar(&self, _reverse: bool) -> bool {
        pending("focus_toolbar");
        false
    }

    /// The sidebar column's width in the host chrome (GPUI draws it on
    /// Windows for now, so the host reserves nothing).
    pub fn sidebar_width(&self) -> f32 {
        pending("sidebar_width");
        0.
    }

    /// The space the GPUI toolbar takes at the top of the content: the
    /// bar's height windowed (it keeps its room fullscreen, as the Mac bar
    /// floats there too).
    pub fn toolbar_inset(&self) -> f32 {
        self.tokens.metrics.toolbar
    }

    /// Handles a system command name (quit, closeWindow, tabs); false while
    /// the Win32 chrome that owns them is unbuilt.
    pub fn system(&self, _name: &str) -> bool {
        pending("system");
        false
    }

    /// Whether the shell owns local history (the workspace's undo stack) —
    /// false while menu-driven history is unbuilt.
    pub(crate) fn shell_owns_history(&self) -> bool {
        false
    }

    pub(crate) fn stage_native_panels(&self, _panels: &NativePanelGeometry) {
        pending("stage_native_panels");
    }

    /// Keeps the last menu state for the Alt/F10 menubar row and for the
    /// palette's disabled-command filtering.
    pub fn publish_menu_state(&self, state: &MenuState) {
        *self.menu_state.borrow_mut() = Some(state.clone());
    }

    /// The Alt/F10 row's titles, built like `install_menus` (dynamic
    /// submenus, stateful enabling/checkmarks).
    pub fn menubar_titles(&self) -> Vec<(&'static str, Vec<MenuEntry>)> {
        crate::win::popup::menubar(self.menu_state.borrow().as_ref())
    }

    /// Open one menubar title's menu on the pop-up surface (`at` is the
    /// title's painted anchor in content points).
    pub fn open_menu_title(&self, title: &str, at: (f32, f32)) {
        for (t, items) in self.menubar_titles() {
            if t == title {
                self.popup_requests
                    .borrow_mut()
                    .push(crate::win::popup::Request::Menu {
                        items,
                        at,
                        completion: None,
                    });
                return;
            }
        }
    }

    /// The recorded anchor for a menubar title (letter matched against the
    /// title's first character, the Windows Alt+letter rule).
    pub fn menubar_anchor(&self, letter: &str) -> Option<(String, f32, f32)> {
        let letter = letter.to_lowercase();
        self.menubar_anchors.borrow().iter().find_map(|(t, x, y)| {
            t.to_lowercase()
                .starts_with(&letter)
                .then(|| (t.clone(), *x, *y))
        })
    }

    pub fn view_tree(&self) -> String {
        pending("view_tree");
        String::new()
    }

    /// Development-review hooks (PM_NATIVE_REVIEW_*).
    pub fn review_resize(&self, _dw: f64, _dh: f64) {
        pending("review_resize");
    }

    pub fn review_popup(&self, _action: &str, _value: &str) {
        pending("review_popup");
    }

    pub fn review_tab(&self, _action: &str, _index: usize) {
        pending("review_tab");
    }

    /// Key-action bookkeeping used by review captures.
    pub fn replayed(&mut self, _token: u64) {
        pending("replayed");
    }

    pub fn resolve(&mut self, _token: u64, _handled: bool) {
        pending("resolve");
    }

    /// The command palette, built as `native::Host::open_palette` builds it:
    /// every menu row, panel toggles, extension choices, effects/layers
    /// (search-only) and workspace rows, minus the state-disabled commands.
    pub fn open_palette(&mut self, state: &MenuState) {
        use crate::transient::Choice;
        let mut choices: Vec<_> = crate::menu::palette_rows()
            .into_iter()
            .map(|(title, command, label)| Choice::new(label, command).within(title))
            .map(Choice::with_after_effects_terms)
            .collect();
        choices.retain(|c| {
            !state
                .disabled
                .contains(crate::menu::split_palette_command(&c.command).0)
        });
        choices.push(Choice::new("Render Pending", "renderPending").within("Export"));
        for (id, title) in &state.panels {
            let open = state.open.contains(id);
            if open && !crate::layout::closable(id) {
                continue;
            }
            choices.push(
                Choice::new(
                    format!("{} {title}", if open { "Hide" } else { "Show" }),
                    format!("panel:toggle:{id}"),
                )
                .within("Panels"),
            );
        }
        choices.extend(self.contributed_choices.iter().cloned().map(|c| {
            if c.category.is_empty() {
                c.within("Extensions")
            } else {
                c
            }
        }));
        choices.extend(state.palette_effects.iter().map(|(id, name)| {
            Choice::new(
                format!("Effect · {name}"),
                crate::menu::palette_command("palette.addEffect", &[serde_json::json!(id)]),
            )
            .within("Effect")
            .on_search()
        }));
        choices.extend(state.palette_layers.iter().map(|(id, name)| {
            Choice::new(
                name.clone(),
                crate::menu::palette_command("palette.selectLayer", &[serde_json::json!(id)]),
            )
            .within("Layer")
            .on_search()
        }));
        for (id, name, _) in &state.workspaces {
            choices.push(Choice::new(name.clone(), format!("workspace:{id}")).within("Workspace"));
        }
        for (label, command) in [
            ("Edit Workspace JSON…", "layout:edit"),
            ("Save Workspace…", "layout:save"),
            ("Reset Workspace", "layout:reset"),
        ] {
            choices.push(Choice::new(label, command).within("Workspace"));
        }
        self.popup_requests.borrow_mut().push(
            crate::win::popup::Request::Choices {
                choices,
                anchor: None,
                page: None,
                dismiss: None,
                placeholder: String::new(),
                surface: crate::win::popup::Surface::Palette,
                grouped: false,
                recents: self.palette_recents.borrow().clone(),
            },
        );
    }

    pub fn context_menu(&self, items: &[MenuEntry], x: f32, y: f32) {
        self.context_menu_with_completion(items, x, y, None);
    }

    /// The field menu (Position/Scale/Rotation/Opacity) or the palette,
    /// toggled like the Mac's two popups.
    pub fn popup(&mut self, field: bool) {
        if field {
            let choices = ["Position", "Scale", "Rotation", "Opacity"]
                .iter()
                .map(|n| crate::transient::Choice::new(*n, format!("field:{n}")))
                .collect();
            self.popup_requests.borrow_mut().push(
                crate::win::popup::Request::Choices {
                    choices,
                    anchor: None,
                    page: None,
                    dismiss: None,
                    placeholder: "Search fields".into(),
                    surface: crate::win::popup::Surface::Field,
                    grouped: false,
                    recents: Vec::new(),
                },
            );
            return;
        }
        let state = self.menu_state.borrow().clone();
        if let Some(state) = state {
            self.open_palette(&state);
        }
    }

    pub fn select_tool(&self, command: &str) {
        // The Edit-Points switch, as on macOS (`native.rs`): the toolbar's
        // own selected state already follows `tool` in the view.
        self.vector_points
            .set(matches!(command, "toolEditPoints" | "toolBend" | "toolCut"));
    }

    /// A sheet asking for a workspace's name.
    pub fn prompt_workspace_name(&self, _workspace: &str) {
        pending("prompt_workspace_name");
    }

    /// The Workspace Definition sheet.
    pub fn edit_workspace_definition(&self, _json: &str) {
        pending("edit_workspace_definition");
    }

    /// Closes an open context menu and any attached sheet.
    pub fn dismiss_transients(&self) {
        self.popup_requests
            .borrow_mut()
            .push(crate::win::popup::Request::Dismiss);
    }

    /// The other tabs of this window's group record their state again.
    pub fn persist_other_tabs(&self) {
        pending("persist_other_tabs");
    }

    pub fn join_tabs(&self, _leader: u64) {
        pending("join_tabs");
    }

    /// Hidden-window sanity check (`smoke`).
    pub fn smoke_validate(&self) {
        pending("smoke_validate");
    }

    /// Extension-contributed key bindings under `owner`.
    pub fn set_contributed_bindings(
        &mut self,
        _owner: &str,
        _bindings: impl IntoIterator<Item = crate::keyboard::Binding>,
    ) {
    }
    /// The command-palette-style floating menu (`open_menu`): a searchable
    /// field-menu card under `anchor` (content points).
    pub fn open_menu(
        &mut self,
        _owner: Option<NativeWindow>,
        choices: Vec<crate::transient::Choice>,
        anchor: Option<crate::layout::Rect>,
        _other_triggers: Vec<crate::layout::Rect>,
        page: Option<usize>,
        dismiss: Option<String>,
        placeholder: &str,
        _composer: Option<(crate::transient::ComposerPicker, bool)>,
    ) {
        self.popup_requests
            .borrow_mut()
            .push(crate::win::popup::Request::Choices {
                choices,
                anchor: anchor.map(|r| [r.x, r.y, r.w, r.h]),
                page,
                dismiss,
                placeholder: placeholder.to_owned(),
                surface: crate::win::popup::Surface::Field,
                grouped: false,
                recents: Vec::new(),
            });
    }
    /// Live-update an open menu's choices; false means none was open.
    pub fn update_menu(
        &mut self,
        choices: Vec<crate::transient::Choice>,
        _search: Option<bool>,
        dismiss: Option<String>,
    ) -> bool {
        if !crate::win::popup::showing() {
            return false;
        }
        self.popup_requests
            .borrow_mut()
            .push(crate::win::popup::Request::Update { choices, dismiss });
        true
    }
    /// The "+" add menu (extensions, panels): `ADD_MENU_WIDTH`, grouped.
    pub fn open_add_menu(
        &mut self,
        choices: Vec<crate::transient::Choice>,
        anchor: Option<crate::layout::Rect>,
    ) {
        const ADD_MENU_WIDTH: f32 = 228.;
        let anchor = anchor.map(|mut r| {
            r.x += (r.w - ADD_MENU_WIDTH) / 2.;
            r.w = ADD_MENU_WIDTH;
            [r.x, r.y, r.w, r.h]
        });
        self.popup_requests
            .borrow_mut()
            .push(crate::win::popup::Request::Choices {
                choices,
                anchor,
                page: None,
                dismiss: None,
                placeholder: "Search…".into(),
                surface: crate::win::popup::Surface::Picker,
                grouped: true,
                recents: Vec::new(),
            });
    }
    /// A screen-reader announcement (VoiceOver's equivalent): the shell
    /// view's hidden Status node names it on the next paint.
    pub fn announce(&self, message: &str) {
        *self.announce.borrow_mut() = message.to_string();
        use windows::Win32::Graphics::Gdi::InvalidateRect;
        unsafe {
            let _ = InvalidateRect(Some(self.window.0), None, false);
        }
    }
    /// The agent composer's model/effort chooser.
    pub fn open_chooser(
        &mut self,
        owner: Option<NativeWindow>,
        anchor: crate::layout::Rect,
        spec: crate::host_model::Spec,
        dismiss: Option<String>,
    ) {
        crate::win::chooser::open(self, owner, anchor, spec, dismiss);
    }
    /// Live-update an open chooser; false means none was open.
    pub fn update_chooser(
        &mut self,
        spec: crate::host_model::Spec,
        dismiss: Option<String>,
    ) -> bool {
        crate::win::chooser::update_open(self, spec, dismiss)
    }
    /// The model picker reads the profile's provider state. Recording the
    /// profile also gives module-level stores (`viewer_preference`) a home.
    pub fn set_model_picker_profile(&mut self, profile: &std::path::Path) {
        super::note_profile(profile);
        *self.model_picker_profile.borrow_mut() = Some(profile.to_owned());
    }
    /// The composer button's status (idle, working, done...).
    pub fn set_agent_status(&mut self, status: crate::host_model::AgentStatus) {
        *self.agent_status.borrow_mut() = status;
    }
    /// The viewer's drawn transform: canvas size, zoom and pan.
    pub fn viewer_transform(
        &mut self,
        _dimensions: [f64; 2],
        _zoom: Option<f64>,
        _pan: [f64; 2],
    ) {
    }
    /// Whether the composer button shows (project open, panel visible).
    pub fn set_agent_button_context(&self, has_project: bool, panel_visible: bool) {
        self.agent_button_context.set((has_project, panel_visible));
    }
    /// The agent launcher popover's data snapshot.
    pub fn set_agent_launcher(&mut self, _snapshot: crate::agent_launcher::Snapshot) {}
    /// The viewer's maximum zoom for `dimensions` (a fit limit).
    pub fn viewer_zoom_limit(&self, _dimensions: [f64; 2]) -> f64 {
        1.
    }
    /// The viewer's CALayer raster is deferred while a gesture plays.
    pub fn defer_viewer_raster(&mut self, _active: bool) {}
}

/// NSWindow-shaped queries, so portable callers compile on either OS.
impl NativeWindow {
    /// Any sheet this window shows: on Windows the sheet is the window's own
    /// overlay, so the attached "window" is reported as this one.
    pub fn attachedSheet(&self) -> Option<NativeWindow> {
        for_native(self)
            .filter(|host| host.borrow().sheet_attached())
            .map(|_| *self)
    }
    /// Whether this window is key (foreground).
    pub fn isKeyWindow(&self) -> bool {
        unsafe { GetForegroundWindow() == self.0 }
    }
    /// Whether this window is visible.
    pub fn isVisible(&self) -> bool {
        unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(self.0).as_bool() }
    }
    /// Whether this window is minimized.
    pub fn isMiniaturized(&self) -> bool {
        unsafe { windows::Win32::UI::WindowsAndMessaging::IsIconic(self.0).as_bool() }
    }
    /// The owner window (child windows stay above theirs).
    pub fn parentWindow(&self) -> Option<NativeWindow> {
        use windows::Win32::UI::WindowsAndMessaging::{GW_OWNER, GetWindow};
        let owner = unsafe { GetWindow(self.0, GW_OWNER) }.ok()?;
        (owner != HWND::default()).then_some(NativeWindow(owner))
    }
    /// Make this the key window.
    pub fn makeKeyWindow(&self) {
        unsafe { let _ = SetForegroundWindow(self.0); }
    }
    /// Show the window and make it key.
    pub fn makeKeyAndOrderFront(&self, _sender: Option<()>) {
        use windows::Win32::UI::WindowsAndMessaging::{SW_SHOW, ShowWindow};
        unsafe {
            let _ = ShowWindow(self.0, SW_SHOW);
            let _ = SetForegroundWindow(self.0);
        }
    }
    /// Restore the window if minimized.
    pub fn deminiaturize(&self, _sender: Option<()>) {
        use windows::Win32::UI::WindowsAndMessaging::{SW_RESTORE, ShowWindow};
        unsafe { let _ = ShowWindow(self.0, SW_RESTORE); }
    }
    /// Hide the window.
    pub fn orderOut(&self, _sender: Option<()>) {
        use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};
        unsafe { let _ = ShowWindow(self.0, SW_HIDE); }
    }
    /// Detach a child window; owned windows are implicit on Windows.
    pub fn removeChildWindow(&self, _child: &NativeWindow) {
        pending("removeChildWindow");
    }
    /// `endSheet(_:returnCode:)`: takes the overlay down. The caller has
    /// already read the result; Windows sheets resolve by id channel instead.
    pub fn endSheet_returnCode(&self, _sheet: &NativeWindow, _code: isize) {
        if let Some(host) = for_native(self) {
            host.borrow().sheet_close();
        }
    }
    /// Flush a window update.
    pub fn display(&self) {
        use windows::Win32::Graphics::Gdi::UpdateWindow;
        unsafe { let _ = UpdateWindow(self.0); }
    }
    /// The window's stable id.
    pub fn windowNumber(&self) -> isize {
        self.0.0 as isize
    }
    /// Whether this is a sheet; none exist yet.
    pub fn isSheet(&self) -> bool {
        false
    }
}

impl Host {
    /// Whether the composition's canvas has focus; pending.
    pub fn composition_canvas_focused(&self) -> bool {
        false
    }
    /// Close the flowchart popover if open.
    pub fn close_flowchart(&mut self) {}
    /// Whether the flowchart popover is showing.
    pub fn flowchart_open(&self) -> bool {
        false
    }
    /// Toggle the flowchart with `rows`; whether it ended open.
    pub fn toggle_flowchart(
        &mut self,
        _rows: Vec<crate::host_model::FlowchartRow>,
        _document: u64,
    ) -> bool {
        pending("flowchart");
        false
    }
}

impl Host {
    /// Bounce the dock icon / flash the taskbar button until focused.
    pub fn set_attention(&self, on: bool) {
        use windows::Win32::UI::WindowsAndMessaging::{
            FLASHW_STOP, FLASHW_TIMERNOFG, FLASHW_ALL, FLASHWINFO, FlashWindowEx,
        };
        let info = FLASHWINFO {
            cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
            hwnd: self.hwnd,
            dwFlags: if on { FLASHW_ALL | FLASHW_TIMERNOFG } else { FLASHW_STOP },
            uCount: u32::MAX,
            dwTimeout: 0,
        };
        unsafe {
            let _ = FlashWindowEx(&info);
        }
    }
    /// A MenuEntry menu at a content point on the GPUI pop-up surface;
    /// `completion` fires when the menu closes.
    pub fn context_menu_with_completion(
        &self,
        items: &[MenuEntry],
        x: f32,
        y: f32,
        completion: Option<String>,
    ) {
        if items.is_empty() {
            if let Some(name) = completion {
                self.send_command(&name, Vec::new());
            }
            return;
        }
        self.popup_requests
            .borrow_mut()
            .push(crate::win::popup::Request::Menu {
                items: items.to_vec(),
                at: (x, y),
                completion,
            });
    }
    /// The running-task status the toolbar's pill shows.
    pub fn set_task(&mut self, status: Option<TaskStatus>) {
        *self.task.borrow_mut() = status;
    }
    /// Sync the window's tab strip; no tab groups yet.
    pub fn sync_tabs(&self) {}
    /// The pages open in the strip, and the one showing.
    pub fn set_pages(&self, pages: Vec<(String, String)>, shown: Option<usize>) {
        *self.pages.borrow_mut() = (pages, shown);
    }
    /// Whether the window shows Home over its project: the document's own
    /// controls (tools, sidebars, Export, the title) step aside on the Mac;
    /// here the flag is stored for the toolbar/title to read.
    pub fn set_home(&self, home: bool) {
        self.home.set(home);
    }
    /// The window's document title and state line.
    pub fn document_title(&self) -> (String, String) {
        self.document.borrow().clone()
    }
    /// Place the cached viewer raster; no raster host yet.
    pub fn place_cached_viewer(&mut self) -> bool {
        false
    }
    /// A new keymap: keys resolve against `table`, and the menubar's rows
    /// show its chords (menus rebuild from `keymap::current()` on open).
    pub fn set_keymap(&mut self, table: Vec<crate::keyboard::Binding>) {
        crate::keymap::set_current(table);
    }
    /// The container view native panels install under (`gpui`'s stand-in).
    pub fn native_container(&self) -> isize {
        self.gpui
    }
    /// The viewer's native layer; pending (raster host).
    pub fn replace_viewer_layer<T>(&mut self, _layer: T) {}
    /// The viewer's caption label; painted by the shell's overlay.
    pub fn set_viewer_label(&self, label: &str) {
        *self.viewer_label.borrow_mut() = label.to_owned();
    }
    /// `(index, selected)` of this window's tab; single-window for now.
    pub fn tab_info(&self) -> (usize, bool) {
        (0, true)
    }
    /// Select a shape tool by variant: the toolbar's shape segment shows
    /// its glyph.
    pub fn select_shape(&self, variant: &str) {
        *self.shape_variant.borrow_mut() = variant.to_owned();
    }
    /// Export progress shown in the toolbar's pill.
    pub fn set_export_progress(&mut self, activity: Option<ExportActivity>) {
        *self.export_activity.borrow_mut() = activity;
    }
    /// Extension toolbar items; pending.
    pub fn set_extension_toolbar(&mut self, _items: &[crate::host_model::ExtensionToolbarItem]) {
        pending("extension toolbar");
    }
    /// Extension toolbar modifications; pending.
    pub fn set_extension_toolbar_mods(&mut self, _mods: &[crate::host_model::ExtensionToolbarMod]) {
        pending("extension toolbar mods");
    }
    /// Extension add-menu entries; pending.
    pub fn set_extension_add_items(&mut self, _entries: &[crate::host_model::ExtensionAddMenuItem]) {
        pending("extension add items");
    }
    /// Frames the agent's effect preview advanced; none.
    pub fn agent_effect_frames(&self) -> u64 {
        0
    }
    /// Snapshot a document for agent undo: marks the composer Undoing… and
    /// hands back the version `finish_agent_undo` is called with. A newer
    /// `begin` supersedes the older snapshot (the Mac's presence
    /// generation; the bump keeps one undo live at a time).
    pub fn begin_agent_undo(&mut self, document: Option<u64>) -> Option<u64> {
        use crate::host_model::AgentStatus;
        {
            let status = self.agent_status.borrow();
            if status.working || status.undo_feedback == Some(AgentStatus::UNDOING) {
                return None;
            }
        }
        let mut status = self.agent_status.borrow().clone();
        status.undo_document = document;
        status.undo_feedback = Some(AgentStatus::UNDOING);
        *self.agent_status.borrow_mut() = status;
        let version = self.agent_undo_version.get() + 1;
        self.agent_undo_version.set(version);
        Some(version)
    }
    /// Whether a snapshot's redo is pending.
    pub fn agent_undo_pending(&self, document: Option<u64>, version: u64) -> bool {
        use crate::host_model::AgentStatus;
        version == self.agent_undo_version.get()
            && {
                let status = self.agent_status.borrow();
                status.undo_document == document
                    && status.undo_feedback == Some(AgentStatus::UNDOING)
            }
    }
    /// Apply or discard the snapshot; whether it applied.
    pub fn finish_agent_undo(
        &mut self,
        document: Option<u64>,
        version: u64,
        title: &'static str,
        retry: bool,
    ) -> bool {
        if !self.agent_undo_pending(document, version) {
            return false;
        }
        let mut status = self.agent_status.borrow().clone();
        status.undo_feedback = Some(title);
        status.undo_available = retry;
        *self.agent_status.borrow_mut() = status;
        true
    }
    /// A released tool key (`on_release`): whether it was handled.
    pub fn on_release(&self, _token: u64, _name: &str, _args: Vec<serde_json::Value>) -> bool {
        false
    }
    /// The next key pressed is sent as `shortcuts.recorded` with its chord
    /// (Escape included, which cancels) instead of running anything.
    pub fn record_next_key(&mut self, on: bool) {
        self.recording.set(on);
    }
    /// The window shows no project (Home alone): titled Home. A project's
    /// own metadata (`set_document_metadata`) ends it.
    pub fn set_home_title(&self) {
        self.set_document_metadata("Home", "", false, None);
    }
    /// Whether the window accepts file drops. gpui_windows registers its
    /// IDropTarget at window creation and OS-level toggling would re-enter
    /// the drop pipeline, so the flag is tracked for parity only.
    pub fn set_receiving_drops(&mut self, on: usize) {
        self.receiving_drops = on;
    }
    /// The view hosting the viewer picture (HWND until panels exist).
    pub fn viewer_view(&self) -> isize {
        self.gpui
    }
}
