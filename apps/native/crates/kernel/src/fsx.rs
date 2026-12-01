//! The few file-system and process calls that differ between macOS and
//! Windows, behind one interface. The Unix versions are the calls the
//! kernel always made; the Windows versions keep the same guarantees:
//! exclusive non-blocking locks, refusing links, and file identity that
//! survives renames but not replacement.
#[cfg(unix)]
use std::{
    fs::{File, OpenOptions},
    io,
    path::Path,
};

/// Takes an exclusive, non-blocking advisory lock on `file`. Fails with
/// `WouldBlock` (or the OS error) when another open file holds it.
#[cfg(unix)]
pub(crate) fn try_lock(file: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: live file descriptor, non-blocking advisory exclusive lock.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Releases [`try_lock`], retrying an interrupted call.
#[cfg(unix)]
pub(crate) fn unlock(file: &File) {
    use std::os::fd::AsRawFd;
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) } == 0
            || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
        {
            break;
        }
    }
}

/// Opens `path` with `options`, refusing a symlink as its last component.
#[cfg(unix)]
pub(crate) fn open_nofollow(options: &mut OpenOptions, path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    options.custom_flags(libc::O_NOFOLLOW).open(path)
}

/// The (device, inode) of an open file.
#[cfg(unix)]
pub(crate) fn file_id(file: &File) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

/// The (device, inode) of what `path` names, not following a final symlink.
#[cfg(unix)]
pub(crate) fn path_id(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path)?;
    Ok((meta.dev(), meta.ino()))
}

/// Reads at `offset` without moving a position other threads share.
#[cfg(unix)]
pub(crate) fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    use std::os::unix::fs::FileExt;
    file.read_at(buf, offset)
}

/// Opens folder `dir` so that `sync_all` makes its entries durable.
#[cfg(unix)]
pub(crate) fn open_dir(dir: &Path) -> io::Result<File> {
    File::open(dir)
}

/// This computer's host name, as `gethostname` gives it.
#[cfg(unix)]
pub(crate) fn hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: a buffer of the stated length; the last byte stays NUL.
    if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len() - 1) } != 0 {
        return None;
    }
    let len = buf.iter().position(|b| *b == 0).unwrap_or(0);
    Some(String::from_utf8_lossy(&buf[..len]).into_owned())
}

#[cfg(windows)]
pub(crate) use windows::*;

#[cfg(windows)]
mod windows {
    use std::ffi::OsString;
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_HIDDEN, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FileBasicInfo, GetDriveTypeW,
        GetFileAttributesW, GetFileInformationByHandle, GetFileInformationByHandleEx,
        GetVolumeInformationW, GetVolumePathNameW, INVALID_FILE_ATTRIBUTES,
        LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, SetFileAttributesW,
        UnlockFileEx,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;

    /// `FILE_READ_ONLY_VOLUME` from `GetVolumeInformationW`.
    const READ_ONLY_VOLUME: u32 = 0x0008_0000;
    /// `DRIVE_REMOTE` and `DRIVE_NO_ROOT_DIR` from `GetDriveTypeW`.
    const DRIVE_REMOTE: u32 = 4;
    const DRIVE_NO_ROOT_DIR: u32 = 1;
    /// Cloud-file attributes a sync client (OneDrive and other cloud-filter
    /// providers) puts on what it keeps: pinned, unpinned, recall on open or
    /// on data access.
    const CLOUD_ATTRIBUTES: u32 = 0x0008_0000 | 0x0010_0000 | 0x0004_0000 | 0x0040_0000;

    /// The byte range locked: one byte at the top of the offset space, so
    /// the lock excludes other lockers without blocking reads and writes of
    /// the file's contents (Windows byte-range locks are mandatory).
    const LOCK_OFFSET: u64 = u64::MAX - 1;

    /// A NUL-terminated UTF-16 copy of `path` for the wide Win32 calls.
    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    fn handle(file: &File) -> HANDLE {
        file.as_raw_handle() as HANDLE
    }

    fn overlapped() -> OVERLAPPED {
        // SAFETY: OVERLAPPED is plain data; zero is a valid value.
        let mut o: OVERLAPPED = unsafe { std::mem::zeroed() };
        o.Anonymous.Anonymous.Offset = LOCK_OFFSET as u32;
        o.Anonymous.Anonymous.OffsetHigh = (LOCK_OFFSET >> 32) as u32;
        o
    }

    /// Takes an exclusive, non-blocking lock on `file` with `LockFileEx`.
    /// Fails with `WouldBlock` when another handle holds it. Closing the
    /// handle releases it.
    pub(crate) fn try_lock(file: &File) -> io::Result<()> {
        let mut o = overlapped();
        // SAFETY: a live handle and an OVERLAPPED that outlives the
        // synchronous call.
        let ok = unsafe {
            LockFileEx(
                handle(file),
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                1,
                0,
                &mut o,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        // ERROR_LOCK_VIOLATION: someone else holds it.
        Err(if e.raw_os_error() == Some(33) {
            io::Error::new(io::ErrorKind::WouldBlock, e)
        } else {
            e
        })
    }

    /// Releases [`try_lock`] with `UnlockFileEx`.
    pub(crate) fn unlock(file: &File) {
        let mut o = overlapped();
        // SAFETY: a live handle and the range `try_lock` locked.
        unsafe { UnlockFileEx(handle(file), 0, 1, 0, &mut o) };
    }

    /// Opens `path` with `options`, refusing a symlink or junction as its
    /// last component (the `O_NOFOLLOW` of Unix): the link itself is opened
    /// and then refused, never followed.
    pub(crate) fn open_nofollow(options: &mut OpenOptions, path: &Path) -> io::Result<File> {
        let file = options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        // std's `is_symlink` is a name-surrogate reparse point: a symlink
        // or a junction, not a cloud placeholder.
        if file.metadata()?.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{}: is a link, not followed", path.display()),
            ));
        }
        Ok(file)
    }

    /// What `GetFileInformationByHandle` and `FileBasicInfo` say of a file.
    pub(crate) struct Info {
        /// Volume serial number: the device.
        pub dev: u64,
        /// 64-bit file index: the inode.
        pub ino: u64,
        pub size: u64,
        pub attributes: u32,
        /// Last write, in nanoseconds since the Unix epoch.
        pub mtime_ns: i128,
        /// Last change of contents or metadata (`ChangeTime`), the `ctime`.
        pub ctime_ns: i128,
    }

    /// Nanoseconds since the Unix epoch of a count of 100 ns ticks since 1601.
    fn ticks_ns(ticks: i64) -> i128 {
        (ticks as i128 - 116_444_736_000_000_000) * 100
    }

    /// [`Info`] of an open file.
    pub(crate) fn info(file: &File) -> io::Result<Info> {
        // SAFETY: plain data, filled by the calls below.
        let mut by: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        let mut basic: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: a live handle and output storage of the stated sizes.
        let ok = unsafe {
            GetFileInformationByHandle(handle(file), &mut by) != 0
                && GetFileInformationByHandleEx(
                    handle(file),
                    FileBasicInfo,
                    (&mut basic as *mut FILE_BASIC_INFO).cast(),
                    size_of::<FILE_BASIC_INFO>() as u32,
                ) != 0
        };
        if !ok {
            return Err(io::Error::last_os_error());
        }
        Ok(Info {
            dev: by.dwVolumeSerialNumber as u64,
            ino: (by.nFileIndexHigh as u64) << 32 | by.nFileIndexLow as u64,
            size: (by.nFileSizeHigh as u64) << 32 | by.nFileSizeLow as u64,
            attributes: by.dwFileAttributes,
            mtime_ns: ticks_ns(basic.LastWriteTime),
            ctime_ns: ticks_ns(basic.ChangeTime),
        })
    }

    /// Opens what `path` names for its attributes only (a folder too),
    /// following a final link when `follow`.
    pub(crate) fn open_attributes(path: &Path, follow: bool) -> io::Result<File> {
        let flags = FILE_FLAG_BACKUP_SEMANTICS | if follow { 0 } else { FILE_FLAG_OPEN_REPARSE_POINT };
        OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(flags)
            .open(path)
    }

    /// Opens folder `dir` so that `sync_all` makes its entries durable:
    /// `FlushFileBuffers` on a folder needs a handle opened for writing,
    /// and a folder opens only with backup semantics.
    pub(crate) fn open_dir(dir: &Path) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(dir)
    }

    /// [`Info`] of what `path` names, following a final link when `follow`.
    pub(crate) fn path_info(path: &Path, follow: bool) -> io::Result<Info> {
        info(&open_attributes(path, follow)?)
    }

    /// The (volume serial, file index) of an open file.
    pub(crate) fn file_id(file: &File) -> io::Result<(u64, u64)> {
        info(file).map(|i| (i.dev, i.ino))
    }

    /// The (volume serial, file index) of what `path` names, not following
    /// a final link.
    pub(crate) fn path_id(path: &Path) -> io::Result<(u64, u64)> {
        path_info(path, false).map(|i| (i.dev, i.ino))
    }

    /// Reads at `offset`. `seek_read` passes the offset with the call, so
    /// threads sharing the handle never read at each other's position.
    pub(crate) fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        use std::os::windows::fs::FileExt;
        file.seek_read(buf, offset)
    }

    /// Whether process `pid` of this machine runs. Access denied means it
    /// runs under another user.
    pub(crate) fn pid_alive(pid: u32) -> bool {
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        if pid == 0 {
            return false;
        }
        // SAFETY: the handle is checked and closed; the exit code is plain data.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return io::Error::last_os_error().raw_os_error() == Some(5);
            }
            let mut code = 0u32;
            let ok = GetExitCodeProcess(process, &mut code);
            CloseHandle(process);
            // STILL_ACTIVE
            ok != 0 && code == 259
        }
    }

    /// When process `pid` of this machine started, in microseconds since
    /// the Unix epoch, if it runs and may be asked.
    pub(crate) fn process_started(pid: u32) -> Option<u64> {
        use windows_sys::Win32::System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        if !pid_alive(pid) {
            return None;
        }
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: the handle is checked and closed; outputs are plain data.
        let ok = unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return None;
            }
            let ok = GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user);
            CloseHandle(process);
            ok != 0
        };
        let ticks = (created.dwHighDateTime as i64) << 32 | created.dwLowDateTime as i64;
        ok.then(|| (ticks_ns(ticks) / 1000).max(1) as u64)
    }

    /// This computer's DNS host name.
    pub(crate) fn hostname() -> Option<String> {
        use windows_sys::Win32::System::SystemInformation::{
            ComputerNameDnsHostname, GetComputerNameExW,
        };
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        // SAFETY: a buffer of the stated length in characters.
        let ok = unsafe { GetComputerNameExW(ComputerNameDnsHostname, buf.as_mut_ptr(), &mut len) };
        (ok != 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }

    /// The user's local application data folder, from their account
    /// (`FOLDERID_LocalAppData`), not the environment.
    pub(crate) fn local_app_data() -> Option<PathBuf> {
        use windows_sys::Win32::System::Com::CoTaskMemFree;
        use windows_sys::Win32::UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath};
        let mut raw = std::ptr::null_mut();
        // SAFETY: the returned string is read up to its NUL, then freed as
        // the call requires (also on failure).
        unsafe {
            let hr = SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, std::ptr::null_mut(), &mut raw);
            let path = (hr == 0 && !raw.is_null()).then(|| {
                let len = (0..).take_while(|&i| *raw.add(i) != 0).count();
                PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(raw, len)))
            });
            CoTaskMemFree(raw.cast());
            path
        }
    }

    /// The root of the volume holding `path` (which must exist).
    fn volume_root(path: &Path) -> Option<Vec<u16>> {
        let mut root = vec![0u16; 1024];
        // SAFETY: a NUL-terminated path and a buffer of the stated length.
        let ok = unsafe { GetVolumePathNameW(wide(path).as_ptr(), root.as_mut_ptr(), root.len() as u32) };
        (ok != 0).then_some(root)
    }

    /// A volume only this machine writes: not a network share.
    pub(crate) fn is_local_volume(path: &Path) -> bool {
        volume_root(path).is_some_and(|root| {
            // SAFETY: a NUL-terminated root path.
            let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
            kind != DRIVE_REMOTE && kind != DRIVE_NO_ROOT_DIR
        })
    }

    /// Whether the volume holding `path` is mounted read-only. Unknown is
    /// read-only, as the Unix `statvfs` check treats a failure.
    pub(crate) fn volume_read_only(path: &Path) -> bool {
        let Some(root) = volume_root(path) else {
            return true;
        };
        let mut flags = 0u32;
        // SAFETY: a NUL-terminated root; only the flags are asked for.
        let ok = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut flags,
                std::ptr::null_mut(),
                0,
            )
        };
        ok == 0 || flags & READ_ONLY_VOLUME != 0
    }

    /// The attributes of what `path` names, without opening it.
    fn attributes(path: &Path) -> Option<u32> {
        // SAFETY: a NUL-terminated path.
        let a = unsafe { GetFileAttributesW(wide(path).as_ptr()) };
        (a != INVALID_FILE_ATTRIBUTES).then_some(a)
    }

    /// Marks `path` hidden (Explorer shows projects, not their locks). A
    /// failure only leaves the file visible.
    pub(crate) fn hide(path: &Path) {
        if let Some(a) = attributes(path) {
            // SAFETY: a NUL-terminated path.
            unsafe { SetFileAttributesW(wide(path).as_ptr(), a | FILE_ATTRIBUTE_HIDDEN) };
        }
    }

    /// Whether a cloud sync provider keeps `path` (cloud-file attributes).
    pub(crate) fn is_cloud_file(path: &Path) -> bool {
        attributes(path).is_some_and(|a| a & CLOUD_ATTRIBUTES != 0)
    }
}
