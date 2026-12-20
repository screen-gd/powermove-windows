//! Windows `Host`: the per-window bridge the GPUI editor talks to, mirroring
//! the AppKit `native::Host`. The toolbar, tab strip, menus and sheets are
//! GPUI/Win32 chrome; methods whose native piece is still missing call
//! [`pending`], which logs `windows-port: pending <name>` once per name.
use crate::host_model::{
    Command, ExportActivity, ExtensionToolbarMod, MenuEntry, MenuState, NativePanelGeometry,
    TOOLS, TaskStatus,
};
use crate::keyboard::{Binding, Class, Effect, Key, Resolver};
use gpui::AppContext;
use pm_design::Tokens;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardState, MAPVK_VK_TO_CHAR, MapVirtualKeyW, SetKeyboardState, ToUnicode,
    VIRTUAL_KEY,
    VK_0, VK_1, VK_2, VK_3, VK_4, VK_5, VK_6, VK_7, VK_8, VK_9, VK_ABNT_C1, VK_APPS,
    VK_BACK, VK_BROWSER_BACK, VK_BROWSER_FORWARD, VK_CONTROL, VK_DELETE,
    VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8,
    VK_F9, VK_F10, VK_F11, VK_F12, VK_F13, VK_F14, VK_F15, VK_F16, VK_F17, VK_F18, VK_F19,
    VK_F20, VK_F21, VK_F22, VK_F23, VK_F24, VK_HOME, VK_INSERT, VK_LEFT, VK_LMENU,
    VK_LWIN, VK_MENU, VK_NEXT, VK_OEM_1, VK_OEM_102, VK_OEM_2, VK_OEM_3, VK_OEM_4,
    VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_8, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD,
    VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_RMENU, VK_RWIN, VK_SHIFT, VK_SPACE,
    VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, GWLP_WNDPROC, GetClientRect, GetCursorPos, GetForegroundWindow,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, IsZoomed, PostMessageW,
    SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    WNDPROC, WM_CHAR, WM_KEYUP, WM_NCDESTROY, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_USER,
};

thread_local! {
    static HOSTS: RefCell<HashMap<isize, std::rc::Weak<RefCell<Host>>>> = RefCell::new(HashMap::new());
    /// The GPUI window procedure each subclassed editor window forwards to.
    static WINDOW_PROCS: RefCell<HashMap<isize, isize>> = RefCell::new(HashMap::new());
}

/// GPUI's internal key-down message (`gpui_windows` sends it while translating
/// the queue's `WM_KEYDOWN`; returning 0 consumes the original key).
const WM_GPUI_KEYDOWN: u32 = WM_USER + 8;
/// The shell's own replay message. Posting the original key-down's parameters
/// would let a later press of the same key masquerade as the replay.
const WM_SHELL_KEY_REPLAY: u32 = WM_USER + 0x40;

/// One intercepted key press kept until its shortcut resolution completes.
#[derive(Clone)]
struct PendingKey {
    wparam: WPARAM,
    lparam: LPARAM,
    chars: Option<String>,
    keyboard_state: [u8; 256],
    up: bool,
    sys: bool,
}

/// Whether `vk` is down now.
fn pressed(vk: VIRTUAL_KEY) -> bool {
    (unsafe { GetKeyState(vk.0 as i32) }) < 0
}

/// The layout-independent names GPUI gives keys that are not characters.
fn immutable_key(vkey: VIRTUAL_KEY) -> Option<&'static str> {
    Some(match vkey {
        VK_SPACE => "space",
        VK_BACK => "backspace",
        VK_RETURN => "enter",
        VK_TAB => "tab",
        VK_UP => "up",
        VK_DOWN => "down",
        VK_RIGHT => "right",
        VK_LEFT => "left",
        VK_HOME => "home",
        VK_END => "end",
        VK_PRIOR => "pageup",
        VK_NEXT => "pagedown",
        VK_BROWSER_BACK => "back",
        VK_BROWSER_FORWARD => "forward",
        VK_ESCAPE => "escape",
        VK_INSERT => "insert",
        VK_DELETE => "delete",
        VK_APPS => "menu",
        VK_F1 => "f1",
        VK_F2 => "f2",
        VK_F3 => "f3",
        VK_F4 => "f4",
        VK_F5 => "f5",
        VK_F6 => "f6",
        VK_F7 => "f7",
        VK_F8 => "f8",
        VK_F9 => "f9",
        VK_F10 => "f10",
        VK_F11 => "f11",
        VK_F12 => "f12",
        VK_F13 => "f13",
        VK_F14 => "f14",
        VK_F15 => "f15",
        VK_F16 => "f16",
        VK_F17 => "f17",
        VK_F18 => "f18",
        VK_F19 => "f19",
        VK_F20 => "f20",
        VK_F21 => "f21",
        VK_F22 => "f22",
        VK_F23 => "f23",
        VK_F24 => "f24",
        _ => return None,
    })
}

/// The unshifted character key for a virtual key, as GPUI maps it.
fn key_from_vkey(vkey: VIRTUAL_KEY) -> Option<String> {
    let data = unsafe { MapVirtualKeyW(vkey.0 as u32, MAPVK_VK_TO_CHAR) };
    if data == 0 {
        return None;
    }
    char::from_u32(data & 0xffff).map(|c| c.to_ascii_lowercase().to_string())
}

/// What `vkey` types under exactly the modifiers named.
fn generated_key_char(
    vkey: VIRTUAL_KEY,
    scan_code: u32,
    control: bool,
    shift: bool,
    alt: bool,
) -> Option<String> {
    let mut state = [0u8; 256];
    if control {
        state[VK_CONTROL.0 as usize] = 0x80;
    }
    if shift {
        state[VK_SHIFT.0 as usize] = 0x80;
    }
    if alt {
        state[VK_MENU.0 as usize] = 0x80;
    }
    let mut buffer = [0u16; 8];
    let len = unsafe { ToUnicode(vkey.0 as u32, scan_code, Some(&state), &mut buffer, 0x5) };
    if len <= 0 {
        return None;
    }
    String::from_utf16(&buffer[..len as usize])
        .ok()
        .filter(|s| !s.is_empty() && !s.chars().next().is_some_and(char::is_control))
}

/// Whether Shift changes the key name rather than staying a modifier.
fn shifted_key_name(vkey: VIRTUAL_KEY) -> bool {
    matches!(
        vkey,
        VK_OEM_3
            | VK_OEM_MINUS
            | VK_OEM_PLUS
            | VK_OEM_4
            | VK_OEM_5
            | VK_OEM_6
            | VK_OEM_1
            | VK_OEM_7
            | VK_OEM_COMMA
            | VK_OEM_PERIOD
            | VK_OEM_2
            | VK_OEM_102
            | VK_OEM_8
            | VK_ABNT_C1
            | VK_0
            | VK_1
            | VK_2
            | VK_3
            | VK_4
            | VK_5
            | VK_6
            | VK_7
            | VK_8
            | VK_9
    )
}

/// The text this key press types, matching GPUI's `process_key` closely
/// enough that a declined shortcut can be replayed as the original typing.
fn typed_text(vkey: VIRTUAL_KEY, scan_code: u32, keyboard_state: &[u8; 256]) -> Option<String> {
    let mut buffer = [0u16; 8];
    let len = unsafe {
        ToUnicode(
            vkey.0 as u32,
            scan_code,
            Some(keyboard_state),
            &mut buffer,
            0x4,
        )
    };
    if len == 0 {
        return None;
    }
    let chars = &buffer[..len.unsigned_abs() as usize];
    String::from_utf16(chars)
        .ok()
        .filter(|s| !s.is_empty() && !s.chars().next().is_some_and(char::is_control))
}

/// The shifted-key fallback the Mac resolver applies by key code, written
/// for Windows set-1 scan codes. It keeps shortcuts such as Shift-8 and
/// Shift-/ physical while Shift-= remains the literal `+` key.
fn shifted_scan_key(key: String, scan_code: u32, shift: bool) -> String {
    if !shift {
        return key;
    }
    match scan_code {
        0x02 => "1".into(),
        0x03 => "2".into(),
        0x04 => "3".into(),
        0x05 => "4".into(),
        0x06 => "5".into(),
        0x07 => "6".into(),
        0x08 => "7".into(),
        0x09 => "8".into(),
        0x0a => "9".into(),
        0x0b => "0".into(),
        0x1a => "[".into(),
        0x1b => "]".into(),
        0x27 => ";".into(),
        0x28 => "'".into(),
        0x29 => "`".into(),
        0x2b => "\\".into(),
        0x33 => ",".into(),
        0x34 => ".".into(),
        0x35 => "/".into(),
        _ => key,
    }
}

/// Whether an accelerator is Settings' own primary-comma chord, which an
/// extension binding must not take over. Ctrl is Windows' primary modifier.
fn settings_accelerator((key, flags): &(String, u64)) -> bool {
    key == "," && (*flags == 1 << 20 || *flags == 1 << 18)
}

/// The resolver chord, repeat flag and typed text for one `WM_GPUI_KEYDOWN`.
fn key_details(wparam: WPARAM, lparam: LPARAM) -> Option<(String, bool, Option<String>, [u8; 256])> {
    let vkey = VIRTUAL_KEY((wparam.0 & 0xffff) as u16);
    if matches!(
        vkey,
        VK_SHIFT | VK_CONTROL | VK_MENU | VK_LMENU | VK_RMENU | VK_LWIN | VK_RWIN
    ) {
        return None;
    }
    let scan_code = ((lparam.0 >> 16) & 0xff) as u32;
    let shift = pressed(VK_SHIFT);
    let key = immutable_key(vkey).map(str::to_owned).or_else(|| {
        let key = if shift && shifted_key_name(vkey) {
            generated_key_char(vkey, scan_code, false, true, false)
        } else {
            key_from_vkey(vkey)
        }?;
        Some(shifted_scan_key(key, scan_code, shift))
    })?;
    let mut chord = String::new();
    if pressed(VK_LWIN) || pressed(VK_RWIN) {
        chord.push_str("cmd+");
    }
    if pressed(VK_CONTROL) {
        chord.push_str("ctrl+");
    }
    if pressed(VK_MENU) {
        chord.push_str("alt+");
    }
    if shift {
        chord.push_str("shift+");
    }
    chord.push_str(&key);
    let mut keyboard_state = [0u8; 256];
    if unsafe { GetKeyboardState(&mut keyboard_state) }.is_err() {
        return None;
    }
    let chars = typed_text(vkey, scan_code, &keyboard_state);
    Some((chord, lparam.0 & (1 << 30) != 0, chars, keyboard_state))
}

/// Calls the GPUI procedure a subclassed editor window replaced.
fn call_original_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let proc = WINDOW_PROCS.with(|procs| procs.borrow().get(&(hwnd.0 as isize)).copied());
    let Some(proc) = proc else {
        return LRESULT(0);
    };
    let proc: WNDPROC = unsafe { std::mem::transmute(proc) };
    unsafe { CallWindowProcW(proc, hwnd, msg, wparam, lparam) }
}

/// Sends a declined key to GPUI as the key-down it originally was, then lets
/// the resolver look at the keys queued behind it.
fn key_replay_message(hwnd: HWND, token: u64) -> LRESULT {
    let Some(host) = for_hwnd(hwnd) else {
        return LRESULT(0);
    };
    let (event, typed) = {
        let mut h = host.borrow_mut();
        (h.in_flight.remove(&token), h.typed.remove(&token))
    };
    let Some(event) = event else {
        return LRESULT(0);
    };
    let stale = typed && !host.borrow().keyboard_control_focus.get();
    if stale {
        host.borrow_mut().replayed(token);
        return LRESULT(0);
    }
    let message = if event.up {
        if event.sys { WM_SYSKEYUP } else { WM_KEYUP }
    } else {
        WM_GPUI_KEYDOWN
    };
    // GPUI reads modifiers and typed text from the thread's present keyboard
    // state. Give the replay the state of the press it is standing in for,
    // then put the present state back (a quick Ctrl tap may have ended while
    // its command was being answered).
    let mut current_state = [0u8; 256];
    let state_read = unsafe { GetKeyboardState(&mut current_state) }.is_ok();
    if state_read {
        unsafe {
            let _ = SetKeyboardState(&event.keyboard_state);
        }
    }
    let result = call_original_proc(hwnd, message, event.wparam, event.lparam);
    if !event.up && result.0 != 0 {
        if let Some(chars) = &event.chars {
            for unit in chars.encode_utf16() {
                call_original_proc(hwnd, WM_CHAR, WPARAM(unit as usize), event.lparam);
            }
        }
        if event.sys {
            // Dispatching the original system key is what lets a declined
            // Alt shortcut (above all Alt-F4) reach DefWindowProc.
            call_original_proc(hwnd, WM_SYSKEYDOWN, event.wparam, event.lparam);
        }
    }
    if state_read {
        unsafe {
            let _ = SetKeyboardState(&current_state);
        }
    }
    host.borrow_mut().replayed(token);
    result
}

/// Handles one GPUI key-down before GPUI sees it. `Some` means the key was
/// consumed or held by the resolver; `None` forwards it unchanged.
fn key_down_message(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    let host = for_hwnd(hwnd)?;
    // Let the modal's default and cancel buttons take precedence over editor shortcuts.
    if matches!(VIRTUAL_KEY(wparam.0 as u16), VK_RETURN | VK_ESCAPE)
        && host.borrow().sheet_attached()
    {
        return None;
    }
    if host.borrow().recording.get() {
        return None;
    }
    let (chord, repeat, chars, keyboard_state) = key_details(wparam, lparam)?;
    let (effects, token) = {
        let mut h = host.borrow_mut();
        h.next_token += 1;
        let token = h.next_token;
        h.keys.insert(
            token,
            PendingKey {
                wparam,
                lparam,
                chars,
                keyboard_state,
                up: false,
                sys: lparam.0 & (1 << 29) != 0,
            },
        );
        let field = h.keyboard_control_focus.get();
        if field {
            h.typed.insert(token);
        }
        let effects = h.resolver.submit(Key {
            token,
            chord,
            field,
            repeat,
            up: false,
            compat: false,
        });
        (effects, token)
    };
    if matches!(effects.as_slice(), [Effect::Replay(t)] if *t == token) {
        // No binding even wanted this key: it keeps its original message, so
        // dead keys and IME input never make the replay round trip.
        let mut h = host.borrow_mut();
        h.keys.remove(&token);
        h.typed.remove(&token);
        let _ = h.resolver.replayed(token);
        return None;
    }
    host.borrow_mut().effects(effects);
    host.borrow().key_taken.set(true);
    Some(LRESULT(0))
}

/// Holds a key release behind the press whose shortcut is still resolving.
/// With nothing ahead it passes through directly, so ordinary keyups cost no
/// replay round trip.
fn key_up_message(hwnd: HWND, wparam: WPARAM, lparam: LPARAM, msg_sys: bool) -> Option<LRESULT> {
    let host = for_hwnd(hwnd)?;
    if host.borrow().recording.get() || !host.borrow().resolver.busy() {
        return None;
    }
    let (chord, _, _, keyboard_state) = key_details(wparam, lparam)?;
    let (effects, token) = {
        let mut h = host.borrow_mut();
        h.next_token += 1;
        let token = h.next_token;
        h.keys.insert(
            token,
            PendingKey {
                wparam,
                lparam,
                chars: None,
                keyboard_state,
                up: true,
                sys: msg_sys,
            },
        );
        let field = h.keyboard_control_focus.get();
        let effects = h.resolver.submit(Key {
            token,
            chord,
            field,
            repeat: false,
            up: true,
            compat: false,
        });
        (effects, token)
    };
    if matches!(effects.as_slice(), [Effect::Replay(t)] if *t == token) {
        let mut h = host.borrow_mut();
        h.keys.remove(&token);
        let _ = h.resolver.replayed(token);
        return None;
    }
    host.borrow_mut().effects(effects);
    Some(LRESULT(0))
}

/// The editor window procedure: shortcut resolution first, GPUI after it.
unsafe extern "system" fn host_window_procedure(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        let result = call_original_proc(hwnd, msg, wparam, lparam);
        WINDOW_PROCS.with(|procs| {
            procs.borrow_mut().remove(&(hwnd.0 as isize));
        });
        HOSTS.with(|hosts| {
            hosts.borrow_mut().remove(&(hwnd.0 as isize));
        });
        return result;
    }
    if msg == WM_SHELL_KEY_REPLAY {
        return key_replay_message(hwnd, wparam.0 as u64);
    }
    if (msg == WM_KEYUP || msg == WM_SYSKEYUP)
        && let Some(result) = key_up_message(hwnd, wparam, lparam, msg == WM_SYSKEYUP)
    {
        return result;
    }
    if msg == WM_GPUI_KEYDOWN
        && let Some(result) = key_down_message(hwnd, wparam, lparam)
    {
        return result;
    }
    call_original_proc(hwnd, msg, wparam, lparam)
}

/// Installs the resolver's key hook on one GPUI window.
fn install_key_hook(hwnd: HWND) {
    WINDOW_PROCS.with(|procs| {
        if procs.borrow().contains_key(&(hwnd.0 as isize)) {
            return;
        }
        let previous = unsafe {
            SetWindowLongPtrW(
                hwnd,
                GWLP_WNDPROC,
                host_window_procedure as *const () as usize as isize,
            )
        };
        if previous != 0 {
            procs.borrow_mut().insert(hwnd.0 as isize, previous);
        }
    });
}

/// The HWNDs of installed editor windows, for off-thread helpers
/// (`FlashWindowEx`, dialogs) that can't see the thread-local registry.
static EDITOR_HWNDS: std::sync::Mutex<Vec<isize>> = std::sync::Mutex::new(Vec::new());
/// What a tab-strip cell's `showPage:`/`closePage:` does. A lone window's
/// cells are `Page` indexes; a grouped strip adds other windows' project
/// cells (`Window`) and their pages (`WindowPage`), as the Mac's strip
/// merges the tab group's pages.
#[derive(Clone)]
enum StripTarget {
    Page(usize),
    Window(u64),
    WindowPage(u64, usize),
}
thread_local! {
    /// Tab groups by leader session id: member session ids in join order
    /// (the leader is not listed). NSWindow's tab group; on Windows each
    /// member stays its own window and the strip pretends they're tabs.
    static TAB_GROUPS: RefCell<std::collections::BTreeMap<u64, Vec<u64>>> =
        const { RefCell::new(std::collections::BTreeMap::new()) };
}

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
/// Clears the shell-key capture marker before one synchronous synthetic key.
pub(crate) fn begin_synthetic_key(hwnd: HWND) {
    if let Some(host) = for_hwnd(hwnd) {
        host.borrow().key_taken.set(false);
    }
}
/// Whether that key was taken by the shell resolver (including a pending
/// shortcut), rather than merely by the focused GPUI control.
pub(crate) fn synthetic_key_taken(hwnd: HWND) -> bool {
    for_hwnd(hwnd).is_some_and(|host| host.borrow().key_taken.get())
}
/// The Host whose session window id is `id` (`windowWithWindowNumber`).
fn host_for_window_id(id: u64) -> Option<Rc<RefCell<Host>>> {
    all().into_iter()
        .find(|h| h.borrow().window_id.get() == id)
}
/// Sends `name` to the window with session id `id`, no translation.
fn route_command(id: u64, name: &str) {
    if let Some(host) = host_for_window_id(id) {
        host.borrow().forward(name, vec![]);
    }
}
/// Shows or hides an editor window, recording the request instead when
/// onboarding is holding it.
fn show_editor_window(
    hwnd: HWND,
    command: windows::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD,
    visible: bool,
) {
    if gpui_windows::window_held(hwnd) {
        gpui_windows::set_held_window_visibility(hwnd, visible);
    } else {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(hwnd, command);
        }
    }
}

/// Focuses an editor window, recording the request instead when onboarding
/// is holding it.
fn focus_editor_window(hwnd: HWND) {
    if gpui_windows::window_held(hwnd) {
        gpui_windows::focus_held_window(hwnd);
    } else {
        unsafe {
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

/// Brings a host's window forward (`selectTab`'s raise). Its tab group's
/// other members hide, as the Mac's tab bar shows one window at a time.
fn activate_host(host: &Rc<RefCell<Host>>) {
    use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_RESTORE};
    let hwnd = host.borrow().hwnd;
    let others: Vec<HWND> = host
        .borrow()
        .group_members()
        .into_iter()
        .filter_map(|member| {
            let hwnd = member.borrow().hwnd;
            (hwnd != host.borrow().hwnd).then_some(hwnd)
        })
        .collect();
    for other in others {
        show_editor_window(other, SW_HIDE, false);
    }
    show_editor_window(hwnd, SW_RESTORE, true);
    focus_editor_window(hwnd);
}
/// `activate_host` by session id.
pub(crate) fn activate_window_id(id: u64) {
    if let Some(host) = host_for_window_id(id) {
        activate_host(&host);
    }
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

/// Width and height in Win32 pixels, shaped like `NSSize` for portable
/// callers that only read window geometry.
#[derive(Clone, Copy, Debug, Default)]
pub struct NativeSize {
    pub width: f64,
    pub height: f64,
}

/// A rectangle in Win32 pixels, shaped like `NSRect` for portable callers
/// that only read its size.
#[derive(Clone, Copy, Debug, Default)]
pub struct NativeRect {
    pub x: f64,
    pub y: f64,
    pub size: NativeSize,
}

/// A copy of `registry` whose `panels.<id>` state keys carry the panels
/// docked in this window, matching the macOS host's control-state binding.
fn bind_panel_state(
    registry: &pm_design::ControlStyleRegistry,
    open: &std::collections::BTreeSet<String>,
) -> pm_design::ControlStyleRegistry {
    fn bind(spec: &mut pm_design::UiComponentSpec, open: &std::collections::BTreeSet<String>) {
        if let Some(panel) = spec.state_key.as_deref().and_then(|k| k.strip_prefix("panels.")) {
            spec.value = Some(serde_json::Value::Bool(open.contains(panel)));
        }
        for child in &mut spec.children {
            bind(child, open);
        }
    }
    let mut bound = registry.clone();
    for mount in bound.components.values_mut() {
        bind(&mut mount.component, open);
    }
    bound
}

/// A tool name or canonical id as its index in `host_model::TOOLS`.
pub(super) fn tool_index_from_name(name: &str) -> Option<usize> {
    match name.trim().to_ascii_lowercase().as_str() {
        "select" | "toolselect" => Some(0),
        "anchor" | "toolanchor" => Some(1),
        "shape" | "toolshape" => Some(2),
        "pen" | "toolpen" => Some(3),
        "text" | "tooltext" => Some(4),
        "hand" | "toolhand" => Some(5),
        "zoom" | "toolzoom" => Some(6),
        "rotate" | "toolrotate" => Some(7),
        _ => None,
    }
}

/// Converts a physical `RECT` to the logical (point) frame the session stores,
/// as `Host::frame` reports on macOS (positions are platform-scaled).
pub struct Host {
    hwnd: HWND,
    /// Same role as macOS's `Host.window`: the native handle callers pass to
    /// windows/dialog helpers.
    pub window: NativeWindow,
    /// Logical points per physical pixel (the window's DPI scale).
    scale: f64,
    /// The GPUI window handle (`window.window_handle()`): `parent` for
    /// owned windows the app opens later (the popout viewer).
    pub gpui_window: Cell<Option<gpui::AnyWindowHandle>>,
    sender: async_channel::Sender<Command>,
    pub(crate) window_id: Cell<u64>,
    /// Document title and state line (`set_document_metadata`).
    document: RefCell<(String, String)>,
    /// The cells the strip draws: own pages merged with the tab group's
    /// project cells (the Mac's tab bar + strip merge), and the cell lit.
    pages: RefCell<(Vec<(String, String)>, Option<usize>)>,
    /// This window's own pages as `set_pages` stored them (`strip_pages`'s
    /// `own` list — the merge input, never drawn alone while grouped).
    own_pages: RefCell<(Vec<(String, String)>, Option<usize>)>,
    /// What each merged strip cell does when picked, by index.
    strip_targets: RefCell<Vec<StripTarget>>,
    /// The session id of the window this window's tab strip follows
    /// (`tab_group` in the session file); 0 means a lone window.
    tab_leader_id: Cell<u64>,
    /// Home is showing over the project (`set_home`).
    home: Cell<bool>,
    pub tokens: Tokens,
    /// The theme look these tokens were built from, kept for parity with the
    /// macOS host's restyling path.
    pub look: crate::theme::Look,
    /// The control registry with panel state bound in (`apply_control_styles`).
    pub control_styles: pm_design::ControlStyleRegistry,
    /// The registry before panel state was bound in.
    unbound_controls: pm_design::ControlStyleRegistry,
    /// Panels docked in this window, for `panels.<id>` control state.
    pub open_panels: std::collections::BTreeSet<String>,
    /// Control-plane toolbar mods, merged over extension-contributed mods.
    control_toolbar_mods: Vec<ExtensionToolbarMod>,
    /// The control plane's explicit toolbar order, when one is set.
    pub control_toolbar_order: Option<Vec<String>>,
    /// Control-plane custom toolbar item descriptions (`ToolbarOverride::custom_items`).
    pub control_toolbar_custom: Vec<serde_json::Value>,
    /// Control-plane centered toolbar items (`None`: the declaration/default rule).
    pub control_toolbar_centered: Option<Vec<String>>,
    /// Actual painted toolbar item bounds in window points, rebuilt each frame.
    pub toolbar_bounds: Rc<RefCell<BTreeMap<String, crate::layout::Rect>>>,
    /// Whether extension-contributed toolbar items are suppressed.
    pub hide_extension_items: Cell<bool>,
    /// Whether the toolbar band is visible (`ToolbarOverride::visible`).
    pub toolbar_visible: Cell<bool>,
    /// The re-ink fade applied to the toolbar band on the next frame.
    pub toolbar_ink: Cell<f64>,
    pub viewer_rect: Rc<Cell<Option<crate::layout::Rect>>>,
    /// Studio 3D views: 1, 2 or 4 panes.
    pub viewer_split: Cell<u8>,
    pub viewer_tiles: Rc<RefCell<Vec<crate::layout::Rect>>>,
    /// Whether the viewer slot's bottom corners are its panel's.
    pub viewer_corners: Cell<[bool; 2]>,
    pub splitter_focus: bool,
    pub keyboard_control_focus: Cell<bool>,
    /// Set when the current key-down was taken by the shell resolver rather
    /// than forwarded unchanged. Synthetic input reads it after its
    /// synchronous `SendMessageW` returns.
    key_taken: Cell<bool>,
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
    pub native_style: Option<Rc<dyn Fn(&Tokens, &crate::theme::Look)>>,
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
    pub ext_toolbar_items: RefCell<Vec<crate::host_model::ExtensionToolbarItem>>,
    pub ext_toolbar_mods: RefCell<Vec<crate::host_model::ExtensionToolbarMod>>,
    pub ext_add_items: RefCell<Vec<crate::host_model::ExtensionAddMenuItem>>,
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
    /// The open flowchart card: its open flag and (once made) window slot.
    pub(crate) flowchart_card: RefCell<
        Option<(
            std::rc::Rc<Cell<bool>>,
            std::rc::Rc<RefCell<Option<crate::win::popup::GuestSlot>>>,
        )>,
    >,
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
    /// The Select segment's timeline-tool glyph and tooltip.
    pub timeline_tool: RefCell<(&'static str, String)>,
    /// The toolbar v4 extension's declared item tree (`set_toolbar_declaration`).
    pub toolbar_declaration: RefCell<Option<Vec<serde_json::Value>>>,
    /// The viewer's caption label (`set_viewer_label`).
    pub viewer_label: RefCell<String>,
    /// The live-region text a screen reader announces next paint
    /// (`v4_native::announce`; VoiceOver on macOS, a UIA Status node's
    /// changing name here).
    pub announce: RefCell<String>,
    /// Ordered asynchronous shortcut resolution (the macOS `Host`'s queue).
    resolver: Resolver,
    /// Extension-contributed key bindings merged over the current keymap.
    contributed: Vec<Binding>,
    /// The next intercepted key's resolver token.
    next_token: u64,
    /// Keys held while their command answers.
    keys: HashMap<u64, PendingKey>,
    /// A declined key posted back to the window, waiting to complete.
    in_flight: HashMap<u64, PendingKey>,
    /// Key-down tokens pressed while a text control had the keyboard.
    typed: HashSet<u64>,
}

impl Host {
    /// Applies the resolver's decisions: commands enter the editor's queue,
    /// declined keys return to the window, handled keys are forgotten.
    fn effects(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Dispatch {
                    token,
                    command,
                    args,
                    class,
                } => {
                    crate::telemetry::command(&command, pm_telemetry::Via::Shortcut);
                    let _ = self.sender.try_send(Command {
                        name: command,
                        args,
                        token: Some(token),
                    });
                    if class == Class::NeverDeclines {
                        self.keys.remove(&token);
                        self.typed.remove(&token);
                    }
                }
                Effect::Replay(token) => {
                    if let Some(event) = self.keys.remove(&token) {
                        self.in_flight.insert(token, event);
                        let posted = unsafe {
                            PostMessageW(
                                Some(self.hwnd),
                                WM_SHELL_KEY_REPLAY,
                                WPARAM(token as usize),
                                LPARAM(0),
                            )
                        };
                        if posted.is_err() {
                            // A full or dying queue must not freeze every key
                            // behind this one; the key is lost, its turn ends.
                            self.in_flight.remove(&token);
                            self.typed.remove(&token);
                            let effects = self.resolver.replayed(token);
                            self.effects(effects);
                        }
                    }
                }
                Effect::Consumed(token) => {
                    self.keys.remove(&token);
                    self.in_flight.remove(&token);
                    self.typed.remove(&token);
                }
            }
        }
    }

    /// One window's shell state; `install` registers and hooks it, while
    /// tests can keep the state unregistered.
    fn new(
        hwnd: HWND,
        scale: f64,
        gpui_window: Option<gpui::AnyWindowHandle>,
        t: Tokens,
        sender: async_channel::Sender<Command>,
    ) -> Self {
        Self {
            hwnd,
            window: NativeWindow(hwnd),
            scale,
            gpui_window: Cell::new(gpui_window),
            sender,
            window_id: Cell::new(0),
            document: RefCell::new((String::new(), String::new())),
            pages: RefCell::new((Vec::new(), None)),
            own_pages: RefCell::new((Vec::new(), None)),
            strip_targets: RefCell::new(Vec::new()),
            tab_leader_id: Cell::new(0),
            home: Cell::new(false),
            tokens: t,
            look: Default::default(),
            control_styles: Default::default(),
            unbound_controls: Default::default(),
            open_panels: Default::default(),
            control_toolbar_mods: Vec::new(),
            control_toolbar_order: None,
            control_toolbar_custom: Vec::new(),
            control_toolbar_centered: None,
            toolbar_bounds: Rc::new(RefCell::new(BTreeMap::new())),
            hide_extension_items: Cell::new(false),
            toolbar_visible: Cell::new(true),
            toolbar_ink: Cell::new(1.),
            viewer_rect: Rc::new(Cell::new(None)),
            viewer_split: Cell::new(1),
            viewer_tiles: Rc::new(RefCell::new(Vec::new())),
            viewer_corners: Cell::new([true, true]),
            splitter_focus: false,
            keyboard_control_focus: Cell::new(false),
            key_taken: Cell::new(false),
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
            ext_toolbar_items: RefCell::new(Vec::new()),
            ext_toolbar_mods: RefCell::new(Vec::new()),
            ext_add_items: RefCell::new(Vec::new()),
            task: RefCell::new(None),
            agent_status: RefCell::new(crate::host_model::AgentStatus::default()),
            agent_undo_version: Cell::new(0),
            recording: Cell::new(false),
            agent_button_context: Cell::new((false, false)),
            popup_requests: RefCell::new(Vec::new()),
            flowchart_card: RefCell::new(None),
            palette_recents: RefCell::new(Vec::new()),
            menu_state: RefCell::new(None),
            menubar_open: Cell::new(false),
            model_picker_profile: RefCell::new(None),
            overlay: Rc::new(RefCell::new(super::overlay::Overlay::default())),
            vector_points: Cell::new(false),
            shape_variant: RefCell::new("rect".into()),
            timeline_tool: RefCell::new((TOOLS[0].1, TOOLS[0].2.to_owned())),
            toolbar_declaration: RefCell::new(None),
            viewer_label: RefCell::new(String::new()),
            announce: RefCell::new(String::new()),
            receiving_drops: 1,
            menubar_anchors: RefCell::new(vec![]),
            sheet: RefCell::new(None),
            resolver: Resolver::with(crate::keymap::current()),
            contributed: Vec::new(),
            next_token: 0,
            keys: HashMap::new(),
            in_flight: HashMap::new(),
            typed: HashSet::new(),
        }
    }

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
        let host = Rc::new(RefCell::new(Self::new(
            hwnd,
            scale,
            Some(w.window_handle()),
            t,
            sender,
        )));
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
        install_key_hook(hwnd);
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

    /// What a synthetic key needs: this window. The resolver is inside the
    /// subclassed window procedure, so unlike AppKit there is no monitor
    /// object to take out of the host.
    pub fn synthetic_key_target(
        &self,
    ) -> (NativeWindow, Option<crate::synthetic_key::Monitor>) {
        (self.window, None)
    }

    pub fn focus(&self) {
        focus_editor_window(self.hwnd);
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

    /// Pushes a command on this window's channel with no translation —
    /// foreign window commands route through this so a target's own strip
    /// map can't rewrite them.
    fn forward(&self, name: &str, args: Vec<serde_json::Value>) {
        let _ = self.sender.try_send(Command {
            name: name.into(),
            args,
            token: None,
        });
    }

    /// Queues a command for this window's editor, as a menu item would.
    /// Strip cells pass through `strip_command` first: their indexes are
    /// merged positions, not page indexes.
    pub fn send_command(&self, name: &str, args: Vec<serde_json::Value>) {
        // The Quit item's "command" goes to the app's quit hook (`pmQuit:` on
        // the Mac), which hands the quit to its coordinator.
        if name == crate::menu::QUIT_COMMAND {
            crate::win::run_quit_hook();
            return;
        }
        for verb in ["showPage", "closePage"] {
            if let Some(rest) = name.strip_prefix(&format!("{verb}:"))
                && let Ok(index) = rest.parse::<usize>()
                && self.strip_command(verb, index)
            {
                return;
            }
        }
        self.forward(name, args);
    }

    pub fn update_tokens(&mut self, t: Tokens) {
        self.tokens = t;
        if let Some(update) = &self.native_style {
            update(&self.tokens, &self.look);
        }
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
        self.own_pages
            .borrow()
            .0
            .iter()
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// This window's place in its tab group (0 when alone).
    pub fn tab_index(&self) -> usize {
        self.group_members()
            .iter()
            .position(|h| h.borrow().window_id.get() == self.window_id.get())
            .unwrap_or(0)
    }

    /// Session id of the window this window's tab group follows, if this
    /// window is a non-leading member.
    pub fn tab_leader(&self) -> Option<u64> {
        (self.tab_leader_id.get() != 0).then(|| self.tab_leader_id.get())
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

    /// Whether the toolbar took the keyboard. The toolbar is GPUI on
    /// Windows — inside the window's own focus chain — so there is no
    /// separate native control to move to; the chain keeps cycling.
    pub fn focus_toolbar(&self, _reverse: bool) -> bool {
        false
    }

    /// The sidebar column's width in the host chrome (GPUI draws it on
    /// Windows, so the host reserves nothing).
    pub fn sidebar_width(&self) -> f32 {
        0.
    }

    /// The space the GPUI toolbar takes at the top of the content: the
    /// bar's height windowed (it keeps its room fullscreen, as the Mac bar
    /// floats there too).
    pub fn toolbar_inset(&self) -> f32 {
        if self.toolbar_visible.get() {
            self.tokens.metrics.toolbar
        } else {
            self.tokens.metrics.titlebar
        }
    }

    /// Handles a system command name (quit, closeWindow, tabs). Edit-field
    /// commands (`blurField`, `context*`) stay false: Windows fields are
    /// GPUI and hear them in the view.
    pub fn system(&self, name: &str) -> bool {
        match name {
            "quit" => crate::win::run_quit_hook(),
            "closeWindow" | "closeTab" => super::request_close(&self.window),
            "syncTabs" => self.sync_tabs(),
            "nextTab" => self.step_tab(1),
            "previousTab" => self.step_tab(-1),
            "moveTabToNewWindow" => self.detach_tab(),
            "mergeAllWindows" => self.merge_all_windows(),
            _ => return false,
        }
        true
    }

    /// Whether the shell owns local history (the workspace's undo stack) —
    /// false while menu-driven history is unbuilt.
    pub(crate) fn shell_owns_history(&self) -> bool {
        false
    }

    /// The extension bodies GPUI placed this frame. Hosted pages follow them
    /// at once (`native_present`, with the client size in points), as the
    /// Mac's compositor presents them with the frame: their renderers are
    /// child windows under GPUI's composition, so they move with this paint.
    pub(crate) fn stage_native_panels(&self, geometry: &NativePanelGeometry) {
        if geometry.bodies != *self.native_panels.borrow()
            || geometry.clips != *self.native_panel_clips.borrow()
            || geometry.fades != *self.native_panel_fades.borrow()
        {
            self.native_panels.replace(geometry.bodies.clone());
            self.native_panel_clips.replace(geometry.clips.clone());
            self.native_panel_fades.replace(geometry.fades.clone());
        }
        let Some(present) = self.native_present.clone() else {
            return;
        };
        let mut client = RECT::default();
        // SAFETY: `client` is writable; `hwnd` is this window's handle.
        if unsafe { GetClientRect(self.hwnd, &mut client) }.is_err() {
            return;
        }
        let scale = match unsafe { GetDpiForWindow(self.hwnd) } {
            0 => self.scale,
            dpi => f64::from(dpi) / 96.,
        };
        present(
            f64::from(client.right - client.left) / scale,
            f64::from(client.bottom - client.top) / scale,
        );
    }

    /// Runs the hosted-page presenter against the geometry already committed
    /// by `stage_native_panels`. Windows has no compositor transaction to
    /// flush, but agent capture/settle paths use the macOS host's method to
    /// force an occluded page to size and paint now.
    pub fn sync_native_panels(&mut self) -> bool {
        let Some(present) = self.native_present.clone() else {
            return false;
        };
        let mut client = RECT::default();
        // SAFETY: `client` is writable; `hwnd` is this window's handle.
        if unsafe { GetClientRect(self.hwnd, &mut client) }.is_err() {
            return false;
        }
        let scale = match unsafe { GetDpiForWindow(self.hwnd) } {
            0 => self.scale,
            dpi => f64::from(dpi) / 96.,
        };
        present(
            f64::from(client.right - client.left) / scale,
            f64::from(client.bottom - client.top) / scale,
        )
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
    pub fn replayed(&mut self, token: u64) {
        let effects = self.resolver.replayed(token);
        self.effects(effects);
    }

    pub fn resolve(&mut self, token: u64, handled: bool) {
        let effects = self.resolver.resolve(token, handled);
        self.effects(effects);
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

    /// Checks the timeline edit tool in the Select segment and carries its
    /// glyph/title into the GPUI toolbar, as the AppKit host does.
    pub fn select_timeline_tool(&self, tool: &str) {
        let command = format!("timeline.tool:{tool}");
        let (label, glyph) = crate::menu::TIMELINE_TOOLS
            .iter()
            .find(|(c, ..)| *c == command)
            .map_or(("", "timeline.trim"), |(_, label, _, glyph, _)| {
                (*label, *glyph)
            });
        let title = match tool {
            "selection" => TOOLS[0].2.to_owned(),
            "split" => "Select: Blade (C)".to_owned(),
            _ if label.is_empty() && !tool.is_empty() => {
                format!("Select: {}{}", tool[..1].to_uppercase(), &tool[1..])
            }
            _ if !label.is_empty() => format!("Select: {label}"),
            _ => TOOLS[0].2.to_owned(),
        };
        *self.timeline_tool.borrow_mut() = (glyph, title);
    }

    /// Development reviews (`review/toolmenu/<segment>`): opens the Select
    /// or Shape variants menu near its toolbar segment. The exact segment
    /// position is approximate because the GPUI band owns layout on Windows.
    #[cfg(debug_assertions)]
    pub fn review_tool_menu(&self, segment: isize) {
        let entries: Vec<MenuEntry> = match segment {
            0 => crate::menu::TIMELINE_TOOLS
                .iter()
                .map(|(command, label, ..)| MenuEntry::item(*label, *command))
                .collect(),
            2 => crate::host_model::SHAPES
                .iter()
                .map(|(variant, label, _)| MenuEntry::item(*label, format!("shape:{variant}")))
                .collect(),
            _ => return,
        };
        let mut client = RECT::default();
        if unsafe { GetClientRect(self.hwnd, &mut client) }.is_err() {
            return;
        }
        let scale = match unsafe { GetDpiForWindow(self.hwnd) } {
            0 => self.scale,
            dpi => f64::from(dpi) / 96.,
        };
        let width = f64::from(client.right - client.left) / scale;
        let tools_width = f64::from(crate::host_model::TOOL_SEGMENT) * 5.
            + f64::from(crate::host_model::SEGMENT_MENU_INDICATOR);
        let x = width / 2. - tools_width / 2.
            + f64::from(crate::host_model::TOOL_SEGMENT) * (segment as f64 + 0.5);
        self.context_menu(&entries, x as f32, (self.tokens.metrics.toolbar - 4.) as f32);
    }

    /// The toolbar v4 extension's declaration. Windows stores it as the
    /// chrome's ordering, visibility and custom-control source.
    pub fn set_toolbar_declaration(&mut self, declaration: Option<Vec<serde_json::Value>>) {
        *self.toolbar_declaration.borrow_mut() = declaration;
        self.toolbar_bounds.borrow_mut().clear();
    }

    /// The toolbar visibility facts the interface tree reports. These are
    /// resolved from the same state the GPUI chrome draws, rather than from
    /// native toolbar items as on macOS.
    pub fn interface_toolbar_visibility(&self) -> std::collections::BTreeMap<String, bool> {
        let bar = self.toolbar_visible.get();
        let painted = self.toolbar_bounds.borrow();
        if !painted.is_empty() {
            return painted
                .keys()
                .map(|id| (id.clone(), bar))
                .collect();
        }
        drop(painted);
        let mut out = std::collections::BTreeMap::new();
        let declaration = self.toolbar_declaration.borrow();
        let declared = |id: &str| {
            declaration.as_ref().is_none_or(|items| {
                items.iter().any(|item| {
                    let item_id = item["id"].as_str().unwrap_or_default();
                    item_id == id && item["visible"] != false
                }) || id == "settings"
            })
        };
        let mod_hidden = |id: &str| {
            id != "settings"
                && self
                    .toolbar_mods()
                    .iter()
                    .any(|patch| patch.target == id && patch.hidden == Some(true))
        };
        let style_hidden = |id: &str| {
            if id == "settings" {
                return false;
            }
            let class = match id {
                "tools" => "segmented",
                "add" => "menuButton",
                "title" => "label",
                _ => "button",
            };
            self.control_styles
                .resolve(&self.tokens, class, "toolbar", &format!("toolbar.{id}"))
                .hidden
        };
        for id in ["title", "tools", "add", "tasks", "agent", "export", "panelLibrary", "settings"] {
            let conditional = match id {
                "tasks" => self.task.borrow().as_ref().is_some_and(|task| !task.title.is_empty()),
                "agent" => {
                    let (has_project, panel_visible) = self.agent_button_context.get();
                    crate::agent_launcher::show_agent_button(has_project, panel_visible)
                }
                _ => true,
            };
            out.insert(
                id.to_owned(),
                bar && conditional && declared(id) && !mod_hidden(id) && !style_hidden(id),
            );
        }
        for item in self.ext_toolbar_items.borrow().iter() {
            let zone = match item.zone.as_str() {
                "leading" | "extToolbarLeading" => "extToolbarLeading",
                "center" | "extToolbarCenter" => "extToolbarCenter",
                "after-add" | "extToolbar" => "extToolbar",
                _ => "extToolbarTrailing",
            };
            out.insert(
                item.id.clone(),
                bar && !self.hide_extension_items.get()
                    && !mod_hidden(&item.id)
                    && !mod_hidden(zone)
                    && !mod_hidden(&item.zone),
            );
        }
        if let Some(items) = declaration.as_ref() {
            for item in items {
                if let Some(id) = item["id"].as_str()
                    && !out.contains_key(id)
                {
                    out.insert(id.to_owned(), bar && item["visible"] != false);
                }
            }
        }
        for item in &self.control_toolbar_custom {
            if let Some(id) = item.get("id").and_then(serde_json::Value::as_str)
                && !out.contains_key(id)
            {
                out.insert(
                    id.to_owned(),
                    bar && item["visible"] != false && !mod_hidden(id),
                );
            }
        }
        out
    }

    /// Toolbar item bounds in window points, measured by the GPUI band during
    /// prepaint. Hidden or clipped items simply have no rectangle.
    pub fn interface_toolbar_bounds(&self) -> std::collections::BTreeMap<String, serde_json::Value> {
        if !self.toolbar_visible.get() {
            return std::collections::BTreeMap::new();
        }
        self.toolbar_bounds
            .borrow()
            .iter()
            .map(|(id, r)| {
                (
                    id.clone(),
                    serde_json::json!({"x": r.x, "y": r.y, "w": r.w, "h": r.h}),
                )
            })
            .collect()
    }

    /// A sheet asking for a workspace's name (the Mac's `workspace_sheet`):
    /// "Save Workspace" title, one sentence, a labelled field with the
    /// `"{workspace} Copy"` placeholder, then Cancel and Save. Empty answers
    /// take the placeholder, as on the Mac.
    pub fn prompt_workspace_name(&self, workspace: &str) {
        if self.sheet_attached() {
            return;
        }
        use crate::win::sheet;
        let placeholder: &'static str =
            Box::leak(format!("{workspace} Copy").into_boxed_str());
        let name = sheet::TextCell::default();
        let cell = name.clone();
        let sender = self.sender.clone();
        let mut spec = sheet::Spec {
            title: "Save Workspace".into(),
            items: vec![
                sheet::Item::Line {
                    note: sheet::Note::new(
                        "Saved workspaces are available in every project from Window ▸ Workspace.",
                        0,
                    ),
                    size: self.tokens.typography.reading,
                    semibold: false,
                },
                sheet::Item::Row {
                    label: "Name".into(),
                    notes: vec![],
                    controls: vec![sheet::Control::Text {
                        id: "name".into(),
                        value: name,
                        secure: false,
                        enabled: true,
                        placeholder: Some(placeholder),
                    }],
                    numeric: false,
                    lead: None,
                },
            ],
            buttons: vec![
                sheet::SheetButton {
                    id: "cancel".into(),
                    label: "Cancel".into(),
                    enabled: std::rc::Rc::new(std::cell::Cell::new(true)),
                    default: false,
                    cancel: true,
                    destructive: false,
                    key: None,
                },
                sheet::SheetButton {
                    id: "save".into(),
                    label: "Save".into(),
                    enabled: std::rc::Rc::new(std::cell::Cell::new(true)),
                    default: true,
                    cancel: false,
                    destructive: false,
                    key: None,
                },
            ],
            first: Some("name".into()),
            ..Default::default()
        };
        spec.dims.width = self.tokens.metrics.sheet_width;
        let (tx, _rx) = async_channel::unbounded();
        self.sheet_open(spec, tx);
        if let Some(open) = &mut *self.sheet.borrow_mut() {
            // Any answer ends the sheet at the next draw; `send` runs under
            // the overlay's own borrow, so a close here would re-take it.
            open.end_on_action.set(true);
            open.on_action = Some(Box::new(move |id| {
                if id == "save" {
                    let mut name = cell.borrow().trim().to_owned();
                    if name.is_empty() {
                        name = placeholder.to_owned();
                    }
                    let _ = sender.try_send(Command {
                        name: format!("layout:save:{name}"),
                        args: vec![],
                        token: None,
                    });
                }
            }));
        }
    }

    /// The Workspace Definition sheet (the Mac's `definition_sheet`): the
    /// JSON in a multi-line editor, Cancel and Apply; Apply sends
    /// `layout:define` with the edited text and the original.
    pub fn edit_workspace_definition(&self, json: &str) {
        if self.sheet_attached() {
            return;
        }
        use crate::win::sheet;
        let text = Rc::new(RefCell::new(json.to_owned()));
        let (cell, original, sender) =
            (text.clone(), json.to_owned(), self.sender.clone());
        let mut spec = sheet::Spec {
            title: "Workspace Definition".into(),
            items: vec![
                sheet::Item::Line {
                    note: sheet::Note::new("Workspace Definition", 0),
                    size: self.tokens.typography.heading,
                    semibold: true,
                },
                sheet::Item::Editor {
                    id: "json".into(),
                    value: text,
                    lines: 14,
                },
            ],
            buttons: vec![
                sheet::SheetButton {
                    id: "cancel".into(),
                    label: "Cancel".into(),
                    enabled: std::rc::Rc::new(std::cell::Cell::new(true)),
                    default: false,
                    cancel: true,
                    destructive: false,
                    key: None,
                },
                sheet::SheetButton {
                    id: "apply".into(),
                    label: "Apply".into(),
                    enabled: std::rc::Rc::new(std::cell::Cell::new(true)),
                    default: true,
                    cancel: false,
                    destructive: false,
                    key: None,
                },
            ],
            first: Some("json".into()),
            ..Default::default()
        };
        spec.dims.width = self.tokens.metrics.sheet_width_wide;
        let (tx, _rx) = async_channel::unbounded();
        self.sheet_open(spec, tx);
        if let Some(open) = &mut *self.sheet.borrow_mut() {
            open.end_on_action.set(true);
            open.on_action = Some(Box::new(move |id| {
                if id == "apply" {
                    let _ = sender.try_send(Command {
                        name: "layout:define".into(),
                        args: vec![
                            cell.borrow().clone().into(),
                            original.clone().into(),
                        ],
                        token: None,
                    });
                }
            }));
        }
    }

    /// Closes an open context menu and any attached sheet.
    pub fn dismiss_transients(&self) {
        self.popup_requests
            .borrow_mut()
            .push(crate::win::popup::Request::Dismiss);
    }

    /// The other tabs of this window's group record their state again (the
    /// group moved or changed size: they share its frame).
    pub fn persist_other_tabs(&self) {
        for member in self.group_members() {
            if member.borrow().window_id.get() != self.window_id.get() {
                member.borrow().send_command("persistSession", vec![]);
            }
        }
    }

    /// Joins the tab group of the window with session id `leader`: this
    /// window keeps its own frame (Windows has no tab-bar windows) and every
    /// member's strip redraws to show the group.
    pub fn join_tabs(&self, leader: u64) {
        let own = self.window_id.get();
        if leader == 0 || leader == own {
            return;
        }
        TAB_GROUPS.with(|g| {
            let mut groups = g.borrow_mut();
            let members = groups.entry(leader).or_default();
            if !members.contains(&own) {
                members.push(own);
            }
        });
        self.tab_leader_id.set(leader);
        for member in self.group_members() {
            member.borrow().sync_tabs();
        }
        // A new tab takes the group's spot: the other members hide (the
        // Mac's tab shows in the shared window).
        for member in self.group_members() {
            let hwnd = member.borrow().hwnd;
            if hwnd != self.hwnd {
                show_editor_window(
                    hwnd,
                    windows::Win32::UI::WindowsAndMessaging::SW_HIDE,
                    false,
                );
            }
        }
    }

    /// Leaves its tab group, a window of its own again (Window ▸ Move Tab
    /// to New Window).
    pub(crate) fn detach_tab(&self) {
        let leader = self.tab_leader_id.replace(0);
        if leader == 0 {
            return;
        }
        let own = self.window_id.get();
        TAB_GROUPS.with(|g| {
            if let Some(members) = g.borrow_mut().get_mut(&leader) {
                members.retain(|id| *id != own);
            }
        });
        self.sync_tabs();
        for member in self.group_members_of(leader) {
            member.borrow().sync_tabs();
        }
        // Back to a window of its own: it was hidden while a member.
        show_editor_window(
            self.hwnd,
            windows::Win32::UI::WindowsAndMessaging::SW_RESTORE,
            true,
        );
    }

    /// Window ▸ Merge All Windows: every editor window joins this window's
    /// group (the Mac's `mergeAllWindows`, front window as leader).
    fn merge_all_windows(&self) {
        let leader = self.window_id.get();
        for host in all() {
            let id = host.borrow().window_id.get();
            if id != 0 && id != leader {
                host.borrow().detach_tab();
                host.borrow().join_tabs(leader);
            }
        }
        self.sync_tabs();
        // The joins hid every member including this one: the leader is
        // the window the group shows.
        activate_window_id(leader);
    }

    /// The next/previous group member comes forward (Show Next/Previous
    /// Tab); a lone window has nothing to step to.
    fn step_tab(&self, direction: isize) {
        let members = self.group_members();
        if members.len() < 2 {
            return;
        }
        let own = members
            .iter()
            .position(|h| h.borrow().window_id.get() == self.window_id.get())
            .unwrap_or(0) as isize;
        let n = members.len() as isize;
        let next = ((own + direction + n) % n) as usize;
        activate_host(&members[next]);
    }

    /// The windows of this window's tab group, leader first, join order
    /// after — like `tab_windows` on the Mac. An empty list means the
    /// window stands alone (its leader gone counts as no group).
    pub(crate) fn group_members(&self) -> Vec<Rc<RefCell<Host>>> {
        let leader = if self.tab_leader_id.get() != 0 {
            self.tab_leader_id.get()
        } else {
            self.window_id.get()
        };
        self.group_members_of(leader)
    }
    /// `group_members` for an explicit leader id.
    fn group_members_of(&self, leader: u64) -> Vec<Rc<RefCell<Host>>> {
        let mut ids = vec![leader];
        ids.extend(
            TAB_GROUPS.with(|g| g.borrow().get(&leader).cloned().unwrap_or_default()),
        );
        let hosts: Vec<_> = ids
            .iter()
            .filter_map(|id| host_for_window_id(*id))
            .collect();
        // A dead leader or a lone entry is no group at all.
        if hosts.len() < 2 || hosts[0].borrow().window_id.get() != leader {
            Vec::new()
        } else {
            hosts
        }
    }

    /// Raises the window of this cell's `showPage`/`closePage` (a foreign
    /// tab or page comes forward first, as `select_page` does on the Mac),
    /// then routes the command to the right window's editor.
    fn strip_command(&self, verb: &str, index: usize) -> bool {
        let Some(target) = self.strip_targets.borrow().get(index).cloned() else {
            return false;
        };
        match target {
            StripTarget::Page(own) => {
                self.forward(&format!("{verb}:{own}"), vec![]);
            }
            StripTarget::Window(w) => {
                if verb == "closePage" {
                    // Closing a project tab closes that window (closeTab,
                    // as the tab bar's own button).
                    route_command(w, "closeTab");
                } else {
                    // A project tab shows its project: its Home or page
                    // steps aside there.
                    activate_window_id(w);
                    route_command(w, "leaveHome");
                }
            }
            StripTarget::WindowPage(w, i) => {
                activate_window_id(w);
                route_command(w, &format!("{verb}:{i}"));
            }
        }
        true
    }

    /// Hidden-window sanity check (`smoke`).
    pub fn smoke_validate(&self) {
        pending("smoke_validate");
    }

    /// Extension-contributed key bindings under `owner`.
    pub fn set_contributed_bindings(
        &mut self,
        owner: &str,
        bindings: impl IntoIterator<Item = crate::keyboard::Binding>,
    ) {
        self.contributed.retain(|b| !b.id.starts_with(owner));
        self.add_bindings(
            bindings
                .into_iter()
                .filter(|binding| !settings_accelerator(&crate::menu::accelerator(&binding.chord))),
        );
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
        focus_editor_window(self.0);
    }
    /// Show the window and make it key.
    pub fn makeKeyAndOrderFront(&self, _sender: Option<()>) {
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;
        show_editor_window(self.0, SW_SHOW, true);
        focus_editor_window(self.0);
    }
    /// Restore the window if minimized.
    pub fn deminiaturize(&self, _sender: Option<()>) {
        use windows::Win32::UI::WindowsAndMessaging::SW_RESTORE;
        show_editor_window(self.0, SW_RESTORE, true);
    }
    /// Hide the window.
    pub fn orderOut(&self, _sender: Option<()>) {
        use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
        show_editor_window(self.0, SW_HIDE, false);
    }
    /// Detach a child window; owned windows are implicit on Windows — an
    /// owned window dies with its owner, so there is nothing to detach.
    pub fn removeChildWindow(&self, _child: &NativeWindow) {}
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
    /// Whether this is the app's main window. Win32 has no separate main/key
    /// distinction for Powermove's one window roles, so foreground is main.
    pub fn isMainWindow(&self) -> bool {
        self.isKeyWindow()
    }
    /// The outer window rectangle. Portable callers use its size to compare
    /// chrome and client heights; unlike macOS's flipped `NSRect`, Win32's y
    /// grows down.
    pub fn frame(&self) -> NativeRect {
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(self.0, &mut rect) }.is_err() {
            return NativeRect::default();
        }
        NativeRect {
            x: rect.left as f64,
            y: rect.top as f64,
            size: NativeSize {
                width: (rect.right - rect.left) as f64,
                height: (rect.bottom - rect.top) as f64,
            },
        }
    }
    /// The client rectangle. The name mirrors AppKit's `contentLayoutRect`;
    /// portable capture code compares it with [`frame`](Self::frame).
    pub fn contentLayoutRect(&self) -> NativeRect {
        let mut rect = RECT::default();
        if unsafe { GetClientRect(self.0, &mut rect) }.is_err() {
            return NativeRect::default();
        }
        NativeRect {
            x: rect.left as f64,
            y: rect.top as f64,
            size: NativeSize {
                width: (rect.right - rect.left) as f64,
                height: (rect.bottom - rect.top) as f64,
            },
        }
    }
    /// Whether this is a sheet; none exist yet.
    pub fn isSheet(&self) -> bool {
        false
    }
}

impl Host {
    /// Whether either viewer presentation path has a frame the capture can show.
    pub(crate) fn has_presented_frame(&self) -> bool {
        self.presented_gpu.borrow().is_some() || self.presented_frame.borrow().is_some()
    }

    /// Whether the composition's canvas has focus; pending.
    pub fn composition_canvas_focused(&self) -> bool {
        false
    }
    /// Close the flowchart card if open.
    pub fn close_flowchart(&mut self) {
        let Some((open, slot)) = self.flowchart_card.borrow_mut().take() else {
            return;
        };
        open.set(false);
        let Some(slot) = slot.borrow_mut().take() else {
            return;
        };
        self.popup_requests
            .borrow_mut()
            .push(crate::win::popup::Request::ViewApply(std::rc::Rc::new(
                move |cx| {
                    if let Some(handle) = *slot.borrow() {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    }
                },
            )));
    }
    /// Whether the flowchart card is showing.
    pub fn flowchart_open(&self) -> bool {
        self.flowchart_card
            .borrow()
            .as_ref()
            .is_some_and(|(open, _)| open.get())
    }
    /// Toggle the flowchart with `rows`; whether it ended open. The card
    /// sits under the viewer rect, as the Mac's popover over the canvas.
    pub fn toggle_flowchart(
        &mut self,
        rows: Vec<crate::host_model::FlowchartRow>,
        document: u64,
    ) -> bool {
        if self.flowchart_open() {
            self.close_flowchart();
            return true;
        }
        let Some(rect) = self.viewer_rect.get() else {
            return false;
        };
        let width = self.tokens.metrics.popover_width;
        let height = self.tokens.metrics.row * rows.len().max(1) as f32;
        let sender = self.sender.clone();
        let tokens = self.tokens.clone();
        // `open` is the open flag; `slot` the card's window once made.
        let open = std::rc::Rc::new(std::cell::Cell::new(false));
        let slot: std::rc::Rc<
            std::cell::RefCell<Option<crate::win::popup::GuestSlot>>,
        > = std::rc::Rc::new(std::cell::RefCell::new(None));
        self.flowchart_card
            .borrow_mut()
            .replace((open.clone(), slot.clone()));
        let open_in_card = open.clone();
        let open_in_close = open.clone();
        self.popup_requests
            .borrow_mut()
            .push(crate::win::popup::Request::View {
                anchor: Some([rect.x, rect.y, 1., 1.]),
                size: (width, height),
                fullscreen: false,
                close_on_deactivate: true,
                make: std::rc::Rc::new(move |_, cx, guest_slot| {
                    open.set(true);
                    *slot.borrow_mut() = Some(guest_slot.clone());
                    cx.new(|_| {
                        super::flowchart::Flowchart::new(
                            rows.clone(),
                            document,
                            sender.clone(),
                            tokens.clone(),
                            guest_slot,
                            open_in_card.clone(),
                        )
                    })
                    .into()
                }),
                on_close: Some(std::rc::Rc::new(move |cx| {
                    let _ = cx;
                    open_in_close.set(false);
                })),
            });
        true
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
    /// Rebuilds the strip's merged cells: group members' project cells
    /// first (leader's tab order), then this window's pages and the other
    /// members' pages the strip doesn't already show (`strip_pages`).
    /// A lone window's strip is just its pages, as before.
    pub fn sync_tabs(&self) {
        let (own_pages, own_shown) = self.own_pages.borrow().clone();
        let members = self.group_members();
        let mut cells: Vec<(String, String)> = vec![];
        let mut targets: Vec<StripTarget> = vec![];
        let mut shown = None;
        if members.len() > 1 {
            for member in &members {
                let (id, title) = {
                    let m = member.borrow();
                    (
                        m.window_id.get(),
                        // A tab needs a label even when its window names no
                        // project: the Mac's tab bar shows "Untitled" there.
                        m.shown_project_name()
                            .or_else(|| m.restored_name.clone())
                            .unwrap_or_else(|| m.document.borrow().0.clone()),
                    )
                };
                cells.push((format!("w{id}"), title));
                if id == self.window_id.get() && own_shown.is_none() {
                    shown = Some(cells.len() - 1);
                }
                targets.push(StripTarget::Window(id));
            }
        }
        let mut seen: Vec<String> = vec![];
        for (i, (id, title)) in own_pages.iter().enumerate() {
            seen.push(id.clone());
            cells.push((id.clone(), title.clone()));
            if own_shown == Some(i) {
                shown = Some(cells.len() - 1);
            }
            targets.push(StripTarget::Page(i));
        }
        for member in &members {
            if member.borrow().window_id.get() == self.window_id.get() {
                continue;
            }
            let (wid, pages) = {
                let m = member.borrow();
                (m.window_id.get(), m.own_pages.borrow().0.clone())
            };
            for (i, (id, title)) in pages.iter().enumerate() {
                if seen.contains(id) {
                    continue;
                }
                seen.push(id.clone());
                cells.push((id.clone(), title.clone()));
                targets.push(StripTarget::WindowPage(wid, i));
            }
        }
        *self.pages.borrow_mut() = (cells, shown);
        *self.strip_targets.borrow_mut() = targets;
        // Its leader gone, a hidden member is a lone window again.
        if members.len() <= 1 && !self.window.isVisible() {
            show_editor_window(
                self.hwnd,
                windows::Win32::UI::WindowsAndMessaging::SW_RESTORE,
                true,
            );
        }
        self.repaint();
    }
    /// The pages open in this window's strip (`set_pages`), and the one
    /// showing — also the merge input `sync_tabs` recombines.
    pub fn set_pages(&self, pages: Vec<(String, String)>, shown: Option<usize>) {
        *self.own_pages.borrow_mut() = (pages, shown);
        self.sync_tabs();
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
    /// Merges extension rows into the resolver's keymap, highest priority first.
    pub fn add_bindings(&mut self, bindings: impl IntoIterator<Item = Binding>) {
        self.contributed.extend(bindings);
        self.rebuild_bindings(crate::keymap::current());
    }

    /// Rebuilds the resolver table from the app keymap plus contributed rows.
    fn rebuild_bindings(&mut self, base: Vec<Binding>) {
        self.resolver.bindings = base;
        self.resolver
            .bindings
            .extend(self.contributed.iter().cloned());
        self.resolver
            .bindings
            .sort_by_key(|b| std::cmp::Reverse(b.priority));
    }

    /// A new keymap: keys resolve against `table`, and the menubar's rows
    /// show its chords (menus rebuild from `keymap::current()` on open).
    pub fn set_keymap(&mut self, table: Vec<Binding>) {
        crate::keymap::set_current(table.clone());
        self.rebuild_bindings(table);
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
    /// Applies the live control-style registry. Windows panels and chrome
    /// draw through `Kit`, so the host keeps the panel-bound registry for
    /// chrome hit/state decisions rather than restyling AppKit controls.
    pub fn apply_control_styles(&mut self, registry: &pm_design::ControlStyleRegistry) {
        self.unbound_controls = registry.clone();
        self.control_styles = bind_panel_state(registry, &self.open_panels);
    }

    /// Records the panels docked now and rebinds panel-backed control state.
    pub fn set_open_panels(&mut self, open: std::collections::BTreeSet<String>) {
        if self.open_panels == open {
            return;
        }
        self.open_panels = open;
        self.control_styles = bind_panel_state(&self.unbound_controls, &self.open_panels);
    }

    /// Applies the control plane's toolbar override to the pieces the GPUI
    /// toolbar owns: visibility, hidden labels/icons/tooltips/order, custom
    /// items/centering, tool segments and suppression of extension items.
    /// Settings is protected, as on macOS.
    pub fn apply_toolbar_override(&mut self, override_: &crate::control_plane::ToolbarOverride) {
        self.hide_extension_items
            .set(override_.hide_extension_items.unwrap_or(false));
        self.control_toolbar_order = override_.order.clone();
        self.toolbar_visible.set(override_.visible.unwrap_or(true));

        let mut mods: Vec<ExtensionToolbarMod> = override_
            .hidden
            .iter()
            .filter(|id| !id.eq_ignore_ascii_case("settings"))
            .map(|id| ExtensionToolbarMod {
                target: id.clone(),
                hidden: Some(true),
                ..Default::default()
            })
            .collect();
        for (target, patch) in &override_.item_overrides {
            if target.eq_ignore_ascii_case("settings") {
                continue;
            }
            if let Some(existing) = mods.iter_mut().find(|m| m.target == *target) {
                if patch.label.is_some() {
                    existing.label = patch.label.clone();
                }
                if patch.icon.is_some() {
                    existing.icon = patch.icon.clone();
                }
                if patch.tooltip.is_some() {
                    existing.tooltip = patch.tooltip.clone();
                }
                if patch.badge.is_some() {
                    existing.badge = patch.badge.clone();
                }
                if patch.hidden.is_some() {
                    existing.hidden = patch.hidden;
                }
            } else {
                mods.push(ExtensionToolbarMod {
                    target: target.clone(),
                    label: patch.label.clone(),
                    icon: patch.icon.clone(),
                    tooltip: patch.tooltip.clone(),
                    badge: patch.badge.clone(),
                    hidden: patch.hidden,
                    ..Default::default()
                });
            }
        }
        if let Some(wanted) = override_.effective_tool_segments() {
            let segments = wanted
                .iter()
                .filter_map(|name| tool_index_from_name(name))
                .map(|i| TOOLS[i].0.to_owned())
                .collect::<Vec<_>>();
            if let Some(entry) = mods.iter_mut().find(|m| m.target == "tools") {
                entry.segments = Some(segments);
            } else {
                mods.push(ExtensionToolbarMod {
                    target: "tools".into(),
                    segments: Some(segments),
                    ..Default::default()
                });
            }
        }
        self.control_toolbar_mods = mods;
        self.control_toolbar_custom = override_.custom_items.clone();
        self.control_toolbar_centered = override_.centered.clone();
        self.toolbar_bounds.borrow_mut().clear();
    }

    /// Extension toolbar mods merged under control-plane mods, exactly the
    /// precedence the macOS host uses. Hidden extension items also hide
    /// their mods, while explicit control-plane mods still apply.
    pub fn toolbar_mods(&self) -> Vec<ExtensionToolbarMod> {
        let mut combined: Vec<ExtensionToolbarMod> = Vec::new();
        let mut merge = |patch: &ExtensionToolbarMod| {
            if let Some(old) = combined.iter_mut().find(|item| item.target == patch.target) {
                if patch.hidden.is_some() { old.hidden = patch.hidden; }
                if patch.label.is_some() { old.label = patch.label.clone(); }
                if patch.icon.is_some() { old.icon = patch.icon.clone(); }
                if patch.tooltip.is_some() { old.tooltip = patch.tooltip.clone(); }
                if patch.badge.is_some() { old.badge = patch.badge.clone(); }
                if patch.order.is_some() { old.order = patch.order; }
                if patch.segments.is_some() { old.segments = patch.segments.clone(); }
            } else {
                combined.push(patch.clone());
            }
        };
        if !self.hide_extension_items.get() {
            for patch in self.ext_toolbar_mods.borrow().iter() {
                merge(patch);
            }
        }
        for patch in &self.control_toolbar_mods {
            merge(patch);
        }
        combined
    }

    /// Stores the re-ink fade read by the next GPUI toolbar frame.
    pub fn set_toolbar_ink(&self, alpha: f64) {
        self.toolbar_ink.set(alpha);
    }

    /// Selects the shape variant the toolbar's shape segment shows.
    pub fn set_shape_variant(&self, variant: &str) {
        *self.shape_variant.borrow_mut() = variant.to_owned();
    }

    /// Select a shape tool by variant: the toolbar's shape segment shows
    /// its glyph.
    pub fn select_shape(&self, variant: &str) {
        self.set_shape_variant(variant);
    }
    /// Export progress shown in the toolbar's pill.
    pub fn set_export_progress(&mut self, activity: Option<ExportActivity>) {
        *self.export_activity.borrow_mut() = activity;
    }
    /// Extension toolbar items, read by the chrome band (`toolbar::chrome`).
    pub fn set_extension_toolbar(&mut self, items: &[crate::host_model::ExtensionToolbarItem]) {
        *self.ext_toolbar_items.borrow_mut() = items.to_vec();
        self.toolbar_bounds.borrow_mut().clear();
    }
    /// Extension toolbar modifications (`hidden`/badge/label patches the
    /// chrome applies where a Mac item id maps onto a Windows piece).
    pub fn set_extension_toolbar_mods(&mut self, mods: &[crate::host_model::ExtensionToolbarMod]) {
        *self.ext_toolbar_mods.borrow_mut() = mods.to_vec();
        self.toolbar_bounds.borrow_mut().clear();
    }
    /// Extension add-menu entries, appended to the + button's menu.
    pub fn set_extension_add_items(&mut self, entries: &[crate::host_model::ExtensionAddMenuItem]) {
        *self.ext_add_items.borrow_mut() = entries.to_vec();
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

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use pm_design::{Accessibility, Scheme};

    /// A binding row in the extension-contributed shape.
    fn binding(id: &str, chord: &str, command: &str, priority: i32) -> Binding {
        Binding {
            id: id.into(),
            chord: chord.into(),
            command: command.into(),
            args: vec![],
            priority,
            in_fields: false,
            repeat: false,
            loose: false,
        }
    }

    /// An unregistered host: enough state to exercise the resolver without a window.
    pub(in crate::win) fn test_host() -> (Host, async_channel::Receiver<Command>) {
        let (sender, rx) = async_channel::unbounded();
        (
            Host::new(
                HWND::default(),
                1.,
                None,
                Tokens::new(Scheme::Dark, Accessibility::default()),
                sender,
            ),
            rx,
        )
    }

    #[test]
    fn capture_accepts_gpu_and_cpu_frames() {
        let (host, _) = test_host();
        assert!(!host.has_presented_frame());
        host.presented_gpu.replace(Some(gpui::WindowsSharedFrame {
            texture: 1,
            fence: 2,
            value: 3,
            generation: 4,
            size: gpui::size(gpui::DevicePixels(1), gpui::DevicePixels(1)),
        }));
        assert!(host.has_presented_frame());
        host.presented_gpu.replace(None);
        assert!(!host.has_presented_frame());

        let raw = image::RgbaImage::from_pixel(1, 1, image::Rgba([0, 0, 0, 255]));
        host.presented_frame.replace(Some(std::sync::Arc::new(
            gpui::RenderImage::new(vec![image::Frame::new(raw)]),
        )));
        assert!(host.has_presented_frame());
    }

    /// Contributed rows join the resolver, replace only their owner, and
    /// never take Settings' primary-comma chord.
    #[test]
    fn contributed_bindings_merge_replace_and_protect_settings() {
        let (mut host, _) = test_host();
        let open = binding("acme.open", "ctrl+alt+f24", "acmeOpen", 900);
        let settings = binding("acme.settings", "cmd+,", "acmeSettings", 1000);
        let ctrl_settings = binding("acme.ctrlSettings", "ctrl+,", "acmeCtrlSettings", 1000);
        host.set_contributed_bindings("acme", vec![open.clone(), settings, ctrl_settings]);

        assert_eq!(host.contributed, vec![open.clone()]);
        assert!(host.resolver.bindings.contains(&open));
        assert!(
            !host
                .resolver
                .bindings
                .iter()
                .any(|b| b.command == "acmeSettings" || b.command == "acmeCtrlSettings")
        );

        let close = binding("acme.close", "ctrl+alt+f23", "acmeClose", 800);
        host.set_contributed_bindings("acme", vec![close.clone()]);
        assert_eq!(host.contributed, vec![close.clone()]);
        assert!(!host.resolver.bindings.contains(&open));
        assert!(host.resolver.bindings.contains(&close));
    }

    /// Shifted number and punctuation rows use the physical key names the
    /// keymap carries, while Shift-= remains the literal plus shortcut.
    #[test]
    fn shifted_scan_keys_match_the_keymap_shape() {
        assert_eq!(shifted_scan_key("*".into(), 0x09, true), "8");
        assert_eq!(shifted_scan_key("?".into(), 0x35, true), "/");
        assert_eq!(shifted_scan_key("+".into(), 0x0d, true), "+");
        assert_eq!(shifted_scan_key("*".into(), 0x09, false), "*");
    }

    /// A dispatched extension shortcut stays pending until `Host::resolve`
    /// consumes the editor's handled answer.
    #[test]
    fn resolve_consumes_handled_extension_shortcut() {
        let (mut host, rx) = test_host();
        host.set_contributed_bindings(
            "acme",
            vec![binding("acme.open", "ctrl+alt+f24", "acmeOpen", 900)],
        );
        let token = 1;
        host.keys.insert(
            token,
            PendingKey {
                wparam: WPARAM(0),
                lparam: LPARAM(0),
                chars: None,
                keyboard_state: [0; 256],
                up: false,
                sys: false,
            },
        );
        let effects = host.resolver.submit(Key {
            token,
            chord: "ctrl+alt+f24".into(),
            field: false,
            repeat: false,
            up: false,
            compat: false,
        });
        host.effects(effects);

        let command = rx.try_recv().expect("extension command dispatched");
        assert_eq!(command.name, "acmeOpen");
        assert_eq!(command.token, Some(token));
        assert!(host.keys.contains_key(&token));
        assert!(host.resolver.busy());

        host.resolve(token, true);
        assert!(!host.keys.contains_key(&token));
        assert!(!host.resolver.busy());
    }

    #[test]
    fn toolbar_mods_merge_extension_and_control_field_by_field() {
        let (mut host, _) = test_host();
        host.set_extension_toolbar_mods(&[ExtensionToolbarMod {
            target: "export".into(),
            hidden: Some(true),
            label: Some("Extension Export".into()),
            tooltip: Some("Extension tip".into()),
            ..Default::default()
        }]);
        let mut item_overrides = std::collections::BTreeMap::new();
        item_overrides.insert(
            "export".to_owned(),
            crate::control_plane::ToolbarItemOverride {
                hidden: Some(false),
                badge: Some("2".into()),
                ..Default::default()
            },
        );
        host.apply_toolbar_override(&crate::control_plane::ToolbarOverride {
            item_overrides,
            ..Default::default()
        });

        let mods = host.toolbar_mods();
        let export = mods.iter().find(|patch| patch.target == "export").unwrap();
        assert_eq!(export.hidden, Some(false));
        assert_eq!(export.label.as_deref(), Some("Extension Export"));
        assert_eq!(export.tooltip.as_deref(), Some("Extension tip"));
        assert_eq!(export.badge.as_deref(), Some("2"));
    }

    #[test]
    fn toolbar_visibility_uses_painted_ids_and_protects_fallback_rules() {
        let (mut host, _) = test_host();
        host.apply_toolbar_override(&crate::control_plane::ToolbarOverride {
            hidden: vec!["custom".into(), "settings".into()],
            custom_items: vec![
                serde_json::json!({"id":"custom","label":"Custom","command":"demo.custom"}),
                serde_json::json!({"id":"invisible","label":"Invisible","command":"demo.invisible","visible":false}),
            ],
            ..Default::default()
        });
        let visibility = host.interface_toolbar_visibility();
        assert_eq!(visibility.get("custom"), Some(&false));
        assert_eq!(visibility.get("invisible"), Some(&false));
        assert_eq!(visibility.get("settings"), Some(&true), "settings cannot be hidden");

        host.toolbar_bounds.borrow_mut().insert(
            "only".into(),
            crate::layout::Rect { x: 4., y: 2., w: 20., h: 20. },
        );
        let visibility = host.interface_toolbar_visibility();
        assert_eq!(visibility.keys().collect::<Vec<_>>(), ["only"]);
        assert_eq!(visibility.get("only"), Some(&true));

        host.set_extension_toolbar(&[]);
        assert!(host.toolbar_bounds.borrow().is_empty(), "extension changes clear stale measurements");
    }

}
