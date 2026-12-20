// Powermove modified: fork-only CursorStyle fallbacks (P-WINDOWS).
use std::{cell::RefCell, collections::HashMap, sync::OnceLock};

use gpui_util::ResultExt;
use windows::{
    UI::{
        Color,
        ViewManagement::{UIColorType, UISettings},
    },
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        UI::WindowsAndMessaging::*,
    },
    core::BOOL,
};

use crate::*;
use gpui::*;

pub(crate) trait HiLoWord {
    fn hiword(&self) -> u16;
    fn loword(&self) -> u16;
    fn signed_hiword(&self) -> i16;
    fn signed_loword(&self) -> i16;
}

impl HiLoWord for WPARAM {
    fn hiword(&self) -> u16 {
        ((self.0 >> 16) & 0xFFFF) as u16
    }

    fn loword(&self) -> u16 {
        (self.0 & 0xFFFF) as u16
    }

    fn signed_hiword(&self) -> i16 {
        ((self.0 >> 16) & 0xFFFF) as i16
    }

    fn signed_loword(&self) -> i16 {
        (self.0 & 0xFFFF) as i16
    }
}

impl HiLoWord for LPARAM {
    fn hiword(&self) -> u16 {
        ((self.0 >> 16) & 0xFFFF) as u16
    }

    fn loword(&self) -> u16 {
        (self.0 & 0xFFFF) as u16
    }

    fn signed_hiword(&self) -> i16 {
        ((self.0 >> 16) & 0xFFFF) as i16
    }

    fn signed_loword(&self) -> i16 {
        (self.0 & 0xFFFF) as i16
    }
}

pub(crate) unsafe fn get_window_long(hwnd: HWND, nindex: WINDOW_LONG_PTR_INDEX) -> isize {
    #[cfg(target_pointer_width = "64")]
    unsafe {
        GetWindowLongPtrW(hwnd, nindex)
    }
    #[cfg(target_pointer_width = "32")]
    unsafe {
        GetWindowLongW(hwnd, nindex) as isize
    }
}

pub(crate) unsafe fn set_window_long(
    hwnd: HWND,
    nindex: WINDOW_LONG_PTR_INDEX,
    dwnewlong: isize,
) -> isize {
    #[cfg(target_pointer_width = "64")]
    unsafe {
        SetWindowLongPtrW(hwnd, nindex, dwnewlong)
    }
    #[cfg(target_pointer_width = "32")]
    unsafe {
        SetWindowLongW(hwnd, nindex, dwnewlong as i32) as isize
    }
}

pub(crate) fn windows_credentials_target_name(url: &str) -> String {
    format!("zed:url={}", url)
}

thread_local! {
    static CUSTOM: RefCell<HashMap<u64, OwnedCursor>> = RefCell::new(HashMap::new());
}

struct OwnedCursor(HCURSOR);

impl Drop for OwnedCursor {
    fn drop(&mut self) {
        unsafe {
            if GetCursor().0 == self.0.0 {
                let arrow = LoadCursorW(None, IDC_ARROW).ok();
                SetCursor(arrow);
            }
            let _ = DestroyCursor(self.0);
        }
    }
}

/// A custom cursor's color bitmap: straight RGBA input as a top-down,
/// premultiplied 32-bit BGRA DIB, with the fully opaque zero mask cursors use.
fn custom_cursor(rgba: image::RgbaImage) -> Option<HCURSOR> {
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 || width > i32::MAX as u32 || height > i32::MAX as u32 {
        return None;
    }
    let mut info = BITMAPINFO::default();
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width as i32,
        biHeight: -(height as i32),
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: 0,
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let color = unsafe {
        CreateDIBSection(
            None,
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        )
        .ok()
    }?;
    let delete = |bitmap: HBITMAP| unsafe {
        if !bitmap.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
        }
    };
    if color.is_invalid() || bits.is_null() {
        delete(color);
        return None;
    }
    let len = width as usize * height as usize * 4;
    let pixels = unsafe { std::slice::from_raw_parts_mut(bits.cast::<u8>(), len) };
    for (out, pixel) in pixels.chunks_exact_mut(4).zip(rgba.pixels()) {
        let [r, g, b, a] = pixel.0;
        let premultiplied = |channel: u8| ((channel as u32 * a as u32 + 127) / 255) as u8;
        out[0] = premultiplied(b);
        out[1] = premultiplied(g);
        out[2] = premultiplied(r);
        out[3] = a;
    }
    let stride = (width as usize).div_ceil(16) * 2;
    let zeroes = vec![0u8; stride * height as usize];
    let mask = unsafe {
        CreateBitmap(
            width as i32,
            height as i32,
            1,
            1,
            Some(zeroes.as_ptr().cast()),
        )
    };
    if mask.is_invalid() {
        delete(color);
        return None;
    }
    let icon = ICONINFO {
        fIcon: false.into(),
        xHotspot: width / 2,
        yHotspot: height / 2,
        hbmMask: mask,
        hbmColor: color,
    };
    let cursor = unsafe { CreateIconIndirect(&icon).ok() };
    delete(mask);
    delete(color);
    cursor.map(|icon| HCURSOR(icon.0))
}

/// Registers the owned native cursor used by `CursorStyle::Custom`. The
/// factory runs on the UI thread only when the id is first used.
pub fn register_cursor(id: u64, make: impl FnOnce() -> Option<image::RgbaImage>) -> CursorStyle {
    CUSTOM.with_borrow_mut(|cursors| {
        use std::collections::hash_map::Entry;
        if let Entry::Vacant(entry) = cursors.entry(id) {
            let Some(cursor) = make().and_then(custom_cursor) else {
                return CursorStyle::Arrow;
            };
            entry.insert(OwnedCursor(cursor));
        }
        CursorStyle::Custom(id)
    })
}

pub(crate) fn load_cursor(style: CursorStyle) -> Option<HCURSOR> {
    static ARROW: OnceLock<SafeCursor> = OnceLock::new();
    static IBEAM: OnceLock<SafeCursor> = OnceLock::new();
    static CROSS: OnceLock<SafeCursor> = OnceLock::new();
    static HAND: OnceLock<SafeCursor> = OnceLock::new();
    static SIZEWE: OnceLock<SafeCursor> = OnceLock::new();
    static SIZENS: OnceLock<SafeCursor> = OnceLock::new();
    static SIZENWSE: OnceLock<SafeCursor> = OnceLock::new();
    static SIZENESW: OnceLock<SafeCursor> = OnceLock::new();
    static NO: OnceLock<SafeCursor> = OnceLock::new();
    static SIZEALL: OnceLock<SafeCursor> = OnceLock::new();
    if let CursorStyle::Custom(id) = style {
        return CUSTOM
            .with_borrow(|cursors| cursors.get(&id).map(|cursor| cursor.0))
            .or_else(|| load_cursor(CursorStyle::Arrow));
    }
    let (lock, name) = match style {
        CursorStyle::IBeam | CursorStyle::IBeamCursorForVerticalLayout => (&IBEAM, IDC_IBEAM),
        CursorStyle::Crosshair => (&CROSS, IDC_CROSS),
        CursorStyle::PointingHand | CursorStyle::DragLink => (&HAND, IDC_HAND),
        CursorStyle::ResizeLeft
        | CursorStyle::ResizeRight
        | CursorStyle::ResizeLeftRight
        | CursorStyle::ResizeColumn => (&SIZEWE, IDC_SIZEWE),
        CursorStyle::ResizeUp
        | CursorStyle::ResizeDown
        | CursorStyle::ResizeUpDown
        | CursorStyle::ResizeRow => (&SIZENS, IDC_SIZENS),
        CursorStyle::ResizeUpLeftDownRight => (&SIZENWSE, IDC_SIZENWSE),
        CursorStyle::ResizeUpRightDownLeft => (&SIZENESW, IDC_SIZENESW),
        CursorStyle::ResizeUpLeft | CursorStyle::ResizeDownRight => (&SIZENWSE, IDC_SIZENWSE),
        CursorStyle::ResizeUpRight | CursorStyle::ResizeDownLeft => (&SIZENESW, IDC_SIZENESW),
        CursorStyle::OperationNotAllowed => (&NO, IDC_NO),
        // Powermove: fork-only cursor styles without a custom image fall
        // back to stock IDC cursors.
        CursorStyle::Move => (&SIZEALL, IDC_SIZEALL),
        CursorStyle::Rotate | CursorStyle::Custom(_) => (&ARROW, IDC_ARROW),
        CursorStyle::Split => (&CROSS, IDC_CROSS),
        CursorStyle::ZoomIn | CursorStyle::ZoomOut => (&HAND, IDC_HAND),
        _ => (&ARROW, IDC_ARROW),
    };
    Some(
        *(*lock.get_or_init(|| {
            HCURSOR(
                unsafe { LoadImageW(None, name, IMAGE_CURSOR, 0, 0, LR_DEFAULTSIZE | LR_SHARED) }
                    .log_err()
                    .unwrap_or_default()
                    .0,
            )
            .into()
        })),
    )
}

/// This function is used to configure the dark mode for the window built-in title bar.
pub(crate) fn configure_dwm_dark_mode(hwnd: HWND, appearance: WindowAppearance) {
    let dark_mode_enabled: BOOL = match appearance {
        WindowAppearance::Dark | WindowAppearance::VibrantDark => true.into(),
        WindowAppearance::Light | WindowAppearance::VibrantLight => false.into(),
    };
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_mode_enabled as *const _ as _,
            std::mem::size_of::<BOOL>() as u32,
        )
        .log_err();
    }
}

#[inline]
pub(crate) fn logical_point(x: f32, y: f32, scale_factor: f32) -> Point<Pixels> {
    Point {
        x: px(x / scale_factor),
        y: px(y / scale_factor),
    }
}

// https://learn.microsoft.com/en-us/windows/apps/desktop/modernize/apply-windows-themes
#[inline]
pub(crate) fn system_appearance() -> Result<WindowAppearance> {
    let ui_settings = UISettings::new()?;
    let foreground_color = ui_settings.GetColorValue(UIColorType::Foreground)?;
    // If the foreground is light, then is_color_light will evaluate to true,
    // meaning Dark mode is enabled.
    if is_color_light(&foreground_color) {
        Ok(WindowAppearance::Dark)
    } else {
        Ok(WindowAppearance::Light)
    }
}

#[inline(always)]
fn is_color_light(color: &Color) -> bool {
    ((5 * color.G as u32) + (2 * color.R as u32) + color.B as u32) > (8 * 128)
}
