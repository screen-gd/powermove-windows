//! User-home and application-data path resolution for the native app.
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

fn present(value: Option<OsString>) -> Option<OsString> {
    value.filter(|value| !value.is_empty())
}

fn user_home_from(env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        present(env("USERPROFILE"))
            .or_else(|| present(env("HOME")))
            .or_else(|| {
                let mut combined = present(env("HOMEDRIVE"))?;
                combined.push(present(env("HOMEPATH"))?);
                Some(combined)
            })
            .map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        present(env("HOME")).map(PathBuf::from)
    }
}

fn application_support_from(env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        present(env("APPDATA"))
            .or_else(|| present(env("LOCALAPPDATA")))
            .map(PathBuf::from)
            .or_else(|| user_home_from(env).map(|home| application_support_for_home(&home)))
    }
    #[cfg(not(windows))]
    {
        user_home_from(env).map(|home| application_support_for_home(&home))
    }
}

/// The signed-in user's home folder. Windows uses `USERPROFILE`, then the
/// `HOME` a development shell may set, then `HOMEDRIVE` and `HOMEPATH`.
pub fn user_home() -> Option<PathBuf> {
    user_home_from(&|name| std::env::var_os(name))
}

/// The platform's per-user application-data folder. Windows uses roaming
/// application data first, matching Electron's `userData` folder.
pub fn application_support() -> Option<PathBuf> {
    application_support_from(&|name| std::env::var_os(name))
}

/// The conventional application-data folder under `home`, with no environment
/// lookup. Callers resolving the real user use [`application_support`].
pub fn application_support_for_home(home: &Path) -> PathBuf {
    #[cfg(windows)]
    return home.join("AppData/Roaming");
    #[cfg(not(windows))]
    home.join("Library/Application Support")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup<'a>(values: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |name| {
            values
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_home_prefers_userprofile_then_home_then_drive_path() {
        let env = lookup(&[
            ("USERPROFILE", r"C:\Users\Ana"),
            ("HOME", r"D:\msys\home\ana"),
        ]);
        assert_eq!(user_home_from(&env), Some(PathBuf::from(r"C:\Users\Ana")));

        let env = lookup(&[("HOME", r"D:\msys\home\ana")]);
        assert_eq!(
            user_home_from(&env),
            Some(PathBuf::from(r"D:\msys\home\ana"))
        );

        let env = lookup(&[("HOMEDRIVE", "C:"), ("HOMEPATH", r"\Users\Ana")]);
        assert_eq!(user_home_from(&env), Some(PathBuf::from(r"C:\Users\Ana")));

        let env = lookup(&[("USERPROFILE", ""), ("HOME", "")]);
        assert_eq!(user_home_from(&env), None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_application_support_prefers_roaming_then_local_then_home() {
        let env = lookup(&[
            ("APPDATA", r"C:\Users\Ana\AppData\Roaming"),
            ("LOCALAPPDATA", r"C:\Users\Ana\AppData\Local"),
            ("USERPROFILE", r"C:\Users\Ana"),
        ]);
        assert_eq!(
            application_support_from(&env),
            Some(PathBuf::from(r"C:\Users\Ana\AppData\Roaming"))
        );

        let env = lookup(&[
            ("LOCALAPPDATA", r"C:\Users\Ana\AppData\Local"),
            ("USERPROFILE", r"C:\Users\Ana"),
        ]);
        assert_eq!(
            application_support_from(&env),
            Some(PathBuf::from(r"C:\Users\Ana\AppData\Local"))
        );

        let env = lookup(&[("USERPROFILE", r"C:\Users\Ana")]);
        assert_eq!(
            application_support_from(&env),
            Some(PathBuf::from(r"C:\Users\Ana\AppData\Roaming"))
        );

        let env = lookup(&[("HOME", r"D:\msys\home\ana")]);
        assert_eq!(
            application_support_from(&env),
            Some(PathBuf::from(r"D:\msys\home\ana\AppData\Roaming"))
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn unix_paths_keep_the_mac_layout() {
        let env = lookup(&[
            ("HOME", "/Users/ana"),
            ("USERPROFILE", r"C:\Users\Ana"),
            ("APPDATA", r"C:\Users\Ana\AppData\Roaming"),
        ]);
        assert_eq!(user_home_from(&env), Some(PathBuf::from("/Users/ana")));
        assert_eq!(
            application_support_from(&env),
            Some(PathBuf::from("/Users/ana/Library/Application Support"))
        );
    }
}
