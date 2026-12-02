fn main() {
    // The commit telemetry reports as `build`: the release build sets it;
    // development builds read "dev".
    println!("cargo:rerun-if-env-changed=PM_BUILD_COMMIT");
    let commit = std::env::var("PM_BUILD_COMMIT").unwrap_or_else(|_| "dev".into());
    println!("cargo:rustc-env=PM_BUILD_COMMIT={commit}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg=-mmacosx-version-min=14.0");
        println!("cargo:rustc-link-arg=-Wl,-rpath,@executable_path/../Frameworks");
        // Link arguments on pm-studio itself do not propagate through every
        // intermediate Rust crate to this executable. Keep an explicit dev
        // OIDN install discoverable; packaging relocates it to Frameworks.
        println!("cargo:rerun-if-env-changed=OIDN_DIR");
        if let Some(dir) = std::env::var_os("OIDN_DIR") {
            println!(
                "cargo:rustc-link-arg=-Wl,-rpath,{}",
                std::path::PathBuf::from(dir).join("lib").display()
            );
        }
        println!("cargo:rerun-if-env-changed=PM_FFMPEG_DIR");
        if let Some(dir) = std::env::var_os("PM_FFMPEG_DIR") {
            println!(
                "cargo:rustc-link-arg=-Wl,-rpath,{}",
                std::path::PathBuf::from(dir).join("lib").display()
            );
        }
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // Match the macOS main thread's 8 MB stack: link.exe reserves 1 MB
        // by default, and the deeper recursive paths (document open, view
        // trees) overflowed it.
        println!("cargo:rustc-link-arg=/STACK:8388608");
        // Embed the icon, version block and manifest at link time.
        println!("cargo:rerun-if-changed=../../packaging/windows/powermove.rc");
        let version = |k: &str| {
            std::env::var(format!("CARGO_PKG_VERSION_{k}")).unwrap_or_else(|_| "0".into())
        };
        let macros = [
            format!("PM_VERSION_MAJOR={}", version("MAJOR")),
            format!("PM_VERSION_MINOR={}", version("MINOR")),
            format!("PM_VERSION_PATCH={}", version("PATCH")),
        ];
        embed_resource::compile(
            "../../packaging/windows/powermove.rc",
            embed_resource::ParamsMacros(macros.iter()),
        )
        .manifest_required()
        .expect("embed powermove.rc");
    }
}
