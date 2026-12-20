/// Resolve the interpreter itself so child processes can start with a clean environment.
#[cfg(windows)]
pub fn executable() -> &'static std::path::Path {
    static PYTHON: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    PYTHON.get_or_init(|| {
        for (name, args) in [
            ("python", &[][..]),
            ("py", &["-3"][..]),
            ("python3", &[][..]),
        ] {
            let Ok(out) = std::process::Command::new(name)
                .args(args)
                .args([
                    "-c",
                    "import sys; assert sys.version_info.major == 3; print(sys.executable)",
                ])
                .output()
            else {
                continue;
            };
            let path = std::path::PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
            if out.status.success() && path.is_absolute() && path.is_file() {
                return path;
            }
        }
        panic!("Python 3 is required for native test fixtures");
    })
}

#[cfg(not(windows))]
pub fn executable() -> &'static std::path::Path {
    std::path::Path::new("python3")
}
