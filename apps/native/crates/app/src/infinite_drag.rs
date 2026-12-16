//! Pointer-locked infinite horizontal scrubbing for numeric controls.
//!
//! On macOS the cursor is disassociated and hidden so the user can scrub
//! continuously past display edges using raw hardware `NSEvent.deltaX` motion.
//! On Windows the hidden cursor is re-centred on its anchor after each sampled
//! position delta. Dropping the guard always warps the pointer back to its
//! anchor and unhides it. Under `#[cfg(test)]` or other targets, this is a
//! safe no-op so synthetic tests never touch the OS cursor.

use std::cell::Cell;

/// Identifies a specific AppKit `NSEvent` instance so synthetic GPUI mouse-move
/// repaints while `NSApp.currentEvent` still points to the last hardware drag
/// event never re-consume its `deltaX`/`deltaY` in a runaway loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EventStamp {
    timestamp_bits: u64,
    event_number: isize,
    ptr: usize,
}

#[derive(Debug, Default)]
pub struct InfiniteDrag {
    anchor: Option<(f64, f64)>,
    last_event: Cell<Option<EventStamp>>,
}

fn dedup_delta<T: Copy>(
    last: &Cell<Option<EventStamp>>,
    sample: Option<(EventStamp, T)>,
    zero: T,
) -> T {
    let Some((stamp, delta)) = sample else {
        return zero;
    };
    if last.get() == Some(stamp) {
        return zero;
    }
    last.set(Some(stamp));
    delta
}

#[cfg(all(target_os = "macos", not(test)))]
mod macos {
    use super::EventStamp;
    use objc2::rc::Retained;
    use objc2_app_kit::{NSApplication, NSCursor, NSEvent, NSEventMask, NSEventType};
    use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreate(source: *const c_void) -> *const c_void;
        fn CGEventGetLocation(event: *const c_void) -> CGPoint;
        fn CGAssociateMouseAndMouseCursorPosition(connected: i32) -> i32;
        fn CGWarpMouseCursorPosition(new_cursor_position: CGPoint) -> i32;
        fn CGMainDisplayID() -> u32;
        fn CGDisplayBounds(display: u32) -> CGRect;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    fn event_stamp(event: &NSEvent) -> EventStamp {
        EventStamp {
            timestamp_bits: event.timestamp().to_bits(),
            event_number: event.eventNumber(),
            ptr: event as *const NSEvent as usize,
        }
    }

    fn current_drag_event() -> Option<Retained<NSEvent>> {
        let mtm = MainThreadMarker::new()?;
        let app = NSApplication::sharedApplication(mtm);
        let event = app.currentEvent()?;
        (event.r#type() == NSEventType::LeftMouseDragged).then_some(event)
    }

    fn current_pointer_event() -> Option<Retained<NSEvent>> {
        let mtm = MainThreadMarker::new()?;
        let app = NSApplication::sharedApplication(mtm);
        let event = app.currentEvent()?;
        matches!(
            event.r#type(),
            NSEventType::MouseMoved
                | NSEventType::LeftMouseDragged
                | NSEventType::RightMouseDragged
                | NSEventType::OtherMouseDragged
        )
        .then_some(event)
    }

    pub fn engage() -> Option<((f64, f64), EventStamp)> {
        // Only lock the hardware cursor during a genuine interactive drag.
        let trigger = current_drag_event()?;
        let stamp = event_stamp(&trigger);
        unsafe {
            let ev = CGEventCreate(std::ptr::null());
            if ev.is_null() {
                return None;
            }
            let loc = CGEventGetLocation(ev);
            CFRelease(ev);
            if !loc.x.is_finite() || !loc.y.is_finite() {
                return None;
            }
            if CGAssociateMouseAndMouseCursorPosition(0) != 0 {
                return None;
            }
            NSCursor::hide();
            Some(((loc.x, loc.y), stamp))
        }
    }

    pub fn engage_pointer_lock(
        window_point: Option<(f64, f64)>,
    ) -> Option<((f64, f64), Option<EventStamp>)> {
        let mtm = MainThreadMarker::new()?;
        let app = NSApplication::sharedApplication(mtm);
        if !app.isActive() {
            return None;
        }
        let stamp = current_pointer_event().as_deref().map(event_stamp);
        let target = app.keyWindow().and_then(|window| {
            let content_rect = window
                .contentView()
                .map(|v| v.frame())
                .unwrap_or_else(|| window.contentLayoutRect());
            let screen_rect = window.convertRectToScreen(NSRect::new(
                NSPoint::new(content_rect.origin.x, content_rect.origin.y),
                NSSize::new(content_rect.size.width, content_rect.size.height),
            ));
            let primary_h = unsafe { CGDisplayBounds(CGMainDisplayID()).size.height };
            if !primary_h.is_finite() || primary_h <= 0. {
                return None;
            }
            let (vx, vy) = window_point.unwrap_or((
                screen_rect.size.width * 0.5,
                screen_rect.size.height * 0.5,
            ));
            let cg_x = screen_rect.origin.x + vx.clamp(8., (screen_rect.size.width - 8.).max(8.));
            let cg_y = primary_h
                - (screen_rect.origin.y + screen_rect.size.height)
                + vy.clamp(8., (screen_rect.size.height - 8.).max(8.));
            (cg_x.is_finite() && cg_y.is_finite()).then_some(CGPoint { x: cg_x, y: cg_y })
        });
        unsafe {
            let ev = CGEventCreate(std::ptr::null());
            if ev.is_null() {
                return None;
            }
            let loc = CGEventGetLocation(ev);
            CFRelease(ev);
            if !loc.x.is_finite() || !loc.y.is_finite() {
                return None;
            }
            NSCursor::hide();
            if let Some(pt) = target {
                let _ = CGWarpMouseCursorPosition(pt);
            }
            if CGAssociateMouseAndMouseCursorPosition(0) != 0 {
                let _ = CGWarpMouseCursorPosition(loc);
                NSCursor::unhide();
                return None;
            }
            Some(((loc.x, loc.y), stamp))
        }
    }

    pub struct HandleLock(Retained<objc2::runtime::AnyObject>);

    impl HandleLock {
        pub fn engage(motion: std::rc::Rc<super::HandleDelta>) -> Option<Self> {
            let app = NSApplication::sharedApplication(MainThreadMarker::new()?);
            if !app.isActive() {
                return None;
            }
            let window = app.keyWindow()?.windowNumber();
            // Only a real handle press in this window may capture the cursor.
            let event = app.currentEvent()?;
            if event.r#type() != NSEventType::LeftMouseDown || event.windowNumber() != window {
                return None;
            }
            let mask = NSEventMask::LeftMouseDragged;
            // Lock in place. Warping to the viewer center contaminates the first
            // relative movement with the distance from the original cursor.
            // Listen before hit testing so starting over a native control works too.
            let handler = block2::RcBlock::new(move |event: std::ptr::NonNull<NSEvent>| {
                let e = unsafe { event.as_ref() };
                if e.windowNumber() == window {
                    motion.push(e.deltaX(), e.deltaY());
                }
                event.as_ptr()
            });
            unsafe {
                let monitor = NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &handler)?;
                if CGAssociateMouseAndMouseCursorPosition(0) != 0 {
                    NSEvent::removeMonitor(&monitor);
                    return None;
                }
                NSCursor::hide();
                Some(Self(monitor))
            }
        }
    }

    impl Drop for HandleLock {
        fn drop(&mut self) {
            unsafe {
                NSEvent::removeMonitor(&self.0);
                let _ = CGAssociateMouseAndMouseCursorPosition(1);
                NSCursor::unhide();
            }
        }
    }

    pub fn delta_x() -> Option<(EventStamp, f64)> {
        let ev = current_drag_event()?;
        let dx = ev.deltaX();
        dx.is_finite().then_some((event_stamp(&ev), dx))
    }

    pub fn delta_xy() -> Option<(EventStamp, (f64, f64))> {
        let ev = current_pointer_event()?;
        let (dx, dy) = (ev.deltaX(), ev.deltaY());
        (dx.is_finite() && dy.is_finite()).then_some((event_stamp(&ev), (dx, dy)))
    }

    pub fn release(anchor: (f64, f64)) {
        unsafe {
            let _ = CGWarpMouseCursorPosition(CGPoint {
                x: anchor.0,
                y: anchor.1,
            });
            let _ = CGAssociateMouseAndMouseCursorPosition(1);
            NSCursor::unhide();
        }
    }
}

#[cfg(all(windows, not(test)))]
mod win32 {
    use windows::Win32::Foundation::{HWND, POINT, RECT};
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetActiveWindow, GetAsyncKeyState, VK_LBUTTON,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        ClipCursor, GetClientRect, GetCursorPos, SetCursorPos, ShowCursor,
    };

    /// The cursor's physical screen position.
    fn cursor_pos() -> Option<POINT> {
        let mut point = POINT::default();
        unsafe { GetCursorPos(&mut point) }.ok()?;
        Some(point)
    }

    /// The active window owned by this UI thread.
    fn active_window() -> Option<HWND> {
        let hwnd = unsafe { GetActiveWindow() };
        (!hwnd.0.is_null()).then_some(hwnd)
    }

    /// The active window's logical-point scale, matching GPUI's coordinates.
    fn input_scale() -> f64 {
        let dpi = active_window().map_or_else(
            || unsafe { GetDpiForSystem() },
            |hwnd| unsafe { GetDpiForWindow(hwnd) },
        );
        (dpi as f64 / 96.).max(0.1)
    }

    /// Re-centre the cursor after it moved; the hidden position never leaves the anchor.
    fn recenter(anchor: (f64, f64), pos: POINT) {
        if pos.x as f64 == anchor.0 && pos.y as f64 == anchor.1 {
            return;
        }
        unsafe {
            let _ = SetCursorPos(anchor.0.round() as i32, anchor.1.round() as i32);
        }
    }

    /// The active window's client area in screen coordinates.
    fn client_clip_rect(hwnd: HWND) -> Option<RECT> {
        let mut rect = RECT::default();
        unsafe { GetClientRect(hwnd, &mut rect) }.ok()?;
        let mut top_left = POINT {
            x: rect.left,
            y: rect.top,
        };
        let mut bottom_right = POINT {
            x: rect.right,
            y: rect.bottom,
        };
        if !unsafe { ClientToScreen(hwnd, &mut top_left) }.as_bool()
            || !unsafe { ClientToScreen(hwnd, &mut bottom_right) }.as_bool()
        {
            return None;
        }
        Some(RECT {
            left: top_left.x,
            top: top_left.y,
            right: bottom_right.x,
            bottom: bottom_right.y,
        })
    }

    /// The in-window physical screen point mouse-look is anchored to.
    fn window_lock_point(hwnd: HWND, window_point: Option<(f64, f64)>) -> Option<POINT> {
        let mut rect = RECT::default();
        unsafe { GetClientRect(hwnd, &mut rect) }.ok()?;
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        if width <= 0 || height <= 0 {
            return None;
        }
        let scale = (unsafe { GetDpiForWindow(hwnd) } as f64 / 96.).max(0.1);
        let logical = (width as f64 / scale, height as f64 / scale);
        let (vx, vy) = window_point.unwrap_or((logical.0 * 0.5, logical.1 * 0.5));
        if !vx.is_finite() || !vy.is_finite() {
            return None;
        }
        let x = vx.clamp(8., (logical.0 - 8.).max(8.));
        let y = vy.clamp(8., (logical.1 - 8.).max(8.));
        let mut point = POINT {
            x: (x * scale).round() as i32,
            y: (y * scale).round() as i32,
        };
        if !unsafe { ClientToScreen(hwnd, &mut point) }.as_bool() {
            return None;
        }
        Some(point)
    }

    /// Begin infinite scrubbing during a real left-button drag.
    pub fn engage() -> Option<(f64, f64)> {
        if unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } >= 0 {
            return None;
        }
        let pos = cursor_pos()?;
        unsafe {
            ShowCursor(false);
        }
        Some((pos.x as f64, pos.y as f64))
    }

    /// Hide the cursor and park it inside the active window for mouse-look.
    pub fn engage_pointer_lock(
        window_point: Option<(f64, f64)>,
    ) -> Option<((f64, f64), (f64, f64), bool)> {
        let hwnd = active_window()?;
        let original = cursor_pos()?;
        let target = window_lock_point(hwnd, window_point).unwrap_or(original);
        unsafe {
            ShowCursor(false);
        }
        let clipped = client_clip_rect(hwnd).is_some_and(|rect| {
            unsafe { ClipCursor(Some(&rect as *const RECT)) }.is_ok()
        });
        unsafe {
            if SetCursorPos(target.x, target.y).is_err() {
                if clipped {
                    let _ = ClipCursor(None);
                }
                ShowCursor(true);
                return None;
            }
        }
        Some((
            (original.x as f64, original.y as f64),
            (target.x as f64, target.y as f64),
            clipped,
        ))
    }

    /// Horizontal motion since the last sample, in logical points.
    pub fn delta_x(anchor: (f64, f64)) -> Option<f64> {
        let pos = cursor_pos()?;
        let dx = pos.x as f64 - anchor.0;
        recenter(anchor, pos);
        Some(dx / input_scale())
    }

    /// Mouse-look motion since the last sample, in logical points.
    pub fn delta_xy(lock: (f64, f64)) -> Option<(f64, f64)> {
        let pos = cursor_pos()?;
        let delta = (pos.x as f64 - lock.0, pos.y as f64 - lock.1);
        recenter(lock, pos);
        let scale = input_scale();
        Some((delta.0 / scale, delta.1 / scale))
    }

    /// Restore clipping and position, and balance the one `ShowCursor(false)` call.
    pub fn release(anchor: (f64, f64), clipped: bool) {
        unsafe {
            if clipped {
                let _ = ClipCursor(None);
            }
            let _ = SetCursorPos(anchor.0.round() as i32, anchor.1.round() as i32);
            ShowCursor(true);
        }
    }
}

impl InfiniteDrag {
    pub fn new() -> Self {
        Self {
            anchor: None,
            last_event: Cell::new(None),
        }
    }

    pub fn engage(&mut self) {
        if self.anchor.is_some() {
            return;
        }
        #[cfg(all(target_os = "macos", not(test)))]
        {
            if let Some((anchor, stamp)) = macos::engage() {
                self.anchor = Some(anchor);
                // The drag event that crossed the threshold was already sampled
                // in screen coordinates before engaging; never double-apply it.
                self.last_event.set(Some(stamp));
            }
        }
        #[cfg(all(windows, not(test)))]
        {
            if let Some(anchor) = win32::engage() {
                self.anchor = Some(anchor);
            }
        }
    }

    pub fn take_delta_x(&self) -> Option<f64> {
        #[cfg(all(target_os = "macos", not(test)))]
        {
            self.anchor?;
            Some(dedup_delta(&self.last_event, macos::delta_x(), 0.0))
        }
        #[cfg(all(windows, not(test)))]
        {
            win32::delta_x(self.anchor?)
        }
        #[cfg(not(any(all(target_os = "macos", not(test)), all(windows, not(test)))))]
        {
            self.anchor?;
            None
        }
    }

    pub fn release(&mut self) {
        self.last_event.set(None);
        if let Some(anchor) = self.anchor.take() {
            #[cfg(all(target_os = "macos", not(test)))]
            macos::release(anchor);
            #[cfg(all(windows, not(test)))]
            win32::release(anchor, false);
            #[cfg(not(any(all(target_os = "macos", not(test)), all(windows, not(test)))))]
            let _ = anchor;
        }
    }
}

impl Drop for InfiniteDrag {
    fn drop(&mut self) {
        self.release();
    }
}

/// Modal pointer lock for 3D Fly navigation.
///
/// On macOS this hides and disassociates the hardware cursor while parked inside
/// the viewer, reading unbounded raw hardware `(deltaX, deltaY)`. On Windows it
/// hides the cursor, confines it to the active window, and re-centres it on
/// the same in-window anchor after each position delta. Dropping the guard
/// always restores the original cursor
/// position and unhides it. Under `#[cfg(test)]` or other targets, this is a
/// safe no-op.
#[derive(Debug, Default)]
pub struct PointerLock {
    anchor: Option<(f64, f64)>,
    lock_point: Cell<Option<(f64, f64)>>,
    cursor_clipped: Cell<bool>,
    last_event: Cell<Option<EventStamp>>,
}

impl PointerLock {
    pub fn new() -> Self {
        Self {
            anchor: None,
            lock_point: Cell::new(None),
            cursor_clipped: Cell::new(false),
            last_event: Cell::new(None),
        }
    }

    pub fn engage(&mut self, window_point: Option<(f64, f64)>) {
        if self.anchor.is_some() {
            return;
        }
        #[cfg(all(target_os = "macos", not(test)))]
        {
            if let Some((anchor, stamp)) = macos::engage_pointer_lock(window_point) {
                self.anchor = Some(anchor);
                self.last_event.set(stamp);
            }
        }
        #[cfg(all(windows, not(test)))]
        {
            if let Some((anchor, lock, clipped)) = win32::engage_pointer_lock(window_point) {
                self.anchor = Some(anchor);
                self.lock_point.set(Some(lock));
                self.cursor_clipped.set(clipped);
            }
        }
        #[cfg(not(any(all(target_os = "macos", not(test)), all(windows, not(test)))))]
        let _ = window_point;
    }

    pub fn is_locked(&self) -> bool {
        self.anchor.is_some()
    }

    pub fn take_delta(&self) -> Option<(f64, f64)> {
        #[cfg(all(target_os = "macos", not(test)))]
        {
            self.anchor?;
            Some(dedup_delta(&self.last_event, macos::delta_xy(), (0.0, 0.0)))
        }
        #[cfg(all(windows, not(test)))]
        {
            self.anchor?;
            win32::delta_xy(self.lock_point.get()?)
        }
        #[cfg(not(any(all(target_os = "macos", not(test)), all(windows, not(test)))))]
        {
            self.anchor?;
            None
        }
    }

    pub fn release(&mut self) {
        self.last_event.set(None);
        self.lock_point.set(None);
        let clipped = self.cursor_clipped.replace(false);
        #[cfg(not(all(windows, not(test))))]
        let _ = clipped;
        if let Some(anchor) = self.anchor.take() {
            #[cfg(all(target_os = "macos", not(test)))]
            macos::release(anchor);
            #[cfg(all(windows, not(test)))]
            win32::release(anchor, clipped);
            #[cfg(not(any(all(target_os = "macos", not(test)), all(windows, not(test)))))]
            let _ = anchor;
        }
    }
}

impl Drop for PointerLock {
    fn drop(&mut self) {
        self.release();
    }
}

/// Only native motion events add input. A repaint, a timer tick and the
/// viewer's mouse callback can all drain it, but each delta is applied once.
#[derive(Default)]
struct HandleDelta(Cell<(f64, f64)>);

impl HandleDelta {
    fn push(&self, dx: f64, dy: f64) {
        if dx.is_finite() && dy.is_finite() {
            let (x, y) = self.0.get();
            self.0.set((x + dx, y + dy));
        }
    }

    fn take(&self) -> Option<(f64, f64)> {
        let delta = self.0.take();
        (delta != (0., 0.)).then_some(delta)
    }
}

/// A Bézier drag owns its cursor lock. Without native capture, use the
/// pointer position directly so normal drags work on every platform.
pub(crate) struct HandleMotion {
    #[cfg(all(target_os = "macos", not(test)))]
    lock: Option<macos::HandleLock>,
    #[cfg(all(windows, not(test)))]
    lock: PointerLock,
    delta: std::rc::Rc<HandleDelta>,
    position: gpui::Point<gpui::Pixels>,
    #[cfg(test)]
    simulated: Cell<bool>,
}

impl HandleMotion {
    pub(crate) fn begin(at: gpui::Point<gpui::Pixels>) -> Self {
        let delta = std::rc::Rc::new(HandleDelta::default());
        Self {
            #[cfg(all(target_os = "macos", not(test)))]
            lock: macos::HandleLock::engage(delta.clone()),
            #[cfg(all(windows, not(test)))]
            lock: {
                let mut lock = PointerLock::new();
                lock.engage(None);
                lock
            },
            delta,
            position: at,
            #[cfg(test)]
            simulated: Cell::new(false),
        }
    }

    pub(crate) fn sample(&mut self, at: gpui::Point<gpui::Pixels>) -> gpui::Point<gpui::Pixels> {
        #[cfg(all(target_os = "macos", not(test)))]
        let locked = self.lock.is_some();
        #[cfg(all(windows, not(test)))]
        let locked = {
            if let Some((dx, dy)) = self.lock.take_delta() {
                self.delta.push(dx, dy);
            }
            self.lock.is_locked()
        };
        #[cfg(test)]
        let locked = self.simulated.get();
        #[cfg(all(not(any(target_os = "macos", windows)), not(test)))]
        let locked = false;
        if !locked {
            return at;
        }
        if let Some((dx, dy)) = self.delta.take() {
            self.position += gpui::point(gpui::px(dx as f32), gpui::px(dy as f32));
        }
        self.position
    }

    #[cfg(test)]
    pub(crate) fn push_delta(&self, x: f64, y: f64) {
        self.simulated.set(true);
        self.delta.push(x, y);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(ts: f64, num: isize, ptr: usize) -> EventStamp {
        EventStamp {
            timestamp_bits: ts.to_bits(),
            event_number: num,
            ptr,
        }
    }

    #[test]
    fn dedup_delta_ignores_repeated_current_event_when_mouse_stops() {
        let last = Cell::new(Some(stamp(1.0, 10, 0x1000)));
        // Triggering event already consumed when engaging.
        assert_eq!(dedup_delta(&last, Some((stamp(1.0, 10, 0x1000), 4.0)), 0.0), 0.0);
        // New hardware drag event applies once.
        assert_eq!(dedup_delta(&last, Some((stamp(1.016, 11, 0x2000), 3.0)), 0.0), 3.0);
        // Subsequent synthetic GPUI MouseMoveEvents see the same stale NSEvent -> 0.0.
        assert_eq!(dedup_delta(&last, Some((stamp(1.016, 11, 0x2000), 3.0)), 0.0), 0.0);
        assert_eq!(dedup_delta(&last, Some((stamp(1.016, 11, 0x2000), 3.0)), 0.0), 0.0);
        // Non-drag currentEvent while still locked -> 0.0 (stays locked, no screen jump).
        assert_eq!(dedup_delta(&last, None, 0.0), 0.0);
        // Next genuine motion applies cleanly.
        assert_eq!(dedup_delta(&last, Some((stamp(1.032, 12, 0x2000), -2.5)), 0.0), -2.5);
    }

    #[test]
    fn dedup_delta_tracks_xy_pairs_for_pointer_lock() {
        let last = Cell::new(None);
        let s1 = stamp(2.0, 20, 0x3000);
        assert_eq!(dedup_delta(&last, Some((s1, (5.0, -3.0))), (0.0, 0.0)), (5.0, -3.0));
        assert_eq!(dedup_delta(&last, Some((s1, (5.0, -3.0))), (0.0, 0.0)), (0.0, 0.0));
        let s2 = stamp(2.016, 21, 0x3000);
        assert_eq!(dedup_delta(&last, Some((s2, (0.0, 1.5))), (0.0, 0.0)), (0.0, 1.5));
    }

    #[test]
    fn locked_handle_motion_accumulates_past_the_screen_edge() {
        let mut motion = HandleMotion::begin(gpui::point(gpui::px(100.), gpui::px(80.)));
        motion.push_delta(2400., -160.);
        let point = motion.sample(gpui::point(gpui::px(20.), gpui::px(20.)));
        assert_eq!(f32::from(point.x), 2500.);
        assert_eq!(f32::from(point.y), -80.);
        motion.push_delta(3., 2.);
        let point = motion.sample(gpui::point(gpui::px(20.), gpui::px(20.)));
        assert_eq!(f32::from(point.x), 2503.);
        assert_eq!(f32::from(point.y), -78.);
    }

    #[test]
    fn a_zero_warp_is_not_a_handle_delta() {
        let mut motion = HandleMotion::begin(gpui::point(gpui::px(100.), gpui::px(80.)));
        motion.push_delta(0., 0.);
        let point = motion.sample(gpui::point(gpui::px(20.), gpui::px(20.)));
        assert_eq!(f32::from(point.x), 100.);
        assert_eq!(f32::from(point.y), 80.);
    }

    #[test]
    fn an_unlocked_handle_drag_uses_the_ordinary_pointer_position() {
        let mut motion = HandleMotion::begin(gpui::point(gpui::px(100.), gpui::px(80.)));
        let point = motion.sample(gpui::point(gpui::px(20.), gpui::px(25.)));
        assert_eq!(f32::from(point.x), 20.);
        assert_eq!(f32::from(point.y), 25.);
    }
}
