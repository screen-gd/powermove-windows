//! The pop-up surface on Windows: menus, the command palette, field and
//! search pickers as a `WindowKind::PopUp` GPUI window owned by the editor
//! window — the role AppKit's `Popup`/`NSMenu` play on macOS. Rows come
//! from the portable models: `host_model::MenuEntry` trees for menus and
//! `transient::Picker` for choice pickers; choosing a row sends the same
//! `Command` the Mac popup sends through `Host::send_command`.
//!
//! Placement follows `transient::popup_frame`: below an anchor when it
//! fits, above otherwise, kept inside the owning window's viewport.
use gpui::{prelude::*, *};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::host_model::MenuEntry;
use crate::menu;
use crate::symbol::{self, Weight};
use crate::text::{TextEvent, TextField, TextKind};
use crate::transient::{Choice, Picker, PickerRow};
use crate::win::host::Host;

/// The spotlight card's width on the Mac (`spotlight::WIDTH`).
const PALETTE_W: f32 = 540.;
/// Its corner radius (`spotlight::RADIUS`); rows sit `ROW_INSET` in.
const PALETTE_RADIUS: f32 = 20.;
/// The row inset inside the card (`spotlight::ROW_INSET`).
const ROW_INSET: f32 = 8.;
/// The palette's search band (`spotlight::HEADER`).
const PALETTE_HEADER: f32 = 52.;
/// The palette's row height (`popup_shape` row for `Surface::Palette`).
const PALETTE_ROW: f32 = 34.;
/// The hint band under palette rows (`spotlight::FOOTER`).
const PALETTE_FOOTER: f32 = 32.;
/// `PALETTE_SEARCH_PAGE`: the most rows the palette lists.
const PALETTE_PAGE: usize = 60;
/// The add-menu card's width (`ADD_MENU_WIDTH`).
const ADD_MENU_WIDTH: f32 = 228.;
/// A menu's narrowest and widest card.
const MENU_W: (f32, f32) = (160., 360.);
/// The tallest a scrolling card grows before its rows page offscreen.
const CARD_MAX_H: f32 = 480.;
/// The card's distance from its anchor (the Mac `popover_frame` gap).
const ANCHOR_GAP: f32 = 4.;
/// Field picker's search prompt (`FIELD_PLACEHOLDER`).
const FIELD_PLACEHOLDER: &str = "Search fields";
/// One type-ahead keystroke's lifetime inside the buffer.
const TYPE_AHEAD: Duration = Duration::from_millis(900);

/// The palette row's leading-glyph ink (`spotlight::Tone` on the Mac).
#[derive(Clone, Copy)]
enum Tone {
    Neutral,
    Danger,
    Effect,
    Layer,
}

/// The palette row's leading glyph by command and category — the Mac
/// `spotlight::row_symbol` table.
fn palette_row_symbol(command: &str, category: &str) -> (&'static str, Tone) {
    let command = command.split('\u{1f}').next().unwrap_or_default();
    match (command, category) {
        (
            "delete"
            | "rippleDelete"
            | "liftWorkArea"
            | "extractWorkArea"
            | "deleteWorkspace"
            | "deleteKeyframes"
            | "removeEffect"
            | "viewer.deleteRendered",
            _,
        ) => ("trash", Tone::Danger),
        ("duplicate" | "contextCopy", _) => ("doc.on.doc", Tone::Neutral),
        (
            "split" | "contextCut" | "splitTextWords" | "splitTextCharacters" | "splitTextLines",
            _,
        ) => ("scissors", Tone::Neutral),
        ("undo" | "contextUndo", _) => ("arrow.uturn.backward", Tone::Neutral),
        ("redo" | "contextRedo", _) => ("arrow.uturn.forward", Tone::Neutral),
        ("deselect" | "contextSelectAll", _) => ("square.dashed", Tone::Neutral),
        ("keyboardShortcuts", _) => ("keyboard", Tone::Neutral),
        ("palette.addEffect", _) | (_, "Effect") => ("sparkles", Tone::Effect),
        ("palette.selectLayer", _) | (_, "Layer") => ("square.3.layers.3d", Tone::Layer),
        ("export" | "exportCaptions", _) | (_, "Export") => {
            ("square.and.arrow.up", Tone::Neutral)
        }
        (_, "Panels") => ("sidebar.left", Tone::Neutral),
        (_, "Workspace") => ("rectangle.3.group", Tone::Neutral),
        (_, "View") => ("eye", Tone::Neutral),
        _ => ("command", Tone::Neutral),
    }
}

/// A tone's row ink (`spotlight::RowTheme::icon_ink`), lit-aware.
fn tone_ink(tone: Tone, lit: bool, t: &pm_design::Tokens) -> u32 {
    let c = &t.colors;
    match (tone, lit) {
        (Tone::Danger, true) => c.selected_danger,
        (Tone::Danger, false) => c.danger,
        (Tone::Effect, _) => {
            if t.scheme == pm_design::Scheme::Light {
                0x7052a5
            } else {
                0xbba4e7
            }
        }
        (Tone::Layer, _) => {
            if t.scheme == pm_design::Scheme::Light {
                0x387064
            } else {
                0x8bc2b7
            }
        }
        (Tone::Neutral, true) => c.text,
        (Tone::Neutral, false) => c.secondary,
    }
}
/// The Mac `fade` opening time (`motion.menu_fade` honours reduce-motion).
fn fade_in(t: &pm_design::Tokens) -> Duration {
    let seconds = if t.accessibility.reduce_motion {
        t.motion.reduced
    } else {
        t.motion.menu_fade
    };
    Duration::from_secs_f64((seconds as f64).max(0.01))
}

/// What the surface shows; the palette reads differently (header search,
/// category headers, a footer) than a plain menu or picker card.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Surface {
    Menu,
    Picker,
    Palette,
    Field,
}

/// A host's ask of the surface, queued for the editor's render drain:
/// `Host::*_menu`/`context_menu`/`popup` can run outside a render pass.
pub enum Request {
    /// A `MenuEntry` menu at a point in content points (toolbar chevrons,
    /// context menus, panel ⋯); `completion` fires when the menu closes.
    Menu {
        items: Vec<MenuEntry>,
        at: (f32, f32),
        completion: Option<String>,
    },
    /// A JS `menu` call (`v4_native::menu_at`): rows carry `pick:N`
    /// commands; the callback gets the flattened option index or `None`
    /// on dismiss. `at` is `[x, y, w, h]` in content points.
    MenuPick {
        items: Vec<MenuEntry>,
        at: [f32; 4],
        pick: Pick,
    },
    /// A choice picker (`open_menu`/`open_add_menu`/`popup`/`open_palette`).
    Choices {
        choices: Vec<Choice>,
        /// Anchor in content points `[x, y, w, h]`; none centres a palette.
        anchor: Option<[f32; 4]>,
        page: Option<usize>,
        /// The command sent when the picker closes without choosing.
        dismiss: Option<String>,
        placeholder: String,
        surface: Surface,
        /// Group repeated categories into flyouts while browsing.
        grouped: bool,
        /// The picker's remembered commands (palette recents).
        recents: Vec<String>,
    },
    /// Refresh an open picker's rows (`update_menu`).
    Update {
        choices: Vec<Choice>,
        dismiss: Option<String>,
    },
    /// A caller-built card window (the colour panel, the screen sampler):
    /// `make` builds the root view; `on_close` fires once when the window
    /// ends unused (dismiss or deactivation, never after the view ended it
    /// itself — duplicate sends against a `bounded(1)` channel are no-ops).
    View {
        /// Anchor `[x, y, w, h]` in content points; `None` centres the card
        /// over the owner (`fullscreen` covers the owner's display instead).
        anchor: Option<[f32; 4]>,
        size: (f32, f32),
        fullscreen: bool,
        /// Close when another window activates (menus, the sampler); panels
        /// pass `false` to float like NSColorPanel.
        close_on_deactivate: bool,
        make: std::rc::Rc<dyn Fn(&mut Window, &mut App, GuestSlot) -> gpui::AnyView>,
        on_close: Option<std::rc::Rc<dyn Fn(&mut App)>>,
    },
    /// Apply a change to a live view from the caller's side (the agent
    /// chooser's `update_chooser`): runs with `&mut App` where the host
    /// methods that queue it have no app context.
    ViewApply(std::rc::Rc<dyn Fn(&mut App)>),
    /// Close whatever is open (`dismiss_transients`).
    Dismiss,
}

/// One open card; kept so `update`/`dismiss` reach the live window.
struct Open {
    window: AnyWindowHandle,
    entity: WeakEntity<Popup>,
}

thread_local! {
    static OPEN: RefCell<Vec<Open>> = RefCell::new(Vec::new());
}

fn forget(handle: AnyWindowHandle) {
    OPEN.with(|open| open.borrow_mut().retain(|o| o.window != handle));
}

fn note(open: Open) {
    OPEN.with(|list| list.borrow_mut().push(open));
}

fn close_all(cx: &mut App) {
    OPEN.with(|list| {
        for open in list.borrow_mut().drain(..) {
            // Through the entity so dismiss/completion/pick side-effects run.
            let _ = open.entity.update(cx, |this, cx| this.close_effects(cx));
            let _ = open.window.update(cx, |_, window, _| window.remove_window());
        }
    });
    GUESTS.with(|list| {
        for guest in list.borrow_mut().drain(..) {
            let _ = guest.entity.update(cx, |this, cx| {
                if let Some(f) = this.on_close.take() {
                    f(cx);
                }
            });
            let _ = guest.window.update(cx, |_, window, _| window.remove_window());
        }
    });
}

/// Whether a pop-up card is up (menus, palette, field picker).
pub fn showing() -> bool {
    OPEN.with(|list| !list.borrow().is_empty())
}

/// Copies each open pop-up's painted pixels to `<stem>_popup<N>.png` next
/// to `path` — pop-ups are separate windows, so the main capture misses
/// them. Debug-capture only.
pub fn capture_open(path: &std::path::Path, cx: &mut App) {
    use raw_window_handle::RawWindowHandle;
    OPEN.with(|list| {
        for (i, open) in list.borrow().iter().enumerate() {
            let hwnd = open
                .window
                .update(cx, |_, window, _| {
                    raw_window_handle::HasWindowHandle::window_handle(window)
                        .ok()
                        .and_then(|h| match h.as_raw() {
                            RawWindowHandle::Win32(h) => {
                                Some(windows::Win32::Foundation::HWND(
                                    h.hwnd.get() as _,
                                ))
                            }
                            _ => None,
                        })
                })
                .ok()
                .flatten();
            if let Some(hwnd) = hwnd {
                let name = format!(
                    "{}_popup{}.png",
                    path.file_stem().unwrap_or_default().to_string_lossy(),
                    i
                );
                let target = path.with_file_name(name);
                // Screen capture, not PrintWindow: a transparent pop-up's
                // un-painted pixels must show what sits behind it.
                if let Err(e) = crate::win::capture_screen_region(hwnd, &target) {
                    eprintln!("popup capture failed: {e:#}");
                }
            }
        }
    });
}

/// Debug-review input into the open pop-up: `kind` is `pointer`, `click`,
/// `down`, `up`, `left`, `right`, `enter` or `escape` at the pop-up's own
/// coordinates (menus can't be driven through the owner window's events).
pub fn review_dispatch(kind: &str, x: f32, y: f32, cx: &mut App) -> bool {
    let target = OPEN.with(|list| list.borrow().last().map(|o| o.window));
    let Some(target) = target else {
        return false;
    };
    let position = point(px(x), px(y));
    let modifiers = Modifiers::default();
    target
        .update(cx, |_, window, cx| match kind {
            "pointer" => {
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position,
                        pressed_button: None,
                        modifiers,
                    }),
                    cx,
                );
                true
            }
            "click" => {
                for event in [
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position,
                        modifiers,
                        click_count: 1,
                        first_mouse: false,
                    }),
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position,
                        modifiers,
                        click_count: 1,
                    }),
                ] {
                    window.dispatch_event(event, cx);
                }
                true
            }
            _ => {
                // Any other kind is the key name: arrows/enter/escape and
                // menu type-ahead characters.
                window.dispatch_event(
                    PlatformInput::KeyDown(KeyDownEvent {
                        keystroke: Keystroke {
                            modifiers,
                            key: kind.into(),
                            key_char: kind.chars().next().map(String::from),
                        },
                        is_held: false,
                        prefer_character_input: false,
                    }),
                    cx,
                );
                true
            }
        })
        .unwrap_or(false)
}

/// A label with Mac modifier glyphs reads with Windows key names
/// ("Text (⌘T)" → "Text (Ctrl+T)", "Add 3D Object… (⇧A)" → "…(Shift+A)").
pub fn windows_label(label: &str) -> String {
    label
        .replace('⌘', "Ctrl+")
        .replace('⌥', "Alt+")
        .replace('⇧', "Shift+")
        .replace('⌃', "Ctrl+")
}

/// A chord drawn the Windows way: `cmd-` and `ctrl-` both read "Ctrl+",
/// `alt-` "Alt+", `shift-` "Shift+", the key capitalised (`Ctrl+Shift+K`).
pub fn win_glyphs(chord: &str) -> String {
    if chord.is_empty() {
        return String::new();
    }
    let (key, mods) = crate::menu::accelerator(chord);
    let mut s = String::new();
    if mods & (1 << 20) != 0 || mods & (1 << 18) != 0 {
        s.push_str("Ctrl+");
    }
    if mods & (1 << 19) != 0 {
        s.push_str("Alt+");
    }
    if mods & (1 << 17) != 0 {
        s.push_str("Shift+");
    }
    let k = match key.chars().next() {
        Some('\t') => "Tab".into(),
        Some(' ') => "Space".into(),
        Some('\r') => "Enter".into(),
        Some('\u{8}') => "Backspace".into(),
        Some('\u{F728}') => "Del".into(),
        Some('\u{1b}') => "Esc".into(),
        Some('\u{F700}') => "Up".into(),
        Some('\u{F701}') => "Down".into(),
        Some('\u{F702}') => "Left".into(),
        Some('\u{F703}') => "Right".into(),
        Some('\u{F729}') => "Home".into(),
        Some('\u{F72B}') => "End".into(),
        Some('\u{F72C}') => "PgUp".into(),
        Some('\u{F72D}') => "PgDn".into(),
        Some(c) if ('\u{F704}'..='\u{F726}').contains(&c) => {
            format!("F{}", c as u32 - 0xF703)
        }
        _ => key.to_uppercase(),
    };
    s.push_str(&k);
    s
}

/// An entry's display shortcut, platform-mapped (`Cmd` shows as `Ctrl+`).
fn entry_shortcut(entry: &MenuEntry) -> String {
    entry
        .shortcut
        .as_deref()
        .map(win_glyphs)
        .unwrap_or_default()
}

/// The app's menus as `MenuEntry` trees for the Alt/F10 row — the
/// `install_menus` structure (dynamic submenus included) with MenuState
/// enabling and checkmarks, minus the macOS-only role items (Services,
/// Hide/Zoom/About selectors, which have no Windows counterpart).
pub fn menubar(state: Option<&crate::host_model::MenuState>) -> Vec<(&'static str, Vec<MenuEntry>)> {
    const STATEFUL: [&str; 4] = ["Edit", "Composition", "Playback", "View"];
    let entry = |spec: &crate::menu::Item, stateful: bool| {
        let mut e = MenuEntry::item(&spec.label, &spec.command);
        e.args = spec.args.clone();
        if !spec.chord.is_empty() {
            e.shortcut = Some(spec.chord.clone());
        }
        if let Some(state) = state {
            if stateful && state.disabled.contains(&spec.command) {
                e.enabled = false;
            }
            if state.checked.contains(&spec.command) {
                e.checked = true;
            }
        }
        // `check_view3d`'s latest answers mark the 3D-view toggles.
        if spec.command == "studio.view" {
            e.checked = crate::win::view3d_checked(&spec.args);
        }
        e
    };
    let history = crate::win::history_titles_get();
    let submenu = |items: &[crate::menu::Item], stateful: bool| -> Vec<MenuEntry> {
        items
            .iter()
            .map(|i| {
                if i.label.is_empty() {
                    MenuEntry::separator()
                } else {
                    entry(i, stateful)
                }
            })
            .collect()
    };
    let mut menus: Vec<(&'static str, Vec<MenuEntry>)> = menu::menus()
        .into_iter()
        .map(|(title, items)| {
            let stateful = STATEFUL.contains(&title);
            let mut entries = vec![];
            for spec in items {
                if spec.label.is_empty() {
                    entries.push(MenuEntry::separator());
                    continue;
                }
                // AppKit selectors (hide:, services, zoom…) have no Windows
                // dispatch; their rows are Mac-only. Quit is the exception:
                // `QUIT_COMMAND` reaches the quit hook (`send_command`).
                if spec.role.is_some() {
                    if spec.command == crate::menu::QUIT_ACTION {
                        let mut e = MenuEntry::item(&spec.label, crate::menu::QUIT_COMMAND);
                        if !spec.chord.is_empty() {
                            e.shortcut = Some(spec.chord.clone());
                        }
                        entries.push(e);
                    }
                    continue;
                }
                let mut e = entry(&spec, stateful);
                match spec.command.as_str() {
                    // The Edit menu's first rows name the front project's
                    // history ("Undo New Solid"; the plain verb, dimmed, when
                    // there is none) — AppKit's `history_title`.
                    "contextUndo" | "contextRedo" => {
                        let index = (spec.command == "contextRedo") as usize;
                        let workspace = state
                            .map(|s| s.workspace_history[index])
                            .unwrap_or_default();
                        e.label = crate::win::history_item_title(
                            index,
                            workspace,
                            history[index].as_deref(),
                        );
                        e.enabled = history[index].is_some() || workspace;
                    }
                    "workspaces" => e.children = workspace_entries(state),
                    "timelineTools" => e.children = submenu(&menu::timeline_tools(), stateful),
                    "tools" => e.children = submenu(&menu::tools(), stateful),
                    "newFile" => e.children = submenu(&menu::new_file(), stateful),
                    "newLayers" => e.children = submenu(&menu::new_layers(), stateful),
                    "new3d" => e.children = submenu(&menu::new3d(), stateful),
                    "view3d" => e.children = submenu(&menu::view3d(), stateful),
                    "panels" => e.children = panel_entries(state),
                    "openRecent" => {
                        e.children = vec![MenuEntry::item("Clear Menu", "")]
                    }
                    _ => {}
                }
                entries.push(e);
            }
            // The View menu ends with the app's Viewer section, where the
            // Mac injects its NSMenu rows (`viewer2::menu::install`).
            if title == "View" {
                entries.extend(viewer_entries(state));
            }
            // Extension sections naming this menu append after a separator,
            // as the Mac tags them into the matching top-level menu.
            if let Some(extra) = extension_entries(title) {
                entries.push(MenuEntry::separator());
                entries.extend(extra);
            }
            (title, entries)
        })
        .collect();
    // Sections naming no built-in menu become new top-level menus at the
    // end, as the Mac adds them to `mainMenu`. `&'static` menu titles are
    // interned: a section name is leaked once per distinct name.
    for section in crate::win::extension_menu_sections() {
        if section.items.is_empty()
            || menus
                .iter()
                .any(|(title, _)| title.eq_ignore_ascii_case(&section.menu_name))
        {
            continue;
        }
        let name: &'static str = Box::leak(section.menu_name.clone().into_boxed_str());
        menus.push((name, extension_rows(&section.items)));
    }
    menus
}

/// Extension items for the top-level menu `title`, converted to rows (the
/// Mac's tagged NSMenuItems). `None` when no section names this menu.
fn extension_entries(title: &str) -> Option<Vec<MenuEntry>> {
    let items: Vec<MenuEntry> = crate::win::extension_menu_sections()
        .into_iter()
        .filter(|s| s.menu_name.eq_ignore_ascii_case(title))
        .flat_map(|s| extension_rows(&s.items))
        .collect();
    (!items.is_empty()).then_some(items)
}

/// `ExtensionMenuItem`s as menu rows, recursing into submenus; a separator
/// spec is an empty entry, as `menu_rows` reads separators.
fn extension_rows(items: &[crate::host_model::ExtensionMenuItem]) -> Vec<MenuEntry> {
    items
        .iter()
        .map(|item| {
            if item.separator {
                return MenuEntry::separator();
            }
            let mut e = MenuEntry::item(&item.label, item.command.as_deref().unwrap_or(""));
            e.enabled = !item.disabled;
            e.checked = item.checked;
            e.shortcut = item.key.clone();
            if !item.submenu.is_empty() {
                e.children = extension_rows(&item.submenu);
            }
            e
        })
        .collect()
}

/// The Viewer section the app registered, with the menu's own
/// enabling/checkmarks applied (`viewer_menu_entries`).
fn viewer_entries(state: Option<&crate::host_model::MenuState>) -> Vec<MenuEntry> {
    fn mark(entries: &mut [MenuEntry], state: Option<&crate::host_model::MenuState>) {
        for e in entries {
            if let Some(state) = state {
                if state.disabled.contains(&e.command) {
                    e.enabled = false;
                }
                if state.checked.contains(&e.command) {
                    e.checked = true;
                }
            }
            mark(&mut e.children, state);
        }
    }
    let mut entries = crate::win::viewer_menu_entries();
    mark(&mut entries, state);
    entries
}

/// Window ▸ Workspace: built-ins, then saved workspaces (the current one
/// checked), then Save / Edit / Delete / Reset — `workspace_menu`.
fn workspace_entries(state: Option<&crate::host_model::MenuState>) -> Vec<MenuEntry> {
    let Some(state) = state else {
        return Vec::new();
    };
    let mut items = vec![];
    let mut builtin = true;
    for (id, name, b) in &state.workspaces {
        if builtin && !b {
            items.push(MenuEntry::separator());
        }
        builtin = *b;
        let mut e = MenuEntry::item(name, format!("workspace:{id}"));
        e.checked = *id == state.workspace;
        items.push(e);
    }
    items.push(MenuEntry::separator());
    items.push(MenuEntry::item("Save Workspace…", "layout:save"));
    items.push(MenuEntry::item("Edit Workspace JSON…", "layout:edit"));
    items.push(MenuEntry::submenu(
        "Delete Workspace",
        state
            .workspaces
            .iter()
            .filter(|w| !w.2)
            .map(|(id, name, _)| MenuEntry::item(name, format!("layout:delete:{id}")))
            .collect(),
    ));
    items.push(MenuEntry::item("Reset Workspace", "layout:reset"));
    items
}

/// Window ▸ Panels: a toggle row per panel, checked when open
/// (`MenuKind::Panels`).
fn panel_entries(state: Option<&crate::host_model::MenuState>) -> Vec<MenuEntry> {
    let Some(state) = state else {
        return Vec::new();
    };
    state
        .panels
        .iter()
        .map(|(id, title)| {
            let mut e = MenuEntry::item(title, format!("panel:toggle:{id}"));
            e.checked = state.open.contains(id);
            e
        })
        .collect()
}

/// A `menu`-style pick callback: `Some(index)` for the chosen flattened
/// option, `None` on dismiss. Shared with flyout windows so a submenu
/// choice fulfils the parent's menu call.
pub type Pick = Rc<RefCell<Option<Box<dyn FnOnce(Option<usize>, &mut App)>>>>;

/// One drawn menu row (a `MenuEntry` flattened for the card).
struct MenuRow {
    label: String,
    shortcut: String,
    enabled: bool,
    checked: bool,
    header: bool,
    separator: bool,
    /// Present when the row opens a flyout.
    children: Vec<MenuEntry>,
    /// Present when the row keeps the menu open (its section expands).
    stays: bool,
    command: String,
    /// Structured command arguments (`studio.view`'s `[group, value]`).
    args: Vec<serde_json::Value>,
}

fn menu_rows(items: &[MenuEntry]) -> Vec<MenuRow> {
    let mut rows = Vec::new();
    for entry in items {
        let header = entry.header;
        // `MenuEntry::separator()` is an empty entry (host_model: "an empty
        // label is a separator"); older callers pass a literal dash.
        let separator = entry.label.is_empty() || entry.label == "-" || entry.command == "-";
        rows.push(MenuRow {
            label: windows_label(&entry.label),
            shortcut: entry_shortcut(entry),
            enabled: entry.enabled && !header && !separator,
            checked: entry.checked,
            header,
            separator,
            children: entry.children.clone(),
            stays: !entry.children.is_empty(),
            command: entry.command.clone(),
            args: entry.args.clone(),
        });
    }
    rows
}

/// The card's body: a menu's flattened rows or a running `Picker`.
enum Body {
    Menu(Vec<MenuRow>),
    Picker(Picker),
}

/// The pop-up view rendered inside its `PopUp` window.
pub struct Popup {
    host: Rc<RefCell<Host>>,
    surface: Surface,
    body: Body,
    /// An open submenu's window (a menu row's flyout): closed with us.
    child: Option<AnyWindowHandle>,
    /// The lit row (keyboard), in visible-row order.
    keyed: Option<usize>,
    /// The lit row under the pointer.
    hover: Option<usize>,
    /// A menu's type-ahead buffer and when it was last appended to.
    typed: (String, Instant),
    /// Vertical scroll inside a card whose rows pass `CARD_MAX_H`
    /// (NSMenu scrolls tall menus; the clipped edges fade).
    scroll: f32,
    /// A card height change in flight: `(started, from, to)` — the Mac
    /// resizes the palette to its rows over 0.15 s ease-out, top edge kept.
    resizing: Option<(Instant, f32, f32)>,
    /// The search field, when the surface has one (palette, field picker).
    search: Option<Entity<TextField>>,
    /// `open_menu`'s dismiss command, sent when the card closes unused.
    dismiss: Option<String>,
    /// A MenuEntry menu's close completion, sent whenever it closes.
    completion: Option<String>,
    /// A JS menu call's choose closure (Request::MenuPick).
    pick: Option<Pick>,
    born: Instant,
    /// The deactivation observer is registered on the first render (the
    /// first point a `Window` is in hand).
    watching: bool,
    /// Set once the pop-up has been the active window; clicking outside
    /// closes it only after it actually held focus.
    activated: bool,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

impl Popup {
    fn new(
        host: Rc<RefCell<Host>>,
        surface: Surface,
        body: Body,
        search: Option<Entity<TextField>>,
        dismiss: Option<String>,
        completion: Option<String>,
        pick: Option<Pick>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subs = Vec::new();
        if let Some(field) = &search {
            subs.push(
                cx.subscribe(field, |this, _field, event: &TextEvent, cx| match event {
                    TextEvent::Changed(text) => {
                        if let Body::Picker(picker) = &mut this.body {
                            picker.search(text.clone());
                            cx.notify();
                        }
                    }
                    TextEvent::Committed(_) | TextEvent::Cancelled => {}
                    _ => {}
                }),
            );
        }
        Self {
            host,
            surface,
            body,
            child: None,
            keyed: None,
            hover: None,
            typed: (String::new(), Instant::now() - TYPE_AHEAD),
            scroll: 0.,
            resizing: None,
            search,
            dismiss,
            completion,
            pick,
            born: Instant::now(),
            watching: false,
            activated: false,
            focus: cx.focus_handle(),
            _subs: subs,
        }
    }

    /// The visible rows and their texts for menus: `(label, shortcut, lit?,
    /// enabled, checked, header, separator, has-flyout)`.
    fn menu_list(&self) -> &Vec<MenuRow> {
        match &self.body {
            Body::Menu(rows) => rows,
            _ => unreachable!(),
        }
    }

    /// Opens `index`'s submenu as a second pop-up window at the row's right
    /// edge (the Mac menu's cascade).
    fn open_submenu(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(children) = self.menu_list().get(index).map(|r| r.children.clone()) else {
            return;
        };
        if children.is_empty() {
            return;
        }
        if let Some(child) = self.child.take() {
            let _ = child.update(cx, |_, window, _| window.remove_window());
        }
        let t = self.host.borrow().tokens.clone();
        let rows = menu_rows(&children);
        let w = rows
            .iter()
            .map(|r| {
                r.label.chars().count() as f32 * 7.4
                    + r.shortcut.chars().count() as f32 * 7.4
                    + if r.children.is_empty() { 0. } else { 18. }
                    + 26.
                    + t.metrics.inset * 2.
            })
            .fold(0f32, f32::max)
            .clamp(MENU_W.0, MENU_W.1);
        let h = (rows.len() as f32 * t.metrics.row + ROW_INSET * 2.).min(CARD_MAX_H);
        // The flyout's first row aligns with its parent's top, kept on the
        // display (a tall flyout near the bottom nudges up to fit).
        let origin = window.bounds().origin;
        let mut top = origin.y + px(ROW_INSET + index as f32 * t.metrics.row);
        let mut right = origin.x + window.bounds().size.width;
        if let Some(display) = window.display(cx) {
            let d = display.bounds();
            top = top.min(d.bottom() - px(h + ANCHOR_GAP)).max(d.top());
            right = right.min(d.right() - px(w + ANCHOR_GAP)).max(d.left());
        }
        let host = self.host.clone();
        let pick = self.pick.clone();
        let handle = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: point(right, top - px(ROW_INSET)),
                    size: size(px(w), px(h)),
                })),
                kind: WindowKind::PopUp,
                is_movable: false,
                focus: false,
                show: true,
                windows_window_background: WindowsWindowBackground::Blurred,
                window_decorations: Some(WindowDecorations::Client),
                ..Default::default()
            },
            move |_window, cx| {
                cx.new(|cx| {
                    Popup::new(host, Surface::Menu, Body::Menu(rows), None, None, None, pick, cx)
                })
            },
        );
        match handle {
            Ok(handle) => {
                let any: AnyWindowHandle = handle.into();
                if let Some(entity) = any
                    .downcast::<Popup>()
                    .and_then(|h| h.entity(&*cx).ok())
                {
                    note(Open { window: any, entity: entity.downgrade() });
                }
                // An unfocused pop-up isn't activated on show, so its first
                // frame never schedules; ask for it explicitly.
                let _ = any.update(cx, |_, window, _| window.refresh());
                self.child = Some(any);
            }
            Err(_) => crate::win::host::pending("submenu window"),
        }
    }

    /// Send a picked command and close; `stays` rows stay open instead.
    fn choose(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.body, Body::Menu(_)) {
            let (enabled, has_children, command, args) = self
                .menu_list()
                .get(index)
                .map(|r| {
                    (
                        r.enabled,
                        !r.children.is_empty(),
                        r.command.clone(),
                        r.args.clone(),
                    )
                })
                .unwrap_or_default();
            if !enabled {
                return;
            }
            if has_children {
                self.open_submenu(index, window, cx);
                return;
            }
            if command.is_empty() {
                return;
            }
            // A `menu` call's row carries its flattened option index as
            // `pick:N`; fulfil the choose callback instead of a command.
            if let Some(index) = command.strip_prefix("pick:").and_then(|i| i.parse::<usize>().ok()) {
                if let Some(f) = self.pick.as_ref().and_then(|p| p.borrow_mut().take()) {
                    f(Some(index), cx);
                }
            } else {
                self.host.borrow().send_command(&command, args);
            }
            self.dismiss = None;
            // Closing the chain updates this popup too. Wait until its click handler returns.
            cx.defer(close_all);
            return;
        }
        enum Act {
            Nothing,
            Flyout,
            Run(String, bool),
        }
        let act = {
            let Body::Picker(picker) = &mut self.body else {
                return;
            };
            let rows = picker.rows();
            match rows.get(index).copied() {
                Some(PickerRow::Category(_)) => {
                    picker.enter_category(index);
                    Act::Flyout
                }
                Some(PickerRow::Choice(choice_index)) => {
                    let choice = &picker.choices[choice_index];
                    if choice.informational {
                        Act::Nothing
                    } else {
                        Act::Run(choice.command.clone(), choice.stays)
                    }
                }
                _ => Act::Nothing,
            }
        };
        match act {
            Act::Nothing => {}
            Act::Flyout => cx.notify(),
            Act::Run(command, stays) => {
                {
                    let host = self.host.borrow();
                    crate::transient::remember_command(
                        &mut host.palette_recents.borrow_mut(),
                        &command,
                    );
                    host.send_command(&command, Vec::new());
                }
                if !stays {
                    self.dismiss = None;
                    self.close(window, cx);
                } else {
                    cx.notify();
                }
            }
        }
    }

    /// The lit row acts as Enter; nothing lit does nothing for pickers.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let lit = self.hover.or(self.keyed);
        if let Body::Menu(_) = self.body {
            if let Some(place) = lit {
                self.choose(place, window, cx);
            }
            return;
        }
        let picked = {
            let Body::Picker(picker) = &mut self.body else {
                return;
            };
            picker.navigate("enter").map(|command| (command, picker.open))
        };
        match picked {
            Some((command, stays)) => {
                {
                    let host = self.host.borrow();
                    crate::transient::remember_command(
                        &mut host.palette_recents.borrow_mut(),
                        &command,
                    );
                    host.send_command(&command, Vec::new());
                }
                if !stays {
                    self.dismiss = None;
                    self.close(window, cx);
                } else {
                    cx.notify();
                }
            }
            None => {
                if let Some(place) = lit {
                    self.choose(place, window, cx);
                }
            }
        }
    }

    /// The picked command goes through the host's editor channel.
    fn run(&mut self, command: String, window: &mut Window, cx: &mut Context<Self>) {
        let stays = match &self.body {
            Body::Picker(p) => p.open,
            _ => false,
        };
        self.host.borrow().send_command(&command, Vec::new());
        if !stays {
            self.dismiss = None;
            self.close(window, cx);
        } else {
            cx.notify();
        }
    }

    /// The close side-effects: dismiss/completion/pick notifications,
    /// the flyout window, the armed menubar row. Window removal is the
    /// caller's (`close`/`close_all`).
    fn close_effects(&mut self, cx: &mut Context<Self>) {
        if let Some(dismiss) = self.dismiss.take() {
            self.host.borrow().send_command(&dismiss, Vec::new());
        }
        if let Some(completion) = self.completion.take() {
            self.host.borrow().send_command(&completion, Vec::new());
        }
        // A `menu` call that closes unchosen gets `None`, once.
        if let Some(f) = self.pick.as_ref().and_then(|p| p.borrow_mut().take()) {
            f(None, cx);
        }
        if let Some(child) = self.child.take() {
            let _ = child.update(cx, |_, window, _| window.remove_window());
        }
        // Menus up from the Alt row or otherwise: the row hides after use.
        self.host.borrow_mut().menubar_open.set(false);
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_effects(cx);
        let me = cx_window_handle(window);
        forget(me);
        window.remove_window();
    }

    /// Arrows/Enter/Escape and menu type-ahead; also submenu Left/Right.
    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke.key;
        // When the search field holds the keyboard, only Escape and the
        // arrows (row navigation over the field's own editing) reach here —
        // the field eats them first via `for_field`, so navigation uses
        // ctrl-free arrows delivered as unhandled.
        match key.as_str() {
            "escape" => {
                if let Body::Picker(picker) = &mut self.body {
                    if picker.submenu.is_some() {
                        picker.navigate("left");
                        cx.notify();
                        return;
                    }
                }
                self.close(window, cx);
            }
            "enter" => self.confirm(window, cx),
            "up" | "down" | "home" | "end" | "left" | "right" => {
                if matches!(self.body, Body::Picker(_)) {
                    let picked = {
                        let Body::Picker(picker) = &mut self.body else {
                            return;
                        };
                        picker
                            .navigate(key)
                            .map(|command| (command, picker.open))
                    };
                    match picked {
                        Some((command, stays)) => {
                            {
                                let host = self.host.borrow();
                                crate::transient::remember_command(
                                    &mut host.palette_recents.borrow_mut(),
                                    &command,
                                );
                                host.send_command(&command, Vec::new());
                            }
                            if !stays {
                                self.dismiss = None;
                                self.close(window, cx);
                            } else {
                                cx.notify();
                            }
                        }
                        None => cx.notify(),
                    }
                    return;
                }
                let rows = self.menu_list();
                let n = rows.iter().filter(|r| r.enabled).count();
                if n == 0 {
                    return;
                }
                let lit = self.hover.or(self.keyed);
                match key.as_str() {
                    "right" => {
                        if let Some(place) = lit.filter(|&i| {
                            rows.get(i).is_some_and(|r| !r.children.is_empty())
                        }) {
                            self.open_submenu(place, window, cx);
                            return;
                        }
                    }
                    "left" => {
                        // A submenu's Left returns to the parent card (the
                        // child window is `focus: false`, so Left lands on
                        // the parent only if it ever does — handled by
                        // closing any open child).
                        if let Some(child) = self.child.take() {
                            let _ = child
                                .update(cx, |_, window, _| window.remove_window());
                            cx.notify();
                        }
                        return;
                    }
                    _ => {}
                }
                let next = match key.as_str() {
                    "up" | "down" => {
                        let dir = if key == "up" { -1 } else { 1 };
                        let mut at = lit.unwrap_or(if dir > 0 { usize::MAX } else { 0 });
                        for _ in 0..rows.len() {
                            at = if dir > 0 {
                                at.wrapping_add(1) % rows.len()
                            } else if at == 0 {
                                rows.len() - 1
                            } else {
                                at - 1
                            };
                            if rows.get(at).is_some_and(|r| r.enabled) {
                                break;
                            }
                        }
                        Some(at)
                    }
                    "home" => rows.iter().position(|r| r.enabled),
                    "end" => rows.iter().rposition(|r| r.enabled),
                    _ => lit,
                };
                self.keyed = next;
                self.hover = None;
                if let Some(at) = next {
                    let t = self.host.borrow().tokens.clone();
                    self.scroll_row_into_view(at, window, &t);
                }
                cx.notify();
            }
            _ => {
                // Type-ahead on a menu: first row whose label starts with it.
                if let Body::Picker(picker) = &mut self.body {
                    // Without a search field the palette still type-selects.
                    if self.search.is_none()
                        && key.len() == 1
                        && !event.keystroke.modifiers.control
                    {
                        let mut buf = if self.typed.1.elapsed() < TYPE_AHEAD {
                            self.typed.0.clone()
                        } else {
                            String::new()
                        };
                        buf.push_str(&key.to_lowercase());
                        self.typed = (buf.clone(), Instant::now());
                        if picker.type_ahead(&buf) {
                            cx.notify();
                        }
                    }
                } else if key.len() == 1 && !event.keystroke.modifiers.control {
                    let mut buf = if self.typed.1.elapsed() < TYPE_AHEAD {
                        self.typed.0.clone()
                    } else {
                        String::new()
                    };
                    buf.push_str(&key.to_lowercase());
                    self.typed = (buf.clone(), Instant::now());
                    let rows = self.menu_list();
                    if let Some(at) = rows
                        .iter()
                        .position(|r| r.enabled && r.label.to_lowercase().starts_with(&buf))
                    {
                        self.keyed = Some(at);
                        self.hover = None;
                        cx.notify();
                    }
                }
            }
        }
    }

    /// The card's drawn row height (`t.metrics.row` for menus; the Mac
    /// palette's `shape.row` is 34).
    fn row_h(&self, t: &pm_design::Tokens) -> f32 {
        if self.surface == Surface::Palette {
            PALETTE_ROW
        } else {
            t.metrics.row
        }
    }

    /// The number of visible body rows (menu entries or picker rows).
    fn row_count(&self) -> usize {
        match &self.body {
            Body::Menu(_) => self.menu_list().len(),
            Body::Picker(picker) => picker.rows().len(),
        }
    }

    /// The fixed chrome above/below the scrollable body: the search band,
    /// its hairline, and the palette's footer.
    fn body_chrome(&self, t: &pm_design::Tokens, has_search: bool) -> f32 {
        let mut h = 0.;
        if has_search {
            h += if self.surface == Surface::Palette {
                PALETTE_HEADER
            } else {
                t.metrics.control + t.metrics.gap
            } + 1.;
        }
        if self.surface == Surface::Palette {
            h += PALETTE_FOOTER + 1.;
        }
        h
    }

    /// The visible body height inside the card window.
    fn view_h(&self, window: &Window, t: &pm_design::Tokens) -> f32 {
        f32::from(window.bounds().size.height)
            - self.body_chrome(t, self.search.is_some())
            - ROW_INSET * 2.
    }

    /// How far the rows can scroll (0 when they all fit).
    fn max_scroll(&self, window: &Window, t: &pm_design::Tokens) -> f32 {
        (self.row_count() as f32 * self.row_h(t) - self.view_h(window, t)).max(0.)
    }

    /// The tallest the card grows: the palette's `palette_height` (360 on
    /// the Mac), other surfaces `CARD_MAX_H`.
    fn max_card_h(&self, t: &pm_design::Tokens) -> f32 {
        if self.surface == Surface::Palette {
            t.metrics.palette_height
        } else {
            CARD_MAX_H
        }
    }

    /// The card fits its rows, animated to the new height over 0.15 s
    /// ease-out with the top edge kept — the Mac popup's `layout_rows`
    /// frame change on a new query.
    fn fit_rows(&mut self, window: &mut Window) {
        let t = self.host.borrow().tokens.clone();
        let (_, h) = self.content_size(&t, self.search.is_some());
        let h = h.min(self.max_card_h(&t));
        let cur = window.bounds().size;
        let cur_h = f32::from(cur.height);
        if (cur_h - h).abs() <= 0.5 {
            self.resizing = None;
            return;
        }
        if t.accessibility.reduce_motion {
            self.resizing = None;
            window.resize(size(cur.width, px(h)));
            return;
        }
        const DURATION: f32 = 0.15;
        match self.resizing {
            Some((t0, from, to)) => {
                let to = if (to - h).abs() > 0.5 { h } else { to };
                let p = (t0.elapsed().as_secs_f32() / DURATION).min(1.);
                let eased = 1. - (1. - p).powi(3);
                window.resize(size(cur.width, px(from + (to - from) * eased)));
                if p >= 1. {
                    self.resizing = None;
                } else {
                    self.resizing = Some((t0, from, to));
                    window.on_next_frame(|w, _| w.refresh());
                }
            }
            None => {
                self.resizing = Some((Instant::now(), cur_h, h));
                window.on_next_frame(|w, _| w.refresh());
            }
        }
    }

    /// Keep `index`'s row inside the clipped card (arrow-key scroll).
    fn scroll_row_into_view(&mut self, index: usize, window: &Window, t: &pm_design::Tokens) {
        let row_h = self.row_h(t);
        let top = index as f32 * row_h;
        let view = self.view_h(window, t);
        if top < self.scroll {
            self.scroll = top;
        } else if top + row_h > self.scroll + view {
            self.scroll = top + row_h - view;
        }
        self.scroll = self.scroll.clamp(0., self.max_scroll(window, t));
    }

    /// Estimate the card's content size before opening: menus measure label
    /// text approximations; pickers size by their row count.
    fn content_size(&self, t: &pm_design::Tokens, has_search: bool) -> (f32, f32) {
        let m = t.metrics;
        let row = self.row_h(t);
        match self.surface {
            Surface::Palette => (
                PALETTE_W,
                self.body_chrome(t, has_search) + self.row_count() as f32 * row + ROW_INSET * 2.,
            ),
            Surface::Menu => {
                let w = self
                    .menu_list()
                    .iter()
                    .map(|r| {
                        (r.label.chars().count() as f32 * 7.4
                            + r.shortcut.chars().count() as f32 * 7.4
                            + if r.children.is_empty() { 0. } else { 18. }
                            + if r.checked || self.surface == Surface::Menu { 26. } else { 0. }
                            + m.inset * 2.)
                    })
                    .fold(0f32, f32::max)
                    .clamp(MENU_W.0, MENU_W.1);
                (w, self.row_count() as f32 * row + ROW_INSET * 2.)
            }
            _ => {
                let w = self
                    .menu_choices_width(t)
                    .clamp(200., PALETTE_W);
                (w, self.body_chrome(t, has_search) + self.row_count() as f32 * row + ROW_INSET * 2.)
            }
        }
    }

    fn menu_choices_width(&self, t: &pm_design::Tokens) -> f32 {
        match &self.body {
            Body::Picker(picker) => picker
                .choices
                .iter()
                .map(|c| {
                    c.label.chars().count() as f32 * 7.4
                        + c.detail.chars().count() as f32 * 3.5
                        + if c.checked.is_some() { 24. } else { 0. }
                        + t.metrics.inset * 2.
                })
                .fold(0f32, f32::max),
            Body::Menu(_) => ADD_MENU_WIDTH,
        }
    }

    /// The opening alpha as `born` ages through the menu fade.
    fn opacity(&self, t: &pm_design::Tokens) -> f32 {
        (self.born.elapsed().as_secs_f32() / fade_in(t).as_secs_f32()).min(1.)
    }

    /// The lit row's index for a picker (point/keyed over `rows()`).
    fn lit(&self) -> Option<usize> {
        self.hover.or(self.keyed).or(match &self.body {
            Body::Picker(p) => p.lit(),
            _ => None,
        })
    }

    /// One picker row drawn as the Mac draws it: check mark, label, detail,
    /// trailing affordances (flyout arrow, provider dot, modified dot).
    fn picker_row(
        &self,
        place: usize,
        row: PickerRow,
        lit: bool,
        t: &pm_design::Tokens,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (m, c) = (t.metrics, &t.colors);
        let row_r = t.radius.nested(
            if self.surface == Surface::Palette {
                PALETTE_RADIUS
            } else {
                t.radius.lg
            },
            ROW_INSET,
        );
        let picker = match &self.body {
            Body::Picker(p) => p,
            _ => return None,
        };
        match row {
            PickerRow::Category(index) => {
                let choice = &picker.choices[index];
                let base = div()
                    .id(("cat", index))
                    .h(px(self.row_h(t)))
                    .px(px(m.inset))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(t.typography.body))
                    .text_color(rgb(if lit { c.text } else { c.muted }))
                    .when(lit, |d| d.bg(rgb(c.hover)).rounded(px(row_r)))
                    .child(choice.label.clone())
                    .child(div().text_color(rgb(c.muted)).child("›"))
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        if this.hover != Some(place) {
                            this.hover = Some(place);
                            this.keyed = None;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose(place, window, cx);
                    }));
                Some(base.into_any_element())
            }
            PickerRow::Provider(index) => {
                let choice = &picker.choices[index];
                Some(
                    div()
                        .id(("prov", index))
                        .h(px(self.row_h(t)))
                        .px(px(m.inset))
                        .flex()
                        .items_center()
                        .text_size(px(t.typography.body))
                        .text_color(rgb(c.muted))
                        .child(choice.label.clone())
                        .into_any_element(),
                )
            }
            PickerRow::Choice(index) => {
                let choice = &picker.choices[index];
                let lit_row = lit || picker.lit() == Some(place);
                let mut row = div()
                    .id(("row", index))
                    .h(px(self.row_h(t)))
                    .px(px(m.inset))
                    .flex()
                    .items_center()
                    .gap(px(m.gap))
                    .rounded(px(row_r))
                    .text_size(px(t.typography.body))
                    .text_color(rgb(c.text))
                    .when(lit_row, |d| d.bg(rgb(c.hover)));
                let is_palette = self.surface == Surface::Palette;
                if is_palette {
                    // The palette's leading icon: `row_symbol`'s glyph in
                    // its tone ink in a 20 pt square, like the Mac's
                    // `spotlight::RowDecoration`.
                    let (name, tone) =
                        palette_row_symbol(&choice.command, &choice.category);
                    row = row.child(
                        div()
                            .w(px(20.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(symbol::symbol(
                                name,
                                14.,
                                Weight::Regular,
                                tone_ink(tone, lit_row, t),
                                w,
                            )),
                    );
                } else {
                    // The check/icon column only exists when some row uses
                    // it (the Mac's `checks` lead).
                    let checks = picker.choices.iter().any(|c| {
                        c.checked.is_some() || c.menu_icon.is_some()
                    });
                    if checks {
                        if let Some(checked) = choice.checked {
                            row = row.child(
                                div()
                                    .w(px(16.))
                                    .text_color(rgb(if checked {
                                        c.accent
                                    } else {
                                        c.text
                                    }))
                                    .child(if checked { "✓" } else { "" }),
                            );
                        } else if let Some(name) = choice.menu_icon {
                            row = row.child(
                                div().w(px(16.)).flex_none().flex().items_center().child(
                                    symbol::symbol(
                                        name,
                                        m.symbol_inline - 2.,
                                        Weight::Medium,
                                        c.secondary,
                                        w,
                                    ),
                                ),
                            );
                        } else {
                            row = row.child(div().w(px(16.)));
                        }
                    }
                }
                if let Some(rgbv) = choice.swatch {
                    row = row.child(
                        div()
                            .w(px(10.))
                            .h(px(10.))
                            .rounded(px(5.))
                            .bg(rgb((rgbv & 0x00ff_ffff) as u32)),
                    );
                }
                let mut label = div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(choice.display_label(&picker.query));
                if let Some(family) = &choice.font {
                    label = label.font_family(family.clone());
                }
                row = row.child(label);
                if !choice.detail.is_empty() {
                    row = row.child(
                        div()
                            .text_color(rgb(c.muted))
                            .text_size(px(t.typography.minimum))
                            .child(choice.detail.clone()),
                    );
                }
                if choice.modified {
                    row = row.child(div().w(px(6.)).h(px(6.)).rounded(px(3.)).bg(rgb(c.accent)));
                }
                let row = row
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        if this.hover != Some(place) {
                            this.hover = Some(place);
                            this.keyed = None;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose(place, window, cx);
                    }));
                let mut any = row.into_any_element();
                if choice.separator_after {
                    any = div()
                        .child(any)
                        .child(
                            div()
                                .h(px(1.))
                                .mx(px(m.inset))
                                .my(px(m.gap * 0.5))
                                .bg(rgb(c.separator)),
                        )
                        .into_any_element();
                }
                Some(any)
            }
        }
    }

    /// A `MenuEntry` row: check column, label, shortcut or flyout arrow.
    fn menu_row(
        &self,
        place: usize,
        row: &MenuRow,
        lit: bool,
        t: &pm_design::Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (m, c) = (t.metrics, &t.colors);
        let row_r = t.radius.nested(t.radius.lg, ROW_INSET);
        if row.separator {
            return div()
                .h(px(1.))
                .mx(px(m.inset))
                .my(px(m.gap * 0.5))
                .bg(rgb(c.separator))
                .into_any_element();
        }
        if row.header {
            return div()
                .h(px(m.row))
                .px(px(m.inset))
                .flex()
                .items_center()
                .text_size(px(t.typography.minimum))
                .text_color(rgb(c.muted))
                .child(row.label.clone())
                .into_any_element();
        }
        let mut el = div()
            .id(("menu", place))
            .h(px(m.row))
            .px(px(m.inset))
            .flex()
            .items_center()
            .gap(px(m.gap))
            .rounded(px(row_r))
            .text_size(px(t.typography.body))
            .text_color(rgb(if row.enabled { c.text } else { c.faint }))
            .when(lit && row.enabled, |d| d.bg(rgb(c.hover)))
            .child(
                div()
                    .w(px(16.))
                    .text_color(rgb(c.accent))
                    .child(if row.checked { "✓" } else { "" }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(row.label.clone()),
            );
        if !row.children.is_empty() {
            el = el.child(div().text_color(rgb(c.muted)).child("›"));
        } else if !row.shortcut.is_empty() {
            el = el.child(
                div()
                    .text_color(rgb(c.muted))
                    .child(row.shortcut.clone()),
            );
        }
        el.on_mouse_move(cx.listener(move |this, _, _, cx| {
            if this.hover != Some(place) {
                this.hover = Some(place);
                this.keyed = None;
                cx.notify();
            }
        }))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.choose(place, window, cx);
        }))
        .into_any_element()
    }
}

/// The card's window handle in the registry matches this `Window`'s.
fn cx_window_handle(window: &Window) -> AnyWindowHandle {
    window.window_handle()
}

impl Render for Popup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.watching {
            self.watching = true;
            self.activated = window.is_window_active();
            if self.search.is_none() {
                window.focus(&self.focus, cx);
            }
            cx.observe_window_activation(window, |this, window, cx| {
                // Clicking elsewhere deactivates the pop-up; close it (the
                // flyout is `focus: false`, so opening one never fires
                // this). Activation can lag the first render, so only a
                // window that held focus and lost it counts as dismissed.
                if window.is_window_active() {
                    this.activated = true;
                } else if this.activated {
                    this.close(window, cx);
                }
            })
            .detach();
        }
        let t = self.host.borrow().tokens.clone();
        let (m, c) = (t.metrics, &t.colors);
        let alpha = self.opacity(&t);
        if alpha < 1. {
            window.request_animation_frame();
        }
        let (card_r, row_inset) = match self.surface {
            Surface::Palette => (PALETTE_RADIUS, ROW_INSET),
            _ => (t.radius.lg, t.space.sm),
        };
        let lit = self.lit();
        let mut rows = Vec::new();
        match &self.body {
            Body::Menu(_) => {
                for (place, row) in self.menu_list().iter().enumerate() {
                    rows.push(self.menu_row(place, row, lit == Some(place), &t, cx));
                }
            }
            Body::Picker(picker) => {
                for (place, prow) in picker.rows().into_iter().enumerate() {
                    if let Some(el) = self.picker_row(place, prow, lit == Some(place), &t, window, cx)
                    {
                        rows.push(el);
                    }
                }
            }
        }
        let mut card = div()
            .id("popup.card")
            .track_focus(&self.focus)
            .key_context("Popup")
            .on_key_down(cx.listener(Self::key))
            .on_scroll_wheel(cx.listener(|this, e: &ScrollWheelEvent, window, cx| {
                let t = this.host.borrow().tokens.clone();
                let delta = e.delta.pixel_delta(px(this.row_h(&t))).y;
                this.scroll = (this.scroll - f32::from(delta))
                    .clamp(0., this.max_scroll(window, &t));
                cx.notify();
            }))
            .relative()
            .w_full()
            .h_full()
            .overflow_hidden()
            .rounded(px(card_r))
            .opacity(alpha)
            .bg(rgb(if self.surface == Surface::Palette {
                c.floating
            } else {
                c.floating
            }))
            .border_1()
            .border_color(rgb(c.hairline))
            .shadow_md();
        // The search band for palette/field surfaces.
        if let Some(field) = &self.search {
            card = card.child(
                div()
                    .h(px(if self.surface == Surface::Palette {
                        PALETTE_HEADER
                    } else {
                        m.control + m.gap
                    }))
                    .px(px(m.inset))
                    .flex()
                    .items_center()
                    .gap(px(m.gap))
                    .child(div().child(symbol::symbol(
                        "magnifyingglass",
                        12.,
                        Weight::Regular,
                        c.muted,
                        window,
                    )))
                    .child(field.clone().into_any_element()),
            );
            card = card.child(div().h(px(1.)).mx(px(m.inset)).bg(rgb(c.separator)));
        }
        let scroll = self.scroll;
        let body = div()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .px(px(row_inset))
            .py(px(row_inset))
            .child(
                div()
                    .relative()
                    .top(px(-scroll))
                    .flex()
                    .flex_col()
                    .children(rows),
            );
        card = card.child(body);
        // The palette's hint footer (recents count lives on the Mac here).
        if self.surface == Surface::Palette {
            card = card.child(div().h(px(1.)).mx(px(m.inset)).bg(rgb(c.separator)));
            card = card.child(
                div()
                    .h(px(PALETTE_FOOTER))
                    .px(px(m.inset))
                    .flex()
                    .items_center()
                    .text_size(px(t.typography.minimum))
                    .text_color(rgb(c.muted))
                    .child(
                        match &self.body {
                            Body::Picker(p) if !p.query.trim().is_empty() => {
                                format!("{} results", p.filtered().len())
                            }
                            _ => String::new(),
                        },
                    ),
            );
        }
        // NSMenu's clipped-edge affordance: rows scroll under a fade with a
        // scroll arrow — top once scrolled, bottom while more rows follow.
        let max_scroll = self.max_scroll(window, &t);
        if max_scroll > 0. {
            let fade = 20.;
            let tone = rgb_to_hsla(rgb(c.floating));
            let solid = linear_color_stop(tone, 0.);
            let clear = linear_color_stop(tone.opacity(0.), 0.);
            let chrome_top = if self.search.is_some() {
                if self.surface == Surface::Palette {
                    PALETTE_HEADER + 1.
                } else {
                    m.control + m.gap + 1.
                }
            } else {
                0.
            };
            let chrome_bottom = if self.surface == Surface::Palette {
                PALETTE_FOOTER + 1.
            } else {
                0.
            };
            if self.scroll > 0. {
                card = card.child(
                    div()
                        .absolute()
                        .top(px(chrome_top))
                        .left_0()
                        .right_0()
                        .h(px(fade))
                        .bg(linear_gradient(180., solid, clear))
                        .flex()
                        .items_start()
                        .justify_center()
                        .text_size(px(t.typography.minimum))
                        .text_color(rgb(c.muted))
                        .child(symbol::symbol("chevron.up", 8., Weight::Semibold, c.muted, window)),
                );
            }
            if self.scroll < max_scroll {
                card = card.child(
                    div()
                        .absolute()
                        .bottom(px(chrome_bottom))
                        .left_0()
                        .right_0()
                        .h(px(fade))
                        .bg(linear_gradient(180., clear, solid))
                        .flex()
                        .items_end()
                        .justify_center()
                        .text_size(px(t.typography.minimum))
                        .text_color(rgb(c.muted))
                        .child(symbol::symbol(
                            "chevron.down",
                            8.,
                            Weight::Semibold,
                            c.muted,
                            window,
                        )),
                );
            }
        }
        self.fit_rows(window);
        card
    }
}

/// The `PopUp` window's anchor maths; `Rect` is the host's `layout::Rect`.
fn anchored(
    anchor: Option<[f32; 4]>,
    size: (f32, f32),
    viewport: (f32, f32),
    surface: Surface,
) -> (f32, f32) {
    match surface {
        Surface::Palette => {
            // Spotlight-centred near the top, as the Mac palette floats.
            (
                ((viewport.0 - size.0) / 2.).max(0.),
                (viewport.1 * 0.22).max(24.),
            )
        }
        _ => {
            let Some([ax, ay, _aw, ah]) = anchor else {
                return (
                    ((viewport.0 - size.0) / 2.).max(0.),
                    ((viewport.1 - size.1) / 2.).max(0.),
                );
            };
            // Below the anchor when it fits; above otherwise (`popup_frame`).
            let below = ay + ah + ANCHOR_GAP + size.1 <= viewport.1;
            let y = if below {
                ay + ah + ANCHOR_GAP
            } else {
                (ay - ANCHOR_GAP - size.1).max(0.)
            };
            let x = ax.clamp(0., (viewport.0 - size.0).max(0.));
            (x, y)
        }
    }
}

/// Sizing, opening and registering a card window for a request. Generic over
/// the calling view so Settings controls can open a card directly from their
/// own window while editor controls keep the editor's queued drain.
pub(crate) fn open<V: 'static>(
    host: &Rc<RefCell<Host>>,
    request: Request,
    owner: &Window,
    cx: &mut Context<V>,
) {
    let viewport = owner.viewport_size();
    let viewport = (f32::from(viewport.width), f32::from(viewport.height));
    let (surface, body, placeholder, dismiss, completion, pick, anchor) = match request {
        Request::Menu {
            items,
            at,
            completion,
        } => (
            Surface::Menu,
            Body::Menu(menu_rows(&items)),
            String::new(),
            None,
            completion,
            None,
            Some([at.0, at.1, 0., 0.]),
        ),
        Request::MenuPick { items, at, pick } => (
            Surface::Menu,
            Body::Menu(menu_rows(&items)),
            String::new(),
            None,
            None,
            Some(pick),
            Some(at),
        ),
        Request::Choices {
            choices,
            anchor,
            page,
            dismiss,
            placeholder,
            surface,
            grouped,
            recents,
        } => {
            let mut picker = Picker {
                choices,
                recents,
                page: page.or(match surface {
                    Surface::Palette => Some(PALETTE_PAGE),
                    _ => None,
                }),
                open: true,
                grouped,
                ..Default::default()
            };
            if surface == Surface::Palette {
                picker.grouped = false;
            }
            (
                surface,
                Body::Picker(picker),
                placeholder,
                dismiss,
                None,
                None,
                anchor,
            )
        }
        Request::Update { choices, dismiss } => {
            OPEN.with(|list| {
                for open in list.borrow().iter() {
                    let _ = open.entity.update(cx, |this, cx| {
                        if let Body::Picker(p) = &mut this.body {
                            p.choices = choices.clone();
                            if let Some(d) = &dismiss {
                                this.dismiss = Some(d.clone());
                            }
                            cx.notify();
                        }
                    });
                }
            });
            return;
        }
        Request::View {
            anchor,
            size,
            fullscreen,
            close_on_deactivate,
            make,
            on_close,
        } => {
            open_guest(
                host,
                owner,
                anchor,
                size,
                fullscreen,
                close_on_deactivate,
                make,
                on_close,
                cx,
            );
            return;
        }
        Request::ViewApply(apply) => {
            apply(cx);
            return;
        }
        Request::Dismiss => {
            cx.defer(|cx| close_all(cx));
            return;
        }
    };
    let has_search = matches!(surface, Surface::Palette | Surface::Field)
        || !placeholder.is_empty();
    let tokens = host.borrow().tokens.clone();
    // Measure off a throwaway Popup so placement knows the card's size.
    let mut probe = Popup {
        host: host.clone(),
        surface,
        body: match &body {
            Body::Menu(rows) => Body::Menu(
                rows.iter()
                    .map(|r| MenuRow {
                        label: r.label.clone(),
                        shortcut: r.shortcut.clone(),
                        enabled: r.enabled,
                        checked: r.checked,
                        header: r.header,
                        separator: r.separator,
                        children: r.children.clone(),
                        stays: r.stays,
                        command: r.command.clone(),
                        args: r.args.clone(),
                    })
                    .collect(),
            ),
            Body::Picker(_) => Body::Picker(Picker::default()),
        },
        child: None,
        keyed: None,
        hover: None,
        typed: (String::new(), Instant::now()),
        scroll: 0.,
        resizing: None,
        search: None,
        dismiss: None,
        completion: None,
        pick: None,
        born: Instant::now(),
        watching: true,
        activated: true,
        focus: cx.focus_handle(),
        _subs: Vec::new(),
    };
    let _ = &mut probe;
    if let Body::Picker(p) = &body {
        // The probe sizes by the picker's rows, not its own empty one.
        probe.body = Body::Picker(Picker {
            choices: p.choices.clone(),
            recents: p.recents.clone(),
            page: p.page,
            grouped: p.grouped,
            ..Default::default()
        });
    }
    let (mut w, mut h) = probe.content_size(&tokens, has_search);
    if matches!(surface, Surface::Menu) && w == MENU_W.0 {
        w = w.max(180.);
    }
    h = h.min(probe.max_card_h(&tokens));
    let (x, y) = anchored(anchor, (w, h), viewport, surface);
    let origin = owner.bounds().origin;
    let bounds = Bounds {
        origin: point(origin.x + px(x), origin.y + px(y)),
        size: size(px(w), px(h)),
    };
    let host_rc = host.clone();
    let parent = Some(owner.window_handle());
    cx.defer_in(owner, move |_, _window, cx| {
        // One pop-up at a time, like the Mac's `show_popup` replacing the
        // visible card.
        close_all(cx);
        let handle = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                kind: WindowKind::PopUp,
                is_movable: false,
                focus: true,
                show: true,
                windows_window_background: WindowsWindowBackground::Blurred,
                window_decorations: Some(WindowDecorations::Client),
                parent,
                ..Default::default()
            },
            move |window, cx| {
                let search = has_search.then(|| {
                    cx.new(|cx| {
                        let mut f = TextField::new(
                            TextKind::Form,
                            "search",
                            "",
                            tokens,
                            window,
                            cx,
                        );
                        f.set_placeholder(&placeholder);
                        f.set_bare(true);
                        f.set_escape_cancels(true);
                        f
                    })
                });
                if let Some(field) = &search {
                    field.update(cx, |f, cx| f.begin_editing(cx));
                }
                cx.new(|cx| {
                    Popup::new(host_rc, surface, body, search, dismiss, completion, pick, cx)
                })
            },
        );
        let Ok(handle) = handle else {
            crate::win::host::pending("popup window");
            return;
        };
        let any: AnyWindowHandle = handle.into();
        if let Some(entity) = any.downcast::<Popup>().and_then(|h| h.entity(&*cx).ok()) {
            note(Open { window: any, entity: entity.downgrade() });
        }
    });
}

/// Queue a pop-up request from app code (the colour panel, the screen
/// sampler): the editor's render pass drains it. Repaints so a request
/// posted outside event handling still reaches the drain promptly.
pub fn request(host: &Rc<RefCell<Host>>, request: Request) {
    host.borrow_mut().popup_requests.borrow_mut().push(request);
    host.borrow().repaint();
}

/// `Host`'s queued asks: the editor drains them during render so window
/// creation stays on the UI pass.
pub fn drain(
    host: &Rc<RefCell<Host>>,
    window: &mut Window,
    cx: &mut Context<crate::view::Editor>,
) {
    let requests: Vec<Request> = host.borrow_mut().popup_requests.borrow_mut().drain(..).collect();
    for request in requests {
        open(host, request, window, cx);
    }
}

// ---------------------------------------------------------------------------
// Guest cards (Request::View): a caller-built root in a pop-up window.
// ---------------------------------------------------------------------------

/// The slot `Request::View::make` fills with its window's handle so the
/// guest's own view can close it (the colour panel's Finish).
pub type GuestSlot = Rc<RefCell<Option<AnyWindowHandle>>>;

struct OpenGuest {
    window: AnyWindowHandle,
    entity: WeakEntity<Guest>,
}
thread_local! {
    static GUESTS: RefCell<Vec<OpenGuest>> = const { RefCell::new(Vec::new()) };
}

/// The root of a `Request::View` window: hosts the caller's `AnyView`,
/// focuses it, and ends the card on Escape or (when asked) deactivation.
pub struct Guest {
    view: AnyView,
    on_close: Option<Rc<dyn Fn(&mut App)>>,
    close_on_deactivate: bool,
    activated: bool,
    watching: bool,
    focus: FocusHandle,
}
impl Guest {
    /// Run `on_close` once and take the window down.
    fn end(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = self.on_close.take() {
            f(cx);
        }
        window.remove_window();
    }
}
impl Render for Guest {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.watching {
            self.watching = true;
            if self.close_on_deactivate {
                cx.observe_window_activation(window, |this, window, cx| {
                    // As `Popup`: only a window that held focus and lost it
                    // counts as dismissed (activation can lag the first draw).
                    if window.is_window_active() {
                        this.activated = true;
                    } else if this.activated {
                        this.end(window, cx);
                    }
                })
                .detach();
            }
            window.focus(&self.focus, cx);
            // A close that does not come through `end` (the window's own
            // close button, Escape on the guest's HWND) still resolves.
            let entity = cx.entity();
            window.on_window_should_close(cx, move |_, cx| {
                let _ = entity.update(cx, |this, cx| {
                    if let Some(f) = this.on_close.take() {
                        f(cx);
                    }
                });
                true
            });
        }
        div()
            .id("popup.guest")
            .track_focus(&self.focus)
            .size_full()
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                if e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.end(window, cx);
                }
            }))
            .child(self.view.clone())
    }
}

/// Opens a `Request::View` card: centred over the owner without an anchor,
/// covering the owner's display when `fullscreen` (the screen sampler).
#[allow(clippy::too_many_arguments)]
fn open_guest<V: 'static>(
    host: &Rc<RefCell<Host>>,
    owner: &Window,
    anchor: Option<[f32; 4]>,
    size: (f32, f32),
    fullscreen: bool,
    close_on_deactivate: bool,
    make: Rc<dyn Fn(&mut Window, &mut App, GuestSlot) -> AnyView>,
    on_close: Option<Rc<dyn Fn(&mut App)>>,
    cx: &mut Context<V>,
) {
    let _ = host;
    let viewport = owner.viewport_size();
    let viewport = (f32::from(viewport.width), f32::from(viewport.height));
    let (x, y) = if fullscreen {
        (0., 0.)
    } else {
        anchored(anchor, size, viewport, Surface::Picker)
    };
    let origin = owner.bounds().origin;
    let mut bounds = Bounds {
        origin: point(origin.x + px(x), origin.y + px(y)),
        size: gpui::size(px(size.0), px(size.1)),
    };
    if fullscreen && let Some(display) = owner.display(cx) {
        bounds = display.bounds();
    }
    let parent = Some(owner.window_handle());
    let slot: GuestSlot = Rc::new(RefCell::new(None));
    cx.defer_in(owner, move |_, _window, cx| {
        let bounds = bounds;
        let handle = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                kind: WindowKind::PopUp,
                is_movable: false,
                focus: true,
                show: true,
                windows_window_background: WindowsWindowBackground::Blurred,
                window_decorations: Some(WindowDecorations::Client),
                parent,
                ..Default::default()
            },
            move |window, cx| {
                *slot.borrow_mut() = Some(window.window_handle());
                let view = make(window, cx, slot.clone());
                cx.new(|cx| Guest {
                    view,
                    on_close,
                    close_on_deactivate,
                    activated: false,
                    watching: false,
                    focus: cx.focus_handle(),
                })
            },
        );
        let Ok(handle) = handle else {
            crate::win::host::pending("guest window");
            return;
        };
        let any: AnyWindowHandle = handle.into();
        if let Some(entity) = any.downcast::<Guest>().and_then(|h| h.entity(&*cx).ok()) {
            GUESTS.with(|list| {
                list.borrow_mut().push(OpenGuest {
                    window: any,
                    entity: entity.downgrade(),
                })
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{Body, Open, Popup, Surface, menu_rows, note, showing};
    use crate::host_model::MenuEntry;
    use gpui::TestAppContext;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[gpui::test]
    fn choosing_a_menu_item_closes_after_its_click_handler(cx: &mut TestAppContext) {
        let (host, rx) = crate::win::host::tests::test_host();
        let host = Rc::new(RefCell::new(host));
        let (popup, cx) = cx.add_window_view(|_, cx| {
            Popup::new(
                host,
                Surface::Menu,
                Body::Menu(menu_rows(&[MenuEntry::item("Shape", "newShape")])),
                None,
                None,
                None,
                None,
                cx,
            )
        });
        cx.update(|window, cx| {
            note(Open {
                window: window.window_handle(),
                entity: popup.downgrade(),
            });
            popup.update(cx, |popup, cx| popup.choose(0, window, cx));
        });
        cx.run_until_parked();
        assert!(!showing());
        assert_eq!(rx.try_recv().unwrap().name, "newShape");
    }
}
