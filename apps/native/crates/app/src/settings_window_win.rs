//! Windows: the Settings window is AppKit-only for now. The portable model
//! (history, deferred facts, base tokens, close watching) is verbatim; the
//! form and install are pending.
use crate::session::Controller;
use gpui::{App, Context, Entity, Subscription, WindowId};
use pm_builtins::Publication;
use pm_design::Tokens;
use serde_json::{Value, json};
use std::rc::Rc;

pub(crate) mod form {
    use super::*;

    /// The settings form; the AppKit implementation draws inside
    /// `SettingsChrome`'s scroll view. Opaque until the Windows settings
    /// window exists.
    pub(crate) struct Form {
        _private: (),
    }
    impl Form {
        pub(crate) fn new() -> Self {
            pm_shell::pending("settings form");
            Self { _private: () }
        }
        pub(crate) fn reset(&mut self) {}
        /// Settings storage probing failed/succeeded; the form shows the state.
        pub(crate) fn show_memory_status(
            &mut self,
            _message: &str,
            _retry: bool,
            _tokens: &Tokens,
            _cx: &mut Context<Controller>,
        ) {
        }
        /// A pending surface publication, taken for mounting.
        pub(crate) fn take_publication(&mut self) -> Option<Publication> {
            None
        }
        /// Mount `publication` as the settings page.
        pub(crate) fn publish(
            &mut self,
            _publication: Publication,
            _tokens: &Tokens,
            _cx: &mut Context<Controller>,
        ) {
        }
        /// Scroll the form to `section`.
        pub(crate) fn reveal(&mut self, _section: &str) {}
    }
}

pub(crate) struct History {
    pages: Vec<String>,
    at: usize,
    /// The section back or forward asked for, which arriving does not record.
    going: Option<String>,
}
impl History {
    /// The page shows `id`.
    pub fn visit(&mut self, id: &str) {
        if self.going.as_deref() == Some(id) {
            self.going = None;
            return;
        }
        self.going = None;
        if self.pages.get(self.at).map(String::as_str) == Some(id) {
            return;
        }
        if !self.pages.is_empty() {
            self.pages.truncate(self.at + 1);
        }
        self.pages.push(id.to_owned());
        self.at = self.pages.len() - 1;
    }
    pub fn back(&mut self) -> Option<String> {
        self.at = self.at.checked_sub(1)?;
        self.going = self.pages.get(self.at).cloned();
        self.going.clone()
    }
    pub fn forward(&mut self) -> Option<String> {
        if self.at + 1 >= self.pages.len() {
            return None;
        }
        self.at += 1;
        self.going = self.pages.get(self.at).cloned();
        self.going.clone()
    }
    /// The section showing.
    pub fn current(&self) -> Option<String> {
        self.pages.get(self.at).cloned()
    }
    #[cfg(test)]
    pub fn can(&self) -> (bool, bool) {
        (self.at > 0, self.at + 1 < self.pages.len())
    }
}
pub(crate) fn base_tokens(editor: &pm_design::Tokens) -> pm_design::Tokens {
    pm_design::Tokens::new(editor.scheme, editor.accessibility)
}
pub(crate) struct FactsIo {
    pub(crate) storage: crate::storage::StorageIo,
    pub(crate) poster: Option<PosterIo>,
}
impl FactsIo {
    pub(crate) fn resolve(self, facts: &mut Value) {
        facts["storageSettings"] = self.storage.resolve();
        if let Some(poster) = self.poster
            && facts["settingsHeader"].is_object()
        {
            facts["settingsHeader"]["poster"] = json!(poster.resolve());
        }
    }
}
pub(crate) fn watch_close(
    id: WindowId,
    closed: impl Fn(&mut App) + 'static,
    cx: &App,
) -> Subscription {
    let closed = Rc::new(closed);
    cx.on_window_closed(move |cx, gone| {
        if gone == id {
            let closed = closed.clone();
            cx.defer(move |cx| closed(cx));
        }
    })
}
/// Mount the settings chrome's GPUI view; Windows has no chrome yet.
pub(crate) fn install(
    _view: pm_shell::settings_window::NativeView,
    _owner: Entity<Controller>,
    _cx: &mut App,
) -> Option<Rc<pm_shell::settings_window::SettingsChrome>> {
    pm_shell::pending("settings window");
    None
}

impl Default for History {
    fn default() -> Self {
        Self { pages: Vec::new(), at: 0, going: None }
    }
}
pub(crate) struct PosterIo {
    pub(crate) candidates: [std::path::PathBuf; 2],
    pub(crate) id: String,
}
impl PosterIo {
    pub(crate) fn resolve(self) -> Option<String> {
        let id = self.id;
        self.candidates
            .into_iter()
            .find(|f| f.exists())
            .map(|file| {
                // Its key names the file it shows: a picture written since is a
                // new key, never the cached one.
                let stamp = std::fs::metadata(&file)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_millis());
                let key = format!("settings/poster/{id}/{stamp}");
                crate::media_thumbs::register(&key, file);
                key
            })
    }
}
impl Controller {
    /// Close the Settings window if this editor owns one.
    /// Settings is the key window.
    pub(crate) fn settings_in_front(&self, cx: &App) -> bool {
        self.builtins
            .windows
            .get("settings")
            .is_some_and(|h| cx.active_window() == Some(*h))
    }
    pub(crate) fn close_settings(&mut self, _cx: &mut Context<Self>) {
        pm_shell::pending("settings window");
    }
    /// The Settings window closed (its GPUI window went away).
    pub(crate) fn settings_closed(&mut self, _cx: &mut Context<Self>) {}
    /// The Settings header facts needing file IO (poster lookup).
    pub(crate) fn settings_header_deferred(&self, _cx: &App) -> (Value, Option<PosterIo>) {
        (Value::Null, None)
    }
    /// Open Settings for project `id`.
    pub(crate) fn settings_for_project(&mut self, _id: &str, _cx: &mut Context<Self>) {
        pm_shell::pending("settings window");
    }
    /// Adopt the Settings window another editor was hosting.
    pub(crate) fn take_settings_from_others(&mut self, _cx: &mut Context<Self>) {}
    /// The Settings window's sidebar sent `input` (a page pick, a search).
    pub(crate) fn settings_sidebar(&mut self, _input: &Value, _cx: &mut Context<Self>) {}
}

/// Bring Settings to `page`; the window is pending on Windows.
pub(crate) fn show_page(_page: &'static str, _cx: &mut App) {
    pm_shell::pending("settings window");
}
