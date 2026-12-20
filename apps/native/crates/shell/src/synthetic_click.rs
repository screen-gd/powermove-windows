//! A click on the window's native chrome (`computer_use_panel` on
//! `"toolbar"`: an agent's or a tester's). The toolbar's buttons are AppKit
//! controls, outside the panels' input, so the click finds the control under
//! the point in AppKit's own view tree and fires it as a click does: a
//! segment is chosen and its action sent; a button performs its click.
//! Nothing goes through the system's input.
#[cfg(target_os = "macos")]
use objc2::runtime::AnyObject;
#[cfg(target_os = "macos")]
use objc2::{ClassType, Message, msg_send};
#[cfg(target_os = "macos")]
use objc2_app_kit::{
    NSAccessibility, NSButton, NSControl, NSImageView, NSPopUpButton, NSTextField,
    NSSegmentedControl, NSUserInterfaceItemIdentification, NSView, NSWindow,
};
#[cfg(target_os = "macos")]
use objc2_foundation::{NSObjectProtocol, NSPoint};

/// What a native click found and did.
#[derive(Debug, PartialEq)]
pub enum Clicked {
    /// A control fired: its kind, its tooltip or title, and the segment.
    Control { kind: &'static str, name: String, segment: Option<isize> },
    /// No control under the point (the bar's empty space).
    Nothing,
    /// A control that opens a menu: refused, since a menu waits for a person.
    Menu(String),
}

/// A control's name as a person reads it: its tooltip, accessibility label,
/// title or identifier, on it or the item view holding it.
#[cfg(target_os = "macos")]
fn name_of(view: &NSView) -> String {
    let mut at = Some(view.retain());
    for _ in 0..4 {
        let Some(v) = at else { break };
        let names = [
            v.toolTip().map(|s| s.to_string()),
            v.accessibilityLabel().map(|s| s.to_string()),
            v.downcast_ref::<NSButton>().map(|b| b.title().to_string()),
            v.identifier().map(|s| s.to_string()),
        ];
        if let Some(name) = names.into_iter().flatten().find(|n| !n.trim().is_empty()) {
            return name;
        }
        at = unsafe { v.superview() };
    }
    String::new()
}

/// Clicks the native control at `x`, `y`: window points from its top-left
/// (as `capture_panel("toolbar")` reports them).
#[cfg(target_os = "macos")]
pub fn click(window: &NSWindow, x: f64, y: f64) -> Clicked {
    let Some(content) = window.contentView() else {
        return Clicked::Nothing;
    };
    // The frame view holds the titlebar and toolbar beside the content.
    let root = unsafe { content.superview() }.unwrap_or(content);
    let height = root.frame().size.height;
    let at = NSPoint::new(x, height - y);
    let Some(mut view) = root.hitTest(at) else {
        return Clicked::Nothing;
    };
    loop {
        // An icon or a label inside a button is a control too in AppKit
        // (`NSImageView`, `NSTextField`); the button holding it is the target.
        let passive = view.isKindOfClass(NSImageView::class())
            || (view.isKindOfClass(NSTextField::class())
                && !view.downcast_ref::<NSTextField>().is_some_and(|f| f.isEditable()));
        if view.isKindOfClass(NSControl::class()) && !passive {
            let control: &NSControl = unsafe { &*(&*view as *const NSView as *const NSControl) };
            if !control.isEnabled() {
                return Clicked::Nothing;
            }
            if view.isKindOfClass(NSPopUpButton::class()) {
                return Clicked::Menu(name_of(&view));
            }
            if let Some(seg) = view.downcast_ref::<NSSegmentedControl>() {
                let local = view.convertPoint_fromView(at, Some(&root));
                let count = seg.segmentCount();
                if count <= 0 {
                    return Clicked::Nothing;
                }
                let even = view.frame().size.width / count as f64;
                let mut edge = 0.;
                let mut chosen = count - 1;
                for i in 0..count {
                    let w = seg.widthForSegment(i);
                    edge += if w > 0. { w } else { even };
                    if local.x < edge {
                        chosen = i;
                        break;
                    }
                }
                if seg.menuForSegment(chosen).is_some() {
                    return Clicked::Menu(name_of(&view));
                }
                // A toggle group flips the segment; an action group picks it.
                if seg.trackingMode() == objc2_app_kit::NSSegmentSwitchTracking::SelectAny {
                    seg.setSelected_forSegment(!seg.isSelectedForSegment(chosen), chosen);
                } else {
                    seg.setSelectedSegment(chosen);
                }
                unsafe { control.sendAction_to(control.action(), control.target().as_deref()) };
                return Clicked::Control {
                    kind: "segmented",
                    name: seg.toolTipForSegment(chosen).map(|s| s.to_string()).unwrap_or_else(|| name_of(&view)),
                    segment: Some(chosen),
                };
            }
            if view.menu().is_some() && !view.isKindOfClass(NSButton::class()) {
                return Clicked::Menu(name_of(&view));
            }
            let target: &AnyObject = &view;
            let _: () = unsafe { msg_send![target, performClick: Option::<&AnyObject>::None] };
            return Clicked::Control { kind: "button", name: name_of(&view), segment: None };
        }
        match unsafe { view.superview() } {
            Some(up) if !std::ptr::eq(&*up, &*root) => view = up,
            _ => return Clicked::Nothing,
        }
    }
}


/// Packs client pixel coordinates into a Win32 mouse-message `lparam`.
#[cfg(windows)]
fn point_lparam(x: i32, y: i32) -> windows::Win32::Foundation::LPARAM {
    let packed = ((y as u16 as u32) << 16) | u32::from(x as u16);
    windows::Win32::Foundation::LPARAM(packed as i32 as isize)
}

/// Clicks the Windows chrome at a window point. Windows draws the toolbar in
/// the same GPUI content tree as the panels, so the honest equivalent of the
/// Mac's AppKit control search is to deliver move/down/up messages to the
/// window itself: GPUI hit-tests the frame and runs the control's ordinary
/// click handler. No system input or keyboard/mouse focus outside this
/// window is involved.
#[cfg(windows)]
pub fn click(window: &crate::NativeWindow, x: f64, y: f64) -> Clicked {
    use windows::Win32::Foundation::{RECT, WPARAM};
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClientRect, SendMessageW, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    };
    let mut client = RECT::default();
    if unsafe { GetClientRect(window.0, &mut client) }.is_err() {
        return Clicked::Nothing;
    }
    let scale = match unsafe { GetDpiForWindow(window.0) } {
        0 => 1.,
        dpi => f64::from(dpi) / 96.,
    };
    let logical_width = f64::from(client.right - client.left) / scale;
    let logical_height = f64::from(client.bottom - client.top) / scale;
    if x < 0. || y < 0. || x >= logical_width || y >= logical_height {
        return Clicked::Nothing;
    }
    let at = point_lparam((x * scale).round() as i32, (y * scale).round() as i32);
    unsafe {
        let _ = SendMessageW(window.0, WM_MOUSEMOVE, Some(WPARAM(0)), Some(at));
        let down = SendMessageW(window.0, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(at));
        let up = SendMessageW(window.0, WM_LBUTTONUP, Some(WPARAM(0)), Some(at));
        if down.0 == 0 || up.0 == 0 {
            return Clicked::Control {
                kind: "window",
                name: "toolbar".into(),
                segment: None,
            };
        }
    }
    Clicked::Nothing
}
