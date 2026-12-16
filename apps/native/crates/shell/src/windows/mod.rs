//! Windows application host. Mirrors `macos.rs`; the Win32 chrome behind
//! `Host` is pending (`windows/host.rs`).
pub mod canvas_text;
pub mod chooser;
pub(crate) mod flowchart;
pub mod host;
pub mod native_control;
pub mod overlay;
pub mod popup;
pub mod sheet;
pub mod text;
mod text_model;
pub mod toolbar;
/// The `crate::native` surface the portable shell code uses.
pub(crate) mod native {
    pub use crate::host_model::*;
    pub use super::host::Host;
    pub use super::settings;
}
pub(crate) use host::pending;

use crate::{integration, session, theme, view};
use gpui::{prelude::*, *};
use pm_design::{Accessibility, Scheme, Tokens};
use std::{path::PathBuf, rc::Rc};
use windows::Win32::Foundation::HWND;

pub fn run() -> anyhow::Result<()> {
    run_with_device()
}
/// The Metal `device` parameter of the macOS entry points has no Windows
/// equivalent (Direct3D lives inside `gpui_windows`); it is dropped, not
/// replaced with a placeholder.
pub fn run_with_device() -> anyhow::Result<()> {
    launch(false, None, None, None, None)
}
/// Initializes native chrome with every window hidden.
pub fn smoke() -> anyhow::Result<()> {
    launch(true, None, None, None, None)
}
/// Launch using the app-owned panel/command implementation.
pub fn run_integrated(factory: integration::Factory) -> anyhow::Result<()> {
    launch(false, Some(factory), None, None, None)
}
/// Opens the editor windows. Whoever holds the gate calls it exactly once.
pub type Finish = Rc<dyn Fn(&mut App)>;
pub type Gate = Box<dyn FnOnce(Finish, &mut App)>;
/// Files and `powermove://` links handed to the app, as absolute URL strings,
/// in arrival order.
pub type OpenUrls = Rc<dyn Fn(Vec<String>, &mut App)>;
/// As `run_integrated`, with no editor window until `gate` calls its `Finish`.
/// With `listen_for_instances` active, a second launch's
/// `forward_to_running` hands its documents here instead.
pub fn run_gated(
    factory: integration::Factory,
    gate: Gate,
    open_urls: OpenUrls,
    drop_directory: PathBuf,
) -> anyhow::Result<()> {
    launch(
        false,
        Some(factory),
        Some(gate),
        Some(open_urls),
        Some(drop_directory),
    )
}
/// A named pipe per profile carries a second launch's documents to the
/// running app (`forward_to_running`).
fn instance_pipe(key: &str) -> String {
    format!(r"\\.\pipe\powermove-open-{key}")
}
/// The `key` of `instance_pipe` for a profile folder: its canonical path's
/// hash, so two profiles never share a pipe.
pub fn instance_key(profile: &std::path::Path) -> String {
    use std::hash::{Hash, Hasher};
    let canonical =
        std::fs::canonicalize(profile).unwrap_or_else(|_| profile.to_path_buf());
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    canonical
        .to_string_lossy()
        .to_lowercase()
        .hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}
/// A second launch writes its documents (file URLs, `powermove://` links,
/// one per line) to the running app's pipe. True when a running app took
/// them: this launch exits, the running one opens them.
pub fn forward_to_running(key: &str, urls: &[String]) -> bool {
    use std::io::Write;
    let name = instance_pipe(key);
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // ERROR_FILE_NOT_FOUND fast when no app listens; ERROR_PIPE_BUSY while
    // it is mid-connection gets the wait.
    // The running app listens from its first seconds
    // (`listen_for_instances`); a launch racing that start waits briefly
    // for the pipe to appear rather than opening a second app over the
    // same profile.
    let mut ready = false;
    for _ in 0..10 {
        ready = unsafe {
            windows::Win32::System::Pipes::WaitNamedPipeW(
                windows::core::PCWSTR(wide.as_ptr()),
                500,
            )
        }
        .as_bool();
        if ready {
            break;
        }
        // No pipe at all means the other process is either absent or still
        // starting; wait briefly, then give up to it being absent.
        match std::io::Error::last_os_error().raw_os_error() {
            Some(231) | Some(2) => std::thread::sleep(std::time::Duration::from_millis(200)),
            _ => return false,
        }
    }
    if !ready {
        return false;
    }
    let Ok(mut pipe) = std::fs::OpenOptions::new().write(true).open(&name) else {
        eprintln!(
            "single-instance forward: open: {}",
            std::io::Error::last_os_error()
        );
        return false;
    };
    for url in urls {
        if writeln!(pipe, "{url}").is_err() {
            return false;
        }
    }
    true
}
/// Deliveries a `listen_for_instances` pipe collected before `run` began.
static INSTANCE_RX: std::sync::OnceLock<async_channel::Receiver<Vec<String>>> =
    std::sync::OnceLock::new();
/// Starts this profile's instance pipe: a second launch's
/// `forward_to_running` lands on the queue `launch` drains into the
/// OpenUrls callback. Call it early — the pipe must exist before the app
/// finishes starting, not once its windows are up.
pub fn listen_for_instances(key: String) {
    let (tx, rx) = async_channel::unbounded();
    if INSTANCE_RX.set(rx).is_err() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("pm-instance".into())
        .spawn(move || serve_instance(key, tx));
}
/// The running app's end of `forward_to_running`: a fresh pipe instance
/// per connection, each read to EOF as UTF-8 lines fed into `urls`.
fn serve_instance(key: String, urls: async_channel::Sender<Vec<String>>) {
    use std::io::Read;
    use std::os::windows::io::FromRawHandle;
    use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
        PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    /// `PIPE_ACCESS_INBOUND` of the open mode: the app only reads clients'
    /// documents.
    const INBOUND: FILE_FLAGS_AND_ATTRIBUTES = FILE_FLAGS_AND_ATTRIBUTES(0x0000_0001);
    let name = instance_pipe(&key);
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    loop {
        // SAFETY: a valid NUL-terminated name and plain pipe constants.
        let handle = unsafe {
            CreateNamedPipeW(
                windows::core::PCWSTR(wide.as_ptr()),
                INBOUND,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                1 << 15,
                1 << 15,
                0,
                None,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            eprintln!(
                "single-instance pipe: CreateNamedPipeW: {}",
                std::io::Error::last_os_error()
            );
            return;
        }
        // Blocks for a client; an already-connected one counts.
        let connected = unsafe { ConnectNamedPipe(handle, None) };
        if connected.is_err()
            && std::io::Error::last_os_error().raw_os_error() != Some(535)
        {
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(handle) };
            continue;
        }
        // SAFETY: `handle` is a live pipe handle this thread owns.
        let mut file = unsafe { std::fs::File::from_raw_handle(handle.0 as _) };
        let mut text = String::new();
        let _ = file.read_to_string(&mut text);
        let received: Vec<String> = text
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        let _ = urls.try_send(received);
    }
}
fn launch(
    smoke: bool,
    factory: Option<integration::Factory>,
    gate: Option<Gate>,
    open_urls: Option<OpenUrls>,
    drop_directory: Option<PathBuf>,
) -> anyhow::Result<()> {
    // macOS passes `drop_directory` to its platform so file promises dropped
    // mid-drag can materialise; Windows OLE drops resolve to real paths
    // before they land (`gpui_windows`' IDropTarget), so there is nothing
    // to stage.
    let _ = drop_directory;
    let platform = gpui_windows::WindowsPlatform::new(false)?;
    let app = Application::with_platform(Rc::new(platform));
    // A cold start delivers its documents before `run`'s callback: listen
    // first, hand them over once the app exists.
    let (urls_tx, urls_rx) = async_channel::unbounded::<Vec<String>>();
    let instance_tx = urls_tx.clone();
    app.on_open_urls(move |urls| {
        let _ = urls_tx.try_send(urls);
    });
    // Documents a second launch forwarded before `run` began.
    if let Some(instance_rx) = INSTANCE_RX.get().cloned() {
        let tx = instance_tx;
        std::thread::spawn(move || {
            while let Ok(urls) = instance_rx.recv_blocking() {
                let _ = tx.send_blocking(urls);
            }
        });
    }
    if !smoke {
        app.on_reopen(move |cx| {
            reopen_editor(cx);
        });
    }
    app.with_accessibility_forced().run(move |cx| {
        if let Some(open_urls) = open_urls {
            cx.spawn(async move |cx| {
                while let Ok(urls) = urls_rx.recv().await {
                    cx.update(|cx| {
                        // An empty delivery is a bare second launch: bring a
                        // window up, as the Dock click's reopen does.
                        if urls.is_empty() {
                            reopen_editor(cx);
                        } else {
                            open_urls(urls, cx);
                        }
                    });
                }
            })
            .detach();
        }
        if let Some(factory) = factory {
            cx.set_global(integration::AppIntegration(factory));
        }
        if smoke {
            open_editor_window(cx, false, None, None);
        } else if let Some(gate) = gate {
            gate(Rc::new(move |cx| restore_session(cx)), cx);
        } else {
            restore_session(cx);
        }
        if smoke {
            cx.quit();
        }
    });
    Ok(())
}
/// Development builds: an app that runs `run` so captures can grab real
/// windows (`--capture` in `examples/win_shell.rs`).
#[cfg(debug_assertions)]
pub fn capture_app(run: impl FnOnce(&mut App) + 'static) {
    let platform = gpui_windows::WindowsPlatform::new(false).expect("Windows platform");
    Application::with_platform(Rc::new(platform)).run(move |cx| {
        run(cx);
    });
}
/// Whether the left mouse button is down now: whatever events reached this
/// app, or the session's view of the button after a release that went astray.
/// Development builds: a review's `press:` holds the button until its
/// `release:`.
pub(crate) static REVIEW_HELD: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static SYNTHETIC_HELD: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// Synthetic panel input's view of the left button (`computer_use_panel`):
/// while down it is held even though no OS mouse button is.
pub fn set_synthetic_button_held(held: bool) {
    SYNTHETIC_HELD.store(held, std::sync::atomic::Ordering::Relaxed);
}
pub fn left_button_held() -> bool {
    if cfg!(debug_assertions) && REVIEW_HELD.load(std::sync::atomic::Ordering::Relaxed) {
        return true;
    }
    if SYNTHETIC_HELD.load(std::sync::atomic::Ordering::Relaxed) {
        return true;
    }
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
    unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0 }
}
/// Live Alt-key state: drags from outside the app arrive without GPUI
/// modifier flags, as `NSEvent.modifierFlags` covers on macOS.
pub fn platform_alt_held() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_MENU};
    unsafe { GetAsyncKeyState(VK_MENU.0 as i32) < 0 }
}
thread_local! {
    /// Dialog windows the editor owns (the Export sheet), in open order, for
    /// captures (`PM_NATIVE_CAPTURE_DIALOGS`).
    static DIALOG_HWNDS: std::cell::RefCell<Vec<isize>> =
        const { std::cell::RefCell::new(Vec::new()) };
}
/// Registers a Dialog window's HWND; call where it is opened.
pub fn register_dialog(window: &Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    if let RawWindowHandle::Win32(handle) = handle.as_raw() {
        DIALOG_HWNDS.with(|d| d.borrow_mut().push(handle.hwnd.get()));
    }
}
/// The registered Dialog windows' HWNDs, in open order.
pub fn dialog_hwnds() -> Vec<crate::NativeWindow> {
    DIALOG_HWNDS.with(|d| {
        d.borrow()
            .iter()
            .map(|&raw| crate::NativeWindow(windows::Win32::Foundation::HWND(raw as *mut _)))
            .collect()
    })
}
/// The scheme `tokens` should follow: `PM_NATIVE_APPEARANCE` first, then the
/// Windows "Choose your mode" personalisation value (absent means dark, as
/// the OS's own default).
fn system_scheme() -> Scheme {
    use windows_registry::CURRENT_USER;
    CURRENT_USER
        .open("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize")
        .and_then(|k| k.get_u32("AppsUseLightTheme"))
        .ok()
        .filter(|v| *v != 0)
        .map_or(Scheme::Dark, |_| Scheme::Light)
}
pub fn tokens() -> Tokens {
    let scheme = match std::env::var("PM_NATIVE_APPEARANCE").as_deref() {
        Ok("light") => Scheme::Light,
        Ok("dark") => Scheme::Dark,
        _ => APPEARANCE
            .lock()
            .unwrap()
            .unwrap_or_else(system_scheme),
    };
    theme::tokens(scheme, settings())
}
/// The profile's Appearance choice, between `PM_NATIVE_APPEARANCE` and the
/// OS scheme in `tokens`' order (None follows Windows live).
static APPEARANCE: std::sync::Mutex<Option<Scheme>> = std::sync::Mutex::new(None);
/// Re-tokens every editor window for `scheme`, the way the Mac's
/// NSAppearance switch recolours the whole app at once.
pub fn apply_appearance(scheme: Option<Scheme>, cx: &mut App) {
    *APPEARANCE.lock().unwrap() = scheme;
    for handle in cx.windows() {
        if let Some(editor) = handle.downcast::<view::Editor>() {
            let _ = editor.update(cx, |editor, _, cx| editor.reapply_tokens(cx));
        }
    }
}
/// The accessibility switches the shell follows. `PM_NATIVE_ACCESSIBILITY`
/// forces any of them in development builds, as on macOS; reading the real
/// Windows settings (High Contrast, "Show animations") is pending.
pub fn settings() -> Accessibility {
    let forced = if cfg!(debug_assertions) {
        std::env::var("PM_NATIVE_ACCESSIBILITY").unwrap_or_default()
    } else {
        String::new()
    };
    let on = |name: &str| forced.split(',').any(|f| f.trim() == name);
    Accessibility {
        reduce_transparency: on("reduce-transparency"),
        increase_contrast: on("increase-contrast"),
        reduce_motion: on("reduce-motion"),
    }
}
/// Reopens the saved windows, every one, with the one that was in front in
/// front again. With no session, one new window.
fn restore_session(cx: &mut App) {
    let mut front = None;
    let path = view::session_path().filter(|p| p.exists());
    let plan = path
        .as_ref()
        .and_then(|p| match session::Session::load(p) {
            Ok(s) => Some(s),
            Err(e) => {
                eprintln!("Window session could not be restored: {e}");
                None
            }
        })
        .map(|s| {
            let plan = s.launch_plan(crate::tabs_mode(), keeps_windows());
            front = s
                .key
                .filter(|k| plan.iter().any(|w| w.id == *k))
                .or_else(|| plan.first().map(|w| w.id));
            plan
        })
        .unwrap_or_default();
    if let Some(path) = &path
        && !plan.is_empty()
    {
        session::write(
            path,
            session::Change::Replace(session::Session {
                version: 1,
                windows: plan.clone(),
                key: front,
                complete: true,
            }),
        );
    }
    if plan.is_empty() {
        open_editor_window(cx, true, None, None);
        return;
    }
    if plan.len() > 1 {
        crate::host_model::set_front_restoring(front);
        crate::host_model::set_restore_arranging(true);
    }
    // Each window opens; the group joins run after, in saved tab order, so
    // every member's strip lays out once its whole group exists.
    let mut joins: Vec<(u64, u64, usize)> = vec![];
    for state in session::front_first(plan, front) {
        if let Some(leader) = state.tab_group {
            joins.push((leader, state.id, state.tab_index));
        }
        open_editor_window(cx, true, Some(state), None);
    }
    joins.sort_by_key(|(leader, _, index)| (*leader, *index));
    for (leader, id, _) in joins {
        if let Some(host) = host::all()
            .into_iter()
            .find(|h| h.borrow().window_id.get() == id)
        {
            host.borrow().join_tabs(leader);
        }
    }
    // The window (or group) that was in front comes forward once the whole
    // plan is on screen.
    if let Some(id) = front {
        host::activate_window_id(id);
    }
    crate::host_model::set_restore_arranging(false);
}
/// `PM_NATIVE_RESTORE=one` brings back the front window alone.
fn keeps_windows() -> bool {
    std::env::var("PM_NATIVE_RESTORE").as_deref() != Ok("one")
}
/// No visible editor window remains (e.g. taskbar relaunch): reopen one.
fn reopen_editor(cx: &mut App) {
    let existing = cx
        .windows()
        .into_iter()
        .find_map(|handle| handle.downcast::<view::Editor>());
    if let Some(existing) = existing {
        let _ = existing.update(cx, |_, window, _| window.activate());
    } else {
        open_editor(cx);
    }
}
/// A new editor window, cascaded from the key one (File ▸ New Window).
pub fn open_editor(cx: &mut App) {
    open_editor_window(cx, true, None, None);
}
/// A new editor window as a tab of `leader`'s group (Tabs mode), else a
/// window of its own — same as the Mac's `open_editor_tab`.
pub fn open_editor_tab(cx: &mut App, leader: u64) {
    let leader = (crate::tabs_mode() && leader != 0).then_some(leader);
    open_editor_window(cx, true, None, leader);
}
fn next_window_id() -> u64 {
    thread_local! { static NEXT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) }; }
    let saved = view::session_path()
        .filter(|p| p.exists())
        .and_then(|p| session::Session::load(&p).ok())
        .map_or(1, |s| s.next_id());
    NEXT.with(|n| {
        let id = n.get().max(saved);
        n.set(id + 1);
        id
    })
}
fn open_editor_window(
    cx: &mut App,
    visible: bool,
    restore: Option<session::WindowState>,
    tab_leader: Option<u64>,
) {
    // Development: `PM_TABS_MODE=1` forces the projects strip into Tabs
    // mode for a capture.
    if std::env::var_os("PM_TABS_MODE").is_some() {
        crate::set_tabs_mode(true);
    }
    let t = tokens();
    let m = t.metrics;
    let focus = visible && restore.is_none();
    let result = cx.open_window(
        WindowOptions::new()
            .show(visible)
            .focus(focus)
            // The GPUI chrome (`toolbar::chrome`) draws the bar: a
            // transparent title bar over Mica, as the Mac's unified bar.
            .titlebar(Some(TitlebarOptions {
                title: Some("Untitled".into()),
                appears_transparent: true,
                traffic_light_position: None,
            }))
            .windows_window_background(WindowsWindowBackground::MicaBackdrop)
            .window_bounds(Some(WindowBounds::Windowed(Bounds::new(
                point(px(m.toolbar), px(m.toolbar)),
                size(px(m.window_width), px(m.window_height)),
            )))),
        move |window, cx| {
            window.set_window_title("Untitled");
            let (host, rx) = native::Host::install(window, t.clone());
            let capture = std::env::var("PM_NATIVE_CAPTURE")
                .ok()
                .map(|p| (host.borrow().window.0, PathBuf::from(p), host.clone()));
            if !visible {
                host.borrow().smoke_validate();
            }
            let window_id = if visible {
                restore.as_ref().map_or_else(next_window_id, |s| s.id)
            } else {
                0
            };
            if let Some(s) = restore.as_ref().filter(|_| visible) {
                host.borrow_mut().restored_project = Some((s.project.clone(), keeps_windows()));
                host.borrow_mut().restored_front =
                    crate::host_model::front_restoring() == Some(s.id);
                host.borrow_mut().restored_pages = s.pages.clone();
                host.borrow_mut().restored_name = s.name.clone();
                if let Some(name) = &s.name {
                    window.set_window_title(name);
                }
            }
            if visible {
                let h = host.borrow();
                h.set_window_id(window_id);
                match &restore {
                    Some(s) => h.apply_frame(s.frame, s.fullscreen),
                    None => {}
                }
                if let Some(leader) = tab_leader {
                    h.join_tabs(leader);
                }
            }
            // A restored frame lands before GPUI hears of resizes: take the
            // content size now, or the first frames lay out at the default
            // size.
            window.bounds_changed(cx);
            let integration = cx
                .try_global::<integration::AppIntegration>()
                .map(|g| g.0.clone())
                .map(|factory| factory(host.clone(), window, cx));
            let integrated = integration.is_some();
            let editor = cx.new(|cx| {
                let mut editor = view::Editor::new(t, Some(host), cx);
                if let Some(i) = &integration {
                    i.observe(cx);
                }
                editor.integration = integration;
                if let Some(state) = &restore {
                    editor.restore(state);
                } else {
                    editor.window_id = window_id;
                }
                editor
            });
            editor.update(cx, |v, cx| {
                cx.observe_window_appearance(window, |v, w, cx| v.follow_appearance(w, cx))
                    .detach();
                cx.observe_window_bounds(window, |v, _, cx| v.schedule_session(cx))
                    .detach();
                cx.observe_window_activation(window, |v, w, cx| {
                    v.schedule_session(cx);
                    if !w.is_window_active() {
                        v.cancel_gesture(cx);
                    }
                })
                .detach();
                v.persist_session();
            });
            if !integrated {
                let closing = editor.downgrade();
                window.on_window_should_close(cx, move |_, cx| {
                    let _ = closing.update(cx, |v, _| v.forget_session());
                    true
                });
            }
            let weak = editor.downgrade();
            let handle = window.window_handle();
            cx.spawn(async move |cx| {
                while let Ok(cmd) = rx.recv().await {
                    let r = handle.update(cx, |_, window, cx| {
                        weak.update(cx, |v, cx| v.command(cmd, window, cx))
                    });
                    if r.is_err() {
                        break;
                    }
                }
            })
            .detach();
            if visible {
                review_open(editor.downgrade(), window.window_handle(), cx);
            }
            // `PM_NATIVE_CAPTURE=<png>`: settle a few seconds, copy the
            // painted pixels (PrintWindow reaches DirectComposition), quit.
            // When a project's viewer is bound the capture also waits for
            // the first presented engine frame (up to +20 s) so an empty
            // viewer can't pass a capture silently.
            if let Some((hwnd, path, host)) = capture {
                let delay = std::env::var("PM_NATIVE_CAPTURE_DELAY")
                    .ok()
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(4);
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(delay))
                        .await;
                    // Only a project window owes a frame; Home stays quick.
                    let expect_frame =
                        host.borrow().shown_project_name().is_some();
                    let deadline = std::time::Instant::now()
                        + std::time::Duration::from_secs(20);
                    while expect_frame
                        && !host.borrow().has_presented_frame()
                        && std::time::Instant::now() < deadline
                    {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(200))
                            .await;
                    }
                    if expect_frame && !host.borrow().has_presented_frame() {
                        eprintln!(
                            "capture: no presented engine frame after the wait \
                             (viewer empty or no project open)"
                        );
                    }
                    if let Err(e) = capture_window(hwnd, &path) {
                        eprintln!("capture failed: {e:#}");
                    }
                    // `PM_NATIVE_CAPTURE_SETTINGS=<png>`: the Settings window,
                    // a separate window, by screen copy.
                    if let Ok(path2) = std::env::var("PM_NATIVE_CAPTURE_SETTINGS")
                        && let Some(settings) = crate::settings_window::settings_hwnd()
                        && let Err(e) = capture_screen_region(
                            settings.0,
                            std::path::Path::new(&path2),
                        )
                    {
                        eprintln!("capture settings failed: {e:#}");
                    }
                    // `PM_NATIVE_CAPTURE_DIALOGS=<dir>`: each Dialog window
                    // (the Export sheet) as `<dir>\dialog_{i}.png`.
                    if let Ok(dir) = std::env::var("PM_NATIVE_CAPTURE_DIALOGS") {
                        let dir = PathBuf::from(dir);
                        for (i, dialog) in dialog_hwnds().iter().enumerate() {
                            if let Err(e) = capture_window(
                                dialog.0,
                                &dir.join(format!("dialog_{i}.png")),
                            ) {
                                eprintln!("capture dialog {i} failed: {e:#}");
                            }
                        }
                    }
                    let _ = cx.update(|cx| {
                        // Pop-ups are separate windows; capture them too.
                        crate::win::popup::capture_open(&path, cx);
                        cx.quit()
                    });
                })
                .detach();
            }
            editor
        },
    );
    if let Err(e) = result {
        eprintln!("Could not open editor: {e}");
    }
}
/// Development builds only: `--open a,b` (`PM_NATIVE_REVIEW_OPEN`) runs those
/// commands in the first editor window once it has settled.
#[cfg(debug_assertions)]
pub(crate) fn review_splitter(
    action: &str,
    x: f32,
    y: f32,
    offset: f32,
    window: &mut Window,
    cx: &mut App,
) {
    thread_local! { static ORIGIN: std::cell::Cell<Option<(f32, f32)>> = const { std::cell::Cell::new(None) }; }
    ORIGIN.with(|origin| {
        if action == "press" {
            origin.set(Some((x, y)));
        }
        if let Some((x, y)) = origin.get() {
            review_pointer(&format!("{action}:{x}:{}", y + offset), window, cx);
        }
        if action == "release" {
            origin.set(None);
        }
    });
}
/// Development builds: `pointer:x:y`, `click:x:y`, `dblclick:x:y` and
/// `drag:x:y:x:y` (window points) as GPUI input; `press:x:y`, `move:x:y` and
/// `release:x:y` split a drag. False for any other name.
pub(crate) fn review_pointer(name: &str, window: &mut Window, cx: &mut App) -> bool {
    // `pop:<kind>:x:y` dispatches into the open pop-up window (its own
    // coordinate space) — hover/click for menus and flyouts.
    if let Some(rest) = name.strip_prefix("pop:") {
        let Some((kind, rest)) = rest.split_once(':') else {
            return false;
        };
        let at: Vec<f32> = rest.split(':').filter_map(|v| v.parse().ok()).collect();
        if at.len() != 2 {
            return false;
        }
        return crate::win::popup::review_dispatch(kind, at[0], at[1], cx);
    }
    let mut parts = name.split(':');
    let kind = parts.next().unwrap_or_default();
    if !matches!(
        kind,
        "pointer" | "click" | "dblclick" | "rclick" | "drag" | "press" | "move" | "release"
    ) {
        return false;
    }
    let at: Vec<f32> = parts.filter_map(|v| v.parse().ok()).collect();
    if at.len() != if kind == "drag" { 4 } else { 2 } {
        return false;
    }
    let position = gpui::point(gpui::px(at[0]), gpui::px(at[1]));
    let modifiers = gpui::Modifiers::default();
    let moved = |position, held: bool| {
        gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent {
            position,
            pressed_button: held.then_some(gpui::MouseButton::Left),
            modifiers,
        })
    };
    let down = |position, click_count| {
        gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
            button: gpui::MouseButton::Left,
            position,
            modifiers,
            click_count,
            first_mouse: false,
        })
    };
    let up = |position, click_count| {
        gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
            button: gpui::MouseButton::Left,
            position,
            modifiers,
            click_count,
        })
    };
    if kind == "rclick" {
        window.dispatch_event(moved(position, false), cx);
        window.dispatch_event(
            gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                button: gpui::MouseButton::Right,
                position,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                button: gpui::MouseButton::Right,
                position,
                modifiers,
                click_count: 1,
            }),
            cx,
        );
        return true;
    }
    match kind {
        "press" => {
            REVIEW_HELD.store(true, std::sync::atomic::Ordering::Relaxed);
            window.dispatch_event(moved(position, false), cx);
            window.dispatch_event(down(position, 1), cx);
            return true;
        }
        "move" => {
            window.dispatch_event(moved(position, true), cx);
            return true;
        }
        "release" => {
            REVIEW_HELD.store(false, std::sync::atomic::Ordering::Relaxed);
            window.dispatch_event(moved(position, true), cx);
            window.dispatch_event(up(position, 1), cx);
            return true;
        }
        _ => {}
    }
    window.dispatch_event(moved(position, false), cx);
    match kind {
        "drag" => {
            let to = gpui::point(gpui::px(at[2]), gpui::px(at[3]));
            window.dispatch_event(down(position, 1), cx);
            for step in 1..=8 {
                let along = position + (to - position) * (step as f32 / 8.);
                window.dispatch_event(moved(along, true), cx);
            }
            window.dispatch_event(up(to, 1), cx);
        }
        "click" | "dblclick" => {
            for click_count in 1..=if kind == "click" { 1 } else { 2 } {
                window.dispatch_event(down(position, click_count), cx);
                window.dispatch_event(up(position, click_count), cx);
            }
        }
        _ => {}
    }
    true
}
fn review_open(editor: WeakEntity<view::Editor>, handle: AnyWindowHandle, cx: &mut App) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    let Some(names) = std::env::var("PM_NATIVE_REVIEW_OPEN")
        .ok()
        .filter(|_| cfg!(debug_assertions))
    else {
        return;
    };
    ONCE.call_once(|| {
        cx.spawn(async move |cx| {
            // Wait for the project and built-ins to load, then space the commands out.
            let mut wait = 8;
            for name in names.split(',').map(str::trim).filter(|n| !n.is_empty()) {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(wait))
                    .await;
                wait = 3;
                // `type:<text>` queues text for the focused field.
                if let Some(text) = name.strip_prefix("type:") {
                    crate::typing::push_typed(text);
                    wait = 1;
                    continue;
                }
                // `drop:<path>` lands files as a file drop from Explorer.
                if let Some(path) = name.strip_prefix("drop:") {
                    let path = std::path::PathBuf::from(path);
                    let _ = handle.update(cx, |_, _window, cx| {
                        editor.update(cx, |v, cx| {
                            if let Some(i) = &v.integration {
                                i.drop_paths(vec![path], cx);
                            }
                        });
                    });
                    wait = 4;
                    continue;
                }
                // `exportRun:<format>:<path>` runs a real export with the
                // project's own options — no sheet, no save panel.
                if let Some(spec) = name.strip_prefix("exportRun:") {
                    let (format, path) = spec.split_once(':').unwrap_or((spec, ""));
                    let cmd = native::Command {
                        name: "exportRun".into(),
                        args: vec![
                            serde_json::Value::String(format.into()),
                            serde_json::Value::String(path.into()),
                        ],
                        token: None,
                    };
                    let _ = handle.update(cx, |_, window, cx| {
                        editor.update(cx, |v, cx| v.command(cmd, window, cx))
                    });
                    wait = 6;
                    continue;
                }
                // `settings:<id>` leaves Settings on section `id`.
                if let Some(page) = name.strip_prefix("settings:") {
                    // Set before the panel's first read, on the review thread.
                    unsafe { std::env::set_var("PM_NATIVE_SETTINGS_PAGE", page) };
                    let cmd = native::Command {
                        name: "settings".into(),
                        args: Vec::new(),
                        token: None,
                    };
                    let _ = handle.update(cx, |_, window, cx| {
                        editor.update(cx, |v, cx| v.command(cmd, window, cx))
                    });
                    wait = 6;
                    continue;
                }
                // Menubar and palette development actions.
                if name == "menubar" || name == "palette" || name.starts_with("menu:") {
                    let _ = handle.update(cx, |_, window, cx| {
                        editor.update(cx, |v, _cx| {
                            if let Some(host) = &v.host {
                                if name == "menubar" {
                                    host.borrow().menubar_open.set(true);
                                } else if name == "palette" {
                                    let state = host
                                        .borrow()
                                        .menu_state
                                        .borrow()
                                        .clone()
                                        .unwrap_or_default();
                                    host.borrow_mut().open_palette(&state);
                                } else {
                                    let title = name.trim_start_matches("menu:");
                                    let host = host.borrow();
                                    host.menubar_open.set(true);
                                    // Anchors paint while the row is up; an
                                    // earlier `menubar` action gives the row
                                    // a frame to record them.
                                    let at = host
                                        .menubar_anchors
                                        .borrow()
                                        .iter()
                                        .find(|(t, _, _)| t == title)
                                        .map(|(_, x, y)| (*x, *y));
                                    if let Some(at) = at {
                                        host.open_menu_title(title, at);
                                    } else {
                                        eprintln!("review menu:{title}: no painted anchor");
                                    }
                                }
                            }
                        });
                        window.refresh();
                    });
                    wait = 3;
                    continue;
                }
                if handle
                    .update(cx, |_, window, cx| review_pointer(name, window, cx))
                    .unwrap_or(false)
                {
                    wait = 1;
                    continue;
                }
                let cmd = native::Command {
                    name: name.into(),
                    args: Vec::new(),
                    token: None,
                };
                let _ = handle.update(cx, |_, window, cx| {
                    editor.update(cx, |v, cx| v.command(cmd, window, cx))
                });
                if name.starts_with("reviewSplitter:") {
                    wait = 1;
                }
            }
        })
        .detach();
    });
}
struct Settings {
    motion: crate::motion::Motion<u64>,
    tokens: Tokens,
    selected: usize,
    focus: FocusHandle,
}
const SECTIONS: [&str; 5] = [
    "Project",
    "General",
    "Accounts",
    "Transcription",
    "Extensions",
];
impl Settings {
    fn motion(&mut self) -> &mut crate::motion::Motion<u64> {
        &mut self.motion
    }
}
impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.motion.frame(window);
        let t = self.tokens.clone();
        let kit = crate::kit::Kit::new(&t, &self.motion, Self::motion, window, cx);
        let mut sidebar = kit.utility_sidebar();
        for (i, section) in SECTIONS.iter().enumerate() {
            let symbol = [
                "folder",
                "gearshape",
                "person.crop.circle",
                "waveform",
                "puzzlepiece.extension",
            ][i];
            sidebar = sidebar.child(
                kit.nav_row(
                    format!("settings-{i}"),
                    symbol,
                    (*section).into(),
                    None,
                    i == self.selected,
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.selected = i;
                    cx.notify();
                })),
            );
        }
        // This fallback is reachable when the shell has no Controller integration.
        let body = div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(kit.empty_state(
                "gearshape",
                SECTIONS[self.selected],
                "Open a project to change its settings.",
            ));
        kit.utility_window(
            "Settings",
            Some(sidebar.into_any_element()),
            vec![],
            body.into_any_element(),
            vec![],
        )
        .track_focus(&self.focus)
        .on_key_down(cx.listener(|v, e: &KeyDownEvent, w, cx| {
            match e.keystroke.key.as_str() {
                "up" => v.selected = v.selected.saturating_sub(1),
                "down" => v.selected = (v.selected + 1).min(SECTIONS.len() - 1),
                "home" => v.selected = 0,
                "end" => v.selected = SECTIONS.len() - 1,
                "escape" => w.remove_window(),
                _ => {}
            }
            cx.notify();
        }))
    }
}
pub(crate) fn open_settings(cx: &mut App) {
    let existing = cx
        .windows()
        .into_iter()
        .find(|w| w.downcast::<Settings>().is_some());
    if let Some(w) = existing {
        let _ = w.update(cx, |_, w, _| w.activate());
        return;
    }
    let t = tokens();
    let m = t.metrics;
    let _ = cx.open_window(
        WindowOptions::new()
            .titlebar(Some(TitlebarOptions {
                title: Some("Settings".into()),
                ..Default::default()
            }))
            .window_bounds(Some(WindowBounds::Windowed(Bounds::new(
                point(px(m.toolbar), px(m.toolbar)),
                size(px(m.settings_width), px(m.settings_height)),
            )))),
        |w, cx| {
            let entity = cx.new(|cx| Settings {
                motion: crate::motion::Motion::default(),
                tokens: t,
                selected: 0,
                focus: cx.focus_handle(),
            });
            let f = entity.read(cx).focus.clone();
            w.focus(&f, cx);
            entity
        },
    );
}

/// Window keys the agent's menus attach to (window + its parent chain).
/// Windows: just the window's own HWND for now.
pub fn agent_menu_windows(window: &host::NativeWindow) -> Vec<usize> {
    vec![window.0.0 as usize]
}

/// Lay a popover's chrome on a GPUI window: the behind-window blur the
/// Mac's popover material gives (`DWMWA_SYSTEMBACKDROP_TYPE` transient,
/// Acrylic) plus rounded corners for the sheet's `popover_radius` look.
/// Older builds refuse the attribute quietly and keep the solid token
/// colour, matching the Mac's Reduce Transparency fallback.
pub fn popover_frame(w: &gpui::Window, _t: &pm_design::Tokens) {
    apply_backdrop(
        w,
        windows::Win32::Graphics::Dwm::DWMSBT_TRANSIENTWINDOW,
    );
    use windows::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DWM_WINDOW_CORNER_PREFERENCE,
    };
    if let Some(hwnd) = hwnd_of(w) {
        let round = DWM_WINDOW_CORNER_PREFERENCE(2); // DWMWCP_ROUND
        unsafe {
            let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &round as *const _ as *const _,
                std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Shell services the app calls on either OS. Each reports `pending` once and
// returns the neutral answer until the Win32 chrome behind it is built.
// ---------------------------------------------------------------------------

/// Finish an in-flight field edit before a state read: on Windows the field
/// drains held keys itself (`typing::take_held`), so this only drops keys
/// whose wait ran out.
pub fn flush_typing() {
    crate::typing::drop_expired();
}
/// Activate a menu item by its command name: `name` is `command` or
/// `command/arg/…` (review URLs pass string arguments through the path).
/// Routed like `active_send`: the frontmost editor window, else any host.
pub fn send_menu_command(name: &str) {
    let mut parts = name.split('/');
    let command = parts.next().unwrap_or_default();
    let args: Vec<serde_json::Value> = parts.map(serde_json::Value::from).collect();
    if command == crate::menu::QUIT_COMMAND {
        run_quit_hook();
        return;
    }
    let Some(host) = command_host() else {
        return;
    };
    host.borrow().send_command(command, args);
}
/// The host a windowless ask (menu commands, the screen sampler) should
/// live on: the foreground editor's host, else the first.
pub fn any_host() -> Option<Rc<std::cell::RefCell<host::Host>>> {
    command_host()
}
/// The window menu commands should go to: the foreground editor's host
/// (walking owner chains, so a palette or sheet counts as its editor),
/// else the first host when nothing of ours is frontmost.
fn command_host() -> Option<Rc<std::cell::RefCell<host::Host>>> {
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOTOWNER, GetAncestor, GetForegroundWindow};
    let mut hwnd = unsafe { GetForegroundWindow() };
    while !hwnd.0.is_null() {
        if let Some(host) = host::for_hwnd(hwnd) {
            return Some(host);
        }
        let owner = unsafe { GetAncestor(hwnd, GA_ROOTOWNER) };
        if owner.0.is_null() || owner == hwnd {
            break;
        }
        hwnd = owner;
    }
    host::all().into_iter().next()
}
/// A window's HWND from its GPUI handle, if it has one.
fn hwnd_of(w: &gpui::Window) -> Option<windows::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let RawWindowHandle::Win32(handle) =
        HasWindowHandle::window_handle(w).ok()?.as_raw()
    else {
        return None;
    };
    Some(windows::Win32::Foundation::HWND(handle.hwnd.get() as *mut _))
}
/// `DwmSetWindowAttribute` with the Windows 11 backdrop type; silently
/// ignored on Windows 10, which keeps the token's solid colour.
fn apply_backdrop(w: &gpui::Window, kind: windows::Win32::Graphics::Dwm::DWM_SYSTEMBACKDROP_TYPE) {
    use windows::Win32::Graphics::Dwm::{
        DWM_SYSTEMBACKDROP_TYPE, DWMWA_SYSTEMBACKDROP_TYPE, DwmSetWindowAttribute,
    };
    if let Some(hwnd) = hwnd_of(w) {
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                &kind as *const _ as *const _,
                std::mem::size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
            );
        }
    }
}
/// Lay a window's backdrop material: Mica where the Mac lays its
/// behind-window blur (`backdrop`+`ground`), the token colour where DWM
/// can't (Windows 10).
pub fn window_backdrop(w: &gpui::Window, _t: &pm_design::Tokens) {
    apply_backdrop(w, windows::Win32::Graphics::Dwm::DWMSBT_MAINWINDOW);
}
/// Resize a window keeping its top edge, the client growing to `height`
/// and capped at `tallest` (the Mac's `pmPinSheetTop:` pair).
pub fn resize_from_top(w: &gpui::Window, height: f32, tallest: f32, cx: &mut gpui::App) {
    let Some(hwnd) = hwnd_of(w) else {
        return;
    };
    cx.spawn(async move |_| {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetClientRect, GetWindowRect, SWP_NOZORDER, SetWindowPos,
        };
        unsafe {
            let (mut frame, mut client) = (RECT::default(), RECT::default());
            let _ = GetWindowRect(hwnd, &mut frame);
            let _ = GetClientRect(hwnd, &mut client);
            let client_h = (client.bottom - client.top) as f32;
            let grow = height.min(tallest) - client_h;
            if grow.abs() < 0.25 {
                return;
            }
            let tall = frame.bottom - frame.top + grow as i32;
            let _ = SetWindowPos(
                hwnd,
                None,
                frame.left,
                frame.top,
                frame.right - frame.left,
                tall,
                SWP_NOZORDER,
            );
        }
    })
    .detach();
}
/// Whether new windows prefer tabs. Switching to Tabs joins the open
/// editors under the one in use; switching back gives each its own strip
/// (the Mac's `applyTabsMode`: separate windows, none closed).
pub fn apply_tabs_mode(tabs: bool) {
    crate::set_tabs_mode(tabs);
    let hosts = host::all();
    if tabs {
        // The window in use leads; the rest join its group.
        let Some(leader) = command_host().or_else(|| hosts.first().cloned()) else {
            return;
        };
        leader.borrow().system("mergeAllWindows");
    } else {
        for host in hosts {
            host.borrow().detach_tab();
        }
    }
    for host in host::all() {
        host.borrow().sync_tabs();
    }
}
/// The visibility state a held tab group should release with: only the
/// selected member visible.
fn held_tab_visibility(active: HWND, members: &[HWND]) -> Vec<(HWND, bool)> {
    members
        .iter()
        .copied()
        .map(|hwnd| (hwnd, hwnd == active))
        .collect()
}

/// Show `window` in its tab group: it comes forward and the group's
/// strips redraw (the Mac's `setSelectedWindow` + `TAB_SHOWN`).
pub fn show_in_tab_group(window: &host::NativeWindow) {
    if let Some(host) = host::for_native(window) {
        if gpui_windows::window_held(window.0) {
            let members = host
                .borrow()
                .group_members()
                .into_iter()
                .map(|member| member.borrow().window.0)
                .collect::<Vec<_>>();
            for (hwnd, visible) in held_tab_visibility(window.0, &members) {
                gpui_windows::set_held_window_visibility(hwnd, visible);
            }
            gpui_windows::focus_held_window(window.0);
        } else {
            use windows::Win32::UI::WindowsAndMessaging::{
                SW_RESTORE, SetForegroundWindow, ShowWindow,
            };
            unsafe {
                let _ = ShowWindow(window.0, SW_RESTORE);
                let _ = SetForegroundWindow(window.0);
            }
        }
        for member in host.borrow().group_members() {
            member.borrow().sync_tabs();
        }
    }
}
/// Ask `window` to close (WM_CLOSE through the normal path).
pub fn request_close(window: &host::NativeWindow) {
    use windows::Win32::Foundation::WPARAM;
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
    unsafe {
        let _ = PostMessageW(Some(window.0), WM_CLOSE, WPARAM(0), windows::Win32::Foundation::LPARAM(0));
    }
}
/// The front window's session id, if the foreground HWND is one of ours.
pub fn front_window_id() -> Option<u64> {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let front = unsafe { GetForegroundWindow() };
    host::all()
        .into_iter()
        .find(|h| h.borrow().window.0 == front)
        .map(|h| h.borrow().window_id.get())
        .filter(|id| *id != 0)
}
/// The session ids of the editor windows open now.
pub fn live_window_ids() -> Vec<u64> {
    host::all()
        .into_iter()
        .map(|h| h.borrow().window_id.get())
        .filter(|id| *id != 0)
        .collect()
}
/// Whether `window` is on screen.
pub fn window_shown(window: &host::NativeWindow) -> bool {
    window.isVisible() && !window.isMiniaturized()
}
thread_local! {
    /// The app's View ▸ Viewer section (the Mac's injected NSMenu section),
    /// registered once by `viewer2::menu::install`; `menubar` appends it to
    /// View each build, checkmarks and all.
    static VIEWER_MENU: std::cell::RefCell<Vec<crate::host_model::MenuEntry>> =
        const { std::cell::RefCell::new(Vec::new()) };
}
/// Register the Viewer section's rows (`viewer2::menu::install`, app side).
pub fn set_viewer_menu(entries: Vec<crate::host_model::MenuEntry>) {
    VIEWER_MENU.with(|m| *m.borrow_mut() = entries);
}
/// The registered Viewer rows, or none before the first viewer installs.
pub(crate) fn viewer_menu_entries() -> Vec<crate::host_model::MenuEntry> {
    VIEWER_MENU.with(|m| m.borrow().clone())
}
thread_local! {
    /// The contributed extension menu sections (`set_extension_menus`), read
    /// when a menubar popup builds its rows as the Mac tags its NSMenuItems.
    static EXT_MENUS: std::cell::RefCell<Vec<crate::host_model::ExtensionMenuSection>> =
        const { std::cell::RefCell::new(Vec::new()) };
}
/// Register the extension-contributed menu sections (the Mac's
/// `set_extension_menus` re-syncing `mainMenu`).
pub fn set_extension_menus(sections: &[crate::host_model::ExtensionMenuSection]) {
    EXT_MENUS.with(|m| *m.borrow_mut() = sections.to_vec());
}
/// The contributed sections; the popup merges them when it builds.
pub(crate) fn extension_menu_sections() -> Vec<crate::host_model::ExtensionMenuSection> {
    EXT_MENUS.with(|m| m.borrow().clone())
}
thread_local! {
    /// `set_quit_hook`'s callback (the quit coordinator's `chosen`), answered
    /// by `run_quit_hook` like the Mac's `install_quit_action`.
    static QUIT_HOOK: std::cell::RefCell<Option<std::rc::Rc<dyn Fn()>>> =
        const { std::cell::RefCell::new(None) };
}
/// A callback run before the app quits, answered by the Quit item.
pub fn set_quit_hook(hook: impl Fn() + 'static) {
    QUIT_HOOK.with(|h| *h.borrow_mut() = Some(std::rc::Rc::new(hook)));
}
/// The Quit item's action (`QUIT_COMMAND`): the coordinator's hook once
/// `set_quit_hook` installed it, the process's own end until then.
pub fn run_quit_hook() {
    match QUIT_HOOK.with(|h| h.borrow().clone()) {
        Some(hook) => hook(),
        None => std::process::exit(0),
    }
}
/// The `(window, sheet)` blocking a quit, if any. A Windows sheet is the
/// window's own overlay, so the blocker pairs the window with itself.
pub fn quit_blocker_window() -> Option<(host::NativeWindow, host::NativeWindow)> {
    host::all()
        .into_iter()
        .find(|host| host.borrow().sheet_attached())
        .map(|host| host.borrow().window)
        .map(|window| (window, window))
}
/// Every sheet overlay, ended (`platform::end_all_sheets`).
pub fn end_sheets() {
    for host in host::all() {
        host.borrow().sheet_close();
    }
}
/// Order `window` in front of the app's other windows.
pub fn bring_forward(window: &host::NativeWindow) {
    window.makeKeyAndOrderFront(None);
}
/// The system accent colour as RGB; from DWM colorization.
pub fn system_accent(_scheme: pm_design::Scheme) -> Option<u32> {
    use windows::Win32::Graphics::Dwm::DwmGetColorizationColor;
    let mut color = 0u32;
    let mut opaque = windows::core::BOOL::default();
    unsafe { DwmGetColorizationColor(&mut color, &mut opaque) }.ok()?;
    Some(color & 0x00FF_FFFF)
}
// ---------------------------------------------------------------------------
// Viewer preferences (NSUserDefaults' role): booleans by key, kept in
// `viewer-preferences.json` in the process's profile. `note_profile` records
// the profile the first `Host::set_model_picker_profile` reports.
// ---------------------------------------------------------------------------
static PROFILE_DIR: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
static VIEWER_PREFS: std::sync::Mutex<Option<std::collections::BTreeMap<String, bool>>> =
    std::sync::Mutex::new(None);
/// The profile folder the app presented (`Host::set_model_picker_profile`).
pub(crate) fn note_profile(profile: &std::path::Path) {
    let mut slot = PROFILE_DIR.lock().unwrap();
    if slot.as_deref() != Some(profile) {
        *slot = Some(profile.to_owned());
        *VIEWER_PREFS.lock().unwrap() = None;
    }
}
fn prefs_path() -> Option<PathBuf> {
    PROFILE_DIR
        .lock()
        .unwrap()
        .as_ref()
        .map(|p| p.join("viewer-preferences.json"))
}
fn prefs() -> std::sync::MutexGuard<'static, Option<std::collections::BTreeMap<String, bool>>> {
    let mut prefs = VIEWER_PREFS.lock().unwrap();
    if prefs.is_none()
        && let Some(path) = prefs_path()
    {
        *prefs = Some(
            std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default(),
        );
    }
    prefs
}
/// A persisted viewer toggle (View-menu checkmark); `default` until stored.
pub fn viewer_preference(key: &str, default: bool) -> bool {
    prefs()
        .as_ref()
        .and_then(|m| m.get(key).copied())
        .unwrap_or(default)
}
/// Persist a viewer toggle (its menu checkmark's backing store).
pub fn set_viewer_preference(key: &str, value: bool) {
    let mut prefs = prefs();
    let Some(path) = prefs_path() else {
        return;
    };
    let map = prefs.get_or_insert_with(Default::default);
    map.insert(key.to_owned(), value);
    drop(prefs);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(bytes) = serde_json::to_vec(&*VIEWER_PREFS.lock().unwrap()) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, &bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}
/// Tag a window for the editor's tab group; pending.
pub fn editor_window_tabbing(_window: &host::NativeWindow) {}
thread_local! {
    /// `history_titles`' latest Undo/Redo names, applied when the menubar's
    /// Edit rows are built (`popup::menubar`, as `history_title` does on the
    /// Mac's live NSMenu).
    static HISTORY_TITLES: std::cell::RefCell<[Option<String>; 2]> =
        const { std::cell::RefCell::new([None, None]) };
    /// `check_view3d`'s answers, by the item's `[group, value]` args.
    static VIEW3D_CHECKS: std::cell::RefCell<std::collections::BTreeMap<(String, String), bool>> =
        std::cell::RefCell::new(std::collections::BTreeMap::new());
}
/// Retitle the Undo/Redo items: stores the names; the menubar applies them
/// when its Edit rows are next built (menus rebuild on each open here).
pub fn history_titles(undo: Option<&str>, redo: Option<&str>) {
    HISTORY_TITLES
        .with(|h| *h.borrow_mut() = [undo.map(str::to_owned), redo.map(str::to_owned)]);
}
/// The stored Undo/Redo names for the menubar builder.
pub(crate) fn history_titles_get() -> [Option<String>; 2] {
    HISTORY_TITLES.with(|h| h.borrow().clone())
}
/// The row's title, as `history_item_title` on the Mac: "Undo Move Panel"
/// while the shell owns panel moves, else "Undo {history label}" or the
/// plain verb.
pub(crate) fn history_item_title(index: usize, workspace: bool, project: Option<&str>) -> String {
    let verb = ["Undo", "Redo"][index];
    if workspace {
        format!("{verb} Move Panel")
    } else {
        project.map_or_else(|| verb.to_owned(), |label| format!("{verb} {label}"))
    }
}
/// Refresh the View ▸ 3D checkmarks: evaluates `on(group, value)` for every
/// 3D-view item and stores the answers for the menubar's next build.
pub fn check_view3d(on: &dyn Fn(&str, &str) -> bool) {
    let mut checks = std::collections::BTreeMap::new();
    for item in crate::menu::view3d() {
        if let [serde_json::Value::String(group), serde_json::Value::String(value)] =
            item.args.as_slice()
        {
            checks.insert((group.clone(), value.clone()), on(group, value));
        }
    }
    VIEW3D_CHECKS.with(|c| *c.borrow_mut() = checks);
}
/// Whether `check_view3d` last marked `args` (`[group, value]`) on.
pub(crate) fn view3d_checked(args: &[serde_json::Value]) -> bool {
    let [serde_json::Value::String(group), serde_json::Value::String(value)] = args else {
        return false;
    };
    VIEW3D_CHECKS.with(|c| c.borrow().get(&(group.clone(), value.clone())).copied().unwrap_or_default())
}
/// The Mac's hidden-window palette regression probe; its only caller is
/// the `palette_typing` test, which is macOS-only, so nothing runs here.
pub fn check_palette_typing() {}
/// Renders a picker to PNG for the `capture_agent_pickers` fixture, which
/// is macOS-only (`fn main() {}` elsewhere), so nothing calls this on
/// Windows. Returns `None` until a Windows fixture needs it.
pub fn capture_agent_picker(
    _t: &pm_design::Tokens,
    _input: &serde_json::Value,
    _owner: crate::layout::Rect,
    _anchor: crate::layout::Rect,
    _query: &str,
) -> Option<(Vec<u8>, crate::layout::Rect, Vec<String>)> {
    None
}
/// An `rrggbb` colour as linear-ish components; placeholder shape for callers.
pub fn native_color(rgb: u32) -> [f64; 4] {
    [
        ((rgb >> 16) & 255) as f64 / 255.,
        ((rgb >> 8) & 255) as f64 / 255.,
        (rgb & 255) as f64 / 255.,
        1.,
    ]
}
/// The viewer's window rect and canvas crop; pending (raster host).
pub fn viewer_window(
    _slot: [f64; 2],
    _canvas: [f64; 2],
    _scale: f64,
    _pan: [f64; 2],
) -> ([f64; 4], Option<[u32; 4]>) {
    ([0.; 4], None)
}
/// The viewer's native layer placement; pending (raster host).
pub mod viewer_slot {}

/// A screen-region pick over a window (the Mac's crosshair child panel, as
/// a layered owned window).
#[path = "region_pick.rs"]
pub mod region_pick;

/// Copies the window's painted pixels using PrintWindow with
/// PW_RENDERFULLCONTENT, which reaches DirectComposition-hosted content.
pub fn capture_window_image(
    hwnd: windows::Win32::Foundation::HWND,
) -> Option<image::RgbaImage> {
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap,
        CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits,
        ReleaseDC, SRCCOPY, SelectObject,
    };
    use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    const PW_RENDERFULLCONTENT: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(0x2);
    unsafe {
        let mut rect = std::mem::zeroed();
        GetWindowRect(hwnd, &mut rect).ok()?;
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 {
            return None;
        }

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
            .ok()?;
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
    }
}

/// Copies the window's painted pixels into `path`.
pub(crate) fn capture_window(
    hwnd: windows::Win32::Foundation::HWND,
    path: &std::path::Path,
) -> anyhow::Result<()> {
    use anyhow::Context as _;
    capture_window_image(hwnd)
        .context("window capture returned no pixels")?
        .save(path)?;
    Ok(())
}

/// Writes `bgra` (top-down, BI_RGB `GetDIBits` output) to `path` as RGBA PNG.
fn bitmap_to_png(
    mut bgra: Vec<u8>,
    width: i32,
    height: i32,
    path: &std::path::Path,
) -> anyhow::Result<()> {
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2); // BGRA -> RGBA
        px[3] = 255;
    }
    rgba_to_png(bgra, width, height, path)
}
/// Writes top-down RGBA to `path` as PNG.
fn rgba_to_png(
    rgba: Vec<u8>,
    width: i32,
    height: i32,
    path: &std::path::Path,
) -> anyhow::Result<()> {
    use anyhow::Context as _;
    image::RgbaImage::from_raw(width as u32, height as u32, rgba)
        .context("capture buffer size mismatch")?
        .save(path)?;
    Ok(())
}

/// Captures what the *screen* shows across `hwnd`'s rect — a BitBlt from the
/// desktop DC, so it sees pop-ups composited over the editor the way the eye
/// does (PrintWindow flattens a transparent pop-up's alpha to black).
pub(crate) fn capture_screen_region(
    hwnd: windows::Win32::Foundation::HWND,
    path: &std::path::Path,
) -> anyhow::Result<()> {
    let shot = screen_pixels(hwnd)?;
    rgba_to_png(shot.rgba, shot.width, shot.height, path)
}

/// A screen grab across `hwnd`'s rect: top-down RGBA pixels plus the rect's
/// screen origin, so a caller can map client/screen points into the buffer.
/// The colour sampler reads this; `capture_screen_region` writes it as PNG.
#[derive(Clone)]
pub struct ScreenPixels {
    /// Top-down RGBA, `width * height * 4` bytes.
    pub rgba: Vec<u8>,
    pub width: i32,
    pub height: i32,
    /// The captured rect's screen-space origin (device pixels).
    pub origin: (i32, i32),
}
/// The screen grab behind `screen_pixels`/`capture_screen_region`.
pub fn screen_pixels(
    hwnd: windows::Win32::Foundation::HWND,
) -> anyhow::Result<ScreenPixels> {
    use anyhow::Context as _;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap,
        CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits,
        ReleaseDC, SRCCOPY, SelectObject,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    unsafe {
        let mut rect = std::mem::zeroed();
        GetWindowRect(hwnd, &mut rect)?;
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        anyhow::ensure!(width > 0 && height > 0, "window has empty bounds");

        let screen_dc = GetDC(None);
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        let bitmap = CreateCompatibleBitmap(screen_dc, width, height);
        let previous = SelectObject(mem_dc, bitmap.into());
        BitBlt(
            mem_dc,
            0,
            0,
            width,
            height,
            Some(screen_dc),
            rect.left,
            rect.top,
            SRCCOPY,
        )
        .ok()
        .context("screen BitBlt failed")?;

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
        ReleaseDC(None, screen_dc);
        for px in bgra.chunks_exact_mut(4) {
            px.swap(0, 2); // BGRA -> RGBA
            px[3] = 255;
        }
        Ok(ScreenPixels {
            rgba: bgra,
            width,
            height,
            origin: (rect.left, rect.top),
        })
    }
}


#[cfg(test)]
mod held_windows_tests {
    use super::held_tab_visibility;
    use windows::Win32::Foundation::HWND;

    #[::core::prelude::v1::test]
    fn held_windows_tab_visibility_selects_only_the_active_member() {
        let members = [HWND(1 as _), HWND(2 as _), HWND(3 as _)];
        let plan = held_tab_visibility(members[1], &members);
        assert_eq!(
            plan.iter().map(|(_, visible)| *visible).collect::<Vec<_>>(),
            vec![false, true, false]
        );
        assert!(plan.iter().all(|(hwnd, _)| members.contains(hwnd)));
    }
}
