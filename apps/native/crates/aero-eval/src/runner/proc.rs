//! Owned process groups. Every component the runner starts (the host, a
//! harness CLI and whatever they spawn) runs in its own process group, so a
//! deadline stops all of it at once and nothing is left holding a pipe.
#[cfg(unix)]
use std::process::Command;
use std::process::{Child, ExitStatus};
use std::time::{Duration, Instant};

/// Start `cmd` as the leader of a new process group. On Windows the group
/// is a job object the child joins before it runs ([`job`]).
#[cfg(unix)]
pub fn spawn_group(cmd: &mut Command) -> std::io::Result<Child> {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0).spawn()
}
#[cfg(windows)]
pub use job::spawn as spawn_group;

/// Whether any process of the group is still alive (zombies included until
/// they are reaped).
#[cfg(unix)]
pub fn group_alive(pgid: u32) -> bool {
    // SAFETY: signal 0 only checks for existence; pgid is a plain integer.
    unsafe { libc::killpg(pgid as libc::pid_t, 0) == 0 }
}
#[cfg(windows)]
pub use job::alive as group_alive;

#[cfg(unix)]
fn kill_group(pgid: u32) {
    // SAFETY: SIGKILL to a process group the runner created.
    unsafe {
        libc::killpg(pgid as libc::pid_t, libc::SIGKILL);
    }
}
#[cfg(windows)]
use job::kill as kill_group;

/// What stopping a group found.
#[derive(Debug)]
pub struct Stopped {
    pub status: Option<ExitStatus>,
    /// Processes of the group still alive after the grace period (they
    /// escaped the kill, e.g. by leaving the group).
    pub stragglers: bool,
}

/// Kill the whole group, reap the leader and wait until no member is left.
/// Members whose parent died are reparented to launchd, which reaps them.
pub fn stop_group(child: &mut Child, grace: Duration) -> Stopped {
    let pgid = child.id();
    kill_group(pgid);
    let status = child.wait().ok();
    let end = Instant::now() + grace;
    while group_alive(pgid) && Instant::now() < end {
        kill_group(pgid);
        std::thread::sleep(Duration::from_millis(10));
    }
    let stopped = Stopped {
        status,
        stragglers: group_alive(pgid),
    };
    #[cfg(windows)]
    job::forget(pgid);
    stopped
}

/// Wait for the leader to exit by itself until `end`; None at the deadline.
pub fn wait_until(child: &mut Child, end: Instant) -> Option<ExitStatus> {
    loop {
        if let Ok(Some(s)) = child.try_wait() {
            return Some(s);
        }
        if Instant::now() >= end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Windows process groups: each group is a job object, named here by its
/// leader's pid. The leader starts suspended, joins the job, then runs, so
/// everything it spawns is in the job from the start.
#[cfg(windows)]
mod job {
    use std::collections::HashMap;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command};
    use std::sync::Mutex;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        JobObjectBasicAccountingInformation, QueryInformationJobObject, TerminateJobObject,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
    };

    /// The job of each group, by leader pid (handles kept as integers).
    static JOBS: Mutex<Option<HashMap<u32, usize>>> = Mutex::new(None);

    fn job_of(pid: u32) -> Option<HANDLE> {
        let jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
        jobs.as_ref()?.get(&pid).map(|h| *h as HANDLE)
    }

    /// Resumes every thread of the suspended process `pid`.
    fn resume(pid: u32) -> std::io::Result<()> {
        // SAFETY: the snapshot and thread handles are checked and closed;
        // the entry is plain data with its size set as the calls require.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error());
            }
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = size_of::<THREADENTRY32>() as u32;
            let mut more = Thread32First(snapshot, &mut entry) != 0;
            let mut resumed = false;
            while more {
                if entry.th32OwnerProcessID == pid {
                    let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if !thread.is_null() {
                        resumed |= ResumeThread(thread) != u32::MAX;
                        CloseHandle(thread);
                    }
                }
                more = Thread32Next(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
            if !resumed {
                return Err(std::io::Error::other("no suspended child thread resumed"));
            }
        }
        Ok(())
    }

    /// Starts `cmd` suspended, puts it in a new job object, then lets it run.
    pub fn spawn(cmd: &mut Command) -> std::io::Result<Child> {
        let mut child = cmd.creation_flags(CREATE_SUSPENDED).spawn()?;
        // SAFETY: a fresh job handle, checked; the child's handle is live.
        let joined = unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if job.is_null() {
                Err(std::io::Error::last_os_error())
            } else if SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of_val(&limits) as u32,
            ) == 0 || AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE) == 0 {
                let e = std::io::Error::last_os_error();
                CloseHandle(job);
                Err(e)
            } else if let Err(e) = resume(child.id()) {
                CloseHandle(job);
                Err(e)
            } else {
                Ok(job)
            }
        };
        let job = match joined {
            Ok(job) => job,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };
        JOBS.lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashMap::new)
            .insert(child.id(), job as usize);
        Ok(child)
    }

    /// Whether any process of the job is still running.
    pub fn alive(pid: u32) -> bool {
        let Some(job) = job_of(pid) else {
            return false;
        };
        // SAFETY: plain data of the stated size, filled by the call.
        unsafe {
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = std::mem::zeroed();
            QueryInformationJobObject(
                job,
                JobObjectBasicAccountingInformation,
                (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                std::ptr::null_mut(),
            ) != 0
                && info.ActiveProcesses > 0
        }
    }

    /// Terminates every process of the job.
    pub fn kill(pid: u32) {
        if let Some(job) = job_of(pid) {
            // SAFETY: a live job handle the runner created.
            unsafe { TerminateJobObject(job, 1) };
        }
    }

    /// Closes the job of a stopped group.
    pub fn forget(pid: u32) {
        let job = JOBS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .and_then(|jobs| jobs.remove(&pid));
        if let Some(job) = job {
            // SAFETY: the job handle the registry owned.
            unsafe { CloseHandle(job as HANDLE) };
        }
    }
}
