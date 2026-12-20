# Dot-source this file to use the pinned toolchain on Windows: `. engine/env.ps1`
# The Windows counterpart of engine/env.sh.
$env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')
$env:Path = "$env:USERPROFILE\.cargo\bin;C:\Program Files\LLVM\bin;$env:LOCALAPPDATA\bin\NASM;$env:Path"
# bindgen loads libclang from LLVM.
if (-not $env:LIBCLANG_PATH) { $env:LIBCLANG_PATH = 'C:\Program Files\LLVM\bin' }
# Keep the machine responsive and target/ small.
if (-not $env:CARGO_BUILD_JOBS) { $env:CARGO_BUILD_JOBS = '8' }
$env:CARGO_INCREMENTAL = '0'
$env:CARGO_PROFILE_DEV_DEBUG = 'line-tables-only'
# Powermove's caches, the Windows counterpart of ~/Library/Caches/powermove-engine.
if (-not $env:PM_ENGINE_CACHE) { $env:PM_ENGINE_CACHE = "$env:LOCALAPPDATA\powermove-engine" }
# Verify the pinned upstream rusty_v8 x64 archive unless the caller supplies
# its own archive or pin. The digest is GitHub's SHA-256 for
# rusty_v8_release_x86_64-pc-windows-msvc.lib.gz at v152.2.0.
if (-not $env:RUSTY_V8_ARCHIVE -and -not $env:RUSTY_V8_ARCHIVE_SHA256) {
  $env:RUSTY_V8_ARCHIVE_SHA256 = '0b17ca072bae37dd4ff00e6014d2b413becb031c9342ee11cb8226a5881f62b2'
}
# Our LGPL FFmpeg build (engine/third_party/ffmpeg/build-windows.sh).
if (-not $env:PM_FFMPEG_DIR) { $env:PM_FFMPEG_DIR = "$env:PM_ENGINE_CACHE\ffmpeg\out" }
# The FFmpeg DLLs load from its bin folder at run time.
$env:Path = "$env:PM_FFMPEG_DIR\bin;$env:Path"
# The DirectX Shader Compiler wgpu's Direct3D 12 backend loads (engine/third_party/dxc/fetch-windows.ps1).
$env:Path = "$env:PM_ENGINE_CACHE\dxc;$env:Path"
