//! Builds the vendored libfx core (apps/native/vendor/fx) with the pinned Zig
//! and links it statically. Never downloads anything: the pinned Zig is
//! installed by the scripts in vendor/fx. Without it (or on a target the core
//! is not built for) the crate compiles a Rust stub (`src/sys.rs`; there is
//! no C stub library) whose every call returns `Unavailable`, with one cargo
//! warning, so the workspace still builds.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Builds the real core for supported targets when the pinned Zig is installed.
fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let vendor = manifest.join("../../vendor/fx");
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    println!("cargo::rustc-check-cfg=cfg(aero_core, values(\"unavailable\"))");
    println!("cargo::rerun-if-env-changed=PM_ZIG_HOME");
    for path in [
        "src",
        "include",
        "test-support",
        "build.zig",
        "build.zig.zon",
        "toolchain.toml",
    ] {
        println!("cargo::rerun-if-changed={}", vendor.join(path).display());
    }

    let target = env::var("TARGET").unwrap_or_default();
    let (zig_platform, zig_target, zig_exe, archive, fake_server, installer) = match target.as_str()
    {
        "aarch64-apple-darwin" => (
            "aarch64-macos",
            "aarch64-macos.13.0",
            "zig",
            "libfx_core.a",
            "fake-inference-server",
            "install-zig.sh",
        ),
        "x86_64-pc-windows-msvc" => (
            "x86_64-windows",
            "x86_64-windows-msvc",
            "zig.exe",
            "fx_core.lib",
            "fake-inference-server.exe",
            "install-zig.ps1",
        ),
        _ => return stub(&format!("the libfx core is not built for {target}")),
    };
    let version = match pinned_version(&vendor.join("toolchain.toml")) {
        Some(version) => version,
        None => panic!("vendor/fx/toolchain.toml has no [zig] version"),
    };
    let zig_relative = PathBuf::from(format!("zig-{zig_platform}-{version}")).join(zig_exe);
    let zig_homes = zig_homes();
    let Some(zig_home) = zig_homes
        .iter()
        .find(|home| home.join(&zig_relative).is_file())
    else {
        // The archive preserves the executable's mtime; also track the
        // directories so a later install rebuilds the real core.
        for home in &zig_homes {
            println!("cargo::rerun-if-changed={}", home.display());
        }
        return stub(&format!(
            "the pinned Zig {version} was not found (run apps/native/vendor/fx/{installer})"
        ));
    };
    let zig = zig_home.join(zig_relative);
    println!("cargo::rerun-if-changed={}", zig.display());
    match Command::new(&zig).arg("version").output() {
        Ok(output)
            if output.status.success()
                && String::from_utf8_lossy(&output.stdout).trim() == version => {}
        Ok(output) => {
            return stub(&format!(
                "{} is Zig {}, not the pinned {version}",
                zig.display(),
                String::from_utf8_lossy(&output.stdout).trim()
            ));
        }
        Err(error) => {
            return stub(&format!(
                "could not run {} ({error}; run apps/native/vendor/fx/{installer})",
                zig.display()
            ));
        }
    }

    // Local cache and install prefix inside OUT_DIR, so build folders never
    // share artifacts; the global cache (package fetches, the standard
    // library's compiled C) lives with the pinned toolchain.
    let prefix = out.join("zig-out");
    let status = Command::new(&zig)
        .current_dir(&vendor)
        .env("ZIG_GLOBAL_CACHE_DIR", zig_home.join("zig-cache"))
        .args(["build", "capi", "fake-server"])
        .arg(format!("-Dtarget={zig_target}"))
        .arg("--cache-dir")
        .arg(out.join("zig-cache"))
        .arg("--prefix")
        .arg(&prefix)
        .arg("--summary")
        .arg("none")
        .status()
        .unwrap_or_else(|error| panic!("could not run {}: {error}", zig.display()));
    if !status.success() {
        panic!("zig build of the libfx core failed ({status})");
    }
    let lib = prefix.join("lib");
    if !lib.join(archive).exists() {
        panic!("zig build did not produce {}", lib.join(archive).display());
    }
    println!("cargo::rustc-link-search=native={}", lib.display());
    println!("cargo::rustc-link-lib=static=fx_core");
    if target == "x86_64-pc-windows-msvc" {
        // Zig's TLS client uses the Windows certificate store.
        println!("cargo::rustc-link-lib=crypt32");
    }
    println!(
        "cargo::rustc-env=PM_AERO_FAKE_SERVER={}",
        prefix.join("bin").join(fake_server).display()
    );
    println!(
        "cargo::metadata=include={}",
        vendor.join("include").display()
    );
}

/// Finds Zig for the build script's host, using platform defaults on Windows.
fn zig_homes() -> Vec<PathBuf> {
    let mut homes = Vec::new();
    if let Some(home) = env::var_os("PM_ZIG_HOME").filter(|home| !home.is_empty()) {
        homes.push(PathBuf::from(home));
        if !cfg!(windows) {
            return homes;
        }
    }
    if cfg!(windows) {
        for (var, suffix) in [
            ("LOCALAPPDATA", "powermove/zig"),
            ("USERPROFILE", ".cache/powermove/zig"),
        ] {
            println!("cargo::rerun-if-env-changed={var}");
            if let Some(home) = env::var_os(var).filter(|home| !home.is_empty()) {
                homes.push(PathBuf::from(home).join(suffix));
            }
        }
    }
    println!("cargo::rerun-if-env-changed=HOME");
    if let Some(home) = env::var_os("HOME").filter(|home| !home.is_empty()) {
        homes.push(PathBuf::from(home).join(".cache/powermove/zig"));
    }
    homes
}

/// Reports a missing core, or fails the build when the core is required.
fn stub(reason: &str) {
    // A build that must carry the core (the owner's trial Sandbox: pm-native-app's
    // `aero-trial` feature turns on `require-core`) fails here instead of shipping
    // the stub: a trial build once went out without the core.
    if env::var_os("CARGO_FEATURE_REQUIRE_CORE").is_some() {
        panic!(
            "pm-aero-core: this build requires the libfx core, but it would be the stub ({reason})."
        );
    }
    println!(
        "cargo::warning=pm-aero-core: built without the libfx core ({reason}); every call returns Unavailable"
    );
    println!("cargo::rustc-cfg=aero_core=\"unavailable\"");
    println!("cargo::rustc-env=PM_AERO_FAKE_SERVER=");
}

/// `[zig] version = "…"` from toolchain.toml.
fn pinned_version(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let mut in_zig = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_zig = line == "[zig]";
            continue;
        }
        if !in_zig {
            continue;
        }
        if let Some(rest) = line.strip_prefix("version") {
            let value = rest
                .trim_start()
                .strip_prefix('=')?
                .trim()
                .trim_matches('"');
            return Some(value.to_string());
        }
    }
    None
}
