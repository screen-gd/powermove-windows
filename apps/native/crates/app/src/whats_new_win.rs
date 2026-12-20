//! Windows What's New: the same `WhatsNewContent` the macOS sheet draws,
//! laid out to its recipe — full-bleed hero cover melting into the surface
//! with the version pill floating top-right (or the compact app-tile header
//! when a release has no cover), the grouped highlights card (icon tile,
//! title + subtitle, inset dividers), and the footer with a quiet
//! `Release Notes ↗` and the accent `Continue` (Return or Escape close).
//! Presented as a `Request::View` guest card, the Windows sheet form.
use crate::whats_new::*;
use gpui::{prelude::*, *};
use pm_shell::{
    kit::{self, Button, Kit},
    motion::Motion,
    symbol::{Weight, symbol},
};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

/// A rough text measure for the guest window's height: GPUI wraps with real
/// metrics at paint, so the window errs a little tall (a touch of bottom
/// padding) rather than clipping the footer.
fn wrap_h(text: &str, size: f32, bold: bool, width: f32) -> f32 {
    if text.is_empty() {
        return 0.;
    }
    let cw = size * if bold { 0.56 } else { 0.52 };
    let cpl = (width / cw).floor().max(1.);
    ((text.chars().count() as f32) / cpl).ceil() * (size * 1.35)
}
fn line_w(text: &str, size: f32) -> f32 {
    text.chars().count() as f32 * size * 0.5
}
fn measure_h(content: &WhatsNewContent, t: &pm_design::Tokens, has_image: bool) -> f32 {
    let ts = &t.text_size;
    let card_w = (SHEET_WIDTH - 2. * SIDE_INSET) as f32;
    let copy_w = card_w - 2. * ROW_PAD_X as f32 - ICON_BOX as f32 - ICON_GAP as f32;
    let y;
    if has_image {
        let text_w = card_w - 2. * TITLE_INSET as f32;
        let kicker_h = ts.xs * 1.35;
        let title_h = wrap_h(&content.title, ts.x2l - 1., true, text_w);
        let summary_h = wrap_h(&content.summary, ts.sm, false, text_w);
        y = (HERO_HEIGHT - HERO_OVERLAP) as f32 + kicker_h + 4. + title_h + 6. + summary_h + 14.;
    } else {
        let badge_w = line_w(&content.version_badge, ts.xs) + 16.;
        let text_w = card_w - 2. * TITLE_INSET as f32 - APP_TILE as f32 - 10. - badge_w - 12.;
        let title_h = wrap_h(&content.title, ts.xl - 1., true, text_w);
        let summary_h = wrap_h(&content.summary, ts.xs, false, text_w);
        let head_h = (APP_TILE as f32).max(title_h + 2. + summary_h);
        y = 22. + head_h + 14.;
    }
    let card_h: f32 = content
        .highlights
        .iter()
        .map(|item| {
            let th = wrap_h(&item.title, ts.sm, true, copy_w);
            let sh = if item.subtitle.is_empty() {
                0.
            } else {
                wrap_h(&item.subtitle, ts.xs, false, copy_w)
            };
            let copy_h = th + if sh > 0. { 2. + sh } else { 0. };
            (copy_h.max(ICON_BOX as f32) + 2. * ROW_PAD_Y as f32).ceil()
        })
        .sum();
    let footer_y = y + card_h + 16.;
    // +16 pt of slack: the estimate's wrap is rougher than the real text's.
    (footer_y + FOOTER_HEIGHT as f32 + SIDE_INSET as f32).ceil() + 16.
}

struct WhatsNew {
    content: WhatsNewContent,
    tokens: pm_design::Tokens,
    cover: Option<Arc<RenderImage>>,
    focus: FocusHandle,
    focus_pending: bool,
    motion: Motion<u64>,
}

impl WhatsNew {
    fn motion(&mut self) -> &mut Motion<u64> {
        &mut self.motion
    }
    fn close(&self, window: &mut Window) {
        window.remove_window();
    }
}

impl Render for WhatsNew {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_pending {
            self.focus_pending = false;
            window.focus(&self.focus, cx);
        }
        let t = &self.tokens;
        let c = &t.colors;
        let ts = &t.text_size;
        let ink = pm_design::Ink::new();
        let dark = t.scheme == pm_design::Scheme::Dark;
        let kit = Kit::new::<WhatsNew>(t, &self.motion, WhatsNew::motion, window, cx);
        let content = &self.content;
        let card_w = (SHEET_WIDTH - 2. * SIDE_INSET) as f32;
        let copy_x = (ROW_PAD_X + ICON_BOX + ICON_GAP) as f32;

        // Header: hero cover with the melting gradient, or the compact tile.
        let header = if let Some(cover) = &self.cover {
            let dark_c = pm_design::Colors::of(pm_design::Scheme::Dark);
            let hero = cover.clone();
            div()
                .relative()
                .h(px(HERO_HEIGHT as f32))
                .w_full()
                // `img()` drops a fresh frame inside a pop-up window; paint
                // the cover like the quick-look card does (canvas +
                // `paint_image`, object-fit cover).
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            let img = hero.size(0);
                            let (bw, bh) = (
                                f32::from(bounds.size.width),
                                f32::from(bounds.size.height),
                            );
                            let (iw, ih) = (img.width.0 as f32, img.height.0 as f32);
                            if iw <= 0. || ih <= 0. || bw <= 0. || bh <= 0. {
                                return;
                            }
                            let scale = (bw / iw).max(bh / ih);
                            let (w, h) = (iw * scale, ih * scale);
                            let target = Bounds::new(
                                bounds.origin
                                    + point(px((bw - w) / 2.), px((bh - h) / 2.)),
                                size(px(w), px(h)),
                            );
                            let _ = window.paint_image(
                                bounds,
                                target,
                                Corners::all(px(0.)),
                                0.,
                                hero.clone(),
                                0,
                                false,
                            );
                        },
                    )
                    .size_full(),
                )
                .child(
                    // The melt, in two linear stops where the Mac's gradient
                    // has five (clear to ~58 %, then melting to opaque).
                    div()
                        .absolute()
                        .inset_0()
                        .bg(linear_gradient(
                            180.,
                            linear_color_stop(kit::ink(c.window, 0.02), 0.),
                            linear_color_stop(kit::ink(c.window, 0.36), 0.58),
                        )),
                )
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .h(relative(0.42))
                        .bg(linear_gradient(
                            180.,
                            linear_color_stop(kit::ink(c.window, 0.36), 0.),
                            linear_color_stop(kit::ink(c.window, 1.), 1.),
                        )),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(14.))
                        .right(px(14.))
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(6.))
                        .bg(kit::ink(dark_c.window, 0.62))
                        .border(px(0.5))
                        .border_color(kit::ink(dark_c.text, 0.16))
                        .text_size(px(ts.xs))
                        .text_color(kit::ink(dark_c.text, 0.90))
                        .font_weight(FontWeight::MEDIUM)
                        .child(content.version_badge.clone()),
                )
                .into_any_element()
        } else {
            // Compact header: app tile, title + summary, version pill.
            let badge = div()
                .px(px(8.))
                .py(px(3.))
                .rounded(px(6.))
                .bg(rgb(c.panel))
                .border(px(0.5))
                .border_color(kit::ink(c.text, ink.edge))
                .text_size(px(ts.xs))
                .text_color(rgb(c.muted))
                .font_weight(FontWeight::MEDIUM)
                .child(content.version_badge.clone());
            let mut row = div()
                .flex()
                .items_center()
                .gap(px(10.))
                .w_full()
                .child(
                    div()
                        .flex_none()
                        .size(px(APP_TILE as f32))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(pm_shell::brand::app_icon(
                            APP_TILE as f32,
                            dark,
                            window.scale_factor(),
                        )),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(ts.xl - 1.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(c.text))
                                .child(content.title.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(ts.xs))
                                .text_color(rgb(c.muted))
                                .child(content.summary.clone()),
                        ),
                )
                .child(badge);
            row = row.pt(px(22.));
            row.into_any_element()
        };

        // The hero's title block sits inside the fade zone (the -52 pt pull).
        let title_block = if self.cover.is_some() {
            div()
                .mt(px(-(HERO_OVERLAP as f32)))
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(ts.xs))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(c.muted))
                        .pb(px(4.))
                        .child("What’s New"),
                )
                .child(
                    div()
                        .text_size(px(ts.x2l - 1.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(c.text))
                        .pb(px(6.))
                        .child(content.title.clone()),
                )
                .child(
                    div()
                        .text_size(px(ts.sm))
                        .text_color(rgb(c.secondary))
                        .child(content.summary.clone()),
                )
                .into_any_element()
        } else {
            div().into_any_element()
        };

        // Grouped highlights card.
        let rows: Vec<AnyElement> = content
            .highlights
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                let mut row = div()
                    .flex()
                    .w_full()
                    .px(px(ROW_PAD_X as f32))
                    .py(px(ROW_PAD_Y as f32))
                    .gap(px(ICON_GAP as f32))
                    .child(
                        div()
                            .flex_none()
                            .size(px(ICON_BOX as f32))
                            .rounded(px(7.))
                            .bg(kit::ink(c.text, ink.well))
                            .border(px(0.5))
                            .border_color(kit::ink(c.text, ink.edge))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(symbol(
                                &item.symbol,
                                13.5,
                                Weight::Regular,
                                c.secondary,
                                window,
                            )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .justify_center()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(ts.sm))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(c.text))
                                    .child(item.title.clone()),
                            )
                            .when(!item.subtitle.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_size(px(ts.xs))
                                        .text_color(rgb(c.muted))
                                        .child(item.subtitle.clone()),
                                )
                            }),
                    );
                if idx > 0 {
                    // Inset divider starting at the copy column.
                    row = div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .child(
                            div()
                                .h(px(0.5))
                                .ml(px(copy_x))
                                .mr(px(ROW_PAD_X as f32))
                                .bg(kit::ink(c.text, ink.well)),
                        )
                        .child(row);
                }
                row.into_any_element()
            })
            .collect();
        let card = div()
            .mx(px(SIDE_INSET as f32))
            .mt(px(14.))
            .flex()
            .flex_col()
            .w(px(card_w))
            .bg(rgb(c.panel))
            .rounded(px(CARD_RADIUS as f32))
            .border(px(0.5))
            .border_color(kit::ink(c.text, if dark { 0.08 } else { 0.09 }))
            .children(rows);

        // Footer: Release Notes ↗ left, accent Continue right.
        let url = content.releases_url.clone();
        let notes = div()
            .id("release-notes")
            .text_size(px(ts.sm))
            .text_color(rgb(c.muted))
            .cursor_pointer()
            .child("Release Notes ↗")
            .on_click(move |_, _, _| {
                crate::platform::open_url(&url);
            });
        let cont = kit
            .button("continue", "Continue", Button::Primary, None, None)
            .h(px(FOOTER_HEIGHT as f32))
            .min_w(px(88.))
            .on_click(move |_, window, _| {
                window.remove_window();
            });
        let footer = div()
            .mt(px(16.))
            .w_full()
            .px(px((SIDE_INSET + TITLE_INSET) as f32))
            .h(px(FOOTER_HEIGHT as f32))
            .flex()
            .items_center()
            .justify_between()
            .child(notes)
            .child(cont);

        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                if matches!(e.keystroke.key.as_str(), "enter" | "escape") {
                    this.close(window);
                    cx.stop_propagation();
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(c.window))
            .child(header)
            .child(
                div()
                    .px(px((SIDE_INSET + TITLE_INSET) as f32))
                    .child(title_block),
            )
            .child(card)
            .child(footer)
    }
}

thread_local! {
    /// The open card, so a second present doesn't stack them.
    static OPEN: RefCell<Option<WeakEntity<WhatsNew>>> = const { RefCell::new(None) };
}

/// Presents the What's New card, centred over the active window.
pub fn present(content: WhatsNewContent, tokens: &pm_design::Tokens) {
    if OPEN.with(|o| o.borrow().as_ref().and_then(|w| w.upgrade()).is_some()) {
        return;
    }
    let Some(host) = pm_shell::any_host() else {
        return;
    };
    let cover = content.cover_image.as_deref().and_then(|bytes| {
        let format = image::guess_format(bytes).ok()?;
        let mut decoded = image::load_from_memory_with_format(bytes, format)
            .ok()?
            .to_rgba8();
        // Windows' image layer takes BGRA bytes.
        for px in decoded.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        Some(Arc::new(RenderImage::new([image::Frame::new(decoded)])))
    });
    let height = measure_h(&content, tokens, cover.is_some());
    let content = content.clone();
    let tokens = tokens.clone();
    pm_shell::popup::request(
        &host,
        pm_shell::popup::Request::View {
            anchor: None,
            size: (SHEET_WIDTH as f32, height),
            fullscreen: false,
            close_on_deactivate: false,
            make: Rc::new(move |window, cx, _slot| {
                let (content, tokens, cover) =
                    (content.clone(), tokens.clone(), cover.clone());
                let view = cx.new(|cx| WhatsNew {
                    content,
                    tokens,
                    cover,
                    focus: cx.focus_handle(),
                    focus_pending: true,
                    motion: Motion::default(),
                });
                let focus = view.read(cx).focus.clone();
                window.focus(&focus, cx);
                OPEN.with(|o| *o.borrow_mut() = Some(view.downgrade()));
                view.into()
            }),
            on_close: Some(Rc::new(|_| {
                OPEN.with(|o| *o.borrow_mut() = None);
            })),
        },
    );
}
