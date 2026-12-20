//! A fresh AppContainer SID per run, without network capabilities or a
//! loopback exemption. The launcher is already in the runner's Job Object.
//! Only its three stdio handles cross into the container. No fallback to a
//! regular process if a security attribute or grant fails.
use super::Confinement;
use std::{
    ffi::OsStr,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    process::Command,
    ptr::{null, null_mut},
    sync::Mutex,
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{
        Authorization::*,
        Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom},
        Isolation::{
            CreateAppContainerProfile, DeleteAppContainerProfile,
            DeriveAppContainerSidFromAppContainerName,
        },
        *,
    },
    Storage::FileSystem::*,
    System::{Console::*, Threading::*},
};

/// NUL-terminated Windows API argument.
fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain([0]).collect()
}

/// Check a Win32 BOOL immediately, before another API overwrites last error.
fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Security APIs return the error directly.
fn status(code: u32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

struct Sid(PSID);
impl Sid {
    /// Resolve an existing run's SID in the launcher.
    fn new(name: &str) -> io::Result<Self> {
        let mut sid = null_mut();
        // SAFETY: a terminated name, writable output, freed by Drop.
        let hr = unsafe {
            DeriveAppContainerSidFromAppContainerName(wide(name.as_ref()).as_ptr(), &mut sid)
        };
        if hr < 0 {
            return Err(io::Error::from_raw_os_error(hr & 0xffff));
        }
        Ok(Self(sid))
    }
}
impl Drop for Sid {
    fn drop(&mut self) {
        // SAFETY: allocated once by DeriveAppContainerSidFromAppContainerName.
        unsafe {
            FreeSid(self.0);
        }
    }
}

/// Modify only this SID's ACE. Never restore a stale snapshot of a shared
/// executable's permissions over other runs' grants.
fn access(path: &Path, sid: &Sid, rights: u32) -> io::Result<()> {
    static ACL_CHANGE: Mutex<()> = Mutex::new(());
    let _guard = ACL_CHANGE.lock().unwrap_or_else(|e| e.into_inner());
    let name = wide(path.as_os_str());
    let entry = EXPLICIT_ACCESS_W {
        grfAccessMode: if rights == 0 {
            REVOKE_ACCESS
        } else {
            GRANT_ACCESS
        },
        grfAccessPermissions: rights,
        grfInheritance: if path.is_dir() {
            OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
        } else {
            0
        },
        Trustee: TRUSTEE_W {
            TrusteeForm: TRUSTEE_IS_SID,
            ptstrName: sid.0.cast(),
            ..Default::default()
        },
    };
    let (mut desc, mut old, mut new) = (null_mut(), null_mut(), null_mut());
    // SAFETY: the original DACL is owned by desc until the new one has been
    // built; both returned allocations are freed even on a failed update.
    unsafe {
        status(GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut old,
            null_mut(),
            &mut desc,
        ))?;
        let result = if old.is_null() {
            Err(io::Error::other("cannot restrict an object without a DACL"))
        } else {
            status(SetEntriesInAclW(1, &entry, old, &mut new))
        };
        LocalFree(desc);
        result?;
        let result = status(SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            new,
            null_mut(),
        ));
        LocalFree(new.cast());
        result
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct Container {
    name: String,
    launcher: PathBuf,
    root: PathBuf,
    grants: Vec<PathBuf>,
}

impl Container {
    /// Grant modify inside the run and read/execute for explicit binaries.
    pub(super) fn new(root: &Path, read: &[PathBuf]) -> Result<Self, String> {
        let mut nonce = [0u8; 16];
        // SAFETY: the system RNG writes exactly the supplied buffer.
        if unsafe {
            BCryptGenRandom(
                null_mut(),
                nonce.as_mut_ptr(),
                16,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        } != 0
        {
            return Err("no random AppContainer identity; refusing".into());
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let dir = exe.parent().ok_or("no executable folder")?;
        let dir = if dir.ends_with("deps") {
            dir.parent().unwrap_or(dir)
        } else {
            dir
        };
        let launcher = super::real(&dir.join("aero-eval.exe"))?;
        let name = format!("Powermove.Eval.{:032x}", u128::from_le_bytes(nonce));
        let w = wide(name.as_ref());
        let mut raw = null_mut();
        // SAFETY: terminated strings and an empty capabilities list. Never
        // reuse an existing registration or its loopback policy.
        let hr = unsafe {
            CreateAppContainerProfile(w.as_ptr(), w.as_ptr(), w.as_ptr(), null(), 0, &mut raw)
        };
        if hr < 0 {
            return Err(format!("creating AppContainer: {hr:#x}; refusing"));
        }
        let sid = Sid(raw);
        let mut this = Self {
            name,
            root: root.to_owned(),
            launcher: launcher.clone(),
            grants: Vec::new(),
        };
        for path in std::iter::once(&this.root).chain(read).chain([&launcher]) {
            if this.grants.contains(path) {
                continue;
            }
            let rights = FILE_GENERIC_READ
                | FILE_GENERIC_EXECUTE
                | if path == root {
                    FILE_GENERIC_WRITE | DELETE | FILE_DELETE_CHILD
                } else {
                    0
                };
            access(path, &sid, rights)
                .map_err(|e| format!("{}: AppContainer grant: {e}; refusing", path.display()))?;
            this.grants.push(path.clone());
        }
        Ok(this)
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        if let Ok(sid) = Sid::new(&self.name) {
            for path in &self.grants {
                if let Err(e) = access(path, &sid, 0) {
                    eprintln!(
                        "{}: could not remove temporary AppContainer grant: {e}",
                        path.display()
                    );
                }
            }
        }
        // SAFETY: this instance exclusively owns the registration.
        let hr = unsafe { DeleteAppContainerProfile(wide(self.name.as_ref()).as_ptr()) };
        if hr < 0 {
            eprintln!("could not remove {}: {hr:#x}", self.name);
        }
    }
}

impl Confinement {
    /// Only sockets tagged with this run's SID can communicate over
    /// loopback. Create the listener as the package, not the desktop user.
    /// The token comes from a suspended copy of the trusted launcher that
    /// never executes. The runner handles requests under its own identity.
    pub fn replay_listener(&self) -> Result<crate::replay::hold::PortHold, String> {
        let sid = Sid::new(&self.container.name).map_err(|e| e.to_string())?;
        let process = start(&sid, &[self.container.launcher.display().to_string()], None)
            .map_err(|e| format!("creating replay identity: {e}"))?;
        let mut raw = null_mut();
        // SAFETY: obtain a token reference before terminating the suspended
        // process, then impersonate only on this thread for socket creation.
        unsafe {
            let opened = check(OpenProcessToken(
                process.as_raw_handle(),
                TOKEN_DUPLICATE | TOKEN_QUERY,
                &mut raw,
            ));
            check(TerminateProcess(process.as_raw_handle(), 0)).map_err(|e| e.to_string())?;
            opened.map_err(|e| format!("opening replay identity: {e}"))?;
            let token = OwnedHandle::from_raw_handle(raw);
            check(ImpersonateLoggedOnUser(token.as_raw_handle()))
                .map_err(|e| format!("assuming replay identity: {e}"))?;
        }
        struct Revert;
        impl Drop for Revert {
            fn drop(&mut self) {
                // SAFETY: always restore the calling thread, including unwind.
                if unsafe { RevertToSelf() } == 0 {
                    std::process::abort();
                }
            }
        }
        let _revert = Revert;
        crate::replay::hold::PortHold::take()
    }

    /// The stdio launcher creates the actual child with security capabilities.
    pub fn command(&self, program: &Path) -> Command {
        let mut cmd = Command::new(&self.container.launcher);
        cmd.arg("--appcontainer").arg(&self.container.name);
        // The broker needs the Windows and package roots to load the
        // registered profile even when the caller uses env_clear().
        for key in ["SystemRoot", "USERPROFILE", "LOCALAPPDATA"] {
            cmd.arg(std::env::var_os(key).unwrap_or_default());
        }
        cmd.arg(program).current_dir(&self.root);
        cmd
    }

    /// Prove process creation and the actual child token before seeding.
    pub fn verify(&self) -> Result<(), String> {
        if self.root != self.container.root {
            return Err("run folder differs from the granted folder; refusing".into());
        }
        let out = self
            .command(&self.container.launcher)
            .arg("--verify-container")
            .args(&self.protected)
            .env_clear()
            .output()
            .map_err(|e| format!("AppContainer: {e}; refusing"))?;
        if !out.status.success() {
            return Err(format!(
                "AppContainer {}: {}; refusing",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        Ok(())
    }
}

/// Encode a CRT argument, doubling trailing backslashes before a quote.
fn quote(arg: &str) -> String {
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in arg.chars() {
        if c == '\\' {
            slashes += 1;
            continue;
        }
        out.extend(std::iter::repeat_n(
            '\\',
            if c == '"' { 2 * slashes + 1 } else { slashes },
        ));
        slashes = 0;
        out.push(c);
    }
    out.extend(std::iter::repeat_n('\\', 2 * slashes));
    out.push('"');
    out
}

/// Create a process with an empty capabilities list. Never run the program
/// before Windows has applied its package identity and network isolation.
fn start(sid: &Sid, args: &[String], environment: Option<&[u16]>) -> io::Result<OwnedHandle> {
    let suspended = environment.is_none();
    let program = wide(args[0].as_ref());
    let mut line = wide(
        args.iter()
            .map(|s| quote(s))
            .collect::<Vec<_>>()
            .join(" ")
            .as_ref(),
    );
    let caps = SECURITY_CAPABILITIES {
        AppContainerSid: sid.0,
        ..Default::default()
    };
    let mut si = STARTUPINFOEXW::default();
    si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    let mut info = PROCESS_INFORMATION::default();
    let mut size = 0;
    let count = if suspended { 1 } else { 2 };
    // SAFETY: the attribute list, referenced values and writable command
    // line live through CreateProcessW; the resulting handles are owned.
    unsafe {
        InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size);
        let mut buffer = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list = buffer.as_mut_ptr().cast();
        check(InitializeProcThreadAttributeList(list, count, 0, &mut size))?;
        si.lpAttributeList = list;
        let result = (|| {
            check(UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                (&caps as *const SECURITY_CAPABILITIES).cast(),
                size_of_val(&caps),
                null_mut(),
                null(),
            ))?;
            let handles = [
                GetStdHandle(STD_INPUT_HANDLE),
                GetStdHandle(STD_OUTPUT_HANDLE),
                GetStdHandle(STD_ERROR_HANDLE),
            ];
            if !suspended {
                for h in handles {
                    check(SetHandleInformation(
                        h,
                        HANDLE_FLAG_INHERIT,
                        HANDLE_FLAG_INHERIT,
                    ))?;
                }
                si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
                [
                    si.StartupInfo.hStdInput,
                    si.StartupInfo.hStdOutput,
                    si.StartupInfo.hStdError,
                ] = handles;
                check(UpdateProcThreadAttribute(
                    list,
                    0,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                    handles.as_ptr().cast(),
                    size_of_val(&handles),
                    null_mut(),
                    null(),
                ))?;
            }
            let flags = EXTENDED_STARTUPINFO_PRESENT
                | CREATE_NO_WINDOW
                | if suspended {
                    CREATE_SUSPENDED
                } else {
                    CREATE_UNICODE_ENVIRONMENT
                };
            let block = environment.map_or(null(), |env| env.as_ptr().cast());
            check(CreateProcessW(
                program.as_ptr(),
                line.as_mut_ptr(),
                null(),
                null(),
                (!suspended) as i32,
                flags,
                block,
                null(),
                &si.StartupInfo,
                &mut info,
            ))
        })();
        DeleteProcThreadAttributeList(list);
        result?;
        CloseHandle(info.hThread);
        Ok(OwnedHandle::from_raw_handle(info.hProcess))
    }
}

/// Private launcher entry point. Forward the confined process's exit status.
pub fn launch(args: &[String]) -> io::Result<i32> {
    if args.len() < 5 {
        return Err(io::Error::other("missing container or executable"));
    }
    // Snapshot only the runner's clean environment. The launcher's real
    // profile roots needed by CreateProcessW must not reach the child.
    let home = std::env::var_os("HOME").unwrap_or(std::env::current_dir()?.into_os_string());
    let tmp = std::env::var_os("TMPDIR").unwrap_or_else(|| home.clone());
    // SAFETY: single-threaded launcher, not the runner.
    unsafe {
        std::env::set_var("SystemRoot", &args[1]);
        for key in ["USERPROFILE", "LOCALAPPDATA", "APPDATA"] {
            std::env::set_var(key, &home);
        }
        for key in ["TEMP", "TMP"] {
            std::env::set_var(key, &tmp);
        }
    }
    let mut block = Vec::new();
    for (mut key, value) in std::env::vars_os() {
        key.push("=");
        key.push(value);
        block.extend(wide(&key));
    }
    block.push(0);
    unsafe {
        std::env::set_var("USERPROFILE", &args[2]);
        std::env::set_var("LOCALAPPDATA", &args[3]);
    }
    let process = start(&Sid::new(&args[0])?, &args[4..], Some(&block))?;
    let mut code = 0;
    // SAFETY: the process handle is live through wait and status query.
    unsafe {
        if WaitForSingleObject(process.as_raw_handle(), INFINITE) != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        check(GetExitCodeProcess(process.as_raw_handle(), &mut code))?;
    }
    Ok(code as i32)
}

/// Check the token and require access denied on protected roots, including
/// custom roots whose existing Windows permissions the runner cannot assume.
pub fn inside(protected: &[String]) -> io::Result<bool> {
    use std::os::windows::fs::OpenOptionsExt;
    let mut raw = null_mut();
    let mut yes = 0u32;
    let mut len = 0;
    // SAFETY: a checked process token and a DWORD-sized output buffer.
    unsafe {
        check(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw))?;
        let token = OwnedHandle::from_raw_handle(raw);
        check(GetTokenInformation(
            token.as_raw_handle(),
            TokenIsAppContainer,
            (&mut yes as *mut u32).cast(),
            4,
            &mut len,
        ))?;
    }
    for path in protected {
        match std::fs::OpenOptions::new()
            .access_mode(FILE_READ_DATA)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
        {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {}
            Err(e) => return Err(e),
            Ok(_) => return Err(io::Error::other("protected root is readable")),
        }
    }
    Ok(yes != 0)
}
