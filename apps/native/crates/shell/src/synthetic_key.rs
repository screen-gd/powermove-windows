//! A key press the app sends itself (`computer_use_panel`'s `press`: an
//! agent's or a tester's), as AppKit would deliver the person's: a key-down
//! and key-up event handed to this window (`sendEvent:`), so it takes the
//! same path through the shell's keymap, extension keys and focused panel.
//! Nothing goes through the system's input: other apps and the real
//! keyboard focus are untouched.
#[cfg(target_os = "macos")]
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType, NSWindow};
#[cfg(target_os = "macos")]
use objc2_foundation::{NSPoint, NSString};

/// The key's code on an ANSI keyboard and the characters it types.
#[cfg(target_os = "macos")]
fn key(name: &str, shift: bool) -> Option<(u16, String)> {
    let f = |c: u32| char::from_u32(c).map(String::from);
    let letter = |code: u16, c: char| Some((code, if shift { c.to_ascii_uppercase() } else { c }.to_string()));
    match name {
        "a" => letter(0, 'a'), "s" => letter(1, 's'), "d" => letter(2, 'd'), "f" => letter(3, 'f'),
        "h" => letter(4, 'h'), "g" => letter(5, 'g'), "z" => letter(6, 'z'), "x" => letter(7, 'x'),
        "c" => letter(8, 'c'), "v" => letter(9, 'v'), "b" => letter(11, 'b'), "q" => letter(12, 'q'),
        "w" => letter(13, 'w'), "e" => letter(14, 'e'), "r" => letter(15, 'r'), "y" => letter(16, 'y'),
        "t" => letter(17, 't'), "o" => letter(31, 'o'), "u" => letter(32, 'u'), "i" => letter(34, 'i'),
        "p" => letter(35, 'p'), "l" => letter(37, 'l'), "j" => letter(38, 'j'), "k" => letter(40, 'k'),
        "n" => letter(45, 'n'), "m" => letter(46, 'm'),
        "1" => Some((18, "1".into())), "2" => Some((19, "2".into())), "3" => Some((20, "3".into())),
        "4" => Some((21, "4".into())), "6" => Some((22, "6".into())), "5" => Some((23, "5".into())),
        "=" => Some((24, "=".into())), "9" => Some((25, "9".into())), "7" => Some((26, "7".into())),
        "-" => Some((27, "-".into())), "8" => Some((28, "8".into())), "0" => Some((29, "0".into())),
        "]" => Some((30, "]".into())), "[" => Some((33, "[".into())), "'" => Some((39, "'".into())),
        ";" => Some((41, ";".into())), "\\" => Some((42, "\\".into())), "," => Some((43, ",".into())),
        "/" => Some((44, "/".into())), "." => Some((47, ".".into())), "`" => Some((50, "`".into())),
        "enter" | "return" => Some((36, "\r".into())),
        "tab" => Some((48, "\t".into())),
        "space" => Some((49, " ".into())),
        "backspace" => Some((51, f(0x7f)?)),
        "escape" => Some((53, f(0x1b)?)),
        "delete" => Some((117, f(0xF728)?)),
        "home" => Some((115, f(0xF729)?)),
        "end" => Some((119, f(0xF72B)?)),
        "pageup" => Some((116, f(0xF72C)?)),
        "pagedown" => Some((121, f(0xF72D)?)),
        "left" => Some((123, f(0xF702)?)),
        "right" => Some((124, f(0xF703)?)),
        "down" => Some((125, f(0xF701)?)),
        "up" => Some((126, f(0xF700)?)),
        f_key if f_key.len() >= 2 && f_key.starts_with('f') => {
            let n: u16 = f_key[1..].parse().ok()?;
            let codes = [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111, 105, 107, 113, 106, 64, 79, 80, 90];
            let code = *codes.get(n.checked_sub(1)? as usize)?;
            Some((code, f(0xF704 + u32::from(n) - 1)?))
        }
        _ => None,
    }
}

/// The shell's key monitor (`Host::synthetic_key_target`).
#[cfg(target_os = "macos")]
pub type Monitor = block2::RcBlock<dyn Fn(std::ptr::NonNull<NSEvent>) -> *mut NSEvent>;

/// Windows resolves shell keys inside the editor window procedure itself, so
/// there is no separate monitor object to pass around.
#[cfg(windows)]
pub type Monitor = std::convert::Infallible;

/// Sends `chord` ("p", "shift+r", "cmd+b", "space", "left", "f9") to
/// `window` as a press and release: through the shell's key monitor first,
/// as AppKit passes the person's keys, then to the window unless the monitor
/// took it. `None` when the key is unknown, else whether the shell's keys
/// took the press (a binding ran it).
#[cfg(target_os = "macos")]
pub fn send(window: &NSWindow, monitor: Option<&Monitor>, chord: &str) -> Option<bool> {
    let chord = chord.trim().to_ascii_lowercase();
    let (mods, last) = match chord.strip_suffix("++") {
        Some(head) => (head.to_owned(), "=".to_owned()),
        None => match chord.rsplit_once('+') {
            Some((m, k)) => (m.to_owned(), k.to_owned()),
            None => (String::new(), chord.clone()),
        },
    };
    let has = |m: &str| mods.split('+').any(|x| x == m);
    let shift = has("shift");
    let (code, typed) = key(&last, shift)?;
    let mut flags = NSEventModifierFlags::empty();
    if shift {
        flags |= NSEventModifierFlags::Shift;
    }
    if has("ctrl") {
        flags |= NSEventModifierFlags::Control;
    }
    if has("alt") {
        flags |= NSEventModifierFlags::Option;
    }
    if has("cmd") {
        flags |= NSEventModifierFlags::Command;
    }
    if typed.chars().next().is_some_and(|c| ('\u{F700}'..='\u{F8FF}').contains(&c)) {
        flags |= NSEventModifierFlags::Function;
        if matches!(code, 123..=126) {
            flags |= NSEventModifierFlags::NumericPad;
        }
    }
    let unmodified = key(&last, false).map(|(_, s)| s).unwrap_or_else(|| typed.clone());
    let (chars, bare) = (NSString::from_str(&typed), NSString::from_str(&unmodified));
    let number = window.windowNumber();
    let now = objc2_foundation::NSProcessInfo::processInfo().systemUptime();
    let mut taken = false;
    for kind in [NSEventType::KeyDown, NSEventType::KeyUp] {
        let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            kind, NSPoint::ZERO, flags, now, number, None, &chars, &bare, false, code,
        )?;
        if let Some(monitor) = monitor {
            let passed = monitor.call((std::ptr::NonNull::from(&*event),));
            if passed.is_null() {
                taken |= kind == NSEventType::KeyDown;
                continue;
            }
        }
        // A Command chord nobody's keys took is the menu bar's to answer,
        // which a key sent to the window never reaches: the caller runs it.
        if flags.contains(NSEventModifierFlags::Command) {
            continue;
        }
        window.sendEvent(&event);
    }
    Some(taken)
}

/// Types `text` into `window` a character at a time, as key presses: what
/// has focus (a text field's editor) receives them as the person's typing.
#[cfg(target_os = "macos")]
pub fn type_text(window: &NSWindow, monitor: Option<&Monitor>, text: &str) {
    let number = window.windowNumber();
    for ch in text.chars() {
        let lower = ch.to_lowercase().to_string();
        let shift = ch.is_uppercase();
        let code = key(&lower, false).map(|k| k.0).unwrap_or(0);
        let typed = NSString::from_str(&ch.to_string());
        let bare = NSString::from_str(&lower);
        let flags = if shift { NSEventModifierFlags::Shift } else { NSEventModifierFlags::empty() };
        let now = objc2_foundation::NSProcessInfo::processInfo().systemUptime();
        for kind in [NSEventType::KeyDown, NSEventType::KeyUp] {
            let Some(event) = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                kind, NSPoint::ZERO, flags, now, number, None, &typed, &bare, false, code,
            ) else {
                continue;
            };
            if let Some(monitor) = monitor
                && monitor.call((std::ptr::NonNull::from(&*event),)).is_null()
            {
                continue;
            }
            window.sendEvent(&event);
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    #[test]
    fn keys_have_their_codes_and_characters() {
        assert_eq!(super::key("p", false), Some((35, "p".into())));
        assert_eq!(super::key("r", true), Some((15, "R".into())));
        assert_eq!(super::key("space", false), Some((49, " ".into())));
        assert_eq!(super::key("f9", false).map(|k| k.0), Some(101));
        assert_eq!(super::key("left", false).map(|k| k.0), Some(123));
        assert!(super::key("hyper", false).is_none());
    }
}


/// The Windows virtual key for an ANSI key name and the character it types.
/// Primary-modifier chords are written `cmd+` across the app; here `cmd` is
/// Ctrl because the resolver treats Ctrl as Windows' primary modifier.
#[cfg(windows)]
fn key(name: &str, shift: bool) -> Option<(u16, String)> {
    let letter = |c: char| {
        Some((
            c.to_ascii_uppercase() as u16,
            if shift {
                c.to_ascii_uppercase().to_string()
            } else {
                c.to_string()
            },
        ))
    };
    match name {
        "a" | "b" | "c" | "d" | "e" | "f" | "g" | "h" | "i" | "j" | "k" | "l"
        | "m" | "n" | "o" | "p" | "q" | "r" | "s" | "t" | "u" | "v" | "w" | "x"
        | "y" | "z" => letter(name.chars().next()?),
        "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" => {
            Some((name.chars().next()? as u16, name.into()))
        }
        "=" => Some((0xbb, "=".into())), // VK_OEM_PLUS
        "-" => Some((0xbd, "-".into())), // VK_OEM_MINUS
        "]" => Some((0xdd, "]".into())), // VK_OEM_6
        "[" => Some((0xdb, "[".into())), // VK_OEM_4
        "'" => Some((0xde, "'".into())), // VK_OEM_7
        ";" => Some((0xba, ";".into())), // VK_OEM_1
        "\\" => Some((0xdc, "\\".into())), // VK_OEM_5
        "," => Some((0xbc, ",".into())), // VK_OEM_COMMA
        "/" => Some((0xbf, "/".into())), // VK_OEM_2
        "." => Some((0xbe, ".".into())), // VK_OEM_PERIOD
        "`" => Some((0xc0, "`".into())), // VK_OEM_3
        "enter" | "return" => Some((0x0d, "\r".into())),
        "tab" => Some((0x09, "\t".into())),
        "space" => Some((0x20, " ".into())),
        "backspace" => Some((0x08, "\u{7f}".into())),
        "escape" => Some((0x1b, "\u{1b}".into())),
        "delete" => Some((0x2e, String::new())),
        "insert" => Some((0x2d, String::new())),
        "home" => Some((0x24, String::new())),
        "end" => Some((0x23, String::new())),
        "pageup" => Some((0x21, String::new())),
        "pagedown" => Some((0x22, String::new())),
        "left" => Some((0x25, String::new())),
        "right" => Some((0x27, String::new())),
        "down" => Some((0x28, String::new())),
        "up" => Some((0x26, String::new())),
        f_key if f_key.len() >= 2 && f_key.starts_with('f') => {
            let n: u16 = f_key[1..].parse().ok()?;
            (1..=24).contains(&n).then_some((0x70 + n - 1, String::new()))
        }
        _ => None,
    }
}

/// One virtual key's scan-code and extended-key bits in a Win32 key message.
#[cfg(windows)]
fn key_lparam(vk: u16, up: bool, alt: bool) -> windows::Win32::Foundation::LPARAM {
    use windows::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_VSC, MapVirtualKeyW};
    let scan = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) } & 0xff;
    let extended = matches!(
        vk,
        0x21 | 0x22 | 0x23 | 0x24 | 0x25 | 0x26 | 0x27 | 0x28 | 0x2d | 0x2e
    );
    let mut bits = 1isize | ((scan as isize) << 16);
    if extended {
        bits |= 1 << 24;
    }
    if alt {
        bits |= 1 << 29;
    }
    if up {
        bits |= 1 << 30;
        bits |= 1 << 31;
    }
    windows::Win32::Foundation::LPARAM(bits)
}

/// Sets exactly the chord's modifiers in the thread keyboard state while
/// `send` runs, as a physical chord would have them. `GetKeyboardState` and
/// GPUI's key translation both read this state.
#[cfg(windows)]
fn with_keyboard_state<T>(shift: bool, control: bool, alt: bool, run: impl FnOnce() -> T) -> T {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardState, SetKeyboardState, VK_CONTROL, VK_MENU, VK_SHIFT,
    };
    let mut original = [0u8; 256];
    let read = unsafe { GetKeyboardState(&mut original) }.is_ok();
    if read {
        let mut synthetic = original;
        for (vk, down) in [
            (VK_SHIFT.0 as usize, shift),
            (VK_CONTROL.0 as usize, control),
            (VK_MENU.0 as usize, alt),
        ] {
            synthetic[vk] = (synthetic[vk] & 1) | if down { 0x80 } else { 0 };
        }
        unsafe {
            let _ = SetKeyboardState(&synthetic);
        }
    }
    let result = run();
    if read {
        unsafe {
            let _ = SetKeyboardState(&original);
        }
    }
    result
}

/// Sends one Windows key message to the editor window and returns its result.
#[cfg(windows)]
fn send_key_message(
    hwnd: windows::Win32::Foundation::HWND,
    message: u32,
    vk: u16,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::WPARAM;
    use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
    unsafe { SendMessageW(hwnd, message, Some(WPARAM(usize::from(vk))), Some(lparam)) }
}

/// Sends `chord` to a Windows editor window. The subclassed window procedure
/// applies the shell resolver first; if the key is declined it reaches GPUI
/// as the same internal key-down a physical press becomes.
#[cfg(windows)]
pub fn send(
    window: &crate::NativeWindow,
    _monitor: Option<&Monitor>,
    chord: &str,
) -> Option<bool> {
    use windows::Win32::UI::WindowsAndMessaging::{WM_CHAR, WM_KEYUP, WM_SYSKEYUP, WM_USER};
    const INTERNAL_KEYDOWN: u32 = WM_USER + 8;
    let chord = chord.trim().to_ascii_lowercase();
    let (mods, last) = match chord.strip_suffix("++") {
        Some(head) => (head.to_owned(), "=".to_owned()),
        None => match chord.rsplit_once('+') {
            Some((m, k)) => (m.to_owned(), k.to_owned()),
            None => (String::new(), chord.clone()),
        },
    };
    let has = |m: &str| mods.split('+').any(|x| x == m);
    let shift = has("shift");
    let control = has("ctrl") || has("cmd");
    let alt = has("alt");
    let (vk, _) = key(&last, shift)?;
    with_keyboard_state(shift, control, alt, || {
        crate::win::host::begin_synthetic_key(window.0);
        let down = send_key_message(window.0, INTERNAL_KEYDOWN, vk, key_lparam(vk, false, alt));
        // GPUI returns nonzero when the key-down propagates. As with a replayed
        // physical key, character input then arrives as WM_CHAR.
        if down.0 != 0 {
            let scan = ((key_lparam(vk, false, alt).0 >> 16) & 0xff) as u32;
            let mut state = [0u8; 256];
            use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardState, ToUnicode};
            if unsafe { GetKeyboardState(&mut state) }.is_ok() {
                let mut units = [0u16; 8];
                let len = unsafe { ToUnicode(u32::from(vk), scan, Some(&state), &mut units, 0x5) };
                if len > 0 {
                    for unit in &units[..len as usize] {
                        send_key_message(window.0, WM_CHAR, *unit, key_lparam(vk, false, alt));
                    }
                }
            }
        }
        let up_message = if alt { WM_SYSKEYUP } else { WM_KEYUP };
        send_key_message(window.0, up_message, vk, key_lparam(vk, true, alt));
        // GPUI's zero result also covers keys a focused control consumed. The
        // caller needs the shell-resolver answer specifically, so the window
        // procedure marks that capture while this synchronous send runs.
        Some(crate::win::host::synthetic_key_taken(window.0))
    })
}

/// Types text into the focused Windows control. ASCII keys take the normal
/// key path so focus-aware shell filtering still applies; characters outside
/// that subset are delivered directly as character input.
#[cfg(windows)]
pub fn type_text(window: &crate::NativeWindow, _monitor: Option<&Monitor>, text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{WM_CHAR, WM_KEYUP, WM_USER};
    const INTERNAL_KEYDOWN: u32 = WM_USER + 8;
    for ch in text.chars() {
        let lower = ch.to_lowercase().to_string();
        let shift = ch.is_uppercase();
        if let Some((vk, _)) = key(&lower, false) {
            with_keyboard_state(shift, false, false, || {
                let down = send_key_message(window.0, INTERNAL_KEYDOWN, vk, key_lparam(vk, false, false));
                if down.0 != 0 {
                    let mut units = [0u16; 2];
                    for unit in ch.encode_utf16(&mut units) {
                        send_key_message(window.0, WM_CHAR, *unit, key_lparam(vk, false, false));
                    }
                }
                send_key_message(window.0, WM_KEYUP, vk, key_lparam(vk, true, false));
            });
        } else {
            let mut units = [0u16; 2];
            for unit in ch.encode_utf16(&mut units) {
                send_key_message(window.0, WM_CHAR, *unit, key_lparam(0, false, false));
            }
        }
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    #[test]
    fn keys_have_virtual_key_codes() {
        assert_eq!(super::key("p", false), Some((0x50, "p".into())));
        assert_eq!(super::key("r", true), Some((0x52, "R".into())));
        assert_eq!(super::key("space", false), Some((0x20, " ".into())));
        assert_eq!(super::key("f9", false).map(|k| k.0), Some(0x78));
        assert_eq!(super::key("left", false).map(|k| k.0), Some(0x25));
        assert!(super::key("hyper", false).is_none());
    }
}
