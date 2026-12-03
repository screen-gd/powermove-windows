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

/// One preview: the file list and the slot's handle to its window.
struct Preview {
    files: Vec<(PathBuf, String)>,
    index: usize,
    /// Decoded once per file: `Err(())` for a non-image (the name card).
    image: Option<Result<Arc<RenderImage>, ()>>,
    slot: pm_shell::popup::GuestSlot,
    focus: FocusHandle,
}

impl Preview {
    fn close(&self, cx: &mut App) {
        if let Some(handle) = self.slot.borrow().as_ref() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }
    /// Decode the current file; images become frames, the rest a card.
    fn load(&mut self) {
        let Some((path, _)) = self.files.get(self.index) else {
            self.image = None;
            return;
        };
        self.image = Some(match std::fs::read(path).ok().and_then(|bytes| {
            let format = image::guess_format(&bytes).ok()?;
            let decoded = image::load_from_memory_with_format(&bytes, format).ok()?.to_rgba8();
            Some(Arc::new(RenderImage::new([image::Frame::new(decoded)])))
        }) {
            Some(image) => Ok(image),
            None => Err(()),
        });
    }
    fn key(&mut self, e: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        match e.keystroke.key.as_str() {
            // Space closes too: Quick Look toggles off on the same key.
            "space" | "escape" => {
                self.close(cx);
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
        let t = pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default());
        let c = &t.colors;
        let (_, name) = self.files.get(self.index).cloned().unwrap_or_default();
        let mut root = div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _w, cx| {
                if this.key(e, cx) {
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
        root.child(match self.image.clone() {
            Some(Ok(image)) => div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .items_center()
                .justify_center()
                .child(img(ImageSource::Render(image)).max_w_full().max_h_full())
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
        })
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
            host.borrow()
                .popup_requests
                .borrow_mut()
                .push(pm_shell::popup::Request::Dismiss);
        }
        return;
    }
    show_at(files, 0);
}
/// Show the preview at the first file.
pub fn show(files: Vec<(PathBuf, String)>) {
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
    host.borrow()
        .popup_requests
        .borrow_mut()
        .push(pm_shell::popup::Request::View {
            anchor: None,
            size: (720., 540.),
            fullscreen: false,
            close_on_deactivate: true,
            make: Rc::new(move |_window, cx, slot| {
                let files = files.clone();
                let view = cx.new(|cx| {
                    let focus = cx.focus_handle();
                    let mut preview = Preview {
                        files,
                        index,
                        image: None,
                        slot,
                        focus,
                    };
                    preview.load();
                    preview
                });
                OPEN.with(|o| *o.borrow_mut() = Some(view.downgrade()));
                view.into()
            }),
            on_close: Some(Rc::new(|cx| {
                OPEN.with(|o| *o.borrow_mut() = None);
                let _ = cx;
            })),
        });
}
