//! The Windows counterpart of `mac.rs`'s DOM host: the same page shell
//! (`transport::page` over remote-dom + the panel applier + pm-native.css)
//! runs in a WebView2, and `pmcompat://` requests answer the same way the
//! Mac's WKURLSchemeHandler does — `call` to the SyncHandler, `events` as
//! the one long poll, `canvas`/`font` bytes from the host's maps.
//!
//! The lockdown mirrors the Mac Guard: the shell document loads once and
//! nothing navigates, no pop-ups (a `ui.modal` sheet is the one Mac affordance
//! not yet ported), no script dialogs, no devtools, every permission denied.
//! Panel pixels (the renderer path, `enable_panel_renderers`) stay pending:
//! the document, dock panels, contributions, captures and remote-DOM events
//! all run; only in-window panel surfaces report the neutral fallbacks.
use crate::{
    CanvasFrame, CaptureTicket, DomPanelHost, Error, Generation, HostEvent, PageFace, PanelId,
    PanelSlot, PanelSpec, Rect, Result, SyncHandler, Trust,
};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    ExecuteScriptCompletedHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, PermissionRequestedEventHandler, ProcessFailedEventHandler,
    WebResourceRequestedEventHandler,
};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, IStream, STREAM_SEEK_SET};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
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
    fonts: RefCell<BTreeMap<String, std::sync::Arc<[u8]>>>,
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
            self.queue_document()?;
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
                self.handler.remote_dom(payload)?;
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
    /// `queue_document`: no `panel_stage` — renderers are pending).
    fn queue_document(&self) -> Result<()> {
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

/// The channel token, from OS entropy (the Mac reads /dev/urandom).
fn random_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    if unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.is_err() {
        return Err(Error::Unsupported("compat_entropy_unavailable"));
    }
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// A V8-owned DOM panel document in a WebView2, on the same contract as the
/// Mac's WKWebView host. `install_below`'s pixel path is pending — the
/// window stays hidden and every panel-surface method reports its neutral
/// value — but the document runs end to end.
pub struct MacDomHost {
    shared: Rc<Shared>,
    hwnd: HWND,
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

        // Async environment/controller creation; the document loads when the
        // controller lands. Everything the handlers need is `shared`.
        let env_done = {
            let shared = shared.clone();
            CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
                move |result, environment| {
                    if let Err(e) = &result {
                        eprintln!("compat dom: environment failed: {e}");
                    }
                    let Some(environment) = environment else {
                        return Ok(());
                    };
                    // InPrivate, as the Mac's per-trust data stores are not
                    // shared with the app's browsing profile.
                    let environment10: ICoreWebView2Environment10 = environment.cast()?;
                    let options = unsafe { environment10.CreateCoreWebView2ControllerOptions()? };
                    unsafe {
                        options.SetIsInPrivateModeEnabled(true)?;
                    }
                    *shared.environment.borrow_mut() = Some(environment);
                    let ctrl_done = {
                        let shared = shared.clone();
                        let html = html.clone();
                        CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                            move |result, controller| {
                                if let Err(e) = &result {
                                    eprintln!("compat dom: controller failed: {e}");
                                }
                                let Some(controller) = controller else {
                                    return Ok(());
                                };
                                unsafe {
                                    controller.SetBounds(RECT {
                                        left: 0,
                                        top: 0,
                                        right: 1,
                                        bottom: 1,
                                    })?;
                                }
                                let web = unsafe { controller.CoreWebView2()? };
                                install(&shared, &web, controller, html)?;
                                // The document loads over pmcompat:// — the
                                // Mac's base-URL load, giving page and bridge
                                // the same origin.
                                unsafe {
                                    web.Navigate(PCWSTR(
                                        HSTRING::from(
                                            shared.channel.borrow().base().as_str(),
                                        )
                                        .as_ptr(),
                                    ))?;
                                }
                                Ok(())
                            },
                        ))
                    };
                    unsafe {
                        environment10.CreateCoreWebView2ControllerWithOptions(
                            hwnd, &options, &ctrl_done,
                        )?;
                    }
                    Ok(())
                },
            ))
        };
        // The page talks to the host over `pmcompat://`; WebView2 only issues
        // subresource requests to a scheme declared on the environment.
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
            CreateCoreWebView2EnvironmentWithOptions(None, None, &environment_options, &env_done)
                .map_err(|_| Error::Unsupported("compat_webview_environment"))?;
        }
        Ok(Self { shared, hwnd })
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
    /// The renderer stylesheet travels through the channel, same as the Mac's
    /// (the renderer view path is pending; the message contract is not).
    pub fn update_renderer_style(&mut self, css: &str, scheme: pm_design::Scheme) {
        let _ = self.send_native_style(css, scheme, None);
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
    /// WebView2's preview capture; blank while the window is hidden (the
    /// renderer path is pending), so report the unsupported ticket.
    pub fn capture_png(&self, _generation: Generation) -> Result<CaptureTicket<Vec<u8>>> {
        super::win::pending("dom host capture");
        Ok(super::win::unsupported_ticket())
    }
    pub fn capture_rect_png(&self, _rect: Rect) -> Result<CaptureTicket<Vec<u8>>> {
        super::win::pending("dom host capture");
        Ok(super::win::unsupported_ticket())
    }
    /// Faces for the page's text layout: each new one is served by the `font`
    /// route; the page answers `HostEvent::FontsLoaded` once they are.
    pub fn add_fonts(&mut self, faces: &[PageFace]) -> Result<()> {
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
        let resource = self.shared.canvases.borrow_mut().insert(frame)?;
        let result = self.shared.send(json!({"kind":"canvas","panel":panel,
            "node":frame.node,"dom_sequence":frame.dom_sequence,"resource":resource,
            "width":frame.width,"height":frame.height}));
        if result.is_err() {
            self.shared.canvases.borrow_mut().remove(resource)?;
        }
        result
    }
    /// Panel renderers stay pending; the document runs either way.
    pub fn enable_panel_renderers(
        &mut self,
        _parent: &isize,
        _editor: &isize,
        _snapshots: crate::PanelSnapshotCache,
    ) {
        super::win::pending("panel renderers");
    }
    pub fn set_panel_document_revision(&mut self, _revision: Option<(u64, u64)>) {}
    pub fn present_panel_renderers(&mut self, _placements: &[(String, Rect, Rect)]) -> bool {
        false
    }
    pub fn present_dock_panel_renderers(
        &mut self,
        _placements: &[(String, Rect, Rect)],
        _fades: &[(String, [f64; 2])],
        _fill: Option<[f64; 4]>,
        _radius: f64,
    ) -> bool {
        false
    }
    /// No NSView on Windows.
    pub fn accessibility_view(&self) -> isize {
        0
    }
    /// The document window is hidden for now: reparent it under the editor's
    /// container so it dies with the window.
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
    /// Embedded page probes never exist on Windows yet.
    pub fn panel_probe(&self, _id: &str) -> Option<&MacDomHost> {
        None
    }
    pub fn panel_bitmap_ready(&self, _id: &str, _body: Rect) -> bool {
        false
    }
    pub fn warm_panels(&self) -> Vec<(String, std::time::Instant)> {
        Vec::new()
    }
    pub fn evict_warm_panel(&mut self, _id: &str) {}
    pub fn next_panel_expiry(&self) -> Option<std::time::Instant> {
        None
    }
    pub fn service_panel_renderers(&mut self) {}
    pub fn panel_is_attached(&self) -> bool {
        false
    }
    pub fn detach_panel_view(&mut self) {}
    pub fn present_panel_view(&mut self, _id: &str, _body: Rect, _clip: Rect) -> Result<()> {
        Ok(())
    }
    pub fn set_corner_radius(&mut self, _radius: f64) {}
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
    pub fn set_body_fades(&mut self, _fades: Vec<(Rect, [f64; 2])>) {}
    pub fn set_fill(&mut self, _fill: Option<[f64; 4]>) {}
    pub fn forget_panel_snapshot(&mut self, _id: &str) {}
    pub fn finish_panel_build(&mut self, _id: &str) {}
    pub fn panel_build_snapshot(
        &mut self,
        _id: &str,
        _revision: u64,
        _live_alpha: f32,
    ) -> (bool, Option<(Rect, *mut std::ffi::c_void)>) {
        (false, None)
    }
    pub fn panel_layout_applied(&self, _id: &str, _rect: Rect) -> bool {
        false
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

/// The handlers the page sees once the controller exists, as the Mac's
/// Bridge impls: scheme requests, the navigation lockdown, permission
/// denials and process termination.
fn install(
    shared: &Rc<Shared>,
    web: &ICoreWebView2,
    controller: ICoreWebView2Controller,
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
        NavigationStartingEventHandler::create(Box::new(move |_sender, args| {
            let Some(args) = args else { return Ok(()) };
            let mut uri = windows::core::PWSTR::null();
            unsafe { args.Uri(&mut uri)? };
            let uri = unsafe { uri.to_string().unwrap_or_default() };
            let allow = uri == shared.channel.borrow().base();
            unsafe {
                args.SetCancel(!allow)?;
            }
            Ok(())
        }))
    };
    unsafe {
        web.add_NavigationStarting(&nav, &mut token)?;
    }
    // window.open / target=_blank: denied, as the Mac's createWebView guard.
    // The ui.modal sheet it opens on macOS is not yet ported.
    let popout = NewWindowRequestedEventHandler::create(Box::new(|_sender, args| {
        if let Some(args) = args {
            unsafe {
                args.SetHandled(true)?;
            }
        }
        Ok(())
    }));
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
        self.shared
            .send(json!({"kind":"batch","panel":id,"batch":batch}))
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
        self.shared.closed.set(true);
        // Complete a held poll so WebView2 isn't left with an outstanding
        // request.
        if let Some(poll) = self.shared.pending.borrow_mut().take() {
            respond(&poll.args, &poll.deferral, &self.shared, 400, &json!({}), "application/json");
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
