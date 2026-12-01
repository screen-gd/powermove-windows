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
/// Moves `path` to the Recycle Bin, returning where it went. Pending: leaves
/// the file in place and reports it unmoved.
pub fn trash() -> TrashHook {
    TrashHook(Arc::new(|path: &Path| {
        pm_shell::pending("file trash");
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
