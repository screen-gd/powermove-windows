//! Windows region pick (the Mac's `region_pick` borderless child panel): a
//! layered owned window over the editor's client area — a 35% black wash
//! with the dragged box cleared and a white stroke, crosshair cursor,
//! Escape cancels, releasing answers the box in content points.
use super::host::NativeWindow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

/// `None` until a region is picked; `Some` is `(x, y, w, h)` screen points.
pub type Picked = Option<(f64, f64, f64, f64)>;

struct Pick {
    tx: async_channel::Sender<Picked>,
    start: Cell<POINT>,
    end: Cell<POINT>,
    down: Cell<bool>,
    done: Cell<bool>,
    overlay: Cell<HWND>,
    owner: HWND,
    /// Client-coord box → content points: the window's DPI scale.
    scale: f64,
}

thread_local! {
    /// The pick in progress (one at a time), kept until it answers.
    static PICKING: RefCell<Option<Rc<Pick>>> = const { RefCell::new(None) };
}

/// The dragged box in client coords, a zero-size point on a click.
fn rect(pick: &Pick) -> Option<RECT> {
    if !pick.down.get() {
        return None;
    }
    let (a, b) = (pick.start.get(), pick.end.get());
    let (w, h) = ((a.x - b.x).abs(), (a.y - b.y).abs());
    Some(if w < 3 && h < 3 {
        RECT {
            left: a.x,
            top: a.y,
            right: a.x,
            bottom: a.y,
        }
    } else {
        RECT {
            left: a.x.min(b.x),
            top: a.y.min(b.y),
            right: a.x.max(b.x),
            bottom: a.y.max(b.y),
        }
    })
}

/// Repaints the overlay's per-pixel alpha: black at 35% everywhere, the
/// box cut out with a white border at 90%, as the Mac's `drawRect:`.
fn repaint(pick: &Pick) {
    let hwnd = pick.overlay.get();
    unsafe {
        let mut rc = RECT::default();
        if GetClientRect(hwnd, &mut rc).is_err() {
            return;
        }
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        if w <= 0 || h <= 0 {
            return;
        }
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(
            Some(dc),
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        )
        .unwrap_or_default();
        if dib.is_invalid() || bits.is_null() {
            let _ = DeleteDC(dc);
            let _ = ReleaseDC(Some(HWND::default()), screen);
            return;
        }
        let old = SelectObject(dc, dib.into());
        let len = (w * h * 4) as usize;
        let px = std::slice::from_raw_parts_mut(bits as *mut u8, len);
        for chunk in px.chunks_exact_mut(4) {
            chunk[3] = 90;
        }
        if let Some(r) = rect(pick) {
            for y in r.top.max(0)..r.bottom.min(h) {
                for x in r.left.max(0)..r.right.min(w) {
                    let i = ((y * w + x) * 4) as usize;
                    let border =
                        x == r.left || x == r.right - 1 || y == r.top || y == r.bottom - 1;
                    if border {
                        px[i] = 255;
                        px[i + 1] = 255;
                        px[i + 2] = 255;
                        px[i + 3] = 230;
                    } else {
                        px[i + 3] = 0;
                    }
                }
            }
        }
        let mut origin = POINT::default();
        let _ = ClientToScreen(hwnd, &mut origin);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            hwnd,
            Some(screen),
            Some(&origin),
            Some(&SIZE { cx: w, cy: h }),
            Some(dc),
            Some(&POINT::default()),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        let _ = SelectObject(dc, old);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(dc);
        let _ = ReleaseDC(Some(HWND::default()), screen);
    }
}

/// Answers once and tears the overlay down (Escape answers `None`).
fn finish(pick: &Pick, picked: Picked) {
    if pick.done.replace(true) {
        return;
    }
    let active = PICKING.with(|p| p.borrow_mut().take());
    let hwnd = pick.overlay.replace(HWND::default());
    if !hwnd.is_invalid() {
        unsafe {
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
    }
    let _ = pick.tx.try_send(picked);
    // The editor takes the keyboard back (the overlay was the active one).
    unsafe {
        let _ = SetForegroundWindow(pick.owner);
    }
    drop(active);
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Pick;
    if raw.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let pick = unsafe { &*raw };
    match msg {
        WM_LBUTTONDOWN => {
            let pt = POINT {
                x: (lparam.0 & 0xffff) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xffff) as i16 as i32,
            };
            pick.down.set(true);
            pick.start.set(pt);
            pick.end.set(pt);
            let _ = unsafe { SetCapture(hwnd) };
            repaint(pick);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if pick.down.get() {
                pick.end.set(POINT {
                    x: (lparam.0 & 0xffff) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xffff) as i16 as i32,
                });
                repaint(pick);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            pick.end.set(POINT {
                x: (lparam.0 & 0xffff) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xffff) as i16 as i32,
            });
            let _ = unsafe { ReleaseCapture() };
            let picked = rect(pick).map(|r| {
                let s = pick.scale;
                (
                    r.left as f64 / s,
                    r.top as f64 / s,
                    (r.right - r.left) as f64 / s,
                    (r.bottom - r.top) as f64 / s,
                )
            });
            finish(pick, picked);
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => {
            finish(pick, None);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let _ = unsafe { SetCursor(Some(LoadCursorW(None, IDC_CROSS).unwrap_or_default())) };
            LRESULT(1)
        }
        WM_DESTROY => {
            if !pick.done.get() {
                pick.done.set(true);
                let _ = pick.tx.try_send(None);
                let _ = PICKING.with(|p| p.borrow_mut().take());
            }
            // Balance the Rc leaked into GWLP_USERDATA.
            let _ = unsafe { Rc::from_raw(raw) };
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Cancels the pick in progress; whether there was one.
pub fn cancel() -> bool {
    let Some(pick) = PICKING.with(|p| p.borrow().clone()) else {
        return false;
    };
    finish(&pick, None);
    true
}

/// Cancels the pick over `window`, if one is in progress there.
pub fn cancel_over(window: &NativeWindow) -> bool {
    let Some(pick) = PICKING.with(|p| p.borrow().clone()) else {
        return false;
    };
    if pick.owner != window.0 {
        return false;
    }
    finish(&pick, None);
    true
}

/// Starts a pick over `window`'s content; the receiver gets the box once.
/// A pick already in progress is cancelled first.
pub fn pick(window: &NativeWindow) -> async_channel::Receiver<Picked> {
    let (tx, rx) = async_channel::bounded(1);
    unsafe {
        let mut rc = RECT::default();
        if GetClientRect(window.0, &mut rc).is_err() || rc.right <= 0 || rc.bottom <= 0 {
            let _ = tx.try_send(None);
            return rx;
        }
        cancel();
        let class = w!("PMRegionPick");
        let hinstance = HINSTANCE(
            windows::Win32::System::LibraryLoader::GetModuleHandleW(None)
                .unwrap_or_default()
                .0,
        );
        let mut wc = WNDCLASSW::default();
        let registered = GetClassInfoW(Some(hinstance), class, &mut wc).is_ok()
            || {
                wc = WNDCLASSW {
                    lpfnWndProc: Some(wnd_proc),
                    hInstance: hinstance,
                    lpszClassName: class,
                    hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
                    ..Default::default()
                };
                RegisterClassW(&wc) != 0
            };
        if !registered {
            let _ = tx.try_send(None);
            return rx;
        }
        let mut origin = POINT::default();
        let _ = ClientToScreen(window.0, &mut origin);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            class,
            w!(""),
            WS_POPUP | WS_VISIBLE,
            origin.x,
            origin.y,
            rc.right,
            rc.bottom,
            Some(window.0),
            None,
            Some(hinstance),
            None,
        )
        .unwrap_or_default();
        if hwnd.is_invalid() {
            let _ = tx.try_send(None);
            return rx;
        }
        let pick = Rc::new(Pick {
            tx,
            start: Cell::new(POINT::default()),
            end: Cell::new(POINT::default()),
            down: Cell::new(false),
            done: Cell::new(false),
            overlay: Cell::new(hwnd),
            owner: window.0,
            scale: (GetDpiForWindow(window.0) as f64 / 96.).max(0.1),
        });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::into_raw(pick.clone()) as isize);
        PICKING.with(|p| *p.borrow_mut() = Some(pick.clone()));
        repaint(&pick);
        rx
    }
}
