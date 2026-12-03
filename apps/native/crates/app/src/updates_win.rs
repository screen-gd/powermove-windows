//! Windows: update checks (Sparkle) and the What's-New sheet are macOS-only.
//! Version reporting is real; checks and presentation log `pending`.
use crate::platform::Native;
use gpui::App;
use std::path::PathBuf;

pub const RELEASES_PAGE: &str = "https://github.com/iterative-computer/powermove/releases";
pub const PRODUCTION_ID: &str = "com.zellzoi.powermove";

/// The running build's version; on macOS this reads the bundle's
/// CFBundleShortVersionString, here the crate version baked at build time.
pub fn current_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}
/// Post-launch update check and What's-New presentation. Windows ships no
/// updater yet: no check runs, and the menu hides "Check for Updates…".
pub fn after_launch(_profile: PathBuf, _window: Native, _cx: &mut App) {}
/// "Check for Updates..." — no Windows updater; unreachable (menu hides it).
pub fn check_now(_profile: PathBuf, _window: Native, _cx: &mut App) {}
/// "What's New" on demand: the local release fixture if present, or the
/// built-in Powermove 2.0 notes — the same card the Mac sheet draws.
pub fn show_whats_new(profile: PathBuf, _window: Native, cx: &mut App) {
    /// The development fixture (`<profile>/update-feed.json`), as the Mac's.
    let fixture = |profile: &std::path::Path| {
        let path = profile.join("update-feed.json");
        (cfg!(debug_assertions) && path.is_file()).then_some(path)
    };
    let source = fixture(&profile);
    let current = current_version();
    let work = cx.background_executor().spawn(async move {
        source
            .as_deref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .map(|feed| {
                feed["releases"]
                    .as_array()
                    .map(|rs| {
                        rs.iter()
                            .filter_map(|r| {
                                Some(pm_services::surface_backing::maintenance::Release {
                                    version: r["tag_name"].as_str()?.to_owned(),
                                    draft: r["draft"].as_bool().unwrap_or(false),
                                    prerelease: r["prerelease"].as_bool().unwrap_or(false),
                                    metadata: r.clone(),
                                })
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            })
            .unwrap_or_default()
    });
    cx.spawn(async move |cx| {
        let releases = work.await;
        cx.update(|_| {
            let t = pm_shell::tokens();
            let content = if releases.is_empty() {
                crate::whats_new::WhatsNewContent::v2_default(&current, RELEASES_PAGE)
            } else {
                crate::whats_new::WhatsNewContent::from_releases(
                    &releases,
                    &current,
                    RELEASES_PAGE,
                )
            };
            crate::whats_new_win::present(content, &t);
        });
    })
    .detach();
}
