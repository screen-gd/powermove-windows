//! Apple framework bindings (CoreFoundation, CoreMedia, CoreVideo,
//! VideoToolbox, ImageIO, CoreGraphics).

#[cfg(target_os = "macos")]
pub mod cf;
/// Off macOS only the four-character-code helpers exist.
#[cfg(not(target_os = "macos"))]
#[path = "fourcc.rs"]
pub mod cf;
