//! Shared media test paths: the engine cache, the FFmpeg build and the
//! generated media corpus.

#![allow(dead_code)]

use std::path::PathBuf;

/// Powermove's engine cache: `~/Library/Caches/powermove-engine` on macOS,
/// `PM_ENGINE_CACHE` or `%LOCALAPPDATA%\powermove-engine` on Windows.
#[cfg(windows)]
pub fn engine_cache() -> PathBuf {
    std::env::var_os("PM_ENGINE_CACHE")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .map(|local| PathBuf::from(local).join("powermove-engine"))
        })
        .expect("PM_ENGINE_CACHE or LOCALAPPDATA")
}

/// Powermove's engine cache: `~/Library/Caches/powermove-engine` on macOS,
/// `PM_ENGINE_CACHE` or `%LOCALAPPDATA%\powermove-engine` on Windows.
#[cfg(not(windows))]
pub fn engine_cache() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").expect("HOME"))
        .join("Library/Caches/powermove-engine")
}

/// Powermove's LGPL FFmpeg build directory.
pub fn ffmpeg_dir() -> PathBuf {
    std::env::var_os("PM_FFMPEG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| engine_cache().join("ffmpeg").join("out"))
}

/// One command-line tool from Powermove's FFmpeg build, with the platform's
/// executable suffix.
pub fn ffmpeg_tool(name: &str) -> PathBuf {
    ffmpeg_dir()
        .join("bin")
        .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

/// The generated media corpus directory.
pub fn media_corpus() -> PathBuf {
    std::env::var_os("PM_MEDIA_CORPUS")
        .map(PathBuf::from)
        .unwrap_or_else(|| engine_cache().join("media-corpus"))
}
