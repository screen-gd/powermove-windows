//! Windows release update checks and What's New.
//!
//! Windows has no Sparkle updater, so a check reads the public GitHub release
//! objects and compares them with the same release rules `pm-services` uses.
//! A newer stable release is only offered in the browser; nothing downloads or
//! installs itself. Development, lane and profile launches use only the local
//! `<profile>/update-feed.json` fixture and never contact GitHub.
use crate::alert::{Alert, Button};
use crate::platform::Native;
use gpui::*;
use pm_services::{
    Result as ServiceResult, ServiceErrorCode,
    storage::ServiceStorage,
    surface_backing::maintenance::{
        Release, ReleaseClaim, ReleaseHost, WhatsNew, releases_between,
    },
};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Command;

const SEEN: &str = "app.whats-new.seen";
const FIXTURE: &str = "update-feed.json";
const RELEASES_API: &str =
    "https://api.github.com/repos/iterative-computer/powermove/releases?per_page=20";
pub const RELEASES_PAGE: &str = "https://github.com/iterative-computer/powermove/releases";
pub const PRODUCTION_ID: &str = "com.zellzoi.powermove";

/// The running build's version; on macOS this reads the bundle's
/// CFBundleShortVersionString, here the crate version baked at build time.
pub fn current_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// Windows checks releases through its browser handoff rather than Sparkle;
/// that updater surface is always available.
pub(crate) fn available(_cx: &App) -> bool {
    true
}

/// What the development fixture and GitHub's release API hold: release objects.
#[derive(Clone, Default, Deserialize)]
struct Feed {
    /// GitHub release objects (`tag_name`, `name`, `body`, `published_at`, …).
    #[serde(default)]
    releases: Vec<serde_json::Value>,
}
impl Feed {
    fn releases(&self) -> Vec<Release> {
        self.releases
            .iter()
            .filter_map(|r| {
                Some(Release {
                    version: r["tag_name"].as_str()?.to_owned(),
                    draft: r["draft"].as_bool().unwrap_or(false),
                    prerelease: r["prerelease"].as_bool().unwrap_or(false),
                    metadata: r.clone(),
                })
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CheckError {
    Offline,
    Failed,
}

/// The development fixture, when this is a development build or lane/profile
/// launch that has one. A shipping user launch never reads it.
fn fixture(profile: &Path) -> Option<PathBuf> {
    let path = profile.join(FIXTURE);
    ((cfg!(debug_assertions) || development_launch()) && path.is_file()).then_some(path)
}
/// A development, lane or profile launch: never a person's own app.
fn development_launch() -> bool {
    cfg!(debug_assertions)
        || std::env::args().any(|a| a == "--profile")
        || [
            "PM_NATIVE_PROFILE",
            "PM_NATIVE_REQUIRE_PROFILE",
            "PM_NATIVE_NO_ORIGINAL",
        ]
        .iter()
        .any(|name| std::env::var_os(name).is_some())
}
fn parse_feed(bytes: &[u8]) -> Result<Feed, CheckError> {
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| CheckError::Failed)?;
    if let Some(releases) = value.as_array() {
        return Ok(Feed {
            releases: releases.clone(),
        });
    }
    serde_json::from_value(value).map_err(|_| CheckError::Failed)
}
fn read_feed(path: &Path) -> Result<Vec<Release>, CheckError> {
    let bytes = std::fs::read(path).map_err(|_| CheckError::Failed)?;
    parse_feed(&bytes).map(|feed| feed.releases())
}
fn parse_github_releases(bytes: &[u8]) -> Result<Vec<Release>, CheckError> {
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| CheckError::Failed)?;
    if !value.is_array() {
        return Err(CheckError::Failed);
    }
    parse_feed(bytes).map(|feed| feed.releases())
}
/// GitHub's public release list through the system curl: no configuration,
/// no credentials, HTTPS only.
fn github_releases() -> Result<Vec<Release>, CheckError> {
    let agent = format!("User-Agent: Powermove/{}", current_version());
    let output = Command::new("curl")
        .args([
            "--disable",
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "10",
            "--max-time",
            "20",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
        ])
        .arg(agent)
        .arg(RELEASES_API)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|_| CheckError::Failed)?;
    if !output.status.success() {
        return Err(match output.status.code() {
            Some(6) | Some(7) | Some(28) => CheckError::Offline,
            _ => CheckError::Failed,
        });
    }
    parse_github_releases(&output.stdout)
}
/// The release source Windows may use here: the fixture in a development
/// launch, otherwise GitHub. A development launch without the fixture is offline
/// by design, never a real network check.
fn release_source(profile: &Path) -> Result<Vec<Release>, CheckError> {
    if let Some(path) = fixture(profile) {
        return read_feed(&path);
    }
    if development_launch() {
        return Err(CheckError::Offline);
    }
    github_releases()
}
/// Releases newer than `current`, newest first, using maintenance's version,
/// draft and prerelease rules. The artificial upper bound leaves inclusion of
/// prereleases to the same rule What's New uses: beta builds see them, stable
/// builds do not. A beta build does not re-offer the stable release of the
/// version it is already testing.
fn newer_releases(releases: &[Release], current: &str) -> Vec<Release> {
    let ceiling = if current.trim_start_matches('v').contains("-beta.") {
        "9999.9999.9999-beta.999999"
    } else {
        "9999.9999.9999"
    };
    let current_base = current.trim_start_matches('v').split('-').next();
    releases_between(releases, current, ceiling)
        .unwrap_or_default()
        .into_iter()
        .filter(|release| {
            release.prerelease
                || Some(release.version.trim_start_matches('v')) != current_base
        })
        .collect()
}
/// The Windows installer download when the release carries one, else its page.
fn installer_url(release: &Release) -> String {
    let https = |value: &serde_json::Value| {
        value
            .as_str()
            .filter(|url| url.starts_with("https://"))
            .map(str::to_owned)
    };
    release.metadata["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|asset| {
            asset["name"]
                .as_str()
                .is_some_and(|name| name.ends_with("-windows-x64-setup.exe"))
        })
        .find_map(|asset| https(&asset["browser_download_url"]))
        .or_else(|| https(&release.metadata["html_url"]))
        .unwrap_or_else(|| RELEASES_PAGE.into())
}
fn storage(profile: &Path) -> ServiceResult<ServiceStorage> {
    ServiceStorage::open(profile.join("updates"))
}

#[derive(Default)]
struct State {
    whats_new: WhatsNew,
    checking: bool,
}
impl Global for State {}
struct Profile(PathBuf);
impl Global for Profile {}

fn say(window: &Native, message: &str, informative: &str) {
    let alert = Alert::new(message, informative, vec![Button::new("OK", ()).default()]);
    let _ = alert.sheet(window);
}
fn mark_checking(cx: &mut App) -> bool {
    let state = cx.default_global::<State>();
    if state.checking {
        false
    } else {
        state.checking = true;
        true
    }
}
fn finish_check(
    outcome: Result<Vec<Release>, CheckError>,
    window: Native,
    manual: bool,
    cx: &mut App,
) {
    let current = current_version();
    match outcome {
        Ok(releases) => {
            if let Some(release) = newer_releases(&releases, &current).first() {
                let version = release.version.trim_start_matches('v');
                let url = installer_url(release);
                let answer = Alert::new(
                    "A new version of Powermove is available.",
                    format!("Powermove {version} is now available. You have {current}."),
                    vec![
                        Button::new("Download Update", true).default(),
                        Button::new("Later", false).cancel(),
                    ],
                )
                .sheet(&window);
                cx.spawn(async move |_| {
                    if answer.recv().await == Ok(Some(true)) {
                        crate::platform::open_url(&url);
                    }
                })
                .detach();
            } else if manual {
                say(
                    &window,
                    "Powermove is up to date.",
                    &format!("You’re running {current}."),
                );
            }
        }
        Err(CheckError::Offline) => {
            if manual {
                say(
                    &window,
                    "Couldn’t check for updates.",
                    "Check your internet connection, then try again.",
                );
            } else {
                eprintln!("powermove: update check is offline or unavailable in this launch");
            }
        }
        Err(CheckError::Failed) => {
            if manual {
                say(
                    &window,
                    "Couldn’t check for updates.",
                    "Try again later. You can keep using Powermove.",
                );
            } else {
                eprintln!("powermove: update check failed");
            }
        }
    }
}
fn check(profile: PathBuf, window: Native, manual: bool, cx: &mut App) {
    if !mark_checking(cx) {
        if manual {
            say(
                &window,
                "An update is already in progress.",
                "Powermove will let you know when it finishes.",
            );
        }
        return;
    }
    let work = cx
        .background_executor()
        .spawn(async move { release_source(&profile) });
    cx.spawn(async move |cx| {
        let outcome = work.await;
        cx.update(|cx| {
            cx.global_mut::<State>().checking = false;
            finish_check(outcome, window, manual, cx);
        });
    })
    .detach();
}
/// Powermove ▸ Check for Updates…: check GitHub and report every outcome.
pub fn check_now(profile: PathBuf, window: Native, cx: &mut App) {
    check(profile, window, true, cx);
}

fn persist(key: &'static str, value: serde_json::Value, cx: &mut App) {
    let Some(profile) = cx.try_global::<Profile>().map(|p| p.0.clone()) else {
        return;
    };
    cx.background_executor()
        .spawn(async move {
            if let Ok(mut s) = storage(&profile) {
                let _ = s.set(key, value);
            }
        })
        .detach();
}

/// The first editor window after a launch checks silently and shows What's New
/// once when the version changed. The same fetched release list feeds both, so
/// the launch makes at most one network request.
pub fn after_launch(profile: PathBuf, window: Native, cx: &mut App) {
    if cx.has_global::<Profile>() {
        return;
    }
    cx.set_global(Profile(profile.clone()));
    if !mark_checking(cx) {
        return;
    }
    let read_profile = profile.clone();
    let work = cx.background_executor().spawn(async move {
        let seen = storage(&read_profile)
            .ok()
            .and_then(|s| s.setting(SEEN).ok().flatten())
            .and_then(|v| v.as_str().map(str::to_owned));
        let outcome = release_source(&read_profile);
        (seen, outcome)
    });
    cx.spawn(async move |cx| {
        let (seen, outcome) = work.await;
        cx.update(|cx| {
            cx.global_mut::<State>().checking = false;
            let releases = outcome.as_ref().ok().cloned();
            finish_check(outcome, window, false, cx);
            pending_whats_new(seen, releases, window, cx);
        });
    })
    .detach();
}
fn pending_whats_new(
    seen: Option<String>,
    releases: Option<Vec<Release>>,
    window: Native,
    cx: &mut App,
) {
    let mut host = Prefetched {
        seen,
        releases,
        marked: None,
    };
    let current = current_version();
    let key = format!("{:x}", window.0.0 as usize);
    let claim = cx
        .default_global::<State>()
        .whats_new
        .pending(&mut host, &key, &current)
        .ok()
        .flatten();
    if let Some(version) = host.marked.take() {
        persist(SEEN, serde_json::json!(version), cx);
    }
    if let Some(claim) = claim {
        present_when_free(claim, host.seen.unwrap_or_default(), window, cx);
    }
}
/// Waits for the window to be free of other sheets (recovery, onboarding,
/// an update notice). A window that goes away drops its claim instead of
/// presenting the card somewhere else.
fn present_when_free(claim: ReleaseClaim, previous: String, window: Native, cx: &mut App) {
    cx.spawn(async move |cx| {
        loop {
            let attached = pm_shell::host_for_native(&window).map(|host| {
                let attached = host.borrow().sheet_attached();
                attached
            });
            match attached {
                Some(false) => break,
                Some(true) => {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(500))
                        .await;
                }
                None => {
                    cx.update(|cx| {
                        cx.global_mut::<State>()
                            .whats_new
                            .window_lost(&claim.window_id);
                    });
                    return;
                }
            }
        }
        cx.update(|cx| whats_new(claim, &previous, cx));
    })
    .detach();
}
/// Powermove ▸ What’s New…: opens the Windows What's New card on demand,
/// using the local release fixture if present or Powermove 2.0's built-in notes.
pub fn show_whats_new(profile: PathBuf, _window: Native, cx: &mut App) {
    let source = fixture(&profile);
    let current = current_version();
    let work = cx.background_executor().spawn(async move {
        source
            .as_deref()
            .and_then(|p| read_feed(p).ok())
            .unwrap_or_default()
    });
    cx.spawn(async move |cx| {
        let releases = work.await;
        cx.update(|_| {
            let t = pm_shell::tokens();
            let content = if releases.is_empty() {
                crate::whats_new::WhatsNewContent::v2_default(&current, RELEASES_PAGE)
            } else {
                crate::whats_new::WhatsNewContent::from_releases(&releases, &current, RELEASES_PAGE)
            };
            crate::whats_new_win::present(content, &t);
        });
    })
    .detach();
}

fn whats_new(claim: ReleaseClaim, _previous: &str, cx: &mut App) {
    let t = pm_shell::tokens();
    let content = crate::whats_new::WhatsNewContent::from_releases(
        &claim.releases,
        &claim.current,
        RELEASES_PAGE,
    );
    crate::whats_new_win::present(content, &t);
    // Marked seen now that it's on screen, even if a quit dismisses it.
    let mut host = Prefetched::default();
    if cx
        .global_mut::<State>()
        .whats_new
        .shown(&mut host, &claim)
        .is_ok()
        && let Some(version) = host.marked
    {
        persist(SEEN, serde_json::json!(version), cx);
    }
}

/// The What's New marker and release history, read before the check and
/// written after it, so no file work happens on the main thread.
#[derive(Default)]
struct Prefetched {
    seen: Option<String>,
    releases: Option<Vec<Release>>,
    marked: Option<String>,
}
impl ReleaseHost for Prefetched {
    fn seen_version(&mut self) -> ServiceResult<Option<String>> {
        Ok(self.seen.clone())
    }
    fn releases(&mut self) -> ServiceResult<Vec<Release>> {
        self.releases.clone().ok_or_else(|| {
            pm_services::ServiceError::message(ServiceErrorCode::Offline, "no release notes")
        })
    }
    fn mark_seen(&mut self, version: &str) -> ServiceResult<()> {
        self.marked = Some(version.into());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use serde_json::json;
    fn release(version: &str, prerelease: bool) -> Release {
        Release {
            version: version.into(),
            draft: false,
            prerelease,
            metadata: json!({"tag_name": version}),
        }
    }
    #[test]
    fn fixture_and_github_release_objects_read_the_same_way() {
        let fixture = parse_feed(
            br#"{"releases":[{"tag_name":"v9.0.0","name":"Powermove 9"},{"name":"no tag"}]}"#,
        )
        .unwrap();
        assert_eq!(fixture.releases().len(), 1);
        let github = parse_github_releases(br#"[{"tag_name":"v9.0.0"}]"#).unwrap();
        assert_eq!(github.len(), 1);
        assert!(parse_github_releases(br#"{"message":"rate limited"}"#).is_err());
    }
    #[test]
    fn update_offers_follow_the_maintenance_release_rules() {
        let releases = vec![
            release("v2.2.0", false),
            release("v2.2.0-beta.2", true),
            release("v2.1.0", false),
        ];
        let stable: Vec<_> = newer_releases(&releases, "2.1.0")
            .into_iter()
            .map(|r| r.version)
            .collect();
        assert_eq!(stable, vec!["v2.2.0"]);
        let beta: Vec<_> = newer_releases(&releases, "2.1.0-beta.1")
            .into_iter()
            .map(|r| r.version)
            .collect();
        assert_eq!(beta, vec!["v2.2.0", "v2.2.0-beta.2"]);
        assert!(newer_releases(&releases, "2.2.0").is_empty());
    }
    #[test]
    fn the_windows_installer_asset_wins_over_the_release_page() {
        let mut release = release("v2.2.0", false);
        release.metadata = json!({
            "tag_name": "v2.2.0",
            "html_url": "https://github.com/iterative-computer/powermove/releases/tag/v2.2.0",
            "assets": [
                {"name":"Powermove-2.2.0-mac.dmg","browser_download_url":"https://example.com/mac"},
                {"name":"Powermove-2.2.0-windows-x64-setup.exe","browser_download_url":"https://example.com/setup.exe"}
            ]
        });
        assert_eq!(installer_url(&release), "https://example.com/setup.exe");
        release.metadata["assets"] = json!([]);
        assert_eq!(
            installer_url(&release),
            "https://github.com/iterative-computer/powermove/releases/tag/v2.2.0"
        );
    }
}
