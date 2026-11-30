//! Four-character codes, as `cf.rs` writes them, for platforms without the
//! Apple frameworks.

pub fn fourcc(v: u32) -> String {
    let b = v.to_be_bytes();
    if b.iter().all(|c| c.is_ascii_graphic() || *c == b' ') {
        String::from_utf8_lossy(&b).into_owned()
    } else {
        format!("0x{v:08x}")
    }
}

pub const fn fcc(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}
