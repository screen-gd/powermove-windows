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

/// Runs `work` on a fresh STA thread (common dialogs need a COM apartment
/// the UI thread's MTA can't supply) and forwards its answer.
fn dialog_thread<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> async_channel::Receiver<T> {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let value = work();
        unsafe { CoUninitialize() };
        let _ = tx.try_send(value);
    });
    rx
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn item_path(item: &windows::Win32::UI::Shell::IShellItem) -> Option<PathBuf> {
    use windows::Win32::UI::Shell::SIGDN_FILESYSPATH;
    unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }
        .ok()
        .map(|p| PathBuf::from(unsafe { p.to_string() }.unwrap_or_default()))
        .filter(|p| !p.as_os_str().is_empty())
}

/// `extensions` becomes one filter spec (`*.a;*.b`); empty means unfiltered.
fn set_file_types(
    dialog: &windows::Win32::UI::Shell::IFileDialog,
    label: &str,
    extensions: &[&str],
) {
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::core::PCWSTR;
    if extensions.is_empty() {
        return;
    }
    let spec = extensions
        .iter()
        .map(|e| format!("*.{e}"))
        .collect::<Vec<_>>()
        .join(";");
    let name = wide(label);
    let pat = wide(&spec);
    let specs = [COMDLG_FILTERSPEC {
        pszName: PCWSTR(name.as_ptr()),
        pszSpec: PCWSTR(pat.as_ptr()),
    }];
    let _ = unsafe { dialog.SetFileTypes(&specs) };
    let _ = unsafe { dialog.SetFileTypeIndex(1) };
}

/// `default_dir`/`path` as the dialog's starting folder.
fn set_default_folder(dialog: &windows::Win32::UI::Shell::IFileDialog, dir: &std::path::Path) {
    use windows::Win32::System::Com::IBindCtx;
    use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName};
    use windows::core::PCWSTR;
    let dir = if dir.is_dir() {
        dir.to_path_buf()
    } else {
        dir.parent().map(|p| p.to_path_buf()).unwrap_or_default()
    };
    if dir.as_os_str().is_empty() {
        return;
    }
    let w = wide(&dir.to_string_lossy());
    if let Ok(item) = unsafe {
        SHCreateItemFromParsingName::<PCWSTR, Option<&IBindCtx>, IShellItem>(
            PCWSTR(w.as_ptr()),
            None,
        )
    } {
        let _ = unsafe { dialog.SetDefaultFolder(&item) };
    }
}

struct OpenSpec {
    owner: usize,
    files: bool,
    folders: bool,
    multiple: bool,
    /// Dialog title (the Mac `message`, since Win32 has no separate one).
    title: String,
    /// The button label (the Mac `prompt`).
    prompt: String,
    filter_label: String,
    extensions: Vec<String>,
    default_dir: Option<PathBuf>,
    show_hidden: bool,
}

fn open_dialog_paths(spec: OpenSpec) -> Vec<PathBuf> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{
        FOS_ALLOWMULTISELECT, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog,
        FILEOPENDIALOGOPTIONS, IFileOpenDialog,
    };
    let result = (|| -> anyhow::Result<Vec<PathBuf>> {
        let dialog: IFileOpenDialog =
            unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL) }?;
        let mut options = unsafe { dialog.GetOptions() }? | FOS_FORCEFILESYSTEM;
        if spec.multiple {
            options |= FOS_ALLOWMULTISELECT;
        }
        if spec.folders && !spec.files {
            options |= FOS_PICKFOLDERS;
        }
        if spec.show_hidden {
            options |= FILEOPENDIALOGOPTIONS(0x10000000); // FOS_FORCESHOWHIDDEN
        }
        unsafe { dialog.SetOptions(options) }?;
        if !spec.title.is_empty() {
            let w = wide(&spec.title);
            let _ = unsafe { dialog.SetTitle(PCWSTR(w.as_ptr())) };
        }
        if !spec.prompt.is_empty() {
            let w = wide(&spec.prompt);
            let _ = unsafe { dialog.SetOkButtonLabel(PCWSTR(w.as_ptr())) };
        }
        let exts: Vec<&str> = spec.extensions.iter().map(String::as_str).collect();
        set_file_types(&dialog, &spec.filter_label, &exts);
        if let Some(dir) = &spec.default_dir {
            set_default_folder(&dialog, dir);
        }
        unsafe { dialog.Show(Some(HWND(spec.owner as *mut _))) }?;
        let mut paths = Vec::new();
        if spec.multiple {
            let results = unsafe { dialog.GetResults() }?;
            let count = unsafe { results.GetCount() }?;
            for i in 0..count {
                if let Ok(item) = unsafe { results.GetItemAt(i) }
                    && let Some(p) = item_path(&item)
                {
                    paths.push(p);
                }
            }
        } else if let Ok(item) = unsafe { dialog.GetResult() }
            && let Some(p) = item_path(&item)
        {
            paths.push(p);
        }
        Ok(paths)
    })();
    result.unwrap_or_default()
}

struct SaveSpec {
    owner: usize,
    name: String,
    title: String,
    filter_label: String,
    extensions: Vec<String>,
    default_dir: Option<PathBuf>,
}

fn save_dialog_path(spec: SaveSpec) -> Option<PathBuf> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{FileSaveDialog, IFileSaveDialog};
    (|| -> anyhow::Result<Option<PathBuf>> {
        let dialog: IFileSaveDialog =
            unsafe { CoCreateInstance(&FileSaveDialog, None, CLSCTX_ALL) }?;
        if !spec.name.is_empty() {
            let w = wide(&spec.name);
            let _ = unsafe { dialog.SetFileName(PCWSTR(w.as_ptr())) };
        }
        if !spec.title.is_empty() {
            let w = wide(&spec.title);
            let _ = unsafe { dialog.SetTitle(PCWSTR(w.as_ptr())) };
        }
        let exts: Vec<&str> = spec.extensions.iter().map(String::as_str).collect();
        set_file_types(&dialog, &spec.filter_label, &exts);
        if let Some(first) = exts.first() {
            let w = wide(first);
            let _ = unsafe { dialog.SetDefaultExtension(PCWSTR(w.as_ptr())) };
        }
        if let Some(dir) = &spec.default_dir {
            set_default_folder(&dialog, dir);
        }
        unsafe { dialog.Show(Some(HWND(spec.owner as *mut _))) }?;
        let item = unsafe { dialog.GetResult() }?;
        Ok(item_path(&item))
    })()
    .ok()
    .flatten()
}

/// The HWND callers pass as `window` (Send-safe as an integer).
fn owner_of(window: &Native) -> usize {
    window.0 .0 as usize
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
/// End `sheet` on `window` as aborted (the overlay on `window`'s host).
pub fn end_sheet(window: &Native, _sheet: &Native) {
    if let Some(host) = pm_shell::host_for_native(window) {
        host.borrow().sheet_close();
    }
}

/// The sender `SetConsoleCtrlHandler` signals; `terminations` fills it once.
#[cfg(windows)]
static TERMINATION_TX: std::sync::Mutex<Option<async_channel::Sender<()>>> =
    std::sync::Mutex::new(None);

/// Windows console control events stand in for SIGTERM: logoff, shutdown and
/// console close arrive here, the SIGTERM-alike queue the quit coordinator
/// listens on. A GUI app still gets the logoff/shutdown events.
#[cfg(windows)]
unsafe extern "system" fn console_ctrl(ctrl: u32) -> windows::core::BOOL {
    use windows::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_C_EVENT, CTRL_LOGOFF_EVENT,
        CTRL_SHUTDOWN_EVENT,
    };
    if matches!(
        ctrl,
        CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT
            | CTRL_SHUTDOWN_EVENT
    ) {
        if let Some(tx) = TERMINATION_TX.lock().unwrap().as_ref() {
            let _ = tx.try_send(());
        }
        // Answered: Windows stops routing the event to other handlers. The
        // close/shutdown events still end the process after the system's own
        // grace period, as a SIGTERM window does.
        return windows::core::BOOL(1);
    }
    windows::core::BOOL(0)
}

/// Installs the console control handler; `terminations` delivers its events.
pub fn route_sigterm() {
    #[cfg(windows)]
    unsafe {
        let _ = windows::Win32::System::Console::SetConsoleCtrlHandler(
            Some(console_ctrl),
            true,
        );
    }
}

/// Signals from [`route_sigterm`], for the quit coordinator.
pub fn terminations() -> async_channel::Receiver<()> {
    let (tx, rx) = async_channel::bounded(1);
    *TERMINATION_TX.lock().unwrap() = Some(tx);
    rx
}

/// One file of `types`, titled `message`, or none when cancelled.
fn typed_file(
    window: &Native,
    message: &str,
    types: &[&str],
) -> async_channel::Receiver<Option<PathBuf>> {
    let owner = owner_of(window);
    let (tx, rx) = async_channel::bounded(1);
    let spec = OpenSpec {
        owner,
        files: true,
        folders: false,
        multiple: false,
        title: message.to_owned(),
        prompt: String::new(),
        filter_label: message.to_owned(),
        extensions: types.iter().map(|e| (*e).to_owned()).collect(),
        default_dir: None,
        show_hidden: false,
    };
    std::thread::spawn(move || {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let path = open_dialog_paths(spec).into_iter().next();
        unsafe { CoUninitialize() };
        let _ = tx.try_send(path);
    });
    rx
}
/// The LUT the open panel is asked for (a `.cube`), if one is chosen.
pub fn lut_file(window: &Native) -> async_channel::Receiver<Option<PathBuf>> {
    typed_file(window, "Choose a .cube or .3dl LUT", &["cube", "3dl"])
}
/// The CDL the open panel is asked for (a `.cdl`), if one is chosen.
pub fn cdl_file(window: &Native) -> async_channel::Receiver<Option<PathBuf>> {
    typed_file(
        window,
        "Choose an ASC CDL (.cc, .cdl or .ccc)",
        &["cc", "cdl", "ccc"],
    )
}
/// Every sheet any window shows, ended before another opens or the quit
/// tears down.
pub fn end_all_sheets() {
    pm_shell::end_sheets();
}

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
    window: &Native,
    save: bool,
    name: &str,
    start: Option<&std::path::Path>,
) -> async_channel::Receiver<Option<PathBuf>> {
    let owner = owner_of(window);
    let (tx, rx) = async_channel::bounded(1);
    let start = start.map(|p| p.to_path_buf());
    let name = name.to_owned();
    std::thread::spawn(move || {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let path = if save {
            save_dialog_path(SaveSpec {
                owner,
                name,
                title: String::new(),
                filter_label: String::new(),
                extensions: vec![],
                default_dir: start,
            })
        } else {
            open_dialog_paths(OpenSpec {
                owner,
                files: true,
                folders: false,
                multiple: false,
                title: String::new(),
                prompt: String::new(),
                filter_label: String::new(),
                extensions: vec![],
                default_dir: start,
                show_hidden: false,
            })
            .into_iter()
            .next()
        };
        unsafe { CoUninitialize() };
        let _ = tx.try_send(path);
    });
    rx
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

/// Open `url` in the default browser. A development or lane build logs what
/// it would have opened instead of opening the person's browser.
pub fn open_url(url: &str) -> bool {
    if !opens_urls(cfg!(debug_assertions), pm_compat_runner::store_install::lane_launch()) {
        eprintln!("Powermove (development build) would open: {url}");
        if let Some(log) = std::env::var_os("PM_FAKE_URL_LOG") {
            use std::io::Write;
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log)
            {
                let _ = writeln!(file, "{url}");
            }
        }
        return true;
    }
    std::process::Command::new("cmd")
        .args(["/c", "start", "", url])
        .spawn()
        .is_ok()
}

/// Only a release build that no lane launched opens URLs.
pub(crate) fn opens_urls(debug: bool, lane: bool) -> bool {
    !debug && !lane
}

/// Files an import panel returns.
pub fn import_paths(
    window: &Native,
    folders: bool,
    multiple: bool,
    extensions: &[&str],
) -> async_channel::Receiver<Vec<PathBuf>> {
    choose_paths(window, folders, multiple, extensions, "Import")
}
/// Media files an import panel returns.
pub fn import_media_paths(
    window: &Native,
    extensions: &[&str],
) -> async_channel::Receiver<Vec<PathBuf>> {
    choose_paths(window, false, true, extensions, "Import Media")
}
thread_local! {
    static REVIEW_BOARD: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}
#[cfg(debug_assertions)]
static NAMED_BOARDS: std::sync::Mutex<std::collections::BTreeMap<String, String>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// The named pasteboard the review tools inspect. Windows has a single
/// clipboard and no named boards, so a named review board is an in-memory
/// string store: text only, isolated from the OS clipboard like the Mac's
/// `NSPasteboard pasteboardWithName:`.
pub fn review_pasteboard(name: Option<String>) {
    REVIEW_BOARD.with(|b| *b.borrow_mut() = name);
}
#[cfg(debug_assertions)]
fn review_board() -> Option<String> {
    REVIEW_BOARD.with(|b| b.borrow().clone())
}
#[cfg(debug_assertions)]
fn named_read(name: &str) -> Result<String, String> {
    Ok(NAMED_BOARDS
        .lock()
        .unwrap()
        .get(name)
        .cloned()
        .unwrap_or_default())
}
#[cfg(debug_assertions)]
fn named_write(name: &str, text: &str) -> Result<String, String> {
    NAMED_BOARDS
        .lock()
        .unwrap()
        .insert(name.to_owned(), text.to_owned());
    Ok(String::new())
}

/// The app's clipboard as `navigator.clipboard` has it, on the clipboard
/// Paste reads (chosen now, on the main thread); called from the realm's
/// thread.
pub fn text_clipboard() -> pm_compat_runner::TextClipboard {
    #[cfg(debug_assertions)]
    let name = review_board();
    #[cfg(not(debug_assertions))]
    let name: Option<String> = None;
    std::sync::Arc::new(move |write| {
        match &name {
            #[cfg(debug_assertions)]
            Some(name) => match write {
                Some(text) => named_write(name, text),
                None => named_read(name),
            },
            _ => match write {
                Some(text) => clipboard_write(text),
                None => clipboard_read(),
            },
        }
    })
}

fn clipboard_read() -> Result<String, String> {
    #[cfg(debug_assertions)]
    if let Some(name) = review_board() {
        return named_read(&name);
    }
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
    #[cfg(debug_assertions)]
    if let Some(name) = review_board() {
        return named_write(&name, text).map(|_| text.to_owned());
    }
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
/// Figma's clipboard payload (its HTML, with the `(figma)` marker the Mac
/// checks, plus an optional rendered PNG). On Windows the HTML arrives in
/// the registered `HTML Format` (CF_HTML) and the bitmap in `PNG`.
pub fn pasteboard_figma() -> Option<(String, Option<Vec<u8>>)> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
    };
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    unsafe {
        let html_format = RegisterClipboardFormatW(windows::core::w!("HTML Format"));
        let png_format = RegisterClipboardFormatW(windows::core::w!("PNG"));
        if html_format == 0 {
            return None;
        }
        OpenClipboard(None).ok()?;
        let result = (|| {
            let bytes = |format: u32| -> Option<Vec<u8>> {
                let handle = GetClipboardData(format).ok()?;
                let global = HGLOBAL(handle.0);
                let size = GlobalSize(global);
                let locked = GlobalLock(global) as *const u8;
                if locked.is_null() || size == 0 {
                    return None;
                }
                let data = std::slice::from_raw_parts(locked, size).to_vec();
                let _ = GlobalUnlock(global);
                Some(data)
            };
            let html = String::from_utf8_lossy(&bytes(html_format)?).into_owned();
            if !html.contains("(figma)") {
                return None;
            }
            let png = (png_format != 0).then(|| bytes(png_format)).flatten();
            Some((html, png))
        })();
        let _ = CloseClipboard();
        result
    }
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
pub fn attach_paths(window: &Native) -> async_channel::Receiver<Vec<PathBuf>> {
    choose_paths(window, false, true, &[], "Attach")
}
/// The answer a test/review hook's open panel gives next.
#[cfg(debug_assertions)]
thread_local! {
    static REVIEW_ANSWER: std::cell::RefCell<Option<Vec<PathBuf>>> =
        const { std::cell::RefCell::new(None) };
}
/// The answer a test's open panel gives next.
pub fn answer_next_open_panel(paths: Vec<PathBuf>) {
    #[cfg(debug_assertions)]
    REVIEW_ANSWER.with(|a| *a.borrow_mut() = Some(paths));
}
/// Files a choose panel returns.
pub fn choose_paths(
    window: &Native,
    folders: bool,
    multiple: bool,
    extensions: &[&str],
    prompt: &str,
) -> async_channel::Receiver<Vec<PathBuf>> {
    #[cfg(debug_assertions)]
    if let Some(paths) = REVIEW_ANSWER.with(|a| a.borrow_mut().take()) {
        return ready(paths);
    }
    let owner = owner_of(window);
    let prompt = prompt.to_owned();
    let extensions: Vec<String> = extensions.iter().map(|e| (*e).to_owned()).collect();
    dialog_thread(move || {
        open_dialog_paths(OpenSpec {
            owner,
            files: !folders,
            folders,
            multiple,
            title: String::new(),
            filter_label: prompt.clone(),
            prompt,
            extensions,
            default_dir: None,
            show_hidden: false,
        })
    })
}

/// The bundle identifier (none on Windows).
pub fn bundle_id() -> Option<String> {
    None
}

/// The extension host's open dialog.
pub fn ext_open_dialog(
    window: &Native,
    files: bool,
    folders: bool,
    multiple: bool,
    show_hidden: bool,
    extensions: &[String],
    title: Option<&str>,
    message: Option<&str>,
    default_path: Option<&std::path::Path>,
) -> async_channel::Receiver<Option<Vec<PathBuf>>> {
    let owner = owner_of(window);
    let spec = OpenSpec {
        owner,
        files,
        folders,
        multiple,
        title: title.or(message).unwrap_or_default().to_owned(),
        prompt: String::new(),
        filter_label: title.unwrap_or("Files").to_owned(),
        extensions: extensions.to_vec(),
        default_dir: default_path.map(|p| p.to_path_buf()),
        show_hidden,
    };
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let paths = open_dialog_paths(spec);
        unsafe { CoUninitialize() };
        let _ = tx.try_send((!paths.is_empty()).then_some(paths));
    });
    rx
}
/// The extension host's save dialog.
pub fn ext_save_dialog(
    window: &Native,
    title: Option<&str>,
    message: Option<&str>,
    default_path: Option<&std::path::Path>,
    default_name: Option<&str>,
    extensions: &[String],
) -> async_channel::Receiver<Option<PathBuf>> {
    let owner = owner_of(window);
    let spec = SaveSpec {
        owner,
        name: default_name.unwrap_or_default().to_owned(),
        title: title.or(message).unwrap_or_default().to_owned(),
        filter_label: title.unwrap_or("Files").to_owned(),
        extensions: extensions.to_vec(),
        default_dir: default_path.map(|p| p.to_path_buf()),
    };
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let path = save_dialog_path(spec);
        unsafe { CoUninitialize() };
        let _ = tx.try_send(path);
    });
    rx
}

const MEDIA_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "avif", "bmp", "ico", "svg", "tif", "tiff",
    "heic", "heif", "exr", "dpx", "tga", "psd", "wav", "mp3", "m4a", "aac", "ogg",
    "oga", "opus", "weba", "flac", "aif", "aiff", "aifc", "caf", "mp4", "mov", "m4v",
    "webm", "mkv", "avi", "wmv", "asf", "flv", "mpg", "mpeg", "m2v", "mts", "m2ts",
    "ts", "3gp", "3g2", "mxf", "ogv", "dv", "vob",
];
const DOCUMENT_EXTENSIONS: &[&str] = &["txt", "md", "pdf", "csv", "json", "log"];

fn has_reparse_point(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes()
        & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0
        != 0
}

/// Whether `metadata` is a symlink or junction rather than another kind of
/// reparse point (OneDrive's cloud-backed files use those too).
fn is_symlink_or_junction(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::FileTypeExt;
    if !has_reparse_point(metadata) {
        return false;
    }
    let file_type = metadata.file_type();
    file_type.is_symlink() || file_type.is_symlink_dir() || file_type.is_symlink_file()
}

fn path_has_symlink_or_junction(path: &std::path::Path) -> bool {
    let mut ancestors: Vec<_> = path.ancestors().collect();
    ancestors.reverse();
    ancestors.into_iter().any(|part| {
        part.symlink_metadata()
            .map(|metadata| is_symlink_or_junction(&metadata))
            .unwrap_or(false)
    })
}

/// Converts a canonical `\\?\C:\…` path to the disk form trusted shell APIs use.
fn trusted_shell_path(path: &std::path::Path) -> Option<PathBuf> {
    use pm_services::surfaces::agent_reply::valid_windows_path;
    use std::path::{Component, Prefix};
    let mut components = path.components();
    let prefix = components.next()?;
    let drive = match prefix {
        Component::Prefix(prefix) => match prefix.kind() {
            Prefix::Disk(_) => {
                return valid_windows_path(path).then(|| path.components().collect());
            }
            Prefix::VerbatimDisk(drive) => drive,
            _ => return None,
        },
        _ => return None,
    };
    if !matches!(components.next(), Some(Component::RootDir)) {
        return None;
    }
    let mut out = PathBuf::from(format!("{}:\\", char::from(drive)));
    for component in components {
        match component {
            Component::Normal(part) => out.push(part),
            _ => return None,
        }
    }
    valid_windows_path(&out).then_some(out)
}

/// Canonicalizes an ordinary local disk path, rejecting links and remote targets.
fn canonical_local_path(path: &std::path::Path) -> Result<PathBuf, &'static str> {
    const MOVED: &str = "That file or folder couldn’t be found. It may have moved.";
    if !pm_services::surfaces::agent_reply::valid_windows_path(path)
        || path_has_symlink_or_junction(path)
    {
        return Err(MOVED);
    }
    let resolved = std::fs::canonicalize(path).map_err(|_| MOVED)?;
    trusted_shell_path(&resolved).ok_or(MOVED)
}

/// A file an agent's reply names, made safe to show: every link resolved,
/// a regular file whose extension is an image, video or sound Powermove
/// imports, never a program or script. Windows has no execute bit; the
/// executable/script extensions below are the launchable kinds.
pub fn media_document(path: &std::path::Path) -> Result<PathBuf, &'static str> {
    const MOVED: &str = "That file couldn’t be found. It may have moved.";
    const REFUSED: &str = "That file isn’t an image, video or sound, so it wasn’t opened.";
    let resolved = canonical_local_path(path).map_err(|_| MOVED)?;
    let metadata = std::fs::symlink_metadata(&resolved).map_err(|_| MOVED)?;
    let extension = resolved
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    if !metadata.is_file()
        || is_bundle_or_executable(&resolved, &metadata)
        || !extension.is_some_and(|e| MEDIA_EXTENSIONS.contains(&e.as_str()))
    {
        return Err(REFUSED);
    }
    Ok(resolved)
}
/// A folder result is Explorer-only. Recheck the folder and its direct
/// children on the file worker in case a link replaced either since listing.
pub fn reply_document(
    path: &std::path::Path,
    folder: bool,
    parent: Option<&std::path::Path>,
) -> Result<PathBuf, &'static str> {
    const MOVED: &str = "That file or folder couldn’t be found. It may have moved.";
    let decode_url = |p: &std::path::Path| -> Result<PathBuf, &'static str> {
        if let Some(raw) = p
            .to_str()
            .filter(|s| s.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("file://")))
        {
            pm_services::surfaces::agent_reply::windows_local_path(raw, None).ok_or(MOVED)
        } else {
            Ok(p.to_owned())
        }
    };
    let path = decode_url(path)?;
    let parent = match parent {
        Some(parent) => Some(decode_url(parent)?),
        None => None,
    };
    let directory = |p: &std::path::Path| {
        let dir = canonical_local_path(p)?;
        if !dir.is_dir() {
            return Err(MOVED);
        }
        Ok(dir)
    };
    if folder {
        return directory(&path);
    }
    let file = media_document(&path)?;
    if let Some(parent) = parent.as_deref()
        && (file.parent() != Some(directory(parent)?.as_path())
            || !path
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && !is_symlink_or_junction(&m)))
    {
        return Err(MOVED);
    }
    Ok(file)
}
/// Open `path` in its default app.
pub fn open_document(path: &std::path::Path) -> bool {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWDEFAULT;
    use windows::core::HSTRING;
    let Some(path) = trusted_shell_path(path) else {
        return false;
    };
    unsafe {
        ShellExecuteW(
            None,
            windows::core::w!("open"),
            &HSTRING::from(path.as_os_str()),
            None,
            None,
            SW_SHOWDEFAULT,
        )
    }
    .0 as isize
        > 32
}

/// The exact Explorer command-line argument that selects `path`.
pub(crate) fn explorer_select_arg(path: &std::path::Path) -> Option<String> {
    let path = path.to_str()?;
    if path.contains('"') || path.chars().any(char::is_control) {
        return None;
    }
    Some(format!("/select,\"{path}\""))
}

/// Reveal `path` in Explorer.
pub fn reveal(path: &std::path::Path) {
    use std::os::windows::process::CommandExt;
    let Some(path) = trusted_shell_path(path) else {
        return;
    };
    let Some(select) = explorer_select_arg(&path) else {
        return;
    };
    let _ = std::process::Command::new("explorer.exe")
        .raw_arg(select)
        .spawn();
}
/// Strips a trailing `:line` or `:line:col` suffix from a path string.
fn strip_line_col_suffix(raw: &str) -> Option<&str> {
    let (prefix, last) = raw.rsplit_once(':')?;
    if last.is_empty() || !last.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if let Some((earlier, prev)) = prefix.rsplit_once(':') {
        if !prev.is_empty() && prev.bytes().all(|b| b.is_ascii_digit()) && !earlier.is_empty() {
            return Some(earlier);
        }
    }
    (!prefix.is_empty()).then_some(prefix)
}

/// Resolves a `file://` URL, absolute path, drive path, or `~/…` path (with
/// optional `#L10-L20` fragment or `:line[:col]` suffix) to a filesystem path.
pub(crate) fn resolve_local_link_path(raw: &str, home: Option<&std::path::Path>) -> Option<PathBuf> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let without_fragment = raw.trim().split('#').next()?;
    let stripped = strip_line_col_suffix(without_fragment).unwrap_or(without_fragment);
    pm_services::surfaces::agent_reply::windows_local_path(stripped, home)
}

/// True when `path` is an executable file, script, installer or shortcut
/// that must never be launched directly from an agent prose link.
pub(crate) fn is_bundle_or_executable(path: &std::path::Path, _metadata: &std::fs::Metadata) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some(
            "exe" | "bat" | "cmd" | "com" | "msi" | "msp" | "lnk" | "ps1" | "psm1" | "psd1"
                | "vbs" | "vbe" | "js" | "jse" | "wsf" | "wsh" | "scr" | "dll" | "cpl"
                | "app" | "command" | "tool" | "workflow" | "action" | "pkg" | "mpkg"
                | "dmg" | "scpt" | "applescript" | "osascript" | "sh" | "zsh" | "bash"
                | "py" | "pyw" | "rb" | "pl" | "jar"
        )
    )
}

/// Safely opens a local file or folder linked from agent prose. Ordinary
/// documents open in their registered viewer; directories open in Explorer;
/// executables and unknown types are only revealed, never run.
pub fn open_local_link(raw: &str) -> Result<(), &'static str> {
    if pm_compat_runner::store_install::lane_launch() {
        eprintln!("Powermove (lane build) would open local link: {raw}");
        if let Some(log) = std::env::var_os("PM_FAKE_URL_LOG") {
            use std::io::Write;
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log)
            {
                let _ = writeln!(file, "{raw}");
            }
        }
        return Ok(());
    }
    const MOVED: &str = "That file couldn’t be found. It may have moved.";
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    let candidate = resolve_local_link_path(raw, home.as_deref()).ok_or(MOVED)?;
    let resolved = canonical_local_path(&candidate).map_err(|_| MOVED)?;
    let metadata = std::fs::symlink_metadata(&resolved).map_err(|_| MOVED)?;
    let extension = resolved
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    let openable = metadata.is_dir()
        || extension.is_some_and(|e| {
            MEDIA_EXTENSIONS.contains(&e.as_str()) || DOCUMENT_EXTENSIONS.contains(&e.as_str())
        });
    if !is_bundle_or_executable(&resolved, &metadata) && openable && open_document(&resolved) {
        return Ok(());
    }
    reveal(&resolved);
    Ok(())
}

/// Captures one window by the numeric handle `NativeWindow::windowNumber`
/// exposes on Windows. Uses PrintWindow, reaching DirectComposition content.
pub fn capture_window(number: u32) -> Option<image::RgbaImage> {
    pm_shell::capture_window_image(windows::Win32::Foundation::HWND(
        number as usize as *mut _,
    ))
}

/// Undo/redo labels for the Edit menu: stored for the menubar's next build.
pub fn history_labels(undo: Option<&str>, redo: Option<&str>) {
    pm_shell::history_titles(undo, redo);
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
    window: &Native,
    folder: bool,
    name: &str,
    directory: Option<&std::path::Path>,
) -> async_channel::Receiver<Option<PathBuf>> {
    let owner = owner_of(window);
    let (tx, rx) = async_channel::bounded(1);
    let name = name.to_owned();
    let directory = directory.map(|p| p.to_path_buf());
    std::thread::spawn(move || {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let path = if folder {
            open_dialog_paths(OpenSpec {
                owner,
                files: false,
                folders: true,
                multiple: false,
                title: format!("Export to folder ({name})"),
                prompt: "Export".to_owned(),
                filter_label: String::new(),
                extensions: vec![],
                default_dir: directory,
                show_hidden: false,
            })
            .into_iter()
            .next()
        } else {
            save_dialog_path(SaveSpec {
                owner,
                name,
                title: "Export".to_owned(),
                filter_label: String::new(),
                extensions: vec![],
                default_dir: directory,
            })
        };
        unsafe { CoUninitialize() };
        let _ = tx.try_send(path);
    });
    rx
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
    use windows::Win32::UI::WindowsAndMessaging::{FLASHW_ALL, FLASHW_TIMERNOFG, FLASHWINFO, FlashWindowEx};
    for hwnd in pm_shell::editor_hwnds() {
        let info = FLASHWINFO {
            cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
            hwnd,
            dwFlags: FLASHW_ALL | FLASHW_TIMERNOFG,
            uCount: 3,
            dwTimeout: 0,
        };
        unsafe {
            let _ = FlashWindowEx(&info);
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_local_link() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let file = root.join("Do anything.txt");
        std::fs::write(&file, "hello").unwrap();
        let wav = root.join("take 1.wav");
        std::fs::write(&wav, "wav").unwrap();

        assert_eq!(
            resolve_local_link_path(&wav.to_string_lossy(), Some(root)),
            Some(wav.clone())
        );
        let file_url = url::Url::from_file_path(&wav).unwrap().to_string();
        assert_eq!(
            resolve_local_link_path(&file_url, Some(root)),
            Some(wav.clone())
        );
        assert_eq!(
            resolve_local_link_path(&format!("{}:42:3", file.display()), Some(root)),
            Some(file.clone())
        );
        assert_eq!(
            resolve_local_link_path(&format!("{}#L10-L20", file.display()), Some(root)),
            Some(file.clone())
        );
        assert_eq!(
            resolve_local_link_path(&format!("{file_url}#L5"), Some(root)),
            Some(wav.clone())
        );

        let hash = root.join("take#1.txt");
        std::fs::write(&hash, "hash").unwrap();
        let encoded_hash = hash.to_string_lossy().replace('#', "%23");
        assert_eq!(
            resolve_local_link_path(&encoded_hash, Some(root)),
            Some(hash.clone())
        );

        assert_eq!(
            reply_document(&wav, false, Some(root)),
            Ok(wav.clone())
        );
        assert_eq!(
            reply_document(std::path::Path::new(file_url.as_str()), false, Some(root)),
            Ok(wav.clone())
        );
        let other = tempfile::tempdir().unwrap();
        assert!(reply_document(&wav, false, Some(other.path())).is_err());
        assert!(reply_document(root, true, None).is_ok());

        for raw in [
            "https://example.com/file.txt",
            "file://other.example/C:/file.txt",
            r"\\server\share\file.txt",
            r"\ rooted.txt",
            r"C:relative.txt",
            r"C:\missing\..\file.txt",
            r"C:\missing\file.txt:stream",
            "file:///C:/file%00.txt",
        ] {
            assert_eq!(resolve_local_link_path(raw, Some(root)), None, "{raw}");
        }
        assert_eq!(resolve_local_link_path("", Some(root)), None);
        assert_eq!(resolve_local_link_path("C:/file\n.txt", Some(root)), None);

        assert_eq!(
            trusted_shell_path(std::path::Path::new(r"\\?\C:\Users\file.txt")),
            Some(PathBuf::from(r"C:\Users\file.txt"))
        );
        assert_eq!(
            trusted_shell_path(std::path::Path::new(r"\\?\UNC\server\share\file.txt")),
            None
        );

        let spaced = std::path::Path::new(r"C:\path with spaces\a file.txt");
        assert_eq!(
            explorer_select_arg(spaced).as_deref(),
            Some(r#"/select,"C:\path with spaces\a file.txt""#)
        );
        assert_eq!(
            explorer_select_arg(std::path::Path::new("C:\\bad\"quote.txt")),
            None
        );
    }
}
