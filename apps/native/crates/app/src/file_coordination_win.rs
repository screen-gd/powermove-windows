//! Windows: `NSFileCoordinator` is macOS-only. Writes coordinate locally
//! (granted at once) until a Windows locking story exists; trash is pending.
use pm_kernel::project_io::{SharedWriteCoordinator, TrashHook, WriteCoordinator};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(5);

/// The shared write coordinator; grants every request immediately for now.
pub fn system() -> SharedWriteCoordinator {
    SharedWriteCoordinator(Arc::new(System { wait: WAIT }))
}
/// Moves `path` to the Recycle Bin (`FOF_ALLOWUNDO`), returning where it
/// went — the Recycle Bin's storage is opaque, so the original path is
/// reported like the macOS hook does when the moved URL is unavailable.
pub fn trash() -> TrashHook {
    TrashHook(Arc::new(|path: &Path| {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::Shell::{
            FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
            FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW,
        };
        use windows::core::PCWSTR;
        let mut from: Vec<u16> = path.to_string_lossy().encode_utf16().collect();
        from.extend([0, 0]);
        let mut op = SHFILEOPSTRUCTW {
            hwnd: HWND::default(),
            wFunc: FO_DELETE,
            pFrom: PCWSTR(from.as_ptr()),
            pTo: PCWSTR::null(),
            fFlags: (FOF_ALLOWUNDO | FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI
                | FOF_WANTNUKEWARNING)
                .0 as u16,
            fAnyOperationsAborted: windows::Win32::Foundation::FALSE,
            hNameMappings: std::ptr::null_mut(),
            lpszProgressTitle: PCWSTR::null(),
        };
        let result = unsafe { SHFileOperationW(&mut op) };
        if result != 0 {
            return Err(std::io::Error::other(format!(
                "recycle failed (SHFileOperationW {result})"
            )));
        }
        if op.fAnyOperationsAborted.as_bool() {
            return Err(std::io::Error::other("recycle aborted"));
        }
        Ok(path.to_path_buf())
    }))
}

struct System {
    #[allow(dead_code)]
    wait: Duration,
}
impl WriteCoordinator for System {
    fn coordinate(&self, _path: &Path, work: &mut dyn FnMut(bool)) {
        work(true);
    }
}
