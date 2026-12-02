# Public repository safety

This repository is public. Never commit credentials, authentication/session
cookies or tokens, private keys, production database URLs, user data dumps,
private deployment reports, screenshots, or local operational notes.
Keep sensitive configuration outside Git; use Worker/GitHub secrets as appropriate.
Public API origins and public client/site keys are not authentication secrets.

Before every commit, inspect the staged file list and diff and run
`gitleaks git --pre-commit --staged --redact --ignore-gitleaks-allow`.
Set up the local hook with `git config core.hooksPath .githooks`.
Do not disable the hook or weaken secret scanning to make a check pass.
Historical `.gitleaksignore` entries are reviewed synthetic fixtures and
code false positives, scoped to exact commit fingerprints—not whole files.
If a real secret is exposed, stop propagating it and revoke/rotate it;
deleting the current file does not remove it from history.

Do not create a release tag, publish an app update, or dispatch the release
workflow without explicit user authorization. The secret-scan workflow is
security validation only and does not build or publish software.

## UI Geometry: Concentric Corner Radii

Keep corners concentric on closely nested surfaces using
`Outer R = Inner R + Padding`. Use `Radii::nested` or the corresponding
`pm-design` tokens so the inner radius follows
`Inner R = max(Outer R - Padding, min_radius)`.

## Windows port (in progress, branch `feat/windows-port`)

Toolchain: VS 2022 Build Tools (C++), rustup 1.96.1 MSVC, LLVM (libclang for
bindgen), NASM, CMake, Ninja, Python 3.12, MSYS2 at `C:\msys64`, gitleaks.
In PowerShell, `. engine/env.ps1` sets PATH, `LIBCLANG_PATH`, `PM_ENGINE_CACHE`
(`%LOCALAPPDATA%\powermove-engine`) and `PM_FFMPEG_DIR`.

- FFmpeg (once): `powershell -File engine/third_party/ffmpeg/build-windows.ps1`
  (MSYS2 UCRT64 + GCC, same pinned sources and LGPL flags; MSVC import libs).
  `PM_FFMPEG_RESUME=1` rebuilds only FFmpeg over a finished dependency prefix.
- pm-media's dav1d/OpenEXR/libjpeg-turbo build automatically from `build.rs`
  through `native/build-windows.sh` (MSVC).
- Engine checks: `cd engine; cargo check --workspace`; tests per crate, e.g.
  `cargo test -p pm-glsl`, `cargo test -p pm-text --lib`.
- Package: `powershell -File apps/native/scripts/package-windows.ps1` (needs FFmpeg,
  DXC and Inno Setup: `winget install --id JRSoftware.InnoSetup -e`) builds the dist
  profile, stages `dist/windows/Powermove/` and writes the per-user installer
  `dist/windows/Powermove-<version>-windows-x64-setup.exe`. Icons, `.rc` and `.iss`
  live in `apps/native/packaging/windows/`; `PM_WINDOWS_SIGN` is the signing hook.

Port rules: macOS code paths stay unchanged; Apple code is gated with
`#[cfg(target_os = "macos")]` and Windows gets an equivalent under
`#[cfg(windows)]` (DirectWrite for CoreText, WIC + Little CMS for ImageIO and
ColorSync, Direct3D 12 for Metal, FFmpeg software decode for VideoToolbox).
