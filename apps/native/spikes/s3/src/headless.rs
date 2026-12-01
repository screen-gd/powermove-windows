//! Same renderer/worker as the viewer, with no GPUI or WindowServer dependency.
#![allow(dead_code)]
#[cfg(target_os = "macos")]
mod color;
#[cfg(target_os = "macos")]
mod mailbox;
#[cfg(target_os = "macos")]
mod metrics;
#[cfg(target_os = "macos")]
mod policy;
#[cfg(target_os = "macos")]
mod render;
#[cfg(target_os = "macos")]
mod trace;
#[cfg(target_os = "macos")]
mod worker;
#[cfg(target_os = "macos")]
fn arg(name: &str) -> Option<String> {
    std::env::args().find_map(|a| a.strip_prefix(&format!("--{name}=")).map(str::to_owned))
}
#[cfg(target_os = "macos")]
fn flag(name: &str) -> bool {
    std::env::args().any(|a| a == format!("--{name}"))
}
#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    let doc = arg("document").ok_or_else(|| anyhow::anyhow!("--document required"))?;
    let seconds = arg("seconds").unwrap_or("60".into()).parse::<f64>()?;
    let hz = arg("hz").unwrap_or("120".into()).parse::<f64>()?;
    anyhow::ensure!(
        seconds > 0. && seconds <= 300. && hz > 0. && hz <= 240.,
        "invalid duration/rate"
    );
    worker::offscreen(
        pm_gpu::Gpu::new("S3 headless engine GPU")?,
        worker::Options {
            scene: render::Scene::load(&doc)?,
            pq: arg("pq").map(|p| render::Scene::pq(&p)).transpose()?,
            seconds,
            hz,
            verify: flag("verify"),
            measure_overlays: false,
            report: arg("report").unwrap_or("/tmp/s3b-headless.json".into()),
            mode: "offscreen".into(),
            legacy_sync: flag("legacy-sync"),
            synthetic_scrub: flag("synthetic-scrub"),
            cache: !flag("no-cache"),
        },
    )
}

/// A macOS spike (AppKit, Metal, WebKit or Seatbelt): elsewhere it only
/// says so.
#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("{} runs on macOS only", env!("CARGO_BIN_NAME"));
}
