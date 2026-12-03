//! Coordinated writes of project files on Windows, for the kernel's saves
//! and the moves of a recovery ([`pm_kernel::project_io::WriteCoordinator`]
//! says what that covers and what it does not). Windows has no
//! `NSFileCoordinator`; this is the same semantics built on two locks:
//! an in-process gate per file (one writer of ours at a time) and an
//! exclusive `LockFileEx` lock on a lock file in the temp directory, so
//! another Powermove process waits too. The lock file lives outside the
//! project folder: nothing litters next to projects, and it survives the
//! save's rename-over.
//!
//! A save waits for its turn only so long; then it goes ahead without one,
//! as the macOS coordination does when its wait is up.
use pm_kernel::project_io::{SharedWriteCoordinator, TrashHook, WriteCoordinator};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

/// How long a save waits for its turn before it goes ahead without one.
const WAIT: Duration = Duration::from_secs(5);

/// The write coordinator: in-process turns, plus a lock file other
/// processes of ours honor.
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

/// One file's identity in the locks: absolute, its parent canonicalized
/// (symlinks and `.`/`..` resolved) where it exists, no `\\?\` prefix, and
/// lowercase — Windows paths are case-insensitive.
fn lock_key(path: &Path) -> String {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let key = match (absolute.parent(), absolute.file_name()) {
        (Some(parent), Some(name)) if parent.exists() => parent
            .canonicalize()
            .unwrap_or_else(|_| parent.to_path_buf())
            .join(name),
        _ => absolute,
    };
    let text = key.to_string_lossy().replace('/', "\\");
    text.strip_prefix(r"\\?\")
        .unwrap_or(&text)
        .to_lowercase()
}

/// FNV-1a, 64-bit: a stable hash across builds (unlike `DefaultHasher`),
/// so two builds' lock files still name the same file.
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// The lock file for `path`, outside the project folder.
fn lock_path(path: &Path) -> PathBuf {
    std::env::temp_dir()
        .join("powermove-locks")
        .join(format!("{:016x}.lock", fnv1a64(lock_key(path).as_bytes())))
}

/// One file's in-process turn: `held` while a write has it, `freed`
/// signalled when it is given up.
struct Gate {
    held: Mutex<bool>,
    freed: Condvar,
}

static GATES: LazyLock<Mutex<HashMap<String, Arc<Gate>>>> = LazyLock::new(Default::default);

/// A write's hold on its file's gate: drops release the turn, however the
/// work ends (a panic included), and prune the gate once nobody uses it.
struct GateGuard {
    key: String,
    gate: Arc<Gate>,
}
impl Drop for GateGuard {
    fn drop(&mut self) {
        *self.gate.held.lock().unwrap_or_else(|e| e.into_inner()) = false;
        self.gate.freed.notify_all();
        let mut gates = GATES.lock().unwrap_or_else(|e| e.into_inner());
        if Arc::strong_count(&self.gate) == 2 {
            gates.remove(&self.key);
        }
    }
}

impl Gate {
    /// The gate for `key`, shared by every writer of the file in this
    /// process.
    fn for_key(key: &str) -> Arc<Gate> {
        GATES.lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key.to_owned())
            .or_insert_with(|| {
                Arc::new(Gate {
                    held: Mutex::new(false),
                    freed: Condvar::new(),
                })
            })
            .clone()
    }
    /// The turn, if it comes free by `deadline`.
    fn acquire(self: &Arc<Gate>, key: &str, deadline: Instant) -> Option<GateGuard> {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        while *held {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let (guard, timeout) = self
                .freed
                .wait_timeout_while(held, deadline - now, |held| *held)
                .unwrap_or_else(|e| e.into_inner());
            held = guard;
            if *held && timeout.timed_out() {
                return None;
            }
        }
        *held = true;
        Some(GateGuard {
            key: key.to_owned(),
            gate: self.clone(),
        })
    }
}

/// The cross-process lock, held open for the write: closing the file
/// releases it even without the explicit unlock (a panic included).
struct FileLock {
    file: std::fs::File,
}
impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

impl FileLock {
    /// The lock file's exclusive lock, polled every 20 ms until `deadline`:
    /// `try_lock` (LockFileEx without blocking) answers at once, so a poll
    /// is how the wait bounds it. Any error but contention ends the wait.
    fn acquire(path: &Path, deadline: Instant) -> Option<FileLock> {
        let lock = lock_path(path);
        std::fs::create_dir_all(lock.parent()?).ok()?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(&lock)
            .ok()?;
        loop {
            match file.try_lock() {
                Ok(()) => return Some(FileLock { file }),
                Err(std::fs::TryLockError::WouldBlock) => {
                    if Instant::now() >= deadline {
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => return None,
            }
        }
    }
}

struct System {
    wait: Duration,
}
impl WriteCoordinator for System {
    fn coordinate(&self, path: &Path, work: &mut dyn FnMut(bool)) {
        let deadline = Instant::now() + self.wait;
        let key = lock_key(path);
        // The temporary drops with the statement, so the guard's drop can
        // tell "nobody else holds the Arc" from its strong count.
        let gate_guard = Gate::for_key(&key).acquire(&key, deadline);
        // A gate that never came free means no turn at all; a file lock
        // that didn't still runs the work with the in-process turn held.
        let lock = if gate_guard.is_some() {
            FileLock::acquire(path, deadline)
        } else {
            None
        };
        let granted = gate_guard.is_some() && lock.is_some();
        work(granted);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pm-file-coordination-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("cut.pmv");
        std::fs::write(&file, b"project").unwrap();
        file
    }

    /// Another writer in a coordinated write of `file` for `hold`. Returns
    /// once it has the write; the receiver says when it let go.
    fn another_writer(file: &Path, hold: Duration) -> mpsc::Receiver<Instant> {
        let (has_it, wait_for_it) = mpsc::channel();
        let (let_go, released) = mpsc::channel();
        let file = file.to_owned();
        std::thread::spawn(move || {
            System {
                wait: Duration::from_secs(10),
            }
            .coordinate(&file, &mut move |_| {
                has_it.send(()).unwrap();
                std::thread::sleep(hold);
                let_go.send(Instant::now()).unwrap();
            });
        });
        wait_for_it.recv().unwrap();
        released
    }

    #[test]
    fn a_save_waits_for_another_coordinated_writer_and_then_has_its_turn() {
        let file = scratch("waits");
        let released = another_writer(&file, Duration::from_millis(400));
        let mut ran = None;
        System {
            wait: Duration::from_secs(10),
        }
        .coordinate(&file, &mut |granted| ran = Some((granted, Instant::now())));
        let (granted, at) = ran.expect("the work ran");
        assert!(granted, "the write was granted once the other let go");
        assert!(at >= released.recv().unwrap(), "and not before");
        // And the write is given up afterwards: the next one is granted.
        let mut again = None;
        System {
            wait: Duration::from_secs(10),
        }
        .coordinate(&file, &mut |granted| again = Some(granted));
        assert_eq!(again, Some(true));
    }

    #[test]
    fn a_writer_that_does_not_let_go_is_waited_for_only_so_long() {
        let file = scratch("bounded");
        let released = another_writer(&file, Duration::from_secs(3));
        let asked = Instant::now();
        let mut ran = None;
        System {
            wait: Duration::from_millis(300),
        }
        .coordinate(&file, &mut |granted| ran = Some((granted, Instant::now())));
        let (granted, at) = ran.expect("the work ran all the same");
        assert!(!granted, "without a coordinated write");
        assert!(at - asked < Duration::from_secs(2), "{:?}", at - asked);
        assert!(
            at < released.recv().unwrap(),
            "while the other still held it"
        );
    }

    #[test]
    fn a_file_nobody_else_touches_is_granted_at_once() {
        let file = scratch("free");
        let asked = Instant::now();
        let mut ran = None;
        system()
            .0
            .coordinate(&file, &mut |granted| ran = Some(granted));
        assert_eq!(ran, Some(true));
        assert!(asked.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn another_lock_holder_is_waited_for_only_so_long() {
        let file = scratch("process");
        // The test's own handle on the lock file stands in for another
        // process: LockFileEx locks are per handle, so the coordinator's
        // try_lock on its own handle conflicts with this one.
        std::fs::create_dir_all(lock_path(&file).parent().unwrap()).unwrap();
        let other = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(lock_path(&file))
            .unwrap();
        other.lock().unwrap();
        let asked = Instant::now();
        let mut ran = None;
        System {
            wait: Duration::from_millis(300),
        }
        .coordinate(&file, &mut |granted| ran = Some(granted));
        assert_eq!(ran, Some(false), "not granted while the other holds it");
        assert!(asked.elapsed() < Duration::from_secs(2));
        drop(other);
        let mut again = None;
        System {
            wait: Duration::from_secs(10),
        }
        .coordinate(&file, &mut |granted| again = Some(granted));
        assert_eq!(again, Some(true), "granted once the other let go");
    }
}
