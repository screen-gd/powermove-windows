//! One version of a file on disk, as everything that keeps something read
//! from a file tells that the file is still the one it read: the font
//! registry's files, the renderer's media, and the keys of frames rendered
//! from them.

use std::path::Path;

/// A file's length, modification time, device, inode and status-change
/// time. A save in place, a replacement (another inode) and a rewrite of
/// the same length with its modification time put back each give another
/// version: the status-change time moves with every change of a file's
/// data or metadata, and a program cannot set it back.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
)]
pub struct FileVersion {
    pub len: u64,
    /// Nanoseconds since the Unix epoch.
    pub modified: u64,
    pub device: u64,
    pub inode: u64,
    /// Seconds and nanoseconds.
    pub changed: (i64, i64),
}

impl FileVersion {
    /// The version of the file at `path` now; `None` when it cannot be
    /// looked at.
    pub fn of(path: &Path) -> Option<Self> {
        #[cfg(windows)]
        return windows::version(path);
        #[cfg(unix)]
        std::fs::metadata(path).ok().map(|meta| Self::read(&meta))
    }

    /// Reads a version from already-collected metadata. Prefer [`Self::of`]
    /// where the path is available: Windows file identity comes from the
    /// file's handle, not stable `std::fs::Metadata` accessors.
    pub fn read(meta: &std::fs::Metadata) -> Self {
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
        #[cfg(unix)]
        let (device, inode, changed) = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino(), (meta.ctime(), meta.ctime_nsec()))
        };
        #[cfg(windows)]
        let (device, inode, changed) = (0, 0, (0, 0));
        Self {
            len: meta.len(),
            modified,
            device,
            inode,
            changed,
        }
    }
}


/// Handle metadata on Windows. Desired access zero asks for no data access,
/// so a file's identity can be read even when its bytes cannot.
#[cfg(windows)]
mod windows {
    use super::FileVersion;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use windows::Win32::Foundation::{FILETIME, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FileBasicInfo,
        GetFileInformationByHandle, GetFileInformationByHandleEx,
    };

    /// FILETIME ticks before the Unix epoch.
    const EPOCH_TICKS: u64 = 11_644_473_600 * 10_000_000;

    fn ticks(time: FILETIME) -> u64 {
        ((time.dwHighDateTime as u64) << 32) | time.dwLowDateTime as u64
    }

    fn unix_nanos(filetime: u64) -> u64 {
        filetime.saturating_sub(EPOCH_TICKS).saturating_mul(100)
    }

    fn unix_parts(filetime: i64) -> (i64, i64) {
        let filetime = (filetime as u64).saturating_sub(EPOCH_TICKS);
        (
            (filetime / 10_000_000) as i64,
            ((filetime % 10_000_000) * 100) as i64,
        )
    }

    pub(super) fn version(path: &Path) -> Option<FileVersion> {
        let file = std::fs::OpenOptions::new()
            .access_mode(0)
            // FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE.
            .share_mode(7)
            .open(path)
            .ok()?;
        let handle = HANDLE(file.as_raw_handle());
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a live file handle and correctly sized output storage.
        unsafe { GetFileInformationByHandle(handle, &mut info) }.ok()?;
        let mut basic: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: the same handle, the matching FILE_BASIC_INFO class and
        // correctly sized output storage.
        unsafe {
            GetFileInformationByHandleEx(
                handle,
                FileBasicInfo,
                (&mut basic as *mut FILE_BASIC_INFO).cast(),
                size_of::<FILE_BASIC_INFO>() as u32,
            )
        }
        .ok()?;
        Some(FileVersion {
            len: ((info.nFileSizeHigh as u64) << 32) | info.nFileSizeLow as u64,
            modified: unix_nanos(ticks(info.ftLastWriteTime)),
            device: info.dwVolumeSerialNumber as u64,
            inode: ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64,
            changed: unix_parts(basic.ChangeTime),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A rewrite of the same length with its modification time put back,
    /// and a replacement by another file with the same length and time,
    /// are other versions.
    #[test]
    fn a_same_length_rewrite_with_its_time_restored_is_another_version() {
        let dir = std::env::temp_dir().join(format!("pm-file-version-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.bin");
        std::fs::write(&path, b"first").unwrap();
        let before = FileVersion::of(&path).unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        // The status-change time has the file system's resolution.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&path, b"other").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        let rewritten = FileVersion::of(&path).unwrap();
        assert_eq!(
            (rewritten.len, rewritten.modified, rewritten.inode),
            (before.len, before.modified, before.inode),
            "the rewrite is invisible to length, time and inode"
        );
        assert_ne!(rewritten, before);
        let other = dir.join("b.bin");
        std::fs::write(&other, b"third").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&other)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::rename(&other, &path).unwrap();
        let replaced = FileVersion::of(&path).unwrap();
        assert_eq!(
            (replaced.len, replaced.modified),
            (before.len, before.modified)
        );
        assert_ne!(replaced, rewritten);
        assert_eq!(FileVersion::of(&dir.join("missing")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
