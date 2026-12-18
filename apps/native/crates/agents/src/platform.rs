//! The few file-system and process calls that differ between macOS and
//! Windows. The Unix versions are the calls this crate always made; on
//! Windows, files under the user's profile are already private to them, so
//! permission bits have nothing to add.
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io;
#[cfg(unix)]
use std::io::Read;
use std::path::Path;

/// A recursive-off `DirBuilder` whose folders are private (0700 on Unix).
pub(crate) fn private_dirs() -> DirBuilder {
    #[allow(unused_mut)]
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
}

/// Makes `options` create private files (0600 on Unix).
pub(crate) fn private_file(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600)
    }
    #[cfg(windows)]
    options
}

/// Makes `path` readable by its owner only (0600 on Unix).
pub(crate) fn set_private(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
    }
    #[cfg(windows)]
    {
        let _ = path;
        Ok(())
    }
}

/// Grant tokens and the refresh broker's secret use the system's CSPRNG.
#[cfg(unix)]
pub(crate) fn random_bytes(bytes: &mut [u8]) -> std::io::Result<()> {
    std::fs::File::open("/dev/urandom")?.read_exact(bytes)
}
/// See the unix variant.
#[cfg(windows)]
pub(crate) fn random_bytes(bytes: &mut [u8]) -> std::io::Result<()> {
    use windows_sys::Win32::Security::Cryptography::{
        BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
    };
    // SAFETY: system-preferred CSPRNG writes into a live, correctly
    // sized buffer; a null algorithm handle selects the default.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// LockFileEx needs write access, not just append access. Never truncate a shared lock file.
pub(crate) fn open_lock(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true);
    #[cfg(unix)]
    options.append(true);
    #[cfg(windows)]
    options.write(true).truncate(false);
    options.open(path)
}

/// Takes an exclusive, non-blocking lock on `file`: `flock` on Unix,
/// `LockFileEx` (std's `try_lock`) on Windows. False when it is held.
pub(crate) fn try_lock(file: &File) -> bool {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: flock on a descriptor the caller owns.
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
    }
    #[cfg(windows)]
    file.try_lock().is_ok()
}

/// Whether `path` is a file this user can run: an execute bit on Unix, a
/// program extension (`.exe`, `.com`, `.bat`, `.cmd`) on Windows.
pub(crate) fn executable(path: &Path) -> bool {
    let Ok(m) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        m.is_file() && m.permissions().mode() & 0o111 != 0
    }
    #[cfg(windows)]
    {
        m.is_file()
            && path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                ["exe", "com", "bat", "cmd"].contains(&e.to_ascii_lowercase().as_str())
            })
    }
}

/// Resolve the test interpreter before the agent clears the child's PATH.
#[cfg(all(test, windows))]
pub(crate) fn test_python() -> std::path::PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").expect("PATH"))
        .map(|dir| dir.join("python.exe"))
        .find(|path| path.is_file())
        .expect("Python is required for agent fixtures")
}
