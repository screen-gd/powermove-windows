//! Windows sheets. A Mac sheet slides down from under its window's title bar
//! and locks the window behind it; here it is a GPUI overlay inside the
//! editor window: a dim scrim that swallows input, then the sheet card at
//! the toolbar's bottom edge dropping in over `SLIDE_MS` (0.25 s, the AppKit
//! sheet slide) on the layout spring. Controls only enqueue their stable ids
//! on the `actions` channel — the same contract `sheets.rs`'s AppKit target
//! keeps — so callers read values and validate on their own turn.
use crate::kit::{self, Button as KitButton, Kit, Recipes as _};
use crate::text::{TextEvent, TextField, TextKind};
use crate::view::Editor;
use gpui::{prelude::*, *};
use pm_design::Tokens;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Instant;

/// The sheet's slide: AppKit's beginSheet animation is ~0.25 s.
pub const SLIDE_MS: u64 = 250;
/// The drop the card makes: from `DROP` points above its rest position.
const DROP: f32 = 28.;

/// A live text value shared with the presented sheet's control map
/// (`sheet_layout::native::Field::text` is the same `Rc`).
pub type TextCell = Rc<RefCell<String>>;
/// A live boolean (a switch's on, a button's enabled).
pub type Flag = Rc<Cell<bool>>;
/// A pop-up's selected index.
pub type Selected = Rc<Cell<Option<usize>>>;

/// The sheet's own metrics, resolved from `SheetLayout` by the caller.
#[derive(Clone, Debug)]
pub struct Dims {
    pub width: f32,
    pub inset: f32,
    pub pad: f32,
    pub value_column: f32,
    pub row: f32,
    pub field: f32,
    pub gap: f32,
    /// `metrics.row`: the least height of a row with no notes or controls.
    pub bare_row: f32,
    /// `metrics.group_radius`: the cards' corner radius.
    pub card_radius: f32,
}
impl Dims {
    /// Every line of text starts here (`SheetLayout::text_x`).
    pub fn text_x(&self) -> f32 {
        self.inset + self.pad
    }
    /// Where a label's frame starts (`text_x - LABEL_LEAD`).
    pub fn label_x(&self) -> f32 {
        self.text_x() - 2.
    }
    /// Trailing controls end a row inset inside the card.
    pub fn control_right(&self) -> f32 {
        self.width - self.inset - self.pad
    }
    pub fn card_width(&self) -> f32 {
        self.width - 2. * self.inset
    }
    /// A text field's width (`SheetLayout::text_width`).
    pub fn text_width(&self) -> f32 {
        self.value_column.min((self.card_width() / 2.).floor())
    }
    /// A number field's width (`SheetLayout::number_width`).
    pub fn number_width(&self) -> f32 {
        (self.value_column / 3.).floor()
    }
    /// The `×` between a pair (`SheetLayout::cross_width`).
    pub fn cross_width(&self) -> f32 {
        (self.field / 2.).round()
    }
}

/// A description line under a row's title, live for `describe(id, ..)`.
#[derive(Clone)]
pub struct Note {
    pub text: Rc<RefCell<String>>,
    pub rgb: Rc<Cell<u32>>,
    /// The height the line was reserved at (`line_reserving`); unused for now.
    pub reserve: String,
}
impl Note {
    pub fn new(text: &str, rgb: u32) -> Self {
        Self {
            text: Rc::new(RefCell::new(text.to_owned())),
            rgb: Rc::new(Cell::new(rgb)),
            reserve: text.to_owned(),
        }
    }
}

/// One row's trailing control.
#[derive(Clone)]
pub enum Control {
    /// A single-line text field (the value column, ≤ half the card).
    Text {
        id: String,
        value: TextCell,
        secure: bool,
        enabled: bool,
        placeholder: Option<&'static str>,
    },
    /// A right-aligned number field with an optional unit.
    Number {
        id: String,
        value: TextCell,
        unit: String,
        enabled: bool,
    },
    /// `a × b` (a size), each its own field and id.
    Pair {
        a: (String, TextCell),
        b: (String, TextCell),
        unit: String,
        enabled: bool,
    },
    /// A pop-up button of `items`; picking sets `selected` and sends `id`.
    Popup {
        id: String,
        items: Vec<String>,
        selected: Selected,
        enabled: bool,
    },
    /// The system switch (`Checkbox` surfaces read it as "true"/"false").
    Switch { id: String, on: Flag, enabled: bool },
    /// A colour swatch; clicking opens the spec's `colour_well` picker (the
    /// app's GPUI panel) as a popover at the pointer, and each change writes
    /// `value` so `changed_colour` sees it.
    Swatch { id: String, value: TextCell },
}

/// A swatch click's ask of the app-provided picker (`Spec::colour_well`):
/// `live` gets each `#RRGGBB` while the picker's value moves (NSColorWell's
/// live colour), `closed` runs once when the picker ends so the overlay
/// drops the popover.
pub struct WellRequest {
    /// The swatch's seeded colour; `None` leaves the picker's default.
    pub initial: Option<u32>,
    /// The popover's anchor: the pointer's window point.
    pub at: Point<Pixels>,
    /// The sheet's theme, handed through for the picker.
    pub tokens: Tokens,
    /// Called with `#RRGGBB` on every picker change (the final one included).
    pub live: Rc<dyn Fn(String)>,
    /// Runs once when the picker finishes or the sheet ends.
    pub closed: Rc<dyn Fn(&mut App)>,
}
/// The app-side picker factory `sheets_win` installs on a `Spec` (the
/// `Picker` view lives in the app crate).
pub type WellPick = dyn Fn(&WellRequest, &mut Window, &mut App) -> AnyView;

/// One content item down the sheet's text column.
#[derive(Clone)]
pub enum Item {
    /// A line outside the cards (title, introduction, warning).
    Line { note: Note, size: f32, semibold: bool },
    /// A quiet medium-weight heading over the card of rows that follows.
    Heading(String),
    /// A card row: title over notes, trailing controls.
    Row {
        label: String,
        notes: Vec<Note>,
        controls: Vec<Control>,
        numeric: bool,
        /// The row is its own control's title (a checkbox lead).
        lead: Option<Control>,
    },
    /// A multi-line editor as a card of its own, `lines` high.
    Editor { id: String, value: TextCell, lines: usize },
}

/// A footer button. `default` is the accent one Return presses; `cancel`
/// is what Escape presses. `key` is any extra key equivalent (⌘D's "Don't
/// Save" is `ctrl+d` here).
#[derive(Clone)]
pub struct SheetButton {
    pub id: String,
    pub label: String,
    pub enabled: Flag,
    pub default: bool,
    pub cancel: bool,
    pub destructive: bool,
    pub key: Option<gpui::Keystroke>,
}

/// Everything the overlay needs to draw and drive a presented sheet.
pub struct Spec {
    pub title: String,
    pub dims: Dims,
    pub items: Vec<Item>,
    /// Buttons in reading order (left→right); the footer places them at the
    /// trailing edge.
    pub buttons: Vec<SheetButton>,
    /// The field the sheet opens editing (`first` of `present`).
    pub first: Option<String>,
    /// The validation line above the buttons (`set_footer_message`).
    pub footer_message: Rc<RefCell<(String, u32)>>,
    /// Field ids → their note handles, for `OpenSheet::describe`.
    pub notes: BTreeMap<String, Note>,
    /// Control ids whose rows are hidden after the sheet opened (`show_row`).
    pub hidden_rows: RefCell<BTreeMap<String, bool>>,
    /// The app-provided colour-well picker factory; a swatch click asks it
    /// for a popover view (`sheets_win` fills it in `present`).
    pub colour_well: Option<Rc<WellPick>>,
}
impl Default for Spec {
    fn default() -> Self {
        Self {
            title: String::new(),
            dims: Dims {
                width: 480.,
                inset: 20.,
                pad: 10.,
                value_column: 240.,
                row: 36.,
                field: 22.,
                gap: 8.,
                bare_row: 28.,
                card_radius: 10.,
            },
            items: Vec::new(),
            buttons: Vec::new(),
            first: None,
            footer_message: Rc::new(RefCell::new((String::new(), 0))),
            notes: BTreeMap::new(),
            hidden_rows: RefCell::new(BTreeMap::new()),
            colour_well: None,
        }
    }
}

/// A presented sheet: its description, its live field entities and the id
/// channel the caller listens on.
pub struct Open {
    pub spec: Spec,
    pub actions: async_channel::Sender<String>,
    /// Set instead of `actions` for alerts: called with the control id.
    pub on_action: Option<Box<dyn Fn(&str)>>,
    /// Alerts end on the first action, as NSAlert's sheet does; the overlay
    /// takes the sheet down at the next draw (`end_requested`).
    pub end_on_action: Cell<bool>,
    /// Set by `send` once an end-on-action control fired; the overlay ends
    /// the sheet, since `send` runs under the borrow it would need to take.
    pub end_requested: Cell<bool>,
    /// `use_sheet_keys`: Return/Escape send "apply"/"cancel".
    pub sheet_keys: Cell<bool>,
    /// A notice asks nothing: `dismiss_notice` ends it instead of letting it
    /// hold a close or a quit.
    pub notice: Cell<bool>,
    pub fields: RefCell<BTreeMap<String, Entity<TextField>>>,
    subs: RefCell<Vec<Subscription>>,
    /// An open colour-well popover: the app view and its anchor point.
    pub swatch_pop: RefCell<Option<(AnyView, Point<Pixels>)>>,
    pub opened: Instant,
    pub scroll: Cell<f32>,
}
impl Open {
    pub fn new(spec: Spec, actions: async_channel::Sender<String>) -> Self {
        Self {
            spec,
            actions,
            on_action: None,
            end_on_action: Cell::new(false),
            end_requested: Cell::new(false),
            sheet_keys: Cell::new(false),
            notice: Cell::new(false),
            fields: RefCell::new(BTreeMap::new()),
            subs: RefCell::new(Vec::new()),
            swatch_pop: RefCell::new(None),
            opened: Instant::now(),
            scroll: Cell::new(0.),
        }
    }
    /// Drive each sheet from its presentation time, even on Home without an
    /// editor animation tick.
    fn slide_progress(&self, now: Instant, reduce_motion: bool) -> f32 {
        let elapsed = now.saturating_duration_since(self.opened).as_secs_f64();
        let duration = SLIDE_MS as f64 / 1000.;
        if reduce_motion || elapsed >= duration {
            return 1.;
        }
        let spring = pm_design::motion::Spring::settling(duration);
        let slide = pm_design::motion::Analytic {
            from: 0.,
            velocity: 0.,
            target: 1.,
            mass: 1.,
            stiffness: spring.stiffness.into(),
            damping: spring.damping.into(),
        };
        slide.sample(elapsed).0 as f32
    }

    /// Enqueue `id` the way the AppKit `control:` target does.
    pub fn send(&self, id: &str) {
        if let Some(f) = &self.on_action {
            f(id);
        } else {
            let _ = self.actions.try_send(id.to_owned());
        }
        if self.end_on_action.get() {
            self.end_requested.set(true);
        }
    }
    /// The button Return presses (`sheet_keys` overrides to "apply").
    pub fn apply(&self) {
        if self.sheet_keys.get() {
            self.send("apply");
        } else if let Some(b) = self.spec.buttons.iter().find(|b| b.default && b.enabled.get()) {
            self.send(&b.id.clone());
        }
    }
    /// The button Escape presses (`sheet_keys` overrides to "cancel").
    pub fn cancel(&self) {
        if self.sheet_keys.get() {
            self.send("cancel");
        } else if let Some(b) = self.spec.buttons.iter().find(|b| b.cancel) {
            let id = b.id.clone();
            self.send(&id);
        }
    }
}

impl crate::win::host::Host {
    /// Present `spec` on this window's overlay (`OpenSheet::present`).
    pub fn sheet_open(&self, spec: Spec, actions: async_channel::Sender<String>) {
        *self.sheet.borrow_mut() = Some(Open::new(spec, actions));
        self.repaint();
    }
    /// Take the sheet down (`OpenSheet::close`, `endSheet`).
    pub fn sheet_close(&self) {
        self.sheet.borrow_mut().take();
        self.repaint();
    }
    /// Show or hide the row holding control `id` in the live sheet, then
    /// repaint so the row's height leaves or rejoins the card immediately.
    pub fn sheet_show_row(&self, id: &str, shown: bool) {
        if let Some(open) = self.sheet.borrow().as_ref() {
            open.spec.hidden_rows.borrow_mut().insert(id.into(), !shown);
            self.repaint();
        }
    }
    /// The overlay is host state, not an entity: paint it without waiting
    /// for a `cx.notify` nobody sends. A bare `InvalidateRect` only presents;
    /// the platform's own force-render message rebuilds the element tree too
    /// (gpui_windows' `WM_GPUI_FORCE_UPDATE_WINDOW`, WM_USER+5).
    pub(crate) fn repaint(&self) {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_USER};
        unsafe {
            let _ = PostMessageW(Some(self.window.0), WM_USER + 5, WPARAM(0), LPARAM(0));
        }
    }
    /// A sheet is attached to this window.
    pub fn sheet_attached(&self) -> bool {
        self.sheet.borrow().is_some()
    }
}

/// Keys while a sheet is up: Return presses the default button, Escape the
/// cancel one (`use_sheet_keys` swaps both to "apply"/"cancel"). Other keys
/// pass through so sheet fields and buttons still work.
pub fn key(host: &std::cell::RefCell<crate::win::host::Host>, event: &KeyDownEvent) -> bool {
    let host = host.borrow_mut();
    let mut slot = host.sheet.borrow_mut();
    let Some(open) = slot.as_mut() else {
        return false;
    };
    let key = event.keystroke.key.as_str();
    // While a colour-well popover is up the picker owns Escape (it finishes
    // or cancels); reaching the sheet here would end the sheet itself.
    let fired = match key {
        "escape" if open.swatch_pop.borrow().is_some() => false,
        "escape" => {
            open.cancel();
            true
        }
        "enter" => {
            open.apply();
            true
        }
        _ => {
            // Key equivalents like ⌘D ("Don't Save") on the quit alert.
            if let Some(b) = open
                .spec
                .buttons
                .iter()
                .find(|b| b.enabled.get() && b.key.as_ref() == Some(&event.keystroke))
            {
                let id = b.id.clone();
                open.send(&id);
                true
            } else {
                false
            }
        }
    };
    // An alert ended by this key comes down now (`send` holds only `&self`).
    if fired && open.end_requested.replace(false) {
        slot.take();
        drop(slot);
        host.repaint();
    }
    fired
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

fn control_ids(control: &Control) -> Vec<&str> {
    match control {
        Control::Text { id, .. }
        | Control::Number { id, .. }
        | Control::Popup { id, .. }
        | Control::Switch { id, .. }
        | Control::Swatch { id, .. } => vec![id.as_str()],
        Control::Pair { a, b, .. } => vec![a.0.as_str(), b.0.as_str()],
    }
}

fn row_hidden(spec: &Spec, controls: &[Control], lead: &Option<Control>) -> bool {
    let hidden = spec.hidden_rows.borrow();
    controls
        .iter()
        .chain(lead.iter())
        .flat_map(control_ids)
        .any(|id| hidden.get(id).copied().unwrap_or(false))
}

/// A sheet pop-up's rows, each carrying its flattened index as `pick:N` so
/// the pop-up surface fulfils the sheet callback rather than sending a host
/// command named `pick`.
fn popup_entries(items: &[String]) -> Vec<crate::host_model::MenuEntry> {
    items
        .iter()
        .enumerate()
        .map(|(index, label)| crate::host_model::MenuEntry::item(label, format!("pick:{index}")))
        .collect()
}

/// The sheet overlay: the scrim, then the card dropping from under the
/// toolbar. Drawn inside the editor window (`render_workspace`'s last child).
pub fn overlay(
    host: &Rc<RefCell<crate::win::host::Host>>,
    kit: &Kit,
    w: &mut Window,
    cx: &mut Context<Editor>,
) -> Option<gpui::AnyElement> {
    let t = kit.t.clone();
    let (c, m) = (&t.colors, &t.metrics);
    let borrow = host.borrow();
    let mut open_ref = borrow.sheet.borrow_mut();
    // An ended alert's action already ran; the overlay comes down here, the
    // first draw after it (`send` holds only `&self`).
    if open_ref.as_ref().is_some_and(|open| open.end_requested.get()) {
        open_ref.take();
    }
    let open = open_ref.as_mut()?;
    let at = open.slide_progress(Instant::now(), t.accessibility.reduce_motion);
    if at < 1. {
        w.request_animation_frame();
    }
    let d = open.spec.dims.clone();
    let title = open.spec.title.clone();
    let footer_message = open.spec.footer_message.clone();
    let buttons: Vec<SheetButton> = open.spec.buttons.clone();
    let scrim = div()
        .id("sheet-scrim")
        .occlude()
        .absolute()
        .inset_0()
        .bg(kit::ink(0x000000, 0.28))
        // A sheet locks its window: the scrim swallows everything that lands
        // behind the card.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
        .on_click(|_, _, cx| cx.stop_propagation())
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation());

    // Content down the text column: title line, then items, then footer.
    let mut column: Vec<gpui::AnyElement> = Vec::new();
    column.push(
        div()
            .id("sheet-title")
            .pl(px(d.label_x()))
            .pt(px(d.inset))
            .text_size(px(t.typography.heading))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(rgb(c.text))
            .child(title)
            .into_any_element(),
    );
    let mut card: Option<Stateful<Div>> = None;
    let mut card_rows: usize = 0;
    let mut after_title = true;
    for index in 0..open.spec.items.len() {
        let item = open.spec.items[index].clone();
        if let Item::Row { controls, lead, .. } = &item
            && row_hidden(&open.spec, controls, lead)
        {
            continue;
        }
        match &item {
            Item::Line { note, size, semibold } => {
                if let Some(c) = card.take() {
                    column.push(finish_card(c, &d, card_rows));
                    card_rows = 0;
                }
                let text = note.text.borrow().clone();
                column.push(
                    div()
                        .pl(px(d.label_x()))
                        .when(after_title, |d| d.pt(px(t.space.md)))
                        .when(!after_title, |d| d.pt(px(t.space.xs)))
                        .text_size(px(*size))
                        .when(*semibold, |d| d.font_weight(gpui::FontWeight::SEMIBOLD))
                        .text_color(rgb(note.rgb.get()))
                        .child(text)
                        .into_any_element(),
                );
                let _ = index;
            }
            Item::Heading(title) => {
                if let Some(c) = card.take() {
                    column.push(finish_card(c, &d, card_rows));
                    card_rows = 0;
                }
                column.push(
                    div()
                        .pl(px(d.label_x()))
                        .pt(px(if after_title { t.space.md } else { t.space.sm }))
                        .pb(px(m.gap))
                        .text_size(px(t.typography.label))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(rgb(c.secondary))
                        .child(title.clone())
                        .into_any_element(),
                );
            }
            Item::Editor { id, value, lines } => {
                if let Some(c) = card.take() {
                    column.push(finish_card(c, &d, card_rows));
                    card_rows = 0;
                }
                let field = field_for(open, id, value, TextKind::Multiline, "", &t, w, cx);
                let height = (*lines as f32)
                    * (t.typography.body * t.typography.dense_leading).ceil()
                    + 2. * t.space.md;
                column.push(
                    div()
                        .mx(px(d.inset))
                        .mt(px(d.gap))
                        .h(px(height))
                        .bg(rgb(c.fill))
                        .rounded(px(d.card_radius))
                        .overflow_hidden()
                        .child(field)
                        .into_any_element(),
                );
            }
            Item::Row { label, notes, controls, numeric, lead } => {
                let card = card.get_or_insert_with(|| {
                    div()
                        .id(SharedString::from(format!("sheet-card-{}", column.len())))
                        .mx(px(d.inset))
                        .mt(px(if index == 1 { d.pad } else { d.gap }))
                        .bg(rgb(c.fill))
                        .rounded(px(d.card_radius))
                });
                if card_rows > 0 {
                    // A hairline between rows, inset to the text column.
                    *card = std::mem::replace(card, div().id("sheet-card-next")).child(
                        div()
                            .h(px(m.border.max(1.)))
                            .mx(px(d.pad))
                            .bg(rgb(c.separator)),
                    );
                }
                card_rows += 1;
                let row = row_element(label, notes, controls, *numeric, lead, &d, open, kit, w, cx);
                *card = std::mem::replace(card, div().id("sheet-card-next")).child(row);
            }
        }
        after_title = false;
    }
    if let Some(c) = card.take() {
        column.push(finish_card(c, &d, card_rows));
    }
    // The validation line shows only while it has a message.
    let (message, message_rgb) = footer_message.borrow().clone();
    if !message.is_empty() {
        column.push(
            div()
                .pl(px(d.label_x()))
                .pt(px(t.space.md))
                .text_size(px(t.typography.label))
                .text_color(rgb(message_rgb))
                .child(message)
                .into_any_element(),
        );
    }
    // Buttons at the trailing edge in reading order (Cancel before the
    // default), spaced `space.md`.
    let buttons = buttons
        .iter()
        .map(|b| {
            let kind = if b.default {
                KitButton::Primary
            } else if b.destructive {
                KitButton::Destructive
            } else {
                KitButton::Neutral
            };
            let (id, enabled) = (b.id.clone(), b.enabled.get());
            kit.button(SharedString::from(format!("sheet-btn-{id}")), b.label.clone(), kind, None, None)
                .when(!enabled, |b| kit.disabled(b))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(host) = &this.host {
                        let end = {
                            let host = host.borrow();
                            let open = host.sheet.borrow();
                            open.as_ref().is_some_and(|open| {
                                open.send(&id);
                                open.end_requested.replace(false)
                            })
                        };
                        if end {
                            host.borrow().sheet_close();
                        }
                        let _ = cx;
                    }
                }))
                .into_any_element()
        })
        .collect::<Vec<_>>();
    column.push(
        div()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(t.space.md))
            .px(px(d.inset))
            .pt(px(t.space.xl))
            .pb(px(d.inset))
            .children(buttons)
            .into_any_element(),
    );

    let left = (f32::from(w.viewport_size().width) - d.width) / 2.;
    let card_el = div()
        .id("sheet-surface")
        .absolute()
        .top(px(m.toolbar + t.space.xs - (1. - at.clamp(0., 1.)) * DROP))
        .left(px(left.max(m.inset)))
        .w(px(d.width))
        .bg(rgb(c.panel_secondary))
        .rounded(px(t.radius.lg.max(m.group_radius)))
        .elevated(&t, pm_design::Elevation::Sheet)
        .opacity(at.clamp(0., 1.))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_click(|_, _, cx| cx.stop_propagation())
        .flex()
        .flex_col()
        .children(column);

    let mut root = div()
        .absolute()
        .inset_0()
        .child(scrim)
        .child(card_el);
    // An open colour-well popover floats over the card at its anchor
    // (`deferred` + `anchored`, as the effects panel's picker does).
    if let Some((view, at)) = open.swatch_pop.borrow().as_ref() {
        let at = *at;
        root = root.child(
            deferred(
                // Below the swatch by default; the default SwitchAnchor fit
                // flips it above when there's no room and still clamps to
                // the window edges.
                anchored()
                    .position(point(at.x, at.y + px(8.)))
                    .child(
                        div()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation()
                            })
                            .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                cx.stop_propagation()
                            })
                            .child(view.clone()),
                    ),
            )
            .priority(3),
        );
    }
    Some(root.into_any_element())
}

fn finish_card(card: Stateful<Div>, _d: &Dims, _rows: usize) -> gpui::AnyElement {
    card.flex().flex_col().into_any_element()
}

/// A field entity for `id`, created once per open sheet; edits write back to
/// `value` and enqueue `changed:{id}` (the AppKit `controlTextDidChange`).
fn field_for(
    open: &mut Open,
    id: &str,
    value: &TextCell,
    kind: TextKind,
    label: &str,
    t: &Tokens,
    w: &mut Window,
    cx: &mut Context<Editor>,
) -> Entity<TextField> {
    if let Some(field) = open.fields.borrow().get(id) {
        return field.clone();
    }
    let id = id.to_owned();
    let event_id = id.clone();
    let start = value.borrow().clone();
    let field = cx.new(|cx| {
        let mut f = TextField::new(kind, label, &start, t.clone(), w, cx);
        f.set_fill(true);
        f.set_escape_cancels(false);
        f
    });
    open.fields.borrow_mut().insert(id.clone(), field.clone());
    let cell = value.clone();
    open.subs.borrow_mut().push(cx.subscribe(
        &field,
        move |this: &mut Editor, _f, event: &TextEvent, _cx| {
            let Some(host) = &this.host else { return };
            match event {
                TextEvent::Changed(v) => {
                    *cell.borrow_mut() = v.clone();
                    if let Some(open) = host.borrow().sheet.borrow().as_ref() {
                        open.send(&format!("changed:{event_id}"));
                    }
                }
                // A field's commit is its `control:` action on the Mac: the
                // control's own id, even when the commit was a click away.
                // Return reaches the default button through `key`'s
                // `open.apply`, not here.
                TextEvent::Committed(_) => {
                    let host = host.borrow();
                    let mut open = host.sheet.borrow_mut();
                    if let Some(open) = open.as_mut() {
                        open.send(&event_id);
                    }
                }
                TextEvent::Key("escape") => {
                    if let Some(open) = host.borrow().sheet.borrow().as_ref() {
                        open.cancel();
                    }
                }
                _ => {}
            }
        },
    ));
    // `first`: the sheet opens editing this field with its value selected.
    if open.spec.first.as_deref() == Some(id.as_str()) {
        field.update(cx, |f, cx| f.begin_editing_selecting_all(cx));
    }
    field
}

/// One card row: the title over its notes, controls at the trailing edge.
fn row_element(
    label: &str,
    notes: &[Note],
    controls: &[Control],
    numeric: bool,
    lead: &Option<Control>,
    d: &Dims,
    open: &mut Open,
    kit: &Kit,
    w: &mut Window,
    cx: &mut Context<Editor>,
) -> gpui::AnyElement {
    let t = &kit.t;
    let (c, m) = (&t.colors, &t.metrics);
    let mut trailing: Vec<gpui::AnyElement> = Vec::new();
    let mut unit: Option<gpui::AnyElement> = None;
    for control in controls {
        match control {
            Control::Text { id, value, enabled, placeholder, .. } => {
                let field = field_for(open, id, value, TextKind::Form, label, t, w, cx);
                if let Some(p) = placeholder {
                    field.update(cx, |f, _| f.set_placeholder(p));
                }
                trailing.push(
                    div()
                        .w(px(d.text_width()))
                        .h(px(d.field))
                        .when(!enabled, |d| d.opacity(0.4))
                        .child(field)
                        .into_any_element(),
                );
            }
            Control::Number { id, value, unit: u, enabled } => {
                if !u.is_empty() {
                    unit = Some(
                        div()
                            .text_size(px(t.typography.label))
                            .text_color(rgb(c.muted))
                            .child(u.clone())
                            .into_any_element(),
                    );
                }
                let field = field_for(open, id, value, TextKind::FormNumber, label, t, w, cx);
                trailing.push(
                    div()
                        .w(px(d.number_width()))
                        .h(px(d.field))
                        .when(!enabled, |d| d.opacity(0.4))
                        .child(field)
                        .into_any_element(),
                );
            }
            Control::Pair { a, b, unit: u, enabled } => {
                if !u.is_empty() {
                    unit = Some(
                        div()
                            .text_size(px(t.typography.label))
                            .text_color(rgb(c.muted))
                            .child(u.clone())
                            .into_any_element(),
                    );
                }
                for (id, cell) in [a, b] {
                    let field = field_for(open, id, cell, TextKind::FormNumber, label, t, w, cx);
                    trailing.push(
                        div()
                            .w(px(d.number_width()))
                            .h(px(d.field))
                            .when(!enabled, |d| d.opacity(0.4))
                            .child(field)
                            .into_any_element(),
                    );
                    if std::ptr::eq(id, &a.0) {
                        trailing.push(
                            div()
                                .w(px(d.cross_width()))
                                .text_size(px(t.typography.label))
                                .text_color(rgb(c.muted))
                                .text_center()
                                .child("×")
                                .into_any_element(),
                        );
                    }
                }
            }
            Control::Popup { id, items, selected, enabled } => {
                let at = selected.get().unwrap_or(0);
                let current = items.get(at).cloned().unwrap_or_default();
                let (id, selected, items) = (id.clone(), selected.clone(), items.clone());
                let enabled = *enabled;
                trailing.push(
                    kit.button(
                        SharedString::from(format!("sheet-popup-{id}")),
                        current,
                        KitButton::Neutral,
                        None,
                        Some("chevron.up.chevron.down"),
                    )
                    .min_w(px(d.number_width()))
                    .when(!enabled, |d| kit.disabled(d))
                    .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                        if !enabled {
                            return;
                        }
                        let Some(host) = &this.host else { return };
                        let host = host.clone();
                        let host_pick = host.clone();
                        let selected = selected.clone();
                        let send_id = id.clone();
                        let pick: crate::win::popup::Pick =
                            Rc::new(RefCell::new(Some(Box::new(
                                move |index: Option<usize>, _cx: &mut App| {
                                    if let Some(i) = index {
                                        selected.set(Some(i));
                                        if let Some(open) =
                                            host_pick.borrow().sheet.borrow().as_ref()
                                        {
                                            open.send(&send_id);
                                        }
                                    }
                                },
                            ))));
                        let entries = popup_entries(&items);
                        let at = e.position();
                        host.borrow_mut().popup_requests.borrow_mut().push(
                            crate::win::popup::Request::MenuPick {
                                items: entries,
                                at: [at.x.into(), at.y.into(), 0., 0.],
                                pick,
                            },
                        );
                        cx.notify();
                    }))
                    .into_any_element(),
                );
            }
            Control::Switch { id, on, enabled } => {
                let (id, flag) = (id.clone(), on.clone());
                let enabled = *enabled;
                trailing.push(
                    kit.switch(SharedString::from(format!("sheet-switch-{id}")), flag.get())
                        .when(!enabled, |d| kit.disabled(d))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let Some(host) = &this.host else { return };
                            flag.set(!flag.get());
                            if let Some(open) = host.borrow().sheet.borrow().as_ref() {
                                open.send(&id);
                            }
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            }
            Control::Swatch { id, value } => {
                let rgbv = parse_hex(&value.borrow()).unwrap_or(0);
                let has_picker = open.spec.colour_well.is_some();
                let (id, value) = (id.clone(), value.clone());
                let tokens = t.clone();
                trailing.push(
                    div()
                        .id(SharedString::from(format!("sheet-swatch-{id}")))
                        .w(px(2. * d.field))
                        .h(px(d.field + d.gap / 2.))
                        .rounded(px(t.radius.sm))
                        .bg(rgb(rgbv))
                        .shadow(crate::kit::shadows(t, pm_design::Elevation::Raised))
                        .when(has_picker, |d| d.cursor_pointer())
                        .on_click(cx.listener(move |this, e: &ClickEvent, w, cx| {
                            let Some(host) = &this.host else { return };
                            let host = host.clone();
                            // `live` writes the well's value cell (the sheet
                            // reads it in `changed_colour`) and repaints the
                            // swatch; `closed` drops the popover when the
                            // picker finishes.
                            let live = {
                                let value = value.clone();
                                let host = host.clone();
                                Rc::new(move |hex: String| {
                                    *value.borrow_mut() = hex;
                                    host.borrow().repaint();
                                }) as Rc<dyn Fn(String)>
                            };
                            let closed = {
                                let weak = cx.entity().downgrade();
                                let host = host.clone();
                                Rc::new(move |cx: &mut App| {
                                    if let Some(open) =
                                        host.borrow().sheet.borrow().as_ref()
                                    {
                                        open.swatch_pop.borrow_mut().take();
                                    }
                                    let _ = weak.update(cx, |_, cx| cx.notify());
                                }) as Rc<dyn Fn(&mut App)>
                            };
                            let pick = {
                                let host = host.borrow();
                                let slot = host.sheet.borrow();
                                slot.as_ref().and_then(|o| o.spec.colour_well.clone())
                            };
                            let Some(pick) = pick else { return };
                            let request = WellRequest {
                                initial: parse_hex(&value.borrow()),
                                at: e.position(),
                                tokens: tokens.clone(),
                                live,
                                closed,
                            };
                            let view = pick(&request, w, cx);
                            if let Some(open) = host.borrow().sheet.borrow().as_ref() {
                                *open.swatch_pop.borrow_mut() = Some((view, e.position()));
                            }
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            }
        }
    }
    let title_color = c.text;
    let mut lead_col = div()
        .flex()
        .flex_col()
        .min_w(px(0.))
        .flex_1()
        .gap(px(m.border));
    match lead {
        Some(Control::Switch { id, on, enabled }) => {
            let (id, flag) = (id.clone(), on.clone());
            let (tap_id, tap_flag) = (id.clone(), flag.clone());
            let enabled = *enabled;
            lead_col = lead_col.child(
                div()
                    .id(SharedString::from(format!("sheet-lead-{id}")))
                    .flex()
                    .items_center()
                    .gap(px(t.space.sm))
                    .when(enabled, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            let Some(host) = &this.host else { return };
                            tap_flag.set(!tap_flag.get());
                            if let Some(open) = host.borrow().sheet.borrow().as_ref() {
                                open.send(&tap_id);
                            }
                            cx.notify();
                        }))
                    })
                    .child(kit.check(SharedString::from(format!("sheet-check-{id}")), flag.get(), false))
                    .child(
                        div()
                            .text_size(px(t.typography.title))
                            .text_color(rgb(title_color))
                            .child(label.to_owned()),
                    ),
            );
        }
        _ => {
            lead_col = lead_col.child(
                div()
                    .text_size(px(t.typography.title))
                    .text_color(rgb(title_color))
                    .truncate()
                    .child(label.to_owned()),
            );
        }
    }
    for note in notes {
        lead_col = lead_col.child(
            div()
                .text_size(px(t.typography.label))
                .text_color(rgb(note.rgb.get()))
                .child(note.text.borrow().clone()),
        );
    }
    let _ = numeric;
    div()
        .flex()
        .items_center()
        .px(px(d.pad))
        .py(px(d.gap))
        .min_h(px(if controls.is_empty() && notes.is_empty() {
            d.bare_row
        } else {
            d.row
        }))
        .child(lead_col)
        .child(
            div()
                .flex()
                .items_center()
                .flex_none()
                .gap(px(d.gap))
                .children(trailing)
                .children(unit),
        )
        .into_any_element()
}

/// `#RGB`/`#RRGGBB` for the swatch fill.
fn parse_hex(s: &str) -> Option<u32> {
    let digits = s.strip_prefix('#')?;
    let v = u32::from_str_radix(digits, 16).ok()?;
    match digits.len() {
        6 => Some(v),
        3 => Some(((v >> 8) & 15) * 0x110000 + ((v >> 4) & 15) * 0x1100 + (v & 15) * 0x11),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[::core::prelude::v1::test]
    fn sheet_slide_progress_uses_presentation_time_without_motion_ticks() {
        let (actions, _) = async_channel::unbounded();
        let open = Open::new(Spec::default(), actions);
        let start = open.opened;
        assert_eq!(open.slide_progress(start, false), 0.);
        let midway = open.slide_progress(start + Duration::from_millis(100), false);
        assert!(midway > 0. && midway < 1., "midway was {midway}");
        assert_eq!(open.slide_progress(start + Duration::from_millis(250), false), 1.);
        assert_eq!(open.slide_progress(start, true), 1.);
    }

    /// `show_row` removes the row itself, not only its contents: an omitted
    /// row reserves no height in the card.
    #[::core::prelude::v1::test]
    fn hidden_sheet_rows_are_omitted_from_layout() {
        let spec = Spec::default();
        let control = Control::Popup {
            id: "masteringPeak".into(),
            items: vec!["1000 nits".into()],
            selected: Rc::new(Cell::new(Some(0))),
            enabled: true,
        };
        let controls = vec![control];
        assert!(!row_hidden(&spec, &controls, &None));
        spec.hidden_rows
            .borrow_mut()
            .insert("masteringPeak".into(), true);
        assert!(row_hidden(&spec, &controls, &None));
        spec.hidden_rows
            .borrow_mut()
            .insert("masteringPeak".into(), false);
        assert!(!row_hidden(&spec, &controls, &None));
    }

    /// A sheet pop-up's menu rows carry their own flattened indices; without
    /// the index the surface treats `pick` as a host command and the sheet's
    /// selection cell never changes.
    #[::core::prelude::v1::test]
    fn sheet_popup_rows_carry_their_pick_indices() {
        let entries = popup_entries(&["SDR".into(), "HDR PQ".into(), "HDR HLG".into()]);
        let commands: Vec<&str> = entries.iter().map(|entry| entry.command.as_str()).collect();
        assert_eq!(commands, ["pick:0", "pick:1", "pick:2"]);
    }
}
