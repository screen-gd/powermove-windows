//! Mandatory integrity control, not a per-path ACL on the shipping app.
//! The primary token runs at Low. Windows denies writes up to normal
//! (Medium or higher) local files, including new saves beside a project.
//! This also restricts unrelated exports. It does not revoke open handles,
//! sandbox reads or protect files deliberately labelled Low by another app.
//! Only Preview gets an inheritable Low label; never change production ACLs.
use super::{GUARDED, Guard, LOCKS, OWN, RECORD, record, remove};
use anyhow::{Context, Result, ensure};
use std::{
    fs, io,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Security::{
        Authorization::{SE_FILE_OBJECT, SetSecurityInfo},
        *,
    },
    Storage::FileSystem::*,
    System::{
        SystemServices::{SE_GROUP_INTEGRITY, SYSTEM_MANDATORY_LABEL_NO_WRITE_UP},
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

/// Convert a Win32 BOOL before another call can change its error.
fn checked(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// A pre-existing Preview must not cause labels to propagate through links.
fn check_tree(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "linked Preview path: {}",
        path.display()
    );
    if meta.is_dir() {
        for item in fs::read_dir(path)? {
            check_tree(&item?.path())?;
        }
    } else {
        let file = fs::File::open(path)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: a live file and a writable output record.
        checked(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) })?;
        ensure!(
            info.nNumberOfLinks == 1,
            "hard-linked Preview file: {}",
            path.display()
        );
    }
    Ok(())
}

/// Label the isolated folder with an inheritable no-write-up ACE.
fn label(path: &Path, sid: PSID) -> Result<()> {
    check_tree(path)?;
    let dir = fs::OpenOptions::new()
        .access_mode(WRITE_OWNER | READ_CONTROL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut storage = [0u32; 32];
    let acl = storage.as_mut_ptr().cast();
    // SAFETY: aligned ACL storage with room for one mandatory ACE and SID;
    // the handle and SID stay alive for the synchronous calls.
    unsafe {
        checked(InitializeAcl(
            acl,
            size_of_val(&storage) as u32,
            ACL_REVISION,
        ))?;
        checked(AddMandatoryAce(
            acl,
            ACL_REVISION,
            OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE,
            SYSTEM_MANDATORY_LABEL_NO_WRITE_UP,
            sid,
        ))?;
        let status = SetSecurityInfo(
            dir.as_raw_handle(),
            SE_FILE_OBJECT,
            LABEL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            null_mut(),
            acl,
        );
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32).into());
        }
    }
    Ok(())
}

/// Check the actual token. An environment marker alone is never evidence.
fn low(token: &OwnedHandle, sid: PSID) -> Result<bool> {
    let mut buf = [0usize; 16];
    let mut len = 0;
    // SAFETY: pointer-aligned space for TOKEN_MANDATORY_LABEL and its SID.
    unsafe {
        checked(GetTokenInformation(
            token.as_raw_handle(),
            TokenIntegrityLevel,
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as u32,
            &mut len,
        ))?;
        let label = &*buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
        Ok(EqualSid(label.Label.Sid, sid) != 0)
    }
}

/// Ask for add-file/write-data without creating or changing anything.
fn writable(path: &Path) -> io::Result<bool> {
    match fs::OpenOptions::new()
        .access_mode(FILE_WRITE_DATA)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
    {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Ok(false),
        Err(e) => Err(e),
    }
}

/// A missing file is protected only if its nearest existing parent also
/// refuses creation. Never treat a lookup error as proof of protection.
fn require_protected(path: &Path) -> Result<()> {
    for existing in path.ancestors() {
        if existing.try_exists()? {
            ensure!(
                !writable(existing)?,
                "protected location allows low-integrity writes: {}",
                existing.display()
            );
            return Ok(());
        }
    }
    anyhow::bail!("unresolved protected path: {}", path.display())
}

/// Guard the process before copying or opening the library.
pub(super) fn apply(guard: &Guard) -> Result<()> {
    let own = crate::disk::resolved(&guard.preview)?;
    ensure!(
        own.parent().is_some(),
        "Preview needs a dedicated profile folder"
    );
    for ancestor in guard.preview.ancestors() {
        if let Ok(meta) = fs::symlink_metadata(ancestor) {
            ensure!(
                meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                "linked Preview location"
            );
        }
    }
    let protected = guard
        .folders
        .iter()
        .chain(&guard.projects)
        .map(|p| crate::disk::resolved(p))
        .collect::<Result<Vec<_>>>()?;
    let key = |p: &Path| p.to_string_lossy().to_uppercase();
    for path in &protected {
        ensure!(
            !Path::new(&key(&own)).starts_with(key(path))
                && !Path::new(&key(path)).starts_with(key(&own)),
            "overlapping Preview profile"
        );
    }
    let mut raw = null_mut();
    let mut storage = [0u32; 17];
    let mut size = size_of_val(&storage) as u32;
    let sid = storage.as_mut_ptr().cast();
    // SAFETY: the SID fits SECURITY_MAX_SID_SIZE and the checked token
    // handle is owned by this scope. No impersonation or thread-local token.
    let token = unsafe {
        checked(CreateWellKnownSid(
            WinLowLabelSid,
            null_mut(),
            sid,
            &mut size,
        ))?;
        checked(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw))
            .context("querying process token")?;
        OwnedHandle::from_raw_handle(raw)
    };
    if !low(&token, sid)? {
        // The token object remains Medium after the drop. Reapplying only
        // needs query access, not permission to change it again.
        let adjust = unsafe {
            checked(OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_ADJUST_DEFAULT,
                &mut raw,
            ))?;
            OwnedHandle::from_raw_handle(raw)
        };
        fs::create_dir_all(&own)?;
        ensure!(
            fs::read_dir(&own)?.next().is_none()
                || record(&own).is_some()
                || own.join(".preview-storage").is_file(),
            "refusing to relabel a non-Preview directory"
        );
        label(&own, sid).context("labelling Preview storage")?;
        let level = TOKEN_MANDATORY_LABEL {
            Label: SID_AND_ATTRIBUTES {
                Sid: sid,
                Attributes: SE_GROUP_INTEGRITY as u32,
            },
        };
        // SAFETY: the primary token, level and backing SID are live.
        checked(unsafe {
            SetTokenInformation(
                adjust.as_raw_handle(),
                TokenIntegrityLevel,
                (&level as *const TOKEN_MANDATORY_LABEL).cast(),
                size_of_val(&level) as u32 + size,
            )
        })?;
    }
    ensure!(
        low(&token, sid)? && writable(&own)?,
        "Preview storage is not writable at Low integrity"
    );
    for path in &protected {
        require_protected(path)?;
    }
    // New saves and record locks live beside each original, not under it.
    for project in &protected[guard.folders.len()..] {
        require_protected(project.parent().context("project has no parent")?)?;
        require_protected(&project.with_extension("pmvlock"))?;
        require_protected(&project.with_extension("pmvlock.owner"))?;
    }
    if !own.join(".preview-storage").exists() {
        fs::File::create_new(own.join(".preview-storage"))?;
    }
    // SAFETY: called at startup. On Windows environment writes are synchronized.
    unsafe { std::env::set_var(GUARDED, "1") };
    Ok(())
}

/// Windows cannot move the store directory while the copy holds its
/// library lock. Move the entries around that lock instead, leaving both
/// the stable carrier and its ownership record in place.
fn movable(root: &Path, staging: &Path, pinned_store: bool) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        if entry.path() == staging
            || name == ".preview-storage"
            || OWN.contains(&name.to_string_lossy().as_ref())
            || (root == staging && name == RECORD)
        {
            continue;
        }
        if pinned_store && name == "store" {
            for child in fs::read_dir(entry.path())? {
                let child = child?.file_name();
                if !LOCKS.contains(&child.to_string_lossy().as_ref()) {
                    paths.push(Path::new("store").join(child));
                }
            }
        } else {
            paths.push(name.into());
        }
    }
    Ok(paths)
}

/// Keep Preview's own state in place. Retain the previous library until
/// the new one is installed, with the completion marker published last.
pub(super) fn publish(target: &Path, staging: &Path) -> Result<()> {
    let old = target.join(".preview-replaced");
    ensure!(
        !old.exists(),
        "an interrupted Preview copy remains at {}",
        old.display()
    );
    ensure!(
        !staging.join(".preview-replaced").exists()
            && !staging.join(".preview-storage").exists()
            && !staging.join(staging.file_name().unwrap()).exists(),
        "reserved path in source profile"
    );
    let pinned_store = target.join("store/library.lock").is_file();
    let previous = movable(target, staging, pinned_store)?;
    let incoming = movable(staging, staging, pinned_store)?;
    if pinned_store {
        fs::create_dir_all(old.join("store"))?;
    } else {
        fs::create_dir(&old)?;
    }
    let mut moved = vec![];
    let swap = (|| -> Result<()> {
        for (from, to, paths) in [(target, old.as_path(), previous), (staging, target, incoming)] {
            for path in paths {
                let (src, dst) = (from.join(&path), to.join(&path));
                fs::rename(&src, &dst).with_context(|| format!("moving {}", path.display()))?;
                moved.push((src, dst));
            }
        }
        fs::rename(staging.join(RECORD), target.join(RECORD))?;
        Ok(())
    })();
    if let Err(error) = swap {
        for (from, to) in moved.into_iter().rev() {
            fs::rename(to, from).context("restoring Preview's previous library")?;
        }
        if pinned_store {
            fs::remove_dir(old.join("store"))?;
        }
        fs::remove_dir(old)?;
        return Err(error);
    }
    if pinned_store && staging.join("store").is_dir() {
        fs::remove_dir(staging.join("store"))?;
    }
    fs::remove_dir(staging)?;
    remove(&old)?;
    Ok(())
}
