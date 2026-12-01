//! Windows stand-ins for `crate::platform` (AppKit services: panels,
//! pasteboard, quit coordination, window handles). What Win32 answers
//! directly is answered; the rest reports through `pm_shell::pending`.
use gpui::Window;
use std::path::PathBuf;

fn ready<T: Send + 'static>(value: T) -> async_channel::Receiver<T> {
    let (tx, rx) = async_channel::bounded(1);
    let _ = tx.try_send(value);
    rx
}

/// The window's native handle (what `Retained<NSWindow>` is on macOS),
/// shared with `pm_shell::Host::window` so callers can pass either source.
pub type Native = pm_shell::NativeWindow;

/// A main-thread token, when the platform needs one for window work.
pub struct MainThread;
/// Windows needs no marker: GPUI code already runs on the main thread.
pub fn main_thread() -> Option<MainThread> {
    Some(MainThread)
}

/// `Retained<QuitDelegate>` keeps the same name on both platforms.
pub type QuitGuard = QuitDelegate;

/// A background (development) launch never orders windows front.
pub fn quit_would_hold() -> bool {
    false
}
/// Run `work` once the app is shown again (at once when already shown).
pub fn when_shown(work: impl FnOnce() + 'static) {
    work()
}
/// End `sheet` on `window` as aborted; no sheets exist yet.
pub fn end_sheet(_window: &Native, _sheet: &Native) {
    pm_shell::pending("end sheet");
}

/// WM_* messages Powermove answers itself: the SIGTERM-alike queue the quit
/// coordinator listens on. Windows console control events reach the process
/// through SetConsoleCtrlHandler; until then nothing is delivered.
pub fn route_sigterm() {}

/// Signals from [`route_sigterm`], for the quit coordinator.
pub fn terminations() -> async_channel::Receiver<()> {
    pm_shell::pending("terminations");
    let (_tx, rx) = async_channel::bounded(1);
    rx
}

/// The LUT the open panel is asked for (a `.cube`), if one is chosen.
pub fn lut_file(_window: &Native) -> async_channel::Receiver<Option<PathBuf>> {
    pm_shell::pending("lut_file");
    ready(None)
}
/// The CDL the open panel is asked for (a `.cdl`), if one is chosen.
pub fn cdl_file(_window: &Native) -> async_channel::Receiver<Option<PathBuf>> {
    pm_shell::pending("cdl_file");
    ready(None)
}
/// Every sheet the window shows, ended before another opens.
pub fn end_all_sheets() {}

/// One file the open/save panel returns, or none.
pub fn paths(_window: &Native, save: bool) -> async_channel::Receiver<Option<PathBuf>> {
    paths_named_in(_window, save, "", None)
}
/// One file the open/save panel returns, named `name` for a save.
pub fn paths_named(
    window: &Native,
    save: bool,
    name: &str,
) -> async_channel::Receiver<Option<PathBuf>> {
    paths_named_in(window, save, name, None)
}
/// One file the open/save panel returns, `start` its folder.
pub fn paths_named_in(
    _window: &Native,
    _save: bool,
    _name: &str,
    _start: Option<&std::path::Path>,
) -> async_channel::Receiver<Option<PathBuf>> {
    pm_shell::pending("paths");
    ready(None)
}

/// A busy assertion while `Self` is alive (App Nap on macOS).
pub struct Busy;
impl Busy {
    /// Reason is user-facing on macOS; power assertions are not wired on
    /// Windows yet.
    pub fn begin(_reason: &str) -> Self {
        Self
    }
}

/// Open `url` in the default browser (`NSWorkspace.openURL`).
pub fn open_url(url: &str) -> bool {
    std::process::Command::new("cmd")
        .args(["/c", "start", "", url])
        .spawn()
        .is_ok()
}

/// Files an import panel returns (empty until the panel is wired).
pub fn import_paths(
    _window: &Native,
    _folders: bool,
    _multiple: bool,
    _extensions: &[&str],
) -> async_channel::Receiver<Vec<PathBuf>> {
    pm_shell::pending("import_paths");
    ready(vec![])
}
/// Media files an import panel returns.
pub fn import_media_paths(
    _window: &Native,
    _extensions: &[&str],
) -> async_channel::Receiver<Vec<PathBuf>> {
    pm_shell::pending("import_media_paths");
    ready(vec![])
}
/// The named pasteboard the review tools inspect.
pub fn review_pasteboard(_name: Option<String>) {
    pm_shell::pending("review_pasteboard");
}

/// The app's clipboard as `navigator.clipboard` has it.
pub fn text_clipboard() -> pm_compat_runner::TextClipboard {
    std::sync::Arc::new(|write| match write {
        Some(text) => clipboard_write(text),
        None => clipboard_read(),
    })
}

fn clipboard_read() -> Result<String, String> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    unsafe {
        OpenClipboard(None).map_err(|e| e.to_string())?;
        let result = (|| {
            let handle = GetClipboardData(CF_UNICODETEXT.0 as u32).map_err(|e| e.to_string())?;
            let global = HGLOBAL(handle.0);
            let locked = GlobalLock(global) as *const u16;
            if locked.is_null() {
                return Err("clipboard lock failed".to_owned());
            }
            let mut len = 0;
            while *locked.add(len) != 0 {
                len += 1;
            }
            let text = String::from_utf16_lossy(std::slice::from_raw_parts(locked, len));
            let _ = GlobalUnlock(global);
            Ok(text)
        })();
        let _ = CloseClipboard();
        result
    }
}

fn clipboard_write(text: &str) -> Result<String, String> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2).map_err(|e| e.to_string())?;
        let locked = GlobalLock(handle) as *mut u16;
        if locked.is_null() {
            return Err("clipboard lock failed".to_owned());
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), locked, wide.len());
        let _ = GlobalUnlock(handle);
        OpenClipboard(None).map_err(|e| e.to_string())?;
        let result = (|| {
            EmptyClipboard().map_err(|e| e.to_string())?;
            SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(handle.0)))
                .map_err(|e| e.to_string())
        })();
        let _ = CloseClipboard();
        result.map(|_| text.to_owned())
    }
}

/// What Paste finds for the importer on the clipboard.
#[derive(Debug, PartialEq)]
pub enum PastedMedia {
    /// Files copied in Explorer, or handed over as files by another app.
    Files(Vec<PathBuf>),
    /// A copied picture in the clipboard's own encoding.
    Image { data: Vec<u8>, png: bool },
}

/// Main thread, once per paste.
pub fn pasteboard_media() -> Option<PastedMedia> {
    read_media()
}

fn read_media() -> Option<PastedMedia> {
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    const CF_HDROP: u32 = 15;
    const CF_DIBV5: u32 = 17;
    unsafe {
        if OpenClipboard(None).is_err() {
            return None;
        }
        let result = (|| {
            if let Ok(handle) = GetClipboardData(CF_HDROP) {
                // HDROP is a list of UTF-16 paths ended by a double NUL.
                let global = windows::Win32::Foundation::HGLOBAL(handle.0);
                let locked = GlobalLock(global) as *const u16;
                if !locked.is_null() {
                    let mut files = Vec::new();
                    let mut offset = 0usize;
                    loop {
                        let mut len = 0;
                        while *locked.add(offset + len) != 0 {
                            len += 1;
                        }
                        if len == 0 {
                            break;
                        }
                        files.push(PathBuf::from(String::from_utf16_lossy(
                            std::slice::from_raw_parts(locked.add(offset), len),
                        )));
                        offset += len + 1;
                    }
                    let _ = GlobalUnlock(global);
                    if !files.is_empty() {
                        return Some(PastedMedia::Files(files));
                    }
                }
            }
            if let Ok(handle) = GetClipboardData(CF_DIBV5) {
                let global = windows::Win32::Foundation::HGLOBAL(handle.0);
                let size = GlobalSize(global);
                let locked = GlobalLock(global) as *const u8;
                if !locked.is_null() && size > 0 {
                    let data = std::slice::from_raw_parts(locked, size).to_vec();
                    let _ = GlobalUnlock(global);
                    return Some(PastedMedia::Image {
                        data,
                        png: false,
                    });
                }
            }
            None
        })();
        let _ = CloseClipboard();
        result
    }
}

/// SVG markup on the clipboard, if any.
pub(crate) fn pasteboard_svg() -> Option<String> {
    clipboard_read().ok().filter(|s| {
        pm_builtins::svg_import::is_markup(s)
    })
}

/// A copied TIFF as the PNG the importer keeps (pasteboard TIFFs are a macOS
/// encoding; Windows carries DIBs).
pub fn tiff_to_png(_tiff: &[u8]) -> Option<Vec<u8>> {
    None
}

/// Whether the clipboard holds anything Paste can use.
pub fn has_pasteboard_content() -> bool {
    pasteboard_media().is_some() || clipboard_read().is_ok_and(|s| !s.is_empty())
}
/// The same, asked once per frame: cheap clipboard reads.
pub fn has_pasteboard_content_per_frame() -> bool {
    has_pasteboard_content()
}
/// Figma's clipboard payload (a URL plus optional rendered PNG).
pub fn pasteboard_figma() -> Option<(String, Option<Vec<u8>>)> {
    pm_shell::pending("pasteboard_figma");
    None
}

/// Explorer drags can land without modifier flags; read the live key state.
pub(crate) fn drop_option_held(window: &gpui::Window) -> bool {
    window.modifiers().alt || pm_shell::platform_alt_held()
}

pub(crate) enum AgentPaste {
    Files(Vec<PathBuf>),
    Image { board: String, change_count: isize },
}
impl AgentPaste {
    pub(crate) fn into_media(self) -> Result<PastedMedia, String> {
        match self {
            Self::Files(paths) => Ok(PastedMedia::Files(paths)),
            Self::Image { .. } => {
                let image = read_media();
                match image {
                    Some(media @ PastedMedia::Image { .. }) => Ok(media),
                    _ => Err("The pasted image could not be read.".to_owned()),
                }
            }
        }
    }
}

/// Agent paste accepts copied pictures/files and existing textual file paths.
pub(crate) fn agent_pasteboard() -> Option<AgentPaste> {
    if let Some(PastedMedia::Files(paths)) = read_media() {
        return Some(AgentPaste::Files(paths));
    }
    if let Some(PastedMedia::Image { .. }) = read_media() {
        return Some(AgentPaste::Image {
            board: String::new(),
            change_count: 0,
        });
    }
    clipboard_read()
        .ok()
        .and_then(|text| crate::media::agent_pasted_path(&text).map(|p| AgentPaste::Files(vec![p])))
}

/// Files attached to a drop: the panel asks for them itself.
pub fn attach_paths(_window: &Native) -> async_channel::Receiver<Vec<PathBuf>> {
    pm_shell::pending("attach_paths");
    ready(vec![])
}
/// The answer a test's open panel gives next.
pub fn answer_next_open_panel(_paths: Vec<PathBuf>) {}
/// Files a choose panel returns.
pub fn choose_paths(
    _window: &Native,
    _folders: bool,
    _multiple: bool,
    _extensions: &[&str],
    _prompt: &str,
) -> async_channel::Receiver<Vec<PathBuf>> {
    pm_shell::pending("choose_paths");
    ready(vec![])
}

/// The bundle identifier (none on Windows).
pub fn bundle_id() -> Option<String> {
    None
}

/// The extension host's open dialog.
pub fn ext_open_dialog(
    _window: &Native,
    _files: bool,
    _folders: bool,
    _multiple: bool,
    _show_hidden: bool,
    _extensions: &[String],
    _title: Option<&str>,
    _message: Option<&str>,
    _default_path: Option<&std::path::Path>,
) -> async_channel::Receiver<Option<Vec<PathBuf>>> {
    pm_shell::pending("ext_open_dialog");
    ready(None)
}
/// The extension host's save dialog.
pub fn ext_save_dialog(
    _window: &Native,
    _title: Option<&str>,
    _message: Option<&str>,
    _default_path: Option<&std::path::Path>,
    _default_name: Option<&str>,
    _extensions: &[String],
) -> async_channel::Receiver<Option<PathBuf>> {
    pm_shell::pending("ext_save_dialog");
    ready(None)
}

/// A media document package the Finder answers for `path` (macOS packages).
pub fn media_document(_path: &std::path::Path) -> Result<PathBuf, &'static str> {
    Err("media documents are macOS packages")
}
/// Open `path` in its default app (`NSWorkspace`).
pub fn open_document(path: &std::path::Path) -> bool {
    std::process::Command::new("cmd")
        .arg("/c")
        .arg("start")
        .arg("")
        .arg(path.as_os_str())
        .spawn()
        .is_ok()
}
/// Reveal `path` in Explorer.
pub fn reveal(path: &std::path::Path) {
    let _ = std::process::Command::new("explorer")
        .arg(format!("/select,{}", path.display()))
        .spawn();
}
/// Undo/redo labels for the Edit menu (none until Win32 menus exist).
pub fn history_labels(_undo: Option<&str>, _redo: Option<&str>) {
    pm_shell::pending("history_labels");
}

/// The delegate `quit_guard` returns, kept alive by the quit coordinator.
pub struct QuitDelegate {
    inner: std::rc::Rc<QuitState>,
}
struct QuitState {
    sender: async_channel::Sender<()>,
    allowed: std::cell::Cell<bool>,
}
impl Clone for QuitDelegate {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}
impl QuitDelegate {
    /// Quit Powermove or Ctrl+Q: to the quit coordinator like the Quit event.
    pub fn chosen(&self) {
        if self.inner.allowed.get() {
            std::process::exit(0);
        }
        let _ = self.inner.sender.try_send(());
    }
    pub fn allow(&self) {
        self.inner.allowed.set(true);
    }
    /// Both the quit event and Cmd-Q settled (the sheets that could cancel
    /// are answered), so nothing else waits on them.
    pub fn resolve_quit_events(&self, _cancelled: bool) {}
}

/// The quit event source: there is no OS-delivered Quit event on Windows yet,
/// so the receiver fires only through `QuitDelegate::chosen`.
pub fn quit_guard() -> (QuitDelegate, async_channel::Receiver<()>) {
    pm_shell::pending("quit_guard");
    let (sender, rx) = async_channel::bounded(1);
    (
        QuitDelegate {
            inner: std::rc::Rc::new(QuitState {
                sender,
                allowed: std::cell::Cell::new(false),
            }),
        },
        rx,
    )
}

/// Whether a "review your saves" pass is asking (the macOS termination
/// suspension has no Windows counterpart yet).
pub fn reviewing_saves() -> bool {
    false
}

static LAST_EXPORT: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// The folder the last export went to, if any this session.
pub fn last_export_folder() -> Option<PathBuf> {
    LAST_EXPORT.lock().unwrap().clone()
}
/// `destination` is where exports start next.
pub fn exported_to(destination: &std::path::Path) {
    *LAST_EXPORT.lock().unwrap() = destination.parent().map(|p| p.to_owned());
}
/// Where the export sheet delivers, or nothing.
pub fn export_destination_in(
    _window: &Native,
    _folder: bool,
    _name: &str,
    _directory: Option<&std::path::Path>,
) -> async_channel::Receiver<Option<PathBuf>> {
    pm_shell::pending("export_destination_in");
    ready(None)
}

/// The window's HWND, for helpers that need the real window (dialogs' owner).
pub fn ns_window(window: &gpui::Window) -> Option<Native> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(pm_shell::NativeWindow(windows::Win32::Foundation::HWND(
            handle.hwnd.get() as *mut _,
        ))),
        _ => None,
    }
}

/// Flash the taskbar button when Powermove isn't active (a long export
/// finishing in the background).
pub fn request_attention() {
    pm_shell::pending("request_attention");
}

/// Two native windows are the same window (same HWND).
pub fn same_window(a: &Native, b: &Native) -> bool {
    a.0 == b.0
}
/// A stable identity for a native window, for map keys.
pub fn window_id(a: &Native) -> usize {
    a.0 .0 as usize
}
/// The window's backing scale factor (DPI / 96).
pub fn backing_scale(a: &Native) -> f64 {
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    unsafe { GetDpiForWindow(a.0) as f64 / 96.0 }
}

/// `ms` since the Unix epoch as (year, month, day, hour, minute) in UTC
/// (locale formatting is pending).
pub fn civil(ms: i64) -> (i64, u32, u32, u32, u32) {
    let days = ms.div_euclid(86_400_000);
    let secs = ms.rem_euclid(86_400_000) / 1000;
    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = if m <= 2 { y + 1 } else { y };
    (
        year,
        m,
        d,
        (secs / 3600) as u32,
        ((secs % 3600) / 60) as u32,
    )
}
