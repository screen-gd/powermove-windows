//! Windows: stage capture is a macOS development tool; all modes refuse.

pub fn run(_out: std::path::PathBuf, _stills_only: bool, _reduced: bool) -> anyhow::Result<()> {
    anyhow::bail!("stage capture is macOS-only")
}
pub fn pacing(_out: &std::path::Path) -> anyhow::Result<()> {
    anyhow::bail!("stage capture is macOS-only")
}
pub fn offer_stills(_out: std::path::PathBuf) -> anyhow::Result<()> {
    anyhow::bail!("stage capture is macOS-only")
}
pub fn native_stills(_out: std::path::PathBuf) -> anyhow::Result<()> {
    anyhow::bail!("stage capture is macOS-only")
}
