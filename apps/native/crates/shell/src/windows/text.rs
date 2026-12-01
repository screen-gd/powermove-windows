//! Windows stand-in for `crate::text` (the AppKit `NSTextView`-backed field):
//! no hosted text control exists yet, so the entity renders nothing, editing
//! never begins and no `TextEvent` is ever emitted.
use gpui::prelude::*;
use gpui::{Context, EventEmitter, Render, SharedString, Window, div};
use std::rc::Rc;

use super::host::pending;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TextKind {
    Primary,
    Multiline,
    DenseText,
    DenseNumber,
    /// A form's text field (Settings): the system's own bordered, rounded
    /// field, shown at all times.
    Form,
    /// A form's number field: as `Form`, the value right-aligned; it may
    /// carry a stepper.
    FormNumber,
    /// On-canvas text: the host draws the text, caret and selection while a
    /// hidden editor owns typing.
    Canvas,
    /// A message composer: Return submits, Shift-Return starts a new line.
    Composer,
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
    /// Canvas only: the editor lost first responder.
    Blurred,
    /// Return in a composer, with the text as typed.
    Submitted(String),
}

/// A hosted native text field — none on Windows yet; renders empty.
pub struct TextField {
    value: String,
    placeholder: SharedString,
    submitted: Option<String>,
    composer_epoch: Option<u64>,
}

impl EventEmitter<TextEvent> for TextField {}

/// Whether hosted text fields exist on this platform.
pub fn available(_window: &Window) -> bool {
    false
}

impl TextField {
    pub fn new(
        _kind: TextKind,
        _label: &str,
        value: &str,
        _tokens: pm_design::Tokens,
        _window: &Window,
        _cx: &mut Context<Self>,
    ) -> Self {
        pending("TextField");
        Self {
            value: value.to_owned(),
            placeholder: SharedString::default(),
            submitted: None,
            composer_epoch: None,
        }
    }
    /// A multiline field's code face and tab-insensitive editing.
    pub fn code_editor(&mut self, _family: &str) {}
    /// `code_editor`, re-applied after the tokens change.
    pub fn set_code(&mut self, family: &str) {
        self.code_editor(family)
    }
    /// The value's ink at rest when it is not the text ink.
    pub fn set_ink(&mut self, _ink: Option<u32>) {}
    /// Take the container's whole height.
    pub fn set_fill(&mut self, _fill: bool) {}
    pub fn set_escape_cancels(&mut self, _cancels: bool) {}
    /// No well of its own (inside a control that draws one).
    pub fn set_bare(&mut self, _bare: bool) {}
    pub fn set_inline_name(&mut self, _inline: bool) {}
    /// Drawn after the value, muted, while not editing.
    pub fn set_unit(&mut self, _unit: Option<SharedString>) {}
    /// A number field's stepper.
    pub fn set_stepper(&mut self, _on: bool) {}
    /// Whether a build snapshot is still owed a paint.
    pub fn snapshot_pending(&self) -> bool {
        false
    }
    /// The staged build snapshot (its texture is `BuildPixels`' when known).
    pub fn set_build_snapshot(
        &mut self,
        _build: Option<crate::native_control::BuildSnapshot>,
    ) -> bool {
        false
    }
    /// A paste the host already answered.
    pub fn set_paste_handler(&mut self, _handler: Rc<dyn Fn() -> bool>) {}
    pub fn set_placeholder(&mut self, text: &str) {
        self.placeholder = SharedString::from(text.to_owned());
    }
    /// Keep the slot alive across a transient detach.
    pub fn keep(&self, _window: &Window) {}
    pub fn set_label(&self, _label: &str) {}
    pub fn set_host_navigation(&self, _enabled: bool) {}
    pub fn value(&self) -> &str {
        &self.value
    }
    pub fn is_editing(&self) -> bool {
        false
    }
    /// The in-progress text (the value while nothing edits).
    pub fn editing_text(&self) -> String {
        self.value.clone()
    }
    /// The host replaced the text (an autocomplete row, a suggestion).
    pub fn replace_text(&mut self, value: &str, cx: &mut Context<Self>) {
        self.value = value.to_owned();
        cx.notify();
    }
    /// Whether a native editor owns the keyboard now.
    pub fn has_keyboard(&self) -> bool {
        false
    }
    pub fn begin_editing(&mut self, _cx: &mut Context<Self>) {
        pending("begin_editing");
    }
    pub fn blur(&mut self, _cx: &mut Context<Self>) {}
    pub fn begin_editing_selecting_all(&mut self, cx: &mut Context<Self>) {
        self.begin_editing(cx);
    }
    pub fn begin_editing_selecting_to(&mut self, _end: usize, cx: &mut Context<Self>) {
        self.begin_editing(cx);
    }
    pub fn set_tokens(&mut self, _tokens: pm_design::Tokens) {}
    /// The newest host replacement this field took.
    pub fn set_value_from_host(&mut self, value: &str, _revision: u64, cx: &mut Context<Self>) {
        self.value = value.to_owned();
        cx.notify();
    }
    /// A composer's laid-out height, capped at `max_lines` rows.
    pub fn composer_height_capped(&self, _window: &mut Window, _max_lines: f32) -> f32 {
        0.
    }
    /// A composer's laid-out height.
    pub fn composer_height(&self, _window: &mut Window) -> f32 {
        0.
    }
    /// A composer's last submitted text, taken once.
    pub fn composer_submission(&mut self) -> Option<String> {
        self.submitted.take()
    }
    /// The epoch a composer was last set with (settled submissions only).
    pub fn composer_epoch(&self) -> Option<u64> {
        self.composer_epoch
    }
    /// The composer carries `value` for `epoch`; `sending` is the in-flight
    /// text, kept out of the field's own typing.
    pub fn set_composer_value(
        &mut self,
        value: &str,
        epoch: u64,
        _sending: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.value = value.to_owned();
        self.composer_epoch = Some(epoch);
        cx.notify();
    }
    pub fn set_value(&mut self, value: &str, cx: &mut Context<Self>) {
        self.value = value.to_owned();
        cx.notify();
    }
}

impl Render for TextField {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
