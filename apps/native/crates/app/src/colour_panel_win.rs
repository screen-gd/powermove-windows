//! Windows: `NSColorPanel` is macOS-only. `font_families` answers from
//! DirectWrite; the colour picker and sampler are GPUI panels: `choose`
//! floats a `Picker` card window (a pop-up `Request::View` that stays up
//! like the colour panel), the sheet colour wells get the same `Picker` as
//! a popover (`well_picker`), and `sample` covers the screen with a loupe
//! over a screen grab taken as it opens.
use crate::{
    colour_model::Color,
    colour_picker::{Edit, Picker},
    platform::Native,
};
use gpui::{prelude::*, *};
use std::cell::RefCell;
use std::rc::Rc;

/// Installed font family names for the font picker.
pub fn font_families() -> Vec<String> {
    pm_text::registry::installed_families()
}

/// Keeps a picker's `Edit` subscription alive for the view's lifetime
/// (a dropped `Subscription` unsubscribes).
struct Watch {
    picker: Entity<Picker>,
    _sub: Subscription,
}
impl Render for Watch {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.picker.clone()
    }
}
fn color_of(rgb: Option<u32>) -> Color {
    rgb.and_then(|rgb| Color::parse(&format!("#{rgb:06x}")))
        .unwrap_or(Color([0.5, 0.5, 0.5, 1.]))
}

/// The sheet colour wells' picker factory (`sheet::Spec::colour_well`): a
/// `Picker` popover — every `Value` writes the well's live colour, Finish
/// drops the popover (`closed`), a cancelled drag restores the seed.
pub fn well_picker() -> Rc<pm_shell::sheet::WellPick> {
    Rc::new(|request: &pm_shell::sheet::WellRequest, window: &mut Window, cx: &mut App| {
        let color = color_of(request.initial);
        let seeded = color.hex();
        let picker = cx.new(|cx| Picker::new(color, request.tokens.clone(), window, None, cx));
        let (live, closed) = (request.live.clone(), request.closed.clone());
        let sub = cx.subscribe(&picker, move |_, edit, cx| match edit {
            Edit::Value(hex) => live(hex.clone()),
            Edit::CancelDrag => live(seeded.clone()),
            Edit::Finish(_) => closed(cx),
            Edit::Begin | Edit::Sample => {}
        });
        cx.new(|_| Watch {
            picker,
            _sub: sub,
        })
        .into()
    })
}

/// The colour panel choosing `initial` (the Mac's `NSColorPanel` run): a
/// floating `Picker` card over `parent`; the channel resolves `Some(hex)`
/// on a committed finish, `None` on cancel or the card going away.
pub fn choose(
    initial: Option<u32>,
    parent: Option<Native>,
) -> async_channel::Receiver<Option<String>> {
    let (tx, rx) = async_channel::bounded(1);
    let host = parent
        .as_ref()
        .and_then(pm_shell::host_for_native)
        .or_else(pm_shell::any_host);
    let Some(host) = host else {
        pm_shell::pending("colour panel");
        let _ = tx.try_send(None);
        return rx;
    };
    let tokens = host.borrow().tokens.clone();
    let txc = tx.clone();
    // The card's height is content-driven: header + the taller of the SV
    // plane and the details column (the column runs ~14pt past the plane
    // through the hex field) + padding.
    let size = (
        tokens.metrics.color_picker_width,
        tokens.metrics.color_picker_plane_height
            + tokens.metrics.control
            + tokens.space.md * 2.
            + tokens.space.sm
            + 14.
            + tokens.space.xs,
    );
    pm_shell::popup::request(
        &host,
        pm_shell::popup::Request::View {
            anchor: None,
            size,
            fullscreen: false,
            // The colour panel floats like NSColorPanel; only Finish or an
            // explicit close ends it.
            close_on_deactivate: false,
            make: Rc::new(move |window, cx, slot| {
                let picker = cx.new(|cx| {
                    Picker::new(color_of(initial), tokens.clone(), window, None, cx)
                });
                let (tx2, slot2) = (txc.clone(), slot.clone());
                let sub = cx.subscribe(&picker, move |entity, edit, cx| {
                    if let Edit::Finish(commit) = edit {
                        let hex = entity.read(cx).color.hex();
                        let _ = tx2.try_send(commit.then_some(hex));
                        if let Some(handle) = slot2.borrow().as_ref() {
                            let _ = handle.update(cx, |_, window, _| window.remove_window());
                        }
                    }
                });
                cx.new(|_| Watch {
                    picker,
                    _sub: sub,
                })
                .into()
            }),
            on_close: Some(Rc::new(move |_| {
                let _ = tx.try_send(None);
            })),
        },
    );
    rx
}

/// The screen sampler's pick (the Mac's `NSColorSampler`): a fullscreen
/// pop-up over a screen grab taken as it opens — a loupe follows the
/// cursor, click resolves `Some(#rrggbb)`, Escape/dismiss `None`.
pub fn sample() -> async_channel::Receiver<Option<String>> {
    let (tx, rx) = async_channel::bounded(1);
    let Some(host) = pm_shell::any_host() else {
        pm_shell::pending("colour sampler");
        let _ = tx.try_send(None);
        return rx;
    };
    let txc = tx.clone();
    // Grab the screen before the fullscreen guest exists: taken inside `make`
    // it would photograph the sampler's own black window.
    let shot = unsafe { windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow() };
    let shot = pm_shell::screen_pixels(shot).ok();
    pm_shell::popup::request(
        &host,
        pm_shell::popup::Request::View {
            anchor: None,
            size: (0., 0.),
            fullscreen: true,
            close_on_deactivate: true,
            make: Rc::new(move |_window, cx, slot| {
                let shot = shot.clone();
                let bg = shot.as_ref().map(|s| {
                    let mut bgra = s.rgba.clone();
                    for px in bgra.chunks_exact_mut(4) {
                        px.swap(0, 2);
                    }
                    std::sync::Arc::new(RenderImage::new(vec![image::Frame::new(
                        image::RgbaImage::from_raw(
                            s.width as u32,
                            s.height as u32,
                            bgra,
                        )
                        .unwrap_or_default(),
                    )]))
                });
                cx.new(|_| Sampler {
                    shot,
                    bg,
                    cursor: None,
                    done: txc.clone(),
                    slot: slot.clone(),
                })
                .into()
            }),
            on_close: Some(Rc::new(move |_| {
                let _ = tx.try_send(None);
            })),
        },
    );
    rx
}

/// The fullscreen sampler root: a crosshair and a magnifier loupe over the
/// grab taken before the guest opens. Click picks the centre pixel; the
/// guest's Escape and deactivation handling send `None`.
struct Sampler {
    shot: Option<pm_shell::ScreenPixels>,
    /// The grab as a paintable frame, built once (`img()` drops fresh
    /// frames in pop-ups, so the loupe and this both use `paint_image`).
    bg: Option<std::sync::Arc<RenderImage>>,
    /// The cursor's client point, `None` until the first move.
    cursor: Option<Point<Pixels>>,
    done: async_channel::Sender<Option<String>>,
    slot: pm_shell::popup::GuestSlot,
}
impl Sampler {
    /// The buffer pixel at client point `at` (device-space).
    fn pixel(&self, at: Point<Pixels>, scale: f32) -> Option<[u8; 3]> {
        let shot = self.shot.as_ref()?;
        let x = (f32::from(at.x) * scale) as i32 - shot.origin.0;
        let y = (f32::from(at.y) * scale) as i32 - shot.origin.1;
        if x < 0 || y < 0 || x >= shot.width || y >= shot.height {
            return None;
        }
        let i = ((y * shot.width + x) * 4) as usize;
        Some([shot.rgba[i], shot.rgba[i + 1], shot.rgba[i + 2]])
    }
    /// A magnified loupe image: `2*R+1` source pixels around `at`, zoomed.
    fn loupe(&self, at: Point<Pixels>, scale: f32) -> Option<std::sync::Arc<RenderImage>> {
        const R: i32 = 7;
        const ZOOM: u32 = 12;
        let shot = self.shot.as_ref()?;
        let cx0 = (f32::from(at.x) * scale) as i32 - shot.origin.0;
        let cy0 = (f32::from(at.y) * scale) as i32 - shot.origin.1;
        let n = (2 * R + 1) as u32;
        let mut img = image::RgbaImage::new(n * ZOOM, n * ZOOM);
        for dy in 0..n as i32 {
            for dx in 0..n as i32 {
                let (x, y) = (cx0 + dx - R, cy0 + dy - R);
                // GPUI's RenderImage takes BGRA (the viewer's CPU frame path).
                let rgba = if x < 0 || y < 0 || x >= shot.width || y >= shot.height {
                    [0, 0, 0, 255]
                } else {
                    let i = ((y * shot.width + x) * 4) as usize;
                    [shot.rgba[i + 2], shot.rgba[i + 1], shot.rgba[i], 255]
                };
                for zy in 0..ZOOM {
                    for zx in 0..ZOOM {
                        img.put_pixel(
                            (dx as u32) * ZOOM + zx,
                            (dy as u32) * ZOOM + zy,
                            image::Rgba(rgba),
                        );
                    }
                }
            }
        }
        Some(std::sync::Arc::new(RenderImage::new(vec![image::Frame::new(img)])))
    }
    fn end(&self, picked: Option<String>, cx: &mut App) {
        let _ = self.done.try_send(picked);
        if let Some(handle) = self.slot.borrow().as_ref() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }
}
impl Render for Sampler {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scale = window.scale_factor();
        let mut root = div()
            .id("colour-sampler")
            .size_full()
            .cursor_crosshair()
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                this.cursor = Some(e.position);
                cx.notify();
            }));
        root = root.on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                let scale = window.scale_factor();
                let hex = this.pixel(e.position, scale).map(|p| {
                    format!("#{:02X}{:02X}{:02X}", p[0], p[1], p[2])
                });
                this.end(hex, cx);
            }),
        );
        if let Some(bg) = self.bg.clone() {
            root = root.child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let _ = window.paint_image(
                            bounds,
                            bounds,
                            Corners::all(px(0.)),
                            0.,
                            bg.clone(),
                            0,
                            false,
                        );
                    },
                )
                .absolute()
                .size_full(),
            );
        }
        if let Some(at) = self.cursor {
            // Crosshair lines through the cursor, then the loupe circle
            // offset down-right of it.
            root = root
                .child(
                    div()
                        .absolute()
                        .left(at.x - px(0.5))
                        .top(px(0.))
                        .w(px(1.))
                        .h_full()
                        .bg(rgb(0xffffff))
                        .opacity(0.6),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(0.))
                        .top(at.y - px(0.5))
                        .w_full()
                        .h(px(1.))
                        .bg(rgb(0xffffff))
                        .opacity(0.6),
                );
            if let Some(loupe) = self.loupe(at, scale) {
                let d = (7 * 2 + 1) as f32 * 12.;
                root = root.child(
                    div()
                        .absolute()
                        .left(at.x + px(18.))
                        .top(at.y + px(18.))
                        .w(px(d))
                        .h(px(d))
                        .rounded(px(d / 2.))
                        .border_1()
                        .border_color(rgb(0xffffff))
                        .shadow_lg()
                        // `img()` drops a fresh frame inside a pop-up window;
                        // paint the sampled pixels the way the viewer's CPU
                        // frame does.
                        .child(canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                let _ = window.paint_image(
                                    bounds,
                                    bounds,
                                    Corners::all(px(d / 2.)),
                                    0.,
                                    loupe.clone(),
                                    0,
                                    false,
                                );
                            },
                        ).size_full())
                        .child(
                            // The loupe's centre pixel, marked the way the
                            // macOS sampler marks it; painted over the image.
                            div()
                                .absolute()
                                .left(px((d - 12.) / 2.))
                                .top(px((d - 12.) / 2.))
                                .w(px(12.))
                                .h(px(12.))
                                .border_1()
                                .border_color(rgb(0xffffff)),
                        ),
                );
            }
        }
        root
    }
}
