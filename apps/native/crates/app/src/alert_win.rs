//! Windows: `NSAlert` sheets are macOS-only. The builder API is verbatim;
//! presentation resolves `None` and logs `pending` until Windows dialogs land.
use crate::platform::Native;

/// The key that presses a button, besides Return on the default one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    None,
    Escape,
    CommandD,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Button<A> {
    pub label: std::borrow::Cow<'static, str>,
    pub action: A,
    /// Return presses it.
    pub default: bool,
    pub key: Key,
    pub destructive: bool,
}
impl<A> Button<A> {
    pub fn new(label: impl Into<std::borrow::Cow<'static, str>>, action: A) -> Self {
        Self {
            label: label.into(),
            action,
            default: false,
            key: Key::None,
            destructive: false,
        }
    }
    pub fn default(mut self) -> Self {
        self.default = true;
        self
    }
    pub fn cancel(mut self) -> Self {
        self.key = Key::Escape;
        self
    }
    pub fn key(mut self, key: Key) -> Self {
        self.key = key;
        self
    }
    pub fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alert<A> {
    pub message: String,
    pub informative: String,
    /// NSAlert order: the first is rightmost.
    pub buttons: Vec<Button<A>>,
    pub critical: bool,
    /// Asks nothing (OK, Show in Finder): closing its window or quitting
    /// dismisses it instead of being refused (`dismiss_notice`).
    pub notice: bool,
}
impl<A> Alert<A> {
    pub fn new(
        message: impl Into<String>,
        informative: impl Into<String>,
        buttons: Vec<Button<A>>,
    ) -> Self {
        Self {
            message: message.into(),
            informative: informative.into(),
            buttons,
            critical: false,
            notice: false,
        }
    }
    pub fn notice(mut self) -> Self {
        self.notice = true;
        self
    }
    pub fn critical(mut self) -> Self {
        self.critical = true;
        self
    }
    #[cfg(test)]
    pub fn labels(&self) -> Vec<&str> {
        self.buttons.iter().map(|b| b.label.as_ref()).collect()
    }
}
impl<A: Clone + 'static> Alert<A> {
    /// Sheet on `window`: on Windows, dismissed (resolves `None`) for now.
    pub fn sheet(&self, _window: &Native) -> async_channel::Receiver<Option<A>> {
        pm_shell::pending("alert sheet");
        let (tx, rx) = async_channel::bounded(1);
        let _ = tx.try_send(None);
        rx
    }
    /// Sheet on `window`; `configure` may note the alert for sheet-enders.
    /// No window exists on Windows, so `window()` returns a null handle.
    pub fn sheet_with(
        &self,
        window: &Native,
        configure: impl FnOnce(&Alert<A>),
    ) -> async_channel::Receiver<Option<A>> {
        configure(self);
        self.sheet(window)
    }
    /// The alert's window; none exists on Windows.
    pub fn window(&self) -> Native {
        pm_shell::NativeWindow(windows::Win32::Foundation::HWND::default())
    }
    /// A background event's sheet; same answer as [`Self::sheet`].
    pub fn background_sheet(
        self,
        _window: &Native,
        _cx: &gpui::App,
    ) -> async_channel::Receiver<Option<A>> {
        self.sheet(_window)
    }
}

/// macOS: a background sheet only attaches to the key window in front.
/// Windows has no sheets yet, so nothing can attach.
pub fn can_attach_background_sheet(_window: &Native) -> bool {
    false
}
/// Dismisses a notice alert on `window`; Windows shows none.
pub fn dismiss_notice(_window: &Native) -> bool {
    false
}
/// A modal "something went wrong" alert; logged until a Windows dialog exists.
pub fn note(message: &str, informative: &str) {
    pm_shell::pending("alert note");
    eprintln!("powermove alert: {message} - {informative}");
}
