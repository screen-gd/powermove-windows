//! Pausing and resuming a generation's child process while interactive work
//! needs the machine: SIGSTOP and SIGCONT on unix, the process's threads
//! suspended and resumed on Windows.

use std::process::Child;

/// Stops (`paused`) or continues `child`.
#[cfg(unix)]
pub fn set(child: &Child, paused: bool) -> std::io::Result<()> {
    let signal = if paused { libc::SIGSTOP } else { libc::SIGCONT };
    // SAFETY: the pid belongs to this child, and the signal is SIGSTOP or SIGCONT.
    if unsafe { libc::kill(child.id() as i32, signal) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Suspends (`paused`) or resumes every thread of `child` (ntdll's process
/// suspension, which Task Manager and Process Explorer use).
#[cfg(windows)]
pub fn set(child: &Child, paused: bool) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtSuspendProcess(process: *mut std::ffi::c_void) -> i32;
        fn NtResumeProcess(process: *mut std::ffi::c_void) -> i32;
    }
    let handle = child.as_raw_handle();
    // SAFETY: the child's own process handle, live while `child` is.
    let status = unsafe {
        if paused {
            NtSuspendProcess(handle)
        } else {
            NtResumeProcess(handle)
        }
    };
    if status < 0 {
        return Err(std::io::Error::other(format!("NTSTATUS {status:#x}")));
    }
    Ok(())
}
