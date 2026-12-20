// Runs the Powermove shell's editor window on the Windows GPUI backend
// (`cargo run -p pm-shell --example win_shell`). With `--capture <png>`, the
// window contents are written to that PNG after a few painted frames and the
// app quits — the same PrintWindow approach as gpui_windows' pm_window
// example.
#[cfg(windows)]
use std::time::Duration;

#[cfg(windows)]
use gpui::{App, Application};
#[cfg(windows)]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
#[cfg(windows)]
use windows::Win32::{
    Foundation::HWND,
    Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
    },
    Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow},
    UI::WindowsAndMessaging::GetWindowRect,
};

/// PW_RENDERFULLCONTENT: reach DirectComposition-hosted content. The flag is
/// not yet exposed as a named constant in windows-rs 0.62.
#[cfg(windows)]
const PW_RENDERFULLCONTENT: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(0x2);

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    let capture_path = std::env::args()
        .nth(1)
        .filter(|arg| arg == "--capture")
        .and_then(|_| std::env::args().nth(2))
        .map(std::path::PathBuf::from);

    let Some(path) = capture_path else {
        return pm_shell::run();
    };

    let platform = gpui_windows::WindowsPlatform::new(false)?;
    let app = Application::with_platform(std::rc::Rc::new(platform));
    app.run(move |cx: &mut App| {
        pm_shell::open_editor(cx);
        cx.spawn(async move |cx| {
            // Let a handful of frames paint before grabbing pixels.
            for _ in 0..6 {
                cx.background_executor().timer(Duration::from_millis(120)).await;
                cx.update(|cx| cx.refresh_windows());
            }
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            let hwnd = cx.update(|cx| {
                cx.windows().iter().copied().find_map(|handle| {
                    handle
                        .update(cx, |_, window, _| {
                            window.window_handle().ok().and_then(|h| match h.as_raw() {
                                RawWindowHandle::Win32(w) => Some(HWND(w.hwnd.get() as _)),
                                _ => None,
                            })
                        })
                        .ok()
                        .flatten()
                })
            });
            match hwnd {
                Some(hwnd) => {
                    if let Err(err) = capture_window(hwnd, &path) {
                        eprintln!("capture failed: {err:#}");
                    }
                }
                None => eprintln!("capture failed: no window"),
            }
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
    Ok(())
}

#[cfg(not(windows))]
fn main() {}

/// Copies the window's painted pixels into `path` using PrintWindow with
/// PW_RENDERFULLCONTENT, which reaches DirectComposition-hosted content.
#[cfg(windows)]
fn capture_window(hwnd: HWND, path: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::Context as _;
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
            biHeight: -height,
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
