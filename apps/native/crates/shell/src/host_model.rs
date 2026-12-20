//! Portable shell model: the data the platform host and the GPUI view
//! exchange (commands, menu rows, toolbar status), and the pure helpers
//! around them. No AppKit or Win32 here; both `native` (macOS) and
//! `win::native` (Windows) re-export it.

#[derive(Clone, Debug)]
pub struct Command {
    pub name: String,
    pub args: Vec<serde_json::Value>,
    pub token: Option<u64>,
}

/// A context-menu row. An empty label is a separator.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MenuEntry {
    pub label: String,
    pub command: String,
    /// Shows a checkmark (current state, e.g. the panel's dock).
    pub checked: bool,
    pub enabled: bool,
    pub children: Vec<MenuEntry>,
    /// A section's title (the keyframe menu's "Keyframe"): no action.
    pub header: bool,
    /// The key the menu bar shows for the row's command (`menu::chord_for`).
    pub shortcut: Option<String>,
    /// The command's arguments when they are values rather than a
    /// `command:arg` string (`studio.view`'s `[group, value]`, `new3d`'s
    /// kind): `Command.args` on send.
    pub args: Vec<serde_json::Value>,
}
impl MenuEntry {
    pub fn item(label: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            command: command.into(),
            checked: false,
            enabled: true,
            children: vec![],
            header: false,
            shortcut: None,
            args: vec![],
        }
    }
    /// A section's title row.
    pub fn header(label: impl Into<String>) -> Self {
        Self {
            header: true,
            enabled: false,
            ..Self::item(label, "")
        }
    }
    pub fn submenu(label: impl Into<String>, children: Vec<MenuEntry>) -> Self {
        Self {
            enabled: !children.is_empty(),
            children,
            ..Self::item(label, "")
        }
    }
    pub fn separator() -> Self {
        Self::default()
    }
    pub fn checked(mut self, on: bool) -> Self {
        self.checked = on;
        self
    }
}
/// Snapshot of an editor window's shell state for menus, toolbar and palette.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MenuState {
    /// Window ▸ Panels: id and title.
    pub panels: Vec<(String, String)>,
    /// Active composition layers offered by the command palette (shared:
    /// equal lists compare by pointer, every frame).
    pub palette_layers: crate::integration::Names,
    pub palette_effects: crate::integration::Names,
    pub open: Vec<String>,
    /// Window ▸ Workspace: id, name, built-in (built-ins first).
    pub workspaces: Vec<(String, String, bool)>,
    pub workspace: String,
    pub sidebar: bool,
    pub inspector: bool,
    pub tool: String,
    /// Commands that cannot run now: menu rows dim, the palette omits them.
    pub disabled: std::collections::BTreeSet<String>,
    /// Local workspace history (undo, redo) while the shell owns focus.
    pub workspace_history: [bool; 2],
    pub interface_history: [bool; 2],
    /// Why Add Default Transition is disabled at the current cut.
    pub transition_refusal: Option<String>,
    /// Toggles that are on: their menu rows carry a checkmark.
    pub checked: std::collections::BTreeSet<String>,
    /// Recent projects (library id, name), newest first: the project
    /// name's menu lists them.
    pub recent: Vec<(String, String)>,
}

/// The highest zoom whose layer stays inside Metal's largest drawable.
pub fn zoom_limit(dimensions: [f64; 2], backing: f64) -> f64 {
    8192. / dimensions[0].max(dimensions[1]) / backing
}

/// The Shape tool's variants: id, menu label, symbol.
pub const SHAPES: [(&str, &str, &str); 5] = [
    ("rect", "Rectangle", "square"),
    ("rounded", "Rounded Rectangle", "app"),
    ("ellipse", "Ellipse", "circle"),
    ("polygon", "Polygon", "hexagon"),
    ("star", "Star", "star"),
];

/// The toolbar's Add menu, as v1's "+" beside the tools: media, then the
/// layers that are made by a command, not drawn with a tool. An empty row
/// is a separator.
pub const ADD: [(&str, &str); 6] = [
    ("import", "Import Media…"),
    ("", ""),
    ("newSolid", "New Solid"),
    ("newCamera", "New Camera"),
    ("newAdjustment", "New Adjustment Layer"),
    ("newNull", "New Null Object"),
];
/// Additional rows shown in the toolbar's `+` menu when 3D mode is active
/// (Blender-style lights + the Shift+A 3D Add menu).
pub const ADD_3D: [(&str, &str); 7] = [
    ("", ""),
    ("new3d:point", "Point Light"),
    ("new3d:sun", "Sun Light"),
    ("new3d:spot", "Spot Light"),
    ("new3d:area", "Area Light"),
    ("", ""),
    ("studio.addMenu", "Add 3D Object… (⇧A)"),
];

/// The restored session's front window (its id), while its project has
/// yet to show its first frame: the other restored windows open theirs
/// after it, so the one a person sees opens alone (PM-384). 0: none.
static FRONT_RESTORING: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A restored session's windows are still joining their tab groups: a
/// window's visibility says nothing yet about which tab the person sees.
static RESTORE_ARRANGING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn set_restore_arranging(arranging: bool) {
    RESTORE_ARRANGING.store(arranging, std::sync::atomic::Ordering::Release);
}
/// Whether restored windows are still joining their tab groups.
pub fn restore_arranging() -> bool {
    RESTORE_ARRANGING.load(std::sync::atomic::Ordering::Acquire)
}
pub fn set_front_restoring(id: Option<u64>) {
    FRONT_RESTORING.store(id.unwrap_or(0), std::sync::atomic::Ordering::Release);
}
/// The front window still opening its restored project, if one is.
pub fn front_restoring() -> Option<u64> {
    Some(FRONT_RESTORING.load(std::sync::atomic::Ordering::Acquire)).filter(|id| *id != 0)
}

/// The export activity shown in the toolbar. An absent activity means idle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportActivity {
    pub percent: Option<u8>,
    pub count: usize,
}

impl ExportActivity {
    /// The Export item's title for this activity.
    pub fn title(self) -> String {
        match (self.percent, self.count) {
            (Some(percent), _) => format!("Exporting {percent}%"),
            (None, count) if count > 1 => format!("Exporting ({count})…"),
            (None, _) => "Exporting…".into(),
        }
    }

    /// The Export item's tooltip for this activity.
    pub fn tooltip(self) -> String {
        let progress = match self.percent {
            Some(percent) => format!("Exporting · {percent}%"),
            None => "Exporting…".into(),
        };
        let count = if self.count > 1 {
            format!(" · {} exports", self.count)
        } else {
            String::new()
        };
        format!("{progress}{count} — Click to view Export")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtensionToolbarMod {
    pub target: String,
    pub hidden: Option<bool>,
    pub label: Option<String>,
    pub icon: Option<String>,
    pub tooltip: Option<String>,
    pub badge: Option<String>,
    pub order: Option<i32>,
    /// "tools": the tool commands its segments show, in order.
    pub segments: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionAddMenuItem {
    pub id: String,
    pub label: String,
    pub icon: Option<String>,
    pub section: Option<String>,
    pub tooltip: Option<String>,
    pub command: String,
}

/// Layer 1: a window toolbar item contributed by a v4 extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionToolbarItem {
    pub id: String,
    pub label: String,
    pub icon: Option<String>,
    pub tooltip: String,
    pub active: bool,
    pub badge: Option<String>,
    pub command: String,
    pub zone: String,
    pub order: i32,
    pub variant: String,
    pub disabled: bool,
    pub menu: Vec<ExtensionMenuItem>,
    /// Items sharing a group draw as one capsule of segments (Final Cut's
    /// toolbar clusters), in order.
    pub group: Option<String>,
    /// `"panels.<id>"`: lit while that panel is in the window.
    pub state_key: Option<String>,
}

/// Layer 1: a macOS menu bar item contributed by a v4 extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionMenuItem {
    pub separator: bool,
    pub label: String,
    pub icon: Option<String>,
    pub key: Option<String>,
    pub checked: bool,
    pub disabled: bool,
    pub command: Option<String>,
    pub submenu: Vec<ExtensionMenuItem>,
}

/// Layer 1: a group of menu items targeting a top-level macOS menu name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionMenuSection {
    pub menu_name: String,
    pub items: Vec<ExtensionMenuItem>,
}

/// Status for the co-editing chip, project tab and Agent tooltip.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentStatus {
    pub working: bool,
    pub attention: bool,
    pub unread: bool,
    pub failed: bool,
    /// The run in view's last turn was stopped by the person.
    pub stopped: bool,
    /// `m:ss` of the run in view, for the tooltip.
    pub elapsed: Option<String>,
    pub background: usize,
    pub progress: Option<String>,
    pub additional_runs: usize,
    pub paused: bool,
    pub held: bool,
    pub undo_document: Option<u64>,
    pub undo_available: bool,
    pub undo_feedback: Option<&'static str>,
}
impl AgentStatus {
    pub const UNDOING: &'static str = "Undoing…";
    pub const UNDONE: &'static str = "Undone";
    pub fn tooltip(&self) -> String {
        if self.attention {
            "Agent needs your answer".into()
        } else if self.failed {
            "Agent run failed".into()
        } else if self.stopped && !self.working {
            "Agent run stopped".into()
        } else if self.unread {
            "Agent finished · unread reply".into()
        } else if self.working {
            match &self.elapsed {
                Some(e) => format!("Agent is working · {e}"),
                None => "Agent is working".into(),
            }
        } else {
            "Ask the Agent".into()
        }
    }
}
/// The toolbar's task pill (v1's TaskPill, which showed imports): a ring
/// filling with the share done and its percentage, a turning arc while the
/// share is unknown, a check and "Done" once it ends; its menu says what
/// runs and offers Cancel.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskStatus {
    /// "Importing 3 of 12"; empty: no task, the pill hides.
    pub title: String,
    /// The file being read.
    pub detail: String,
    /// The share done (0 to 1), when known.
    pub progress: Option<f32>,
    pub finished: bool,
    /// The Cancel row's label and command, while it can be cancelled.
    pub cancel: Option<(String, String)>,
}
impl TaskStatus {
    /// The pill's own text: the share done, or "Done".
    pub fn pill(&self) -> String {
        if self.finished {
            "Done".into()
        } else {
            self.progress
                .map(|p| format!("{}%", (p.clamp(0., 1.) * 100.).round() as u32))
                .unwrap_or_default()
        }
    }
    /// What VoiceOver and the tooltip say.
    pub fn spoken(&self) -> String {
        if self.finished {
            return "Tasks finished".into();
        }
        match self.progress {
            Some(_) => format!("{}, {}", self.title, self.pill()),
            None => self.title.clone(),
        }
    }
}

/// Toolbar subtitle for a document: `Saving…` while a save runs, else
/// `Edited` when there are unsaved changes, else nothing.
#[derive(Clone, Debug)]
pub enum FlowchartRow {
    Heading(String),
    Empty(String),
    Composition {
        id: String,
        name: String,
        current: bool,
    },
}
pub fn document_subtitle(edited: bool, saving: bool) -> &'static str {
    if saving {
        "Saving…"
    } else if edited {
        "Edited"
    } else {
        ""
    }
}

#[derive(Clone, Default)]
pub(crate) struct NativePanelGeometry {
    pub bodies: Vec<(String, crate::layout::Rect)>,
    pub clips: Vec<(String, crate::layout::Rect)>,
    pub fades: Vec<(String, [f64; 2])>,
}

/// A command the shell carries out inside the key press that asked for it
/// (see `Host::effects`): the command palette, so typing straight after its
/// shortcut is never lost.
pub fn opens_in_place(command: &str) -> bool {
    command == "palette"
}

/// The project name's menu in the bar (one project per window): Home, Open,
/// New Project, a new window, Recent (names only, the one shown left out),
/// Rename, Show in Finder and Close Project, which closes to Home.
pub fn project_menu_entries(current: &str, recent: &[(String, String)]) -> Vec<MenuEntry> {
    project_menu_entries_with(current, recent, None)
}
/// Powermove's project menu, as `chrome.toolbar.projectMenu` items.
fn default_project_menu() -> Vec<serde_json::Value> {
    use serde_json::json;
    vec![
        json!({"builtin": "home"}),
        json!({"builtin": "open"}),
        json!({"builtin": "newProject"}),
        json!({"builtin": "newWindow"}),
        json!({"separator": true}),
        json!({"builtin": "recent"}),
        json!({"separator": true}),
        json!({"builtin": "rename"}),
        json!({"builtin": "revealInFinder"}),
        json!({"separator": true}),
        json!({"builtin": "close"}),
    ]
}
/// The project name's menu with `chrome.toolbar.projectMenu` applied: its
/// own items (builtins, separators, custom commands) and the Recent block's
/// visibility and length. `None` is Powermove's menu.
pub fn project_menu_entries_with(
    current: &str,
    recent: &[(String, String)],
    menu: Option<&crate::control_plane::ProjectMenuOverride>,
) -> Vec<MenuEntry> {
    let count = menu
        .and_then(|m| m.recent_count)
        .map_or(PROJECT_MENU_RECENT, usize::from);
    let show_recent = menu.and_then(|m| m.recent) != Some(false);
    let defaults;
    let items: &[serde_json::Value] = match menu.and_then(|m| m.items.as_ref()) {
        Some(items) => items,
        None => {
            defaults = default_project_menu();
            &defaults
        }
    };
    let separator = |entries: &mut Vec<MenuEntry>| {
        // Never a leading or a doubled separator.
        if entries.last().is_some_and(|e: &MenuEntry| !e.label.is_empty()) {
            entries.push(MenuEntry::separator());
        }
    };
    let mut entries = Vec::new();
    for item in items {
        if item.get("separator").and_then(serde_json::Value::as_bool) == Some(true) {
            separator(&mut entries);
            continue;
        }
        let label = item.get("label").and_then(serde_json::Value::as_str);
        if let Some(builtin) = item.get("builtin").and_then(serde_json::Value::as_str) {
            let (default_label, command) = match builtin {
                "home" => ("Home", "projects"),
                "open" => ("Open…", "open"),
                "newProject" => ("New Project", "newProject"),
                "newWindow" => ("New Window", "newWindow"),
                "rename" => ("Rename Project…", "renameProject"),
                "revealInFinder" => ("Show in Finder", "revealProject"),
                "projectSettings" => ("Project Settings…", "projectSettings"),
                "export" => ("Export…", "export"),
                "close" => ("Close Project", "closeProject"),
                "recent" => {
                    let others: Vec<&(String, String)> = recent
                        .iter()
                        .filter(|(_, name)| name != current)
                        .take(count)
                        .collect();
                    if show_recent && !others.is_empty() {
                        entries.push(MenuEntry {
                            enabled: false,
                            ..MenuEntry::item(label.unwrap_or("Recent").to_owned(), "")
                        });
                        for (id, name) in others {
                            entries.push(MenuEntry::item(
                                name.clone(),
                                format!("openRecentProject:{id}"),
                            ));
                        }
                    }
                    continue;
                }
                _ => continue,
            };
            entries.push(MenuEntry::item(label.unwrap_or(default_label).to_owned(), command));
            continue;
        }
        if let (Some(label), Some(command)) =
            (label, item.get("command").and_then(serde_json::Value::as_str))
            && pm_design::is_protected_command(command).is_none()
        {
            entries.push(MenuEntry::item(label.to_owned(), command.to_owned()));
        }
    }
    while entries.last().is_some_and(|e| e.label.is_empty()) {
        entries.pop();
    }
    entries
}
/// How many recent projects the name's menu lists.
pub const PROJECT_MENU_RECENT: usize = 5;

/// Where a row of the chooser stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Harness,
    Heading,
    Model,
    Effort,
    Action,
    /// One quiet line in the compact card (signed out, couldn't start).
    Status,
    /// Add a provider…: the "+" tile at the foot of the rail.
    Add,
}
impl Part {
    fn of(kind: &str) -> Option<Self> {
        Some(match kind {
            "harness" => Self::Harness,
            "heading" => Self::Heading,
            "model" => Self::Model,
            "effort" => Self::Effort,
            "action" => Self::Action,
            "status" => Self::Status,
            "add" => Self::Add,
            _ => return None,
        })
    }
}

/// One row as the panel sent it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub part: Option<Part>,
    pub label: String,
    pub detail: String,
    pub icon: Option<String>,
    pub checked: bool,
    pub default: bool,
    pub disabled: bool,
    pub stays: bool,
}

/// `[[label, value], …]` as the panel sends the usage monitor.
fn pairs(list: &serde_json::Value) -> Vec<(String, String)> {
    list.as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|f| Some((f[0].as_str()?.to_owned(), f[1].as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}
/// Which of the pill's two menus the panel shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Menu {
    /// The model picker: the rail and the searchable card of models.
    #[default]
    Models,
    /// The reasoning menu: the model's levels, one short list.
    Effort,
}
/// The menu's rows, from the panel's request.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spec {
    pub rows: Vec<Row>,
    pub menu: Menu,
    /// The usage monitor at the model card's foot (Aero's credits, plan and
    /// reset day), as (label, value); none until the backend reports them.
    pub usage: Vec<(String, String)>,
    pub placeholder: String,
}
impl Spec {
    pub fn from_request(input: &serde_json::Value) -> Self {
        let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_owned();
        let rows = input["options"]
            .as_array()
            .map(|options| {
                options
                    .iter()
                    .map(|o| Row {
                        part: o["kind"].as_str().and_then(Part::of),
                        label: text(&o["label"]),
                        detail: text(&o["detail"]),
                        icon: o["icon"].as_str().map(str::to_owned),
                        checked: o["checked"] == true,
                        default: o["default"] == true,
                        disabled: o["disabled"] == true,
                        stays: o["stays"] == true,
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            rows,
            menu: if input["menu"] == "effort" {
                Menu::Effort
            } else {
                Menu::Models
            },
            usage: pairs(&input["usage"]),
            placeholder: text(&input["placeholder"]),
        }
    }
    /// The list's rows for `query`, in order. The reasoning menu lists its
    /// levels. The model card: a heading stands only over rows that match; a
    /// disabled heading (a source coming later) shows only while nothing is
    /// searched.
    pub fn listed(&self, query: &str) -> Vec<usize> {
        if self.menu == Menu::Effort {
            return self.of(Part::Effort).map(|(i, _)| i).collect();
        }
        let query = query.trim().to_lowercase();
        let mut out = vec![];
        let mut heading: Option<usize> = None;
        for (i, row) in self.rows.iter().enumerate() {
            match row.part {
                Some(Part::Heading) => {
                    heading = Some(i);
                    if row.disabled && query.is_empty() {
                        out.push(i);
                        heading = None;
                    }
                }
                Some(Part::Model)
                    if query.is_empty() || row.label.to_lowercase().contains(&query) =>
                {
                    out.extend(heading.take());
                    out.push(i);
                }
                _ => {}
            }
        }
        out
    }
    /// The model rows ⌘1…⌘9 choose, in listed order.
    pub fn numbered(&self, query: &str) -> Vec<usize> {
        if self.menu == Menu::Effort {
            return vec![];
        }
        self.listed(query)
            .into_iter()
            .filter(|&i| self.rows[i].part == Some(Part::Model) && !self.rows[i].disabled)
            .take(9)
            .collect()
    }
    /// The list after `next` is the same list (the same harness chosen): a
    /// model or a level picked in it keeps the list's scroll position.
    pub fn keeps_place(&self, next: &Spec) -> bool {
        let harness = |spec: &Spec| {
            spec.of(Part::Harness)
                .find(|(_, r)| r.checked)
                .map(|(_, r)| r.label.clone())
        };
        harness(self).is_some() && harness(self) == harness(next)
    }
    pub(crate) fn of(&self, part: Part) -> impl Iterator<Item = (usize, &Row)> {
        self.rows
            .iter()
            .enumerate()
            .filter(move |(_, r)| r.part == Some(part))
    }
}



/// The toolbar's tool segments: command, symbol, label.
pub const TOOLS: [(&str, &str, &str); 8] = [
    ("toolSelect", "cursorarrow", "Select (V)"),
    ("toolAnchor", "scope", "Anchor (Y)"),
    ("toolShape", "square.on.circle", "Shape (Q)"),
    ("toolPen", "pencil.tip", "Pen (G)"),
    ("toolText", "textformat", "Text (⌘T)"),
    ("toolHand", "hand.raised", "Hand (H)"),
    ("toolZoom", "magnifyingglass", "Zoom (Z)"),
    ("toolRotate", "rotate.right", "Rotate (W)"),
];
/// How many leading entries the toolbar shows without a tools mod.
pub const STOCK_TOOLS: usize = 5;
/// The vector-editing tool segments the group swaps to in vector mode.
pub const VECTOR_TOOLS: [(&str, &str, &str); 4] = [
    ("toolEditPoints", "cursorarrow", "Move Points"),
    ("toolPen", "pencil.tip", "Pen (P)"),
    ("toolBend", "vector.bend", "Bend"),
    ("toolCut", "scissors", "Cut"),
];
pub const SHAPE_SEGMENT: isize = 2;
/// A toolbar tool segment's width, before its optional menu indicator.
pub const TOOL_SEGMENT: f64 = 34.;
/// The toolbar's symbol buttons: name (a `TOOLBAR` slot, whose index is the
/// item's tag), symbol, label.
pub const TOOLBAR_BUTTONS: [(&str, &str, &str); 4] = [
    ("agent", "sparkles", "Agent"),
    ("export", "square.and.arrow.up", "Export"),
    ("panelLibrary", "square.grid.2x2", "Panels"),
    ("settings", "gearshape", "Settings"),
];
/// The toolbar's slots. Home and the tabs lead; the tools and Add stand in
/// the middle between two flexible spaces; the task pill (only while a task
/// runs), Agent, Export, a space, then Panels and Settings trail.
pub const TOOLBAR: [&str; 9] = [
    "home",
    "title",
    "tools",
    "add",
    "tasks",
    "agent",
    "export",
    "panelLibrary",
    "settings",
];
/// The toolbar's items in order, `TOOLBAR` slots or a spacer.
pub const TOOLBAR_ORDER: [&str; 12] = [
    "title",
    FLEXIBLE,
    "tools",
    "add",
    FLEXIBLE,
    "tasks",
    SPACE,
    "agent",
    "export",
    SPACE,
    "panelLibrary",
    "settings",
];
pub const FLEXIBLE: &str = "\u{0}flexible";
pub const SPACE: &str = "\u{0}space";

/// The tab spec shared with panel stacks (`pm_design::tab`), in AppKit's units.
/// Widest a project tab grows; its title truncates in the middle.
pub const TAB_MAX: f64 = pm_design::tab::MAX as f64;
/// How far above or below the strip a dragged tab tears off into a window.
pub const TAB_TEAR: f64 = 36.;
/// How far down from a window's top edge its tab strip takes a dropped tab:
/// the toolbar's height.
pub const STRIP_REACH: f64 = 52.;
/// Narrowest a long title's tab gets: enough of a name to tell projects apart.
pub const TAB_MIN: f64 = pm_design::tab::MIN as f64;
/// Between the strip's cells.
pub const TAB_GAP: f64 = pm_design::tab::GAP as f64;
/// A cell's corner, concentric with the toolbar's glass.
pub const TAB_RADIUS: f64 = 8.;
/// A title stands this far inside each end of its tab.
pub const TAB_PAD: f64 = pm_design::tab::PAD as f64;
/// An edited project's dot before its title, and the space after the dot.
pub const TAB_DOT: f64 = 6.;
pub const TAB_DOT_GAP: f64 = 6.;
/// The close button: its side, how far it stands from the tab's trailing
/// end, how far it slides in, and how much of the title fades out before it.
pub const TAB_CLOSE: f64 = pm_design::tab::CLOSE as f64;
pub const TAB_CLOSE_PAD: f64 = pm_design::tab::CLOSE_PAD as f64;
pub const TAB_CLOSE_SLIDE: f64 = pm_design::tab::CLOSE_SLIDE as f64;
pub const TAB_FADE: f64 = pm_design::tab::FADE as f64;
/// Where the strip starts before the toolbar has laid it out (after the
/// window buttons), the tools' width before they exist, and the clear space
/// kept between the strip and the tools.
pub const TAB_LEADING: f64 = 92.;
pub const TAB_CLEAR: f64 = 16.;
/// How far the pointer travels on a tab before it is a drag, not a click.
pub const TAB_DRAG_SLOP: f64 = 4.;
/// The menu indicator's width reserved beside a segment's glyph.
pub const SEGMENT_MENU_INDICATOR: f64 = 12.;
