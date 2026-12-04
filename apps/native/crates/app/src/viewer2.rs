//! Viewer 2: output mastering switch (SDR / PQ / HLG), engine-drawn locked
//! overlays (safe areas, guides), a popout viewer window and the View-menu
//! items for them. Everything here is main-thread AppKit glue; pixels,
//! overlays and output transforms are drawn by engine-service in its final
//! display pass, never by GPUI.
use crate::session::Controller;
#[cfg(target_os = "macos")]
use foreign_types::ForeignType;
use gpui::{App, Context, WeakEntity};
#[cfg(target_os = "macos")]
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained,
    runtime::AnyObject, sel,
};
#[cfg(target_os = "macos")]
use objc2_app_kit::{
    NSBackingStoreType, NSMenu, NSMenuDelegate, NSMenuItem, NSView, NSWindow, NSWindowStyleMask,
};
#[cfg(target_os = "macos")]
use objc2_foundation::{NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use pm_engine_service::{Channels, MediaMode, OverlayGeometry, OverlayLine, color::Mastering};
use std::{cell::RefCell, rc::Rc};

/// The viewer's output transform. SDR keeps the default extended-linear P3
/// layer (EDR values preserved); PQ and HLG relabel the layer BT.2100 and
/// apply the engine's explicit mastering transform.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OutputMode {
    #[default]
    Sdr,
    /// An HDR project's light in the EDR layer, up to the display's headroom.
    Edr,
    Pq,
    Hlg,
}
/// Explicit mastering peaks (nits) of an SDR project; an HDR project's come
/// from the project. Dynamic display headroom never edits authored light; it
/// is telemetry for WindowServer's display mapping.
pub const SOURCE_PEAK: f32 = 1000.;
pub const TARGET_PEAK: f32 = 1000.;
impl OutputMode {
    pub const ALL: [OutputMode; 4] = [
        OutputMode::Sdr,
        OutputMode::Edr,
        OutputMode::Pq,
        OutputMode::Hlg,
    ];
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "sdr" | "linear" | "p3" => Some(Self::Sdr),
            "edr" => Some(Self::Edr),
            "pq" | "hdr10" | "st2084" => Some(Self::Pq),
            "hlg" => Some(Self::Hlg),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Sdr => "sdr",
            Self::Edr => "edr",
            Self::Pq => "pq",
            Self::Hlg => "hlg",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Sdr => "SDR (Extended Linear P3)",
            Self::Edr => "HDR EDR (Extended Linear P3)",
            Self::Pq => "HDR PQ (BT.2100)",
            Self::Hlg => "HDR HLG (BT.2100)",
        }
    }
    pub fn mastering(self) -> Mastering {
        match self {
            Self::Sdr => Mastering::LinearP3,
            Self::Edr => Mastering::Edr,
            Self::Pq => Mastering::Pq {
                source_peak: SOURCE_PEAK,
                target_peak: TARGET_PEAK,
            },
            Self::Hlg => Mastering::Hlg {
                source_peak: SOURCE_PEAK,
                target_peak: TARGET_PEAK,
            },
        }
    }
    /// `PM_NATIVE_VIEWER_OUTPUT=sdr|pq|hlg` selects the launch mode (verification).
    pub fn from_env() -> Self {
        std::env::var("PM_NATIVE_VIEWER_OUTPUT")
            .ok()
            .and_then(|s| Self::parse(&s))
            .unwrap_or_default()
    }
}

/// SMPTE ST 2046-1 safe areas: action safe 93 %, title safe 90 % of each axis.
pub const ACTION_SAFE: f32 = 0.93;
pub const TITLE_SAFE: f32 = 0.90;
/// Linear P3 RGBA. Neutral grey safe areas, accent-blue guides; both partly
/// transparent so the picture stays readable under them.
const SAFE_COLOR: [f32; 4] = [0.75, 0.75, 0.75, 0.7];
/// How long the outline waits for its picture at most: past it, the
/// picture is not coming in sync (a failed frame, a hidden viewer).
const GIZMO_WAIT_AT_MOST: std::time::Duration = std::time::Duration::from_secs(1);
const GUIDE_COLOR: [f32; 4] = [0.05, 0.35, 1.0, 0.7];

/// A look's guide paint (sRGB) as the engine's linear P3, at the stock
/// alpha so the picture reads through; `stock` when the look sets none.
fn guide_paint(paint: Option<u32>, stock: [f32; 4]) -> [f32; 4] {
    let Some(rgb) = paint else { return stock };
    let linear = |s: u32| {
        let v = ((rgb >> s) & 255) as f32 / 255.;
        if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    let (r, g, b) = (linear(16), linear(8), linear(0));
    [
        0.822_462 * r + 0.177_538 * g,
        0.033_194 * r + 0.966_806 * g,
        0.017_083 * r + 0.072_397 * g + 0.910_520 * b,
        stock[3],
    ]
}
fn rect(lines: &mut Vec<OverlayLine>, scale: f32, color: [f32; 4]) {
    let (a, b) = ((1. - scale) / 2., (1. + scale) / 2.);
    for ends in [[a, a, b, a], [b, a, b, b], [b, b, a, b], [a, b, a, a]] {
        lines.push(OverlayLine { ends, color });
    }
}
/// Normalized to the content viewport, so they register with the picture at
/// any zoom, size or display (the engine draws them in the same pass). The
/// viewer scope's `materials.guides` colours them, in both viewers.
pub fn overlay_lines(
    safe: bool,
    guides: bool,
    look: &pm_design::look::materials::Guides,
) -> Vec<OverlayLine> {
    let mut lines = vec![];
    let safe_color = guide_paint(look.safe, SAFE_COLOR);
    let guide_color = guide_paint(look.color, GUIDE_COLOR);
    if safe {
        rect(&mut lines, ACTION_SAFE, safe_color);
        rect(&mut lines, TITLE_SAFE, safe_color);
    }
    if guides {
        for third in [1. / 3., 2. / 3.] {
            lines.push(OverlayLine {
                ends: [third, 0., third, 1.],
                color: guide_color,
            });
            lines.push(OverlayLine {
                ends: [0., third, 1., third],
                color: guide_color,
            });
        }
        // Centre cross, 4 % of each axis.
        lines.push(OverlayLine {
            ends: [0.48, 0.5, 0.52, 0.5],
            color: guide_color,
        });
        lines.push(OverlayLine {
            ends: [0.5, 0.48, 0.5, 0.52],
            color: guide_color,
        });
    }
    lines
}
/// The Resolution pop-up (Preview Resolution), read from the same view state
/// the panel writes. The engine renders at it; `Auto` adapts while playing.
pub fn engine_quality(chosen: pm_panel_viewerchrome::state::Quality) -> pm_engine_service::Quality {
    use pm_engine_service::Quality as Q;
    use pm_panel_viewerchrome::state::Quality as Chosen;
    match chosen {
        Chosen::Auto => Q::Auto,
        Chosen::Full => Q::Full,
        Chosen::Half => Q::Half,
        Chosen::Quarter => Q::Quarter,
    }
}

/// Menu tags. Stable: automation names the same actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Output(OutputMode),
    /// View › Channels: what the viewer shows of the picture.
    Channels(Channels),
    Rulers,
    Grid,
    ClearGuides,
    LockGuides,
    Snapping,
    SafeAreas,
    Guides,
    Popout,
    Media(MediaMode),
    ToggleProxies,
    ApplyLut,
    /// An index of [`crate::colour::CAMERA_LOGS`], or the file's own reading.
    Interpret(Option<usize>),
    /// The Interpret Footage sheet: every member of the clip's colour reading.
    InterpretFootage,
    CleanAperture,
    RenderSelection,
    KeepRendered,
    DeleteRendered,
    Skimming,
    AudioSkimming,
}
/// View › Channels, in the order of the menu, with their palette commands
/// and After Effects' keys (⌥1 to ⌥4; the overlay ⌥5).
pub const CHANNELS: [(Channels, &str, &str); 7] = [
    (Channels::Rgb, "RGB", "viewer.showRGB"),
    (Channels::Red, "Red", "viewer.showRed"),
    (Channels::Green, "Green", "viewer.showGreen"),
    (Channels::Blue, "Blue", "viewer.showBlue"),
    (Channels::Alpha, "Alpha", "viewer.showAlpha"),
    (
        Channels::AlphaOverlay,
        "Alpha Overlay",
        "viewer.showAlphaOverlay",
    ),
    (
        Channels::RangeOverlay,
        "Over-Range and Out-of-Gamut",
        "viewer.showRangeOverlay",
    ),
];
/// View › Viewer Media, in the order of the menu.
const MEDIA_MODES: [(MediaMode, &str); 4] = [
    (MediaMode::Automatic, "Automatic"),
    (MediaMode::Originals, "Originals"),
    (MediaMode::ProxyPreferred, "Proxy Preferred"),
    (MediaMode::ProxyOnly, "Proxy Only"),
];
impl Action {
    /// Every action the View menu can hold; an item's tag is its place here.
    /// New actions go at the end, so earlier tags stay as they are.
    const ALL: [Action; 40] = [
        Action::Output(OutputMode::Sdr),
        Action::Output(OutputMode::Pq),
        Action::Output(OutputMode::Hlg),
        Action::SafeAreas,
        Action::Guides,
        Action::Popout,
        Action::Media(MediaMode::Automatic),
        Action::Media(MediaMode::Originals),
        Action::Media(MediaMode::ProxyPreferred),
        Action::Media(MediaMode::ProxyOnly),
        Action::ToggleProxies,
        Action::Output(OutputMode::Edr),
        Action::ApplyLut,
        Action::Interpret(None),
        Action::Interpret(Some(0)),
        Action::Interpret(Some(1)),
        Action::Interpret(Some(2)),
        Action::Interpret(Some(3)),
        Action::Interpret(Some(4)),
        Action::Interpret(Some(5)),
        Action::CleanAperture,
        Action::RenderSelection,
        Action::KeepRendered,
        Action::DeleteRendered,
        Action::Skimming,
        Action::AudioSkimming,
        Action::InterpretFootage,
        Action::Channels(Channels::Rgb),
        Action::Channels(Channels::Red),
        Action::Channels(Channels::Green),
        Action::Channels(Channels::Blue),
        Action::Channels(Channels::Alpha),
        Action::Channels(Channels::AlphaOverlay),
        Action::Channels(Channels::RangeOverlay),
        Action::Rulers,
        Action::Grid,
        Action::ClearGuides,
        Action::LockGuides,
        Action::Snapping,
        Action::Interpret(Some(6)),
    ];
    fn tag(self) -> isize {
        Self::ALL.iter().position(|a| *a == self).unwrap() as isize
    }
    fn from_tag(tag: isize) -> Option<Self> {
        usize::try_from(tag)
            .ok()
            .and_then(|i| Self::ALL.get(i).copied())
    }
}

#[cfg(target_os = "macos")]
mod menu {
    use super::*;
struct MenuIvars {
    actions: async_channel::Sender<Action>,
}
define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PMNativeViewerMenuTarget"]
    #[ivars = MenuIvars]
    struct MenuTarget;
    impl MenuTarget {
        #[unsafe(method(act:))]
        fn act(&self, sender: &NSMenuItem) {
            if let Some(action) = Action::from_tag(sender.tag()) {
                let _ = self.ivars().actions.try_send(action);
            }
        }
    }
);

/// `SEL *` out-parameter of `menuHasKeyEquivalent:forEvent:target:action:`.
#[repr(transparent)]
struct SelOut(*mut std::ffi::c_void);
unsafe impl objc2::encode::Encode for SelOut {
    const ENCODING: objc2::encode::Encoding =
        objc2::encode::Encoding::Pointer(&objc2::encode::Encoding::Sel);
}
define_class!(
    /// The Skimming menu shows its shortcuts (⌥S, ⌥⇧S) without matching
    /// them: the shell's chord resolver owns them, so in a text field ⌥S
    /// still types.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PMNativeSkimMenuDelegate"]
    struct DisplayOnly;
    unsafe impl NSObjectProtocol for DisplayOnly {}
    unsafe impl NSMenuDelegate for DisplayOnly {
        #[unsafe(method(menuHasKeyEquivalent:forEvent:target:action:))]
        fn has_key_equivalent(
            &self,
            _: &NSMenu,
            _: &objc2_app_kit::NSEvent,
            _: *mut *mut AnyObject,
            _: SelOut,
        ) -> bool {
            false
        }
    }
);

struct Menu {
    _target: Retained<MenuTarget>,
    _skim_delegate: Option<Retained<DisplayOnly>>,
    items: Vec<(Action, Retained<NSMenuItem>)>,
    controllers: Vec<WeakEntity<Controller>>,
}
thread_local! { static MENU: RefCell<Option<Menu>> = const { RefCell::new(None) }; }

/// Adds a "Viewer" section to the shell's View menu (AppKit, like the Undo
/// label update). The shell's menu model stays unchanged; when the shell grows
/// these commands, this glue is removed.
pub fn install(entity: &gpui::Entity<Controller>, cx: &mut App) {
    let weak = entity.downgrade();
    let first = MENU.with(|m| m.borrow().is_none());
    if first {
        let mtm = MainThreadMarker::new().unwrap();
        let (tx, rx) = async_channel::unbounded();
        let target: Retained<MenuTarget> = unsafe {
            msg_send![
                super(MenuTarget::alloc(mtm).set_ivars(MenuIvars { actions: tx })),
                init
            ]
        };
        let (items, skim_delegate) = match view_menu(mtm) {
            Some(view) => add_section(mtm, &view, &target),
            None => (vec![], None),
        };
        // The shell builds the menu bar again when a mod renames its words
        // or the keymap changes: the section goes back into the new View menu.
        pm_shell::on_menus_installed(Box::new(reinstall_section));
        MENU.with(|m| {
            *m.borrow_mut() = Some(Menu {
                _target: target,
                _skim_delegate: skim_delegate,
                items,
                controllers: vec![],
            })
        });
        cx.spawn(async move |cx| {
            while let Ok(action) = rx.recv().await {
                cx.update(|cx| {
                    if let Some(c) = focused(cx) {
                        c.update(cx, |v, cx| v.viewer_action(action, cx));
                    }
                });
            }
        })
        .detach();
    }
    MENU.with(|m| {
        if let Some(m) = &mut *m.borrow_mut() {
            m.controllers.push(weak);
        }
    });
    // The checkmarks say the choice from the start: it may have loaded
    // before this menu existed, and they were only set when it changed.
    let skimming = entity.read(cx).skimming;
    update_skim_checks(skimming.on, skimming.audio);
}
/// The Viewer section of View: output, media, channels, guides, rendering,
/// Skimming and interpretation. Returns the items whose checks follow state.
fn add_section(
    mtm: MainThreadMarker,
    view: &NSMenu,
    target: &MenuTarget,
) -> (Vec<(Action, Retained<NSMenuItem>)>, Option<Retained<DisplayOnly>>) {
    let mut items = vec![];
    let mut skim_delegate = None;
    view.addItem(&NSMenuItem::separatorItem(mtm));
    let output =
        NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Viewer Output"));
    for mode in OutputMode::ALL {
        let item = menu_item(mtm, mode.label(), Action::Output(mode), &target, "");
        output.addItem(&item);
        items.push((Action::Output(mode), item));
    }
    let parent = menu_item(
        mtm,
        "Viewer Output",
        Action::Output(OutputMode::Sdr),
        &target,
        "",
    );
    unsafe { parent.setAction(None) };
    parent.setSubmenu(Some(&output));
    view.addItem(&parent);
    let media =
        NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Viewer Media"));
    for (mode, label) in MEDIA_MODES {
        let item = menu_item(mtm, label, Action::Media(mode), &target, "");
        media.addItem(&item);
        items.push((Action::Media(mode), item));
    }
    let parent = menu_item(
        mtm,
        "Viewer Media",
        Action::Media(MediaMode::Automatic),
        &target,
        "",
    );
    unsafe { parent.setAction(None) };
    parent.setSubmenu(Some(&media));
    view.addItem(&parent);
    let channels =
        NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Channels"));
    for (mode, label, _) in CHANNELS {
        let item = menu_item(mtm, label, Action::Channels(mode), &target, "");
        channels.addItem(&item);
        items.push((Action::Channels(mode), item));
    }
    let parent = menu_item(
        mtm,
        "Channels",
        Action::Channels(Channels::Rgb),
        &target,
        "",
    );
    unsafe { parent.setAction(None) };
    parent.setSubmenu(Some(&channels));
    view.addItem(&parent);
    for (label, action) in [
        ("Toggle Proxies", Action::ToggleProxies),
        ("Show Rulers", Action::Rulers),
        ("Show Grid", Action::Grid),
        ("Clear Guides", Action::ClearGuides),
        GUIDE_TOGGLES[0],
        GUIDE_TOGGLES[1],
        ("Show Safe Areas", Action::SafeAreas),
        ("Show Guides", Action::Guides),
        ("Popout Viewer", Action::Popout),
    ] {
        let item = menu_item(mtm, label, action, &target, "");
        view.addItem(&item);
        items.push((action, item));
    }
    view.addItem(&NSMenuItem::separatorItem(mtm));
    for (label, action) in [
        ("Render Selection", Action::RenderSelection),
        ("Keep Rendered", Action::KeepRendered),
        ("Delete Rendered Frames", Action::DeleteRendered),
    ] {
        view.addItem(&menu_item(mtm, label, action, &target, ""));
    }
    view.addItem(&NSMenuItem::separatorItem(mtm));
    let skim = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Skimming"));
    let display_only: Retained<DisplayOnly> =
        unsafe { msg_send![DisplayOnly::alloc(mtm), init] };
    skim.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(
        &*display_only,
    )));
    for (label, action, shift) in [
        ("Skimming", Action::Skimming, false),
        ("Audio Skimming", Action::AudioSkimming, true),
    ] {
        let item = menu_item(mtm, label, action, &target, "s");
        let mut mask = objc2_app_kit::NSEventModifierFlags::Option;
        if shift {
            mask |= objc2_app_kit::NSEventModifierFlags::Shift;
        }
        item.setKeyEquivalentModifierMask(mask);
        skim.addItem(&item);
        items.push((action, item));
    }
    let parent = menu_item(mtm, "Skimming", Action::Skimming, &target, "");
    unsafe { parent.setAction(None) };
    parent.setSubmenu(Some(&skim));
    view.addItem(&parent);
    skim_delegate = Some(display_only);
    view.addItem(&NSMenuItem::separatorItem(mtm));
    view.addItem(&menu_item(mtm, "Apply LUT…", Action::ApplyLut, &target, ""));
    view.addItem(&menu_item(
        mtm,
        "Interpret Footage…",
        Action::InterpretFootage,
        &target,
        "",
    ));
    let interpret = NSMenu::initWithTitle(
        NSMenu::alloc(mtm),
        &NSString::from_str("Interpret Selection As"),
    );
    interpret.addItem(&menu_item(
        mtm,
        "As the File Says",
        Action::Interpret(None),
        &target,
        "",
    ));
    for (index, log) in crate::colour::CAMERA_LOGS.iter().enumerate() {
        let action = Action::Interpret(Some(index));
        interpret.addItem(&menu_item(mtm, log.label, action, &target, ""));
    }
    interpret.addItem(&NSMenuItem::separatorItem(mtm));
    interpret.addItem(&menu_item(
        mtm,
        "Crop to Clean Aperture",
        Action::CleanAperture,
        &target,
        "",
    ));
    let parent = menu_item(
        mtm,
        "Interpret Selection As",
        Action::Interpret(None),
        &target,
        "",
    );
    unsafe { parent.setAction(None) };
    parent.setSubmenu(Some(&interpret));
    view.addItem(&parent);
    (items, skim_delegate)
}

/// After the shell rebuilt the menu bar: the section again, its checks as
/// they were.
fn reinstall_section() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(view) = view_menu(mtm) else { return };
    MENU.with(|m| {
        if let Some(m) = &mut *m.borrow_mut() {
            let (items, delegate) = add_section(mtm, &view, &m._target);
            m.items = items;
            m._skim_delegate = delegate;
        }
    });
    let (on, audio) = LAST_SKIM.with(|s| s.get());
    update_skim_checks(on, audio);
    if let Some((output, media, channels, rulers_grid, safe, guides, popout)) =
        LAST_CHECKS.with(|c| c.get())
    {
        update_checks(output, media, channels, rulers_grid, safe, guides, popout);
    }
}
thread_local! { static LAST_SKIM: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((true, true)) }; }
type Checks = (OutputMode, MediaMode, Channels, [bool; 2], bool, bool, bool);
thread_local! { static LAST_CHECKS: std::cell::Cell<Option<Checks>> = const { std::cell::Cell::new(None) }; }

fn view_menu(_: MainThreadMarker) -> Option<Retained<NSMenu>> {
    let app = objc2_app_kit::NSApplication::sharedApplication(MainThreadMarker::new().unwrap());
    app.mainMenu()?
        .itemArray()
        .iter()
        .find(|i| {
            let title = i.title().to_string();
            title == "View" || title == pm_shell::strings::apply("View")
        })?
        .submenu()
}
fn menu_item(
    mtm: MainThreadMarker,
    label: &str,
    action: Action,
    target: &MenuTarget,
    key: &str,
) -> Retained<NSMenuItem> {
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(label),
            Some(sel!(act:)),
            &NSString::from_str(key),
        )
    };
    item.setTag(action.tag());
    unsafe { item.setTarget(Some(target)) };
    item
}
/// The controller owning the key window (editor or its popout), else the
/// first live one.
fn focused(cx: &mut App) -> Option<gpui::Entity<Controller>> {
    let live: Vec<_> = MENU.with(|m| {
        m.borrow_mut().as_mut().map_or(vec![], |m| {
            m.controllers.retain(|w| w.upgrade().is_some());
            m.controllers.iter().filter_map(|w| w.upgrade()).collect()
        })
    });
    live.iter()
        .find(|c| {
            let v = c.read(cx);
            v.host.borrow().window.isKeyWindow()
                || v.popout.as_ref().is_some_and(|p| p.is_key())
        })
        .or(live.first())
        .cloned()
}
/// Checkmarks follow the focused controller's state.
pub fn update_checks(
    output: OutputMode,
    media: MediaMode,
    channels: Channels,
    [rulers, grid]: [bool; 2],
    safe: bool,
    guides: bool,
    popout: bool,
) {
    LAST_CHECKS.with(|c| {
        c.set(Some((output, media, channels, [rulers, grid], safe, guides, popout)))
    });
    MENU.with(|m| {
        if let Some(m) = &*m.borrow() {
            for (action, item) in &m.items {
                let on = match action {
                    Action::Output(mode) => *mode == output,
                    Action::Media(mode) => *mode == media,
                    Action::Channels(mode) => *mode == channels,
                    Action::Rulers => rulers,
                    Action::Grid => grid,
                    Action::ClearGuides => false,
                    Action::LockGuides | Action::Snapping => guide_checked(
                        *action,
                        pm_shell::viewer_preference("PowermoveGuidesLocked", false),
                        pm_shell::viewer_preference("PowermoveViewerSnapping", true),
                    ),
                    Action::ToggleProxies => proxies_checked(media),
                    Action::SafeAreas => safe,
                    Action::Guides => guides,
                    Action::Popout => popout,
                    Action::ApplyLut
                    | Action::Interpret(_)
                    | Action::InterpretFootage
                    | Action::CleanAperture
                    | Action::RenderSelection
                    | Action::KeepRendered
                    | Action::DeleteRendered => false,
                    Action::Skimming | Action::AudioSkimming => continue,
                };
                item.setState(if on { 1 } else { 0 });
            }
        }
    });
}

/// Checkmarks of View ▸ Skimming.
pub fn update_skim_checks(skimming: bool, audio: bool) {
    LAST_SKIM.with(|s| s.set((skimming, audio)));
    MENU.with(|m| {
        if let Some(m) = &*m.borrow() {
            for (action, item) in &m.items {
                match action {
                    Action::Skimming => item.setState(if skimming { 1 } else { 0 }),
                    Action::AudioSkimming => item.setState(if audio { 1 } else { 0 }),
                    _ => {}
                }
            }
        }
    });
}

}
#[cfg(target_os = "macos")]
struct ViewIvars {
    layer: metal::MetalLayer,
    closed: async_channel::Sender<()>,
    /// An embedded pane's pointer: down/drag/up at normalized view points
    /// (top-left origin) and scroll deltas.
    input: std::cell::RefCell<Option<async_channel::Sender<PaneInput>>>,
}
#[cfg(windows)]
mod menu {
    use super::*;
    /// The View ▸ Viewer section the Mac's `install` injects into the
    /// NSMenu, registered once for the Windows menubar (`set_viewer_menu`;
    /// the menubar rebuilds it each open, with MenuState checkmarks).
    /// Rows carry command strings — the menubar's own dispatch sends them,
    /// so no target pump is needed.
    pub fn install(_entity: &gpui::Entity<Controller>, _cx: &mut App) {
        use pm_shell::MenuEntry as E;
        let item = |label: &str, command: &str| {
            let mut e = E::item(label, command);
            e.shortcut = pm_shell::menu::chord_for(command);
            e
        };
        let entries = vec![
            E::separator(),
            E::submenu(
                "Viewer Output",
                OutputMode::ALL
                    .iter()
                    .map(|m| item(m.label(), &format!("viewer.output:{}", m.name())))
                    .collect(),
            ),
            E::submenu(
                "Viewer Media",
                MEDIA_MODES
                    .iter()
                    .enumerate()
                    .map(|(i, (_, label))| item(label, &format!("viewer.media:{i}")))
                    .collect(),
            ),
            E::submenu(
                "Channels",
                CHANNELS
                    .iter()
                    .map(|(_, label, command)| item(label, command))
                    .collect(),
            ),
            item("Toggle Proxies", "viewer.toggleProxies"),
            item("Show Rulers", "viewer.rulers"),
            item("Show Grid", "viewer.grid"),
            item("Clear Guides", "viewer.clearGuides"),
            item(GUIDE_TOGGLES[0].0, "viewer.lockGuides"),
            item(GUIDE_TOGGLES[1].0, "viewer.snapping"),
            item("Show Safe Areas", "viewer.safeAreas"),
            item("Show Guides", "viewer.guides"),
            item("Popout Viewer", "viewer.popout"),
            E::separator(),
            item("Render Selection", "viewer.renderSelection"),
            item("Keep Rendered", "viewer.keepRendered"),
            item("Delete Rendered Frames", "viewer.deleteRendered"),
            E::separator(),
            E::submenu(
                "Skimming",
                vec![
                    item("Skimming", "toggleSkimming"),
                    item("Audio Skimming", "toggleAudioSkimming"),
                ],
            ),
            E::separator(),
            item("Apply LUT…", "viewer.applyLut"),
            item("Interpret Footage…", "viewer.interpretFootage"),
            E::submenu(
                "Interpret Selection As",
                std::iter::once(item("As the File Says", "viewer.interpretFile"))
                    .chain(
                        crate::colour::CAMERA_LOGS
                            .iter()
                            .enumerate()
                            .map(|(i, log)| item(log.label, &format!("viewer.interpret:{i}"))),
                    )
                    .chain(std::iter::once(E::separator()))
                    .chain(std::iter::once(item(
                        "Crop to Clean Aperture",
                        "viewer.cleanAperture",
                    )))
                    .collect(),
            ),
        ];
        pm_shell::set_viewer_menu(entries);
    }
    /// Checkmarks under View, mirrored from the viewer's state.
    pub fn update_checks(
        _output: OutputMode,
        _media: MediaMode,
        _channels: Channels,
        _overlay: [bool; 2],
        _safe: bool,
        _guides: bool,
        _popout: bool,
    ) {
    }
    /// The Skimming menu items' checkmarks.
    pub fn update_skim_checks(_skimming: bool, _audio: bool) {}
}
#[cfg(any(target_os = "macos", windows))]
pub use menu::*;

/// Pointer input on an embedded pane (Studio 3D views).
#[derive(Clone, Copy, Debug)]
pub enum PaneInput {
    Down([f64; 2]),
    Drag([f64; 2]),
    Up([f64; 2]),
    Scroll(f64),
}
#[cfg(target_os = "macos")]
mod popout {
    use super::*;
define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "PMNativePopoutViewerView"]
    #[ivars = ViewIvars]
    struct PopoutView;
    impl PopoutView {
        #[unsafe(method(isOpaque))]
        fn is_opaque(&self) -> bool { true }
        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            self.fit();
        }
        #[unsafe(method(viewDidChangeBackingProperties))]
        fn backing_changed(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidChangeBackingProperties] };
            self.fit();
        }
        #[unsafe(method(windowWillClose:))]
        fn will_close(&self, _: Option<&objc2_foundation::NSNotification>) {
            let _ = self.ivars().closed.try_send(());
        }
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &objc2_app_kit::NSEvent) {
            self.pointer(event, PaneInput::Down);
        }
        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &objc2_app_kit::NSEvent) {
            self.pointer(event, PaneInput::Drag);
        }
        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &objc2_app_kit::NSEvent) {
            self.pointer(event, PaneInput::Up);
        }
        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &objc2_app_kit::NSEvent) {
            if let Some(tx) = &*self.ivars().input.borrow() {
                // A mouse wheel reports lines; a trackpad reports points.
                let dy = event.scrollingDeltaY()
                    * if event.hasPreciseScrollingDeltas() { 1. } else { 10. };
                let _ = tx.try_send(PaneInput::Scroll(dy));
            }
        }
    }
);
impl PopoutView {
    fn pointer(&self, event: &objc2_app_kit::NSEvent, kind: fn([f64; 2]) -> PaneInput) {
        let Some(tx) = &*self.ivars().input.borrow() else {
            return;
        };
        let p = self.convertPoint_fromView(event.locationInWindow(), None);
        let b = self.bounds().size;
        let uv = [
            (p.x / b.width.max(1.)).clamp(0., 1.),
            (1. - p.y / b.height.max(1.)).clamp(0., 1.),
        ];
        let _ = tx.try_send(kind(uv));
    }
    /// The layer fills the view; its drawable follows bounds × backing scale.
    /// The engine-side OutputBinding observes `drawableSize` and reconfigures.
    fn fit(&self) {
        let bounds = self.bounds();
        let scale = self.window().map_or(2., |w| w.backingScaleFactor());
        let layer = &self.ivars().layer;
        unsafe {
            let p = layer.as_ptr() as *mut AnyObject;
            let _: () = msg_send![objc2::class!(CATransaction), begin];
            let _: () = msg_send![objc2::class!(CATransaction), setDisableActions: true];
            // The view's backing layer: its frame is in the superview's
            // space (the popout's view fills its window; a pane doesn't).
            let _: () = msg_send![p, setFrame: self.frame()];
            let _: () = msg_send![p, setContentsScale: scale];
            // CGSize and NSSize share a layout on 64-bit macOS.
            let drawable = NSSize::new(
                (bounds.size.width * scale).round().max(1.),
                (bounds.size.height * scale).round().max(1.),
            );
            let _: () = msg_send![p, setDrawableSize: drawable];
            let _: () = msg_send![objc2::class!(CATransaction), commit];
        }
    }
}

/// A second viewer on the same engine device, following the editor's
/// publications and transport. It has no audio (the editor's viewer owns
/// the audio device) and its own display link and output binding, so it
/// reconfigures independently when dragged to another display.
pub struct Popout {
    pub window: Retained<NSWindow>,
    view: Retained<PopoutView>,
    pub layer: metal::MetalLayer,
    pub viewer: Rc<RefCell<Option<pm_engine_service::Viewer>>>,
    pub output: Rc<std::cell::Cell<Option<pm_engine_service::Output>>>,
    binding: Option<pm_engine_service::layers::OutputBinding>,
    link: Option<pm_engine_service::layers::DisplayLink>,
    /// Last transport state mirrored from the editor: (playing, media ticks).
    pub mirrored: Option<(bool, i64)>,
    /// A pane inside the editor window (Studio 3D views), not a window.
    embedded: bool,
    /// The pane's camera and preview pull-down (embedded panes only).
    pub menu: Option<Retained<objc2_app_kit::NSPopUpButton>>,
    /// The tile behind an embedded pane, in the viewer's ground, so every
    /// pane frames its picture as the main viewer does.
    backdrop: Option<Retained<NSView>>,
}
impl Popout {
    pub fn open(
        device: &metal::DeviceRef,
        title: &str,
    ) -> anyhow::Result<(Self, async_channel::Receiver<()>)> {
        let mtm = MainThreadMarker::new().unwrap();
        let layer = metal::MetalLayer::new();
        pm_engine_service::layers::configure_layer(mtm, &layer, device)?;
        // Points; the drawable is pixels (640 × 360 at 1×, 1280 × 720 at 2×).
        let content = NSRect::new(NSPoint::new(160., 160.), NSSize::new(640., 360.));
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                content,
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Resizable
                    | NSWindowStyleMask::Miniaturizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str(title));
        window.setContentAspectRatio(NSSize::new(16., 9.));
        let (closed, rx) = async_channel::bounded(1);
        let view: Retained<PopoutView> = unsafe {
            msg_send![super(PopoutView::alloc(mtm).set_ivars(ViewIvars {
                layer: layer.clone(),
                closed,
                input: Default::default(),
            })), initWithFrame: NSRect::new(NSPoint::ZERO, content.size)]
        };
        unsafe {
            let _: () = msg_send![&*view, setLayer: layer.as_ptr() as *mut AnyObject];
        }
        view.setWantsLayer(true);
        window.setContentView(Some(&view));
        unsafe {
            objc2_foundation::NSNotificationCenter::defaultCenter()
                .addObserver_selector_name_object(
                    &view,
                    sel!(windowWillClose:),
                    Some(&NSString::from_str("NSWindowWillCloseNotification")),
                    Some(AsRef::<AnyObject>::as_ref(&*window)),
                );
        }
        // Bottom-right of the editor's screen: a fully covered editor viewer
        // gets its drawables back slowly, which stalls the shared worker.
        if let Some(screen) = window.screen() {
            let v = screen.visibleFrame();
            window.setFrameOrigin(NSPoint::new(
                v.origin.x + v.size.width - window.frame().size.width,
                v.origin.y,
            ));
        }
        gpui_macos::child_window::present(&window, true);
        view.fit();
        Ok((
            Self {
                window,
                view,
                layer,
                viewer: Default::default(),
                output: Default::default(),
                binding: None,
                link: None,
                mirrored: None,
                embedded: false,
                menu: None,
                backdrop: None,
            },
            rx,
        ))
    }
    /// A pane in `window`'s content, above the editor's GPUI view: one of the
    /// Studio 3D views, with its own layer, display link and viewer.
    pub fn embed(device: &metal::DeviceRef, window: &NSWindow) -> anyhow::Result<Self> {
        let mtm = MainThreadMarker::new().unwrap();
        let layer = metal::MetalLayer::new();
        pm_engine_service::layers::configure_layer(mtm, &layer, device)?;
        let (closed, _) = async_channel::bounded(1);
        let view: Retained<PopoutView> = unsafe {
            msg_send![super(PopoutView::alloc(mtm).set_ivars(ViewIvars {
                layer: layer.clone(),
                closed,
                input: Default::default(),
            })), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(16., 9.))]
        };
        unsafe {
            let _: () = msg_send![&*view, setLayer: layer.as_ptr() as *mut AnyObject];
        }
        view.setWantsLayer(true);
        view.setHidden(true);
        let content = window
            .contentView()
            .ok_or_else(|| anyhow::anyhow!("no content view"))?;
        content.addSubview(&view);
        let backdrop = NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO);
        backdrop.setWantsLayer(true);
        if let Some(l) = backdrop.layer() {
            let ground = pm_shell::native_color(
                pm_design::Tokens::new(Default::default(), Default::default())
                    .colors
                    .viewer,
            );
            l.setBackgroundColor(Some(&ground.CGColor()));
        }
        backdrop.setHidden(true);
        content.addSubview_positioned_relativeTo(
            &backdrop,
            objc2_app_kit::NSWindowOrderingMode::Below,
            Some(&view),
        );
        Ok(Self {
            window: objc2::Message::retain(window),
            view,
            layer,
            viewer: Default::default(),
            output: Default::default(),
            binding: None,
            link: None,
            mirrored: None,
            embedded: true,
            menu: None,
            backdrop: Some(backdrop),
        })
    }
    /// Takes an embedded pane off screen until it is placed again.
    pub fn hide(&self) {
        if let Some(backdrop) = &self.backdrop
            && !backdrop.isHidden()
        {
            backdrop.setHidden(true);
        }
        // Its menu is a subview: it goes with it.
        if !self.view.isHidden() {
            self.view.setHidden(true);
        }
    }
    /// Places an embedded pane: `[x, y, w, h]` in content points, top-left
    /// origin, as the shell lays out the viewer.
    pub fn place(&self, rect: [f64; 4], tile: [f64; 4]) {
        let Some(content) = self.window.contentView() else {
            return;
        };
        let h = content.bounds().size.height;
        if let Some(backdrop) = &self.backdrop {
            let y = if content.isFlipped() {
                tile[1]
            } else {
                h - tile[1] - tile[3]
            };
            let frame = NSRect::new(NSPoint::new(tile[0], y), NSSize::new(tile[2], tile[3]));
            if backdrop.frame() != frame || backdrop.isHidden() {
                backdrop.setFrame(frame);
                backdrop.setHidden(false);
            }
        }
        let y = if content.isFlipped() {
            rect[1]
        } else {
            h - rect[1] - rect[3]
        };
        let frame = NSRect::new(
            NSPoint::new(rect[0], y),
            NSSize::new(rect[2].max(1.), rect[3].max(1.)),
        );
        if self.view.frame() != frame || self.view.isHidden() {
            self.view.setFrame(frame);
            self.view.setHidden(false);
            self.view.fit();
        }
        if let Some(menu) = &self.menu {
            let size = menu.fittingSize();
            let inset = 6.;
            menu.setFrame(NSRect::new(
                NSPoint::new(inset, frame.size.height - size.height - inset),
                size,
            ));
        }
    }
    pub fn view(&self) -> &NSView {
        &self.view
    }
    /// Where an embedded pane's pointer input goes.
    pub fn listen(&self, input: async_channel::Sender<PaneInput>) {
        *self.view.ivars().input.borrow_mut() = Some(input);
    }
    /// Binds output/display-link feeds to the current viewer (call after
    /// creating or replacing it).
    pub fn bind(&mut self, viewer: pm_engine_service::Viewer, hz: f64) {
        if let Some(old) = self.viewer.borrow_mut().replace(viewer) {
            old.retire();
        }
        self.mirrored = None;
        let placed = self.viewer.clone();
        let output = self.output.clone();
        let binding = pm_engine_service::layers::OutputBinding::new(
            &self.window,
            self.layer.clone(),
            Rc::new(move |o| {
                output.set(Some(o));
                if let Some(v) = &*placed.borrow() {
                    let _ = v.configure(o);
                }
            }),
        );
        binding.sync();
        self.binding = Some(binding);
        if self.link.is_none() {
            let ticks = self.viewer.clone();
            self.link = Some(pm_engine_service::layers::DisplayLink::new(
                &self.view,
                hz,
                Rc::new(move |target, interval| {
                    if let Some(v) = &*ticks.borrow() {
                        let _ = v.display_tick(target, interval);
                    }
                }),
            ));
        }
    }
    pub fn initial_output(&self) -> pm_engine_service::Output {
        let size = self.layer.drawable_size();
        let base = pm_engine_service::Output {
            width: size.width.round().max(1.) as u32,
            height: size.height.round().max(1.) as u32,
            display: 0,
            headroom: 1.,
            crop: None,
        };
        self.window
            .screen()
            .and_then(|s| {
                pm_engine_service::layers::screen_output(
                    MainThreadMarker::new().unwrap(),
                    &s,
                    base.width,
                    base.height,
                )
                .ok()
            })
            .map_or(base, |(o, _)| o)
    }
    pub fn set_link_paused(&self, paused: bool) {
        if let Some(link) = &self.link {
            link.set_paused(paused);
        }
    }
    /// Stops feeds and retires the viewer; the window closes if still open.
    pub fn shutdown(mut self) {
        self.binding.take();
        self.link.take();
        if let Some(v) = self.viewer.borrow_mut().take() {
            v.retire();
        }
        unsafe {
            objc2_foundation::NSNotificationCenter::defaultCenter().removeObserver(&self.view);
        }
        if self.embedded {
            // A pane leaves the editor window; the window stays.
            self.view.removeFromSuperview();
            if let Some(b) = &self.backdrop {
                b.removeFromSuperview();
            }
        } else if self.window.isVisible() {
            self.window.close();
        }
    }
}

/// Moves an AppKit window onto screen `index` (automation: display moves).
pub fn move_to_screen(window: &NSWindow, index: usize) -> anyhow::Result<()> {
    let mtm = MainThreadMarker::new().unwrap();
    let screens = objc2_app_kit::NSScreen::screens(mtm);
    anyhow::ensure!(
        index < screens.len(),
        "no screen {index} ({} screens)",
        screens.len()
    );
    let target = screens.objectAtIndex(index);
    let visible = target.visibleFrame();
    let frame = window.frame();
    let size = NSSize::new(
        frame.size.width.min(visible.size.width),
        frame.size.height.min(visible.size.height),
    );
    let origin = NSPoint::new(
        visible.origin.x + (visible.size.width - size.width) / 2.,
        visible.origin.y + (visible.size.height - size.height) / 2.,
    );
    window.setFrame_display(NSRect::new(origin, size), true);
    Ok(())
}
/// Screens with their current and potential EDR headroom (automation).
pub fn screens() -> Vec<serde_json::Value> {
    let mtm = MainThreadMarker::new().unwrap();
    objc2_app_kit::NSScreen::screens(mtm)
        .iter()
        .map(|s| {
            let f = s.frame();
            let id = pm_engine_service::layers::screen_output(mtm, &s, 1, 1)
                .map(|(o, _)| o.display)
                .unwrap_or(0);
            serde_json::json!({
                "display": id,
                "frame": [f.origin.x, f.origin.y, f.size.width, f.size.height],
                "headroom": s.maximumExtendedDynamicRangeColorComponentValue(),
                "potential_headroom": s.maximumPotentialExtendedDynamicRangeColorComponentValue(),
                "max_fps": s.maximumFramesPerSecond(),
            })
        })
        .collect()
}

}
#[cfg(windows)]
mod popout {
    use super::*;

    /// An embedded pane's state shared between the controller and its view.
    struct Embed {
        owner: crate::platform::Native,
        /// The pane window.
        hwnd: std::cell::Cell<windows::Win32::Foundation::HWND>,
        input: RefCell<Option<async_channel::Sender<PaneInput>>>,
        /// The picture rect inside the pane window, logical px.
        picture: std::cell::Cell<[f64; 4]>,
        /// The tile in editor content coords, logical px (the menu anchor).
        tile: std::cell::Cell<[f64; 4]>,
        /// The last physical screen rect the pane was placed at.
        placed: std::cell::Cell<Option<[i32; 4]>>,
        shown: std::cell::Cell<bool>,
        menu: RefCell<Option<PaneMenu>>,
        /// The view needs a re-render (the pump notifies).
        dirty: std::cell::Cell<bool>,
    }
    /// A pane's pull-down: the title shown in its corner, the rows
    /// (`v4_native::menu_at` options) and what a picked row index does.
    pub struct PaneMenu {
        pub title: String,
        pub options: Vec<serde_json::Value>,
        pub pick: Rc<dyn Fn(usize)>,
    }

    /// A second viewer on the same engine device, following the editor's
    /// publications and transport. Its window is an owned GPUI window (it
    /// rides above the editor and dies with it, as the Mac's child-ish
    /// titled popout); its frames are the viewer's presented pictures,
    /// polled on a display-phase timer — the Windows analog of the Mac's
    /// layer + display link + output binding. An embedded pane is the same
    /// viewer in a borderless `PopUp` window owned by the editor and kept
    /// exactly over its viewer tile: NOT a WS_CHILD window, because GPUI's
    /// DirectComposition target is created topmost
    /// (`CreateTargetForHwnd(hwnd, true)`), so the editor's composition
    /// paints over any child HWND.
    pub struct Popout {
        /// The popout's window.
        pub window: crate::platform::Native,
        /// The presentation identity its frames route under.
        pub layer: pm_engine_service::Layer,
        pub viewer: Rc<RefCell<Option<pm_engine_service::Viewer>>>,
        /// The output the engine renders for (`view.resize` keeps it true).
        pub output: Rc<std::cell::Cell<Option<pm_engine_service::Output>>>,
        /// Last transport state mirrored from the editor: (playing, ticks).
        pub mirrored: Option<(bool, i64)>,
        /// Some for a Studio 3D pane embedded over the editor's viewer tile.
        embed: Option<Rc<Embed>>,
    }

    /// The latest frame a `PopoutView` has been handed: the shared GPU
    /// surface when the engine presents GPU frames, the CPU picture
    /// otherwise — the editor viewer's two paths (`presented_gpu` /
    /// `presented_frame` in `playback.rs`).
    #[derive(Default)]
    struct PopoutFrame {
        gpu: Option<gpui::WindowsSharedFrame>,
        cpu: Option<std::sync::Arc<gpui::RenderImage>>,
        /// The last status's `presented` count: a new number means a new
        /// frame is in hand (status copies are cheap enough at vsync).
        seen: u64,
        /// Frame pixels, for contain-fitting.
        pixels: (f32, f32),
    }

    /// The popout window's root: contain-fits the latest frame on the
    /// viewer's ground; the window's own close reaches `closed` so the
    /// editor retires the popout's viewer (the Mac's `windowWillClose:`).
    struct PopoutView {
        frame: Rc<RefCell<PopoutFrame>>,
        viewer: Rc<RefCell<Option<pm_engine_service::Viewer>>>,
        output: Rc<std::cell::Cell<Option<pm_engine_service::Output>>>,
        closed: async_channel::Sender<()>,
        ground: gpui::Rgba,
        /// Some for an embedded pane: its picture rect, input and pull-down.
        embed: Option<Rc<Embed>>,
    }
    impl PopoutView {
        /// Pulls the viewer's newest presented frame into `frame` and asks
        /// for a repaint when it changed. Runs on a timer, so it is the
        /// display tick the Windows viewer doesn't get from a link.
        fn pump(&mut self, cx: &mut gpui::Context<Self>) {
            if self.embed.as_ref().is_some_and(|e| e.dirty.replace(false)) {
                cx.notify();
            }
            let Some(viewer) = self.viewer.borrow().clone() else {
                return;
            };
            let status = viewer.status();
            let Some(report) = status.frame.as_ref() else {
                return;
            };
            if status.presented == self.frame.borrow().seen {
                return;
            }
            let mut frame = self.frame.borrow_mut();
            frame.seen = status.presented;
            if let Some(shared) = report.presented_gpu.clone() {
                frame.pixels = (shared.width as f32, shared.height as f32);
                frame.gpu = Some(gpui::WindowsSharedFrame {
                    texture: shared.texture,
                    fence: shared.fence,
                    value: shared.value,
                    generation: shared.generation,
                    size: gpui::size(
                        gpui::DevicePixels(shared.width as i32),
                        gpui::DevicePixels(shared.height as i32),
                    ),
                });
            } else if let Some(cpu) = report.presented.clone() {
                let mut bgra = cpu.rgba.clone();
                for p in bgra.chunks_exact_mut(4) {
                    p.swap(0, 2);
                }
                if let Some(raw) = image::RgbaImage::from_raw(cpu.width, cpu.height, bgra) {
                    frame.pixels = (cpu.width as f32, cpu.height as f32);
                    frame.cpu = Some(std::sync::Arc::new(gpui::RenderImage::new(vec![
                        image::Frame::new(raw),
                    ])));
                    frame.gpu = None;
                }
            }
            drop(frame);
            cx.notify();
        }
    }
    impl gpui::Render for PopoutView {
        fn render(
            &mut self,
            _window: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            use gpui::{IntoElement as _, InteractiveElement as _, ParentElement as _, Styled as _};
            let frame = self.frame.borrow().clone_view();
            let canvas = gpui::canvas(
                move |_, _, _| frame,
                move |bounds, frame, window, _| {
                    let Some(frame) = frame else {
                        return;
                    };
                    let (iw, ih) = frame.pixels;
                    if iw <= 0. || ih <= 0. {
                        return;
                    }
                    let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                    let fit = (bw / iw).min(bh / ih);
                    let (w, h) = (iw * fit, ih * fit);
                    let image_bounds = gpui::Bounds::new(
                        gpui::point(
                            bounds.origin.x + gpui::px((bw - w) / 2.),
                            bounds.origin.y + gpui::px((bh - h) / 2.),
                        ),
                        gpui::size(gpui::px(w), gpui::px(h)),
                    );
                    if let Some(gpu) = frame.gpu {
                        window.paint_surface(
                            image_bounds,
                            gpui::SurfaceSource::WindowsShared(gpu),
                        );
                    } else if let Some(cpu) = frame.cpu {
                        let _ = window.paint_image(
                            bounds,
                            image_bounds,
                            gpui::Corners::all(gpui::px(0.)),
                            0.,
                            cpu,
                            0,
                            false,
                        );
                    }
                },
            )
            .size_full();
            let Some(embed) = self.embed.clone() else {
                return gpui::div()
                    .size_full()
                    .bg(self.ground)
                    .child(canvas)
                    .into_any_element();
            };
            // An embedded pane covers its whole tile and paints the
            // viewer's ground; the picture is contain-fitted inside the
            // picture rect (the Mac's backdrop view and fitted NSView).
            let picture = embed.picture.get();
            let mut root = gpui::div()
                .relative()
                .size_full()
                .bg(self.ground)
                .child(
                    gpui::div()
                        .absolute()
                        .left(gpui::px(picture[0] as f32))
                        .top(gpui::px(picture[1] as f32))
                        .w(gpui::px(picture[2].max(1.) as f32))
                        .h(gpui::px(picture[3].max(1.) as f32))
                        .child(canvas),
                )
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, e: &gpui::MouseDownEvent, _, _| {
                        this.send_input(PaneInput::Down(this.uv(e.position)));
                    }),
                )
                .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, _| {
                    if e.pressed_button == Some(gpui::MouseButton::Left) {
                        this.send_input(PaneInput::Drag(this.uv(e.position)));
                    }
                }))
                .on_mouse_up(
                    gpui::MouseButton::Left,
                    cx.listener(|this, e: &gpui::MouseUpEvent, _, _| {
                        this.send_input(PaneInput::Up(this.uv(e.position)));
                    }),
                )
                .on_scroll_wheel(cx.listener(|this, e: &gpui::ScrollWheelEvent, _, _| {
                    // A mouse wheel reports lines; a trackpad reports points.
                    let dy = match e.delta {
                        gpui::ScrollDelta::Lines(l) => l.y * 10.,
                        gpui::ScrollDelta::Pixels(p) => f32::from(p.y),
                    };
                    this.send_input(PaneInput::Scroll(dy as f64));
                }));
            if let Some(menu) = embed.menu.borrow().as_ref() {
                // The pull-down opens in the EDITOR window: `menu_at` needs
                // a window with an installed pm_shell host, and a menu is a
                // topmost PopUp itself, so it shows above this pane.
                let title = menu.title.clone();
                let options = menu.options.clone();
                let pick = menu.pick.clone();
                let owner = embed.owner;
                let tile = embed.tile.get();
                let at = [tile[0] + picture[0] + 6., tile[1] + picture[1] + 6.];
                root = root.child(
                    gpui::div()
                        .absolute()
                        .left(gpui::px((picture[0] + 6.) as f32))
                        .top(gpui::px((picture[1] + 6.) as f32))
                        .px(gpui::px(6.))
                        .py(gpui::px(2.))
                        .rounded(gpui::px(4.))
                        .bg(gpui::rgba(0x00000099))
                        .text_color(gpui::rgb(0xffffff))
                        .text_size(gpui::px(11.))
                        .child(title)
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(move |_this, _e, _window, cx| {
                                cx.stop_propagation();
                                let options = options.clone();
                                let pick = pick.clone();
                                cx.defer(move |cx| {
                                    let handle = cx.windows().into_iter().find(|handle| {
                                        handle
                                            .update(cx, |_, window, _| {
                                                matches!(
                                                    raw_window_handle::HasWindowHandle::window_handle(window).map(|h| h.as_raw()),
                                                    Ok(raw_window_handle::RawWindowHandle::Win32(h))
                                                        if h.hwnd.get() as *mut std::ffi::c_void == owner.0.0
                                                )
                                            })
                                            .unwrap_or(false)
                                    });
                                    let Some(handle) = handle else {
                                        return;
                                    };
                                    let bounds = gpui::Bounds::new(
                                        gpui::point(
                                            gpui::px(at[0] as f32),
                                            gpui::px(at[1] as f32),
                                        ),
                                        gpui::size(gpui::px(1.), gpui::px(20.)),
                                    );
                                    let _ = handle.update(cx, move |_, window, cx| {
                                        crate::v4_native::menu_at(
                                            window,
                                            &options,
                                            crate::v4_native::Place::Below(bounds),
                                            cx,
                                            move |i, _| {
                                                if let Some(i) = i {
                                                    pick(i);
                                                }
                                            },
                                        );
                                    });
                                });
                            }),
                        ),
                );
            }
            root.into_any_element()
        }
    }
    impl PopoutView {
        /// A pointer position as the pane's normalized coordinates
        /// (top-left origin) inside its picture.
        fn uv(&self, position: gpui::Point<gpui::Pixels>) -> [f64; 2] {
            let picture = self.embed.as_ref().map_or([0., 0., 1., 1.], |e| e.picture.get());
            [
                ((f32::from(position.x) as f64 - picture[0]) / picture[2].max(1.)).clamp(0., 1.),
                ((f32::from(position.y) as f64 - picture[1]) / picture[3].max(1.)).clamp(0., 1.),
            ]
        }
        /// One pane input event to the controller's channel (dropped when
        /// nobody listens, as the Mac's `input` ivar).
        fn send_input(&self, input: PaneInput) {
            let Some(embed) = &self.embed else {
                return;
            };
            if let Some(tx) = &*embed.input.borrow() {
                let _ = tx.try_send(input);
            }
        }
    }
    /// The owned frame struct behind `Rc<RefCell<_>>`: cloned views are
    /// snapshots for the canvas closure.
    impl PopoutFrame {
        fn clone_view(&self) -> Option<Self> {
            (self.gpu.is_some() || self.cpu.is_some()).then(|| Self {
                gpu: self.gpu.clone(),
                cpu: self.cpu.clone(),
                seen: self.seen,
                pixels: self.pixels,
            })
        }
    }

    impl Popout {
        /// A titled, resizable window owned by the editor (the Mac's
        /// Titled|Closable|Resizable|Miniaturizable at 640Ã—360), its
        /// content the frame the popout's viewer presents.
        pub fn open<D>(
            _device: &D,
            title: &str,
            owner: crate::platform::Native,
            cx: &mut gpui::App,
        ) -> anyhow::Result<(Self, async_channel::Receiver<()>)> {
            use gpui::*;
            let layer = pm_engine_service::Layer::new();
            let viewer: Rc<RefCell<Option<pm_engine_service::Viewer>>> = Default::default();
            let output: Rc<std::cell::Cell<Option<pm_engine_service::Output>>> = Default::default();
            let frame: Rc<RefCell<PopoutFrame>> = Default::default();
            let (closed, rx) = async_channel::bounded(1);
            let ground = gpui::rgb(
                pm_design::Tokens::new(Default::default(), Default::default())
                    .colors
                    .viewer,
            );
            let hwnd_out: Rc<std::cell::Cell<crate::platform::Native>> = Rc::new(
                std::cell::Cell::new(pm_shell::NativeWindow(
                    windows::Win32::Foundation::HWND(std::ptr::null_mut()),
                )),
            );
            let title = title.to_owned();
            let (v2, o2, f2) = (viewer.clone(), output.clone(), frame.clone());
            let hwnd_out2 = hwnd_out.clone();
            let handle = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(160.), px(160.)),
                        size(px(640.), px(360.)),
                    ))),
                    titlebar: Some(TitlebarOptions {
                        title: Some(title.clone().into()),
                        appears_transparent: false,
                        traffic_light_position: None,
                    }),
                    is_resizable: true,
                    is_movable: true,
                    is_minimizable: true,
                    // A resizable window of its own; ownership is set on
                    // the HWND after open (GWL_HWNDPARENT), so it rides
                    // above the editor and dies with it, as the Mac's
                    // child window.
                    kind: WindowKind::Normal,
                    show: true,
                    focus: true,
                    ..Default::default()
                },
                move |window, cx| {
                    if let Ok(raw_window_handle::RawWindowHandle::Win32(h)) =
                        raw_window_handle::HasWindowHandle::window_handle(window)
                            .map(|h| h.as_raw())
                    {
                        hwnd_out2.set(pm_shell::NativeWindow(
                            windows::Win32::Foundation::HWND(h.hwnd.get() as *mut _),
                        ));
                        // `options.parent` doesn't reach the HWND for this
                        // kind; own it directly so it rides above the editor
                        // and dies with it, as the Mac's child window.
                        unsafe {
                            windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                                windows::Win32::Foundation::HWND(h.hwnd.get() as *mut _),
                                windows::Win32::UI::WindowsAndMessaging::GWL_HWNDPARENT,
                                owner.0.0 as isize,
                            );
                        }
                    }
                    window.set_window_title(&title);
                    let (v3, o3, f3) = (v2.clone(), o2.clone(), f2.clone());
                    cx.new(|cx| {
                        // The close button answers `closed` once, then the
                        // window goes (as `windowWillClose:` on the Mac).
                        let closed2 = closed.clone();
                        window.on_window_should_close(cx, move |_, _| {
                            let _ = closed2.try_send(());
                            true
                        });
                        // Resizes re-render at the new content size.
                        let o4 = o3.clone();
                        let v4 = v3.clone();
                        cx.observe_window_bounds(
                            window,
                            move |_view: &mut PopoutView, window, _| {
                                let scale = window.scale_factor();
                                let b = window.bounds().size;
                                let output = pm_engine_service::Output {
                                    width: (f32::from(b.width) * scale).round().max(1.)
                                        as u32,
                                    height: (f32::from(b.height) * scale).round().max(1.)
                                        as u32,
                                    display: 0,
                                    headroom: 1.,
                                    crop: None,
                                };
                                o4.set(Some(output));
                                if let Some(v) = &*v4.borrow() {
                                    let _ = v.configure(output);
                                }
                                window.refresh();
                            },
                        )
                        .detach();
                        // The frame pump: vsync-paced polling of the
                        // viewer's presented status.
                        cx.spawn(async move |this, cx| {
                            loop {
                                cx.background_executor()
                                    .timer(std::time::Duration::from_millis(16))
                                    .await;
                                if this.update(cx, |v, cx| v.pump(cx)).is_err() {
                                    break;
                                }
                            }
                        })
                        .detach();
                        PopoutView {
                            frame: f3,
                            viewer: v3,
                            output: o3,
                            closed,
                            ground,
                            embed: None,
                        }
                    })
                },
            );
            let _handle = handle?;
            let popout = Self {
                window: hwnd_out.get(),
                layer,
                viewer,
                output,
                mirrored: None,
                embed: None,
            };
            Ok((popout, rx))
        }
        /// A Studio 3D pane over the editor's viewer tile: a borderless
        /// `PopUp` window owned by the editor (never a child window — see
        /// `Popout`), kept exactly over the tile in screen coordinates by
        /// `place`. `WS_EX_NOACTIVATE` keeps its clicks from taking
        /// activation or the keyboard from the editor.
        pub fn embed<D>(
            _device: &D,
            owner: crate::platform::Native,
            cx: &mut gpui::App,
        ) -> anyhow::Result<Self> {
            use gpui::*;
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::WindowsAndMessaging::{
                GWL_EXSTYLE, GWL_HWNDPARENT, GetWindowLongPtrW, HWND_NOTOPMOST, SWP_NOACTIVATE,
                SWP_NOMOVE, SWP_NOSIZE, SetWindowLongPtrW, SetWindowPos, WS_EX_NOACTIVATE,
            };
            let layer = pm_engine_service::Layer::new();
            let viewer: Rc<RefCell<Option<pm_engine_service::Viewer>>> = Default::default();
            let output: Rc<std::cell::Cell<Option<pm_engine_service::Output>>> = Default::default();
            let frame: Rc<RefCell<PopoutFrame>> = Default::default();
            // Panes never close on their own; the channel is only the
            // shape `open` shares.
            let (closed, _) = async_channel::bounded(1);
            let ground = gpui::rgb(
                pm_design::Tokens::new(Default::default(), Default::default())
                    .colors
                    .viewer,
            );
            let embed = Rc::new(Embed {
                owner,
                hwnd: std::cell::Cell::new(HWND(std::ptr::null_mut())),
                input: Default::default(),
                picture: std::cell::Cell::new([0., 0., 1., 1.]),
                tile: std::cell::Cell::new([0.; 4]),
                placed: std::cell::Cell::new(None),
                shown: std::cell::Cell::new(false),
                menu: Default::default(),
                dirty: std::cell::Cell::new(true),
            });
            let hwnd_out: Rc<std::cell::Cell<crate::platform::Native>> = Rc::new(
                std::cell::Cell::new(pm_shell::NativeWindow(HWND(std::ptr::null_mut()))),
            );
            let (v2, o2, f2) = (viewer.clone(), output.clone(), frame.clone());
            let hwnd_out2 = hwnd_out.clone();
            let embed2 = embed.clone();
            let handle = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(16.), px(9.)),
                    ))),
                    titlebar: None,
                    is_resizable: false,
                    is_movable: false,
                    is_minimizable: false,
                    kind: WindowKind::PopUp,
                    show: false,
                    focus: false,
                    ..Default::default()
                },
                move |window, cx| {
                    if let Ok(raw_window_handle::RawWindowHandle::Win32(h)) =
                        raw_window_handle::HasWindowHandle::window_handle(window)
                            .map(|h| h.as_raw())
                    {
                        let hwnd = HWND(h.hwnd.get() as *mut _);
                        hwnd_out2.set(pm_shell::NativeWindow(hwnd));
                        embed2.hwnd.set(hwnd);
                        unsafe {
                            // Owned by the editor: it rides above it and
                            // dies with it, as the Mac's in-window view.
                            SetWindowLongPtrW(hwnd, GWL_HWNDPARENT, owner.0.0 as isize);
                            // GPUI gives a PopUp WS_EX_TOPMOST, which would
                            // float the pane over other apps; drop it.
                            let _ = SetWindowPos(
                                hwnd,
                                Some(HWND_NOTOPMOST),
                                0,
                                0,
                                0,
                                0,
                                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                            );
                            // Clicks never take activation or the keyboard
                            // from the editor.
                            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                            SetWindowLongPtrW(
                                hwnd,
                                GWL_EXSTYLE,
                                style | WS_EX_NOACTIVATE.0 as isize,
                            );
                        }
                    }
                    let (v3, o3, f3) = (v2.clone(), o2.clone(), f2.clone());
                    let embed3 = embed2.clone();
                    cx.new(|cx| {
                        // The frame pump: vsync-paced polling of the
                        // viewer's presented status.
                        cx.spawn(async move |this, cx| {
                            loop {
                                cx.background_executor()
                                    .timer(std::time::Duration::from_millis(16))
                                    .await;
                                if this
                                    .update(cx, |v: &mut PopoutView, cx| v.pump(cx))
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        })
                        .detach();
                        PopoutView {
                            frame: f3,
                            viewer: v3,
                            output: o3,
                            closed,
                            ground,
                            embed: Some(embed3),
                        }
                    })
                },
            );
            let _handle = handle?;
            Ok(Self {
                window: hwnd_out.get(),
                layer,
                viewer,
                output,
                mirrored: None,
                embed: Some(embed),
            })
        }
        /// Places an embedded pane over its tile: `rect` is the picture and
        /// `tile` the pane's tile, both `[x, y, w, h]` in editor content
        /// logical px, top-left origin. The window covers the whole tile in
        /// screen coordinates; the picture is contain-fitted inside `rect`.
        /// Cheap to call every display tick: Win32 is touched only on a
        /// change.
        pub fn place(&self, rect: [f64; 4], tile: [f64; 4]) {
            use windows::Win32::Foundation::POINT;
            use windows::Win32::Graphics::Gdi::ClientToScreen;
            use windows::Win32::UI::HiDpi::GetDpiForWindow;
            use windows::Win32::UI::WindowsAndMessaging::{
                IsIconic, IsWindowVisible, SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW,
                SetWindowPos,
            };
            let Some(embed) = &self.embed else {
                return;
            };
            let owner = embed.owner.0;
            unsafe {
                if IsIconic(owner).as_bool() || !IsWindowVisible(owner).as_bool() {
                    self.hide();
                    return;
                }
            }
            let scale = unsafe { GetDpiForWindow(owner) } as f64 / 96.;
            let mut origin = POINT::default();
            unsafe {
                let _ = ClientToScreen(owner, &mut origin);
            }
            let x = (origin.x as f64 + tile[0] * scale).round() as i32;
            let y = (origin.y as f64 + tile[1] * scale).round() as i32;
            let w = (tile[2] * scale).round().max(1.) as i32;
            let h = (tile[3] * scale).round().max(1.) as i32;
            let physical = [x, y, w, h];
            if embed.placed.get() != Some(physical) || !embed.shown.get() {
                unsafe {
                    let _ = SetWindowPos(
                        embed.hwnd.get(),
                        None,
                        x,
                        y,
                        w,
                        h,
                        SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                }
                embed.placed.set(Some(physical));
                embed.shown.set(true);
            }
            let picture = [rect[0] - tile[0], rect[1] - tile[1], rect[2], rect[3]];
            if embed.picture.get() != picture || embed.tile.get() != tile {
                embed.picture.set(picture);
                embed.tile.set(tile);
                embed.dirty.set(true);
            }
            let output = pm_engine_service::Output {
                width: (rect[2] * scale).round().max(1.) as u32,
                height: (rect[3] * scale).round().max(1.) as u32,
                display: 0,
                headroom: 1.,
                crop: None,
            };
            if self.output.get() != Some(output) {
                self.output.set(Some(output));
                if let Some(v) = &*self.viewer.borrow() {
                    let _ = v.configure(output);
                }
            }
        }
        /// Takes an embedded pane off screen until it is placed again.
        pub fn hide(&self) {
            use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};
            let Some(embed) = &self.embed else {
                return;
            };
            if embed.shown.replace(false) {
                unsafe {
                    let _ = ShowWindow(embed.hwnd.get(), SW_HIDE);
                }
            }
        }
        /// Where an embedded pane's pointer input goes.
        pub fn listen(&self, input: async_channel::Sender<PaneInput>) {
            if let Some(embed) = &self.embed {
                *embed.input.borrow_mut() = Some(input);
            }
        }
        /// The pane's pull-down (title, rows, pick); drawn in its corner.
        pub fn set_menu(&self, menu: PaneMenu) {
            if let Some(embed) = &self.embed {
                *embed.menu.borrow_mut() = Some(menu);
                embed.dirty.set(true);
            }
        }
        /// Attach the popout's viewer to its output; old viewers retire.
        pub fn bind(&mut self, viewer: pm_engine_service::Viewer, _hz: f64) {
            if let Some(old) = self.viewer.borrow_mut().replace(viewer) {
                old.retire();
            }
            self.mirrored = None;
            if let (Some(v), Some(o)) = (&*self.viewer.borrow(), self.output.get()) {
                let _ = v.configure(o);
            }
        }
        /// Whether the popout's window is key (the editor front check).
        pub fn is_key(&self) -> bool {
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() == self.window.0
            }
        }
        /// Stops feeds and retires the viewer; the window closes (WM_CLOSE
        /// through the normal path, as the Mac's `window.close()`). A pane
        /// drops its input channel with it.
        pub fn shutdown(self) {
            if let Some(v) = self.viewer.borrow_mut().take() {
                v.retire();
            }
            if let Some(embed) = &self.embed {
                embed.input.borrow_mut().take();
            }
            pm_shell::request_close(&self.window);
        }
        /// The engine output the popout's layer presents (its content size
        /// at open, re-read on resize).
        pub fn initial_output(&self) -> pm_engine_service::Output {
            self.output.get().unwrap_or(pm_engine_service::Output {
                width: 640,
                height: 360,
                display: 0,
                headroom: 1.,
                crop: None,
            })
        }
        /// The Windows pump pulls presented frames whether or not the
        /// transport runs (scrubs present while stopped), so there is no
        /// link to pause — the Mac's `set_link_paused` is a no-op here.
        pub fn set_link_paused(&self, _paused: bool) {}
    }
    /// A display on the system: monitor handle, work area (the Mac's
    /// `visibleFrame` — the desktop minus taskbars), frame and refresh.
    struct Screen {
        monitor: windows::Win32::Graphics::Gdi::HMONITOR,
        work: windows::Win32::Foundation::RECT,
        frame: windows::Win32::Foundation::RECT,
        hz: u32,
    }
    /// The system's monitors in enumeration order (`NSScreen.screens`).
    fn screens_list() -> Vec<Screen> {
        use windows::Win32::Foundation::LPARAM;
        use windows::core::BOOL;
        use windows::Win32::Graphics::Gdi::{
            DEVMODEW, EnumDisplayMonitors, EnumDisplaySettingsW, ENUM_CURRENT_SETTINGS,
            GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
        };
        unsafe extern "system" fn collect(
            monitor: HMONITOR,
            _: HDC,
            _: *mut windows::Win32::Foundation::RECT,
            data: LPARAM,
        ) -> BOOL {
            let list = &mut *(data.0 as *mut Vec<Screen>);
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            let _ = GetMonitorInfoW(monitor, &mut info as *mut _ as *mut _);
            let mut mode = DEVMODEW::default();
            mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
            let mut hz = 0;
            let name = &info.szDevice;
            let len = name.iter().position(|c| *c == 0).unwrap_or(name.len());
            let name = windows::core::PCWSTR(name[..len].as_ptr());
            if EnumDisplaySettingsW(name, ENUM_CURRENT_SETTINGS, &mut mode).as_bool() {
                hz = mode.dmDisplayFrequency;
            }
            list.push(Screen {
                monitor,
                work: info.monitorInfo.rcWork,
                frame: info.monitorInfo.rcMonitor,
                hz,
            });
            BOOL(1)
        }
        let mut list = Vec::new();
        unsafe {
            let _ = EnumDisplayMonitors(
                None,
                None,
                Some(collect),
                LPARAM(&mut list as *mut _ as isize),
            );
        }
        list
    }
    /// Moves a window onto screen `index`, centred on its work area and
    /// capped to it (`move_to_screen`'s automation on the Mac).
    pub fn move_to_screen(window: &crate::platform::Native, index: usize) -> anyhow::Result<()> {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, SWP_NOZORDER, SetWindowPos};
        let screens = screens_list();
        anyhow::ensure!(index < screens.len(), "no screen {index} ({} screens)", screens.len());
        let visible = screens[index].work;
        let (vw, vh) = (visible.right - visible.left, visible.bottom - visible.top);
        unsafe {
            let mut frame = RECT::default();
            let _ = GetWindowRect(window.0, &mut frame);
            let w = (frame.right - frame.left).min(vw);
            let h = (frame.bottom - frame.top).min(vh);
            let x = visible.left + (vw - w) / 2;
            let y = visible.top + (vh - h) / 2;
            let _ = SetWindowPos(window.0, None, x, y, w, h, SWP_NOZORDER);
        }
        Ok(())
    }
    /// Screens with their frames and refresh (automation; Windows reports
    /// no per-screen EDR headroom, so headroom stays 1).
    pub fn screens() -> Vec<serde_json::Value> {
        screens_list()
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let f = &s.frame;
                serde_json::json!({
                    "display": i + 1,
                    "frame": [f.left, f.top, f.right - f.left, f.bottom - f.top],
                    "headroom": 1.,
                    "potential_headroom": 1.,
                    "max_fps": s.hz,
                })
            })
            .collect()
    }
}
#[cfg(any(target_os = "macos", windows))]
pub use popout::*;

#[cfg(target_os = "macos")]
impl Popout {
    /// Whether the popout's window is key (the editor front check).
    pub fn is_key(&self) -> bool {
        self.window.isKeyWindow()
    }
}

/// Development builds: a View-menu render action by its menu title, for
/// on-screen reviews that must not press a menu item.
#[cfg(debug_assertions)]
pub fn review_action(title: &str) -> Option<Action> {
    match title {
        "Render Selection" => Some(Action::RenderSelection),
        "Keep Rendered" => Some(Action::KeepRendered),
        "Delete Rendered Frames" => Some(Action::DeleteRendered),
        _ => None,
    }
}

/// The viewer action a palette or keyboard command names.
pub fn command_action(command: &str) -> Option<Action> {
    if let Some((mode, _, _)) = CHANNELS.iter().find(|(_, _, c)| *c == command) {
        return Some(Action::Channels(*mode));
    }
    Some(match command {
        "viewer.safeAreas" => Action::SafeAreas,
        "viewer.rulers" => Action::Rulers,
        "viewer.grid" => Action::Grid,
        "viewer.clearGuides" => Action::ClearGuides,
        "viewer.lockGuides" => Action::LockGuides,
        "viewer.snapping" => Action::Snapping,
        "viewer.guides" => Action::Guides,
        "viewer.popout" => Action::Popout,
        "viewer.toggleProxies" => Action::ToggleProxies,
        "viewer.renderSelection" => Action::RenderSelection,
        "viewer.keepRendered" => Action::KeepRendered,
        "viewer.deleteRendered" => Action::DeleteRendered,
        "viewer.applyLut" => Action::ApplyLut,
        "viewer.interpretFootage" => Action::InterpretFootage,
        "viewer.cleanAperture" => Action::CleanAperture,
        "viewer.interpretFile" => Action::Interpret(None),
        _ => {
            if let Some(mode) = command.strip_prefix("viewer.output:") {
                return OutputMode::parse(mode).map(Action::Output);
            }
            if let Some(mode) = command.strip_prefix("viewer.media:") {
                return mode
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| MEDIA_MODES.get(i).map(|(m, _)| *m))
                    .map(Action::Media);
            }
            if let Some(index) = command.strip_prefix("viewer.interpret:") {
                return index
                    .parse::<usize>()
                    .ok()
                    .filter(|i| *i < crate::colour::CAMERA_LOGS.len())
                    .map(|i| Action::Interpret(Some(i)));
            }
            return None;
        }
    })
}
/// The View ▸ Viewer Media row's command for `mode`, `None` for a mode the
/// menu does not list. Checkmarks name the same command the row sends.
pub(crate) fn media_mode_command(mode: MediaMode) -> Option<String> {
    MEDIA_MODES
        .iter()
        .position(|(m, _)| *m == mode)
        .map(|i| format!("viewer.media:{i}"))
}

impl Controller {
    pub fn viewer_action(&mut self, action: Action, cx: &mut Context<Self>) {
        match action {
            Action::Output(mode) => self.set_output_mode(mode, cx),
            // Asking for the channel already shown goes back to the picture.
            Action::Channels(mode) => {
                self.channels = if self.channels == mode {
                    Channels::Rgb
                } else {
                    mode
                };
                self.apply_viewer_options();
                self.update_builtins(cx);
                cx.notify();
            }
            Action::Skimming => self.toggle_skimming(cx),
            Action::AudioSkimming => self.toggle_audio_skimming(cx),
            Action::Rulers | Action::Grid => {
                match action {
                    Action::Rulers => self.rulers = !self.rulers,
                    _ => self.grid = !self.grid,
                }
                let (rulers, grid) = (self.rulers, self.grid);
                if let Some(g) = self.builtins.gizmos.clone() {
                    g.update(cx, |g, cx| g.set_rulers(rulers, grid, cx));
                }
                // The composition fits inside the rulers at the next layout.
                self.apply_viewer_options();
                cx.notify();
            }
            Action::Snapping => {
                if let Some(g) = self.builtins.gizmos.clone() {
                    g.update(cx, |g, cx| g.toggle_snapping(cx));
                    self.apply_viewer_options();
                }
            }
            Action::LockGuides => {
                if let Some(g) = self.builtins.gizmos.clone() {
                    g.update(cx, |g, cx| g.toggle_guides_locked(cx));
                    self.apply_viewer_options();
                }
            }
            Action::ClearGuides => {
                if let Some(g) = self.builtins.gizmos.clone() {
                    g.update(cx, |g, cx| g.clear_guides(cx));
                }
            }
            Action::SafeAreas => self.set_overlays(!self.safe_areas, self.guides, cx),
            Action::Guides => self.set_overlays(self.safe_areas, !self.guides, cx),
            Action::Popout => self.toggle_popout(cx),
            Action::Media(mode) => self.set_media_mode(mode, cx),
            // Premiere's toggle: proxies where they exist, or originals.
            Action::ToggleProxies => self.set_media_mode(
                if proxies_checked(self.media_mode) {
                    MediaMode::Originals
                } else {
                    MediaMode::ProxyPreferred
                },
                cx,
            ),
            Action::ApplyLut => self.apply_lut(cx),
            Action::Interpret(log) => {
                let log = log.map(|index| crate::colour::CAMERA_LOGS[index]);
                self.interpret_selection(log, cx);
            }
            Action::InterpretFootage => self.interpret_footage_sheet(cx),
            Action::CleanAperture => self.crop_selection(cx),
            Action::RenderSelection => self.render_selection(cx),
            Action::KeepRendered => self.keep_rendered(cx),
            Action::DeleteRendered => self.delete_rendered(cx),
        }
    }
    pub fn set_media_mode(&mut self, mode: MediaMode, cx: &mut Context<Self>) {
        self.media_mode = mode;
        self.apply_viewer_options();
        self.publish_offline_media(cx);
        self.update_builtins(cx);
        let label = MEDIA_MODES
            .iter()
            .find(|(m, _)| *m == mode)
            .map_or("", |(_, l)| l);
        self.message = format!("Viewer media: {label}");
        cx.notify();
    }
    pub fn set_output_mode(&mut self, mode: OutputMode, cx: &mut Context<Self>) {
        self.output_mode = mode;
        self.apply_viewer_options();
        self.message = format!("Viewer output: {}", mode.label());
        cx.notify();
    }
    pub fn set_overlays(&mut self, safe: bool, guides: bool, cx: &mut Context<Self>) {
        self.safe_areas = safe;
        self.guides = guides;
        self.apply_viewer_options();
        cx.notify();
    }
    /// The outline and handles: drawn by the app over the picture
    /// (`gizmo_layer`), on screen with the first picture of the revision
    /// they show (`gizmo_depicts`), never ahead of it.
    pub fn set_gizmos(
        &mut self,
        lines: Vec<OverlayLine>,
        at: Option<crate::gizmo_layer::Placement>,
    ) {
        let host = self.host.borrow();
        let Some(parent) = crate::gizmo_layer::layer_of(&host.viewer_view()) else {
            return;
        };
        let scale = crate::platform::backing_scale(&host.window) as f64;
        drop(host);
        self.gizmo_lock.attach(parent);
        self.gizmo_lock.draw(crate::gizmo_layer::Drawing {
            depicts: if at.is_some() {
                self.gizmo_depicts
            } else {
                crate::gizmo_layer::Depicts::Now
            },
            lines,
            marks: self.gizmo_marks.clone(),
            at,
            scale,
            since: std::time::Instant::now(),
        });
    }
    /// The picture on screen finished: outlines waiting for it (or an
    /// earlier one) that its present didn't take show now; one waiting past
    /// `GIZMO_WAIT_AT_MOST` (a failed frame, a hidden viewer) shows anyway.
    pub fn settle_gizmos(&self, frame: Option<&pm_engine_service::FrameReport>) {
        if let Some(frame) = frame {
            self.gizmo_lock.retired(frame.stamp.revision);
        }
        if self
            .gizmo_lock
            .waiting_since()
            .is_some_and(|since| since.elapsed() >= GIZMO_WAIT_AT_MOST)
        {
            self.gizmo_lock.flush();
        }
    }
    /// Guides first; a huge selection loses its last boxes, never the guides.
    /// Lines that can't be drawn (a zero-size composition, a transform
    /// beyond a float) are left out, never unwrapped: this runs on the main
    /// thread for whatever the document holds.
    fn overlay(&self) -> OverlayGeometry {
        OverlayGeometry::lossy(overlay_lines(self.safe_areas, self.guides, &self.guide_look))
            .with_channels(self.channels)
    }
    /// A look changed the viewer's guides: both viewers draw them again.
    pub fn follow_guide_look(&mut self, t: &pm_design::Tokens) {
        let look = t.look.styles.materials.guides;
        if self.guide_look != look {
            self.guide_look = look;
            self.apply_viewer_options();
        }
    }
    /// Re-applies output mode, media, Preview Resolution and overlays to
    /// every viewer of this editor (after any viewer is created or an option
    /// changes).
    pub fn apply_viewer_options(&mut self) {
        #[cfg(target_os = "macos")]
        let mtm = MainThreadMarker::new().unwrap();
        let popout = self.popout.as_ref().and_then(|p| p.viewer.borrow().clone());
        // Selection gizmos belong to the editing viewer alone.
        let geometries = [
            (self.viewer.as_ref(), self.overlay()),
            (
                popout.as_ref(),
                OverlayGeometry::lossy(overlay_lines(self.safe_areas, self.guides, &self.guide_look))
                    .with_channels(self.channels),
            ),
        ];
        for (viewer, geometry) in geometries {
            let Some(viewer) = viewer else { continue };
            #[cfg(target_os = "macos")]
            let mastering = viewer.mastering(mtm, self.output_mode.mastering());
            #[cfg(windows)]
            let mastering = viewer.mastering(self.output_mode.mastering());
            if let Err(e) = mastering
                .and_then(|_| viewer.media_mode(self.media_mode))
                .and_then(|_| viewer.quality(self.quality))
                .and_then(|_| viewer.focus_group(self.focus_group.clone()))
                .and_then(|_| viewer.safe_areas(geometry))
            {
                self.message = format!("Viewer: {e}");
            }
        }
        update_checks(
            self.output_mode,
            self.media_mode,
            self.channels,
            [self.rulers, self.grid],
            self.safe_areas,
            self.guides,
            self.popout.is_some(),
        );
    }
    pub fn toggle_popout(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.popout.take() {
            p.shutdown();
            self.apply_viewer_options();
            cx.notify();
            return;
        }
        #[cfg(target_os = "macos")]
        let title = format!("{} — Viewer", self.host.borrow().window.title());
        #[cfg(windows)]
        let title = format!("{} — Viewer", self.host.borrow().title());
        #[cfg(target_os = "macos")]
        let opened = Popout::open(&self.engine.metal_device(), &title);
        #[cfg(windows)]
        let opened = {
            let owner = self.host.borrow().window;
            Popout::open(&self.engine.device(), &title, owner, cx)
        };
        match opened {
            Ok((popout, closed)) => {
                self.popout = Some(popout);
                self.rebuild_popout_viewer();
                cx.spawn(async move |this, cx| {
                    if closed.recv().await.is_ok() {
                        let _ = this.update(cx, |v, cx| {
                            if let Some(p) = v.popout.take() {
                                p.shutdown();
                            }
                            v.apply_viewer_options();
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            Err(e) => self.message = format!("Popout viewer failed: {e}"),
        }
        self.apply_viewer_options();
        cx.notify();
    }
    /// A new document (or a first popout) needs a popout viewer for it.
    pub fn rebuild_popout_viewer(&mut self) {
        let (Some(popout), Some(p)) = (&mut self.popout, &self.published) else {
            return;
        };
        let comp = p.snapshot.render_comp();
        let hz = std::env::var("PM_NATIVE_VERIFY_HZ")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(120.);
        // The popout follows the window's extensions from its first frame,
        // as the editor's viewer does.
        let fed = self.engine.viewer_fed(
            pm_engine_service::ViewerConfig {
                snapshot: p.snapshot.clone(),
                composition: comp,
                media: self.media.clone(),
                output: popout.initial_output(),
                layer: Some(popout.layer.clone()),
                rate: self.rate,
                end: Some(
                    (crate::session::composition_duration(p)
                        * pm_protocol::common::TICKS_PER_SECOND as f64) as i64,
                ),
                audio: false,
            },
            &self.resource_feed,
        );
        match fed {
            Ok(viewer) => popout.bind(viewer, hz),
            Err(e) => self.message = format!("Popout viewer failed: {e}"),
        }
        self.apply_viewer_options();
    }
    /// Mirrors the editor transport: play/pause state and the paused frame.
    pub fn sync_popout(&mut self, clock: &pm_protocol::clock::ClockSample) {
        use pm_protocol::clock::{SeekMode, TransportCommand, TransportState};
        let Some(popout) = &mut self.popout else {
            return;
        };
        let Some(viewer) = popout.viewer.borrow().clone() else {
            return;
        };
        let playing = clock.state != TransportState::Stopped && clock.rate.num != 0;
        let time = clock.media_time.get();
        let want = (playing, if playing { 0 } else { time });
        if popout.mirrored == Some(want) {
            return;
        }
        let result = if playing {
            viewer
                .command(TransportCommand::Seek {
                    time: clock.media_time,
                    mode: SeekMode::Exact,
                })
                .and_then(|_| viewer.command(TransportCommand::Play { rate: clock.rate }))
        } else {
            viewer.scrub(clock.media_time)
        };
        if result.is_ok() {
            popout.mirrored = Some(want);
        }
        popout.set_link_paused(!playing);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn output_modes_parse_and_map_to_valid_engine_mastering() {
        for mode in OutputMode::ALL {
            assert_eq!(OutputMode::parse(mode.name()), Some(mode));
            mode.mastering().params().unwrap();
        }
        assert_eq!(OutputMode::parse("HDR10"), Some(OutputMode::Pq));
        assert_eq!(OutputMode::parse("rec709"), None);
        assert_eq!(OutputMode::Sdr.mastering(), Mastering::LinearP3);
        assert_eq!(OutputMode::Pq.mastering().params().unwrap()[0], 1.);
        assert_eq!(OutputMode::Hlg.mastering().params().unwrap()[0], 2.);
    }
    /// Looks slice 5: the viewer scope's `materials.guides` colour the
    /// guides and safe areas (both viewers draw `overlay_lines`); stock
    /// keeps today's colours, and a look keeps the stock alpha.
    #[test]
    fn guide_colours_follow_the_viewer_look() {
        let stock = overlay_lines(true, true, &Default::default());
        assert!(stock[..8].iter().all(|l| l.color == SAFE_COLOR));
        assert!(stock[8..].iter().all(|l| l.color == GUIDE_COLOR));
        let t = pm_design::Tokens::new(pm_design::Scheme::Dark, pm_design::Accessibility::default())
            .with_recipes(std::sync::Arc::new(
                pm_design::look::Recipes::parse(&serde_json::json!({"scopes":{"viewer":{"materials":{"guides":{"color":"#ffffff","safe":"#ff0000"}}}}}))
                    .unwrap(),
            ));
        assert_eq!(t.panel("timeline").look.styles.materials.guides, Default::default());
        let look = t.panel("viewer").look.styles.materials.guides;
        let lines = overlay_lines(true, true, &look);
        let near = |a: [f32; 4], b: [f32; 4]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-4);
        assert!(lines[8..].iter().all(|l| near(l.color, [1., 1., 1., GUIDE_COLOR[3]])), "{:?}", lines[8].color);
        // sRGB red in linear P3: mostly red with a little green and blue.
        let red = lines[0].color;
        assert!(red[0] > 0.8 && red[1] < 0.05 && red[2] < 0.02 && red[3] == SAFE_COLOR[3], "{red:?}");
        assert_eq!(lines.iter().map(|l| l.ends).collect::<Vec<_>>(), stock.iter().map(|l| l.ends).collect::<Vec<_>>());
    }
    #[test]
    fn overlays_are_normalized_closed_rectangles_and_fit_the_engine_limit() {
        assert!(overlay_lines(false, false, &Default::default()).is_empty());
        let safe = overlay_lines(true, false, &Default::default());
        assert_eq!(safe.len(), 8);
        // Action safe inset 3.5 %, title safe 5 % on every edge.
        assert!((safe[0].ends[0] - 0.035).abs() < 1e-6);
        assert!((safe[4].ends[0] - 0.05).abs() < 1e-6);
        for rect in safe.chunks(4) {
            for i in 0..4 {
                let (end, next) = (&rect[i].ends[2..], &rect[(i + 1) % 4].ends[..2]);
                assert_eq!(end, next, "edges join into a closed rectangle");
            }
        }
        let all = overlay_lines(true, true, &Default::default());
        assert_eq!(all.len(), 8 + 4 + 2);
        assert!(all.len() <= OverlayGeometry::MAX_LINES);
        assert!(
            all.iter()
                .all(|l| l.ends.iter().all(|v| (0. ..=1.).contains(v)))
        );
        OverlayGeometry::new(all).unwrap();
    }
    #[test]
    fn menu_tags_round_trip() {
        for action in Action::ALL {
            assert_eq!(Action::from_tag(action.tag()), Some(action));
        }
        assert_eq!(Action::from_tag(-1), None);
        assert_eq!(Action::from_tag(99), None);
        // Every item View builds carries a tag (the guide toggles had none,
        // and building the menu panicked at launch).
        for (_, action) in GUIDE_TOGGLES {
            assert_eq!(Action::from_tag(action.tag()), Some(action));
        }
    }
    /// Building the View menu tags every item; an action missing from
    /// `Action::ALL` stopped the app at launch (Lock Guides and Snapping).
    #[test]
    fn every_menu_action_has_a_tag() {
        // Exhaustive: a new kind of action does not compile here until it is
        // listed, and then it must be in `ALL`.
        fn kinds(action: Action) -> Vec<Action> {
            match action {
                Action::Output(_) => OutputMode::ALL.map(Action::Output).to_vec(),
                Action::Channels(_) => CHANNELS.map(|(c, _, _)| Action::Channels(c)).to_vec(),
                Action::Media(_) => vec![
                    Action::Media(MediaMode::Automatic),
                    Action::Media(MediaMode::Originals),
                    Action::Media(MediaMode::ProxyPreferred),
                    Action::Media(MediaMode::ProxyOnly),
                ],
                Action::Interpret(_) => std::iter::once(None)
                    .chain((0..crate::colour::CAMERA_LOGS.len()).map(Some))
                    .map(Action::Interpret)
                    .collect(),
                Action::Rulers
                | Action::Grid
                | Action::ClearGuides
                | Action::LockGuides
                | Action::Snapping
                | Action::SafeAreas
                | Action::Guides
                | Action::Popout
                | Action::ToggleProxies
                | Action::ApplyLut
                | Action::InterpretFootage
                | Action::CleanAperture
                | Action::RenderSelection
                | Action::KeepRendered
                | Action::DeleteRendered
                | Action::Skimming
                | Action::AudioSkimming => vec![action],
            }
        }
        let every = [
            Action::Output(OutputMode::Sdr),
            Action::Channels(Channels::Rgb),
            Action::Media(MediaMode::Automatic),
            Action::Interpret(None),
            Action::Rulers,
            Action::Grid,
            Action::ClearGuides,
            Action::LockGuides,
            Action::Snapping,
            Action::SafeAreas,
            Action::Guides,
            Action::Popout,
            Action::ToggleProxies,
            Action::ApplyLut,
            Action::InterpretFootage,
            Action::CleanAperture,
            Action::RenderSelection,
            Action::KeepRendered,
            Action::DeleteRendered,
            Action::Skimming,
            Action::AudioSkimming,
        ];
        for action in every
            .into_iter()
            .flat_map(kinds)
            .chain(GUIDE_TOGGLES.map(|(_, a)| a))
        {
            assert!(Action::ALL.contains(&action), "{action:?} has no menu tag");
        }
    }
}

const GUIDE_TOGGLES: [(&str, Action); 2] = [
    ("Lock Guides", Action::LockGuides),
    ("Viewer Snapping", Action::Snapping),
];
fn guide_checked(action: Action, locked: bool, snapping: bool) -> bool {
    match action {
        Action::LockGuides => locked,
        Action::Snapping => snapping,
        _ => false,
    }
}
#[cfg(test)]
mod guide_menu_tests {
    use super::*;
    #[test]
    fn guide_toggles_follow_their_independent_states() {
        assert!(matches!(
            GUIDE_TOGGLES[0],
            ("Lock Guides", Action::LockGuides)
        ));
        assert!(matches!(
            GUIDE_TOGGLES[1],
            ("Viewer Snapping", Action::Snapping)
        ));
        for locked in [false, true] {
            for snapping in [false, true] {
                assert_eq!(guide_checked(GUIDE_TOGGLES[0].1, locked, snapping), locked);
                assert_eq!(
                    guide_checked(GUIDE_TOGGLES[1].1, locked, snapping),
                    snapping
                );
            }
        }
    }
}

fn proxies_checked(media: MediaMode) -> bool {
    matches!(media, MediaMode::ProxyPreferred | MediaMode::ProxyOnly)
}

#[cfg(test)]
#[test]
fn toggle_proxies_check_follows_viewer_media_mode() {
    for (mode, checked) in [
        (MediaMode::Automatic, false),
        (MediaMode::Originals, false),
        (MediaMode::ProxyPreferred, true),
        (MediaMode::ProxyOnly, true),
    ] {
        assert_eq!(proxies_checked(mode), checked, "{mode:?}");
    }
}
