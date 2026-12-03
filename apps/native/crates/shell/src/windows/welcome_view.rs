//! Windows counterpart of `welcome_view.rs`: a simplified GPUI welcome —
//! the same frame, on_action and window helpers, drawn without the AppKit
//! controls and stage imagery the macOS version layers on.
use crate::welcome::{Button, Frame, SignInStage};
use crate::text::{TextEvent, TextField, TextKind};
use gpui::{
    InteractiveElement as _, Subscription,
    AnyElement, App, AppContext as _, Bounds, Context, CursorStyle, Entity, IntoElement, MouseButton,
    MouseDownEvent, ParentElement as _, Render, Styled as _, Window, WindowBounds, WindowHandle,
    WindowKind, WindowOptions, div, point, px, rgb, size,
};
use pm_design::Tokens;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Instant;

pub use crate::kit::spinner;

/// The frame's action handler: the clicked control's id.
pub type OnAction = Rc<dyn Fn(&str, &mut App)>;
/// A surface extension's slot renderer (v4 welcome steps).
pub type ExtensionSlot = Rc<dyn Fn(&str, &Tokens, &mut Window, &mut App) -> Vec<AnyElement>>;

/// The Welcome frame rendered for its window or a host's sheet.
pub struct WelcomeView {
    tokens: Tokens,
    /// The frame on screen; `set_frame` swaps it.
    pub frame: Frame,
    on_action: OnAction,
    extension_slot: Option<ExtensionSlot>,
    /// The sign-in stage's field, per field name (email/code/handle); its
    /// edits are the `field:<name>:<text>` and `key:<name>` actions.
    fields: BTreeMap<&'static str, Entity<TextField>>,
    subs: Vec<Subscription>,
    /// The sign-in `revision` last put into its field.
    revision: u64,
    opened_at: Instant,
}
impl WelcomeView {
    /// A welcome view showing `frame`; control clicks report to `on_action`.
    pub fn new(tokens: Tokens, frame: Frame, on_action: OnAction, _cx: &mut Context<Self>) -> Self {
        Self {
            tokens,
            frame,
            on_action,
            extension_slot: None,
            fields: BTreeMap::new(),
            subs: Vec::new(),
            revision: 0,
            opened_at: Instant::now(),
        }
    }
    /// The extension slot renderer (welcome steps hosting a surface).
    pub fn set_extension_slot(&mut self, render: ExtensionSlot, cx: &mut Context<Self>) {
        self.extension_slot = Some(render);
        cx.notify();
    }
    /// The build snapshot flag (test tooling renders, not animations).
    pub fn set_snapshot(&mut self, _on: bool, _cx: &mut Context<Self>) {}
    /// Keep keyboard focus on the frame's primary field.
    pub fn hold_focus(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
    /// Swap the frame, e.g. a step advancing.
    pub fn set_frame(&mut self, frame: Frame, cx: &mut Context<Self>) {
        self.frame = frame;
        cx.notify();
    }
    /// Seconds since the view opened, for the spinner.
    pub fn time(&self) -> f64 {
        self.opened_at.elapsed().as_secs_f64()
    }
}
impl Render for WelcomeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = &self.tokens;
        let frame = &self.frame;
        let mut column = div()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .size_full()
            .gap_4()
            .p_8()
            .bg(rgb(t.colors.window))
            .text_color(rgb(t.colors.text))
            .child(
                div()
                    .text_xl()
                    .font_weight(gpui::FontWeight::BOLD)
                    .child(frame.title.clone()),
            )
            .child(div().text_sm().child(frame.line.clone()));
        if let Some(error) = &frame.error {
            column = column.child(div().text_sm().text_color(rgb(t.colors.danger)).child(error.clone()));
        }
        // The sign-in stage's field: email, the code it was sent, or the
        // publisher handle to claim.
        if let Some(sign_in) = &frame.sign_in {
            let (name, text) = match sign_in.stage {
                SignInStage::Email => ("email", sign_in.email.clone()),
                SignInStage::Code => ("code", sign_in.code.clone()),
                SignInStage::Handle => ("handle", sign_in.handle.clone()),
                _ => ("", String::new()),
            };
            if !name.is_empty() {
                let tokens = t.clone();
                let value = text.clone();
                let on_action = self.on_action.clone();
                let field = self.fields.entry(name).or_insert_with(|| {
                    let field = cx.new(|cx| {
                        let mut f = TextField::new(
                            TextKind::Form,
                            name,
                            &value,
                            tokens,
                            window,
                            cx,
                        );
                        if name == "code" {
                            // Digits only, six of them; the flow sends once
                            // the sixth lands.
                            f.set_placeholder("123456");
                        } else if name == "handle" {
                            f.set_placeholder("handle");
                        } else {
                            f.set_placeholder("you@example.com");
                        }
                        // First responder: the Mac sheet opens editing its
                        // stage's field.
                        f.begin_editing(cx);
                        f
                    });
                    let id: &'static str = name;
                    let sub = cx.subscribe(
                        &field,
                        move |_, _, event: &TextEvent, cx| match event {
                            TextEvent::Changed(text) => {
                                on_action(&format!("field:{id}:{text}"), cx)
                            }
                            TextEvent::Committed(_) => on_action("key:Enter", cx),
                            TextEvent::Cancelled => on_action("key:Escape", cx),
                            TextEvent::Key("tab") => on_action("key:Tab", cx),
                            _ => {}
                        },
                    );
                    self.subs.push(sub);
                    field
                });
                if self.revision != sign_in.revision {
                    let revision = sign_in.revision;
                    field.update(cx, |f, cx| {
                        f.set_value_from_host(&text, revision, cx)
                    });
                    self.revision = revision;
                }
                column = column.child(div().w(px(300.)).child(field.clone()));
            }
        }
        for button in &frame.buttons {
            column = column.child(self.button(button, t));
        }
        if frame.spinner {
            column = column.child(spinner(self.time(), t));
        }
        column
    }
}
impl WelcomeView {
    fn button(&self, button: &Button, t: &Tokens) -> impl IntoElement {
        let id = button.id.clone();
        let on_action = self.on_action.clone();
        let mut row = div()
            .id(gpui::ElementId::Name(button.id.clone().into()))
            .px_4()
            .py_2()
            .rounded(px(8.))
            .bg(rgb(t.colors.accent))
            .text_color(rgb(t.colors.selected_text))
            .child(button.label.clone());
        if !button.enabled {
            row = row.opacity(0.5);
        } else {
            row = row
                .cursor(CursorStyle::PointingHand)
                .on_mouse_down(MouseButton::Left, move |_e: &MouseDownEvent, _w, cx| {
                    on_action(&id, cx);
                });
        }
        row
    }
}

/// The welcome sheet's content size (points).
pub fn sheet_size() -> (f32, f32) {
    (520., 420.)
}
/// The stage's ground colour panel; a flat dark fill on Windows.
pub fn stage_ground() -> gpui::Div {
    div().size_full().bg(rgb(0x0b0d12))
}
/// The Welcome frame in its own window.
pub fn open_welcome(
    tokens: Tokens,
    frame: Frame,
    on_action: OnAction,
    cx: &mut App,
) -> anyhow::Result<WindowHandle<WelcomeView>> {
    open_welcome_window(tokens, frame, on_action, "Welcome to Powermove", true, cx)
}
/// The Welcome frame in its own window, titled `title`; `quits` keeps the
/// app's quit-on-last-window-closed behaviour (no-op on Windows).
pub fn open_welcome_window(
    tokens: Tokens,
    frame: Frame,
    on_action: OnAction,
    title: &'static str,
    _quits: bool,
    cx: &mut App,
) -> anyhow::Result<WindowHandle<WelcomeView>> {
    let bounds = Bounds::centered(
        None,
        size(
            px(tokens.metrics.welcome_width),
            px(tokens.metrics.welcome_height),
        ),
        cx,
    );
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            kind: WindowKind::Normal,
            ..Default::default()
        },
        |window, cx| cx.new(|cx| WelcomeView::new(tokens, frame, on_action, cx)),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}
