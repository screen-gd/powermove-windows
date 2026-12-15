#![allow(dead_code)]
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};
static NEXT: AtomicU64 = AtomicU64::new(0);
pub struct Temp(pub PathBuf);
impl Temp {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "pm-agents-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

/// Writes a Python stand-in as something this platform can execute: the
/// script itself with its execute bit on Unix, a cmd shim on Windows.
pub fn python_executable(dir: &std::path::Path, name: &str, script: &str) -> PathBuf {
    let python = dir.join(format!("{name}.py"));
    fs::write(&python, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&python, fs::Permissions::from_mode(0o700)).unwrap();
        python
    }
    #[cfg(windows)]
    {
        let runtime = dir.join(format!("{name}.cmd"));
        fs::write(
            &runtime,
            format!("@echo off\r\npython \"%~dp0{name}.py\" %*\r\n"),
        )
        .unwrap();
        runtime
    }
}
