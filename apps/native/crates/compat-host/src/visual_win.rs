//! The Windows counterpart of `visual.rs`: one WebView2 window per reply.
//! Same contract as the Mac's WKWebView viewer — the reply's own document
//! and nothing past it (about:blank once, its fragments after), a private
//! (InPrivate) data store, no script dialogs, no pop-ups, and the web view
//! given back when the window closes.
use std::cell::{Cell, RefCell};

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, PermissionRequestedEventHandler,
};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::UpdateWindow;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Interface, PCWSTR, PWSTR, w};

/// One open viewer: its reply id, window, and the controller until closed.
struct Viewer {
    reply: String,
    hwnd: HWND,
    controller: Option<ICoreWebView2Controller>,
}
thread_local! {
    static OPEN: RefCell<Vec<Viewer>> = const { RefCell::new(Vec::new()) };
    /// The reply's first document navigation was seen; after it, only its
    /// own fragments pass (the Mac Guard's policy).
    static NAV_SEEN: Cell<bool> = const { Cell::new(false) };
    static REGISTER_CLASS: Cell<bool> = const { Cell::new(false) };
}

fn client_rect(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut r);
    }
    r
}

fn fit(hwnd: HWND) {
    OPEN.with_borrow(|open| {
        if let Some(viewer) = open.iter().find(|v| v.hwnd == hwnd)
            && let Some(controller) = &viewer.controller
        {
            unsafe {
                let _ = controller.SetBounds(client_rect(hwnd));
            }
        }
    });
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_SIZE => {
            fit(hwnd);
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            // The Mac's contentMinSize of 320×160.
            let mmi = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
            mmi.ptMinTrackSize.x = 320;
            mmi.ptMinTrackSize.y = 160;
            LRESULT(0)
        }
        WM_DESTROY => {
            OPEN.with_borrow_mut(|open| {
                if let Some(i) = open.iter().position(|v| v.hwnd == hwnd) {
                    let viewer = open.remove(i);
                    // Like the Mac's windowWillClose: the web view (and its
                    // browser processes) is given back now.
                    if let Some(controller) = viewer.controller {
                        unsafe {
                            let _ = controller.Close();
                        }
                    }
                }
            });
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Whether the WebView2 runtime is usable; the error names what's missing.
fn runtime_ready() -> Result<(), String> {
    let mut version = PWSTR::null();
    match unsafe { GetAvailableCoreWebView2BrowserVersionString(None, &mut version) } {
        Ok(()) if !version.is_null() => Ok(()),
        _ => Err(
            "The agent’s visual needs Microsoft’s WebView2 runtime, which isn’t \
             installed on this PC."
                .to_owned(),
        ),
    }
}

/// Shows the viewer for `reply` (`document`, titled `title`, `height` points
/// tall) centred on `parent`; a reply already showing is raised instead of
/// opening twice, as on the Mac.
pub fn show(
    parent: Option<HWND>,
    reply: &str,
    title: &str,
    document: &str,
    height: f64,
) -> Result<(), String> {
    let shown = OPEN.with_borrow_mut(|open| {
        open.retain(|v| unsafe { IsWindow(Some(v.hwnd)).as_bool() });
        open.iter().find(|v| v.reply == reply).map(|v| v.hwnd)
    });
    if let Some(hwnd) = shown {
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
        return Ok(());
    }
    runtime_ready()?;
    NAV_SEEN.set(false);
    // WebView2's COM callbacks want an STA on the calling thread.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let class = w!("PMVisualReply");
    let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None) }
        .map_err(|e| e.to_string())?
        .into();
    REGISTER_CLASS.with(|once| {
        if !once.replace(true) {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinstance,
                lpszClassName: class,
                ..Default::default()
            };
            unsafe {
                RegisterClassW(&wc);
            }
        }
    });

    let size = (720., height.clamp(160., 900.));
    let (mut x, mut y) = (i32::MIN, i32::MIN);
    if let Some(parent) = parent {
        let mut frame = RECT::default();
        unsafe {
            let _ = GetWindowRect(parent, &mut frame);
        }
        x = frame.left + (frame.right - frame.left - size.0 as i32) / 2;
        y = frame.top + (frame.bottom - frame.top - size.1 as i32) / 2;
    }
    // Titled, closable, resizable, owned by the editor's window so it rides
    // above it and dies with it — the child-window pairing the Mac does.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            &HSTRING::from(title),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_MINIMIZEBOX,
            x,
            y,
            size.0 as i32,
            size.1 as i32,
            parent,
            None,
            Some(hinstance),
            None,
        )
    }
    .map_err(|e| e.to_string())?;

    OPEN.with_borrow_mut(|open| {
        open.push(Viewer {
            reply: reply.to_owned(),
            hwnd,
            controller: None,
        })
    });
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);
    }

    // The environment is async even on success; the window is already up so
    // a late failure only leaves an empty viewer.
    let document = HSTRING::from(document);
    let env_done = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
        move |_result, environment| {
            let Some(environment) = environment else {
                return Ok(());
            };
            // The private store: an InPrivate-mode controller
            // (ICoreWebView2Environment10), matching the Mac's
            // nonPersistentDataStore.
            let environment10: ICoreWebView2Environment10 = environment.cast()?;
            let options = unsafe { environment10.CreateCoreWebView2ControllerOptions()? };
            unsafe {
                options.SetIsInPrivateModeEnabled(true)?;
            }
            let ctrl_done = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                move |_result, controller| {
                    let Some(controller) = controller else {
                        return Ok(());
                    };
                    unsafe {
                        controller.SetBounds(client_rect(hwnd))?;
                        controller.SetIsVisible(true)?;
                    }
                    let web = unsafe { controller.CoreWebView2()? };
                    let settings = unsafe { web.Settings()? };
                    unsafe {
                        // The Mac Guard's denials: no script dialogs, no
                        // devtools; status bar off so links can't preview
                        // destinations it can't open anyway.
                        settings.SetAreDefaultScriptDialogsEnabled(false)?;
                        settings.SetAreDevToolsEnabled(false)?;
                        settings.SetIsStatusBarEnabled(false)?;
                    }
                    // Navigation: the given document once, then only its
                    // own fragments.
                    let nav = NavigationStartingEventHandler::create(Box::new(
                        |_sender, args| {
                            let Some(args) = args else {
                                return Ok(());
                            };
                            let mut uri = PWSTR::null();
                            unsafe {
                                args.Uri(&mut uri)?;
                            }
                            let uri = unsafe { uri.to_string().unwrap_or_default() };
                            // The first navigation is always the document
                            // `NavigateToString` was asked for (WebView2 wraps
                            // it as a data: address — the Mac's "about:blank
                            // once" rule); afterwards only the document's own
                            // fragments pass, as the Mac Guard does.
                            let allow = !NAV_SEEN.replace(true)
                                || uri.starts_with("about:blank#");
                            unsafe {
                                args.SetCancel(!allow)?;
                            }
                            Ok(())
                        },
                    ));
                    let mut token: i64 = 0;
                    unsafe {
                        web.add_NavigationStarting(&nav, &mut token)?;
                    }
                    // window.open / target=_blank: denied, as the Mac's
                    // createWebView guard.
                    let popout = NewWindowRequestedEventHandler::create(Box::new(
                        |_sender, args| {
                            if let Some(args) = args {
                                unsafe {
                                    args.SetHandled(true)?;
                                }
                            }
                            Ok(())
                        },
                    ));
                    unsafe {
                        web.add_NewWindowRequested(&popout, &mut token)?;
                    }
                    // Camera, mic, sensors, clipboard: denied, as the Mac's
                    // permission handlers.
                    let permission = PermissionRequestedEventHandler::create(Box::new(
                        |_sender, args| {
                            if let Some(args) = args {
                                unsafe {
                                    args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                                }
                            }
                            Ok(())
                        },
                    ));
                    unsafe {
                        web.add_PermissionRequested(&permission, &mut token)?;
                    }
                    OPEN.with_borrow_mut(|open| {
                        if let Some(viewer) = open.iter_mut().find(|v| v.hwnd == hwnd) {
                            viewer.controller = Some(controller);
                        }
                    });
                    unsafe {
                        web.NavigateToString(PCWSTR(document.as_ptr()))?;
                    }
                    Ok(())
                },
            ));
            unsafe {
                environment10.CreateCoreWebView2ControllerWithOptions(hwnd, &options, &ctrl_done)?;
            }
            Ok(())
        },
    ));
    let environment_options: ICoreWebView2EnvironmentOptions =
        webview2_com::CoreWebView2EnvironmentOptions::default().into();
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(None, None, &environment_options, &env_done)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}
