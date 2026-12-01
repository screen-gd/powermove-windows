#[cfg(target_os = "macos")]
include!("macos/switch2_preview.rs");

#[cfg(not(target_os = "macos"))]
fn main() {}
