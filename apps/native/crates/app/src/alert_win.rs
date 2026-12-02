//! Windows alerts. The builder API is verbatim; presentation is the sheet
//! overlay (`pm_shell::sheet`): the message and informative text on the
//! sheet's text column, buttons in the footer. Return presses the default,
//! Escape the `key(Escape)` button — `close` or quit resolves `None`.
use crate::platform::Native;
use pm_shell::sheet::{Item, Note, SheetButton, Spec};
use std::cell::Cell;
use std::rc::Rc;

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
    /// The window `sheet` presented on (the overlay's host), for
    /// `sheet_with` callers that keep it to `endSheet` later.
    pub owner: Cell<Option<Native>>,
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
            owner: Cell::new(None),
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
    /// Build the overlay spec: message heading, informative line, footer
    /// buttons in reading order (NSAlert's first-is-rightmost reversed).
    fn spec(&self, t: &pm_design::Tokens) -> Spec {
        let mut spec = Spec::default();
        spec.title = self.message.clone();
        if !self.informative.is_empty() {
            spec.items.push(Item::Line {
                note: Note::new(&self.informative, t.colors.secondary),
                size: t.typography.body,
                semibold: false,
            });
        }
        for button in self.buttons.iter().rev() {
            spec.buttons.push(SheetButton {
                id: button.label.to_string(),
                label: button.label.to_string(),
                enabled: Rc::new(Cell::new(true)),
                default: button.default,
                cancel: button.key == Key::Escape,
                destructive: button.destructive,
                key: match button.key {
                    Key::CommandD => gpui::Keystroke::parse("ctrl-d").ok(),
                    _ => None,
                },
            });
        }
        spec
    }
    /// Sheet on `window`: the GPUI overlay, resolving `Some(action)` on a
    /// button or `None` when the sheet goes away unanswered.
    pub fn sheet(&self, window: &Native) -> async_channel::Receiver<Option<A>> {
        let (tx, rx) = async_channel::bounded(1);
        let Some(host) = pm_shell::host_for_native(window) else {
            let _ = tx.try_send(None);
            return rx;
        };
        self.owner.set(Some(*window));
        let spec = self.spec(&host.borrow().tokens);
        let (tx_actions, actions) = async_channel::unbounded::<String>();
        host.borrow().sheet_open(spec, tx_actions);
        if let Some(open) = host.borrow().sheet.borrow_mut().as_mut() {
            open.notice.set(self.notice);
            // Map each footer button's label-id back to its action.
            let actions_by_id: std::collections::HashMap<String, A> = self
                .buttons
                .iter()
                .map(|b| (b.label.to_string(), b.action.clone()))
                .collect();
            let tx = tx.clone();
            open.on_action = Some(Box::new(move |id| {
                let _ = tx.try_send(actions_by_id.get(id).cloned());
            }));
            // NSAlert ends its sheet when a button fires; the overlay takes
            // itself down on the first action (`send` → `end_requested`).
            open.end_on_action.set(true);
            let _ = actions;
        }
        rx
    }
    /// Sheet on `window`; `configure` may note the alert for sheet-enders.
    pub fn sheet_with(
        &self,
        window: &Native,
        configure: impl FnOnce(&Alert<A>),
    ) -> async_channel::Receiver<Option<A>> {
        self.owner.set(Some(*window));
        configure(self);
        self.sheet(window)
    }
    /// The alert's window: the overlay draws inside its owner, so the owner
    /// is what sheet-enders address (`attachedSheet` reports it).
    pub fn window(&self) -> Native {
        self.owner
            .get()
            .unwrap_or(pm_shell::NativeWindow(
                windows::Win32::Foundation::HWND::default(),
            ))
    }
    /// A background event's sheet; same answer as [`Self::sheet`].
    pub fn background_sheet(
        self,
        window: &Native,
        _cx: &gpui::App,
    ) -> async_channel::Receiver<Option<A>> {
        self.sheet(window)
    }
}

/// macOS: a background sheet only attaches to the key window in front.
/// Windows: the overlay attaches whenever the window still hosts sheets.
pub fn can_attach_background_sheet(window: &Native) -> bool {
    pm_shell::host_for_native(window).is_some()
}
/// Dismisses a notice alert on `window`; `true` while nothing remains
/// attached (the Mac `dismiss_notice` contract: no sheet still asking).
pub fn dismiss_notice(window: &Native) -> bool {
    let Some(host) = pm_shell::host_for_native(window) else {
        return true;
    };
    if host
        .borrow()
        .sheet
        .borrow()
        .as_ref()
        .is_some_and(|open| open.notice.get())
    {
        host.borrow().sheet_close();
    }
    !host.borrow().sheet_attached()
}
/// A modal "something went wrong" alert on the front editor, or the log when
/// no window is up.
pub fn note(message: &str, informative: &str) {
    if let Some(hwnd) = pm_shell::editor_hwnds().first().copied()
        && let Some(host) = pm_shell::host_for_native(&pm_shell::NativeWindow(hwnd))
    {
        let alert: Alert<()> = Alert::new(message, informative, vec![Button::new("OK", ()).default()]);
        let spec = alert.spec(&host.borrow().tokens);
        let (tx, _rx) = async_channel::unbounded::<String>();
        host.borrow().sheet_open(spec, tx);
        if let Some(open) = host.borrow().sheet.borrow_mut().as_mut() {
            open.notice.set(true);
            open.end_on_action.set(true);
        }
        return;
    }
    eprintln!("powermove alert: {message} - {informative}");
}
