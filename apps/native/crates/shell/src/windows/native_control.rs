//! Windows controls in place of `crate::native_control`'s hosted AppKit
//! views: the same entity contract, drawn with the `kit` recipes and the 4d
//! `TextField`, events emitted as the `Value` a surface's subscription
//! expects (`v4_view`'s `cx.subscribe(&control, …)`).
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, Div, Entity, EventEmitter, IntoElement, Pixels, Render,
    SharedString, Stateful, Window, div, px, rgb,
};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::kit::{self, Button as KitButton, Kit, Recipes as _};
use crate::text::{TextEvent, TextField, TextKind};
use pm_design::Text;

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Popup,
    PopupTrigger,
    Checkbox,
    Radio,
    Switch,
    Push,
    Segmented,
    Slider,
    Search,
    Text,
    Well,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub log: bool,
}
impl Range {
    /// From the slider's single option (`{"min","max","step","log"}`).
    pub fn of(options: &[Value]) -> Self {
        let o = options.first().cloned().unwrap_or(Value::Null);
        let n = |k: &str, d: f64| o[k].as_f64().filter(|v| v.is_finite()).unwrap_or(d);
        let (min, max) = (n("min", 0.), n("max", 1.));
        let log = o["log"] == true && min > 0. && max > min;
        Self {
            min,
            max: max.max(min),
            step: n("step", 0.).max(0.),
            log,
        }
    }
    fn value(&self, at: f64) -> f64 {
        let v = self.min + at.clamp(0., 1.) * (self.max - self.min);
        (v / self.step).round() * self.step
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct BuildSnapshot {
    pub revision: Option<u64>,
    pub ready: Option<f32>,
    /// A row filters its label and snapshot together; standalone controls filter here.
    pub filter: Option<gpui::Filter>,
}

/// Shared boundary for live GPUI content and build snapshots.
/// Row-owned filters remain on the ancestor when `filter` is None.
pub(crate) fn reveal_paint(build: Option<BuildSnapshot>) -> (Vec<gpui::Filter>, f32) {
    let filters = build
        .and_then(|b| b.filter)
        .filter(|f| !f.is_identity())
        .into_iter()
        .collect();
    let alpha = if build.is_some_and(|b| b.revision.is_none() && b.ready.is_none()) {
        0.
    } else {
        1.
    };
    (filters, alpha)
}

#[derive(Default)]
pub(crate) struct BuildPixels;

impl BuildPixels {
    pub(crate) fn texture(
        &self,
        _revision: Option<u64>,
    ) -> Option<std::sync::Arc<gpui::RenderImage>> {
        None
    }
    pub(crate) fn captured(&self) -> bool {
        false
    }
    pub(crate) fn attempted(&self, _revision: u64) -> bool {
        false
    }
}

/// A WebView2 build snapshot composited onto a panel ground. On Windows the
/// opaque image handle is a `Box<Vec<u8>>` of PNG bytes owned by the compat
/// host; decoding normalizes its layout, then GPUI sprites use straight BGRA.
pub fn snapshot_image_on_ground(
    image: *mut std::ffi::c_void,
    ground: u32,
) -> Option<std::sync::Arc<gpui::RenderImage>> {
    if image.is_null() {
        return None;
    }
    let png = unsafe { &*(image as *const Vec<u8>) };
    let mut pixels = image::load_from_memory(png).ok()?.to_rgba8();
    for pixel in pixels.pixels_mut() {
        let matches = [(ground >> 16) as u8, (ground >> 8) as u8, ground as u8];
        if pixel.0[..3]
            .iter()
            .zip(matches)
            .all(|(a, b)| a.abs_diff(b) <= 2)
        {
            pixel.0[3] = 0;
        }
        pixel.0.swap(0, 2);
    }
    if pixels.pixels().all(|p| p.0[3] == 0) {
        return None;
    }
    Some(std::sync::Arc::new(gpui::RenderImage::new([
        image::Frame::new(pixels),
    ])))
}

pub struct ControlSpec<'a> {
    pub kind: Kind,
    pub label: &'a str,
    pub identifier: &'a str,
    pub value: &'a Value,
    pub options: Vec<Value>,
    pub disabled: bool,
    pub default: bool,
    pub destructive: bool,
    pub inline: bool,
    pub quiet: bool,
    pub pull: bool,
    pub tint: Option<u32>,
    pub symbol: Option<&'a str>,
    pub glass: bool,
    pub well: bool,
}

/// An option's label, as `Option { v, label }` or a bare string lists it.
fn option_label(option: &Value) -> String {
    option["label"]
        .as_str()
        .or_else(|| option.as_str())
        .unwrap_or_default()
        .to_owned()
}
/// The option's value (`v` when structured, itself when bare).
fn option_value(option: &Value) -> Value {
    option.get("v").cloned().unwrap_or_else(|| option.clone())
}
/// Whether a menu option or segment is unavailable.
fn option_disabled(option: &Value) -> bool {
    option.get("disabled") == Some(&Value::Bool(true))
        || option.get("enabled") == Some(&Value::Bool(false))
}
/// The value a menu pick writes, refusing missing and disabled rows.
fn picked_value(options: &[Value], index: usize) -> Option<Value> {
    let option = options.get(index)?;
    (!option_disabled(option)).then(|| option_value(option))
}
/// A pop-up's menu rows: every option keeps its flattened index, disabled
/// rows are present but dimmed, and metadata or the live value carries the check.
fn menu_entries(options: &[Value], value: &Value) -> Vec<crate::host_model::MenuEntry> {
    options
        .iter()
        .enumerate()
        .map(|(index, option)| {
            let mut entry = crate::host_model::MenuEntry::item(
                option_label(option),
                format!("pick:{index}"),
            );
            entry.enabled = !option_disabled(option);
            entry.checked =
                option.get("checked") == Some(&Value::Bool(true)) || option_value(option) == *value;
            entry
        })
        .collect()
}

/// The rectangle a pop-up menu hangs from: the control once painted, with
/// the press point only as the first-click fallback.
fn menu_anchor(bounds: Bounds<Pixels>, fallback: gpui::Point<Pixels>) -> [f32; 4] {
    let (width, height) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    if width > 0. && height > 0. {
        [
            f32::from(bounds.origin.x),
            f32::from(bounds.origin.y),
            width,
            height,
        ]
    } else {
        [fallback.x.into(), fallback.y.into(), 0., 0.]
    }
}

/// A GPUI control with the AppKit control host's contract: `update` carries
/// the live value/options, interactions emit a `Value`.
pub struct NativeControl {
    kind: Kind,
    id: SharedString,
    /// The control's accessible name; a push button's visible title can be
    /// shorter (`push_title`), as Settings' chevrons and shortcut keys are.
    label: SharedString,
    push_title: SharedString,
    value: Value,
    options: Vec<Value>,
    disabled: bool,
    /// A pop-up's own title (`metadata.pmKit.display`), over the option's.
    display_title: Option<String>,
    default: bool,
    destructive: bool,
    pull: bool,
    quiet: bool,
    /// A borderless glyph-only button (Settings' detail chevron), not the
    /// wide labelled push-button recipe.
    compact_icon: bool,
    /// A borderless row title leads from the row's text edge (Settings'
    /// extension name) instead of hugging the trailing control edge.
    leading_title: bool,
    tint: Option<u32>,
    symbol: Option<SharedString>,
    trailing_symbol: Option<SharedString>,
    width: f32,
    height: f32,
    stretch: bool,
    /// Whether the control shrinks to its content (macOS `fill` parity).
    pub fill: bool,
    tab_index: isize,
    t: pm_design::Tokens,
    motion: crate::motion::Motion<u64>,
    /// Search/Text kinds: the 4d field, editing events forwarded as the
    /// surface's `input`/`keydown` values.
    field: Option<Entity<TextField>>,
    focus_on_paint: Cell<bool>,
    /// A host-set value/placeholder to apply at the next paint.
    host_value: RefCell<Option<String>>,
    placeholder: RefCell<Option<String>>,
    /// The slider's painted track bounds, for pointer → value.
    track: Rc<Cell<Bounds<Pixels>>>,
    /// A pop-up button's painted bounds: its menu hangs from the control,
    /// not from wherever inside it the press landed.
    anchor: Rc<Cell<Bounds<Pixels>>>,
    /// A developer-level control style resolved by the v4 surface.
    control_style: Option<pm_design::ResolvedControlStyle>,
    /// The look's slider track-fill knob (`controls.slider.native.fill`).
    look_slider_fill: Option<u32>,
}

impl EventEmitter<Value> for NativeControl {}

impl NativeControl {
    pub fn new(
        spec: ControlSpec<'_>,
        t: &pm_design::Tokens,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let field = matches!(spec.kind, Kind::Search | Kind::Text).then(|| {
            let field = cx.new(|cx| {
                TextField::new(
                    TextKind::Form,
                    spec.label,
                    spec.value.as_str().unwrap_or_default(),
                    t.clone(),
                    window,
                    cx,
                )
            });
            // As a search reports it: typed text as `input`, keys as
            // `{"key"}` objects (`v4_view`'s Search branch).
            cx.subscribe(&field, |_, _, event, cx| match event {
                TextEvent::Changed(text) => cx.emit(Value::String(text.clone())),
                TextEvent::Committed(_) | TextEvent::Cancelled => {
                    cx.emit(json!({"key": "return"}));
                }
                _ => {}
            })
            .detach();
            field
        });
        Self {
            kind: spec.kind,
            id: SharedString::from(spec.identifier.to_owned()),
            label: SharedString::from(spec.label.to_owned()),
            push_title: SharedString::from(spec.label.to_owned()),
            value: spec.value.clone(),
            options: spec.options,
            disabled: spec.disabled,
            display_title: None,
            default: spec.default,
            destructive: spec.destructive,
            pull: spec.pull,
            quiet: spec.quiet,
            compact_icon: false,
            leading_title: false,
            tint: spec.tint,
            symbol: spec.symbol.map(SharedString::from),
            trailing_symbol: None,
            width: 0.,
            height: match spec.kind {
                Kind::Slider | Kind::Switch => 16.,
                _ => 0.,
            },
            stretch: false,
            fill: false,
            tab_index: 0,
            t: t.clone(),
            motion: Default::default(),
            field,
            focus_on_paint: Cell::new(false),
            host_value: RefCell::new(None),
            placeholder: RefCell::new(None),
            track: Rc::new(Cell::new(Bounds::default())),
            anchor: Rc::new(Cell::new(Bounds::default())),
            control_style: None,
            look_slider_fill: None,
        }
    }
    /// A native search with the same height as the kit's header buttons.
    pub fn header_search(
        label: &str,
        id: &str,
        value: &str,
        t: &pm_design::Tokens,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::header_search_with_shortcut(label, id, value, "\u{2318}F", t, window, cx)
    }
    /// The search field in a sidebar whose focus shortcut differs from Find.
    pub fn header_search_with_shortcut(
        label: &str,
        id: &str,
        value: &str,
        _shortcut: &str,
        t: &pm_design::Tokens,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new(
            ControlSpec {
                kind: Kind::Search,
                label,
                identifier: id,
                value: &Value::String(value.to_owned()),
                options: vec![],
                disabled: false,
                default: false,
                destructive: false,
                inline: false,
                quiet: false,
                pull: false,
                tint: None,
                symbol: None,
                glass: false,
                well: false,
            },
            t,
            window,
            cx,
        )
    }
    pub fn set_build_snapshot(&mut self, _build: Option<BuildSnapshot>) -> bool {
        false
    }
    pub fn snapshot_pending(&self) -> bool {
        false
    }
    pub fn width(&self) -> f32 {
        self.width
    }
    pub fn height(&self) -> f32 {
        self.height
    }
    /// Take the keyboard: the field's caret, a no-op otherwise.
    pub fn focus(&self) {
        self.focus_on_paint.set(true);
    }
    pub fn set_tab_index(&mut self, index: isize) {
        self.tab_index = index;
    }
    pub fn use_header_well(&mut self) {}
    /// The host's newer text, applied at the next paint unless mid-edit.
    pub fn host_text(&mut self, text: &str, _revision: u64) {
        *self.host_value.borrow_mut() = Some(text.to_owned());
    }
    pub fn clear_search(&self) {}
    /// Ask the next paint to begin editing (`begin_editing` needs a Context).
    pub fn focus_on_paint(&self) {
        self.focus_on_paint.set(true);
    }
    pub fn set_height(&mut self, height: f32) {
        self.height = height;
    }
    pub fn borderless(&mut self) {}
    pub fn describe(&self, _label: &str) {}
    pub fn set_busy(&mut self, _busy: bool) {}
    /// The placeholder the Search/Text field shows when empty.
    pub fn placeholder(&self, text: &str) {
        *self.placeholder.borrow_mut() = Some(text.to_owned());
    }
    pub fn is_popup(&self) -> bool {
        matches!(self.kind, Kind::Popup | Kind::PopupTrigger)
    }
    pub fn is_search(&self) -> bool {
        matches!(self.kind, Kind::Search)
    }
    pub fn prominent(&mut self, width: f32) {
        self.width = width;
    }
    pub fn small(&mut self) {}
    pub fn wide(&mut self, width: f32) {
        self.width = width;
    }
    pub fn extra_large(&mut self) {}
    pub fn stretches(&self) -> bool {
        self.stretch
    }
    pub fn stretch(&mut self) {
        self.stretch = true;
    }
    pub fn focused(&self) -> bool {
        false
    }
    pub fn keep(&self, _window: &Window) {}
    /// Whether the control holds `key` (a modifier chord it consumed).
    pub fn key(&self, _key: &str) -> bool {
        false
    }
    /// A push button's live visible title; its accessible label stays the
    /// one the control was created with.
    pub fn retitle(&mut self, title: &str, cx: &mut Context<Self>) {
        self.push_title = SharedString::from(title.to_owned());
        cx.notify();
    }
    /// Symbols Settings' native rows draw in a push button (`None` clears).
    pub fn symbols(&mut self, leading: Option<&str>, trailing: Option<&str>) {
        self.symbol = leading.map(SharedString::from);
        self.trailing_symbol = trailing.map(SharedString::from);
    }
    /// Whether a glyph-only push button is a borderless square icon action.
    pub fn compact_icon(&mut self, compact: bool) {
        self.compact_icon = compact;
    }
    /// Whether this push button is a borderless title leading its row.
    pub fn leading_title(&mut self, leading: bool) {
        self.leading_title = leading;
        self.quiet = leading;
    }
    pub fn popup_width(&mut self, _width: Option<f32>, _minimum: Option<f32>) {}
    pub fn menu_open(&mut self, _open: bool) {}
    /// A pop-up's own title apart from its rows (`metadata.pmKit.display`).
    pub fn display(&mut self, title: Option<&str>) {
        self.display_title = title.map(str::to_owned);
    }
    pub fn fill_rows(&mut self, _source: Option<RowSource>) {}
    /// The pop-up's current title: its display override, the option the value
    /// selects, or the value itself.
    fn popup_title(&self) -> String {
        if let Some(title) = &self.display_title {
            return title.clone();
        }
        self.options
            .iter()
            .find(|o| option_value(o) == self.value)
            .map(option_label)
            .or_else(|| self.value.as_str().map(str::to_owned))
            .unwrap_or(self.label.to_string())
    }
    /// Wears the look's public native knobs. On Windows the slider is GPUI
    /// paint, so its track-fill knob feeds the same recipe resolution as a
    /// developer accent rather than an AppKit property.
    pub fn apply_look(&mut self, styles: &pm_design::look::Styles) {
        self.look_slider_fill = styles.slider().fill;
    }
    /// Applies a developer-level resolved control style. The kit recipes
    /// already know how to paint these fields; this stores the resolution and
    /// `render` injects it under this control's stable element id.
    pub fn apply_resolved_style(
        &mut self,
        resolved: &pm_design::ResolvedControlStyle,
        _t: &pm_design::Tokens,
    ) {
        self.control_style = resolved.has_override.then(|| resolved.clone());
    }
    pub fn update(
        &mut self,
        value: &Value,
        options: &[Value],
        disabled: bool,
        cx: &mut Context<Self>,
    ) {
        self.value = value.clone();
        // Empty is a real list too: a panel may clear a pop-up or segmented
        // control, and stale rows must not keep answering for it.
        self.options = options.to_vec();
        self.disabled = disabled;
        cx.notify();
    }

    /// Open this pop-up's menu at `position`, emitting the picked option's
    /// value (None leaves it). Editor controls use their host's render-pass
    /// queue; Settings owns no host registration, so its controls open the
    /// same card directly in the Settings window against the bound editor host.
    fn open_menu(&self, position: gpui::Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let editor_host = super::host::for_window(window);
        let settings_owner = crate::settings_window::owner(window);
        let settings = settings_owner.is_some();
        let Some(host) = editor_host.or(settings_owner) else {
            return;
        };
        let options = self.options.clone();
        let weak = cx.entity().downgrade();
        let pick: super::popup::Pick =
            Rc::new(RefCell::new(Some(Box::new(
                move |index: Option<usize>, cx: &mut App| {
                    let Some(value) = index.and_then(|i| picked_value(&options, i)) else {
                        return;
                    };
                    let _ = weak.update(cx, |control, cx| {
                        control.value = value.clone();
                        cx.emit(value);
                        cx.notify();
                    });
                },
            ))));
        let items = menu_entries(&self.options, &self.value);
        let request = super::popup::Request::MenuPick {
            items,
            at: menu_anchor(self.anchor.get(), position),
            pick,
        };
        if settings {
            super::popup::open(&host, request, window, cx);
        } else {
            super::popup::request(&host, request);
        }
    }

    /// The segmented control's capsule: one segment per option, `value` the
    /// selected index, a click emitting it.
    fn segmented(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let (t, c, m) = (&self.t, &self.t.colors, &self.t.metrics);
        let selected = self.value.as_i64().unwrap_or(0) as usize;
        let mut row = div()
            .id(SharedString::from(format!("nc-seg-{}", self.id)))
            .flex()
            .flex_none()
            .items_center()
            .h(px(m.control))
            .p(px(2.))
            .gap(px(2.))
            .rounded(px(m.control_radius))
            .bg(kit::ink(c.text, t.translucency.hover));
        for (i, option) in self.options.iter().enumerate() {
            let on = i == selected;
            let option_disabled = option_disabled(option);
            row = row.child(
                div()
                    .id(SharedString::from(format!("nc-seg-{}-{i}", self.id)))
                    .h_full()
                    .px(px(t.space.md))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(t.radius.nested(m.control_radius, 2.)))
                    .text_role(t, Text::Label)
                    .text_color(rgb(if on { c.text } else { c.secondary }))
                    .when(option_disabled, |d| d.opacity(0.4))
                    .when(on, |d| {
                        d.bg(rgb(c.raised))
                            .shadow(crate::kit::shadows(t, pm_design::Elevation::Raised))
                    })
                    .child(option_label(option))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.disabled || option_disabled {
                            return;
                        }
                        this.value = json!(i as i64);
                        cx.emit(Value::from(i as i64));
                        cx.notify();
                    })),
            );
        }
        row
    }
}

fn control_patch(resolved: &pm_design::ResolvedControlStyle) -> pm_design::ControlStyle {
    pm_design::ControlStyle {
        material: (!matches!(resolved.material, pm_design::ControlMaterial::Auto))
            .then_some(resolved.material),
        shape: (!matches!(resolved.shape, pm_design::ControlShape::Auto)).then_some(resolved.shape),
        radius: Some(resolved.radius),
        fill: resolved.fill,
        hover_fill: resolved.hover_fill,
        active_fill: resolved.active_fill,
        selected_fill: resolved.selected_fill,
        disabled_fill: resolved.disabled_fill,
        text_color: resolved.text_color,
        active_text_color: resolved.active_text_color,
        muted_text_color: resolved.muted_text_color,
        border_color: resolved.border_color,
        border_width: (resolved.border_width != 0.).then_some(resolved.border_width),
        accent: resolved.accent,
        glass_tint: resolved.glass_tint,
        glass_opacity: resolved.glass_opacity,
        opacity: (resolved.opacity != 1.).then_some(resolved.opacity),
        shadow: resolved.shadow,
        height: resolved.height,
        padding_x: resolved.padding_x,
        padding_y: resolved.padding_y,
        gap: resolved.gap,
        font_size: resolved.font_size,
        font_weight: resolved.font_weight,
        variant: resolved.variant.clone(),
        hidden: resolved.hidden.then_some(true),
        disabled: resolved.disabled.then_some(true),
    }
}

impl Render for NativeControl {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut kit = Kit::new(&self.t, &self.motion, |v: &mut Self| &mut v.motion, window, cx);
        let style_patch = self.control_style.as_ref().map(control_patch).or_else(|| {
            (self.kind == Kind::Slider && self.look_slider_fill.is_some())
                .then(pm_design::ControlStyle::default)
        });
        if let Some(mut patch) = style_patch {
            if self.kind == Kind::Slider && let Some(fill) = self.look_slider_fill {
                patch.accent = Some(fill);
            }
            let prefix = match self.kind {
                Kind::Switch => "nc-switch",
                Kind::Checkbox | Kind::Radio => "nc-check",
                Kind::Push | Kind::PopupTrigger => "nc-push",
                Kind::Popup => "nc-popup",
                Kind::Segmented => "nc-seg",
                Kind::Slider => "nc-slider",
                Kind::Search | Kind::Text | Kind::Well => "nc",
            };
            let element = match self.kind {
                Kind::Slider => format!("{prefix}-{}-k", self.id),
                _ => format!("{prefix}-{}", self.id),
            };
            kit.controls.controls.insert(element, patch);
        }
        if let Some(field) = &self.field {
            if let Some(text) = self.host_value.borrow_mut().take() {
                field.update(cx, |f, cx| {
                    if !f.is_editing() && f.value() != text {
                        f.set_value(&text, cx);
                    }
                });
            }
            if let Some(text) = self.placeholder.borrow_mut().take() {
                field.update(cx, |f, _| f.set_placeholder(&text));
            }
            if self.focus_on_paint.replace(false) {
                field.update(cx, |f, cx| f.begin_editing(cx));
            }
        }
        let style = self.control_style.clone();
        let disabled = self.disabled || style.as_ref().is_some_and(|s| s.disabled);
        let id = self.id.clone();
        let element: AnyElement = match self.kind {
            Kind::Switch => {
                let on = self.value == Value::Bool(true)
                    || self.value.as_str() == Some("true")
                    || self.value.as_i64() == Some(1);
                kit.switch(SharedString::from(format!("nc-switch-{id}")), on)
                    .when(disabled, |d| kit.disabled(d))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.disabled {
                            return;
                        }
                        let on = this.value == Value::Bool(true)
                            || this.value.as_str() == Some("true")
                            || this.value.as_i64() == Some(1);
                        this.value = Value::Bool(!on);
                        cx.emit(Value::Bool(!on));
                        cx.notify();
                    }))
                    .into_any_element()
            }
            Kind::Checkbox | Kind::Radio => {
                let round = self.kind == Kind::Radio;
                let on = self.value == Value::Bool(true)
                    || self.value.as_str() == Some("true")
                    || self.value.as_i64() == Some(1);
                kit.check(SharedString::from(format!("nc-check-{id}")), on, round)
                    .when(disabled, |d| kit.disabled(d))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.disabled {
                            return;
                        }
                        let on = this.value == Value::Bool(true)
                            || this.value.as_str() == Some("true")
                            || this.value.as_i64() == Some(1);
                        this.value = Value::Bool(!on);
                        cx.emit(Value::Bool(!on));
                        cx.notify();
                    }))
                    .into_any_element()
            }
            Kind::Push | Kind::PopupTrigger => {
                let button = if self.compact_icon && self.push_title.is_empty() {
                    kit.icon_button(
                        SharedString::from(format!("nc-push-{id}")),
                        self.symbol.as_deref().unwrap_or("chevron.right"),
                        self.label.clone(),
                        false,
                    )
                } else {
                    let kind = if self.default {
                        KitButton::Primary
                    } else if self.destructive {
                        KitButton::Destructive
                    } else if self.quiet || self.pull {
                        KitButton::Quiet
                    } else {
                        KitButton::Neutral
                    };
                    let label = self
                        .display_title
                        .clone()
                        .unwrap_or_else(|| self.push_title.to_string());
                    let trail = self
                        .trailing_symbol
                        .as_deref()
                        .or(self.pull.then_some("chevron.down"));
                    kit.button(
                        SharedString::from(format!("nc-push-{id}")),
                        label,
                        kind,
                        self.symbol.as_deref(),
                        trail,
                    )
                    // The recipe names a button by its visible words; Settings'
                    // glyph-only and short buttons keep their full accessible name.
                    .aria_label(self.label.clone())
                };
                button
                    .when(disabled, |d| kit.disabled(d))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if !this.disabled {
                            cx.emit(Value::Null);
                        }
                    }))
                    .into_any_element()
            }
            Kind::Popup => {
                let anchor = self.anchor.clone();
                div()
                    .relative()
                    .child(
                        gpui::canvas(
                            |_, _, _| (),
                            move |painted, _, _, _| anchor.set(painted),
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(
                        kit.button(
                            SharedString::from(format!("nc-popup-{id}")),
                            self.popup_title(),
                            if self.quiet {
                                KitButton::Quiet
                            } else {
                                KitButton::Neutral
                            },
                            None,
                            Some("chevron.up.chevron.down"),
                        )
                        .when(disabled, |d| kit.disabled(d))
                        .on_click(cx.listener(|this, e: &gpui::ClickEvent, window, cx| {
                            if !this.disabled {
                                this.open_menu(e.position(), window, cx);
                            }
                        })),
                    )
                    .into_any_element()
            }
            Kind::Segmented => self
                .segmented(cx)
                .when(disabled, |d| kit.disabled(d))
                .into_any_element(),
            Kind::Slider => {
                let range = Range::of(&self.options);
                let at = ((self.value.as_f64().unwrap_or(range.min) - range.min)
                    / (range.max - range.min).max(f64::EPSILON)) as f32;
                let track = self.track.clone();
                div()
                    .id(SharedString::from(format!("nc-slider-{id}")))
                    .w_full()
                    .child(
                        gpui::canvas(
                            |_, _, _| (),
                            move |painted, _, _, _| track.set(painted),
                        )
                        .absolute()
                        .size_full(),
                    )
                    .relative()
                    .child(kit.slider(SharedString::from(format!("nc-slider-{id}-k")), at))
                    .when(disabled, |d| kit.disabled(d))
                    .on_click(cx.listener(|this, e: &gpui::ClickEvent, _, cx| {
                        if this.disabled {
                            return;
                        }
                        let bounds = this.track.get();
                        if bounds.size.width <= px(1.) {
                            return;
                        }
                        let at = f32::from(
                            (e.position().x - bounds.origin.x) / bounds.size.width,
                        );
                        let range = Range::of(&this.options);
                        let value = range.value(f64::from(at));
                        this.value = json!(value);
                        cx.emit(json!(value));
                        cx.notify();
                    }))
                    .into_any_element()
            }
            Kind::Search | Kind::Text => {
                if let Some(field) = &self.field {
                    div().w_full().child(field.clone()).into_any_element()
                } else {
                    div().into_any_element()
                }
            }
            Kind::Well => div().into_any_element(),
        };
        let root = if self.stretch || matches!(self.kind, Kind::Search | Kind::Text | Kind::Slider) {
            div().w_full()
        } else if self.fill {
            div().w_full().max_w(px(self.width))
        } else if self.width > 0. {
            div().w(px(self.width))
        } else if self.leading_title {
            div().w_full().flex().items_center().justify_start()
        } else {
            // A form row's control hugs its trailing edge, as the AppKit
            // control does at the row's right.
            div().w_full().flex().items_center().justify_end()
        };
        let hidden = style.as_ref().is_some_and(|s| s.hidden);
        let opacity = style.as_ref().map_or(1., |s| s.opacity);
        let height = style
            .as_ref()
            .and_then(|s| s.height)
            .unwrap_or(self.height);
        root.child(element)
            .when(hidden, |d| d.hidden())
            .when(opacity < 1., |d| d.opacity(opacity))
            .when(height > 0., |d| d.h(px(height)))
            .into_any_element()
    }
}

/// Rows a pop-up's menu lists when it opens.
pub type RowSource = Rc<dyn Fn() -> Vec<Value>>;

/// A pop-up's menu while it is open. Windows opens the GPUI card directly
/// from the control, so no persistent AppKit row object is tracked here.
pub struct PopupRows;

impl PopupRows {
    pub fn new(_options: &[Value]) -> Self {
        Self
    }
    pub fn update(&self, _options: &[Value], _value: &Value) {}
    pub fn fill_rows(&self, _source: Option<RowSource>) {}
    pub fn menu_will_show(&self) {}
    pub fn act(&self) {}
}

/// The occlusion rect a native overlay asks the GPUI scene to respect.
/// Nothing native is drawn on Windows, so nothing is occluded.
pub fn occlude_native_overlay(_bounds: Bounds<Pixels>, _window: &Window) {}

/// The backdrop an AppKit control paints under itself on macOS. On Windows
/// the GPUI element's own `elevated`/`bg` styling carries it instead.
pub fn native_occlusion_backdrop() -> AnyElement {
    div().into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PNG bytes for one tiny RGBA image, in the handle's boxed-vector shape.
    fn png(pixels: &[[u8; 4]], width: u32) -> Box<Vec<u8>> {
        let mut rgba = image::RgbaImage::new(width, pixels.len() as u32 / width);
        for (index, pixel) in pixels.iter().enumerate() {
            rgba.put_pixel(
                index as u32 % width,
                index as u32 / width,
                image::Rgba(*pixel),
            );
        }
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(rgba)
            .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)
            .expect("test png encodes");
        Box::new(bytes)
    }

    /// The compat host's opaque handle points at its boxed PNG byte vector.
    fn handle(png: &Box<Vec<u8>>) -> *mut std::ffi::c_void {
        Box::as_ref(png) as *const Vec<u8> as *mut std::ffi::c_void
    }

    /// Ground-colored pixels become transparent and the rest decode as BGRA.
    #[test]
    fn snapshot_keys_ground_and_swaps_to_bgra() {
        let png = png(&[[0x11, 0x22, 0x33, 255], [10, 20, 30, 255]], 2);
        let image = snapshot_image_on_ground(handle(&png), 0x112233).expect("snapshot decodes");
        assert_eq!(image.frame_count(), 1);
        assert_eq!(image.size(0).width.0, 2);
        assert_eq!(image.size(0).height.0, 1);
        assert_eq!(&image.as_bytes(0).unwrap()[..8], &[0x33, 0x22, 0x11, 0, 30, 20, 10, 255]);
    }

    /// A capture whose pixels are all ground color produces no sprite.
    #[test]
    fn snapshot_drops_a_fully_ground_capture() {
        let png = png(&[[0x11, 0x22, 0x33, 255]], 1);
        assert!(snapshot_image_on_ground(handle(&png), 0x112233).is_none());
        assert!(snapshot_image_on_ground(std::ptr::null_mut(), 0x112233).is_none());
    }

    /// Pop-up rows keep their flattened indices, expose disabled rows without
    /// making them pickable, and check explicit state or the live value.
    #[test]
    fn settings_popup_menu_rows_carry_state_and_refuse_disabled_picks() {
        let options = vec![
            json!({"v":"sdr","label":"SDR"}),
            json!({"v":"pq","label":"HDR PQ","disabled":true}),
            json!({"v":"hlg","label":"HDR HLG","checked":true}),
        ];
        let entries = menu_entries(&options, &json!("sdr"));
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].command, "pick:0");
        assert!(entries[0].enabled && entries[0].checked);
        assert_eq!(entries[1].command, "pick:1");
        assert!(!entries[1].enabled && !entries[1].checked);
        assert!(entries[2].checked);
        assert_eq!(picked_value(&options, 0), Some(json!("sdr")));
        assert_eq!(picked_value(&options, 1), None);
        assert_eq!(picked_value(&options, 3), None);
        assert!(menu_entries(&[], &Value::Null).is_empty());
    }

    /// A painted pop-up anchors its menu to the control rectangle; only an
    /// unpainted first click falls back to the press point.
    #[test]
    fn popup_menu_anchor_prefers_the_control_rectangle() {
        let fallback = gpui::point(px(7.), px(9.));
        let painted = Bounds::new(
            gpui::point(px(12.), px(20.)),
            gpui::size(px(140.), px(24.)),
        );
        assert_eq!(menu_anchor(painted, fallback), [12., 20., 140., 24.]);
        assert_eq!(menu_anchor(Bounds::default(), fallback), [7., 9., 0., 0.]);
    }
}
