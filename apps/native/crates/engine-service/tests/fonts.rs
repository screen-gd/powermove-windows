#[cfg(target_os = "macos")]
include!("macos/fonts.rs");

#[cfg(not(target_os = "macos"))]
fn main() {}
