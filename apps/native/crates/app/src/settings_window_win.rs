//! Settings is a window of its own again, one for the app (PM-375). On
//! Windows the whole chrome is GPUI: `SurfaceWindow`'s render draws the
//! sidebar and mounts the published form as a `SurfaceView`; the model below
//! (history, deferred facts, base tokens, close watching) is verbatim from
//! the macOS `settings_window.rs`.
use crate::session::Controller;
use gpui::{App, Context, Entity, Subscription, WindowId};
use pm_builtins::Publication;
use pm_shell::settings_window::{Event, Section, SettingsChrome};
use pm_design::Tokens;
use serde_json::{Value, json};
use std::{cell::RefCell, rc::Rc};

pub(crate) mod form {
    use super::*;

    /// The settings form; on Windows its publication mounts as the GPUI
    /// `SurfaceView` `SurfaceWindow` renders right of the sidebar.
    pub(crate) struct Form {
        publication: Option<Publication>,
        /// Settings storage probing failed/succeeded (`show_memory_status`).
        memory_status: Option<(String, bool)>,
        /// The section a `reveal` asked to scroll to, consumed by the view.
        scroll_to: Option<String>,
    }
    impl Form {
        pub(crate) fn new() -> Self {
            Self {
                publication: None,
                memory_status: None,
                scroll_to: None,
            }
        }
        pub(crate) fn reset(&mut self) {
            self.publication = None;
        }
        /// Settings storage probing failed/succeeded; the view shows it.
        pub(crate) fn show_memory_status(
            &mut self,
            message: &str,
            retry: bool,
            _tokens: &Tokens,
            _cx: &mut Context<Controller>,
        ) {
            self.memory_status = Some((message.to_owned(), retry));
        }
        /// What `show_memory_status` left (text, and a Retry is offered).
        pub(crate) fn memory_status(&self) -> Option<&(String, bool)> {
            self.memory_status.as_ref()
        }
        /// A pending surface publication, taken for mounting.
        pub(crate) fn take_publication(&mut self) -> Option<Publication> {
            self.publication.take()
        }
        /// Mount `publication` as the settings page: the GPUI surface view
        /// the window renders builds from it on the next paint.
        pub(crate) fn publish(
            &mut self,
            publication: Publication,
            _tokens: &Tokens,
            _cx: &mut Context<Controller>,
        ) {
            self.publication = Some(publication);
        }
        /// The publication the window draws (a copy for `SurfaceView::new`).
        pub(crate) fn publication(&self) -> Option<&Publication> {
            self.publication.as_ref()
        }
        /// Scroll the form to `section`.
        pub(crate) fn reveal(&mut self, section: &str) {
            self.scroll_to = Some(section.to_owned());
        }
        /// The pending `reveal` target, if any.
        pub(crate) fn take_reveal(&mut self) -> Option<String> {
            self.scroll_to.take()
        }
    }
}

/// Settings follows the user's appearance and accessibility preferences.
/// Its form metrics come from the `settings` scale (`settings.rs`): a
/// group card is 10 pt rounded, a row 38 pt, groups 14 pt apart — the
/// generic `metrics.*` names the form's styles resolve map to those.
pub(crate) fn base_tokens(editor: &pm_design::Tokens) -> pm_design::Tokens {
    let mut t = pm_design::Tokens::new(editor.scheme, editor.accessibility);
    let s = t.settings;
    t.metrics.form_row = s.row;
    t.metrics.group_radius = s.group_radius;
    t.metrics.section_gap = s.section_gap;
    t
}

thread_local! {
    /// The editor hosting the Settings window.
    static HOST: RefCell<Option<gpui::WeakEntity<Controller>>> = const { RefCell::new(None) };
}

/// Where the toolbar's back and forward go: the sections visited, in order.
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
    /// Whether back and forward have somewhere to go (the sidebar's arrows).
    pub fn can_nav(&self) -> (bool, bool) {
        (self.at > 0, self.at + 1 < self.pages.len())
    }
    #[cfg(test)]
    pub fn can(&self) -> (bool, bool) {
        (self.at > 0, self.at + 1 < self.pages.len())
    }
}
impl Default for History {
    fn default() -> Self {
        Self { pages: Vec::new(), at: 0, going: None }
    }
}

/// Runs `closed` once the window `id` has closed, however it closed, after
/// the update that closed it.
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

/// `events` in order, each run of searches or section selections as its last.
fn latest_searches(events: Vec<Event>) -> Vec<Event> {
    let mut out: Vec<Event> = vec![];
    for event in events {
        if matches!(
            (&event, out.last()),
            (Event::Search(_), Some(Event::Search(_)))
                | (Event::Select(_), Some(Event::Select(_)))
        ) {
            out.pop();
        }
        out.push(event);
    }
    out
}

/// Wires the Settings window `view` belongs to: the GPUI chrome's events go
/// to `owner` (`settings_intent`), and its form is the owner's.
pub(crate) fn install(
    _view: pm_shell::settings_window::NativeView,
    owner: Entity<Controller>,
    cx: &mut App,
) -> Option<Rc<SettingsChrome>> {
    let (tx, rx) = async_channel::unbounded();
    let chrome = Rc::new(SettingsChrome::new(tx));
    let weak = owner.downgrade();
    // One act at a time, in the order done: a search the panel answered
    // late must never overtake a newer one. A burst of typing sends only
    // the latest text.
    cx.spawn(async move |cx| {
        while let Ok(first) = rx.recv().await {
            let mut events = vec![first];
            while let Ok(more) = rx.try_recv() {
                events.push(more);
            }
            for event in latest_searches(events) {
                let Ok(act) = weak.update(cx, |v, _| v.settings_intent(event)) else {
                    return;
                };
                if let Some((runtime, intent)) = act {
                    cx.background_executor()
                        .spawn(async move {
                            if let Ok(ticket) = runtime.panel_act("settings", &intent) {
                                let _ = ticket.await;
                            }
                        })
                        .await;
                    let _ = weak.update(cx, |v, cx| v.drain_builtins(cx));
                }
            }
        }
    })
    .detach();
    let runtime = owner.update(cx, |v, cx| {
        v.builtins.settings_chrome = Some(chrome.clone());
        v.builtins.settings_history = History::default();
        v.builtins.settings_form = Some(form::Form::new());
        v.mount_settings_form(cx);
        v.builtins.runtime.clone()
    });
    // The panel showed before its window was here: it says again what the
    // sidebar lists.
    if let Some(runtime) = runtime {
        let tell_owner = owner.downgrade();
        cx.spawn(async move |cx| {
            cx.background_executor()
                .spawn(async move {
                    if let Ok(ticket) = runtime.panel_act("settings", &json!({ "tell": true })) {
                        let _ = ticket.await;
                    }
                })
                .await;
            let _ = tell_owner.update(cx, |v, cx| v.drain_builtins(cx));
        })
        .detach();
    }
    Some(chrome)
}

/// Settings › Project's poster: the first of `candidates` that exists, keyed
/// by its modification time (`FactsIo`).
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
/// The parts of the built-in panels' facts that read the file system
/// (`FactsIo::resolve` on a worker).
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

impl Controller {
    /// Settings is the key window.
    pub(crate) fn settings_in_front(&self, cx: &App) -> bool {
        self.builtins
            .windows
            .get("settings")
            .is_some_and(|h| cx.active_window() == Some(*h))
    }
    /// Close the Settings window if this editor owns one.
    pub(crate) fn close_settings(&mut self, cx: &mut Context<Self>) {
        let handle = self.builtins.windows.get("settings").copied();
        self.settings_closed(cx);
        if let Some(handle) = handle {
            let _ = handle.update(cx, |_, w, _| w.remove_window());
        }
    }
    /// The Settings window is gone (closed here, or by its close button or
    /// Ctrl+W): this editor no longer hosts it, and a restart of its panels
    /// does not show it again (PM-397).
    pub(crate) fn settings_closed(&mut self, _cx: &mut Context<Self>) {
        self.builtins.windows.remove("settings");
        self.cache_closed_settings_form();
        self.builtins.settings_chrome = None;
        self.builtins.settings_me = None;
        self.builtins.settings_watch = None;
        self.builtins.settings_history = History::default();
    }
    /// Settings › Project's header: this project's poster and path, and the
    /// projects open in every editor for the picker (`FactsIo::resolve`).
    pub(crate) fn settings_header_deferred(&self, cx: &App) -> (Value, Option<PosterIo>) {
        let Some(session) = &self.session else {
            return (Value::Null, None);
        };
        let id = &session.project;
        // Its Home poster, else the picture its viewer last showed (kept
        // for every project opened here), else none.
        let (file, _) = crate::poster::files(&self.profile.join("caches").join("thumbnails"), id);
        let (last, _) = crate::poster::last_frame_files(&self.profile, id);
        let poster = PosterIo {
            candidates: [file, last],
            id: id.clone(),
        };
        let this = json!({ "id": id, "name": self.project_name() });
        let projects: Vec<Value> = match self.builtins.settings_me {
            Some(me) => crate::entry::editor_windows(cx)
                .into_iter()
                .filter_map(|(editor, _)| {
                    if editor.entity_id() == me {
                        return Some(this.clone());
                    }
                    let other = editor.read(cx);
                    let session = other.session.as_ref()?;
                    Some(json!({ "id": session.project, "name": other.project_name() }))
                })
                .collect(),
            None => vec![this],
        };
        let path = self.path.as_ref().map(|path| {
            let home = std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(std::path::PathBuf::from);
            match home.as_deref().and_then(|h| path.strip_prefix(h).ok()) {
                Some(rest) => format!("~/{}", rest.display()),
                None => path.display().to_string(),
            }
        });
        let header = json!({ "path": path, "poster": Value::Null, "projects": projects });
        (header, Some(poster))
    }
    /// The header's picker: Settings shows project `id`, so the editor that
    /// has it open takes the window over.
    pub(crate) fn settings_for_project(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.session.as_ref().is_some_and(|s| s.project == id) {
            return;
        }
        let Some((editor, window)) = crate::entry::editor_windows(cx)
            .into_iter()
            .filter(|(e, _)| e.entity_id() != cx.entity_id())
            .find(|(e, _)| e.read(cx).session.as_ref().is_some_and(|s| s.project == id))
        else {
            return;
        };
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| {
                editor.update(cx, |v, cx| {
                    v.builtins.settings_page = Some("project".into());
                    v.show_builtin("settings", window, cx);
                })
            });
        });
    }
    /// This editor is to host Settings: one another editor hosts closes.
    pub(crate) fn take_settings_from_others(&mut self, cx: &mut Context<Self>) {
        self.builtins.settings_me = Some(cx.entity_id());
        let me = cx.entity().downgrade();
        let other = HOST.with(|h| h.borrow_mut().replace(me.clone()));
        if let Some(other) = other
            && other != me
        {
            let _ = other.update(cx, |v, cx| v.close_settings(cx));
        }
    }
    /// The sidebar, search field and back/forward as the page now is
    /// (`settings.sidebar` from the panel).
    pub(crate) fn settings_sidebar(&mut self, input: &Value, _cx: &mut Context<Self>) {
        let Some(chrome) = self.builtins.settings_chrome.clone() else {
            return;
        };
        let sections: Vec<Section> = input["sections"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| {
                Some(Section {
                    id: s["id"].as_str()?.to_owned(),
                    title: s["title"].as_str()?.to_owned(),
                    account_name: (s["id"] == "account")
                        .then(|| input["accountName"].as_str().map(str::to_owned))
                        .flatten(),
                    account_email: (s["id"] == "account")
                        .then(|| input["accountEmail"].as_str().map(str::to_owned))
                        .flatten(),
                    dim: s["dim"].as_bool().unwrap_or(false),
                })
            })
            .collect();
        let active = input["active"].as_str().unwrap_or_default();
        chrome.show(&sections, active);
        chrome.set_search(input["query"].as_str().unwrap_or_default());
        if !active.is_empty() {
            self.builtins.settings_history.visit(active);
            pm_shell::settings_window::remember_section(active);
        }
    }
    /// What the panel is asked to do for `event` (and the runtime to ask).
    pub(crate) fn settings_intent(
        &mut self,
        event: Event,
    ) -> Option<(std::sync::Arc<pm_builtins::Builtins>, Value)> {
        let intent = match event {
            Event::Select(id) => json!({ "select": id }),
            Event::Escape => json!({ "escape": true }),
            Event::Search(query) => json!({ "search": query }),
            Event::Back => match self.builtins.settings_history.back() {
                Some(id) => json!({ "select": id }),
                None => return None,
            },
            Event::Forward => match self.builtins.settings_history.forward() {
                Some(id) => json!({ "select": id }),
                None => return None,
            },
        };
        Some((self.builtins.runtime.clone()?, intent))
    }
}

/// Settings comes forward on `page` (the billing return link brings
/// Settings › Account): in the editor hosting it, else the first one.
pub(crate) fn show_page(page: &'static str, cx: &mut App) {
    let editors = crate::entry::editor_windows(cx);
    let host = HOST.with(|h| h.borrow().clone()).and_then(|w| w.upgrade());
    let Some((editor, window)) = editors
        .iter()
        .find(|(e, _)| host.as_ref().is_some_and(|h| h == e))
        .or(editors.first())
        .cloned()
    else {
        return;
    };
    cx.defer(move |cx| {
        let _ = window.update(cx, |_, window, cx| {
            editor.update(cx, |v, cx| {
                v.builtins.settings_page = Some(page.into());
                v.show_builtin("settings", window, cx);
            })
        });
    });
}
