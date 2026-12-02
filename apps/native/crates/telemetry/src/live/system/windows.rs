//! The Windows answers to `system`: the same facts `darwin` reads on the
//! Mac, from the Win32 and registry equivalents.

use std::os::windows::ffi::OsStrExt;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// A string value of `HKEY_LOCAL_MACHINE` (reads under the user need no key
/// handle of their own).
fn machine_value(key: &str, value: &str) -> Option<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    let key = wide(key);
    let value = wide(value);
    let mut len = 0u32;
    // SAFETY: a size query, then a read into a buffer of that size.
    unsafe {
        if RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut len,
        ) != ERROR_SUCCESS
            || len < 2
        {
            return None;
        }
        let mut buf = vec![0u16; (len as usize + 1) / 2];
        if RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut len,
        ) != ERROR_SUCCESS
        {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..end]).trim().to_owned();
        (!s.is_empty()).then_some(s)
    }
}

pub fn chip() -> String {
    machine_value(
        r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
        "ProcessorNameString",
    )
    .unwrap_or_else(|| "unknown".into())
}

pub fn ram_bytes() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: fills `status` for this machine.
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    if ok != 0 { status.ullTotalPhys } else { 0 }
}

/// The NT kernel's own version ("10.0"), from `RtlGetVersion` — `GetVersion`
/// lies about itself on an unmanifested process.
pub fn macos_version() -> String {
    #[repr(C)]
    struct OsVersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        service_pack: [u16; 128],
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut OsVersionInfo) -> i32;
    }
    let mut info: OsVersionInfo = unsafe { std::mem::zeroed() };
    info.size = size_of::<OsVersionInfo>() as u32;
    // SAFETY: fills `info`; its size field is set as the API requires.
    let ok = unsafe { RtlGetVersion(&mut info) };
    if ok == 0 {
        format!("{}.{}", info.major, info.minor)
    } else {
        "unknown".into()
    }
}

/// The language and region codes only (e.g. "en", "US").
pub fn locale() -> (String, String) {
    use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
    let mut buf = [0u16; 85];
    // SAFETY: a buffer of the stated length in characters.
    let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 1 {
        return (String::new(), String::new());
    }
    let name = String::from_utf16_lossy(&buf[..len as usize - 1]);
    let mut parts = name.split(['-', '_']);
    (
        parts.next().unwrap_or_default().to_owned(),
        parts.next().unwrap_or_default().to_owned(),
    )
}

/// This process's physical footprint (the task manager's memory column),
/// bytes.
pub fn footprint() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut info: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    info.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: fills `info` for this process.
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut info,
            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    };
    if ok != 0 { info.WorkingSetSize as u64 } else { 0 }
}

/// 0 nominal … 3 critical. Windows reports no thermal state to a desktop
/// process.
pub fn thermal_state() -> u8 {
    0
}

/// Running on battery power now.
pub fn on_battery() -> bool {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut status: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    // SAFETY: fills `status`; `ACLineStatus` 0 is battery, 255 unknown.
    unsafe { GetSystemPowerStatus(&mut status) != 0 && status.ACLineStatus == 0 }
}

fn filetime_secs(time: windows_sys::Win32::Foundation::FILETIME) -> f64 {
    let ticks = ((time.dwHighDateTime as u64) << 32) | time.dwLowDateTime as u64;
    // 100 ns ticks since 1601 → seconds since 1970.
    ticks as f64 / 10_000_000.0 - 11_644_473_600.0
}

/// When this process started (seconds since 1970).
pub fn process_start() -> Option<f64> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: the handle is this process's; the outputs are plain data.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    (ok != 0).then(|| filetime_secs(created))
}

/// When the computer last started (seconds since 1970).
pub fn boot_time() -> Option<f64> {
    use windows_sys::Win32::System::SystemInformation::GetTickCount64;
    let up = unsafe { GetTickCount64() } / 1000;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(now.checked_sub(up)? as f64)
}
