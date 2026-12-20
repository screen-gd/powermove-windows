//! The few file-system and process calls that differ between macOS/Linux and
//! Windows (mirrors `pm_agents::platform`). Unix keeps descriptor-anchored
//! opens (`openat`/`O_NOFOLLOW`); Windows has no descriptor-relative open, so
//! link checks walk names with `symlink_metadata` and leaves open with
//! `FILE_FLAG_OPEN_REPARSE_POINT` — a swap between the check and the open can
//! still race, but no stored link is ever followed.
use std::fs::{DirBuilder, OpenOptions};
use std::io;
use std::path::Path;

/// `FILE_FLAG_OPEN_REPARSE_POINT`: opens the link itself, never its target.
#[cfg(windows)]
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// Makes `options` refuse to follow a link at the opened component.
pub(crate) fn no_follow(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(OPEN_REPARSE_POINT)
    }
}

/// Makes `options` open a Windows directory itself: reparse points need the
/// no-follow flag, while directories also need backup semantics.
#[cfg(windows)]
pub(crate) fn no_follow_directory(options: &mut OpenOptions) -> &mut OpenOptions {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    options.custom_flags(OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
}

/// Whether Windows metadata belongs to any reparse point, including a junction.
#[cfg(windows)]
pub(crate) fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Makes `options` create owner-only files (0600 on Unix).
pub(crate) fn private_file(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600)
    }
    #[cfg(windows)]
    options
}

/// Makes `builder` create owner-only directories (0700 on Unix).
pub(crate) fn private_dir(builder: &mut DirBuilder) -> &mut DirBuilder {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700)
    }
    #[cfg(windows)]
    builder
}

/// Makes `path` readable by its owner only (0600 on Unix). Profile data on
/// Windows is already private to the user's account.
pub(crate) fn set_private(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
    }
    #[cfg(windows)]
    {
        let _ = path;
        Ok(())
    }
}

/// Opens folder `dir` so that `sync_all` makes its entries durable. On
/// Windows a folder opens only with backup semantics, and `FlushFileBuffers`
/// on it needs a handle opened for writing.
pub(crate) fn open_dir(dir: &Path) -> io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        std::fs::File::open(dir)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(dir)
    }
}

/// Whether `pid` names no live process: `kill(pid, 0)` on Unix. On Windows a
/// process object can stay open after the process has exited, so
/// `GetExitCodeProcess` must say it is no longer active; only
/// `ERROR_INVALID_PARAMETER` from `OpenProcess` also proves the pid is gone.
pub(crate) fn pid_is_dead(pid: i32) -> bool {
    #[cfg(unix)]
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    #[cfg(unix)]
    // SAFETY: a positive pid and signal zero only probe existence. ESRCH is 3
    // on both supported hosts (Darwin and Linux). EPERM/unknown errors are live.
    unsafe {
        kill(pid, 0) == -1 && io::Error::last_os_error().raw_os_error() == Some(3)
    }
    #[cfg(windows)]
    {
        use windows::Win32::{
            Foundation::{CloseHandle, STILL_ACTIVE},
            System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        };
        // SAFETY: probing existence only; the handle is closed at once.
        match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid as u32) } {
            Ok(handle) => {
                let mut exit = 0u32;
                let dead = unsafe { GetExitCodeProcess(handle, &mut exit) }.is_ok()
                    && exit != STILL_ACTIVE.0 as u32;
                unsafe {
                    let _ = CloseHandle(handle);
                }
                dead
            }
            Err(error) => error.code() == windows::core::HRESULT::from_win32(87),
        }
    }
}
