//! The Windows counterpart of `mac.rs`'s DOM host: the same page shell
//! (`transport::page` over remote-dom + the panel applier + pm-native.css)
//! runs in a WebView2, and `pmcompat://` requests answer the same way the
//! Mac's WKURLSchemeHandler does — `call` to the SyncHandler, `events` as
//! the one long poll, `canvas`/`font` bytes from the host's maps.
//!
//! The lockdown mirrors the Mac Guard: the shell document loads once and
//! nothing navigates, pop-ups are denied except a `ui.modal` sheet, there are
//! no script dialogs or devtools, and every permission is denied.
//!
//! Panel pixels follow the Mac's renderer path (`enable_panel_renderers`):
//! the realm's document stays the one hidden stage page, and each visible
//! contribution renders in its own WebView2 seeded from that document. A
//! renderer is a child window of the editor, placed on the panel's body in
//! physical pixels and clipped by a window region to the body's aperture,
//! with the panel's rounded bottom corners. GPUI composites above child
//! windows and leaves the bodies transparent, so the page shows through.
use crate::panel_document::PanelDocument;
use crate::panel_renderers::{CanvasCache, PanelFeedback, PanelPageEvents, WarmPanels};
use crate::{
    CanvasFrame, CaptureTicket, DomPanelHost, Error, Generation, HostEvent, PageFace, PanelId,
    PanelSlot, PanelSpec, Rect, Result, SyncHandler, Trust,
};
use pm_remote_dom::protocol::Batch;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    CapturePreviewCompletedHandler, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, ExecuteScriptCompletedHandler,
    NavigationStartingEventHandler, NewWindowRequestedEventHandler,
    PermissionRequestedEventHandler, ProcessFailedEventHandler, WebResourceRequestedEventHandler,
    WindowCloseRequestedEventHandler,
};
use windows::Win32::Foundation::{HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_WINDOW, CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, GetSysColorBrush,
    RGN_OR, SetWindowRgn,
};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IStream,
    STREAM_SEEK_END, STREAM_SEEK_SET,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Interface, PCWSTR, w};

/// One deferred `events` long poll: the request waits for the next send, as
/// the Mac retains the scheme task.
struct PendingPoll {
    after: u64,
    args: ICoreWebView2WebResourceRequestedEventArgs,
    deferral: ICoreWebView2Deferral,
}

/// A panel as the host tracks it: its spec (for `queue_document`) and slot.
struct Panel {
    spec: PanelSpec,
    slot: Option<PanelSlot>,
}

/// One asynchronous panel-build capture. Its PNG allocation stays boxed so
/// the opaque handle handed to the shell remains stable.
struct BuildSnapshot {
    revision: u64,
    live_alpha: u32,
    rect: Rect,
    png: Option<Box<Vec<u8>>>,
    capturing: bool,
    complete: bool,
}

/// Everything the page and the bridge share; `Rc`d so the COM handlers and
/// the host use the one copy. Main thread only, as the Mac's.
struct Shared {
    trust: Trust,
    handler: Rc<dyn SyncHandler>,
    channel: RefCell<crate::Channel>,
    panels: RefCell<BTreeMap<PanelId, Panel>>,
    pending: RefCell<Option<PendingPoll>>,
    ready: Cell<bool>,
    closed: Cell<bool>,
    geometry_dirty: Cell<bool>,
    fonts: RefCell<BTreeMap<String, crate::SharedBytes>>,
    canvases: RefCell<crate::canvas::CanvasResources>,
    environment: RefCell<Option<ICoreWebView2Environment>>,
    web: RefCell<Option<ICoreWebView2>>,
    controller: RefCell<Option<ICoreWebView2Controller>>,
    // Layout bookkeeping, as the Mac's: the page acknowledges geometry in its
    // own time and the shell repaints when `geometry_dirty`.
    layouts: RefCell<BTreeMap<String, (u64, Rect, bool)>>,
    stale_layouts: RefCell<BTreeMap<String, (u64, Rect, bool)>>,
    retiring_layouts: RefCell<BTreeMap<String, (u64, bool)>>,
    visibility_sequence: Cell<u64>,
    overscan: RefCell<Option<Overscan>>,
    slot_owner: RefCell<Option<String>>,
    slot_dom_ready: Cell<bool>,
    slot_theme_applied: Cell<u64>,
    slot_applied: Cell<u64>,
    /// The realm's input and acknowledgement relay while panel renderers
    /// are on (`enable_panel_renderers`); the stage page reports through it.
    panel_feedback: RefCell<Option<Rc<PanelFeedback>>>,
    /// A panel renderer's preview is in flight / has produced a frame for
    /// its owner: the view stays hidden until it has.
    slot_snapshot_pending: Cell<bool>,
    slot_painted: Cell<bool>,
    /// The WebView2's size in physical pixels and the colour under its
    /// page, applied again when the controller lands (creation is async).
    view_size: Cell<(i32, i32)>,
    background: Cell<Option<[f64; 4]>>,
    /// Panel-build captures by panel id, filled asynchronously by
    /// `CapturePreview`; retired allocations stay live so their handle
    /// values are never reused as a newer capture's cache key.
    build_snapshots: RefCell<BTreeMap<String, BuildSnapshot>>,
    retired_snapshots: RefCell<Vec<Box<Vec<u8>>>>,
    /// Open ui.modal sheets (their native windows own the strong reference
    /// in `GWLP_USERDATA`; this list is the host's lookup and cap).
    sheets: RefCell<Vec<Rc<ModalSheet>>>,
}

/// Removes a panel-build capture while keeping its small vector allocation
/// live, so a later allocation never reuses the shell's pointer cache key.
fn retire_build_snapshot(shared: &Shared, id: &str) {
    if let Some(old) = shared.build_snapshots.borrow_mut().remove(id)
        && let Some(mut png) = old.png
    {
        *png = Vec::new();
        shared.retired_snapshots.borrow_mut().push(png);
    }
}

struct Overscan {
    id: String,
    generation: u64,
    ready: bool,
}

impl Shared {
    /// `call` payloads, page to host. Mirrors `mac.rs` `Shared::handle`.
    fn handle(&self, payload: &str) -> Result<Value> {
        let m: Value = serde_json::from_str(payload).map_err(|_| Error::InvalidRequest)?;
        let generation = m["generation"].as_u64().ok_or(Error::InvalidRequest)?;
        if generation != self.channel.borrow().generation || self.closed.get() {
            return Err(Error::StaleGeneration);
        }
        let id = m["panel"].as_u64().ok_or(Error::InvalidRequest)?;
        let kind = m["kind"].as_str().ok_or(Error::InvalidRequest)?;
        if kind == "ready" {
            if self.ready.get() {
                return Err(Error::InvalidRequest);
            }
            // The Mac's opaque-origin check: WKWebView gives custom-scheme
            // documents a "null" origin. WebView2 gives the registered
            // pmcompat scheme its own — still only ever `host` pages.
            let opaque = m["payload"]["origin"] == "null"
                || m["payload"]["origin"]
                    .as_str()
                    .is_some_and(|o| o == "pmcompat://host");
            if self.trust.is_store() && !opaque {
                self.closed.set(true);
                self.handler
                    .event(HostEvent::Failure("compat_store_origin_not_opaque"));
                return Err(Error::Forbidden);
            }
            self.ready.set(true);
            self.layouts.borrow_mut().clear();
            self.stale_layouts.borrow_mut().clear();
            self.retiring_layouts.borrow_mut().clear();
            self.overscan.borrow_mut().take();
            // Panel renderers queue their owner and initial document before
            // the page loads, so the first poll can already paint it.
            if self.slot_owner.borrow().is_none() {
                self.queue_document()?;
            }
            self.handler.event(HostEvent::Ready { generation });
            return Ok(Value::Null);
        }
        if kind == "failure" {
            let why: String = m["payload"].to_string().chars().take(600).collect();
            eprintln!("extension page stopped: {why}");
            self.handler
                .event(HostEvent::Failure("compat_applier_stopped"));
            return Ok(Value::Null);
        }
        if kind == "overscan_dirty" {
            if m["payload"]["id"].is_string() {
                self.geometry_dirty.set(true);
                self.handler.event(HostEvent::GeometryChanged);
            }
            return Ok(Value::Null);
        }
        if kind == "overscan_cleared" {
            let matches = self.overscan.borrow().as_ref().is_some_and(|p| {
                m["payload"]["id"] == p.id && m["payload"]["generation"] == p.generation
            });
            if matches {
                self.overscan.borrow_mut().take();
                self.geometry_dirty.set(true);
                self.handler.event(HostEvent::GeometryChanged);
            }
            return Ok(Value::Null);
        }
        if kind == "overscan_ready" {
            if let Some(pending) = self.overscan.borrow_mut().as_mut() {
                if m["payload"]["id"] == pending.id
                    && m["payload"]["generation"] == pending.generation
                {
                    pending.ready = true;
                    self.geometry_dirty.set(true);
                    self.handler.event(HostEvent::GeometryChanged);
                }
            }
            return Ok(Value::Null);
        }
        if kind == "panel_visibility_applied" {
            let sequence = m["payload"]["sequence"]
                .as_u64()
                .ok_or(Error::InvalidRequest)?;
            if sequence <= self.visibility_sequence.get() {
                let mut retiring = self.retiring_layouts.borrow_mut();
                let count = retiring.len();
                retiring.retain(|_, (pending, _)| *pending > sequence);
                if retiring.len() != count {
                    self.geometry_dirty.set(true);
                    self.handler.event(HostEvent::GeometryChanged);
                }
            }
            return Ok(Value::Null);
        }
        if kind == "panel_slot_ready" {
            let id = m["payload"]["id"].as_str().ok_or(Error::InvalidRequest)?;
            if self.slot_owner.borrow().as_deref() == Some(id) && !self.slot_dom_ready.replace(true)
            {
                self.geometry_dirty.set(true);
                self.handler.event(HostEvent::GeometryChanged);
            }
            return Ok(Value::Null);
        }
        if kind == "panel_theme_applied" {
            if self.slot_owner.borrow().is_some()
                && let Some(theme) = m["payload"].as_u64()
            {
                self.slot_theme_applied.set(theme);
                self.handler.event(HostEvent::GeometryChanged);
            }
            return Ok(Value::Null);
        }
        if kind == "panel_layout_applied" {
            let payload = &m["payload"];
            let id = payload["id"].as_str().ok_or(Error::InvalidRequest)?;
            let generation = payload["generation"]
                .as_u64()
                .ok_or(Error::InvalidRequest)?;
            if let Some(layout) = self.layouts.borrow_mut().get_mut(id) {
                if layout.0 == generation {
                    let painted: Rect = serde_json::from_value(payload["rect"].clone())
                        .map_err(|_| Error::InvalidGeometry)?;
                    if !painted.valid()
                        || [
                            painted.x - layout.1.x,
                            painted.y - layout.1.y,
                            painted.w - layout.1.w,
                            painted.h - layout.1.h,
                        ]
                        .iter()
                        .any(|d| d.abs() > 0.5)
                    {
                        return Ok(Value::Null);
                    }
                    if layout.2 {
                        return Ok(Value::Null);
                    }
                    layout.2 = true;
                    self.stale_layouts.borrow_mut().remove(id);
                    self.geometry_dirty.set(true);
                    self.handler.event(HostEvent::GeometryChanged);
                }
            }
            return Ok(Value::Null);
        }
        if kind == "dock_content" {
            let payload = &m["payload"];
            if let (Some(id), Some(height)) = (
                payload["id"].as_str().filter(|id| id.len() <= 256),
                payload["height"]
                    .as_f64()
                    .filter(|h| h.is_finite() && *h > 0.),
            ) {
                self.handler.event(HostEvent::DockContent {
                    id: id.into(),
                    height,
                });
            }
            return Ok(Value::Null);
        }
        if kind == "dock_scroll" || kind == "dock_reveal" {
            let payload = &m["payload"];
            if let Some(id) = payload["id"].as_str().filter(|id| id.len() <= 256) {
                if kind == "dock_scroll" {
                    if let Some(delta) = payload["delta"].as_f64().filter(|v| v.is_finite()) {
                        self.handler.event(HostEvent::DockScroll {
                            id: id.into(),
                            delta,
                        });
                    }
                } else if let (Some(top), Some(height)) =
                    (payload["top"].as_f64(), payload["height"].as_f64())
                {
                    if top.is_finite() && height.is_finite() {
                        self.handler.event(HostEvent::DockReveal {
                            id: id.into(),
                            top,
                            height,
                        });
                    }
                }
            }
            return Ok(Value::Null);
        }
        if kind == "fonts_loaded" {
            let keys = m["payload"]["keys"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|k| k.as_str().map(str::to_owned))
                .filter(|k| self.fonts.borrow().contains_key(k))
                .collect();
            self.handler.event(HostEvent::FontsLoaded(keys));
            return Ok(Value::Null);
        }
        if !self.panels.borrow().contains_key(&id) {
            return Err(Error::UnknownPanel);
        }
        let payload = m["payload"].clone();
        match kind {
            "canvas_applied" => {
                let resource = payload["resource"].as_u64().ok_or(Error::InvalidRequest)?;
                self.canvases.borrow_mut().remove(resource)?;
                if payload["failed"] == true {
                    self.handler
                        .event(HostEvent::Failure("compat_canvas_frame_unavailable"));
                }
                Ok(Value::Null)
            }
            "remote_dom" => {
                // Hidden pages still acknowledge DOM/layout; only input needs a
                // slot, as the Mac's detached-event rule (PM-509).
                if payload["kind"] == "event"
                    && !payload["event"].as_str().is_some_and(passes_detached)
                    && self.panels.borrow()[&id].slot.is_none()
                {
                    eprintln!(
                        "extension page: input refused while hidden: {}",
                        payload["event"]
                    );
                    return Err(Error::Forbidden);
                }
                if self.slot_owner.borrow().is_some()
                    && payload["kind"] == "applied"
                    && let Some(sequence) = payload["seq"].as_u64()
                {
                    self.slot_applied.set(sequence);
                }
                if let Some(feedback) = self.panel_feedback.borrow().as_ref() {
                    feedback.received(None, payload)?;
                } else {
                    self.handler.remote_dom(payload)?;
                }
                Ok(Value::Null)
            }
            _ => Err(Error::InvalidRequest),
        }
    }

    /// Queue an event to the page, then answer the held long poll if there is
    /// one — the Mac's `send` + retained task.
    fn send(&self, event: Value) -> Result<()> {
        let generation = self.channel.borrow().generation;
        self.channel.borrow_mut().send(generation, event)?;
        self.flush_poll();
        Ok(())
    }
    /// Complete a deferred `events` request if the queue now has it, else
    /// keep it held.
    fn flush_poll(&self) {
        let mut held = self.pending.borrow_mut();
        let Some(poll) = held.as_ref() else { return };
        match self.channel.borrow_mut().poll(poll.after) {
            Ok(Some(value)) => {
                let poll = held.take().unwrap();
                respond(&poll.args, &poll.deferral, self, 200, &value, "application/json");
            }
            Ok(None) => {}
            Err(_) => {
                let poll = held.take().unwrap();
                respond(&poll.args, &poll.deferral, self, 400, &json!({}), "application/json");
            }
        }
    }
    /// Re-queue every panel the page knows after `ready` (the Mac's
    /// `queue_document`). With panel renderers on, the page is the stage:
    /// its contributions stay unpainted, the renderers show them.
    fn queue_document(&self) -> Result<()> {
        if self.panel_feedback.borrow().is_some() {
            self.send(json!({"kind": "panel_stage", "panel": 0}))?;
        }
        let slots: Vec<_> = self
            .panels
            .borrow()
            .values()
            .map(|panel| (panel.spec.clone(), panel.slot.clone()))
            .collect();
        for (spec, slot) in slots {
            self.send(json!({"kind":"create","panel":spec.id,"label":spec.label}))?;
            self.send(json!({"kind":"slot","panel":spec.id,"slot":slot}))?;
        }
        Ok(())
    }
    /// Size the WebView2 to `view_size` and give it the `background` colour
    /// once its controller exists. WebView2 takes only an opaque or a fully
    /// transparent default colour, so the panel fill shows opaque.
    fn sync_controller(&self) {
        let Some(controller) = self.controller.borrow().clone() else {
            return;
        };
        let (width, height) = self.view_size.get();
        unsafe {
            let _ = controller.SetBounds(RECT {
                left: 0,
                top: 0,
                right: width.max(1),
                bottom: height.max(1),
            });
        }
        if let Some([r, g, b, _]) = self.background.get()
            && let Ok(controller) = controller.cast::<ICoreWebView2Controller2>()
        {
            let channel = |v: f64| (v.clamp(0., 1.) * 255.).round() as u8;
            unsafe {
                let _ = controller.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                    A: 255,
                    R: channel(r),
                    G: channel(g),
                    B: channel(b),
                });
            }
        }
    }
}

/// Events a page fires by itself while it is off screen, not input.
fn passes_detached(event: &str) -> bool {
    matches!(
        event,
        "focus"
            | "blur"
            | "focusin"
            | "focusout"
            | "selectionchange"
            | "scroll"
            | "visibilitychange"
            | "pagehide"
            | "pageshow"
            | "resize"
    )
}

/// `read_contribution`'s script: the panel's text (even off screen) and controls
/// (role, label, value, state, panel-relative bounds), capped. Same script the
/// Mac injects.
const READ_CONTRIBUTION: &str = r#"(()=>{const root=document.querySelector('[data-pm-contribution='+JSON.stringify($ID)+']');if(!root)throw Error('no such panel');const box=root.getBoundingClientRect();const text=(root.textContent||'').replace(/\s+/g,' ').trim().slice(0,20000);const controls=[];for(const el of root.querySelectorAll('button,a[href],input,select,textarea,[role=button],[role=checkbox],[role=switch],[role=slider],[role=tab],[role=menuitem],[contenteditable=""],[contenteditable=true]')){if(controls.length>=200)break;const type=(el.getAttribute('type')||'').toLowerCase();if(type==='password'||type==='file'||type==='hidden')continue;const r=el.getBoundingClientRect();if(r.width===0&&r.height===0)continue;const tag=el.tagName;const role=el.getAttribute('role')||(tag==='A'?'link':tag==='SELECT'?'combobox':tag==='TEXTAREA'?'textbox':tag==='INPUT'?(type==='checkbox'?'checkbox':type==='radio'?'radio':type==='range'?'slider':'textbox'):el.isContentEditable?'textbox':'button');const label=(el.getAttribute('aria-label')||(el.labels&&el.labels[0]&&el.labels[0].textContent)||(tag==='INPUT'||tag==='SELECT'||tag==='TEXTAREA'?'':el.textContent)||el.getAttribute('placeholder')||el.getAttribute('title')||el.getAttribute('name')||'').trim().slice(0,200);const c={role,label};if((tag==='INPUT'||tag==='TEXTAREA'||tag==='SELECT')&&type!=='checkbox'&&type!=='radio')c.value=String(el.value).slice(0,500);if(type==='checkbox'||type==='radio')c.checked=!!el.checked;if(el.disabled||el.getAttribute('aria-disabled')==='true')c.disabled=true;if(tag==='SELECT')c.options=Array.from(el.options).slice(0,100).map(o=>o.text);c.bounds={x:Math.round(r.left-box.left),y:Math.round(r.top-box.top),width:Math.round(r.width),height:Math.round(r.height)};controls.push(c);}return JSON.stringify({text,controls});})()"#;

/// An IStream over a copy of `bytes`, for web-resource responses.
fn mem_stream(bytes: &[u8]) -> Option<IStream> {
    unsafe {
        let stream =
            CreateStreamOnHGlobal(windows::Win32::Foundation::HGLOBAL::default(), true).ok()?;
        if stream
            .Write(bytes.as_ptr() as *const _, bytes.len() as u32, None)
            .is_err()
        {
            return None;
        }
        if stream.Seek(0, STREAM_SEEK_SET, None).is_err() {
            return None;
        }
        Some(stream)
    }
}

/// Answer a `pmcompat` request now: the Mac's `reply`/`reply_bytes`/`fail_task`
/// in one. Status 400+ is the failure the scheme task's didFail was.
fn respond(
    args: &ICoreWebView2WebResourceRequestedEventArgs,
    deferral: &ICoreWebView2Deferral,
    shared: &Shared,
    status: i32,
    value: &Value,
    mime: &str,
) {
    respond_bytes(
        args,
        deferral,
        shared,
        status,
        &serde_json::to_vec(value).unwrap_or_default(),
        mime,
    );
}

fn respond_bytes(
    args: &ICoreWebView2WebResourceRequestedEventArgs,
    deferral: &ICoreWebView2Deferral,
    shared: &Shared,
    status: i32,
    bytes: &[u8],
    mime: &str,
) {
    let response = shared.environment.borrow().as_ref().and_then(|env| {
        let stream = mem_stream(bytes)?;
        let headers = HSTRING::from(format!(
            "Content-Type: {mime}\r\nAccess-Control-Allow-Origin: *\r\nCache-Control: no-store"
        ));
        unsafe {
            env.CreateWebResourceResponse(&stream, status, &HSTRING::from("OK"), &headers)
                .ok()
        }
    });
    unsafe {
        if let Some(response) = response {
            let _ = args.SetResponse(&response);
        }
        let _ = deferral.Complete();
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

thread_local! {
    static REGISTER_CLASS: Cell<bool> = const { Cell::new(false) };
}

fn hidden_hwnd() -> Result<HWND> {
    let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None) }
        .map_err(|_| Error::Unsupported("compat_module_handle"))?
        .into();
    REGISTER_CLASS.with(|once| {
        if !once.replace(true) {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinstance,
                lpszClassName: w!("PMCompatDom"),
                ..Default::default()
            };
            unsafe {
                RegisterClassW(&wc);
            }
        }
    });
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("PMCompatDom"),
            &HSTRING::new(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinstance),
            None,
        )
    }
    .map_err(|_| Error::Unsupported("compat_dom_window"))
}

/// A ui.modal sheet: a small owned Win32 window whose title and buttons are
/// native, with the child WebView2 filling its body.
struct ModalSheet {
    hwnd: HWND,
    owner: HWND,
    actions: Vec<(isize, HWND)>,
    web: RefCell<Option<ICoreWebView2>>,
    controller: RefCell<Option<ICoreWebView2Controller>>,
    scale: f64,
    closing: Cell<bool>,
    shared: std::rc::Weak<Shared>,
}

/// The sheet's control layout in physical pixels. The native caption carries
/// the title; the page body keeps the Mac sheet's padding above native buttons.
fn layout_modal(sheet: &ModalSheet, width: i32, height: i32) {
    let px = |v: f64| (v * sheet.scale).round() as i32;
    let (pad, buttons_h, gap) = (px(20.), px(28.), px(12.));
    unsafe {
        let count = sheet.actions.len().max(1) as i32;
        let available = width - 2 * pad - gap * (count - 1);
        let button_w = (available / count).min(px(80.)).max(px(48.));
        let y = height - pad - buttons_h;
        for (index, (_, button)) in sheet.actions.iter().enumerate() {
            let x = width - pad - button_w * (index as i32 + 1) - gap * index as i32;
            let _ = MoveWindow(*button, x, y, button_w, buttons_h, true);
        }
        if let Some(controller) = sheet.controller.borrow().as_ref() {
            let top = pad;
            let bottom = y - px(16.);
            let _ = controller.SetBounds(RECT {
                left: pad,
                top,
                right: (width - pad).max(pad + 1),
                bottom: bottom.max(top + 1),
            });
        }
    }
}

/// The modal sheet state behind a window handle.
fn modal_sheet(hwnd: HWND) -> Option<&'static ModalSheet> {
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ModalSheet;
    (!raw.is_null()).then(|| unsafe { &*raw })
}

/// Clicks the action's twin in the sheet DOM, as the Mac's `modalAction:`.
fn modal_click(sheet: &ModalSheet, tag: isize) {
    let Some(web) = sheet.web.borrow().clone() else {
        return;
    };
    let script = if tag >= 0 {
        format!("document.querySelector('[data-pm-modal-action=\"{tag}\"]')?.click()")
    } else {
        "document.querySelector('[data-pm-modal-dismiss]')?.click()".to_owned()
    };
    unsafe {
        let _ = web.ExecuteScript(PCWSTR(HSTRING::from(script).as_ptr()), None);
    }
}

/// Dismisses the sheet in its page first, then destroys the native window
/// once that cancel click has run. Closing the WebView2 first would drop the
/// very script that reports the cancellation.
fn modal_dismiss_then_destroy(sheet: &ModalSheet) {
    let destroy = |hwnd| unsafe {
        let _ = DestroyWindow(hwnd);
    };
    let Some(web) = sheet.web.borrow().clone() else {
        destroy(sheet.hwnd);
        return;
    };
    let hwnd = sheet.hwnd;
    let done = ExecuteScriptCompletedHandler::create(Box::new(move |_result, _json| {
        destroy(hwnd);
        Ok(())
    }));
    let script = "document.querySelector('[data-pm-modal-dismiss]')?.click()";
    unsafe {
        if web
            .ExecuteScript(PCWSTR(HSTRING::from(script).as_ptr()), &done)
            .is_err()
        {
            destroy(hwnd);
        }
    }
}

unsafe extern "system" fn modal_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_SIZE => {
            if let Some(sheet) = modal_sheet(hwnd) {
                layout_modal(
                    sheet,
                    (lparam.0 & 0xffff) as i32,
                    ((lparam.0 >> 16) & 0xffff) as i32,
                );
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xffff) as isize;
            if let Some(sheet) = modal_sheet(hwnd)
                && (1000..1100).contains(&id)
                && let Some((tag, _)) = sheet.actions.get((id - 1000) as usize)
            {
                modal_click(sheet, *tag);
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CLOSE => {
            if let Some(sheet) = modal_sheet(hwnd) {
                if !sheet.closing.replace(true) {
                    modal_dismiss_then_destroy(sheet);
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_NCDESTROY => {
            let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ModalSheet;
            if !raw.is_null() {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                }
                let sheet = unsafe { Rc::from_raw(raw) };
                if let Some(controller) = sheet.controller.borrow_mut().take() {
                    unsafe {
                        let _ = controller.Close();
                    }
                }
                if let Some(shared) = sheet.shared.upgrade() {
                    let mut sheets = shared.sheets.borrow_mut();
                    sheets.retain(|open| open.hwnd != sheet.hwnd);
                    let owner_covered = sheets.iter().any(|open| open.owner == sheet.owner);
                    drop(sheets);
                    if !sheet.owner.is_invalid() && !owner_covered {
                        unsafe {
                            let _ = EnableWindow(sheet.owner, true);
                        }
                    }
                }
                drop(sheet);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

thread_local! {
    static REGISTER_MODAL_CLASS: Cell<bool> = const { Cell::new(false) };
}


/// Decodes the percent escapes encodeURIComponent writes into a modal
/// frame URI (+ is literal there, not a space).
fn percent_decode_text(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| (b as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The width, title and native actions encoded in a ui.modal frame URI.
/// Malformed or partial frames fall back to the Mac sheet's defaults.
fn parse_modal_frame(frame: &str) -> (f64, String, Vec<(String, bool, isize)>) {
    let decoded = percent_decode_text(frame);
    let frame: Value = serde_json::from_str(&decoded).unwrap_or_default();
    let width = frame["width"].as_f64().unwrap_or(420.).clamp(240., 1200.);
    let title = frame["title"].as_str().unwrap_or_default().to_owned();
    let mut actions: Vec<(String, bool, isize)> = frame["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(i, a)| {
            (
                a["label"].as_str().unwrap_or("OK").to_owned(),
                a["pri"] == true,
                i as isize,
            )
        })
        .collect();
    if actions.is_empty() {
        actions.push(("Close".into(), true, -1));
    }
    (width, title, actions)
}

/// Creates the native half of a ui.modal sheet and attaches the new
/// WebView2 WebView2 will navigate into it. The request stays deferred while
/// controller creation is asynchronous.
fn open_modal_sheet(
    shared: &Rc<Shared>,
    owner: HWND,
    args: ICoreWebView2NewWindowRequestedEventArgs,
    frame: &str,
) -> windows::core::Result<()> {
    if shared.trust.is_store() || shared.sheets.borrow().len() >= 8 {
        unsafe {
            args.SetHandled(true)?;
        }
        return Ok(());
    }
    let scale = dpi_scale(owner);
    let (width_points, title, mut actions) = parse_modal_frame(frame);
    // Buttons are right aligned in reverse DOM order, so the primary action
    // (last in the page) is the rightmost Return button, as on macOS.
    actions.reverse();
    let px = |v: f64| (v * scale).round() as i32;
    let (pad, body_h, buttons_h) = (px(20.), px(280.), px(28.));
    let width = px(width_points);
    let height = pad + body_h + px(16.) + buttons_h + pad;
    let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None) }?.into();
    REGISTER_MODAL_CLASS.with(|once| {
        if !once.replace(true) {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(modal_wnd_proc),
                hInstance: hinstance,
                lpszClassName: w!("PMCompatModal"),
                hbrBackground: unsafe { GetSysColorBrush(COLOR_WINDOW) },
                ..Default::default()
            };
            unsafe {
                RegisterClassW(&wc);
            }
        }
    });
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_VISIBLE;
    let mut outer = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    };
    unsafe {
        let _ = AdjustWindowRectExForDpi(
            &mut outer,
            style,
            false,
            WS_EX_TOOLWINDOW,
            (scale * 96.).round() as u32,
        );
    }
    let outer_width = outer.right - outer.left;
    let outer_height = outer.bottom - outer.top;
    let mut owner_rect = RECT::default();
    unsafe {
        let _ = GetWindowRect(owner, &mut owner_rect);
    }
    let x = owner_rect.left + ((owner_rect.right - owner_rect.left) - outer_width) / 2;
    let y = owner_rect.top + ((owner_rect.bottom - owner_rect.top) - outer_height) / 3;
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("PMCompatModal"),
            &HSTRING::from(title.as_str()),
            style,
            x,
            y,
            outer_width,
            outer_height,
            Some(owner),
            None,
            Some(hinstance),
            None,
        )?
    };
    let controls = (|| -> windows::core::Result<Vec<(isize, HWND)>> {
        let mut button_hwnds = Vec::new();
        for (index, (label, primary, tag)) in actions.iter().enumerate() {
            let style = if *primary { BS_DEFPUSHBUTTON } else { BS_PUSHBUTTON };
            let button = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    &HSTRING::from(label.as_str()),
                    WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(style as u32),
                    0,
                    0,
                    px(80.),
                    buttons_h,
                    Some(hwnd),
                    Some(HMENU((1000 + index) as *mut std::ffi::c_void)),
                    Some(hinstance),
                    None,
                )?
            };
            button_hwnds.push((*tag, button));
        }
        Ok(button_hwnds)
    })();
    let button_hwnds = match controls {
        Ok(controls) => controls,
        Err(error) => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return Err(error);
        }
    };
    let sheet = Rc::new(ModalSheet {
        hwnd,
        owner,
        actions: button_hwnds,
        web: RefCell::new(None),
        controller: RefCell::new(None),
        scale,
        closing: Cell::new(false),
        shared: Rc::downgrade(shared),
    });
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::into_raw(sheet.clone()) as isize);
    }
    shared.sheets.borrow_mut().push(sheet.clone());
    if !owner.is_invalid() {
        unsafe {
            let _ = EnableWindow(owner, false);
        }
    }
    layout_modal(&sheet, width, height);

    let Some(environment) = shared.environment.borrow().clone() else {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return Ok(());
    };
    let started = (move || -> windows::core::Result<()> {
        let environment10: ICoreWebView2Environment10 = environment.cast()?;
        let options = unsafe { environment10.CreateCoreWebView2ControllerOptions()? };
        unsafe {
            options.SetIsInPrivateModeEnabled(true)?;
        }
        unsafe {
            args.SetHandled(true)?;
        }
        let deferral = unsafe { args.GetDeferral()? };
        let create_failed_deferral = deferral.clone();
        let done = {
            let sheet = sheet.clone();
            CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |result, controller| {
                let finish = |args: &ICoreWebView2NewWindowRequestedEventArgs| {
                    unsafe {
                        let _ = args.SetHandled(true);
                        let _ = deferral.Complete();
                    }
                };
                if result.is_err() || sheet.closing.get() {
                    unsafe {
                        let _ = DestroyWindow(sheet.hwnd);
                    }
                    finish(&args);
                    return Ok(());
                }
                let Some(controller) = controller else {
                    unsafe {
                        let _ = DestroyWindow(sheet.hwnd);
                    }
                    finish(&args);
                    return Ok(());
                };
                let web = match unsafe { controller.CoreWebView2() } {
                    Ok(web) => web,
                    Err(_) => {
                        unsafe {
                            let _ = DestroyWindow(sheet.hwnd);
                        }
                        finish(&args);
                        return Ok(());
                    }
                };
                if let Ok(settings) = unsafe { web.Settings() } {
                    unsafe {
                        let _ = settings.SetAreDefaultScriptDialogsEnabled(false);
                        let _ = settings.SetAreDevToolsEnabled(false);
                        let _ = settings.SetIsStatusBarEnabled(false);
                    }
                }
                *sheet.web.borrow_mut() = Some(web.clone());
                *sheet.controller.borrow_mut() = Some(controller);
                let mut rect = RECT::default();
                unsafe {
                    let _ = GetClientRect(sheet.hwnd, &mut rect);
                }
                layout_modal(&sheet, rect.right - rect.left, rect.bottom - rect.top);
                if unsafe { args.SetNewWindow(&web) }.is_err() {
                    unsafe {
                        let _ = DestroyWindow(sheet.hwnd);
                    }
                    finish(&args);
                    return Ok(());
                }
                // WebView2 replaces the child web contents for the popup when
                // NewWindow is set, so its event handlers and resource filter go
                // on after that call and before the deferred navigation begins.
                // The child shares the page's scheme resources and navigation
                // lockdown, exactly as the Mac child uses the same configuration
                // and delegate. It never loads the parent document itself.
                let guarded = sheet
                    .shared
                    .upgrade()
                    .map(|shared| install_web_handlers(&shared, &web, String::new()));
                if !matches!(guarded, Some(Ok(()))) {
                    unsafe {
                        let _ = DestroyWindow(sheet.hwnd);
                    }
                    finish(&args);
                    return Ok(());
                }
                let weak = Rc::downgrade(&sheet);
                let closed = WindowCloseRequestedEventHandler::create(Box::new(move |_sender, _args| {
                    if let Some(sheet) = weak.upgrade() {
                        sheet.closing.set(true);
                        unsafe {
                            let _ = DestroyWindow(sheet.hwnd);
                        }
                    }
                    Ok(())
                }));
                let mut token = 0;
                let close_registered = unsafe { web.add_WindowCloseRequested(&closed, &mut token) };
                if close_registered.is_err() {
                    unsafe {
                        let _ = DestroyWindow(sheet.hwnd);
                    }
                    finish(&args);
                    return Ok(());
                }
                unsafe {
                    deferral.Complete()?;
                }
                Ok(())
            }))
        };
        let created = unsafe {
            environment10.CreateCoreWebView2ControllerWithOptions(hwnd, &options, &done)
        };
        if created.is_err() {
            unsafe {
                let _ = create_failed_deferral.Complete();
            }
        }
        created
    })();
    if started.is_err() {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
    started
}

/// The channel token, from OS entropy (the Mac reads /dev/urandom).
fn random_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    if unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.is_err() {
        return Err(Error::Unsupported("compat_entropy_unavailable"));
    }
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The whole content of a memory stream, from its start.
fn stream_bytes(stream: &IStream) -> Option<Vec<u8>> {
    unsafe {
        let mut size = 0u64;
        stream.Seek(0, STREAM_SEEK_END, Some(&mut size)).ok()?;
        stream.Seek(0, STREAM_SEEK_SET, None).ok()?;
        let mut bytes = vec![0u8; usize::try_from(size).ok()?];
        let mut read = 0u32;
        stream
            .Read(bytes.as_mut_ptr().cast(), bytes.len() as u32, Some(&mut read))
            .ok()
            .ok()?;
        bytes.truncate(read as usize);
        (!bytes.is_empty()).then_some(bytes)
    }
}

/// WebView2's preview of a view's pixels as PNG (physical pixels); `done`
/// gets the bytes, or `None` when WebView2 could not produce them.
fn capture_preview(
    web: &ICoreWebView2,
    done: impl FnOnce(Option<Vec<u8>>) + 'static,
) -> windows::core::Result<()> {
    let stream = unsafe { CreateStreamOnHGlobal(HGLOBAL::default(), true)? };
    let output = stream.clone();
    let handler = CapturePreviewCompletedHandler::create(Box::new(move |result| {
        done(result.ok().and_then(|_| stream_bytes(&output)));
        Ok(())
    }));
    unsafe {
        web.CapturePreview(
            COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
            &stream,
            &handler,
        )
    }
}

/// `png` cut to `rect` (view DIPs, top-left origin) at `scale` physical
/// pixels per DIP, re-encoded as PNG. The rect is clamped to the image.
fn crop_png(png: &[u8], rect: Rect, scale: f64) -> Option<Vec<u8>> {
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let input = mem_stream(png)?;
        let decoder = factory
            .CreateDecoderFromStream(&input, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut width, mut height) = (0u32, 0u32);
        frame.GetSize(&mut width, &mut height).ok()?;
        let edge = |v: f64, limit: u32| ((v * scale).round().max(0.) as u32).min(limit);
        let (left, top) = (edge(rect.x, width), edge(rect.y, height));
        let (right, bottom) = (edge(rect.x + rect.w, width), edge(rect.y + rect.h, height));
        if right <= left || bottom <= top {
            return None;
        }
        let clipper = factory.CreateBitmapClipper().ok()?;
        clipper
            .Initialize(
                &frame,
                &WICRect {
                    X: left as i32,
                    Y: top as i32,
                    Width: (right - left) as i32,
                    Height: (bottom - top) as i32,
                },
            )
            .ok()?;
        let output = CreateStreamOnHGlobal(HGLOBAL::default(), true).ok()?;
        let encoder = factory
            .CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())
            .ok()?;
        encoder.Initialize(&output, WICBitmapEncoderNoCache).ok()?;
        let mut target = None;
        encoder.CreateNewFrame(&mut target, std::ptr::null_mut()).ok()?;
        let target = target?;
        target.Initialize(None).ok()?;
        target.SetSize(right - left, bottom - top).ok()?;
        let mut format = frame.GetPixelFormat().ok()?;
        target.SetPixelFormat(&mut format).ok()?;
        target.WriteSource(&clipper, std::ptr::null()).ok()?;
        target.Commit().ok()?;
        encoder.Commit().ok()?;
        stream_bytes(&output)
    }
}

/// Physical pixels per DIP for `hwnd`'s monitor.
fn dpi_scale(hwnd: HWND) -> f64 {
    match unsafe { GetDpiForWindow(hwnd) } {
        0 => 1.,
        dpi => f64::from(dpi) / 96.,
    }
}

/// The part of `body` that `clip` leaves showing, in body coordinates.
fn panel_aperture(body: Rect, clip: Rect) -> Rect {
    let clip = clip.intersection(body);
    Rect::new(clip.x - body.x, clip.y - body.y, clip.w, clip.h)
}

/// The aperture's bottom corners are the panel's only where it reaches the
/// body's bottom edge; a body cut off by the dock viewport ends square.
fn aperture_radius(height: f64, aperture: Rect, radius: f64) -> f64 {
    if aperture.y + aperture.h >= height { radius } else { 0. }
}

/// Whether the keyboard focus is `hwnd` or one of its descendants.
fn focus_within(hwnd: HWND) -> bool {
    let mut window = unsafe { GetFocus() };
    while !window.is_invalid() {
        if window == hwnd {
            return true;
        }
        window = unsafe { GetParent(window) }.unwrap_or_default();
    }
    false
}

/// Whether `window` is inside a panel renderer (a `PMCompatDom` window).
fn in_panel_view(mut window: HWND) -> bool {
    while !window.is_invalid() {
        let mut class = [0u16; 32];
        let len = unsafe { GetClassNameW(window, &mut class) };
        if String::from_utf16_lossy(&class[..len.max(0) as usize]) == "PMCompatDom" {
            return true;
        }
        window = unsafe { GetParent(window) }.unwrap_or_default();
    }
    false
}

const EDITOR_SUBCLASS: usize = 0x504D_4344;

thread_local! {
    static SUBCLASSED: RefCell<BTreeSet<isize>> = const { RefCell::new(BTreeSet::new()) };
}

/// A press on the editor's own surface takes the keyboard back from a panel
/// renderer: GPUI only focuses its window on activation, and a WebView2
/// child keeps the focus it took on its last click otherwise.
fn return_focus_on_press(editor: HWND) {
    let fresh = SUBCLASSED.with(|set| set.borrow_mut().insert(editor.0 as isize));
    if fresh {
        unsafe {
            let _ = SetWindowSubclass(editor, Some(editor_subclass), EDITOR_SUBCLASS, 0);
        }
    }
}

unsafe extern "system" fn editor_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    if matches!(
        msg,
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_POINTERDOWN | WM_NCLBUTTONDOWN
    ) {
        let focus = unsafe { GetFocus() };
        if focus != hwnd && in_panel_view(focus) {
            unsafe {
                let _ = SetFocus(Some(hwnd));
            }
        }
    }
    if msg == WM_NCDESTROY {
        SUBCLASSED.with(|set| set.borrow_mut().remove(&(hwnd.0 as isize)));
        unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(editor_subclass), EDITOR_SUBCLASS);
        }
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// One visible (or warm) contribution's own rendering document.
struct PanelMirror {
    page: Box<MacDomHost>,
    sequence: u64,
    theme_applied: bool,
    custom_css_sent: bool,
    batches: VecDeque<(Batch, Option<u64>)>,
    canvases: BTreeMap<u64, CanvasFrame>,
}

impl PanelMirror {
    /// Theme, fonts and the realm's admitted batches the mirror has not
    /// seen, renumbered for its own document. Same as the Mac's.
    fn send_updates(
        &mut self,
        id: &str,
        feedback: &PanelFeedback,
        theme: Option<&(String, pm_design::Scheme)>,
        theme_revision: u64,
        custom_css: Option<&str>,
        fonts: &[PageFace],
    ) {
        if !self.custom_css_sent {
            self.custom_css_sent = self.page.send_custom_css(custom_css).is_ok();
        }
        if !self.theme_applied
            && let Some((css, scheme)) = theme
        {
            self.theme_applied = self
                .page
                .send_native_style(css, *scheme, Some(theme_revision))
                .is_ok();
        }
        if !fonts.is_empty() {
            let _ = self.page.add_fonts(fonts);
        }
        while let Some((batch, source)) = self.batches.front() {
            let mut batch = batch.clone();
            batch.seq = self.sequence + 1;
            batch.caused_by = feedback.local_input(Some(id), batch.caused_by);
            let event = json!({"kind":"batch", "panel":1, "batch":batch, "source_seq":source});
            if self.page.shared.send(event).is_err() {
                break;
            }
            self.sequence += 1;
            self.batches.pop_front();
        }
    }
}

/// The renderer state of a realm's stage page (`enable_panel_renderers`).
struct PanelRenderers {
    /// The editor window the renderers are child windows of.
    parent: HWND,
    document: PanelDocument,
    feedback: Rc<PanelFeedback>,
    views: BTreeMap<String, PanelMirror>,
    warm: WarmPanels<PanelMirror>,
    requested: Vec<(String, Rect, Rect)>,
    canvases: CanvasCache,
    fonts: BTreeMap<String, PageFace>,
    theme: Option<(String, pm_design::Scheme)>,
    theme_revision: u64,
    custom_css: Option<String>,
    /// The published document the renderers show (`doc_id`, `revision`).
    /// The Mac keys its bitmap cache by it; Windows keeps warm renderers
    /// live instead of bitmaps, so it is only recorded.
    revision: Option<(u64, u64)>,
}

/// A V8-owned DOM panel document in a WebView2, on the same contract as the
/// Mac's WKWebView host. The realm's own document stays hidden (the stage
/// page); with `enable_panel_renderers` each visible contribution shows in
/// a mirror `MacDomHost` installed as a clipped child of the editor window.
pub struct MacDomHost {
    shared: Rc<Shared>,
    hwnd: HWND,
    /// The page bundle, for the panel renderers this page seeds.
    page_bundle: String,
    renderers: Option<PanelRenderers>,
    /// A panel renderer: its document waits for its seed batch.
    mirror_source: bool,
    /// The editor window this panel renderer is a child of
    /// (`install_panel_below`).
    panel_parent: Option<HWND>,
    /// The body and clip the renderer shows, while it is attached.
    panel_frame: Option<(Rect, Rect)>,
    /// The window frame and region last applied (physical pixels), so an
    /// unchanged present costs nothing.
    placed: Cell<Option<([i32; 4], Option<[i32; 5]>)>>,
    fill: Option<[f64; 4]>,
    corner_radius: f64,
    /// Scroll-edge fades the Mac masks in; a window region is binary, so
    /// they are kept for parity only.
    body_fades: Vec<(Rect, [f64; 2])>,
}

impl MacDomHost {
    /// A store extension's document.
    pub fn new_store_remote_dom<M>(
        mtm: M,
        session: &pm_store_host::adapter::StoreSession,
        handler: Rc<dyn SyncHandler>,
        stores: &mut crate::StoreDataStores,
        page_bundle: &str,
    ) -> Result<Self> {
        let permissions = session
            .grants
            .iter()
            .filter_map(|p| serde_json::to_value(p).ok()?.as_str().map(str::to_owned))
            .collect();
        let trust = Trust::Store {
            extension: session.data_store.extension.as_str().into(),
            permissions,
        };
        Self::new_document(mtm, trust, handler, stores, page_bundle)
    }
    /// A dedicated document for `page_bundle`.
    pub fn new_remote_dom<M>(
        mtm: M,
        trust: Trust,
        handler: Rc<dyn SyncHandler>,
        stores: &mut crate::StoreDataStores,
        page_bundle: &str,
    ) -> Result<Self> {
        Self::new_document(mtm, trust, handler, stores, page_bundle)
    }

    fn new_document<M>(
        _mtm: M,
        trust: Trust,
        handler: Rc<dyn SyncHandler>,
        _stores: &mut crate::StoreDataStores,
        page_bundle: &str,
    ) -> Result<Self> {
        Self::open(trust, handler, page_bundle, None)
    }

    /// A document for `page_bundle`, in `environment` when one is given (a
    /// panel renderer shares its stage page's browser process), else in a
    /// new environment. Creation is asynchronous: the page loads when its
    /// controller lands, and events queue on the channel meanwhile.
    fn open(
        trust: Trust,
        handler: Rc<dyn SyncHandler>,
        page_bundle: &str,
        environment: Option<ICoreWebView2Environment>,
    ) -> Result<Self> {
        // No WebView2 runtime means no extension document at all — the same
        // failure message the visual viewer shows.
        let mut version = windows::core::PWSTR::null();
        match unsafe { GetAvailableCoreWebView2BrowserVersionString(None, &mut version) } {
            Ok(()) if !version.is_null() => {}
            _ => {
                return Err(Error::Unsupported(
                    "WebView2 runtime is not installed",
                ));
            }
        }
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let token = random_token()?;
        let shared = Rc::new(Shared {
            trust: trust.clone(),
            handler,
            channel: RefCell::new(crate::Channel::new(token, 1)),
            panels: RefCell::new(BTreeMap::new()),
            pending: RefCell::new(None),
            ready: Cell::new(false),
            closed: Cell::new(false),
            geometry_dirty: Cell::new(true),
            fonts: RefCell::new(BTreeMap::new()),
            canvases: RefCell::new(crate::canvas::CanvasResources::default()),
            environment: RefCell::new(None),
            web: RefCell::new(None),
            controller: RefCell::new(None),
            layouts: RefCell::default(),
            stale_layouts: RefCell::default(),
            retiring_layouts: RefCell::default(),
            visibility_sequence: Cell::new(0),
            overscan: RefCell::default(),
            slot_owner: RefCell::default(),
            slot_dom_ready: Cell::default(),
            slot_theme_applied: Cell::default(),
            slot_applied: Cell::default(),
            panel_feedback: RefCell::default(),
            slot_snapshot_pending: Cell::default(),
            slot_painted: Cell::default(),
            view_size: Cell::new((1, 1)),
            background: Cell::default(),
            build_snapshots: RefCell::default(),
            retired_snapshots: RefCell::default(),
            sheets: RefCell::default(),
        });
        let hwnd = hidden_hwnd()?;

        // The page the Mac loads: panel applier + panel layout + remote-dom
        // shell under the channel's nonce and CSP.
        let applier = format!(
            "{page_bundle}\n{}\n{}",
            include_str!("panel-layout.js"),
            crate::REMOTE_DOM_SHELL
        );
        let nonce = random_token()?;
        let html = crate::transport::page(
            &shared.channel.borrow().base(),
            &nonce,
            shared.channel.borrow().generation,
            &applier,
            &shared.trust,
        );

        if let Some(environment) = environment {
            start_controller(&shared, environment, hwnd, html)
                .map_err(|_| Error::Unsupported("compat_webview_environment"))?;
        } else {
            // Async environment/controller creation; the document loads when
            // the controller lands. Everything the handlers need is `shared`.
            let env_done = {
                let shared = shared.clone();
                CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
                    move |result, environment| {
                        if let Err(e) = &result {
                            eprintln!("compat dom: environment failed: {e}");
                        }
                        match environment {
                            Some(environment) if !shared.closed.get() => {
                                start_controller(&shared, environment, hwnd, html)
                            }
                            _ => Ok(()),
                        }
                    },
                ))
            };
            // The page talks to the host over `pmcompat://`; WebView2 only
            // issues subresource requests to a scheme declared on the
            // environment.
            let options_impl = webview2_com::CoreWebView2EnvironmentOptions::default();
            let scheme = webview2_com::CoreWebView2CustomSchemeRegistration::new(
                "pmcompat".to_string(),
            );
            unsafe {
                scheme.set_treat_as_secure(true);
                scheme.set_has_authority_component(true);
                scheme.set_allowed_origins(vec!["pmcompat://host".to_string()]);
                options_impl.set_scheme_registrations(vec![Some(scheme.into())]);
            }
            let environment_options: ICoreWebView2EnvironmentOptions = options_impl.into();
            unsafe {
                CreateCoreWebView2EnvironmentWithOptions(
                    None,
                    None,
                    &environment_options,
                    &env_done,
                )
                .map_err(|_| Error::Unsupported("compat_webview_environment"))?;
            }
        }
        Ok(Self {
            shared,
            hwnd,
            page_bundle: page_bundle.to_owned(),
            renderers: None,
            mirror_source: false,
            panel_parent: None,
            panel_frame: None,
            placed: Cell::default(),
            fill: None,
            corner_radius: 0.,
            body_fades: Vec::new(),
        })
    }

    /// Resolved theme tokens, including accessibility, from the owning shell.
    pub fn update_native_style(
        &self,
        light: &pm_design::Tokens,
        dark: &pm_design::Tokens,
        scheme: pm_design::Scheme,
    ) -> Result<()> {
        let css = crate::native_style::stylesheet(light, dark);
        self.send_native_style(&css, scheme, None)
    }
    /// The stylesheet for this page and every panel renderer it seeds. A
    /// changed sheet bumps the theme revision the renderers acknowledge.
    pub fn update_renderer_style(&mut self, css: &str, scheme: pm_design::Scheme) {
        if let Some(renderers) = self.renderers.as_mut() {
            if renderers
                .theme
                .as_ref()
                .is_none_or(|(previous, appearance)| previous != css || *appearance != scheme)
            {
                renderers.theme_revision += 1;
            }
            renderers.theme = Some((css.to_owned(), scheme));
            for mirror in renderers
                .views
                .values_mut()
                .chain(renderers.warm.panes().map(|(_, pane)| pane))
            {
                mirror.theme_applied = mirror
                    .page
                    .send_native_style(css, scheme, Some(renderers.theme_revision))
                    .is_ok();
            }
        }
        let _ = self.set_native_style(css, scheme);
    }
    /// Reuse a generated sheet across every rendering document in a window.
    pub fn set_native_style(&self, css: &str, scheme: pm_design::Scheme) -> Result<()> {
        self.send_native_style(css, scheme, None)
    }
    fn send_native_style(
        &self,
        css: &str,
        scheme: pm_design::Scheme,
        revision: Option<u64>,
    ) -> Result<()> {
        self.shared.send(json!({
            "kind": "theme",
            "css": css,
            "snapshot_revision": revision,
            "scheme": if scheme == pm_design::Scheme::Dark { "dark" } else { "light" },
        }))
    }
    /// Send one custom stylesheet through the remote-DOM channel. The page
    /// installs it as `pm-agent-custom-css`; an empty sheet removes it.
    fn send_custom_css(&self, css: Option<&str>) -> Result<()> {
        let normalized = css.map(str::trim).filter(|s| !s.is_empty());
        self.shared.send(json!({
            "kind": "custom_css",
            "css": normalized.unwrap_or(""),
        }))
    }

    /// Injects or removes custom CSS across this page and every live or warm
    /// panel renderer. Mirrors resend it when the sheet changes.
    pub fn set_custom_css(&mut self, css: Option<&str>) {
        let normalized = css
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Some(renderers) = self.renderers.as_mut() {
            let changed = renderers.custom_css != normalized;
            renderers.custom_css = normalized.clone();
            if changed {
                for mirror in renderers
                    .views
                    .values_mut()
                    .chain(renderers.warm.panes().map(|(_, pane)| pane))
                {
                    mirror.custom_css_sent = mirror
                        .page
                        .send_custom_css(normalized.as_deref())
                        .is_ok();
                }
            }
        }
        let _ = self.send_custom_css(normalized.as_deref());
    }
    /// Read exactly one rendered page node; nothing supplied by an extension
    /// or caller executes. Invoke on the main thread and poll the ticket.
    pub fn inspect_capture(
        &self,
        generation: Generation,
        selector: &str,
        value: bool,
    ) -> Result<CaptureTicket<Value>> {
        if generation != self.generation() {
            return Err(Error::StaleGeneration);
        }
        if !self.shared.ready.get() {
            return Err(Error::Backpressure);
        }
        if selector.len() > 4096 {
            return Err(Error::InvalidRequest);
        }
        let selector = serde_json::to_string(selector).map_err(|_| Error::InvalidRequest)?;
        let property = if value { "value" } else { "textContent" };
        let source = format!(
            "(()=>{{const nodes=document.querySelectorAll({selector});if(nodes.length!==1)throw Error('capture requires exactly one node');return JSON.stringify(nodes[0].{property})}})()"
        );
        Ok(self.evaluate_json(generation, &source))
    }
    /// One contributed panel's text and controls, as `get_panel_state` reads
    /// it. Same fixed script as the Mac.
    pub fn read_contribution(&self, panel: &str) -> Result<CaptureTicket<Value>> {
        let generation = self.generation();
        if !self.shared.ready.get() {
            return Err(Error::Backpressure);
        }
        if panel.len() > 512 {
            return Err(Error::InvalidRequest);
        }
        let id = serde_json::to_string(panel).map_err(|_| Error::InvalidRequest)?;
        Ok(self.evaluate_json(generation, &READ_CONTRIBUTION.replace("$ID", &id)))
    }
    /// Debug reviews: run `source` in the page and hand back its JSON text.
    #[doc(hidden)]
    pub fn review_eval(&self, source: &str) -> CaptureTicket<Value> {
        self.evaluate_json(self.shared.channel.borrow().generation, source)
    }
    /// Runs one of this crate's fixed scripts, which returns JSON text.
    fn evaluate_json(&self, generation: Generation, source: &str) -> CaptureTicket<Value> {
        let (sender, ticket) = crate::capture::ticket();
        let Some(web) = self.shared.web.borrow().clone() else {
            return ticket;
        };
        let shared = self.shared.clone();
        let callback = ExecuteScriptCompletedHandler::create(Box::new(
            move |_result, json_text| {
                let result =
                    if shared.closed.get() || shared.channel.borrow().generation != generation {
                        Err(Error::StaleGeneration)
                    } else {
                        // ExecuteScript's result is itself a JSON string:
                        // "null" on a thrown script, "\"…\"" on success.
                        let text = json_text;
                        match serde_json::from_str::<Value>(&text) {
                            Ok(Value::String(inner)) => serde_json::from_str(&inner)
                                .map_err(|_| Error::InvalidRequest),
                            _ => Err(Error::InvalidRequest),
                        }
                    };
                let _ = sender.try_send(result);
                Ok(())
            },
        ));
        unsafe {
            if let Err(e) = web.ExecuteScript(PCWSTR(HSTRING::from(source).as_ptr()), &callback)
            {
                eprintln!("compat dom: ExecuteScript failed: {e}");
            }
        }
        ticket
    }
    /// WebView2's own preview of this rendering document, as PNG in physical
    /// pixels. The app owns full-window captures.
    pub fn capture_png(&self, generation: Generation) -> Result<CaptureTicket<Vec<u8>>> {
        if generation != self.generation() {
            return Err(Error::StaleGeneration);
        }
        self.snapshot(generation, None)
    }
    /// The page's pixels inside `rect` (window points, top-left origin): one
    /// panel's body, as WebView2 draws it. With panel renderers on, the
    /// renderer showing that body answers from its own origin.
    pub fn capture_rect_png(&self, rect: Rect) -> Result<CaptureTicket<Vec<u8>>> {
        if !(rect.w > 0. && rect.h > 0.) {
            return Err(Error::InvalidRequest);
        }
        let shown = self.renderers.as_ref().and_then(|renderers| {
            renderers.views.values().find(|mirror| {
                mirror.page.panel_frame.is_some_and(|(body, _)| {
                    [body.x - rect.x, body.y - rect.y, body.w - rect.w, body.h - rect.h]
                        .iter()
                        .all(|d| d.abs() <= 0.5)
                })
            })
        });
        if let Some(mirror) = shown {
            return mirror.page.capture_rect_png(Rect::new(0., 0., rect.w, rect.h));
        }
        // A panel renderer's view starts at its body's origin.
        let crop = if self.panel_parent.is_some() {
            Rect::new(0., 0., rect.w, rect.h)
        } else {
            rect
        };
        self.snapshot(self.generation(), Some(crop))
    }
    /// One panel's pixels inside `rect` (window points, top-left origin):
    /// captures the per-panel renderer when panel renderers are active,
    /// otherwise crops the shared page at `rect`.
    pub fn capture_panel_png(&self, panel: &str, rect: Rect) -> Result<CaptureTicket<Vec<u8>>> {
        if let Some(renderers) = &self.renderers {
            let mirror = renderers.views.get(panel).ok_or(Error::Backpressure)?;
            if !mirror.page.panel_is_attached() {
                return Err(Error::Backpressure);
            }
            return mirror.page.capture_rect_png(rect);
        }
        self.capture_rect_png(rect)
    }

    /// Whether `capture_panel_png(panel, rect)` has an attached, painted,
    /// current renderer for `panel` at `rect`.
    pub fn panel_capture_ready(&self, panel: &str, rect: Rect) -> bool {
        if let Some(renderers) = &self.renderers {
            return renderers.views.get(panel).is_some_and(|mirror| {
                mirror.page.shared.ready.get()
                    && mirror.batches.is_empty()
                    && mirror.page.panel_is_attached()
                    && mirror
                        .page
                        .panel_frame
                        .is_some_and(|(body, _)| body.w == rect.w && body.h == rect.h)
            });
        }
        self.shared.ready.get()
    }

    /// A preview of the view, cut to `crop` (view DIPs) when given.
    fn snapshot(&self, generation: Generation, crop: Option<Rect>) -> Result<CaptureTicket<Vec<u8>>> {
        if !self.shared.ready.get() {
            return Err(Error::Backpressure);
        }
        let (Some(web), Some(controller)) = (
            self.shared.web.borrow().clone(),
            self.shared.controller.borrow().clone(),
        ) else {
            return Err(Error::Backpressure);
        };
        // Physical pixels per page point, as WebView2 rasterizes the view.
        let scale = controller
            .cast::<ICoreWebView2Controller3>()
            .ok()
            .and_then(|controller| {
                let mut scale = 0.;
                unsafe { controller.RasterizationScale(&mut scale) }.ok()?;
                Some(scale)
            })
            .filter(|scale| *scale > 0.)
            .unwrap_or(1.);
        let (sender, ticket) = crate::capture::ticket();
        let shared = self.shared.clone();
        capture_preview(&web, move |png| {
            let result = if shared.closed.get() || shared.channel.borrow().generation != generation
            {
                Err(Error::StaleGeneration)
            } else {
                png.and_then(|png| match crop {
                    Some(rect) => crop_png(&png, rect, scale),
                    None => Some(png),
                })
                .ok_or(Error::Unsupported("WebView2 preview failed"))
            };
            let _ = sender.try_send(result);
        })
        .map_err(|_| Error::Unsupported("WebView2 preview failed"))?;
        Ok(ticket)
    }
    /// Faces for the page's text layout: each new one is served by the `font`
    /// route; the page answers `HostEvent::FontsLoaded` once they are.
    pub fn add_fonts(&mut self, faces: &[PageFace]) -> Result<()> {
        if let Some(renderers) = self.renderers.as_mut() {
            renderers
                .fonts
                .extend(faces.iter().map(|face| (face.key(), face.clone())));
        }
        let mut added = vec![];
        for face in faces {
            let key = face.key();
            if self.shared.fonts.borrow().contains_key(&key) {
                continue;
            }
            self.shared
                .fonts
                .borrow_mut()
                .insert(key.clone(), face.bytes.clone());
            added.push(json!({"family":face.family,"weight":face.weight,
                "style":if face.italic {"italic"} else {"normal"},"key":key}));
        }
        if added.is_empty() {
            return Ok(());
        }
        self.shared.send(json!({"kind":"fonts","faces":added}))
    }
    /// Keep the caller's frame on Backpressure; the page releases resources
    /// only after decoding and replacing its bitmap.
    pub fn present_canvas(&mut self, panel: PanelId, frame: &CanvasFrame) -> Result<()> {
        self.check(frame.generation, panel)?;
        if !self.shared.ready.get() {
            return Err(Error::Backpressure);
        }
        if let Some(renderers) = self.renderers.as_mut() {
            renderers.canvases.update(frame);
            for mirror in renderers
                .views
                .values_mut()
                .chain(renderers.warm.panes().map(|(_, pane)| pane))
            {
                mirror.canvases.insert(frame.node, frame.clone());
            }
        }
        let resource = self.shared.canvases.borrow_mut().insert(frame)?;
        let result = self.shared.send(json!({"kind":"canvas","panel":panel,
            "node":frame.node,"dom_sequence":frame.dom_sequence,"resource":resource,
            "width":frame.width,"height":frame.height}));
        if result.is_err() {
            self.shared.canvases.borrow_mut().remove(resource)?;
        }
        result
    }
    /// Keep this page as the stage (its contributions unpainted) and render
    /// visible contributions in independent, clipped child windows of
    /// `editor`, each its own document of the same realm. `parent` is the
    /// editor window on Windows too; the snapshot cache has no Windows use.
    pub fn enable_panel_renderers(
        &mut self,
        _parent: &isize,
        editor: &isize,
        _snapshots: crate::PanelSnapshotCache,
    ) {
        let feedback = Rc::new(PanelFeedback::new(self.shared.handler.clone()));
        self.shared.panel_feedback.replace(Some(feedback.clone()));
        if self.shared.ready.get() {
            let _ = self.shared.send(json!({"kind": "panel_stage", "panel": 0}));
        }
        let parent = HWND(*editor as *mut _);
        return_focus_on_press(parent);
        self.renderers = Some(PanelRenderers {
            parent,
            document: PanelDocument::default(),
            feedback,
            views: BTreeMap::new(),
            warm: WarmPanels::default(),
            requested: Vec::new(),
            canvases: CanvasCache::default(),
            fonts: BTreeMap::new(),
            theme: None,
            theme_revision: 0,
            custom_css: None,
            revision: None,
        });
    }

    /// The published document the renderers show. The Mac drops its cached
    /// panel bitmaps on a new revision; Windows caches none, so it records it.
    pub fn set_panel_document_revision(&mut self, revision: Option<(u64, u64)>) {
        if let Some(renderers) = self.renderers.as_mut() {
            renderers.revision = revision;
        }
    }

    pub fn present_panel_renderers(&mut self, placements: &[(String, Rect, Rect)]) -> bool {
        self.present_dock_panel_renderers(placements, &[], self.fill, self.corner_radius)
    }

    /// Show each `(panel, body, clip)` placement (window points) in its
    /// renderer, retire renderers no longer shown to the warm cache, and
    /// reveal warm ones shown again. Whether any view moved, appeared or
    /// went. A placement without a renderer yet asks for one
    /// (`GeometryChanged`); `service_panel_renderers` creates it.
    pub fn present_dock_panel_renderers(
        &mut self,
        placements: &[(String, Rect, Rect)],
        fades: &[(String, [f64; 2])],
        fill: Option<[f64; 4]>,
        radius: f64,
    ) -> bool {
        let Some(renderers) = self.renderers.as_mut() else {
            return false;
        };
        let changed = renderers.requested != placements;
        if changed {
            renderers.requested = placements.to_vec();
        }
        let now = std::time::Instant::now();
        let shown = |id: &str| {
            placements
                .iter()
                .any(|(panel, _, clip)| panel == id && clip.w > 0. && clip.h > 0.)
        };
        let retired: Vec<_> = renderers
            .views
            .keys()
            .filter(|id| !shown(id))
            .cloned()
            .collect();
        let mut presented = !retired.is_empty();
        for id in retired {
            if let Some(mut mirror) = renderers.views.remove(&id) {
                mirror.page.detach_panel_view();
                renderers.feedback.retired(&id);
                renderers.warm.retain(id, mirror, now);
            }
        }
        let mut missing = false;
        for (id, body, clip) in placements {
            if clip.w <= 0. || clip.h <= 0. {
                continue;
            }
            if !renderers.views.contains_key(id)
                && let Some(mirror) = renderers.warm.reveal(id, now)
            {
                renderers.feedback.opening(id);
                renderers.views.insert(id.clone(), mirror);
            }
            let Some(mirror) = renderers.views.get_mut(id) else {
                missing = true;
                continue;
            };
            let fade = fades
                .iter()
                .find(|(owner, _)| owner == id)
                .map_or([0., 0.], |(_, fade)| *fade);
            mirror.page.set_body_fades(
                (fade != [0., 0.])
                    .then(|| (panel_aperture(*body, *clip), fade))
                    .into_iter()
                    .collect(),
            );
            mirror.page.set_fill(fill);
            mirror.page.set_corner_radius(radius);
            // Presenting an unchanged placement is free, and a DPI change
            // moves the view even when the points did not.
            let dirty = mirror.page.composition_dirty();
            let attached = mirror.page.panel_is_attached();
            if mirror.page.present_panel_view(id, *body, *clip).is_ok() {
                let now_attached = mirror.page.panel_is_attached();
                if now_attached {
                    renderers.feedback.place(id, (body.x, body.y));
                }
                presented |= attached != now_attached || (changed || dirty) && now_attached;
            }
        }
        if changed && (missing || renderers.warm.next_expiry().is_some()) {
            self.shared.handler.event(HostEvent::GeometryChanged);
        }
        presented
    }

    /// No NSView on Windows.
    pub fn accessibility_view(&self) -> isize {
        0
    }
    /// Keep the stage document's window under the editor's container, hidden,
    /// so it dies with the window. Its pixels never show: the panel
    /// renderers show its contributions.
    pub fn install_below(&self, container: &isize, _gpui: &isize) {
        let parent = HWND(*container as *mut _);
        unsafe {
            let mut style = WINDOW_STYLE(GetWindowLongW(self.hwnd, GWL_STYLE) as u32);
            style &= !WS_POPUP;
            style |= WS_CHILD;
            SetWindowLongW(self.hwnd, GWL_STYLE, style.0 as i32);
            let _ = SetParent(self.hwnd, Some(parent));
        }
    }
    /// The renderer document showing panel `id`, for review probes.
    pub fn panel_probe(&self, id: &str) -> Option<&MacDomHost> {
        self.renderers
            .as_ref()?
            .views
            .get(id)
            .map(|mirror| &*mirror.page)
    }
    pub fn panel_bitmap_ready(&self, _id: &str, _body: Rect) -> bool {
        false
    }
    pub fn warm_panels(&self) -> Vec<(String, std::time::Instant)> {
        self.renderers.as_ref().map_or_else(Vec::new, |renderers| {
            renderers
                .warm
                .ids_and_deadlines()
                .map(|(id, deadline)| (id.to_owned(), deadline))
                .collect()
        })
    }
    pub fn evict_warm_panel(&mut self, id: &str) {
        if let Some(renderers) = &mut self.renderers {
            renderers.warm.remove(id);
        }
    }
    pub fn next_panel_expiry(&self) -> Option<std::time::Instant> {
        self.renderers.as_ref()?.warm.next_expiry()
    }

    /// Seed a renderer for each newly requested panel from the current
    /// admitted document, and feed every renderer the batches, theme, fonts
    /// and canvas frames it has not seen. No renderer runs an extension
    /// module or creates another execution realm.
    pub fn service_panel_renderers(&mut self) {
        let Some(renderers) = self.renderers.as_mut() else {
            return;
        };
        renderers.warm.expire(std::time::Instant::now());
        let mut seed = None;
        let fonts: Vec<_> = renderers.fonts.values().cloned().collect();
        let environment = self.shared.environment.borrow().clone();
        for (id, body, clip) in &renderers.requested {
            if clip.w <= 0. || clip.h <= 0. || renderers.views.contains_key(id) {
                continue;
            }
            let Some(snapshot) = seed.get_or_insert_with(|| renderers.document.snapshot()) else {
                continue;
            };
            let handler = Rc::new(PanelPageEvents {
                owner: id.clone(),
                feedback: renderers.feedback.clone(),
            });
            let Ok(mut page) = Self::open(
                self.shared.trust.clone(),
                handler,
                &self.page_bundle,
                environment.clone(),
            ) else {
                continue;
            };
            page.mirror_source = true;
            page.install_panel_below(renderers.parent);
            if page
                .create(PanelSpec {
                    id: 1,
                    label: id.clone(),
                })
                .is_err()
            {
                continue;
            }
            // The page's first delivery stays hidden until it paints the
            // current owner. Input routing stays distinct for every pane.
            let viewport = Rect::new(0., 0., body.w, body.h);
            let _ = page.attach(
                1,
                PanelSlot {
                    bounds: viewport,
                    clip: viewport,
                },
            );
            if page.shared.queue_document().is_err() || page.prepare_panel_document(id).is_err() {
                continue;
            }
            let template = Batch {
                version: snapshot.version,
                session: snapshot.session.clone(),
                seq: snapshot.seq,
                caused_by: None,
                ops: Vec::new(),
            };
            let mut batches = VecDeque::new();
            let mut operations = Vec::new();
            let mut size = 0;
            for op in &snapshot.ops {
                let bytes = serde_json::to_vec(op).map_or(0, |bytes| bytes.len() + 1);
                if (size + bytes > crate::MAX_MESSAGE_BYTES - 4096 || operations.len() >= 8192)
                    && !operations.is_empty()
                {
                    batches.push_back((
                        Batch {
                            ops: std::mem::take(&mut operations),
                            ..template.clone()
                        },
                        None,
                    ));
                    size = 0;
                }
                operations.push(op.clone());
                size += bytes;
            }
            batches.push_back((
                Batch {
                    ops: operations,
                    ..template
                },
                Some(snapshot.seq),
            ));
            renderers.feedback.new_document(id);
            renderers.feedback.opening(id);
            let mut mirror = PanelMirror {
                page: Box::new(page),
                sequence: 0,
                theme_applied: false,
                custom_css_sent: false,
                batches,
                canvases: renderers
                    .canvases
                    .frames()
                    .map(|frame| (frame.node, frame.clone()))
                    .collect(),
            };
            mirror.send_updates(
                id,
                &renderers.feedback,
                renderers.theme.as_ref(),
                renderers.theme_revision,
                renderers.custom_css.as_deref(),
                &fonts,
            );
            renderers.views.insert(id.clone(), mirror);
        }
        for (id, mirror) in renderers
            .views
            .iter_mut()
            .map(|(id, pane)| (id.as_str(), pane))
            .chain(renderers.warm.panes())
        {
            if !mirror.page.shared.ready.get() || mirror.page.prepare_panel_document(id).is_err() {
                continue;
            }
            mirror.send_updates(
                id,
                &renderers.feedback,
                renderers.theme.as_ref(),
                renderers.theme_revision,
                renderers.custom_css.as_deref(),
                &fonts,
            );
            if mirror.batches.is_empty() {
                mirror.canvases.retain(|_, frame| {
                    let mut local = frame.clone();
                    local.dom_sequence = mirror.sequence;
                    mirror.page.present_canvas(1, &local).is_err()
                });
            }
        }
    }

    /// Make this document a panel renderer: a child window of `editor`,
    /// shown but clipped to nothing until its first present places it.
    fn install_panel_below(&mut self, editor: HWND) {
        unsafe {
            let mut style = WINDOW_STYLE(GetWindowLongW(self.hwnd, GWL_STYLE) as u32);
            style &= !WS_POPUP;
            style |= WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;
            SetWindowLongW(self.hwnd, GWL_STYLE, style.0 as i32);
            let _ = SetParent(self.hwnd, Some(editor));
        }
        self.panel_parent = Some(editor);
        self.hide_view();
    }

    pub fn panel_is_attached(&self) -> bool {
        self.panel_frame.is_some() && self.shared.slot_painted.get()
    }

    /// Stop showing the renderer, keeping its document running (warm).
    pub fn detach_panel_view(&mut self) {
        if self.panel_frame.take().is_some() {
            self.release_keyboard();
        }
        self.hide_view();
    }

    /// Clip the view to nothing: its window stays shown, so WebView2 keeps
    /// painting it and its first frame is ready when it attaches.
    fn hide_view(&self) {
        // The stage page's window is never shown, clipped or not.
        if self.panel_parent.is_none()
            || self.placed.get().is_some_and(|(_, region)| region.is_none())
        {
            return;
        }
        let frame = self.placed.get().map_or([0, 0, 1, 1], |(frame, _)| frame);
        unsafe {
            let _ = SetWindowRgn(self.hwnd, Some(CreateRectRgn(0, 0, 0, 0)), true);
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
        self.placed.set(Some((frame, None)));
    }

    /// Hand the keyboard back to the editor if it is inside this renderer.
    fn release_keyboard(&self) {
        if let Some(parent) = self.panel_parent
            && focus_within(self.hwnd)
        {
            unsafe {
                let _ = SetFocus(Some(parent));
            }
        }
    }

    /// Point this renderer's document at panel `id`: only that contribution
    /// shows, filling the view, and it waits for its seed.
    fn prepare_panel_document(&self, id: &str) -> Result<()> {
        if self.shared.slot_owner.borrow().as_deref() != Some(id) {
            self.hide_view();
            self.shared.send(json!({
                "kind": "panel_slot", "panel": 0, "id": id, "wait_for_seed": self.mirror_source
            }))?;
            self.shared.slot_owner.replace(Some(id.to_owned()));
            self.shared.slot_dom_ready.set(false);
            self.shared.slot_snapshot_pending.set(false);
            self.shared.slot_painted.set(false);
            self.shared.slot_applied.set(0);
        }
        Ok(())
    }

    /// Once the owner's DOM is in place, wait for WebView2 to produce a
    /// frame (a preview completes only after one) before the view shows.
    fn prime_panel_pixels(&self, id: &str) {
        if !self.shared.slot_dom_ready.get() || self.shared.slot_snapshot_pending.replace(true) {
            return;
        }
        let Some(web) = self.shared.web.borrow().clone() else {
            self.shared.slot_snapshot_pending.set(false);
            return;
        };
        let id = id.to_owned();
        let shared = self.shared.clone();
        let painted = move |_: Option<Vec<u8>>| {
            if shared.closed.get() || shared.slot_owner.borrow().as_deref() != Some(id.as_str()) {
                return;
            }
            shared.slot_snapshot_pending.set(false);
            // A failed preview still shows the page: it would only fail
            // again, and the view must not stay blank for good.
            shared.slot_painted.set(true);
            shared.geometry_dirty.set(true);
            shared.handler.event(HostEvent::GeometryChanged);
        };
        if capture_preview(&web, painted).is_err() {
            self.shared.slot_snapshot_pending.set(false);
        }
    }

    /// Place the renderer on `body` (window points) and clip it to what
    /// `clip` leaves of it, ending in the panel's rounded bottom corners.
    /// WebView2 has its own viewport and cannot spill into another panel or
    /// its header.
    pub fn present_panel_view(&mut self, id: &str, body: Rect, clip: Rect) -> Result<()> {
        if !body.valid() || !clip.valid() {
            return Err(Error::InvalidGeometry);
        }
        let Some(parent) = self.panel_parent else {
            return Err(Error::InvalidGeometry);
        };
        let scale = dpi_scale(parent);
        let px = |v: f64| (v * scale).round() as i32;
        let frame = [
            px(body.x),
            px(body.y),
            px(body.x + body.w) - px(body.x),
            px(body.y + body.h) - px(body.y),
        ];
        if self.shared.view_size.get() != (frame[2], frame[3]) {
            self.shared.view_size.set((frame[2], frame[3]));
            self.shared.sync_controller();
        }
        if !self.shared.ready.get() {
            return Ok(());
        }
        self.prepare_panel_document(id)?;
        let aperture = panel_aperture(body, clip);
        let showing = self.shared.slot_painted.get() && aperture.w > 0. && aperture.h > 0.;
        let region = showing.then(|| {
            let radius = aperture_radius(body.h, aperture, self.corner_radius);
            [
                px(aperture.x),
                px(aperture.y),
                px(aperture.x + aperture.w),
                px(aperture.y + aperture.h),
                px(radius),
            ]
        });
        if self.placed.get() != Some((frame, region)) {
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_BOTTOM),
                    frame[0],
                    frame[1],
                    frame[2],
                    frame[3],
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                let shape = match region {
                    Some([l, t, r, b, radius]) if radius > 0 => {
                        let rounded = CreateRoundRectRgn(l, t, r + 1, b + 1, radius * 2, radius * 2);
                        let square_top = CreateRectRgn(l, t, r, (b - radius).max(t));
                        CombineRgn(Some(rounded), Some(rounded), Some(square_top), RGN_OR);
                        let _ = DeleteObject(square_top.into());
                        rounded
                    }
                    Some([l, t, r, b, _]) => CreateRectRgn(l, t, r, b),
                    None => CreateRectRgn(0, 0, 0, 0),
                };
                // The window owns the region from here on.
                let _ = SetWindowRgn(self.hwnd, Some(shape), true);
            }
            self.placed.set(Some((frame, region)));
        }
        if showing {
            self.panel_frame = Some((body, clip));
        } else {
            if self.panel_frame.take().is_some() {
                self.release_keyboard();
            }
            if !self.shared.slot_painted.get() {
                self.prime_panel_pixels(id);
            }
        }
        Ok(())
    }

    /// The continuous radius of the body's bottom corners: a panel's body
    /// ends in the panel's own rounded corners.
    pub fn set_corner_radius(&mut self, radius: f64) {
        if self.corner_radius != radius {
            self.corner_radius = radius;
            self.shared.geometry_dirty.set(true);
        }
    }
    pub fn set_regions_with_transparent_overlays(
        &mut self,
        panels: Vec<Rect>,
        overlays: Vec<Rect>,
    ) -> Result<()> {
        if panels.len() + overlays.len() > 256
            || panels.iter().chain(&overlays).any(|r| !r.valid())
        {
            return Err(Error::InvalidGeometry);
        }
        Ok(())
    }
    pub fn set_content_regions(&mut self, _content: Option<Vec<Rect>>) -> Result<()> {
        Ok(())
    }
    pub fn ground_covers(&self, _x: f64, _y: f64) -> bool {
        false
    }
    pub fn set_bodies(&mut self, _bodies: Vec<(String, Rect)>) {}
    pub fn set_body_fades(&mut self, fades: Vec<(Rect, [f64; 2])>) {
        self.body_fades = fades;
    }
    /// The panels' colour under the page (sRGB, 0–1): the WebView2's
    /// default background, shown before and under the page's own paint.
    pub fn set_fill(&mut self, fill: Option<[f64; 4]>) {
        if self.fill != fill {
            self.fill = fill;
            self.shared.background.set(fill);
            self.shared.sync_controller();
        }
    }
    /// A closed panel's warm renderer and build capture go with it. The
    /// capture's allocation is retired rather than freed so its handle value
    /// cannot become another capture's cache key.
    pub fn forget_panel_snapshot(&mut self, id: &str) {
        if let Some(renderers) = &mut self.renderers {
            renderers.warm.remove(id);
        }
        retire_build_snapshot(&self.shared, id);
    }
    pub fn finish_panel_build(&mut self, id: &str) {
        retire_build_snapshot(&self.shared, id);
    }
    /// WebView2's asynchronous panel-build capture, cached by commit and
    /// reveal alpha as the Mac's WK snapshot cache is. The image handle is a
    /// boxed PNG byte vector owned here; the shell only reads it.
    pub fn panel_build_snapshot(
        &mut self,
        id: &str,
        revision: u64,
        live_alpha: f32,
    ) -> (bool, Option<(Rect, *mut std::ffi::c_void)>) {
        let alpha = live_alpha.to_bits();
        let current = self
            .shared
            .build_snapshots
            .borrow()
            .get(id)
            .is_some_and(|s| s.revision == revision && s.live_alpha == alpha);
        if !current {
            retire_build_snapshot(&self.shared, id);
            self.shared.build_snapshots.borrow_mut().insert(
                id.to_owned(),
                BuildSnapshot {
                    revision,
                    live_alpha: alpha,
                    rect: Rect::default(),
                    png: None,
                    capturing: false,
                    complete: false,
                },
            );
        }
        if let Some((rect, ptr)) = self.shared.build_snapshots.borrow().get(id).and_then(|s| {
            s.complete.then(|| {
                (
                    s.rect,
                    s.png
                        .as_deref()
                        .map(|png| png as *const Vec<u8> as *mut std::ffi::c_void),
                )
            })
        }) {
            return (true, ptr.map(|ptr| (rect, ptr)));
        }
        if self
            .shared
            .build_snapshots
            .borrow()
            .get(id)
            .is_some_and(|s| s.capturing)
        {
            return (false, None);
        }

        let source = if let Some(renderers) = self.renderers.as_ref() {
            // In renderer mode the hidden stage is never a fallback: only the
            // panel's own mirror holds the pixels the person sees.
            let Some(mirror) = renderers.views.get(id) else {
                return (false, None);
            };
            let web = mirror.page.shared.web.borrow().clone();
            let controller = mirror.page.shared.controller.borrow().clone();
            let (Some(web), Some(controller)) = (web, controller) else {
                return (false, None);
            };
            let rect = mirror
                .page
                .panel_frame
                .map(|(body, _)| body)
                .unwrap_or_default();
            Some((web, controller, rect, None))
        } else {
            let rect = self
                .shared
                .layouts
                .borrow()
                .get(id)
                .map(|(_, rect, _)| *rect)
                .unwrap_or_default();
            match (
                self.shared.web.borrow().clone(),
                self.shared.controller.borrow().clone(),
            ) {
                (Some(web), Some(controller)) => Some((web, controller, rect, Some(rect))),
                _ => None,
            }
        };
        let Some((web, controller, rect, crop)) = source else {
            return (false, None);
        };
        let scale = controller
            .cast::<ICoreWebView2Controller3>()
            .ok()
            .and_then(|controller| {
                let mut scale = 0.;
                unsafe { controller.RasterizationScale(&mut scale) }.ok()?;
                Some(scale)
            })
            .filter(|scale| *scale > 0.)
            .unwrap_or(1.);
        if let Some(entry) = self.shared.build_snapshots.borrow_mut().get_mut(id) {
            entry.rect = rect;
            entry.capturing = true;
        }
        let shared = self.shared.clone();
        let id_owned = id.to_owned();
        let result = capture_preview(&web, move |png| {
            let png = png.and_then(|png| match crop {
                Some(rect) => crop_png(&png, rect, scale),
                None => Some(png),
            });
            let mut snapshots = shared.build_snapshots.borrow_mut();
            let Some(entry) = snapshots.get_mut(&id_owned) else {
                return;
            };
            if entry.revision != revision || entry.live_alpha != alpha {
                return;
            }
            entry.capturing = false;
            entry.complete = true;
            if let Some(png) = png {
                entry.png = Some(Box::new(png));
            }
            drop(snapshots);
            shared.geometry_dirty.set(true);
            shared.handler.event(HostEvent::GeometryChanged);
        });
        if result.is_err()
            && let Some(entry) = self.shared.build_snapshots.borrow_mut().get_mut(id)
        {
            entry.capturing = false;
            entry.complete = true;
        }
        (false, None)
    }
    /// Whether panel `id` shows in its renderer at `rect`'s size.
    pub fn panel_layout_applied(&self, id: &str, rect: Rect) -> bool {
        self.renderers.as_ref().is_some_and(|renderers| {
            renderers.views.get(id).is_some_and(|mirror| {
                mirror.page.panel_is_attached()
                    && mirror
                        .page
                        .panel_frame
                        .is_some_and(|(body, _)| body.w == rect.w && body.h == rect.h)
            })
        })
    }
    pub fn place_panels(
        &mut self,
        _panels: Vec<(String, Rect)>,
        _freeze: &std::collections::BTreeSet<String>,
    ) -> Result<()> {
        Ok(())
    }
    pub fn panel_layouts_settled(&self) -> bool {
        true
    }
    pub fn panel_uses_snapshot(&self, _id: &str) -> bool {
        false
    }
    pub fn panel_safe_stage(&self, _stage: Rect) -> Vec<Rect> {
        Vec::new()
    }
    pub fn present(&mut self, _viewport: Rect) -> Result<()> {
        Ok(())
    }
    pub fn composition_dirty(&self) -> bool {
        self.shared.geometry_dirty.replace(false)
    }
    pub fn begin_background_job(&mut self, _park: bool) -> Result<()> {
        Ok(())
    }
    pub fn end_background_job(&mut self) {}
}

/// Create the document's controller in `environment` under `hwnd`; the page
/// loads when it lands. InPrivate, as the Mac's per-trust data stores are
/// not shared with the app's browsing profile.
fn start_controller(
    shared: &Rc<Shared>,
    environment: ICoreWebView2Environment,
    hwnd: HWND,
    html: String,
) -> windows::core::Result<()> {
    let environment10: ICoreWebView2Environment10 = environment.cast()?;
    let options = unsafe { environment10.CreateCoreWebView2ControllerOptions()? };
    unsafe {
        options.SetIsInPrivateModeEnabled(true)?;
    }
    *shared.environment.borrow_mut() = Some(environment);
    let done = {
        let shared = shared.clone();
        CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |result, controller| {
            if let Err(e) = &result {
                eprintln!("compat dom: controller failed: {e}");
            }
            let Some(controller) = controller else {
                return Ok(());
            };
            if shared.closed.get() {
                unsafe {
                    let _ = controller.Close();
                }
                return Ok(());
            }
            let web = unsafe { controller.CoreWebView2()? };
            install(&shared, &web, controller, html)?;
            shared.sync_controller();
            // The document loads over pmcompat:// — the Mac's base-URL load,
            // giving page and bridge the same origin.
            unsafe {
                web.Navigate(PCWSTR(
                    HSTRING::from(shared.channel.borrow().base().as_str()).as_ptr(),
                ))?;
            }
            Ok(())
        }))
    };
    unsafe { environment10.CreateCoreWebView2ControllerWithOptions(hwnd, &options, &done) }
}

/// The handlers the page sees once the controller exists, as the Mac's
/// Bridge impls: scheme requests, the navigation lockdown, permission
/// denials and process termination.
fn install_web_handlers(
    shared: &Rc<Shared>,
    web: &ICoreWebView2,
    html: String,
) -> windows::core::Result<()> {
    unsafe {
        // pmcompat:// requests never leave the host; they're answered by the
        // resource handler below, scoped to this document's token.
        web.AddWebResourceRequestedFilter(
            PCWSTR(
                HSTRING::from(format!("{}*", shared.channel.borrow().base())).as_ptr(),
            ),
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
        )?;
        let settings = web.Settings()?;
        settings.SetAreDefaultScriptDialogsEnabled(false)?;
        settings.SetAreDevToolsEnabled(false)?;
        settings.SetIsStatusBarEnabled(false)?;
    }

    let mut token: i64 = 0;
    let resource = {
        let shared = shared.clone();
        let html = html;
        WebResourceRequestedEventHandler::create(Box::new(move |_sender, args| {
            let Some(args) = args else { return Ok(()) };
            // Even an unhandled request must end with a deferral completed.
            let deferral = unsafe { args.GetDeferral()? };
            let request = unsafe { args.Request()? };
            let mut uri = windows::core::PWSTR::null();
            unsafe {
                request.Uri(&mut uri)?;
            }
            let uri = unsafe { uri.to_string().unwrap_or_default() };
            // The document itself loads from the channel's base address, so
            // the page and its bridge calls share the pmcompat://host origin.
            if uri == shared.channel.borrow().base() {
                respond_bytes(
                    &args,
                    &deferral,
                    &shared,
                    200,
                    html.as_bytes(),
                    "text/html",
                );
                return Ok(());
            }
            let route = shared.channel.borrow().route(&uri);
            match route {
                Ok((route, Some(q))) if route == "canvas" => {
                    let resource = q
                        .parse::<u64>()
                        .ok()
                        .and_then(|id| shared.canvases.borrow().get(id).ok());
                    match resource {
                        Some((bytes, mime)) => respond_bytes(
                            &args, &deferral, &shared, 200, &bytes, mime.as_ref(),
                        ),
                        None => respond(
                            &args, &deferral, &shared, 404, &json!({}), "application/json",
                        ),
                    }
                }
                Ok((route, Some(q))) if route == "font" => {
                    let bytes = shared.fonts.borrow().get(&q).cloned();
                    match bytes {
                        Some(bytes) => respond_bytes(
                            &args, &deferral, &shared, 200, &bytes, "font/sfnt",
                        ),
                        None => respond(
                            &args, &deferral, &shared, 404, &json!({}), "application/json",
                        ),
                    }
                }
                Ok((route, Some(q))) if route == "call" => {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        shared.handle(&q)
                    }))
                    .unwrap_or(Err(Error::InvalidRequest));
                    let value = match result {
                        Ok(v) => json!({"ok":true,"value":v}),
                        Err(e) => json!({"ok":false,"error":e.to_string()}),
                    };
                    respond(&args, &deferral, &shared, 200, &value, "application/json");
                }
                Ok((route, Some(q))) if route == "events" => {
                    let Some(after) = q.parse::<u64>().ok() else {
                        respond(&args, &deferral, &shared, 400, &json!({}), "application/json");
                        return Ok(());
                    };
                    match shared.channel.borrow_mut().poll(after) {
                        Ok(Some(v)) => {
                            respond(&args, &deferral, &shared, 200, &v, "application/json")
                        }
                        Ok(None) => {
                            // One long poll per rendering document.
                            if shared.pending.borrow().is_some() {
                                respond(
                                    &args, &deferral, &shared, 400, &json!({}),
                                    "application/json",
                                );
                            } else {
                                *shared.pending.borrow_mut() =
                                    Some(PendingPoll { after, args, deferral });
                            }
                        }
                        Err(_) => respond(
                            &args, &deferral, &shared, 400, &json!({}), "application/json",
                        ),
                    }
                }
                _ => respond(&args, &deferral, &shared, 404, &json!({}), "application/json"),
            }
            Ok(())
        }))
    };
    unsafe {
        web.add_WebResourceRequested(&resource, &mut token)?;
    }
    // Navigation: the document loads once, from the channel's base address,
    // and nothing navigates afterwards — the Mac's Guard.
    let nav = {
        let shared = shared.clone();
        NavigationStartingEventHandler::create(Box::new(move |sender, args| {
            let Some(args) = args else { return Ok(()) };
            let mut uri = windows::core::PWSTR::null();
            unsafe { args.Uri(&mut uri)? };
            let uri = unsafe { uri.to_string().unwrap_or_default() };
            let child = sender.as_ref().is_some_and(|sender| {
                let raw = sender.as_raw();
                shared.sheets.borrow().iter().any(|sheet| {
                    sheet
                        .web
                        .borrow()
                        .as_ref()
                        .is_some_and(|web| web.as_raw() == raw)
                })
            });
            let allow = uri == shared.channel.borrow().base()
                || (child && (uri == "about:blank" || uri.starts_with("about:blank#pm-modal=")));
            unsafe {
                args.SetCancel(!allow)?;
            }
            Ok(())
        }))
    };
    unsafe {
        web.add_NavigationStarting(&nav, &mut token)?;
    }
    // window.open / target=_blank: ui.modal becomes a native sheet; every
    // other pop-up is denied, as the Mac's createWebView guard.
    let popout = {
        let shared = shared.clone();
        NewWindowRequestedEventHandler::create(Box::new(move |_sender, args| {
            let Some(args) = args else { return Ok(()) };
            let mut uri = windows::core::PWSTR::null();
            unsafe {
                args.Uri(&mut uri)?;
            }
            let uri = unsafe { uri.to_string().unwrap_or_default() };
            if let Some(frame) = uri.strip_prefix("about:blank#pm-modal=") {
                let mut owner = HWND::default();
                if let Some(controller) = shared.controller.borrow().as_ref() {
                    unsafe {
                        let _ = controller.ParentWindow(&mut owner);
                    }
                }
                if !owner.is_invalid() {
                    owner = unsafe { GetAncestor(owner, GA_ROOT) };
                }
                if let Err(e) = open_modal_sheet(&shared, owner, args, frame) {
                    eprintln!("compat dom: ui.modal failed: {e}");
                }
            } else {
                unsafe {
                    args.SetHandled(true)?;
                }
            }
            Ok(())
        }))
    };
    unsafe {
        web.add_NewWindowRequested(&popout, &mut token)?;
    }
    // Camera, mic, sensors, clipboard: denied, as the Mac's permission
    // handlers.
    let permission = PermissionRequestedEventHandler::create(Box::new(|_sender, args| {
        if let Some(args) = args {
            unsafe {
                args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
            }
        }
        Ok(())
    }));
    unsafe {
        web.add_PermissionRequested(&permission, &mut token)?;
    }
    // A dead browser process is the Mac's webContentProcessDidTerminate.
    let failed = {
        let shared = shared.clone();
        ProcessFailedEventHandler::create(Box::new(move |_sender, _args| {
            shared.handler.event(HostEvent::ProcessTerminated);
            Ok(())
        }))
    };
    unsafe {
        web.add_ProcessFailed(&failed, &mut token)?;
    }
    Ok(())
}

/// Installs the document handlers, then adopts the controller as the page's
/// primary WebView2. Modal children use the same handlers without replacing it.
fn install(
    shared: &Rc<Shared>,
    web: &ICoreWebView2,
    controller: ICoreWebView2Controller,
    html: String,
) -> windows::core::Result<()> {
    install_web_handlers(shared, web, html)?;
    *shared.web.borrow_mut() = Some(web.clone());
    *shared.controller.borrow_mut() = Some(controller);
    Ok(())
}

impl MacDomHost {
    fn check(&self, g: Generation, id: PanelId) -> Result<()> {
        if g != self.generation() {
            return Err(Error::StaleGeneration);
        }
        if !self.shared.panels.borrow().contains_key(&id) {
            return Err(Error::UnknownPanel);
        }
        Ok(())
    }
}

impl DomPanelHost for MacDomHost {
    fn generation(&self) -> Generation {
        self.shared.channel.borrow().generation
    }
    fn create(&mut self, panel: PanelSpec) -> Result<()> {
        if !self.shared.panels.borrow().is_empty() {
            return Err(Error::DuplicatePanel);
        }
        if self.shared.ready.get() {
            self.shared
                .send(json!({"kind":"create","panel":panel.id,"label":panel.label}))?;
        }
        if self
            .shared
            .panels
            .borrow_mut()
            .insert(panel.id, Panel { spec: panel, slot: None })
            .is_some()
        {
            return Err(Error::DuplicatePanel);
        }
        Ok(())
    }
    fn attach(&mut self, id: PanelId, slot: PanelSlot) -> Result<()> {
        self.check(self.generation(), id)?;
        if !slot.bounds.valid() || !slot.clip.valid() {
            return Err(Error::InvalidGeometry);
        }
        if self.shared.panels.borrow()[&id].slot.as_ref() == Some(&slot) {
            return Ok(());
        }
        if self.shared.ready.get() {
            self.shared
                .send(json!({"kind":"slot","panel":id,"slot":slot}))?;
        }
        self.shared.panels.borrow_mut().get_mut(&id).unwrap().slot = Some(slot);
        self.shared.geometry_dirty.set(true);
        Ok(())
    }
    fn detach(&mut self, id: PanelId) -> Result<()> {
        self.check(self.generation(), id)?;
        if self.shared.ready.get() {
            self.shared
                .send(json!({"kind":"slot","panel":id,"slot":Value::Null}))?;
        }
        self.shared.panels.borrow_mut().get_mut(&id).unwrap().slot = None;
        self.shared.geometry_dirty.set(true);
        Ok(())
    }
    fn destroy(&mut self, id: PanelId) -> Result<()> {
        self.check(self.generation(), id)?;
        if self.shared.ready.get() {
            self.shared.send(json!({"kind":"destroy","panel":id}))?;
        }
        self.shared.panels.borrow_mut().remove(&id);
        self.shared.geometry_dirty.set(true);
        Ok(())
    }
    fn apply(&mut self, g: Generation, id: PanelId, batch: Value) -> Result<()> {
        self.check(g, id)?;
        if !self.shared.ready.get() {
            return Err(Error::Backpressure);
        }
        let Some(renderers) = self.renderers.as_mut() else {
            return self
                .shared
                .send(json!({"kind":"batch","panel":id,"batch":batch}));
        };
        // The stage page applies the batch for the realm; the document copy
        // seeds new renderers, and every renderer queues it for its own.
        let admitted: Batch = serde_json::from_value(batch).map_err(|_| Error::InvalidRequest)?;
        let mut primary = admitted.clone();
        primary.caused_by = renderers.feedback.local_input(None, primary.caused_by);
        self.shared
            .send(json!({"kind":"batch","panel":id,"batch":primary}))?;
        renderers.document.apply(&admitted);
        for mirror in renderers
            .views
            .values_mut()
            .chain(renderers.warm.panes().map(|(_, pane)| pane))
        {
            mirror
                .batches
                .push_back((admitted.clone(), Some(admitted.seq)));
        }
        Ok(())
    }
    fn focus(&mut self, id: PanelId, node: Option<u64>) -> Result<()> {
        self.check(self.generation(), id)?;
        if !self.shared.ready.get() {
            return Err(Error::Backpressure);
        }
        if self.shared.panels.borrow()[&id].slot.is_none() {
            return Err(Error::Forbidden);
        }
        self.shared
            .send(json!({"kind":"focus","panel":id,"node":node}))
    }
}

impl Drop for MacDomHost {
    fn drop(&mut self) {
        self.release_keyboard();
        self.shared.closed.set(true);
        // Complete a held poll so WebView2 isn't left with an outstanding
        // request.
        if let Some(poll) = self.shared.pending.borrow_mut().take() {
            respond(&poll.args, &poll.deferral, &self.shared, 400, &json!({}), "application/json");
        }
        // A page must not leave a modal behind it: its owner would otherwise
        // stay disabled after the page and its WebView2 had gone.
        loop {
            let sheet = self.shared.sheets.borrow().first().cloned();
            let Some(sheet) = sheet else {
                break;
            };
            unsafe {
                let _ = DestroyWindow(sheet.hwnd);
            }
            if self
                .shared
                .sheets
                .borrow()
                .first()
                .is_some_and(|open| open.hwnd == sheet.hwnd)
            {
                break;
            }
        }
        if let Some(controller) = self.shared.controller.borrow_mut().take() {
            unsafe {
                let _ = controller.Close();
            }
        }
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ui.modal frame survives the same percent encoding remote-dom writes.
    #[test]
    fn modal_frame_decodes_title_width_and_actions() {
        let encoded = "%7B%22width%22%3A360%2C%22title%22%3A%22Pick%20one%22%2C%22actions%22%3A%5B%7B%22label%22%3A%22Cancel%22%7D%2C%7B%22label%22%3A%22Use%22%2C%22pri%22%3Atrue%7D%5D%7D";
        let (width, title, actions) = parse_modal_frame(encoded);
        assert_eq!(width, 360.);
        assert_eq!(title, "Pick one");
        assert_eq!(
            actions,
            vec![
                ("Cancel".to_owned(), false, 0),
                ("Use".to_owned(), true, 1)
            ]
        );
    }

    /// A malformed frame still offers the sheet's safe Close action.
    #[test]
    fn malformed_modal_frame_uses_close_default() {
        let (width, title, actions) = parse_modal_frame("%7Bbad");
        assert_eq!(width, 420.);
        assert_eq!(title, "");
        assert_eq!(actions, vec![("Close".to_owned(), true, -1)]);
    }
}
