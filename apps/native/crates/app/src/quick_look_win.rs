//! Windows: no Quick Look panel exists, so Space previews in an in-app
//! card window — the same `Request::View` guest the colour panel uses.
//! It shows the file (images decoded through `image`; anything else gets
//! a name card), and Space, Escape or deactivation closes it, as the Mac
//! panel does.
use gpui::{prelude::*, *};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

thread_local! {
    /// The open preview's view, so `toggle`/`showing` find it.
    static OPEN: RefCell<Option<WeakEntity<Preview>>> = const { RefCell::new(None) };
}

/// One preview: the file list and the decoded current frame.
struct Preview {
    files: Vec<(PathBuf, String)>,
    index: usize,
    /// Decoded once per file: `Err(())` for a non-image (the name card).
    image: Option<Result<Arc<RenderImage>, ()>>,
    focus: FocusHandle,
    /// Ask for the keyboard on the first draw: the guest wrapper takes the
    /// focus it set up in `make`, and Space/arrows belong to the preview.
    focus_pending: bool,
}

impl Preview {
    fn close(&self, window: &mut Window) {
        window.remove_window();
    }
    /// Decode the current file; images become frames, the rest a card.
    fn load(&mut self) {
        let Some((path, _)) = self.files.get(self.index) else {
            self.image = None;
            return;
        };
        self.image = Some(match std::fs::read(path).ok().and_then(|bytes| {
            let format = image::guess_format(&bytes).ok()?;
            let mut decoded = image::load_from_memory_with_format(&bytes, format)
                .ok()?
                .to_rgba8();
            // Windows' image layer takes BGRA bytes.
            for px in decoded.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            Some(Arc::new(RenderImage::new([image::Frame::new(decoded)])))
        }) {
            Some(image) => Ok(image),
            None => Err(()),
        });
    }
    fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match e.keystroke.key.as_str() {
            // Space closes too: Quick Look toggles off on the same key.
            "space" | "escape" => {
                self.close(window);
                true
            }
            "left" | "up" => {
                if self.index > 0 {
                    self.index -= 1;
                    self.load();
                    cx.notify();
                }
                true
            }
            "right" | "down" => {
                if self.index + 1 < self.files.len() {
                    self.index += 1;
                    self.load();
                    cx.notify();
                }
                true
            }
            _ => false,
        }
    }
}

impl Render for Preview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_pending {
            self.focus_pending = false;
            window.focus(&self.focus, cx);
        }
        let t = pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default());
        let c = &t.colors;
        let (_, name) = self.files.get(self.index).cloned().unwrap_or_default();
        let mut root = div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                if this.key(e, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .p(px(t.space.md))
            .bg(rgb(c.floating))
            .rounded(px(t.metrics.popover_radius));
        if self.files.len() > 1 {
            root = root.child(
                div()
                    .w_full()
                    .flex()
                    .justify_center()
                    .pb(px(t.space.sm))
                    .text_size(px(t.typography.label))
                    .text_color(rgb(c.muted))
                    .child(format!("{} — {} of {}", name, self.index + 1, self.files.len())),
            );
        }
        root = root.child(match self.image.clone() {
            // `img()` drops a fresh frame inside a pop-up window; paint the
            // decoded pixels straight, letterboxed into the card.
            Some(Ok(image)) => div()
                .size_full()
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            let img = image.size(0);
                            let (bw, bh) = (
                                f32::from(bounds.size.width),
                                f32::from(bounds.size.height),
                            );
                            let (iw, ih) = (img.width.0 as f32, img.height.0 as f32);
                            if iw <= 0. || ih <= 0. || bw <= 0. || bh <= 0. {
                                return;
                            }
                            let scale = (bw / iw).min(bh / ih).min(1.);
                            let (w, h) = (iw * scale, ih * scale);
                            let target = Bounds::new(
                                bounds.origin
                                    + point(px((bw - w) / 2.), px((bh - h) / 2.)),
                                size(px(w), px(h)),
                            );
                            let _ = window.paint_image(
                                target,
                                target,
                                Corners::all(px(0.)),
                                0.,
                                image.clone(),
                                0,
                                false,
                            );
                        },
                    )
                    .size_full(),
                )
                .into_any_element(),
            _ => div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(t.space.sm))
                .child(pm_shell::symbol::symbol(
                    "doc",
                    48.,
                    pm_shell::symbol::Weight::Medium,
                    c.muted,
                    window,
                ))
                .child(
                    div()
                        .text_size(px(t.typography.body))
                        .text_color(rgb(c.text))
                        .child(name.clone()),
                )
                .into_any_element(),
        });
        root
    }
}

/// Whether a preview is up.
pub fn showing() -> bool {
    OPEN.with(|o| o.borrow().as_ref().and_then(|w| w.upgrade()).is_some())
}
/// Toggle the preview for `files` (path, display name).
pub fn toggle(files: Vec<(PathBuf, String)>) {
    if showing() {
        OPEN.with(|o| *o.borrow_mut() = None);
        if let Some(host) = pm_shell::any_host() {
            pm_shell::popup::request(&host, pm_shell::popup::Request::Dismiss);
        }
        return;
    }
    show_at(files, 0);
}
/// Show the preview scrolled to `initial_index`.
pub fn show_at(files: Vec<(PathBuf, String)>, initial_index: usize) {
    if files.is_empty() {
        return;
    }
    let index = initial_index.min(files.len() - 1);
    let Some(host) = pm_shell::any_host() else {
        return;
    };
    pm_shell::popup::request(
        &host,
        pm_shell::popup::Request::View {
            anchor: None,
            size: (720., 540.),
            fullscreen: false,
            close_on_deactivate: true,
            make: Rc::new(move |window, cx, _slot| {
                let files = files.clone();
                let view = cx.new(|cx| {
                    let focus = cx.focus_handle();
                    let mut preview = Preview {
                        files,
                        index,
                        image: None,
                        focus,
                        focus_pending: true,
                    };
                    preview.load();
                    preview
                });
                // Space (and arrows) reach the preview through its own focus;
                // the guest wrapper only takes Escape.
                let focus = view.read(cx).focus.clone();
                window.focus(&focus, cx);
                OPEN.with(|o| *o.borrow_mut() = Some(view.downgrade()));
                view.into()
            }),
            on_close: Some(Rc::new(|cx| {
                OPEN.with(|o| *o.borrow_mut() = None);
                let _ = cx;
            })),
        },
    );
}
