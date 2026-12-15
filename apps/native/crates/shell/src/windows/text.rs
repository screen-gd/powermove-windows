//! Windows text fields: GPUI-drawn editors with the same public API as the
//! macOS `crate::text` (AppKit) field. The editing model lives in
//! `windows::text_model`; GPUI's `EntityInputHandler` gives IME composition
//! (marked text, candidate placement) through gpui_windows.
use gpui::{prelude::*, *};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;

use super::text_model::{self, TextModel};
/// Where a multi-line editor draws its first glyph, from its own corner.
const MULTILINE_TEXT_ORIGIN: (f32, f32) = (9., 3.);
/// Where a composer's first line box starts (`COMPOSER_INSET` + line padding).
const COMPOSER_TEXT_ORIGIN: (f32, f32) = (7., 7.);
/// A composer's line spacing, in times its type size (`COMPOSER_LEADING`).
const COMPOSER_LEADING: f32 = 1.5;
/// A multiline field's line spacing, in times its type size.
const MULTILINE_LEADING: f32 = 1.3;
/// How far under a dense well's top its one-line editor starts.
const DENSE_EDIT_DROP: f32 = 3.;
/// A character's advance in the fixed-width face, in ems.
const MONO_ADVANCE: f32 = 0.602;
/// The most lines a multi-line field grows to before it scrolls.
const MULTILINE_MOST: usize = 6;
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TextKind {
    Primary,
    Multiline,
    DenseText,
    DenseNumber,
    /// A form's text field (Settings), shown at all times.
    Form,
    /// A form's number field: as `Form`; it may carry a stepper.
    FormNumber,
    /// On-canvas text: the host draws text, caret and selection while this
    /// editor owns typing. Drawn as an invisible strip (no well).
    Canvas,
    /// A message composer: Return submits, Shift-Return starts a new line.
    Composer,
}
impl TextKind {
    fn dense(self) -> bool {
        matches!(self, TextKind::DenseText | TextKind::DenseNumber)
    }
    fn number(self) -> bool {
        matches!(self, TextKind::DenseNumber | TextKind::FormNumber)
    }
    /// Text can break across lines (and is painted wrapped).
    fn wrapped(self) -> bool {
        matches!(self, TextKind::Multiline | TextKind::Composer | TextKind::Canvas)
    }
}
#[derive(Clone, Debug)]
pub enum TextEvent {
    Changed(String),
    Committed(String),
    Cancelled,
    /// Canvas only: the selected UTF-16 range changed.
    Selection { start: usize, end: usize },
    /// An editing chord the host handles.
    Key(&'static str),
    /// Canvas only: the editor lost focus.
    Blurred,
    /// Return in a composer, with the text as typed.
    Submitted(String),
}
/// What the last paint shaped, for IME rects, pointer hit-testing and the
/// caret/selection quads.
#[derive(Default)]
struct LayoutCache {
    layout: RefCell<Option<std::sync::Arc<LineLayout>>>,
    /// Window point of the text's first glyph.
    origin: Cell<Point<Pixels>>,
    line_height: Cell<Pixels>,
    /// Single-line fields scroll horizontally to keep the caret visible.
    scroll: Cell<f32>,
    /// The visible text rect (element bounds minus padding).
    view: Cell<Bounds<Pixels>>,
}
pub struct TextField {
    build: Option<crate::native_control::BuildSnapshot>,
    model: TextModel,
    kind: TextKind,
    /// The committed value the host last heard (or set).
    value: String,
    placeholder: SharedString,
    unit: Option<SharedString>,
    tokens: pm_design::Tokens,
    submitted: Option<String>,
    composer_epoch: Option<u64>,
    composer_optimistic: bool,
    host_value: u64,
    fill: bool,
    bare: bool,
    inline_name: bool,
    code: Option<String>,
    ink: Option<u32>,
    width: Rc<Cell<f32>>,
    focus: FocusHandle,
    editing: bool,
    /// The text when this edit began: cancel restores it.
    original: String,
    escape_cancels: bool,
    /// Code fields keep Tab as a character.
    tab_inserts: bool,
    host_navigation: Cell<bool>,
    stepper: bool,
    paste: Option<Rc<dyn Fn() -> bool>>,
    /// Editing asked for the keyboard; render applies it (begin_editing has
    /// no `Window`).
    focus_pending: bool,
    /// The field was seen with the keyboard: losing it commits (blur).
    had_keyboard: bool,
    /// A press opened it and the keyboard is on its way (`typing`, PM-487).
    awaiting_keyboard: bool,
    /// A mouse drag is selecting from this byte offset.
    drag_anchor: Option<usize>,
    /// Shaped in the last paint, for IME rects and hit-testing.
    laid: Rc<LayoutCache>,
    /// The caret's blink phase.
    caret_shown: Cell<bool>,
    /// The pointer or platform placed the caret this session: a fresh
    /// `begin_editing` must not replace it with a select-all.
    caret_taken: Cell<bool>,
}
impl EventEmitter<TextEvent> for TextField {}
/// The room between a value and its unit: a hairline (`34 px`), none for a
/// ratio, whose unit belongs to the number (`3:1`).
pub fn unit_gap(unit: &str, hair: f32) -> f32 {
    if unit.starts_with(':') { 0. } else { hair }
}
/// A value and its unit as one line of text (`34 px`, `3:1`).
pub fn with_unit(text: &str, unit: &str) -> String {
    if unit_gap(unit, 1.) == 0. { format!("{text}{unit}") } else { format!("{text} {unit}") }
}
/// Whether `window` can host a field (a real Win32 window, not headless).
pub fn available(window: &Window) -> bool {
    matches!(
        HasWindowHandle::window_handle(window).map(|h| h.as_raw()),
        Ok(RawWindowHandle::Win32(_))
    )
}
/// The system's caret blink period (GetCaretBlinkTime), in milliseconds;
/// a hidden caret (0) or headless run uses a steady half second.
fn caret_blink_ms() -> u64 {
    let ms = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCaretBlinkTime() };
    if ms == 0 || ms == u32::MAX {
        500
    } else {
        ms as u64
    }
}
impl TextField {
    pub fn new(
        kind: TextKind,
        _label: &str,
        value: &str,
        tokens: pm_design::Tokens,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            build: None,
            model: TextModel::new(value),
            kind,
            value: value.into(),
            placeholder: SharedString::default(),
            unit: None,
            tokens,
            submitted: None,
            composer_epoch: None,
            composer_optimistic: false,
            host_value: 0,
            fill: false,
            bare: false,
            inline_name: false,
            code: None,
            ink: None,
            width: Rc::default(),
            focus: cx.focus_handle(),
            editing: false,
            original: String::new(),
            escape_cancels: false,
            tab_inserts: false,
            host_navigation: Cell::new(false),
            stepper: false,
            paste: None,
            focus_pending: false,
            had_keyboard: false,
            awaiting_keyboard: false,
            drag_anchor: None,
            laid: Rc::default(),
            caret_shown: Cell::new(true),
            caret_taken: Cell::new(false),
        }
    }
    // ── configuration (mac parity) ─────────────────────────────────────
    fn font_family(&self) -> SharedString {
        match &self.code {
            Some(family) => family.clone().into(),
            None => pm_design::TEXT_FONT.into(),
        }
    }
    /// The lines a multi-line field shows: its text as it wraps in the
    /// field's width, between one and `MULTILINE_MOST` lines.
    fn lines(&self, window: &mut Window) -> f32 {
        let text = self.model.text();
        let size = px(self.tokens.typography.body);
        let room = self.width.get() - 2. * self.text_origin().0;
        let mut lines = 0usize;
        for line in text.split('\n') {
            lines += 1;
            if self.code.is_some() {
                let across = (room / (f32::from(size) * MONO_ADVANCE)).floor().max(1.);
                lines += ((line.chars().count() as f32 / across).ceil() as usize).saturating_sub(1);
            } else if room > 0. && !line.is_empty() {
                let style = window.text_style();
                let font = Font {
                    family: self.font_family().into(),
                    ..style.font()
                };
                let run = TextRun {
                    len: line.len(),
                    font,
                    color: style.color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                    letter_spacing: None,
                };
                let width = window
                    .text_system()
                    .shape_line(line.to_owned().into(), size, &[run])
                    .width;
                lines += (f32::from(width) / room).floor() as usize;
            }
        }
        lines.clamp(1, MULTILINE_MOST) as f32
    }
    pub fn code_editor(&mut self, family: &str) {
        self.set_code(family);
        self.fill = true;
    }
    pub fn set_code(&mut self, family: &str) {
        self.tab_inserts = true;
        self.code = Some(family.into());
    }
    pub fn set_ink(&mut self, ink: Option<u32>) {
        self.ink = ink;
    }
    pub fn set_fill(&mut self, fill: bool) {
        self.fill = fill;
    }
    pub fn set_escape_cancels(&mut self, cancels: bool) {
        self.escape_cancels = cancels;
    }
    pub fn set_bare(&mut self, bare: bool) {
        self.bare = bare;
    }
    pub fn set_inline_name(&mut self, inline: bool) {
        self.inline_name = inline;
    }
    pub fn set_unit(&mut self, unit: Option<SharedString>) {
        self.unit = unit;
    }
    pub fn set_stepper(&mut self, on: bool) {
        self.stepper = on;
    }
    pub fn snapshot_pending(&self) -> bool {
        false
    }
    pub fn set_build_snapshot(
        &mut self,
        build: Option<crate::native_control::BuildSnapshot>,
    ) -> bool {
        let build = build.filter(|b| b.ready.unwrap_or(0.) < 1. && self.kind != TextKind::Canvas);
        if self.build == build {
            return false;
        }
        self.build = build;
        true
    }
    pub fn set_paste_handler(&mut self, handler: Rc<dyn Fn() -> bool>) {
        self.paste = Some(handler);
    }
    pub fn set_placeholder(&mut self, text: &str) {
        if self.placeholder.as_str() != text {
            self.placeholder = text.to_owned().into();
        }
    }
    pub fn keep(&self, _window: &Window) {}
    /// Dialog-owned navigation; other fields retain their existing policy.
    pub fn set_label(&self, _label: &str) {}
    pub fn set_host_navigation(&self, enabled: bool) {
        self.host_navigation.set(enabled);
    }
    // ── state ──────────────────────────────────────────────────────────
    pub fn value(&self) -> &str {
        &self.value
    }
    pub fn is_editing(&self) -> bool {
        self.editing
    }
    /// The text as it stands in the editor, typed but not yet committed.
    pub fn editing_text(&self) -> String {
        self.model.text().to_owned()
    }
    /// Whether the field has the keyboard now, not only asked to take it.
    /// Read at paint time, so it is one frame conservative — as AppKit's
    /// first-responder answer was.
    pub fn has_keyboard(&self) -> bool {
        self.had_keyboard
    }
    // ── editing lifecycle ──────────────────────────────────────────────
    fn begin(&mut self, cx: &mut Context<Self>) {
        if !self.editing {
            self.editing = true;
            self.caret_taken.set(false);
            self.original = self.model.text().to_owned();
            // The caret blinks at the system rate while the field edits.
            let blink = caret_blink_ms();
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(blink))
                        .await;
                    if this
                        .update(cx, |f, cx| {
                            if !f.editing {
                                return false;
                            }
                            f.caret_shown.set(!f.caret_shown.get());
                            cx.notify();
                            true
                        })
                        .unwrap_or(false)
                    {
                        continue;
                    }
                    break;
                }
            })
            .detach();
        }
        self.caret_shown.set(true);
        self.focus_pending = true;
    }
    /// Ends editing. `cancel` restores the original and emits `Cancelled`;
    /// a number field cancels an unparseable commit, as AppKit does.
    /// Returns false when the field was not editing.
    fn finish(&mut self, cancel: bool, cx: &mut Context<Self>) -> bool {
        if !self.editing {
            return false;
        }
        self.editing = false;
        self.had_keyboard = false;
        self.focus_pending = false;
        self.model.unmark();
        let value = self.model.text().to_owned();
        if cancel || (self.kind.number() && !text_model::valid_number(&value)) {
            self.model.set_text(&self.original);
            cx.emit(TextEvent::Cancelled);
        } else {
            self.original = value.clone();
            self.value = value.clone();
            cx.emit(TextEvent::Committed(value));
        }
        cx.notify();
        true
    }
    /// Changed fires on every model edit, as `textDidChange` did.
    fn changed(&mut self, cx: &mut Context<Self>) {
        let value = self.model.text().to_owned();
        if self.kind == TextKind::Composer {
            self.value = value.clone();
        }
        if self.kind == TextKind::Canvas {
            let (anchor, cursor) = self.model.selection_ends();
            cx.emit(TextEvent::Selection {
                start: text_model::utf8_to_utf16(self.model.text(), anchor.min(cursor)),
                end: text_model::utf8_to_utf16(self.model.text(), anchor.max(cursor)),
            });
        }
        cx.emit(TextEvent::Changed(value));
        cx.notify();
    }
    pub fn replace_text(&mut self, value: &str, cx: &mut Context<Self>) {
        if self.model.marked().is_some() {
            return;
        }
        self.model.replace_text(value);
        self.original = value.into();
        self.value = value.into();
        cx.notify();
    }
    pub fn begin_editing(&mut self, cx: &mut Context<Self>) {
        // Already typing in it: asked again (a double-click's second press),
        // it keeps the keyboard.
        if self.had_keyboard {
            return;
        }
        self.begin(cx);
        // Focus arrived programmatically (a scrub row's click, a host focus
        // request): AppKit's field editor selects everything, so typing
        // replaces. A caret the pointer just placed is left alone.
        if !self.caret_taken.get() {
            self.model.select_all();
        }
        self.await_keyboard();
        cx.notify();
    }
    fn await_keyboard(&mut self) {
        if crate::typing::expecting() && !self.had_keyboard {
            self.awaiting_keyboard = true;
        }
    }
    /// Ends editing and gives the keyboard back to the window.
    pub fn blur(&mut self, cx: &mut Context<Self>) {
        self.focus_pending = false;
        self.finish(false, cx);
    }
    /// Focused with all its text selected, so typing replaces it.
    pub fn begin_editing_selecting_all(&mut self, cx: &mut Context<Self>) {
        if !self.had_keyboard {
            self.begin(cx);
        }
        self.model.select_all();
        self.await_keyboard();
        cx.notify();
    }
    /// Select a UTF-16 prefix, leaving a filename extension intact.
    pub fn begin_editing_selecting_to(&mut self, end: usize, cx: &mut Context<Self>) {
        self.begin(cx);
        let end = text_model::utf16_to_utf8(self.model.text(), end);
        self.caret_taken.set(true);
        self.model.set_selection(0, end);
        cx.notify();
    }
    pub fn set_tokens(&mut self, tokens: pm_design::Tokens) {
        self.tokens = tokens;
    }
    /// The newest host replacement this field took.
    pub fn set_value_from_host(&mut self, value: &str, revision: u64, cx: &mut Context<Self>) {
        if revision > self.host_value {
            self.host_value = revision;
            if self.editing && self.model.text() != value {
                self.replace_text(value, cx);
                return;
            }
        }
        self.set_value(value, cx);
    }
    fn text_origin(&self) -> (f32, f32) {
        if self.kind == TextKind::Composer {
            COMPOSER_TEXT_ORIGIN
        } else {
            MULTILINE_TEXT_ORIGIN
        }
    }
    /// Desired height for a composer field, growing with wrapped lines up
    /// to `max_lines` before scrolling internally.
    pub fn composer_height_capped(&self, window: &mut Window, max_lines: f32) -> f32 {
        let lines = self
            .lines(window)
            .max(self.value.lines().count() as f32)
            .max(1.)
            .min(max_lines);
        let line = self.tokens.typography.body * COMPOSER_LEADING;
        (lines * line + 2. * COMPOSER_TEXT_ORIGIN.1).max(self.tokens.metrics.hit)
    }
    pub fn composer_height(&self, window: &mut Window) -> f32 {
        self.composer_height_capped(window, self.tokens.metrics.composer_max_lines)
    }
    /// Send and Return sample the same editor. Marked input belongs to the
    /// input method until the person commits it.
    pub fn composer_submission(&mut self) -> Option<String> {
        if self.model.marked().is_some() {
            return None;
        }
        let text = self.model.text().to_owned();
        self.submitted = Some(text.clone());
        Some(text)
    }
    pub fn composer_epoch(&self) -> Option<u64> {
        self.composer_epoch
    }
    pub fn set_composer_value(
        &mut self,
        value: &str,
        epoch: u64,
        sending: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let previous = self.composer_epoch.replace(epoch);
        if let Some(sending) = sending {
            if !self.composer_optimistic
                && self.model.marked().is_none()
                && self.model.text() == sending
            {
                self.composer_optimistic = true;
                self.replace_text(value, cx);
            }
            return;
        }
        if std::mem::take(&mut self.composer_optimistic) {
            self.submitted = None;
            if self.model.marked().is_none() {
                let editing = self.model.text().to_owned();
                if editing.is_empty() {
                    self.replace_text(value, cx);
                } else {
                    cx.emit(TextEvent::Changed(editing));
                }
            }
            return;
        }
        if !self.editing {
            if self.value != value {
                self.model.set_text(value);
                self.value = value.into();
                cx.notify();
            }
            self.submitted = None;
            return;
        }
        if !previous.is_some_and(|previous| previous < epoch) {
            return;
        }
        let editing = self.model.text().to_owned();
        let Some(sent) = self.submitted.take() else {
            if editing.is_empty() && !value.is_empty() && self.model.marked().is_none() {
                self.replace_text(value, cx);
            }
            return;
        };
        if editing == sent && self.model.marked().is_none() {
            self.replace_text(value, cx);
        } else if self.model.marked().is_none() {
            let draft = if value.is_empty() {
                editing.strip_prefix(&sent).unwrap_or(&editing).to_owned()
            } else {
                editing
            };
            self.replace_text(&draft, cx);
            cx.emit(TextEvent::Changed(draft));
        }
    }
    pub fn set_value(&mut self, value: &str, cx: &mut Context<Self>) {
        // A sent message leaves the composer once the model has taken it,
        // unless the person already typed on.
        if value.is_empty()
            && let Some(sent) = self.submitted.take()
            && self.model.text() == sent
        {
            self.model.set_text("");
            self.value.clear();
            cx.notify();
            return;
        }
        self.model.set_text(value);
        if !self.editing {
            self.value = value.into();
            cx.notify();
        }
    }
    // ── keys ───────────────────────────────────────────────────────────
    /// The field consumed `event` while editing. Mirrors the AppKit
    /// `doCommandBySelector:` table in gpui_macos' native_text.
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editing {
            return;
        }
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let (ctrl, shift, alt) = (mods.control, mods.shift, mods.alt);
        // The input method owns Escape/Return while it has marked text.
        let marked = self.model.marked().is_some();
        let done = |_this: &mut Self, cx: &mut Context<Self>| {
            cx.stop_propagation();
            cx.notify();
        };
        if ctrl {
            match key {
                "a" => {
                    self.model.select_all();
                    done(self, cx);
                }
                "c" => {
                    let s = self.model.selection();
                    if s.start != s.end {
                        cx.write_to_clipboard(ClipboardItem::new_string(
                            self.model.text()[s].to_owned(),
                        ));
                    }
                    done(self, cx);
                }
                "x" => {
                    let s = self.model.selection();
                    if s.start != s.end {
                        cx.write_to_clipboard(ClipboardItem::new_string(
                            self.model.text()[s.clone()].to_owned(),
                        ));
                        self.model.replace(s, "");
                        self.changed(cx);
                    }
                    done(self, cx);
                }
                "v" => {
                    let claimed = self.paste.as_ref().is_some_and(|p| p());
                    if !claimed
                        && let Some(text) =
                            cx.read_from_clipboard().and_then(|i| i.text())
                    {
                        self.model.insert(&text);
                        self.changed(cx);
                    }
                    done(self, cx);
                }
                "z" if shift => {
                    self.model.redo();
                    self.changed(cx);
                    done(self, cx);
                }
                "z" | "y" => {
                    self.model.undo();
                    self.changed(cx);
                    done(self, cx);
                }
                // Canvas chords the host answers (native_text::chord).
                _ if self.kind == TextKind::Canvas => {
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
                        _ => "",
                    };
                    if !name.is_empty() {
                        cx.emit(TextEvent::Key(name));
                    }
                    done(self, cx);
                }
                _ => {}
            }
            return;
        }
        match key {
            "escape" if !marked => match self.kind {
                TextKind::Canvas => {
                    cx.emit(TextEvent::Key("commit"));
                    done(self, cx);
                }
                TextKind::Composer => {
                    cx.emit(TextEvent::Key("escape"));
                    done(self, cx);
                }
                _ if self.kind.dense() || self.escape_cancels => {
                    self.finish(true, cx);
                    window.blur(cx);
                    done(self, cx);
                }
                _ => {}
            },
            "enter" if !marked => {
                match self.kind {
                    TextKind::Composer => {
                        if event.is_held {
                            done(self, cx);
                            return;
                        }
                        if shift || alt {
                            self.model.insert("\n");
                            self.changed(cx);
                        } else {
                            cx.emit(TextEvent::Submitted(self.model.text().to_owned()));
                        }
                    }
                    TextKind::Multiline | TextKind::Canvas => {
                        if self.host_navigation.get() {
                            cx.emit(TextEvent::Submitted(self.model.text().to_owned()));
                        } else {
                            self.model.insert("\n");
                            self.changed(cx);
                        }
                    }
                    _ if self.host_navigation.get() => {
                        cx.emit(TextEvent::Submitted(self.model.text().to_owned()));
                    }
                    _ => {
                        self.finish(false, cx);
                        window.blur(cx);
                    }
                }
                // A sheet's Return reaches its default button through the
                // window's `sheet::key`, so the field only ends editing and
                // lets the key continue (as AppKit's field editor does).
                if crate::any_host()
                    .is_some_and(|h| h.borrow().sheet.borrow().is_some())
                {
                    cx.notify();
                } else {
                    done(self, cx);
                }
            }
            "tab" | "backtab" => match self.kind {
                _ if self.tab_inserts => {
                    self.model.insert("\t");
                    self.changed(cx);
                    done(self, cx);
                }
                TextKind::Canvas => done(self, cx), // never leaves, never types
                TextKind::Multiline | TextKind::Composer => {
                    if self.host_navigation.get() {
                        cx.emit(TextEvent::Key(if key == "tab" { "tab" } else { "backtab" }));
                    } else {
                        self.finish(false, cx);
                        window.blur(cx);
                        cx.emit(TextEvent::Key(if key == "tab" { "tab" } else { "backtab" }));
                    }
                    done(self, cx);
                }
                _ => {
                    self.finish(false, cx);
                    window.blur(cx);
                    if self.host_navigation.get() {
                        cx.emit(TextEvent::Key(if key == "tab" { "tab" } else { "backtab" }));
                    }
                    done(self, cx);
                }
            },
            "up" | "down" if self.kind.number() => {
                cx.emit(TextEvent::Key(if shift {
                    if key == "up" { "shiftUp" } else { "shiftDown" }
                } else if key == "up" {
                    "up"
                } else {
                    "down"
                }));
                done(self, cx);
            }
            "up" | "down" if self.kind == TextKind::Canvas => {
                cx.emit(TextEvent::Key(if shift {
                    if key == "up" { "shiftUp" } else { "shiftDown" }
                } else if key == "up" {
                    "up"
                } else {
                    "down"
                }));
                done(self, cx);
            }
            "up" | "down" if self.kind.wrapped() => {
                self.model.move_line(key == "down", shift);
                done(self, cx);
            }
            "left" => {
                self.model.move_left(ctrl, shift);
                done(self, cx);
            }
            "right" => {
                self.model.move_right(ctrl, shift);
                done(self, cx);
            }
            "home" => {
                self.model.move_home(shift);
                done(self, cx);
            }
            "end" => {
                self.model.move_end(shift);
                done(self, cx);
            }
            "backspace" => {
                if self.kind == TextKind::Composer
                    && self.model.text().is_empty()
                    && !event.is_held
                {
                    // Holding Backspace must not arm and delete in one press.
                    cx.emit(TextEvent::Key("backspace"));
                } else {
                    self.model.delete_backward(ctrl);
                    self.changed(cx);
                }
                done(self, cx);
            }
            "delete" => {
                self.model.delete_forward(ctrl);
                self.changed(cx);
                done(self, cx);
            }
            _ => {
                // A printable key is typed through the input handler
                // (replace_text_in_range); consume it here so no shortcut
                // also hears it.
                if event.keystroke.key_char.is_some() {
                    done(self, cx);
                }
            }
        }
    }
    /// The pointer placed the caret; `click_count` picks grapheme, word or
    /// line (mac: double-click word, triple-click paragraph/all).
    fn press(&mut self, position: Point<Pixels>, click_count: usize, cx: &mut Context<Self>) {
        let index = self.point_index(position);
        self.caret_taken.set(true);
        match click_count {
            2 => {
                let range = self
                    .laid
                    .layout
                    .borrow()
                    .as_ref()
                    .map(|l| {
                        l.platform_layout.selection_from_pixel_point(
                            position - self.laid.origin.get(),
                            self.laid.line_height.get(),
                            TextSelectionKind::Word,
                        )
                    })
                    .unwrap_or(0..self.model.text().len());
                self.model.set_selection(range.start, range.end);
            }
            3.. => self.model.select_all(),
            _ => {
                self.model.set_cursor(index);
                self.drag_anchor = Some(index);
            }
        }
        cx.notify();
    }
    fn drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if let Some(anchor) = self.drag_anchor {
            self.model
                .set_selection(anchor, self.point_index(position));
            cx.notify();
        }
    }
    /// Byte index under a window point, from the last paint's layout.
    fn point_index(&self, position: Point<Pixels>) -> usize {
        let borrowed = self.laid.layout.borrow();
        let Some(layout) = borrowed.as_ref() else {
            return self.model.text().len();
        };
        let local = position - self.laid.origin.get();
        match layout
            .platform_layout
            .byte_index_from_pixel_point(local, self.laid.line_height.get())
        {
            Ok(i) | Err(i) => i,
        }
    }
}
// ── GPUI input (IME, clipboard, platform text queries) ──────────────────
impl EntityInputHandler for TextField {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let text = self.model.text();
        let start = text_model::utf16_to_utf8(text, range_utf16.start);
        let end = text_model::utf16_to_utf8(text, range_utf16.end);
        *adjusted_range = Some(
            text_model::utf8_to_utf16(text, start)..text_model::utf8_to_utf16(text, end),
        );
        Some(text[start..end].to_owned())
    }
    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let text = self.model.text();
        let (anchor, cursor) = self.model.selection_ends();
        Some(UTF16Selection {
            range: text_model::utf8_to_utf16(text, anchor)..text_model::utf8_to_utf16(text, cursor),
            reversed: cursor < anchor,
        })
    }
    fn marked_text_range(&self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<Range<usize>> {
        let text = self.model.text();
        self.model
            .marked()
            .map(|r| text_model::utf8_to_utf16(text, r.start)..text_model::utf8_to_utf16(text, r.end))
    }
    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.model.unmark();
        self.changed(cx);
    }
    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Single-line fields never take a newline (an IME that ends its
        // composition with Return sends one).
        let text = if self.kind.wrapped() {
            text.to_owned()
        } else {
            text.replace(['\r', '\n'], "")
        };
        match range_utf16 {
            None => self.model.insert(&text),
            Some(range) => {
                let t = self.model.text();
                let start = text_model::utf16_to_utf8(t, range.start);
                let end = text_model::utf16_to_utf8(t, range.end);
                self.model.replace(start..end, &text);
            }
        }
        self.changed(cx);
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(range) = range_utf16 {
            let t = self.model.text();
            let start = text_model::utf16_to_utf8(t, range.start);
            let end = text_model::utf16_to_utf8(t, range.end);
            self.model.replace(start..end, new_text);
            // `replace` clears the mark; re-mark what the IME just put in.
            if !new_text.is_empty() {
                self.model.set_marked(new_text);
            }
        } else {
            self.model.set_marked(new_text);
        }
        self.changed(cx);
    }
    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.laid.layout.borrow().clone()?;
        let text = self.model.text();
        let start = text_model::utf16_to_utf8(text, range_utf16.start);
        let end = text_model::utf16_to_utf8(text, range_utf16.end);
        let origin = self.laid.origin.get();
        let mut union: Option<Bounds<Pixels>> = None;
        for b in layout
            .platform_layout
            .selection_bounds(start..end, self.laid.line_height.get())
        {
            let b = Bounds::new(b.origin + origin, b.size).intersect(&element_bounds);
            union = Some(union.map_or(b, |u: Bounds<Pixels>| u.union(&b)));
        }
        union
    }
    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(text_model::utf8_to_utf16(
            self.model.text(),
            self.point_index(point),
        ))
    }
    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.model.text();
        self.caret_taken.set(true);
        self.model.set_selection(
            text_model::utf16_to_utf8(text, range_utf16.start),
            text_model::utf16_to_utf8(text, range_utf16.end),
        );
        cx.notify();
    }
    fn text_length_utf16(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<usize> {
        Some(text_model::utf8_to_utf16(self.model.text(), self.model.text().len()))
    }
    fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        self.editing
    }
}
impl Focusable for TextField {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The keyboard a press asked for: apply it this frame.
        if self.focus_pending {
            window.focus(&self.focus, cx);
            self.focus_pending = false;
            self.had_keyboard = self.focus.is_focused(window);
        }
        let focused = self.focus.is_focused(window);
        if self.editing && focused && !self.had_keyboard {
            self.had_keyboard = true;
        }
        // Held keys (PM-402) land once the field really has the keyboard.
        if self.awaiting_keyboard {
            if focused {
                self.awaiting_keyboard = false;
                crate::typing::field_ready();
                // Keys held for this field before it had the keyboard
                // (PM-402) replay through the same path as live keys.
                for keystroke in crate::typing::take_held() {
                    self.key_down(
                        &KeyDownEvent {
                            keystroke,
                            is_held: false,
                            prefer_character_input: false,
                        },
                        window,
                        cx,
                    );
                }
            } else if crate::typing::expecting() {
                window.request_animation_frame();
            } else {
                self.awaiting_keyboard = false;
            }
        }
        // A `type:` review action's text goes to the field with the keyboard.
        // Inserted after this render: firing `Changed` here would re-enter a
        // view that is mid-render (`field:` actions update their host).
        let canvas_late = cx.entity();
        let typed = if self.editing && focused {
            crate::typing::take_typed()
        } else {
            String::new()
        };
        if !typed.is_empty() {
            // Spawned, not deferred: `defer` still runs inside the window
            // update that holds this view's lease, and `Changed` actions
            // update their host view.
            cx.spawn(async move |_, cx| {
                let _ = canvas_late.update(cx, |f, cx| {
                    for ch in typed.chars() {
                        f.model.insert(&ch.to_string());
                    }
                    f.changed(cx);
                });
            })
            .detach();
        }
        // Focus left while editing: the edit commits, as AppKit's endEditing.
        if self.editing && self.had_keyboard && !focused {
            if self.kind == TextKind::Canvas {
                self.editing = false;
                self.had_keyboard = false;
                cx.emit(TextEvent::Blurred);
            } else {
                self.finish(false, cx);
            }
        }
        // A canvas field edits only while armed; a blur of the whole field is
        // the session ending it (its host ends it through `blur`).
        let editing = self.editing && self.build.is_none() && focused;
        let build = self.build;
        let multiline = (self.kind == TextKind::Multiline && !self.fill && !self.bare)
            .then(|| self.lines(window));
        let composer = (self.kind == TextKind::Composer && !self.fill).then(|| self.lines(window));
        let seen = self.width.clone();
        let entity = cx.entity().downgrade();
        let dense = self.kind.dense();
        let (t, bare) = (&self.tokens, self.bare);
        let single = !self.kind.wrapped() && !self.fill;
        let ring = BoxShadow {
            color: crate::kit::ink(t.colors.focus, 1.).into(),
            offset: point(px(0.), px(0.)),
            blur_radius: px(0.),
            spread_radius: px(t.metrics.border),
            inset: true,
        };
        // Editing state for the paint closure.
        let laid = self.laid.clone();
        let editing_now = editing;
        let (anchor, cursor) = self.model.selection_ends();
        let marked = self.model.marked();
        let text = self.model.text().to_owned();
        let family = self.font_family();
        let focus = self.focus.clone();
        let canvas_entity = cx.entity();
        div()
            .id("native-text")
            .filter(crate::native_control::reveal_paint(build).0)
            .opacity(crate::native_control::reveal_paint(build).1)
            .relative()
            .w_full()
            .when(self.fill, |d| d.h_full())
            .when(!self.fill, |d| {
                d.h(px(if self.kind == TextKind::Composer {
                    self.composer_height(window)
                } else if self.inline_name {
                    f32::from(window.line_height())
                } else if bare {
                    (self.tokens.typography.body * 1.35).ceil()
                } else if let Some(lines) = multiline {
                    (lines * (self.tokens.typography.body * MULTILINE_LEADING).ceil()
                        + 2. * MULTILINE_TEXT_ORIGIN.1)
                        .max(self.tokens.metrics.field)
                } else {
                    self.tokens.metrics.field
                }))
            })
            .pl(px(if bare { 0. } else { self.tokens.metrics.gap }))
            .pr(px(if bare {
                0.
            } else if self.unit.is_some() {
                self.tokens.space.xs
            } else {
                self.tokens.metrics.gap
            }))
            .when(!bare && self.kind != TextKind::Canvas, |d| {
                d.rounded(px(if single {
                    t.metrics.inner_radius
                } else {
                    t.metrics.control_radius
                }))
                .bg(crate::kit::ink(t.colors.text, t.translucency.hover))
                .when(!editing, |d| {
                    let over = crate::kit::ink(t.colors.text, t.translucency.selected);
                    d.hover_style(move |s| s.bg(over))
                })
                .when(editing, |d| d.shadow(vec![ring]))
            })
            .text_color(rgb(self.ink.unwrap_or(self.tokens.colors.text)))
            .text_size(px(self.tokens.typography.body))
            .font_family(family.clone())
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    if this.build.is_some() {
                        return;
                    }
                    if !this.editing {
                        this.begin(cx);
                        if !this.had_keyboard {
                            crate::typing::expect();
                            this.awaiting_keyboard = true;
                        }
                    }
                    this.press(event.position, event.click_count, cx);
                    window.focus(&this.focus, cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    this.drag(event.position, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.drag_anchor = None;
                    cx.notify();
                }),
            )
            .flex()
            .items_center()
            .when(dense && !editing && self.value.is_empty(), |d| {
                d.text_color(rgb(self.tokens.colors.muted))
                    .child(self.placeholder.clone())
            })
            .when(
                self.kind.wrapped()
                    && !self.placeholder.is_empty()
                    && self.model.text().is_empty(),
                |d| {
                    let (left, top) = self.text_origin();
                    let composer = self.kind == TextKind::Composer;
                    d.child(
                        div()
                            .absolute()
                            .left(px(left))
                            .top(px(top))
                            .when(composer, |d| {
                                d.line_height(px(self.tokens.typography.body * COMPOSER_LEADING))
                            })
                            .text_color(rgb(if composer {
                                self.tokens.colors.faint
                            } else {
                                self.tokens.colors.muted
                            }))
                            .child(self.placeholder.clone()),
                    )
                },
            )
            .when(!editing && !self.value.is_empty() && self.kind != TextKind::Canvas, |d| {
                d.overflow_hidden()
                    .child(
                        div()
                            .min_w(px(0.))
                            .when(single, |d| d.truncate())
                            .child(self.value.clone()),
                    )
                    .children(self.unit.clone().map(|unit| {
                        div()
                            .flex_none()
                            .ml(px(self.tokens.space.hair))
                            .text_color(rgb(self.tokens.colors.muted))
                            .child(unit)
                    }))
            })
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        let width = f32::from(bounds.size.width);
                        if (multiline.is_some() || composer.is_some())
                            && (seen.replace(width) - width).abs() > 0.5
                        {
                            let _ = entity.update(cx, |_, cx| cx.notify());
                        }
                        // Canvas text input: invisible — its text and caret
                        // are drawn by the host from the engine's layout.
                        if matches!(canvas_entity.read(cx).kind, TextKind::Canvas) {
                            window.handle_input(
                                &focus,
                                ElementInputHandler::new(bounds, canvas_entity.clone()),
                                cx,
                            );
                            return;
                        }
                        if !editing_now {
                            return;
                        }
                        let field = canvas_entity.read(cx);
                        // `shaped.paint` needs `cx` mutably; take every
                        // field value the rest of the paint uses up front.
                        let caret_shown = field.caret_shown.clone();
                        let t = &field.tokens;
                        let font_px = px(t.typography.body);
                        let dense = field.kind.dense();
                        let wrapped = field.kind.wrapped();
                        let (pad_x, pad_y) = field.text_origin();
                        // Text origin: wrapped fields start at their inset;
                        // single lines centre under the well top.
                        let line_height = px(if field.kind == TextKind::Composer {
                            t.typography.body * COMPOSER_LEADING
                        } else if wrapped {
                            t.typography.body * MULTILINE_LEADING
                        } else {
                            f32::from(window.line_height())
                        });
                        let mut origin = bounds.origin;
                        if wrapped {
                            origin += point(px(pad_x), px(pad_y));
                        } else if dense {
                            origin.y += px(DENSE_EDIT_DROP);
                        } else {
                            origin.y += px((f32::from(bounds.size.height)
                                - f32::from(line_height))
                                .max(0.)
                                / 2.);
                            origin.x += px(pad_x);
                        }
                        let view_w = bounds.size.width - px(pad_x);
                        let wrap_width = wrapped.then_some(view_w);
                        // Runs: base ink, selection background, marked
                        // underline — one TextRun per styled span.
                        let selection = anchor.min(cursor)..anchor.max(cursor);
                        let ink = rgb(field.ink.unwrap_or(t.colors.text));
                        let mut runs = Vec::new();
                        let mut spans: Vec<(usize, bool, bool)> = vec![(0, false, false)];
                        let mut edges = std::collections::BTreeSet::from([0, text.len()]);
                        if selection.start != selection.end {
                            edges.extend([selection.start, selection.end]);
                        }
                        if let Some(m) = &marked {
                            edges.extend([m.start, m.end]);
                        }
                        let edges: Vec<usize> = edges.into_iter().collect();
                        let wash = rgba((t.colors.accent << 8) | 0x4D);
                        for w in edges.windows(2) {
                            let (a, b) = (w[0], w[1]);
                            if b <= a {
                                continue;
                            }
                            let sel = a >= selection.start && b <= selection.end;
                            let mark = marked
                                .as_ref()
                                .is_some_and(|m| a >= m.start && b <= m.end);
                            spans.clear();
                            spans.push((b - a, sel, mark));
                            let style = window.text_style();
                            runs.push(TextRun {
                                len: b - a,
                                font: Font {
                                    family: family.clone(),
                                    ..style.font()
                                },
                                color: rgb_to_hsla(ink),
                                background_color: sel.then_some(rgb_to_hsla(wash)),
                                underline: mark.then_some(UnderlineStyle {
                                    thickness: px(1.),
                                    color: Some(rgb_to_hsla(ink)),
                                    wavy: false,
                                }),
                                strikethrough: None,
                                letter_spacing: None,
                            });
                        }
                        if text.is_empty() {
                            let style = window.text_style();
                            runs.push(TextRun {
                                len: 0,
                                font: Font {
                                    family: family.clone(),
                                    ..style.font()
                                },
                                color: rgb_to_hsla(ink),
                                background_color: None,
                                underline: None,
                                strikethrough: None,
                                letter_spacing: None,
                            });
                        }
                        let shaped = window.text_system().shape_text(
                            text.clone(),
                            font_px,
                            &runs,
                            wrap_width,
                            None,
                        );
                        let Ok(shaped) = shaped else { return };
                        let layout = shaped.layout.clone();
                        // Keep a single-line field's caret in view.
                        if !wrapped {
                            let caret_x = layout
                                .platform_layout
                                .caret_bounds(
                                    CaretPosition::attached_to_next_cluster(cursor),
                                    line_height,
                                )
                                .map(|b| f32::from(b.origin.x))
                                .unwrap_or(0.);
                            let mut scroll = laid.scroll.get();
                            let room = f32::from(view_w).max(1.);
                            if caret_x - scroll > room - 4. {
                                scroll = caret_x - room + 4.;
                            }
                            if caret_x - scroll < 0. {
                                scroll = caret_x;
                            }
                            laid.scroll.set(scroll.max(0.));
                            origin.x -= px(laid.scroll.get());
                        }
                        laid.origin.set(origin);
                        laid.line_height.set(line_height);
                        *laid.layout.borrow_mut() = Some(layout.clone());
                        laid.view.set(bounds);
                        let text_bounds = Bounds::new(
                            origin,
                            size(
                                layout.width.max(px(1.)),
                                line_height * layout.visual_lines.len().max(1) as f32,
                            ),
                        );
                        let _ = shaped.paint(
                            origin,
                            line_height,
                            TextAlign::Left,
                            Some(Bounds::new(origin, size(view_w, text_bounds.size.height))),
                            window,
                            cx,
                        );
                        // Caret; a timer task flips `caret_shown` at the
                        // system blink rate while the field edits.
                        let blink_on = caret_shown.get();
                        if anchor == cursor && blink_on
                            && let Some(mut caret) = layout.platform_layout.caret_bounds(
                                CaretPosition::attached_to_next_cluster(cursor),
                                line_height,
                            )
                        {
                            caret.origin += origin;
                            caret.size.width = px(1.);
                            window.paint_quad(
                                PaintQuad::new(caret).background(ink),
                            );
                        }
                        window.handle_input(
                            &focus,
                            ElementInputHandler::new(bounds, canvas_entity.clone()),
                            cx,
                        );
                    },
                )
                .absolute()
                .inset_0(),
            )
            .into_any_element()
    }
}


#[cfg(test)]
mod tests {
    use gpui::AppContext;
    use pm_design::{Accessibility, Scheme, Tokens};

    /// A scrub row's click opens the field programmatically: AppKit's field
    /// editor selects everything, so typing replaces the value.
    #[gpui::test]
    fn programmatic_begin_editing_selects_all(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            super::TextField::new(
                super::TextKind::FormNumber,
                "v",
                "640",
                Tokens::new(Scheme::Dark, Accessibility::default()),
                window,
                cx,
            )
        });
        view.update(cx, |f, cx| f.begin_editing(cx));
        view.read_with(cx, |f, _| {
            assert_eq!(f.model.selection(), 0..3);
        });
        view.update(cx, |f, cx| {
            f.model.insert("720");
            f.changed(cx);
        });
        view.read_with(cx, |f, _| assert_eq!(f.model.text(), "720"));
    }

    /// A caret the pointer already placed survives a host's begin_editing
    /// (the on_focus listener asks again when focus lands).
    #[gpui::test]
    fn pointer_caret_survives_begin_editing(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            super::TextField::new(
                super::TextKind::FormNumber,
                "v",
                "640",
                Tokens::new(Scheme::Dark, Accessibility::default()),
                window,
                cx,
            )
        });
        view.update(cx, |f, cx| {
            f.begin(cx);
            f.caret_taken.set(true);
            f.model.set_cursor(1);
            f.begin_editing(cx);
        });
        view.read_with(cx, |f, _| {
            assert_eq!(f.model.selection(), 1..1);
        });
    }
}
