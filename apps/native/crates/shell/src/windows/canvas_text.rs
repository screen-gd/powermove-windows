//! The canvas text session's input on Windows (text_edit's `TextInput`):
//! a shared editing core implementing `gpui::InputHandler`, registered with
//! `window.handle_input` from the gizmo paint while the session is open.
//! The host (GPUI) draws the text, caret and selection, as on macOS.
use gpui::*;
use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use super::text::TextEvent;
use super::text_model::{self, TextModel};

/// Editing core shared between the `TextInput` facade and the
/// `InputHandler` the window asks about (IME, marked text).
#[derive(Clone)]
pub struct CanvasTextInput {
    inner: Rc<RefCell<CanvasInner>>,
}

struct CanvasInner {
    model: TextModel,
    /// The gizmo surface's focus: its painted element owns the keyboard, so
    /// this handler is live only while the session runs.
    focus: Option<FocusHandle>,
    events: Vec<TextEvent>,
    wake: Option<Rc<dyn Fn()>>,
    /// Where IME candidates open, window points (`stage_input_rect`).
    input_rect: Option<Bounds<Pixels>>,
    /// What the last `register` saw, so `focused()` reads as AppKit's
    /// first-responder answer did.
    focused: bool,
    /// `focus()` asked for the keyboard; applied at the next `register`.
    want_focus: bool,
    /// Selection the host asked for before focus, applied at register.
    pending_selection: Option<(usize, usize)>,
    /// A host value set while editing is out of focus; folded in on focus.
    font: (String, f64),
    caret_staged: Option<(Bounds<Pixels>, Bounds<Pixels>)>,
}

impl CanvasTextInput {
    pub fn new(initial: &str) -> Self {
        Self {
            inner: Rc::new(RefCell::new(CanvasInner {
                model: TextModel::new(initial),
                focus: None,
                events: Vec::new(),
                wake: None,
                input_rect: None,
                focused: false,
                want_focus: false,
                pending_selection: None,
                font: (pm_design::TEXT_FONT.to_owned(), 13.),
                caret_staged: None,
            })),
        }
    }

    pub fn set_focus_handle(&self, handle: &FocusHandle) {
        self.inner.borrow_mut().focus = Some(handle.clone());
    }

    fn emit(inner: &mut CanvasInner, event: TextEvent) {
        inner.events.push(event);
        if let Some(wake) = &inner.wake {
            wake();
        }
    }

    fn changed(inner: &mut CanvasInner) {
        let value = inner.model.text().to_owned();
        Self::emit(inner, TextEvent::Changed(value));
        Self::emit(inner, TextEvent::Selection {
            start: {
                let s = inner.model.selection();
                text_model::utf8_to_utf16(inner.model.text(), s.start)
            },
            end: {
                let s = inner.model.selection();
                text_model::utf8_to_utf16(inner.model.text(), s.end)
            },
        });
    }

    /// The `TextInput` facade (text_edit.rs calls these through the trait).
    pub fn value(&self) -> String {
        self.inner.borrow().model.text().to_owned()
    }
    /// The selected UTF-16 range, start before end.
    pub fn selection(&self) -> (usize, usize) {
        let inner = self.inner.borrow();
        let s = inner.model.selection();
        (
            text_model::utf8_to_utf16(inner.model.text(), s.start),
            text_model::utf8_to_utf16(inner.model.text(), s.end),
        )
    }
    pub fn set_selection(&self, start: usize, end: usize) {
        let mut inner = self.inner.borrow_mut();
        let (start, end) = (
            text_model::utf16_to_utf8(inner.model.text(), start),
            text_model::utf16_to_utf8(inner.model.text(), end),
        );
        if inner.focused {
            inner.model.set_selection(start, end);
        } else {
            inner.pending_selection = Some((start, end));
            inner.model.set_selection(start, end);
        }
        drop(inner);
        let mut inner = self.inner.borrow_mut();
        Self::emit(&mut inner, TextEvent::Selection { start, end });
    }
    /// An outside change while editing; never interrupts a composition.
    pub fn replace_value(&self, value: &str) {
        let mut inner = self.inner.borrow_mut();
        if inner.model.marked().is_some() || inner.model.text() == value {
            return;
        }
        inner.model.replace_text(value);
        Self::changed(&mut inner);
    }
    pub fn composing(&self) -> bool {
        self.inner.borrow().model.marked().is_some()
    }
    pub fn focused(&self) -> bool {
        self.inner.borrow().focused
    }
    /// Take the keyboard: armed, applied on the next `register` (paint).
    pub fn focus(&self) {
        self.inner.borrow_mut().want_focus = true;
    }
    pub fn set_font(&self, family: &str, points: f64) {
        self.inner.borrow_mut().font = (family.to_owned(), points);
    }
    /// Misspellings as UTF-16 ranges, from the user's ISpellChecker
    /// (the squiggles the host draws in `danger`).
    pub fn misspelled(&self) -> Vec<(usize, usize)> {
        let text = self.inner.borrow().model.text().to_owned();
        spell::errors(&text)
    }
    /// The spelling menu on a word (UTF-16 range): the checker's
    /// suggestions; a pick replaces the word in the model.
    pub fn context_menu(&self, word: (usize, usize)) {
        let text = self.inner.borrow().model.text().to_owned();
        let units: Vec<u16> = text.encode_utf16().collect();
        let Some(slice) = units.get(word.0..word.1.min(units.len())) else {
            return;
        };
        let misspelling = String::from_utf16_lossy(slice);
        let suggestions = spell::suggestions(&misspelling);
        if suggestions.is_empty() {
            return;
        }
        let Some(host) = crate::any_host() else {
            return;
        };
        let items: Vec<crate::host_model::MenuEntry> = suggestions
            .iter()
            .enumerate()
            .map(|(i, s)| crate::host_model::MenuEntry::item(s, format!("pick:{i}")))
            .collect();
        // The cursor's window-content point anchors the menu.
        let at = {
            use windows::Win32::Foundation::POINT;
            use windows::Win32::Graphics::Gdi::ScreenToClient;
            use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
            let mut p = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut p);
                let _ = ScreenToClient(host.borrow().window.0, &mut p);
            }
            let s = host.borrow().scale() as f32;
            [p.x as f32 / s, p.y as f32 / s, 0., 0.]
        };
        let input = self.clone();
        let suggestions = suggestions.clone();
        let pick: crate::popup::Pick = Rc::new(RefCell::new(Some(Box::new(
            move |chosen: Option<usize>, _cx: &mut App| {
                let Some(i) = chosen else { return };
                let Some(replacement) = suggestions.get(i).cloned() else {
                    return;
                };
                let mut inner = input.inner.borrow_mut();
                let (start, end) = (
                    text_model::utf16_to_utf8(inner.model.text(), word.0),
                    text_model::utf16_to_utf8(inner.model.text(), word.1),
                );
                if start < end {
                    inner.model.replace(start..end, &replacement);
                    Self::changed(&mut inner);
                }
            },
        )
            as Box<dyn FnOnce(Option<usize>, &mut App)>)));
        host.borrow()
            .popup_requests
            .borrow_mut()
            .push(crate::popup::Request::MenuPick { items, at, pick });
    }
    /// The session's bounds/clip over the viewer (AppKit's `stage`).
    pub fn place(&self, _bounds: Bounds<Pixels>, _clip: Bounds<Pixels>) {}
    pub fn stage_caret(&self, caret: Option<(Bounds<Pixels>, Bounds<Pixels>)>) {
        self.inner.borrow_mut().caret_staged = caret;
    }
    pub fn stage_input_rect(&self, rect: Option<Bounds<Pixels>>) {
        self.inner.borrow_mut().input_rect = rect;
    }
    /// The composing UTF-16 range, if an input method holds one.
    pub fn marked_range(&self) -> Option<(usize, usize)> {
        let inner = self.inner.borrow();
        inner.model.marked().map(|r| {
            (
                text_model::utf8_to_utf16(inner.model.text(), r.start),
                text_model::utf8_to_utf16(inner.model.text(), r.end),
            )
        })
    }
    pub fn take_events(&self) -> Vec<TextEvent> {
        std::mem::take(&mut self.inner.borrow_mut().events)
    }
    pub fn on_event(&self, wake: Rc<dyn Fn()>) {
        self.inner.borrow_mut().wake = Some(wake);
    }
    /// Keys held for this text before it had the keyboard reach it now
    /// (`typing`, PM-402).
    pub fn take_pending(&self) {
        let held = crate::typing::take_held();
        for key in held {
            if let Some(chars) = key.key_char.clone() {
                let mut inner = self.inner.borrow_mut();
                inner.model.insert(&chars);
                Self::changed(&mut inner);
            }
        }
    }
    /// What the host drew last: the caret rect and clip, window points.
    pub fn staged_caret(&self) -> Option<(Bounds<Pixels>, Bounds<Pixels>)> {
        self.inner.borrow().caret_staged
    }

    /// From the gizmo's paint: register this session's input handler while
    /// the canvas focus owns the keyboard, and refresh `focused()`.
    pub fn register(&self, window: &mut Window, cx: &mut App) {
        let (focus, focused) = {
            let mut inner = self.inner.borrow_mut();
            let Some(focus) = inner.focus.clone() else {
                return;
            };
            if inner.want_focus {
                inner.want_focus = false;
                window.focus(&focus, cx);
            }
            let focused = focus.is_focused(window);
            if inner.focused && !focused {
                Self::emit(&mut inner, TextEvent::Blurred);
            }
            inner.focused = focused;
            (focus, focused)
        };
        if focused {
            // A `type:` review action's text goes to the focused input.
            let typed = crate::typing::take_typed();
            if !typed.is_empty() {
                let mut inner = self.inner.borrow_mut();
                for ch in typed.chars() {
                    inner.model.insert(&ch.to_string());
                }
                Self::changed(&mut inner);
            }
            window.handle_input(&focus, self.clone(), cx);
        }
    }

    /// A key the gizmo's focus saw while this session edits: the canvas
    /// command table from gpui_macos' `native_text` (escape/up/down emit
    /// host chords; edits update the model and emit Changed/Selection).
    /// Returns true when the key belongs to the session.
    pub fn forward_key(&self, event: &KeyDownEvent, cx: &mut App) -> bool {
        let mut inner = self.inner.borrow_mut();
        if inner.model.marked().is_some() {
            return true; // the IME owns it (it also got the input handler)
        }
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let (ctrl, shift, alt) = (mods.control, mods.shift, mods.alt);
        let emit = |inner: &mut CanvasInner, name: &'static str| {
            Self::emit(inner, TextEvent::Key(name));
        };
        if ctrl {
            let name = match (key, shift, alt) {
                ("enter", _, _) => "commit",
                ("b", false, false) => "bold",
                ("i", false, false) => "italic",
                (".", true, false) => "larger",
                (",", true, false) => "smaller",
                (".", true, true) => "larger10",
                (",", true, true) => "smaller10",
                ("l", false, true) => "alignLeft",
                ("t", false, true) => "alignCenter",
                ("r", false, true) => "alignRight",
                ("a", _, _) => {
                    inner.model.select_all();
                    Self::changed(&mut inner);
                    return true;
                }
                ("c", _, _) => {
                    let s = inner.model.selection();
                    if s.start != s.end {
                        cx.write_to_clipboard(ClipboardItem::new_string(
                            inner.model.text()[s].to_owned(),
                        ));
                    }
                    return true;
                }
                ("x", _, _) => {
                    let s = inner.model.selection();
                    if s.start != s.end {
                        cx.write_to_clipboard(ClipboardItem::new_string(
                            inner.model.text()[s.clone()].to_owned(),
                        ));
                        inner.model.replace(s, "");
                        Self::changed(&mut inner);
                    }
                    return true;
                }
                ("v", _, _) => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
                        inner.model.insert(&text);
                        Self::changed(&mut inner);
                    }
                    return true;
                }
                ("z", true, _) | ("y", _, _) => {
                    inner.model.redo();
                    Self::changed(&mut inner);
                    return true;
                }
                ("z", _, _) => {
                    inner.model.undo();
                    Self::changed(&mut inner);
                    return true;
                }
                ("left", _, _) => {
                    inner.model.move_left(true, shift);
                    Self::changed(&mut inner);
                    return true;
                }
                ("right", _, _) => {
                    inner.model.move_right(true, shift);
                    Self::changed(&mut inner);
                    return true;
                }
                ("backspace", _, _) => {
                    inner.model.delete_backward(true);
                    Self::changed(&mut inner);
                    return true;
                }
                ("delete", _, _) => {
                    inner.model.delete_forward(true);
                    Self::changed(&mut inner);
                    return true;
                }
                _ => return true, // a chord with Ctrl: the session's, not the editor's
            };
            emit(&mut inner, name);
            return true;
        }
        match key {
            "escape" => emit(&mut inner, "commit"),
            "up" => emit(&mut inner, if shift { "shiftUp" } else { "up" }),
            "down" => emit(&mut inner, if shift { "shiftDown" } else { "down" }),
            "tab" | "backtab" => return true, // never leaves, never types
            "left" => {
                inner.model.move_left(false, shift);
                Self::changed(&mut inner);
            }
            "right" => {
                inner.model.move_right(false, shift);
                Self::changed(&mut inner);
            }
            "home" => {
                inner.model.move_home(shift);
                Self::changed(&mut inner);
            }
            "end" => {
                inner.model.move_end(shift);
                Self::changed(&mut inner);
            }
            "backspace" => {
                inner.model.delete_backward(false);
                Self::changed(&mut inner);
            }
            "delete" => {
                inner.model.delete_forward(false);
                Self::changed(&mut inner);
            }
            "enter" => {
                inner.model.insert("\n");
                Self::changed(&mut inner);
            }
            _ => {
                // Printable text arrives through the input handler; the
                // keydown is still the session's (no editor shortcuts).
                return event.keystroke.key_char.is_some();
            }
        }
        true
    }
}

// ── InputHandler (the platform's IME/text queries) ──────────────────────
impl InputHandler for CanvasTextInput {
    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<UTF16Selection> {
        let inner = self.inner.borrow();
        let (anchor, cursor) = inner.model.selection_ends();
        let text = inner.model.text();
        Some(UTF16Selection {
            range: text_model::utf8_to_utf16(text, anchor)
                ..text_model::utf8_to_utf16(text, cursor),
            reversed: cursor < anchor,
        })
    }
    fn marked_text_range(&mut self, _window: &mut Window, _cx: &mut App) -> Option<Range<usize>> {
        let inner = self.inner.borrow();
        inner.model.marked().map(|r| {
            text_model::utf8_to_utf16(inner.model.text(), r.start)
                ..text_model::utf8_to_utf16(inner.model.text(), r.end)
        })
    }
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<String> {
        let inner = self.inner.borrow();
        let text = inner.model.text();
        let start = text_model::utf16_to_utf8(text, range_utf16.start);
        let end = text_model::utf16_to_utf8(text, range_utf16.end);
        *adjusted_range = Some(
            text_model::utf8_to_utf16(text, start)..text_model::utf8_to_utf16(text, end),
        );
        Some(text[start..end].to_owned())
    }
    fn replace_text_in_range(
        &mut self,
        replacement_range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        _cx: &mut App,
    ) {
        let mut inner = self.inner.borrow_mut();
        match replacement_range {
            None => inner.model.insert(text),
            Some(range) => {
                let (start, end) = {
                    let t = inner.model.text();
                    (
                        text_model::utf16_to_utf8(t, range.start),
                        text_model::utf16_to_utf8(t, range.end),
                    )
                };
                inner.model.replace(start..end, text);
            }
        }
        Self::changed(&mut inner);
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut App,
    ) {
        let mut inner = self.inner.borrow_mut();
        if let Some(range) = range_utf16 {
            let (start, end) = {
                let t = inner.model.text();
                (
                    text_model::utf16_to_utf8(t, range.start),
                    text_model::utf16_to_utf8(t, range.end),
                )
            };
            inner.model.replace(start..end, new_text);
            if !new_text.is_empty() {
                inner.model.set_marked(new_text);
            }
        } else {
            inner.model.set_marked(new_text);
        }
        Self::changed(&mut inner);
    }
    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut App) {
        let mut inner = self.inner.borrow_mut();
        inner.model.unmark();
        Self::changed(&mut inner);
    }
    /// IME candidates open beside the staged caret (`stage_input_rect`).
    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<Bounds<Pixels>> {
        self.inner.borrow().input_rect
    }
    /// Input positions the host draws for (transformed text); the host's
    /// own caret math owns hit-testing — report the doc end.
    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<usize> {
        let inner = self.inner.borrow();
        Some(text_model::utf8_to_utf16(inner.model.text(), inner.model.text().len()))
    }
    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        _window: &mut Window,
        _cx: &mut App,
    ) {
        let mut inner = self.inner.borrow_mut();
        let (start, end) = {
            let t = inner.model.text();
            (
                text_model::utf16_to_utf8(t, range_utf16.start),
                text_model::utf16_to_utf8(t, range_utf16.end),
            )
        };
        inner.model.set_selection(start, end);
    }
}

/// The user's ISpellChecker (COM, made once): `errors` marks misspellings
/// as UTF-16 ranges for the host's squiggles, `suggestions` answers the
/// context menu's rows. Everything is `None`/empty without a checker.
mod spell {
    use std::cell::RefCell;
    use windows::Win32::Globalization::{
        GetUserDefaultLocaleName, ISpellChecker, ISpellCheckerFactory, SpellCheckerFactory,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    };

    thread_local! {
        static CHECKER: RefCell<Option<ISpellChecker>> = const { RefCell::new(None) };
        static TRIED: RefCell<bool> = const { RefCell::new(false) };
    }
    fn checker() -> Option<ISpellChecker> {
        if TRIED.with(|t| *t.borrow()) {
            return CHECKER.with(|c| c.borrow().clone());
        }
        TRIED.with(|t| *t.borrow_mut() = true);
        let made = unsafe {
            // Already STA in the app; the call is a no-op then.
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            (|| {
                let factory: ISpellCheckerFactory =
                    CoCreateInstance(&SpellCheckerFactory, None, CLSCTX_ALL).ok()?;
                let mut buf = [0u16; 85];
                let n = GetUserDefaultLocaleName(&mut buf);
                let tag: Vec<u16> = if n > 1 {
                    buf[..(n - 1) as usize].to_vec()
                } else {
                    "en-US".encode_utf16().collect()
                };
                let tag: Vec<u16> = tag.into_iter().chain(Some(0)).collect();
                if !factory.IsSupported(windows::core::PCWSTR(tag.as_ptr())).ok()?.as_bool() {
                    return None;
                }
                factory
                    .CreateSpellChecker(windows::core::PCWSTR(tag.as_ptr()))
                    .ok()
            })()
        };
        CHECKER.with(|c| *c.borrow_mut() = made.clone());
        made
    }
    /// `(start, end)` UTF-16 ranges the checker flags.
    pub fn errors(text: &str) -> Vec<(usize, usize)> {
        let Some(checker) = checker() else {
            return vec![];
        };
        let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        let mut out = Vec::new();
        unsafe {
            let Ok(errors) = checker.Check(windows::core::PCWSTR(wide.as_ptr())) else {
                return out;
            };
            loop {
                let mut next = None;
                if errors.Next(&mut next).is_err() {
                    break;
                }
                let Some(error) = next else { break };
                if let (Ok(start), Ok(length)) = (error.StartIndex(), error.Length()) {
                    out.push((start as usize, (start + length) as usize));
                }
            }
        }
        out
    }
    /// The checker's suggestions for `word`, up to a menu's worth.
    pub fn suggestions(word: &str) -> Vec<String> {
        let Some(checker) = checker() else {
            return vec![];
        };
        let wide: Vec<u16> = word.encode_utf16().chain(Some(0)).collect();
        let mut out = Vec::new();
        unsafe {
            let Ok(list) = checker.Suggest(windows::core::PCWSTR(wide.as_ptr())) else {
                return out;
            };
            loop {
                let mut item = [windows::core::PWSTR::null()];
                let mut fetched = 0u32;
                if list.Next(&mut item, Some(&mut fetched)).is_err() || fetched == 0 {
                    break;
                }
                let text = item[0].to_string().unwrap_or_default();
                CoTaskMemFree(Some(item[0].as_ptr().cast()));
                if !text.is_empty() {
                    out.push(text);
                }
                if out.len() >= 8 {
                    break;
                }
            }
        }
        out
    }
}
