//! Windows: the same notification policy and sink shape as the macOS
//! `notifications.rs`, delivered through `gpui`'s system notifications
//! (WinRT toasts) under the app's AppUserModelID. Toast permission reads the
//! notifier's `Setting`; unpackaged apps have no request prompt, so `request`
//! only refreshes.
use gpui::{App, SystemNotification};
use pm_panel_agentpanel::runtime::Notice;
use pm_services::surface_backing::authorization::{
    Authorization, AuthorizationHost, AuthorizationRequest, Capability, CompletionNotice, Delivery,
    NotificationContext, NotificationHost, Notifications,
};
use std::{
    collections::HashMap,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU8, Ordering},
    },
};

/// The process AppUserModelID: the installer's Start-menu shortcut carries
/// the same one (`powermove.iss`), so toasts attribute to Powermove and
/// clicks activate it.
const AUMID: &str = "Powermove.Powermove";

static NOTICES: OnceLock<async_channel::Sender<(u64, Notice)>> = OnceLock::new();
/// Last known authorization, written from the notifier's setting.
static STATUS: AtomicU8 = AtomicU8::new(0);

fn encode(a: Authorization) -> u8 {
    match a {
        Authorization::NotDetermined => 0,
        Authorization::Authorized => 1,
        Authorization::Provisional => 2,
        Authorization::Denied => 3,
        _ => 4,
    }
}

/// Notification permission, as the toast notifier's setting last read.
pub fn status() -> Authorization {
    match STATUS.load(Ordering::Acquire) {
        0 => Authorization::NotDetermined,
        1 => Authorization::Authorized,
        2 => Authorization::Provisional,
        3 => Authorization::Denied,
        _ => Authorization::Unavailable,
    }
}

/// The sink one window's agent runtime reports to.
pub fn sink(window_key: u64) -> Arc<pm_builtins::NoticeSink> {
    Arc::new(move |notice| {
        if let Some(tx) = NOTICES.get() {
            let _ = tx.try_send((window_key, notice));
        }
    })
}

struct State {
    policy: Notifications,
    /// Delivered notices by thread id (the toast's tag), for a click.
    delivered: HashMap<String, CompletionNotice>,
}
impl gpui::Global for State {}

/// Once per app: names the app identity (which sets the process AUMID and
/// registers it so toasts can show), listens for notices and toast clicks.
pub fn install(cx: &mut App) {
    if NOTICES.get().is_some() {
        return;
    }
    cx.set_app_identity(AUMID, "Powermove");
    let (tx, rx) = async_channel::unbounded();
    let _ = NOTICES.set(tx);
    cx.set_global(State {
        policy: Notifications::default(),
        delivered: HashMap::new(),
    });
    refresh();
    cx.spawn(async move |cx| {
        while let Ok((window, notice)) = rx.recv().await {
            let _ = cx.update(|cx| handle(window, notice, cx));
        }
    })
    .detach();
    // A toast's tag is its notice's thread id.
    cx.on_system_notification_response(|response, cx| {
        if response.action_id.is_none() {
            clicked(&response.tag, cx);
        }
    });
}

/// The notifier's Setting → our Authorization. Unpackaged apps are not asked
/// at runtime: the setting is already the answer, so a request re-reads it.
fn refresh() {
    use windows::UI::Notifications::NotificationSetting;
    let status = windows::UI::Notifications::ToastNotificationManager::CreateToastNotifierWithId(
        &windows::core::HSTRING::from(AUMID),
    )
    .and_then(|notifier| notifier.Setting())
    .map(|setting| match setting {
        NotificationSetting::Enabled => Authorization::Authorized,
        NotificationSetting::DisabledForApplication
        | NotificationSetting::DisabledForUser
        | NotificationSetting::DisabledByGroupPolicy
        | NotificationSetting::DisabledByManifest => Authorization::Denied,
        _ => Authorization::NotDetermined,
    })
    .unwrap_or(Authorization::Unavailable);
    STATUS.store(encode(status), Ordering::Release);
    pm_builtins::set_notification_status(status);
}

fn handle(window: u64, notice: Notice, cx: &mut App) {
    refresh();
    let (notice, stopped) = match notice {
        Notice::Sent { .. } => {
            let _ = cx.global_mut::<State>().policy.run_sent(&mut Host);
            return;
        }
        Notice::Finished {
            thread,
            run,
            stopped,
        } => (
            CompletionNotice::finished(run.clone(), run, thread, window.to_string()),
            stopped,
        ),
        Notice::Question {
            thread,
            run,
            item,
            text,
        } => (
            CompletionNotice::question(item, run, thread, window.to_string(), &text),
            false,
        ),
    };
    let context = NotificationContext {
        enabled: true,
        frontmost: frontmost(),
        agent_visible: agent_visible(window, cx),
        stopped_by_user: stopped,
    };
    let state = cx.global_mut::<State>();
    let identifier = notice.identifier().to_owned();
    let sent = matches!(
        state.policy.complete(&mut Host, &notice, context),
        Ok(Delivery::Sent)
    );
    if sent {
        state.delivered.insert(identifier.clone(), notice.clone());
    }
    let _ = state;
    if sent {
        cx.show_system_notification(SystemNotification {
            tag: identifier.into(),
            title: notice.title.into(),
            body: notice.body.into(),
            actions: vec![],
        });
    }
}

/// The foreground window is one of ours.
fn frontmost() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        let mut pid = 0u32;
        let _ = GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
        pid == std::process::id()
    }
}
fn controller(window: u64, cx: &App) -> Option<gpui::Entity<crate::session::Controller>> {
    crate::entry::editor(window, cx)
}
fn agent_visible(window: u64, cx: &App) -> bool {
    controller(window, cx).is_some_and(|c| c.read(cx).builtins.windows.contains_key("agent"))
}

/// A click brings the thread's window forward with the Agent open.
fn clicked(thread: &str, cx: &mut App) {
    let state = cx.global::<State>();
    // An export toast carries no notice: its click still raises the app.
    let Some(notice) = state.delivered.get(thread).cloned() else {
        if let Some(handle) = cx.windows().into_iter().next() {
            let _ = handle.update(cx, |_, w, _| w.activate());
        }
        return;
    };
    let _ = state.policy.activate(&mut Host, &notice);
    let Some(window) = notice.window_id.parse::<u64>().ok() else {
        return;
    };
    let Some(editor) = controller(window, cx) else {
        return;
    };
    if let Some(handle) = cx
        .windows()
        .into_iter()
        .find(|w| w.window_id().as_u64() == window)
    {
        let _ = handle.update(cx, |_, w, cx| {
            w.activate();
            editor.update(cx, |v, cx| {
                if !v.builtins.windows.contains_key("agent") {
                    v.show_builtin("agent", w, cx);
                }
            });
        });
    }
}

/// The policy's host: authorization from the notifier's setting; delivery
/// goes out through `handle` (which has the App for `show_system_notification`).
struct Host;
impl AuthorizationHost for Host {
    fn status(&mut self, capability: Capability, _: &str) -> pm_services::Result<Authorization> {
        Ok(match capability {
            Capability::Notifications => status(),
            _ => Authorization::Unavailable,
        })
    }
    fn request(&mut self, request: &AuthorizationRequest) -> pm_services::Result<Authorization> {
        if request.capability == Capability::Notifications {
            refresh();
        }
        Ok(status())
    }
}
impl NotificationHost for Host {
    fn deliver(&mut self, _: &CompletionNotice) -> pm_services::Result<()> {
        Ok(())
    }
    /// The click itself is handled in `clicked`, which has the App.
    fn activate_thread(&mut self, _: &str, _: &str) -> pm_services::Result<()> {
        Ok(())
    }
}

/// Toast for a finished export; only while we're in the background.
pub fn export_finished(success: bool, body: &str, cx: &mut App) {
    if frontmost() {
        return;
    }
    cx.show_system_notification(SystemNotification {
        tag: "export".into(),
        title: if success { "Export complete" } else { "Export failed" }.into(),
        body: body.into(),
        actions: vec![],
    });
}
