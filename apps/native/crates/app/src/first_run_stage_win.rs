//! Windows first-run Welcome: the macOS stage's film and native-window trick
//! are Mac-only, so Windows presents the same onboarding in one centred GPUI
//! window. The window owns the Welcome view, its close button, and the hand-off
//! into the editor.
use gpui::{
    AppContext, Bounds, TitlebarOptions, WindowBounds, WindowHandle, WindowOptions, px, size,
};
use pm_shell::{
    welcome::{Button, Frame},
    welcome_view::{OnAction, WelcomeView},
};
use std::{cell::Cell, cell::RefCell, rc::Rc};

/// The presented first-run window. Cloning it is cheap; the hand-off flag is
/// shared so repeated completion paths close it only once.
#[derive(Clone)]
pub struct StageWindow {
    window: WindowHandle<WelcomeView>,
    handed_off: Rc<Cell<bool>>,
}
impl StageWindow {
    /// Whether the Welcome window is still open.
    pub fn is_open(&self, cx: &mut gpui::App) -> bool {
        self.window.update(cx, |_, _, _| ()).is_ok()
    }
    /// Bring the Welcome window in front.
    pub fn activate(&self, cx: &mut gpui::App) {
        let _ = self.window.update(cx, |_, window, _| window.activate());
    }
    /// Show the next onboarding frame in the same window.
    pub fn set_frame(&self, frame: Frame, cx: &mut gpui::App) {
        let _ = self
            .window
            .update(cx, |view, _, cx| view.set_frame(frame, cx));
    }
    /// Close the Welcome window shortly after the editor has had a chance to
    /// draw beneath it. Repeated hand-offs are ignored.
    pub fn hand_off(&self, cx: &mut gpui::App) {
        if self.handed_off.replace(true) {
            return;
        }
        let window = self.window;
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(120))
                .await;
            let _ = cx.update(|cx| {
                remove_window_reliably(window.into(), cx);
            });
        })
        .detach();
    }
}

/// Removes `handle`, retrying once after the current update when GPUI still
/// has the window borrowed on its update stack.
fn remove_window_reliably(handle: gpui::AnyWindowHandle, cx: &mut gpui::App) {
    if handle
        .update(cx, |_, window, _| window.remove_window())
        .is_err()
    {
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        });
    }
}

/// The size centred in the primary display's work area (outside the taskbar),
/// falling back to the origin on a headless run.
fn centred_on_primary_work_area(
    size: gpui::Size<gpui::Pixels>,
    cx: &gpui::App,
) -> Bounds<gpui::Pixels> {
    cx.primary_display().map_or_else(
        || Bounds::new(gpui::point(px(0.), px(0.)), size),
        |display| Bounds::centered_at(display.visible_bounds().center(), size),
    )
}

/// Opens the first-run Welcome in its own window. `intro` plays the welcome
/// chime; `quits` decides whether the close button quits the app (the first
/// run) or hands off (the intro replayed).
pub fn open(
    frame: Frame,
    on_action: OnAction,
    intro: bool,
    quits: bool,
    on_sound: Rc<dyn Fn(&str, &mut gpui::App)>,
    cx: &mut gpui::App,
) -> anyhow::Result<StageWindow> {
    let tokens = pm_design::Tokens::new(pm_design::Scheme::Dark, pm_shell::tokens().accessibility);
    let bounds = centred_on_primary_work_area(
        size(
            px(tokens.metrics.welcome_width),
            px(tokens.metrics.welcome_height),
        ),
        cx,
    );
    let handed_off = Rc::new(Cell::new(false));
    let staged = Rc::new(RefCell::new(None::<StageWindow>));
    let closing = staged.clone();
    let view_action = on_action.clone();
    let window = cx.open_window(
        WindowOptions::new()
            .window_bounds(Some(WindowBounds::Windowed(bounds)))
            .titlebar(Some(TitlebarOptions {
                title: Some("Welcome to Powermove".into()),
                appears_transparent: false,
                ..Default::default()
            }))
            .is_resizable(false)
            .is_minimizable(false),
        move |window, cx| {
            let view = cx.new(|cx| {
                let mut view = WelcomeView::new(tokens, frame, view_action, cx);
                view.stage = true;
                view.ground = true;
                view
            });
            view.update(cx, |view, cx| view.hold_focus(window, cx));
            window.on_window_should_close(cx, move |_, cx| {
                if quits {
                    crate::first_run::end_onboarding_hold();
                    cx.quit();
                } else if let Some(stage) = closing.borrow().clone() {
                    // The close itself is already in progress; `hand_off` only
                    // marks the replay finished and its deferred removal is a
                    // no-op against the closing handle.
                    stage.hand_off(cx);
                }
                true
            });
            view
        },
    )?;
    let stage = StageWindow { window, handed_off };
    *staged.borrow_mut() = Some(stage.clone());
    if intro {
        on_sound("chime", cx);
    }
    Ok(stage)
}

/// The intro again (Help › Replay Intro, `--replay-onboarding`): the same
/// window with one Done action, closing into the app rather than quitting it.
pub fn replay(cx: &mut gpui::App) {
    let handle = Rc::new(RefCell::new(None::<StageWindow>));
    let close = handle.clone();
    let on_action: OnAction = Rc::new(move |id, cx| {
        if id == "done"
            && let Some(stage) = close.borrow().clone()
        {
            stage.hand_off(cx);
        }
    });
    let frame = Frame {
        surface: "S107-replay".into(),
        animate: true,
        preview: Some("welcome".into()),
        title: "Welcome to Powermove".into(),
        centred: true,
        buttons: vec![Button::new("done", "Done")],
        default: Some("done".into()),
        ..Frame::default()
    };
    match open(
        frame,
        on_action,
        true,
        false,
        Rc::new(crate::first_run::play_sound),
        cx,
    ) {
        Ok(stage) => *handle.borrow_mut() = Some(stage),
        Err(error) => eprintln!("The Welcome intro could not open: {error:#}"),
    }
}
