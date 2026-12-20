#[cfg(target_os = "macos")]
include!("macos/switch2_screen_export.rs");

#[cfg(not(target_os = "macos"))]
fn main() {}
