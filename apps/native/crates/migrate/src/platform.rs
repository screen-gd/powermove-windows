//! The file-system calls that differ between macOS and Windows, behind one
//! interface. On Unix these are the calls the migration always made. On
//! Windows, file identity (volume serial and file index) and `ctime` come
//! from the file's handle, since `std::fs::Metadata` does not expose them
//! on stable Rust; [`Meta`] carries them under the Unix method names.
//! Public for the first-launch crate, which makes the same calls.
use std::{
    fs::{self, File, OpenOptions},
    io,
    path::Path,
};

#[cfg(unix)]
pub use std::os::unix::fs::MetadataExt;
/// File metadata with the Unix identity methods ([`MetadataExt`]).
#[cfg(unix)]
pub type Meta = fs::Metadata;

/// Metadata of what `path` names, not following a final symlink.
pub fn lstat(path: &Path) -> io::Result<Meta> {
    #[cfg(unix)]
    return fs::symlink_metadata(path);
    #[cfg(windows)]
    return windows::path_meta(path, false);
}

/// Metadata of what `path` names, following symlinks.
pub fn stat(path: &Path) -> io::Result<Meta> {
    #[cfg(unix)]
    return fs::metadata(path);
    #[cfg(windows)]
    return windows::path_meta(path, true);
}

/// Metadata of an open file.
pub fn fstat(file: &File) -> io::Result<Meta> {
    #[cfg(unix)]
    return file.metadata();
    #[cfg(windows)]
    return windows::Meta::of(file);
}

/// Makes `options` open a final symlink itself instead of following it:
/// `O_NOFOLLOW` (which fails on a link) on Unix, the link's own handle on
/// Windows. Use [`open_nofollow`] where a link must be refused outright.
pub fn nofollow(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT
        options.custom_flags(0x0020_0000)
    }
}

/// Opens `path` with `options`, refusing a symlink (or junction) as its
/// last component.
pub fn open_nofollow(options: &mut OpenOptions, path: &Path) -> io::Result<File> {
    let file = nofollow(options).open(path)?;
    #[cfg(windows)]
    if file.metadata()?.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{}: is a link, not followed", path.display()),
        ));
    }
    Ok(file)
}

/// [`private`], [`nofollow`] and a non-blocking open as `OpenOptions`
/// builder methods.
pub trait OpenOptionsPm {
    /// [`private`].
    fn private(&mut self) -> &mut Self;
    /// [`nofollow`].
    fn nofollow(&mut self) -> &mut Self;
    /// `O_NONBLOCK` on Unix, so a FIFO or device cannot block the open.
    /// Nothing on Windows, whose file system has no FIFOs.
    fn nonblocking(&mut self) -> &mut Self;
}

impl OpenOptionsPm for OpenOptions {
    fn private(&mut self) -> &mut Self {
        private(self)
    }
    fn nofollow(&mut self) -> &mut Self {
        nofollow(self)
    }
    fn nonblocking(&mut self) -> &mut Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            self.custom_flags(libc::O_NONBLOCK)
        }
        #[cfg(windows)]
        self
    }
}

/// Renames `from` to `to` only if nothing is at `to`, not even an empty
/// folder: `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`.
#[cfg(windows)]
pub fn rename_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain(Some(0)).collect() };
    // SAFETY: two NUL-terminated paths.
    if unsafe { MoveFileExW(wide(from).as_ptr(), wide(to).as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Creates files private to the user: mode 0600 on Unix. On Windows files
/// under the user's profile are already private to them.
pub fn private(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600)
    }
    #[cfg(windows)]
    options
}

/// Sets Unix permission bits on `path`. A no-op on Windows: the folders
/// and files it guards are under the user's own profile, already private,
/// and a read-only attribute would make Windows refuse to remove or
/// replace a store file later.
pub fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }
    #[cfg(windows)]
    {
        let _ = (path, mode);
        Ok(())
    }
}

/// Opens folder `dir` so that `sync_all` makes its entries durable. Windows
/// flushes a folder only through a handle opened for writing, with backup
/// semantics.
pub fn open_dir(dir: &Path) -> io::Result<File> {
    #[cfg(unix)]
    return File::open(dir);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_BACKUP_SEMANTICS
        OpenOptions::new()
            .write(true)
            .custom_flags(0x0200_0000)
            .open(dir)
    }
}

/// Creates a zero-filled file of `len` bytes without committing its zero
/// blocks where the filesystem supports sparse files. Unix `set_len` leaves
/// the hole sparse; NTFS needs the file marked sparse before it is extended.
pub fn sparse_file(path: &Path, len: u64) -> io::Result<File> {
    let file = File::create(path)?;
    #[cfg(windows)]
    windows::mark_sparse(&file)?;
    file.set_len(len)?;
    Ok(file)
}

/// `fsync` without the drive-cache barrier of `sync_all` on macOS. Windows
/// has one flush (`FlushFileBuffers`).
pub fn fsync(file: &File) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: live borrowed descriptor.
        if unsafe { libc::fsync(file.as_raw_fd()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(windows)]
    file.sync_all()
}

/// Whether a cloud provider keeps only a placeholder at `meta`'s file:
/// reading it would start a download. Windows cloud-file attributes
/// (recall on open or on data access, offline).
#[cfg(windows)]
pub fn dataless(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & (0x0004_0000 | 0x0040_0000 | 0x0000_1000) != 0
}

#[cfg(windows)]
pub use windows::{Meta, MetadataExt};

#[cfg(windows)]
mod windows {
    use std::fs::{self, File, OpenOptions};
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FileBasicInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;

    /// Marks a new file sparse so extending it does not commit its zero hole.
    pub fn mark_sparse(file: &File) -> io::Result<()> {
        let mut returned = 0;
        // SAFETY: a live file handle; the control takes no input or output buffer.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                FSCTL_SET_SPARSE,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// `std::fs::Metadata` plus the identity Windows keeps on the handle.
    /// Derefs to the metadata for everything else.
    pub struct Meta {
        meta: fs::Metadata,
        dev: u64,
        ino: u64,
        /// Nanoseconds since the Unix epoch.
        mtime: i128,
        ctime: i128,
    }

    impl std::ops::Deref for Meta {
        type Target = fs::Metadata;
        fn deref(&self) -> &fs::Metadata {
            &self.meta
        }
    }

    /// Nanoseconds since the Unix epoch of a count of 100 ns ticks since 1601.
    fn ticks_ns(ticks: i64) -> i128 {
        (ticks as i128 - 116_444_736_000_000_000) * 100
    }

    impl Meta {
        /// [`Meta`] of an open file, from `GetFileInformationByHandle`
        /// (volume serial, file index) and `FileBasicInfo` (last write and
        /// `ChangeTime`, the `ctime`).
        pub fn of(file: &File) -> io::Result<Meta> {
            let handle = file.as_raw_handle();
            // SAFETY: plain data, filled by the calls below.
            let mut by: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
            let mut basic: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
            // SAFETY: a live handle and output storage of the stated sizes.
            let ok = unsafe {
                GetFileInformationByHandle(handle, &mut by) != 0
                    && GetFileInformationByHandleEx(
                        handle,
                        FileBasicInfo,
                        (&mut basic as *mut FILE_BASIC_INFO).cast(),
                        size_of::<FILE_BASIC_INFO>() as u32,
                    ) != 0
            };
            if !ok {
                return Err(io::Error::last_os_error());
            }
            Ok(Meta {
                meta: file.metadata()?,
                dev: by.dwVolumeSerialNumber as u64,
                ino: (by.nFileIndexHigh as u64) << 32 | by.nFileIndexLow as u64,
                mtime: ticks_ns(basic.LastWriteTime),
                ctime: ticks_ns(basic.ChangeTime),
            })
        }
    }

    /// [`Meta`] of what `path` names, opened for its attributes only (which
    /// never conflicts with another program's sharing, nor downloads a
    /// cloud file), following a final link when `follow`.
    pub fn path_meta(path: &Path, follow: bool) -> io::Result<Meta> {
        let flags = FILE_FLAG_BACKUP_SEMANTICS
            | if follow { 0 } else { FILE_FLAG_OPEN_REPARSE_POINT };
        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(flags)
            .open(path)?;
        Meta::of(&file)
    }

    /// The Unix identity methods of [`Meta`], by the names the migration
    /// uses on Unix.
    pub trait MetadataExt {
        fn dev(&self) -> u64;
        fn ino(&self) -> u64;
        fn mtime(&self) -> i64;
        fn mtime_nsec(&self) -> i64;
        fn ctime(&self) -> i64;
        fn ctime_nsec(&self) -> i64;
    }

    impl MetadataExt for Meta {
        fn dev(&self) -> u64 {
            self.dev
        }
        fn ino(&self) -> u64 {
            self.ino
        }
        fn mtime(&self) -> i64 {
            self.mtime.div_euclid(1_000_000_000) as i64
        }
        fn mtime_nsec(&self) -> i64 {
            self.mtime.rem_euclid(1_000_000_000) as i64
        }
        fn ctime(&self) -> i64 {
            self.ctime.div_euclid(1_000_000_000) as i64
        }
        fn ctime_nsec(&self) -> i64 {
            self.ctime.rem_euclid(1_000_000_000) as i64
        }
    }
}
