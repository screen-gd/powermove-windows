// Powermove P-WINDOWS spike: opens a GPUI window on the Windows backend that
// exercises the fork's renderer paths — rounded quads with corner smoothing,
// borders, a linear gradient, a drop shadow, a backdrop blur, and two text
// weights — then, with `--capture <png>`, writes the window contents to a PNG
// and quits after a few painted frames.
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use anyhow::Context as _;
use gpui::{
    App, Application, Bounds, Context, FontWeight, Render, SharedString, TitlebarOptions, Window,
    WindowBounds, WindowOptions, div, hsla, linear_color_stop, linear_gradient, point, prelude::*,
    px, rgb, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::{
    Foundation::HWND,
    Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
    },
    Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow},
    UI::WindowsAndMessaging::GetWindowRect,
};

/// PW_RENDERFULLCONTENT: reach DirectComposition-hosted content. The flag is not
/// yet exposed as a named constant in windows-rs 0.62.
const PW_RENDERFULLCONTENT: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(0x2);

fn main() -> anyhow::Result<()> {
    let capture_path = std::env::args()
        .nth(1)
        .filter(|arg| arg == "--capture")
        .and_then(|_| std::env::args().nth(2))
        .map(std::path::PathBuf::from);
    let hwnd_slot = Rc::new(Cell::new(None::<isize>));

    let app = Application::with_platform(Rc::new(gpui_ce_windows::WindowsPlatform::new(false)?));
    app.run(move |cx: &mut App| {
        let state = DemoState {
            hwnd_slot: hwnd_slot.clone(),
        };
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(160.0), px(120.0)),
                    size(px(640.0), px(420.0)),
                ))),
                titlebar: Some(TitlebarOptions {
                    title: Some(SharedString::from("pm_window")),
                    appears_transparent: true,
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |_, cx| cx.new(|_| DemoView { state: state.clone() }),
        )
        .expect("failed to open demo window");

        if let Some(path) = capture_path.clone() {
            let hwnd_slot = hwnd_slot.clone();
            cx.spawn(async move |cx| {
                // Let a handful of frames paint before grabbing pixels.
                for _ in 0..6 {
                    cx.background_executor().timer(Duration::from_millis(120)).await;
                    cx.update(|cx| cx.refresh_windows());
                }
                cx.background_executor().timer(Duration::from_millis(400)).await;
                let hwnd = hwnd_slot.get();
                if let Some(hwnd) = hwnd {
                    if let Err(err) = capture_window(HWND(hwnd as _), &path) {
                        eprintln!("capture failed: {err:#}");
                    }
                } else {
                    eprintln!("capture failed: window never rendered");
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        }
    });

    Ok(())
}

#[derive(Clone)]
struct DemoState {
    hwnd_slot: Rc<Cell<Option<isize>>>,
}

struct DemoView {
    state: DemoState,
}

impl Render for DemoView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        if let Ok(handle) = window.window_handle() {
            if let RawWindowHandle::Win32(win32) = handle.as_raw() {
                self.state.hwnd_slot.set(Some(win32.hwnd.get()));
            }
        }

        div()
            .flex()
            .items_center()
            .justify_center()
            .size_full()
            .bg(rgb(0x0b0e14))
            .child(
                // Gradient card: corner smoothing, border, shadow.
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .w(px(420.0))
                    .p_8()
                    .rounded_xl()
                    .rounded_smoothing_ios()
                    .border_1()
                    .border_color(hsla(0.58, 0.35, 0.65, 0.5))
                    .bg(linear_gradient(
                        135.0,
                        linear_color_stop(rgb(0x1b3a6b), 0.0),
                        linear_color_stop(rgb(0x4a1f66), 1.0),
                    ))
                    .shadow_lg()
                    .child(
                        div()
                            .text_color(rgb(0xf4f7ff))
                            .text_xl()
                            .font_weight(FontWeight::BOLD)
                            .child("Powermove Windows port"),
                    )
                    .child(
                        div()
                            .text_color(hsla(0.6, 0.2, 0.85, 1.0))
                            .text_sm()
                            .font_weight(FontWeight::LIGHT)
                            .child("GPUI on Direct3D 11"),
                    )
                    .child(
                        // Frosted chip: backdrop blur over the gradient.
                        div()
                            .mt_4()
                            .px_4()
                            .py_2()
                            .rounded_md()
                            .rounded_smoothing_ios()
                            .bg(hsla(1.0, 0.0, 1.0, 0.08))
                            .border_1()
                            .border_color(hsla(0.0, 0.0, 1.0, 0.25))
                            .backdrop_blur(px(8.0))
                            .text_color(rgb(0xffffff))
                            .text_sm()
                            .child("backdrop blur chip"),
                    ),
            )
    }
}

/// Copies the window's painted pixels into `path` using PrintWindow with
/// PW_RENDERFULLCONTENT, which reaches DirectComposition-hosted content.
fn capture_window(hwnd: HWND, path: &std::path::Path) -> anyhow::Result<()> {
    unsafe {
        let mut rect = std::mem::zeroed();
        GetWindowRect(hwnd, &mut rect)?;
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        anyhow::ensure!(width > 0 && height > 0, "window has empty bounds");

        let screen_dc = GetDC(Some(hwnd));
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        let bitmap = CreateCompatibleBitmap(screen_dc, width, height);
        let previous = SelectObject(mem_dc, bitmap.into());
        let printed = PrintWindow(hwnd, mem_dc, PW_RENDERFULLCONTENT).as_bool();
        if !printed {
            // Fall back to a plain screen blit for older presentation paths.
            BitBlt(
                mem_dc,
                0,
                0,
                width,
                height,
                Some(screen_dc),
                0,
                0,
                SRCCOPY,
            )
            .ok()
            .context("BitBlt fallback failed")?;
        }

        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut bgra = vec![0u8; (width * height * 4) as usize];
        GetDIBits(
            mem_dc,
            bitmap,
            0,
            height as u32,
            Some(bgra.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        SelectObject(mem_dc, previous);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem_dc);
        ReleaseDC(Some(hwnd), screen_dc);

        for px in bgra.chunks_exact_mut(4) {
            px.swap(0, 2); // BGRA -> RGBA
            px[3] = 255;
        }
        image::RgbaImage::from_raw(width as u32, height as u32, bgra)
            .context("capture buffer size mismatch")?
            .save(path)?;
    }
    Ok(())
}
