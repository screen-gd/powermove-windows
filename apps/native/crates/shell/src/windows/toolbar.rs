//! The window's GPUI chrome on Windows: the Mac toolbar band drawn as
//! elements — Home and the project title or tab strip at the left, the
//! tool and Add capsules centred, tasks/Agent/Export/Panels/Settings at
//! the right, then the Win32 caption buttons. The band's empty space and
//! the caption buttons are `window_control_area` hitboxes, so window
//! dragging, double-click maximise and Snap Layouts are the OS's own.
use gpui::{prelude::*, *};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;

use crate::host_model::{
    self, ADD, ADD_3D, SEGMENT_MENU_INDICATOR, SHAPES, TAB_CLEAR, TAB_CLOSE,
    TAB_CLOSE_PAD, TAB_CLOSE_SLIDE, TAB_DOT_GAP, TAB_FADE, TAB_GAP, TAB_LEADING, TAB_MAX,
    TAB_MIN, TAB_PAD, TAB_RADIUS, TOOL_SEGMENT, STOCK_TOOLS, TOOLS, VECTOR_TOOLS,
};
use crate::kit::{self, Kit};
use crate::motion::animate;
use crate::native::Host;
use crate::symbol::{self, Weight};

/// A caption button's width, as Windows draws them.
pub const CAPTION: f32 = 46.;
/// The close hover red Windows uses.
pub const CLOSE_HOVER: u32 = 0xe81123;
/// A filled vendored glyph reads as large as an SF Symbol at about 16 pt,
/// so a toolbar item draws it on a `symbol_toolbar * 1.4` square — the Mac's
/// `toolbar_symbol` (~18 pt of ink where an SF neighbour has 14 pt).
const TOOLBAR_GLYPH: f32 = 1.4;

/// A toolbar item's glyph: the Mac's `toolbar_symbol` size rule.
fn toolbar_glyph(name: &str, t: &pm_design::Tokens, color: u32, w: &Window) -> AnyElement {
    let points = match crate::icons::glyph(name) {
        Some(g) if g.size == 1. => t.metrics.symbol_toolbar * TOOLBAR_GLYPH,
        _ => t.metrics.symbol_toolbar,
    };
    symbol::symbol(name, points, Weight::Medium, color, w)
}


fn text<'a>(item: &'a Value, key: &str) -> Option<&'a str> {
    item[key].as_str()
}

/// A declaration item's native toolbar id, with spaces using their sentinel slots.
fn native_id(item: &Value) -> &str {
    match text(item, "kind") {
        Some("space") => host_model::SPACE,
        Some("flexibleSpace") => host_model::FLEXIBLE,
        _ => text(item, "id").unwrap_or_default(),
    }
}

/// Whether a declaration item is custom rather than a stock/native wrapper.
fn custom_declared(item: &Value) -> bool {
    !text(item, "kind")
        .unwrap_or_default()
        .starts_with("builtin:")
        && !matches!(native_id(item), host_model::SPACE | host_model::FLEXIBLE)
}

fn declaration_item<'a>(declaration: Option<&'a [Value]>, id: &str) -> Option<&'a Value> {
    declaration?.iter().find(|item| native_id(item) == id)
}

/// A tool name (canonical or plain) as its canonical command.
fn canonical_tool(name: &str) -> Option<&'static str> {
    super::host::tool_index_from_name(name).map(|index| TOOLS[index].0)
}

/// Valid distinct tool commands in the caller's order.
fn filtered_tool_names(names: &[String]) -> Vec<&'static str> {
    let mut out = Vec::new();
    for name in names {
        if let Some(command) = canonical_tool(name)
            && !out.contains(&command)
        {
            out.push(command);
        }
    }
    out
}

/// The toolbar's tool rows: vector tools in vector mode, otherwise a valid
/// requested subset or the stock five. Request order and duplicates are exact.
fn toolbar_tool_segments(
    vector: bool,
    mods: &[host_model::ExtensionToolbarMod],
) -> Vec<(&'static str, &'static str, &'static str)> {
    if vector {
        return VECTOR_TOOLS.to_vec();
    }
    let chosen = mods
        .iter()
        .find(|patch| patch.target == "tools")
        .and_then(|patch| patch.segments.as_ref())
        .map(|wanted| filtered_tool_names(wanted))
        .unwrap_or_default();
    let chosen = if chosen.is_empty() {
        TOOLS[..STOCK_TOOLS]
            .iter()
            .map(|(command, ..)| *command)
            .collect()
    } else {
        chosen
    };
    chosen
        .into_iter()
        .filter_map(|command| TOOLS.iter().find(|(c, ..)| *c == command).copied())
        .collect()
}

fn declaration_builtin_patch(item: &Value) -> Option<host_model::ExtensionToolbarMod> {
    if custom_declared(item) {
        return None;
    }
    let target = native_id(item);
    if matches!(target, host_model::SPACE | host_model::FLEXIBLE | "settings") {
        return None;
    }
    let segments = item["segments"].as_array().map(|segments| {
        filtered_tool_names(
            &segments
                .iter()
                .filter_map(|segment| segment.as_str().map(str::to_owned))
                .collect::<Vec<_>>(),
        )
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>()
    });
    let patch = host_model::ExtensionToolbarMod {
        target: target.to_owned(),
        label: text(item, "label").map(str::to_owned),
        icon: text(item, "icon").map(str::to_owned),
        tooltip: text(item, "tooltip").map(str::to_owned),
        segments,
        ..Default::default()
    };
    (patch.label.is_some() || patch.icon.is_some() || patch.tooltip.is_some() || patch.segments.is_some())
        .then_some(patch)
}

/// Declaration patches are the base; extension patches cover them and control
/// patches cover both, field by field. Settings never accepts a patch.
fn normalized_toolbar_mods(
    declaration: Option<&[Value]>,
    mods: &[host_model::ExtensionToolbarMod],
) -> Vec<host_model::ExtensionToolbarMod> {
    let mut merged: Vec<host_model::ExtensionToolbarMod> = Vec::new();
    let mut push = |patch: host_model::ExtensionToolbarMod| {
        if patch.target.eq_ignore_ascii_case("settings")
            || !host_model::TOOLBAR_ORDER.contains(&patch.target.as_str())
        {
            return;
        }
        if let Some(old) = merged.iter_mut().find(|item| item.target == patch.target) {
            if patch.hidden.is_some() { old.hidden = patch.hidden; }
            if patch.label.is_some() { old.label = patch.label.clone(); }
            if patch.icon.is_some() { old.icon = patch.icon.clone(); }
            if patch.tooltip.is_some() { old.tooltip = patch.tooltip.clone(); }
            if patch.badge.is_some() { old.badge = patch.badge.clone(); }
            if patch.order.is_some() { old.order = patch.order; }
            if patch.segments.is_some() { old.segments = patch.segments.clone(); }
        } else {
            merged.push(patch);
        }
    };
    if let Some(items) = declaration {
        for patch in items.iter().filter_map(declaration_builtin_patch) {
            push(patch);
        }
    }
    for patch in mods {
        push(patch.clone());
    }
    merged
}

fn declaration_enabled(item: &Value, disabled: &std::collections::BTreeSet<String>) -> bool {
    item["enabled"] != false
        && !text(item, "enabledWhen").is_some_and(|command| disabled.contains(command))
}

fn declaration_selected(
    item: &Value,
    selected_tool: &str,
    checked: &std::collections::BTreeSet<String>,
) -> Option<bool> {
    text(item, "selectedWhen")
        .map(|command| command == selected_tool || checked.contains(command))
        .or(item["selected"].as_bool())
}

fn apply_menu_disabled(entries: &mut [host_model::MenuEntry], disabled: &std::collections::BTreeSet<String>) {
    for row in entries {
        if !row.command.is_empty() && disabled.contains(&row.command) {
            row.enabled = false;
        }
        apply_menu_disabled(&mut row.children, disabled);
    }
}

fn declaration_action(item: &Value) -> Option<(String, Vec<Value>)> {
    let command = text(item, "command")?;
    if pm_design::is_protected_command(command).is_some() {
        return None;
    }
    Some((command.to_owned(), item["args"].as_array().cloned().unwrap_or_default()))
}

fn valid_declared_child(item: &Value) -> bool {
    text(item, "id").is_some()
        && pm_design::is_protected_ui_target(&format!("toolbar.{}", text(item, "id").unwrap_or_default())).is_none()
        && declaration_action(item).is_some()
}

/// A declared menu as context-menu rows: parent/child enablement, checked
/// state and command arguments travel together. Protected rows are omitted.
fn declared_menu_entries(
    parent: &Value,
    parent_enabled: bool,
    disabled: &std::collections::BTreeSet<String>,
    selected_tool: &str,
    checked: &std::collections::BTreeSet<String>,
) -> Vec<host_model::MenuEntry> {
    parent["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|child| valid_declared_child(child))
        .map(|child| {
            let (command, args) = declaration_action(child).unwrap_or_default();
            let mut row = host_model::MenuEntry::item(
                text(child, "label").unwrap_or_default(),
                command,
            );
            row.args = args;
            row.enabled = parent_enabled && declaration_enabled(child, disabled);
            row.checked = declaration_selected(child, selected_tool, checked).unwrap_or(false);
            row
        })
        .collect()
}

fn control_spacer(item: &Value) -> Option<(&'static str, String, i32, usize)> {
    let (kind, zone, order, index) = if let Some(raw) = item.as_str() {
        (raw, "after-add", 0, 0)
    } else {
        (
            item.get("type").and_then(Value::as_str)?,
            item.get("zone").and_then(Value::as_str).unwrap_or("after-add"),
            item.get("order").and_then(Value::as_i64).unwrap_or(0) as i32,
            0,
        )
    };
    let slot = match kind {
        "space" | host_model::SPACE => host_model::SPACE,
        "flexibleSpace" | "flexible" | host_model::FLEXIBLE => host_model::FLEXIBLE,
        _ => return None,
    };
    Some((slot, zone.to_owned(), order, index))
}

fn control_custom_id(item: &Value) -> Option<&str> {
    let id = item.get("id").and_then(Value::as_str)?;
    (!id.is_empty()
        && !id.eq_ignore_ascii_case("settings")
        && !host_model::TOOLBAR_ORDER.iter().any(|stock| stock.eq_ignore_ascii_case(id))
        && !id.eq_ignore_ascii_case("home")
        && !id.eq_ignore_ascii_case("agentPresence")
        && !id.to_ascii_lowercase().starts_with("nstoolbar")
        && pm_design::is_protected_ui_target(&format!("toolbar.{id}")).is_none())
        .then_some(id)
}

/// Resolves the real toolbar order from a source declaration, an optional
/// control-plane order, toolbar mods, the items actually renderable now, and
/// control-plane custom item descriptions. Settings is always once at the end.
fn resolved_order(
    declaration: Option<&[Value]>,
    override_order: Option<&[String]>,
    mods: &[host_model::ExtensionToolbarMod],
    present_items: &[String],
    control_custom: &[Value],
) -> Vec<String> {
    let has_item = |id: &str| present_items.iter().any(|present| present == id);
    let mut base: Vec<String> = match declaration {
        None => host_model::TOOLBAR_ORDER.iter().map(|id| (*id).to_owned()).collect(),
        Some(items) => items
            .iter()
            .filter(|item| item["visible"] != false)
            .map(|item| native_id(item).to_owned())
            .filter(|id| id != "settings")
            .chain(["settings".to_owned()])
            .collect(),
    };
    if declaration.is_none() {
        base = toolbar_order(mods).into_iter().map(str::to_owned).collect();
    } else {
        let mut indexed: Vec<_> = base
            .iter()
            .enumerate()
            .filter(|(_, id)| id.as_str() != "settings")
            .collect();
        indexed.sort_by_key(|(index, id)| {
            mods.iter()
                .find(|patch| patch.target.as_str() == id.as_str())
                .and_then(|patch| patch.order)
                .unwrap_or(*index as i32)
        });
        base = indexed
            .into_iter()
            .map(|(_, id)| id.clone())
            .chain(["settings".to_owned()])
            .collect();
    }

    let mut order: Vec<String> = match override_order {
        None => base
            .into_iter()
            .filter(|id| matches!(id.as_str(), host_model::FLEXIBLE | host_model::SPACE) || has_item(id))
            .collect(),
        Some(requested) => {
            let mut out = Vec::new();
            for raw in requested {
                match raw.as_str() {
                    "space" | host_model::SPACE => out.push(host_model::SPACE.to_owned()),
                    "flexibleSpace" | "flexible" | host_model::FLEXIBLE => {
                        out.push(host_model::FLEXIBLE.to_owned())
                    }
                    id if !id.eq_ignore_ascii_case("toolbar.settings")
                        && !id.eq_ignore_ascii_case("settings") =>
                    {
                        if has_item(id) && !out.iter().any(|existing| existing == id) {
                            out.push(id.to_owned());
                        }
                    }
                    _ => {}
                }
            }
            let remaining: Vec<String> = base
                .iter()
                .filter(|id| !id.starts_with('\0') && id.as_str() != "settings")
                .filter(|id| has_item(id) && !out.iter().any(|existing| existing == *id))
                .cloned()
                .collect();
            let mut trailing = Vec::new();
            for id in remaining {
                if id == "title" {
                    out.insert(0, id);
                } else {
                    trailing.push(id);
                }
            }
            out.extend(trailing);
            out
        }
    };

    let first_flex = order.iter().position(|id| id == host_model::FLEXIBLE);
    for (anchor, strip, offset) in EXT_TOOLBAR_ANCHORS {
        if has_item(strip) && !order.iter().any(|id| id == strip) {
            if strip == "extToolbarLeading" {
                let title_pos = order.iter().position(|id| id == "title");
                let title_after_flex = title_pos
                    .zip(first_flex)
                    .is_some_and(|(title, flex)| title > flex);
                if title_after_flex {
                    order.insert(0, strip.to_owned());
                } else if let Some(pos) = title_pos {
                    order.insert(pos + 1, strip.to_owned());
                } else {
                    order.insert(0, strip.to_owned());
                }
            } else if let Some(pos) = order.iter().position(|id| id == anchor) {
                order.insert(pos + offset, strip.to_owned());
            } else if let Some(settings) = order.iter().position(|id| id == "settings") {
                order.insert(settings, strip.to_owned());
            } else {
                order.push(strip.to_owned());
            }
        }
    }

    let mut seen_visible = false;
    order.retain(|id| {
        if matches!(id.as_str(), host_model::FLEXIBLE | host_model::SPACE) {
            seen_visible
        } else {
            seen_visible = true;
            true
        }
    });

    let mut positioned: Vec<(String, String, i32, usize)> = Vec::new();
    for (index, item) in control_custom.iter().enumerate() {
        if let Some((slot, zone, order_value, _)) = control_spacer(item) {
            let explicit = item.get("order").and_then(Value::as_i64).is_some();
            positioned.push((
                slot.to_owned(),
                zone,
                if explicit { order_value } else { index as i32 },
                index,
            ));
            continue;
        }
        let Some(id) = control_custom_id(item) else {
            continue;
        };
        if !has_item(id) || order.iter().any(|existing| existing == id) {
            continue;
        }
        positioned.push((
            id.to_owned(),
            item.get("zone").and_then(Value::as_str).unwrap_or("after-add").to_owned(),
            item.get("order").and_then(Value::as_i64).unwrap_or(index as i64) as i32,
            index,
        ));
    }
    positioned.sort_by_key(|(_, _, order_value, index)| (*order_value, *index));
    let mut zone_offsets: std::collections::HashMap<String, usize> = Default::default();
    for (insert_id, zone, _, _) in positioned {
        let base = match zone.as_str() {
            "leading" => order
                .iter()
                .position(|id| id == "extToolbarLeading")
                .or_else(|| order.iter().position(|id| id == "title"))
                .map(|position| position + 1)
                .unwrap_or(0),
            "center" => order
                .iter()
                .position(|id| id == "extToolbarCenter")
                .map(|position| position + 1)
                .or_else(|| order.iter().position(|id| id == "tools"))
                .unwrap_or(0),
            "after-add" => order
                .iter()
                .position(|id| id == "extToolbar")
                .or_else(|| order.iter().position(|id| id == "add"))
                .map(|position| position + 1)
                .unwrap_or_else(|| order.iter().position(|id| id == "settings").unwrap_or(order.len())),
            "trailing" => order
                .iter()
                .position(|id| id == "extToolbarTrailing")
                .map(|position| position + 1)
                .or_else(|| order.iter().position(|id| id == "settings"))
                .unwrap_or(order.len()),
            "start" => 0,
            "end" => order.iter().position(|id| id == "settings").unwrap_or(order.len()),
            other => order
                .iter()
                .position(|id| id == other)
                .map(|position| position + 1)
                .unwrap_or(order.len()),
        };
        let count = zone_offsets.entry(zone).or_insert(0);
        order.insert((base + *count).min(order.len()), insert_id);
        *count += 1;
    }

    order.retain(|id| id != "settings");
    if has_item("settings") {
        order.push("settings".to_owned());
    }
    order
}

/// Centered ids from the control plane, declaration placement/centered flags,
/// or the stock Tools default. Hidden or absent ids never centre.
fn centered_ids(
    declaration: Option<&[Value]>,
    override_centered: Option<&[String]>,
    present_items: &[String],
) -> Vec<String> {
    let present = |id: &str| {
        id != "settings"
            && pm_design::is_protected_ui_target(&format!("toolbar.{id}")).is_none()
            && present_items.iter().any(|present| present == id)
    };
    match override_centered {
        Some(ids) => ids
            .iter()
            .filter(|id| present(id))
            .fold(Vec::new(), |mut out, id| {
                if !out.contains(id) {
                    out.push(id.clone());
                }
                out
            }),
        None => match declaration {
            None => present("tools").then(|| vec!["tools".to_owned()]).unwrap_or_default(),
            Some(items) => items
                .iter()
                .filter(|item| {
                    let id = native_id(item);
                    item["visible"] != false
                        && !matches!(id, host_model::SPACE | host_model::FLEXIBLE)
                        && present(id)
                        && item["centered"].as_bool().unwrap_or(item["placement"] == "center")
                })
                .map(|item| native_id(item).to_owned())
                .collect(),
        },
    }
}

/// Splits an order into balanced tracks around its center run. When flexible
/// spaces bracket the centered item, their whole run moves with it (the stock
/// Tools+Add capsule pair); otherwise only the marked contiguous items do.
fn split_centered_order(
    order: &[String],
    centered: &[String],
) -> (Vec<String>, Vec<String>, Vec<String>) {
    if centered.is_empty() {
        return (order.to_vec(), vec![], vec![]);
    }
    let positions: Vec<usize> = centered
        .iter()
        .filter_map(|id| order.iter().position(|item| item == id))
        .collect();
    let Some(first_center) = positions.iter().min().copied() else {
        return (order.to_vec(), vec![], vec![]);
    };
    let last_center = positions.iter().max().copied().unwrap_or(first_center);
    let before_flex = order[..first_center]
        .iter()
        .rposition(|id| id == host_model::FLEXIBLE);
    let after_flex = order[last_center + 1..]
        .iter()
        .position(|id| id == host_model::FLEXIBLE)
        .map(|position| last_center + 1 + position);
    let (start, end) = match (before_flex, after_flex) {
        (Some(before), Some(after)) => (before + 1, after),
        _ => (first_center, last_center + 1),
    };
    (
        order[..start].to_vec(),
        order[start..end].to_vec(),
        order[end..].to_vec(),
    )
}

/// Accepts only a real, fully visible toolbar rectangle in window points.
fn toolbar_paint_rect(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    viewport_w: f32,
    band: f32,
) -> Option<crate::layout::Rect> {
    let caption_edge = viewport_w - CAPTION * 3.;
    (width > 0.5
        && height > 0.5
        && x >= -0.5
        && y >= -0.5
        && x + width <= caption_edge + 0.5
        && y + height <= band + 0.5)
        .then_some(crate::layout::Rect { x, y, w: width, h: height })
}

/// Wraps a toolbar item so prepaint records its actual bounds in logical points.
/// The wrapper occludes the bar's native Drag hitbox: without it GPUI's hit
/// test still finds Drag under the item and Windows treats the press as caption.
fn measured(
    id: &str,
    item: AnyElement,
    bounds: Rc<RefCell<std::collections::BTreeMap<String, crate::layout::Rect>>>,
    viewport_w: f32,
    band: f32,
) -> AnyElement {
    let id = id.to_owned();
    div()
        .occlude()
        .flex_none()
        .flex()
        .items_center()
        .child(item)
        .on_children_prepainted(move |children, window, _| {
            let rect = children.first().and_then(|bounds| {
                let visible = bounds.intersect(&window.content_mask().bounds);
                let full_width = (f32::from(visible.size.width) - f32::from(bounds.size.width)).abs() <= 0.5;
                let full_height = (f32::from(visible.size.height) - f32::from(bounds.size.height)).abs() <= 0.5;
                if !full_width || !full_height {
                    return None;
                }
                toolbar_paint_rect(
                    f32::from(bounds.origin.x),
                    f32::from(bounds.origin.y),
                    f32::from(bounds.size.width),
                    f32::from(bounds.size.height),
                    viewport_w,
                    band,
                )
            });
            let mut bounds = bounds.borrow_mut();
            if let Some(rect) = rect {
                bounds.insert(id.clone(), rect);
            } else {
                bounds.remove(&id);
            }
        })
        .into_any_element()
}

/// The right-aligned native caption controls. They are a separate overlay so
/// the bar's content can reserve their width without depending on flex order.
pub fn caption_controls(
    zoomed: bool,
    ink: f32,
    caption_height: f32,
    t: &pm_design::Tokens,
    w: &Window,
) -> AnyElement {
    let c = &t.colors;
    let tr = t.translucency;
    div()
        .absolute()
        .right_0()
        .top_0()
        .w(px(CAPTION * 3.))
        .h(px(caption_height))
        .flex()
        .opacity(ink)
        .child(caption_button(
            "chrome-min",
            WindowControlArea::Min,
            caption_min(c.secondary),
            kit::ink(c.text, tr.hover),
            t,
            "Minimize",
        ))
        .child(caption_button(
            "chrome-max",
            WindowControlArea::Max,
            caption_max(zoomed, c.secondary),
            kit::ink(c.text, tr.hover),
            t,
            if zoomed { "Restore" } else { "Maximize" },
        ))
        .child(caption_button(
            "chrome-close",
            WindowControlArea::Close,
            symbol::symbol("xmark", 10., Weight::Regular, c.secondary, w),
            rgb(CLOSE_HOVER).into(),
            t,
            "Close",
        ))
        .into_any_element()
}

/// The toolbar band: `m.toolbar` tall, over the transparent title bar.
pub fn chrome(
    host: &Rc<RefCell<Host>>,
    tool: &str,
    viewport_w: f32,
    in_home: bool,
    draw_caption: bool,
    kit: &Kit,
    values: &RefCell<std::collections::HashMap<u64, pm_design::motion::Animated<1>>>,
    w: &Window,
) -> AnyElement {
    let t = &kit.t;
    let (m, c, tr) = (t.metrics, &t.colors, t.translucency);
    let h = host.borrow();
    // The bar names a project, never "Untitled"/"Home" (`shown_project_name`).
    let title = h.shown_project_name().unwrap_or_default();
    let subtitle = h.document_title().1;
    let pages = h.pages();
    // The strip shows under Tabs mode, or whenever windows merged into a
    // group (the Mac's tab bar appears once a window has tabs).
    let grouped = h.group_members().len() > 1;
    let task = h.task.borrow().clone();
    let export = h.export_activity.borrow().clone();
    let agent = h.agent_status.borrow().clone();
    let agent_ctx = h.agent_button_context.get();
    let zoomed = h.is_zoomed();
    let ext_items = h.ext_toolbar_items.borrow().clone();
    let host_mods = h.toolbar_mods();
    let hide_extension_items = h.hide_extension_items.get();
    let control_styles = h.control_styles.clone();
    let open_panels = h.open_panels.clone();
    let timeline_tool = h.timeline_tool.borrow().clone();
    let toolbar_declaration = h.toolbar_declaration.borrow().clone();
    let order_override = h.control_toolbar_order.clone();
    let control_custom = h.control_toolbar_custom.clone();
    let control_centered = h.control_toolbar_centered.clone();
    let menu_state = h.menu_state.borrow().clone();
    let toolbar_visible = h.toolbar_visible.get();
    let toolbar_bounds = h.toolbar_bounds.clone();
    let toolbar_ink = h.toolbar_ink.get() as f32;
    drop(h);
    toolbar_bounds.borrow_mut().clear();
    let band = if toolbar_visible { m.toolbar } else { m.titlebar };
    if !toolbar_visible {
        return div()
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h(px(band))
            .flex()
            .items_center()
            .pr(px(CAPTION * 3.))
            .window_control_area(WindowControlArea::Drag)
            .when(draw_caption, |d| {
                d.child(caption_controls(zoomed, toolbar_ink, band, t, w))
            })
            .into_any_element();
    }
    let mods = normalized_toolbar_mods(toolbar_declaration.as_deref(), &host_mods);

    // Extension toolbar mods patch the built-in items by their Mac ids, as
    // `native::Host::apply_toolbar_appearance` does: hide, caption (label
    // and badge), tooltip, icon and order. Settings is never patched.
    let patch = |target: &str| mods.iter().find(|p| p.target == target);
    let raw_hidden = |target: &str| {
        target != "settings"
            && host_mods
                .iter()
                .any(|patch| patch.target == target && patch.hidden == Some(true))
    };
    let style_hidden = |target: &str| {
        if target == "settings" {
            return false;
        }
        let class = match target {
            "tools" => "segmented",
            "add" => "menuButton",
            "title" => "label",
            _ => "button",
        };
        control_styles
            .resolve(t, class, "toolbar", &format!("toolbar.{target}"))
            .hidden
    };
    let hidden = |target: &str| {
        let declared_out = toolbar_declaration.as_ref().is_some_and(|items| {
            target != "settings"
                && !items.iter().any(|item| {
                    item["id"].as_str() == Some(target) && item["visible"] != false
                })
        });
        declared_out
            || patch(target).is_some_and(|p| p.hidden == Some(true))
            || style_hidden(target)
    };
    let tip = |target: &str, fallback: &str| -> String {
        patch(target)
            .and_then(|p| p.tooltip.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback.to_owned())
    };
    let caption = |target: &str, fallback: &str| {
        toolbar_caption(patch(target), || fallback.to_owned()).filter(|c| !c.is_empty())
    };
    // An icon the extension names replaces the item's glyph when Windows
    // can draw it (a vendored glyph); otherwise the built-in one stays.
    let mod_icon = |target: &str, fallback: &str| -> String {
        patch(target)
            .and_then(|p| p.icon.clone())
            .filter(|name| crate::icons::glyph(name).is_some())
            .unwrap_or_else(|| fallback.to_owned())
    };
    let disabled_command_set = menu_state
        .as_ref()
        .map(|state| state.disabled.clone())
        .unwrap_or_default();
    let checked_command_set = menu_state
        .as_ref()
        .map(|state| state.checked.clone())
        .unwrap_or_default();
    let disabled_commands = &disabled_command_set;
    let checked_commands = &checked_command_set;
    let stock_enabled = |target: &str, command: &str| {
        if target == "settings" {
            return true;
        }
        declaration_item(toolbar_declaration.as_deref(), target)
            .is_none_or(|item| declaration_enabled(item, disabled_commands))
            && !disabled_commands.contains(target)
            && (command.is_empty() || !disabled_commands.contains(command))
    };

    let control = m.control;
    let send = |host: &Rc<RefCell<Host>>, name: &'static str| {
        let host = host.clone();
        move |_: &ClickEvent, _: &mut Window, _: &mut App| {
            host.borrow().send_command(name, vec![]);
        }
    };
    // A caption beside an item's glyph (a mod's label or badge).
    let caption_text = |text: String, color: u32| {
        div()
            .text_size(px(t.typography.label))
            .text_color(rgb(color))
            .whitespace_nowrap()
            .child(text)
    };

    // A quiet toolbar button: a glyph in a `control`-squared cell with the
    // spring hover wash every Mac toolbar item has. A caption widens it.
    let glyph_button = |id: &str,
                        target: &str,
                        glyph: &str,
                        label: &str,
                        host: &Rc<RefCell<Host>>,
                        command: &'static str|
     -> Stateful<Div> {
        let shown = caption(target, label);
        let button = div()
            .id(id.to_string())
            .flex_none()
            .h(px(control))
            .min_w(px(control))
            .when(shown.is_some(), |d| d.px(px(TAB_PAD as f32 * 0.5)))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(TAB_DOT_GAP as f32))
            .rounded(px(m.control_radius))
            .tooltip(kit::tooltip(t, tip(target, label)))
            .when(stock_enabled(target, command), |d| d.on_click(send(host, command)))
            .when(!stock_enabled(target, command), |d| d.opacity(0.4))
            .child(toolbar_glyph(&mod_icon(target, glyph), t, c.secondary, w))
            .when_some(shown, |d, text| d.child(caption_text(text, c.secondary)));
        kit.wash(button, kit::key(&format!("chrome-{id}")), m.control_radius)
    };

    let vector = VECTOR_TOOLS.iter().any(|(cmd, ..)| *cmd == tool);
    let segments = toolbar_tool_segments(vector, &mods);
    let tools_width = segments
        .iter()
        .map(|(command, ..)| {
            TOOL_SEGMENT as f32
                + if *command == "toolShape" && !vector {
                    SEGMENT_MENU_INDICATOR as f32
                } else {
                    0.
                }
        })
        .sum::<f32>();

    // --- Left: Home, then the project title or the tab strip -------------
    // The Mac's `title` item: Home is the strip's first cell.
    let home_caption = caption("title", "");
    let mut left = div().flex_none().flex().items_center().pl(px(m.inset));
    left = left.child(
        kit.wash(
            div()
                .id("chrome-home")
                .flex_none()
                .h(px(control))
                .min_w(px(control))
                .when(home_caption.is_some(), |d| d.px(px(TAB_PAD as f32 * 0.5)))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(TAB_DOT_GAP as f32))
                .rounded(px(TAB_RADIUS as f32))
                .tooltip(kit::tooltip(t, tip("title", "Projects")))
                .when(in_home, |d| d.bg(kit::ink(tab_ink(t), pm_design::tab::FILL)))
                .when(stock_enabled("title", "home"), |d| d.on_click(send(host, "home")))
                .when(!stock_enabled("title", "home"), |d| d.opacity(0.4))
                .child(toolbar_glyph(
                    &mod_icon("title", "house"),
                    t,
                    if in_home { c.text } else { c.secondary },
                    w,
                ))
                .when_some(home_caption, |d, text| {
                    d.child(caption_text(text, if in_home { c.text } else { c.secondary }))
                }),
            kit::key("chrome-home"),
            TAB_RADIUS as f32,
        ),
    );
    left = left.child(div().w(px(TAB_GAP as f32)));
    if crate::tabs_mode() || grouped {
        left = left.child(tab_strip(host, &pages.0, pages.1, &title, in_home, viewport_w, tools_width, kit, values, w));
    } else if !in_home && !title.is_empty() {
        // The project cell: title over the state line, then the menu's
        // chevron; the click opens the project menu.
        let menu_host = host.clone();
        let title_enabled = stock_enabled("title", "");
        let title_disabled = disabled_command_set.clone();
        let cell = div()
            .id("chrome-title")
            .flex_none()
            .flex()
            .items_center()
            .gap(px(TAB_PAD as f32 * 0.5))
            .h(px(control))
            .px(px(TAB_PAD as f32))
            .rounded(px(TAB_RADIUS as f32))
            .when(title_enabled, |d| {
                d.on_click(move |e: &ClickEvent, _, _| {
                    let host = menu_host.borrow();
                    let (current, _) = host.document_title();
                    let mut entries = host_model::project_menu_entries(&current, &[]);
                    apply_menu_disabled(&mut entries, &title_disabled);
                    host.context_menu(&entries, f32::from(e.position().x), f32::from(e.position().y));
                })
            })
            .when(!title_enabled, |d| d.opacity(0.4))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .child(
                        div()
                            .text_size(px(t.typography.title))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(c.text))
                            .child(title.clone()),
                    )
                    .when(!subtitle.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(px(t.typography.minimum))
                                .text_color(rgb(c.secondary))
                                .child(subtitle.clone()),
                        )
                    }),
            )
            .child(symbol::symbol(
                "chevron.down",
                m.symbol_inline,
                Weight::Medium,
                c.secondary,
                w,
            ));
        left = left.child(
            kit.wash(cell, kit::key("chrome-title"), TAB_RADIUS as f32)
                .into_any_element(),
        );
    }

    // --- Centre: the tools capsule and the Add capsule --------------------
    // While the Alt/F10 menubar shows it covers the centre capsules: they
    // fade out over `menu_fade` and back in when it hides (reduce-motion
    // snaps), so nothing overlaps.
    let menubar_armed = host.borrow().menubar_open.get();
    let capsules_fade = animate(
        values,
        kit::key("chrome-menubar-capsules"),
        if menubar_armed { 0. } else { 1. },
        if t.accessibility.reduce_motion {
            pm_design::motion::Spring::SNAP
        } else {
            pm_design::motion::Spring::settling(t.motion.menu_fade)
        },
    );
    let capsule = |d: Stateful<Div>| {
        d.h(px(control))
            .flex_none()
            .flex()
            .items_center()
            .rounded(px(m.capsule_radius))
            .backdrop_blur(px(20.))
            .bg(kit::ink(c.text, tr.hover))
            .border_1()
            .border_color(kit::ink(c.text, tr.edge))
    };
    let mut tools = div().flex_none().flex().items_center().h_full();
    for (i, (command, icon, label)) in segments.iter().enumerate() {
        let selected = *command == tool;
        let menu = *command == "toolShape" && !vector;
        // The shape segment shows the chosen variant's glyph.
        let icon = if menu {
            SHAPES
                .iter()
                .find(|(variant, ..)| *variant == host.borrow().shape_variant.borrow().as_str())
                .map(|(.., glyph)| glyph.to_string())
                .unwrap_or_else(|| icon.to_string())
        } else if *command == "toolSelect" {
            // The Select segment carries the active timeline edit tool, and
            // the Mac's `tools` mod can still patch over it.
            mod_icon("tools", timeline_tool.0)
        } else {
            icon.to_string()
        };
        let label = crate::win::popup::windows_label(label);
        let (tool_tip, tool_caption) = if *command == "toolSelect" {
            (tip("tools", &timeline_tool.1), caption("tools", ""))
        } else {
            (label, None)
        };
        let width = TOOL_SEGMENT as f32 + if menu { SEGMENT_MENU_INDICATOR as f32 } else { 0. };
        let host_for_tool = host.clone();
        let host_for_menu = host.clone();
        let command: &'static str = command;
        let ink = if selected { c.text } else { c.secondary };
        let mut seg = div()
            .id(format!("chrome-tool-{command}"))
            .flex_none()
            .relative()
            .map(|d| match &tool_caption {
                Some(_) => d.px(px(TAB_PAD as f32 * 0.5)).gap(px(TAB_DOT_GAP as f32)),
                None => d.w(px(width)),
            })
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .tooltip(kit::tooltip(t, tool_tip))
            .when(stock_enabled("tools", command), |d| {
                d.on_click(move |_: &ClickEvent, _, _| {
                    host_for_tool.borrow().send_command(command, vec![]);
                })
            })
            .when(!stock_enabled("tools", command), |d| d.opacity(0.4))
            .child(toolbar_glyph(&icon, t, ink, w))
            .when_some(tool_caption, |d, text| d.child(caption_text(text, ink)));
        if menu {
            // The shape variant menu's indicator, at the segment's edge.
            let shape_disabled = disabled_command_set.clone();
            let shape_menu_enabled = stock_enabled("tools", "toolShape");
            seg = seg.child(
                div()
                    .id("chrome-tool-shape-menu")
                    .absolute()
                    .right_0()
                    .top_0()
                    .bottom_0()
                    .w(px(SEGMENT_MENU_INDICATOR as f32))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when(shape_menu_enabled, |d| {
                        d.on_click(move |e: &ClickEvent, _, _| {
                            let entries: Vec<host_model::MenuEntry> = SHAPES
                                .iter()
                                .map(|(variant, label, _)| {
                                    let mut row = host_model::MenuEntry::item(*label, format!("shape:{variant}"));
                                    row.checked = host_for_menu.borrow().shape_variant.borrow().as_str() == *variant;
                                    row.enabled = !shape_disabled.contains(&row.command)
                                        && !shape_disabled.contains("toolShape");
                                    row
                                })
                                .collect();
                            host_for_menu.borrow().context_menu(
                                &entries,
                                f32::from(e.position().x),
                                f32::from(e.position().y),
                            );
                        })
                    })
                    .when(!shape_menu_enabled, |d| d.opacity(0.4))
                    .child(symbol::symbol(
                        "chevron.down",
                        m.symbol_inline - 4.,
                        Weight::Medium,
                        c.muted,
                        w,
                    )),
            );
        }
        let key = kit::key(&format!("chrome-tool-{command}"));
        let seg = kit.wash(seg, key, m.segment_radius);
        tools = tools.child(
            div()
                .relative()
                .flex_none()
                .h(px(control - m.pill_inset * 2.))
                .px(px(m.pill_inset / 2.))
                .child(
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .when(selected, |d| d.bg(kit::ink(c.text, tr.selected)))
                        .rounded(px(m.segment_radius))
                        .child(seg),
                ),
        );
    }
    let tools_capsule = capsule(tools.id("chrome-tools").opacity(capsules_fade));
    let add_host = host.clone();
    let add_disabled = disabled_command_set.clone();
    let add_caption = caption("add", "");
    let add = capsule(
        div()
            .id("chrome-add")
            .flex_none()
            .h_full()
            .map(|d| match &add_caption {
                Some(_) => d.px(px(TAB_PAD as f32 * 0.5)),
                None => d.w(px(TOOL_SEGMENT as f32 + SEGMENT_MENU_INDICATOR as f32)),
            })
            .flex()
            .items_center()
            .justify_center()
            .gap(px(2.))
            .tooltip(kit::tooltip(t, tip("add", "Add Layer or Media")))
            .when(stock_enabled("add", "add"), |d| {
                d.on_click(move |e: &ClickEvent, _, _| {
                let mut entries: Vec<host_model::MenuEntry> = ADD
                    .iter()
                    .chain(ADD_3D.iter())
                    .map(|(command, label)| {
                        if command.is_empty() {
                            host_model::MenuEntry::separator()
                        } else {
                            let mut row = host_model::MenuEntry::item(*label, *command);
                            row.enabled = !add_disabled.contains(*command);
                            row
                        }
                    })
                    .collect();
                // Extension Add items trail the built-ins under their
                // section headings, as the Mac tags them into the add menu.
                let extra = add_host.borrow().ext_add_items.borrow().clone();
                let mut section: Option<String> = None;
                for entry in extra {
                    if entry.section != section {
                        entries.push(host_model::MenuEntry::separator());
                        section = entry.section.clone();
                        if let Some(title) = section.as_deref().filter(|t| !t.is_empty()) {
                            let mut head = host_model::MenuEntry::item(title, "");
                            head.enabled = false;
                            head.header = true;
                            entries.push(head);
                        }
                    }
                    let mut row = host_model::MenuEntry::item(&entry.label, &entry.command);
                    row.enabled = !add_disabled.contains(&entry.command);
                    entries.push(row);
                }
                add_host.borrow().context_menu(
                    &entries,
                    f32::from(e.position().x),
                    f32::from(e.position().y),
                );
                })
            })
            .when(!stock_enabled("add", "add"), |d| d.opacity(0.4))
            .child(toolbar_glyph(&mod_icon("add", "plus"), t, c.secondary, w))
            .when_some(add_caption, |d, text| d.child(caption_text(text, c.secondary)))
            .child(symbol::symbol(
                "chevron.down",
                m.symbol_inline - 4.,
                Weight::Medium,
                c.muted,
                w,
            ))
            .opacity(capsules_fade),
    );

    // --- Right: tasks, Agent, Export, Panels, Settings -------------------
    // Each built-in item by its Mac id, laid out below in `toolbar_order`.
    let mut items: std::collections::HashMap<String, AnyElement> = Default::default();
    if !hidden("title") {
        items.insert("title".into(), left.into_any_element());
    }
    if !hidden("tools") {
        items.insert("tools".into(), tools_capsule.into_any_element());
    }
    if !hidden("add") {
        items.insert("add".into(), add.into_any_element());
    }
    if !hidden("tasks")
        && let Some(task) = task.as_ref().filter(|task| !task.title.is_empty())
    {
        let label = caption("tasks", &format!("{} {}", task.title, task.pill()))
            .unwrap_or_else(|| format!("{} {}", task.title, task.pill()))
            .trim()
            .to_string();
        items.insert(
            "tasks".into(),
            div()
                .id("chrome-task")
                .flex_none()
                .h(px(control))
                .px(px(TAB_PAD as f32))
                .flex()
                .items_center()
                .gap(px(TAB_DOT_GAP as f32))
                .rounded(px(m.capsule_radius))
                .bg(kit::ink(c.text, tr.selected))
                .tooltip(kit::tooltip(t, tip("tasks", &task.spoken())))
                .child(
                    div()
                        .flex_none()
                        .size(px(m.symbol_toolbar))
                        .rounded_full()
                        .border_2()
                        .border_color(rgb(c.accent)),
                )
                .child(
                    div()
                        .text_size(px(t.typography.label))
                        .text_color(rgb(c.text))
                        .child(label),
                )
                .into_any_element(),
        );
    }
    if !hidden("agent") && crate::agent_launcher::show_agent_button(agent_ctx.0, agent_ctx.1) {
        let ink = if agent.attention || agent.working {
            c.accent
        } else {
            c.secondary
        };
        let agent_caption = caption("agent", "");
        let agent_button = div()
            .id("chrome-agent")
            .flex_none()
            .h(px(control))
            .min_w(px(control))
            .when(agent_caption.is_some(), |d| d.px(px(TAB_PAD as f32 * 0.5)))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(TAB_DOT_GAP as f32))
            .rounded(px(m.control_radius))
            .tooltip(kit::tooltip(t, tip("agent", &agent.tooltip())))
            .when(stock_enabled("agent", "agent"), |d| d.on_click(send(host, "agent")))
            .when(!stock_enabled("agent", "agent"), |d| d.opacity(0.4))
            .child(toolbar_glyph(&mod_icon("agent", "sparkles"), t, ink, w))
            .when_some(agent_caption, |d, text| d.child(caption_text(text, ink)));
        items.insert(
            "agent".into(),
            kit.wash(agent_button, kit::key("chrome-agent"), m.control_radius)
                .into_any_element(),
        );
    }
    if !hidden("export") {
        // The bar's one prominent item: accent-tinted, titled, with a
        // progress state while an export runs (which no mod overrides).
        let (label, exporting) = match &export {
            Some(a) => (a.title(), true),
            None => (caption("export", "Export").unwrap_or_else(|| "Export".into()), false),
        };
        items.insert(
            "export".into(),
            div()
                .id("chrome-export")
                .flex_none()
                .h(px(control))
                .px(px(TAB_PAD as f32))
                .flex()
                .items_center()
                .gap(px(TAB_DOT_GAP as f32))
                .rounded(px(m.pill_radius))
                .bg(rgb(c.accent))
                .tooltip(kit::tooltip(
                    t,
                    export
                        .as_ref()
                        .map(|a| a.tooltip())
                        .unwrap_or_else(|| tip("export", "Export")),
                ))
                .when(stock_enabled("export", "export"), |d| d.on_click(send(host, "export")))
                .when(!stock_enabled("export", "export"), |d| d.opacity(0.4))
                .child(if exporting {
                    div()
                        .flex_none()
                        .size(px(m.symbol_toolbar))
                        .rounded_full()
                        .border_2()
                        .border_color(rgb(c.selected_text))
                        .into_any_element()
                } else {
                    toolbar_glyph(
                        &mod_icon("export", "square.and.arrow.up"),
                        t,
                        c.selected_text,
                        w,
                    )
                })
                .child(
                    div()
                        .text_size(px(t.typography.title))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(c.selected_text))
                        .child(label),
                )
                .into_any_element(),
        );
    }
    if !hidden("panelLibrary") {
        items.insert(
            "panelLibrary".into(),
            glyph_button("panels", "panelLibrary", "square.grid.2x2", "Panels", host, "panelLibrary")
                .into_any_element(),
        );
    }
    // Settings takes no mods (`toolbar_mods` drops them), as on the Mac.
    items.insert(
        "settings".into(),
        glyph_button("settings", "settings", "gearshape", "Settings", host, "settings")
            .into_any_element(),
    );

    // Custom toolbar-source items. They are real GPUI controls here rather
    // than native toolbar items: labels, buttons, toggles, menus and groups
    // all dispatch through the same command queue and menu surface as stock.
    let render_declared = |desc: &Value| -> Option<AnyElement> {
        let id = native_id(desc).to_owned();
        if id.is_empty()
            || id == "settings"
            || pm_design::is_protected_ui_target(&format!("toolbar.{id}")).is_some()
        {
            return None;
        }
        let kind = text(desc, "kind").unwrap_or("button");
        let base_label = text(desc, "label").unwrap_or_default();
        let label = match text(desc, "badge").filter(|badge| !badge.is_empty()) {
            Some(badge) if base_label.is_empty() => badge.to_owned(),
            Some(badge) => format!("{base_label} ({badge})"),
            None => base_label.to_owned(),
        };
        let tooltip = text(desc, "tooltip")
            .filter(|tip| !tip.is_empty())
            .unwrap_or(&label)
            .to_owned();
        let icon = text(desc, "icon")
            .filter(|name| crate::icons::glyph(name).is_some())
            .map(str::to_owned);
        let parent_enabled = declaration_enabled(desc, disabled_commands);
        let parent_selected = declaration_selected(desc, tool, checked_commands).unwrap_or(false);
        let accessible = if label.is_empty() { tooltip.clone() } else { label.clone() };
        let face = |element_id: String,
                    face_label: String,
                    face_tip: String,
                    face_icon: Option<String>,
                    ink: u32,
                    chevron: bool|
         -> Stateful<Div> {
            div()
                .id(element_id)
                .flex_none()
                .h(px(control))
                .min_w(px(control))
                .px(px(if face_icon.is_some() && face_label.is_empty() {
                    m.pill_inset
                } else {
                    TAB_PAD as f32 * 0.5
                }))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(TAB_DOT_GAP as f32))
                .rounded(px(m.control_radius))
                .role(Role::Button)
                .aria_label(accessible.clone())
                .tooltip(kit::tooltip(t, face_tip))
                .when_some(face_icon, |d, name| d.child(toolbar_glyph(&name, t, ink, w)))
                .when(!face_label.is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(px(t.typography.label))
                            .text_color(rgb(ink))
                            .whitespace_nowrap()
                            .child(face_label),
                    )
                })
                .when(chevron, |d| {
                    d.child(symbol::symbol(
                        "chevron.down",
                        m.symbol_inline - 4.,
                        Weight::Medium,
                        c.muted,
                        w,
                    ))
                })
        };
        match kind {
            "label" => {
                let mut out = div()
                    .id(format!("chrome-custom-{id}"))
                    .flex_none()
                    .h(px(control))
                    .px(px(TAB_PAD as f32 * 0.5))
                    .flex()
                    .items_center()
                    .gap(px(TAB_DOT_GAP as f32))
                    .aria_label(accessible)
                    .tooltip(kit::tooltip(t, tooltip))
                    .when_some(icon, |d, name| d.child(toolbar_glyph(&name, t, c.secondary, w)))
                    .child(
                        div()
                            .text_size(px(t.typography.label))
                            .text_color(rgb(c.secondary))
                            .whitespace_nowrap()
                            .child(label),
                    );
                if !parent_enabled {
                    out = out.opacity(0.4);
                }
                Some(out.into_any_element())
            }
            "button" | "toggle" => {
                let (command, args) = declaration_action(desc)?;
                let button_host = host.clone();
                let mut button = face(
                    format!("chrome-custom-{id}"),
                    label,
                    tooltip,
                    icon,
                    if parent_selected { c.accent } else { c.text },
                    false,
                );
                if parent_selected {
                    button = button.bg(kit::ink(c.text, tr.selected));
                }
                if parent_enabled {
                    button = button.on_click(move |_: &ClickEvent, _, _| {
                        button_host.borrow().send_command(&command, args.clone());
                    });
                } else {
                    button = button.opacity(0.4);
                }
                Some(
                    kit.wash(button, kit::key(&format!("chrome-custom-{id}")), m.control_radius)
                        .into_any_element(),
                )
            }
            "menu" => {
                let entries = declared_menu_entries(
                    desc,
                    parent_enabled,
                    disabled_commands,
                    tool,
                    checked_commands,
                );
                let menu_host = host.clone();
                let enabled = parent_enabled && !entries.is_empty();
                let mut button = face(
                    format!("chrome-custom-{id}"),
                    label,
                    tooltip,
                    icon,
                    c.text,
                    true,
                );
                if enabled {
                    button = button.on_click(move |e: &ClickEvent, _, _| {
                        menu_host.borrow().context_menu(
                            &entries,
                            f32::from(e.position().x),
                            f32::from(e.position().y),
                        );
                    });
                } else {
                    button = button.opacity(0.4);
                }
                Some(
                    kit.wash(button, kit::key(&format!("chrome-custom-{id}")), m.control_radius)
                        .into_any_element(),
                )
            }
            "group" | "segmented" => {
                let children: Vec<Value> = desc["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|child| valid_declared_child(child))
                    .cloned()
                    .collect();
                if children.is_empty() {
                    return None;
                }
                let inner_radius = t.radius.nested(m.capsule_radius, m.pill_inset);
                let mut row = div().flex_none().flex().items_center().h_full();
                for child in children {
                    let child_id = text(&child, "id").unwrap_or_default().to_owned();
                    let child_label = text(&child, "label").unwrap_or_default().to_owned();
                    let child_tip = text(&child, "tooltip")
                        .filter(|tip| !tip.is_empty())
                        .unwrap_or(&child_label)
                        .to_owned();
                    let child_icon = text(&child, "icon")
                        .filter(|name| crate::icons::glyph(name).is_some())
                        .map(str::to_owned);
                    let child_enabled =
                        parent_enabled && declaration_enabled(&child, disabled_commands);
                    let child_selected =
                        declaration_selected(&child, tool, checked_commands).unwrap_or(false);
                    let Some((command, args)) = declaration_action(&child) else {
                        continue;
                    };
                    let segment_host = host.clone();
                    let mut segment = div()
                        .id(format!("chrome-custom-{id}-{child_id}"))
                        .flex_none()
                        .h_full()
                        .px(px(TAB_PAD as f32 * 0.5))
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(TAB_DOT_GAP as f32))
                        .rounded(px(inner_radius))
                        .role(Role::Button)
                        .aria_label(if child_label.is_empty() { child_tip.clone() } else { child_label.clone() })
                        .tooltip(kit::tooltip(t, child_tip))
                        .when(child_selected, |d| d.bg(kit::ink(c.text, tr.selected)))
                        .when(child_enabled, |d| {
                            d.on_click(move |_: &ClickEvent, _, _| {
                                segment_host.borrow().send_command(&command, args.clone());
                            })
                        })
                        .when(!child_enabled, |d| d.opacity(0.4))
                        .when_some(child_icon, |d, name| {
                            d.child(toolbar_glyph(
                                &name,
                                t,
                                if child_selected { c.accent } else { c.text },
                                w,
                            ))
                        })
                        .when(!child_label.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_size(px(t.typography.label))
                                    .text_color(rgb(if child_selected { c.accent } else { c.text }))
                                    .whitespace_nowrap()
                                    .child(child_label),
                            )
                        });
                    row = row.child(
                        div()
                            .relative()
                            .flex_none()
                            .h(px(control - m.pill_inset * 2.))
                            .px(px(m.pill_inset / 2.))
                            .child(kit.wash(
                                segment,
                                kit::key(&format!("chrome-custom-{id}-{child_id}")),
                                inner_radius,
                            )),
                    );
                }
                Some(capsule(row.id(format!("chrome-custom-{id}")).aria_label(accessible)).into_any_element())
            }
            _ => None,
        }
    };

    for raw in &control_custom {
        let Some(id) = control_custom_id(raw).map(str::to_owned) else {
            continue;
        };
        if raw["visible"] == false || raw_hidden(&id) {
            continue;
        }
        let mut spec = raw.clone();
        if spec.get("kind").is_none() {
            spec["kind"] = serde_json::json!("button");
        }
        if spec.get("label").is_none() {
            spec["label"] = serde_json::json!(if spec.get("icon").is_some() { String::new() } else { id.clone() });
        }
        if spec.get("command").is_none() {
            spec["command"] = serde_json::json!(id.clone());
        }
        if spec.get("enabled").is_none() && spec["disabled"].as_bool() == Some(true) {
            spec["enabled"] = serde_json::json!(false);
        }
        if spec.get("selected").is_none() && spec["active"].as_bool() == Some(true) {
            spec["selected"] = serde_json::json!(true);
        }
        if let Some(element) = render_declared(&spec) {
            items.insert(id, element);
        }
    }
    if let Some(declaration) = toolbar_declaration.as_deref() {
        for desc in declaration
            .iter()
            .filter(|item| item["visible"] != false && custom_declared(item) && !raw_hidden(native_id(item)))
        {
            let id = native_id(desc).to_owned();
            if !items.contains_key(&id)
                && let Some(element) = render_declared(desc)
            {
                items.insert(id, element);
            }
        }
    }

    // Extension toolbar items fill the Mac's four zones: leading, center,
    // after-add and trailing. Click runs the item's command, or opens its
    // menu when it contributes one.
    let mut ext_sorted = ext_items;
    ext_sorted.sort_by_key(|e| e.order);
    let mut ext_zones: [Vec<AnyElement>; 4] = [vec![], vec![], vec![], vec![]];
    for entry in &ext_sorted {
        let zone_strip = match entry.zone.as_str() {
            "leading" | "extToolbarLeading" => "extToolbarLeading",
            "center" | "extToolbarCenter" => "extToolbarCenter",
            "after-add" | "extToolbar" => "extToolbar",
            _ => "extToolbarTrailing",
        };
        if hide_extension_items
            || raw_hidden(&entry.id)
            || raw_hidden(&entry.zone)
            || raw_hidden(zone_strip)
        {
            continue;
        }
        let panel_active = entry
            .state_key
            .as_deref()
            .and_then(|key| key.strip_prefix("panels."))
            .is_some_and(|panel| open_panels.contains(panel));
        let label = match &entry.badge {
            Some(b) if !b.is_empty() => format!("{} ({})", entry.label, b),
            _ => entry.label.clone(),
        };
        let item_tip = if entry.tooltip.is_empty() {
            entry.label.clone()
        } else {
            entry.tooltip.clone()
        };
        let ink = if entry.active || panel_active || entry.variant == "accent" {
            c.accent
        } else {
            c.text
        };
        // Image-leading, or image-only when the item has no label.
        let glyph = entry
            .icon
            .as_deref()
            .filter(|name| crate::icons::glyph(name).is_some());
        let mut button = div()
            .id(format!("chrome-ext-{}", entry.id))
            .flex_none()
            .h_full()
            .px(px(if glyph.is_some() && label.is_empty() {
                m.pill_inset
            } else {
                TAB_PAD as f32
            }))
            .flex()
            .items_center()
            .gap(px(TAB_DOT_GAP as f32))
            .rounded(px(m.segment_radius))
            .tooltip(kit::tooltip(t, item_tip))
            .when_some(glyph, |d, name| d.child(toolbar_glyph(name, t, ink, w)))
            .when(!label.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(px(t.typography.label))
                        .text_color(rgb(ink))
                        .whitespace_nowrap()
                        .child(label),
                )
            });
        if !entry.disabled {
            let menu = extension_menu(&entry.menu);
            let ih = host.clone();
            let command = entry.command.clone();
            button = button.on_click(move |e: &ClickEvent, _, _| {
                let h = ih.borrow();
                if menu.is_empty() {
                    h.send_command(&command, vec![]);
                } else {
                    h.context_menu(
                        &menu,
                        f32::from(e.position().x),
                        f32::from(e.position().y),
                    );
                }
            });
        } else {
            button = button.opacity(0.4);
        }
        let key = kit::key(&format!("chrome-ext-{}", entry.id));
        ext_zones[ext_zone(&entry.zone)].push(measured(&entry.id, kit.wash(button, key, m.segment_radius).into_any_element(), toolbar_bounds.clone(), viewport_w, band));
    }
    for (rows, strip) in ext_zones.into_iter().zip(EXT_TOOLBAR_STRIPS) {
        if rows.is_empty() {
            continue;
        }
        let mut row = div().flex_none().h_full().flex().items_center();
        for b in rows {
            row = row.child(b);
        }
        items.insert(
            strip.to_owned(),
            capsule(row.id(format!("chrome-{strip}")).opacity(capsules_fade)).into_any_element(),
        );
    }

    // Resolve the declaration/control-plane order only after every stock,
    // extension and custom item exists: omitted or hidden entries simply have
    // no presenter, while Settings remains protected at the trailing end.
    let present_items: Vec<String> = items.keys().cloned().collect();
    let mut order = resolved_order(
        toolbar_declaration.as_deref(),
        order_override.as_deref(),
        &mods,
        &present_items,
        &control_custom,
    );
    let settings_item = if order.last().is_some_and(|id| id == "settings") {
        order.pop();
        items.remove("settings")
    } else {
        None
    };
    let centered = centered_ids(
        toolbar_declaration.as_deref(),
        control_centered.as_deref(),
        &present_items,
    );
    let (leading_order, center_order, trailing_order) = split_centered_order(&order, &centered);

    let mut place = |ids: &[String]| -> Vec<AnyElement> {
        let mut out = Vec::new();
        let mut previous_capsule = None;
        for id in ids {
            match id.as_str() {
                host_model::FLEXIBLE => {
                    out.push(div().flex_1().min_w(px(0.)).into_any_element());
                    previous_capsule = None;
                }
                host_model::SPACE => {
                    out.push(div().flex_none().w(px(m.gap)).into_any_element());
                    previous_capsule = None;
                }
                _ => {
                    let Some(item) = items.remove(id) else {
                        continue;
                    };
                    let capsule_item = id == "tools"
                        || id == "add"
                        || id.starts_with("extToolbar")
                        || declaration_item(toolbar_declaration.as_deref(), id)
                            .is_some_and(|item| matches!(text(item, "kind"), Some("menu" | "group" | "segmented")));
                    if previous_capsule.is_some_and(|before: bool| before || capsule_item) {
                        out.push(div().flex_none().w(px(m.gap)).into_any_element());
                    }
                    out.push(measured(
                        id,
                        item,
                        toolbar_bounds.clone(),
                        viewport_w,
                        band,
                    ));
                    previous_capsule = Some(capsule_item);
                }
            }
        }
        out
    };

    let mut bar = div()
        .absolute()
        .top_0()
        .left_0()
        .w_full()
        .h(px(band))
        .flex()
        .items_center()
        .pr(px(CAPTION * 3.))
        // Empty bar space drags the window (and double-click maximises) —
        // HTCAPTION from the control area.
        .window_control_area(WindowControlArea::Drag);
    if center_order.is_empty() {
        let mut row_order = leading_order;
        row_order.extend(trailing_order);
        bar = bar.child(
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .flex()
                .items_center()
                .opacity(toolbar_ink)
                .children(place(&row_order)),
        );
    } else {
        bar = bar
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .opacity(toolbar_ink)
                    .children(place(&leading_order)),
            )
            .child(
                div()
                    .flex_shrink_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .opacity(toolbar_ink)
                    .children(place(&center_order)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .justify_end()
                    .opacity(toolbar_ink)
                    .children(place(&trailing_order)),
            );
    }

    if let Some(settings) = settings_item {
        bar = bar.child(measured(
            "settings",
            settings,
            toolbar_bounds.clone(),
            viewport_w,
            band,
        ));
    }
    bar
    .when(draw_caption, |d| {
        d.child(caption_controls(zoomed, toolbar_ink, band, t, w))
    })
    // The Alt/F10 menubar row overlays the title area while armed.
    // (Read first: a borrow inside `when` lives through its closure,
    // and `menubar_titles` takes `borrow_mut` to clear the anchors.)
    .when(menubar_armed, |d| {
        d.child(menubar_titles(host, t, kit, control, band))
    })
    .into_any_element()
}

/// The Alt/F10 menubar: the app's menu titles drawn over the toolbar's
/// title area. Each title records its painted anchor (for Alt+letter opens
/// and for switching menus while one is up) and opens its menu on the
/// pop-up surface — the Win32 menubar stand-in.
fn menubar_titles(
    host: &Rc<RefCell<Host>>,
    t: &pm_design::Tokens,
    kit: &Kit,
    control: f32,
    band: f32,
) -> Div {
    let (m, c) = (t.metrics, &t.colors);
    let titles: Vec<String> = host
        .borrow()
        .menubar_titles()
        .into_iter()
        .map(|(title, _)| title.to_string())
        .collect();
    // Anchors repopulate during this frame's prepaint.
    host.borrow_mut().menubar_anchors.borrow_mut().clear();
    let mut row = div()
        .occlude()
        .absolute()
        .top_0()
        .left_0()
        .h(px(band))
        .pl(px(m.inset))
        .flex()
        .items_center()
        .bg(rgb(c.window));
    for title in titles {
        // The zero-size canvas prepaints at the cell's origin, recording the
        // menu's anchor (cell left edge, band bottom) in window points.
        let anchor_host = host.clone();
        let anchor_title = title.clone();
        let mut cell = div()
            .id(format!("menubar-{title}"))
            .relative()
            .flex_none()
            .h(px(control))
            .px(px(10.))
            .flex()
            .items_center()
            .rounded(px(m.control_radius))
            .text_size(px(t.typography.title))
            .text_color(rgb(c.text))
            .child(
                canvas(
                    move |bounds, _w, _cx| {
                        anchor_host
                            .borrow_mut()
                            .menubar_anchors
                            .borrow_mut()
                            .push((
                                anchor_title,
                                f32::from(bounds.origin.x),
                                f32::from(bounds.origin.y) + control,
                            ));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .left_0()
                .top_0(),
            )
            .child(title.clone());
        let open = |h: &Rc<RefCell<Host>>, name: &str, px_x: f32, px_y: f32| {
            let h = h.borrow();
            let at = h
                .menubar_anchors
                .borrow()
                .iter()
                .find(|(t, _, _)| t == name)
                .map(|(_, x, y)| (*x, *y))
                .unwrap_or((px_x, px_y));
            h.open_menu_title(name, at);
        };
        let (h1, h2) = (host.clone(), host.clone());
        let (n1, n2) = (title.clone(), title.clone());
        cell = cell
            .on_click(move |e: &ClickEvent, w, _cx| {
                open(&h1, &n1, f32::from(e.position().x), f32::from(e.position().y));
                w.refresh();
            })
            .on_mouse_move(move |e: &MouseMoveEvent, w, _cx| {
                // While a menubar menu is up, hovering a title switches to
                // it (menu-bar tracking).
                if !crate::win::popup::showing() {
                    return;
                }
                open(&h2, &n2, f32::from(e.position.x), f32::from(e.position.y));
                w.refresh();
            });
        row = row.child(kit.wash(
            cell,
            kit::key(&format!("menubar-{title}")),
            m.control_radius,
        ));
    }
    row
}

fn tab_ink(t: &pm_design::Tokens) -> u32 {
    pm_design::tab::ink(if t.colors.text == 0xffffff {
        pm_design::Scheme::Dark
    } else {
        pm_design::Scheme::Light
    })
}

/// The tab strip of `pages`: cells of the Mac spec — `TAB_PAD` padding,
/// `TAB_GAP` between cells, `TAB_RADIUS` corners, the close button sliding
/// in on hover as the title fades. Selection sends `showPage:i`, close
/// `closePage:i`; tear-off is pending.
fn tab_strip(
    host: &Rc<RefCell<Host>>,
    pages: &[(String, String)],
    shown: Option<usize>,
    title: &str,
    in_home: bool,
    viewport_w: f32,
    tools: f32,
    kit: &Kit,
    values: &RefCell<std::collections::HashMap<u64, pm_design::motion::Animated<1>>>,
    w: &Window,
) -> AnyElement {
    let t = &kit.t;
    let (m, c) = (t.metrics, &t.colors);
    let ink_color = tab_ink(t);
    let height = m.control;
    // The strip's room: what lies between its leading edge and the centred
    // tools, less the New Project cell, as the Mac's `room` budget.
    let room = (viewport_w / 2.
        - (tools / 2. + TAB_CLEAR as f32)
        - (TAB_LEADING as f32).max(m.inset)
        - height
        - 2. * TAB_GAP as f32)
        .max(TAB_MIN as f32)
        .floor();
    let n = pages.len().max(1) as f32;
    let width = ((room - TAB_GAP as f32 * (n - 1.)) / n).clamp(TAB_MIN as f32, TAB_MAX as f32);

    // A lone window is one tab: its project (or a page, as a cell).
    let cells: Vec<(String, String)> = if pages.is_empty() && !title.is_empty() {
        vec![("project".into(), title.to_string())]
    } else {
        pages.to_vec()
    };
    let mut strip = div().flex_none().flex().items_center().gap(px(TAB_GAP as f32));
    for (i, (id, title)) in cells.iter().enumerate() {
        let selected = !in_home && shown == Some(i);
        let host_select = host.clone();
        let host_close = host.clone();
        let index = i;
        let wash_key = kit::key(&format!("chrome-tab-{id}"));
        let close_key = kit::key(&format!("chrome-tab-close-{id}"));
        let hover = kit.hovered(wash_key);
        // The close button slides in over `0.16 s` (the Mac's slide), the
        // title fading out under it by `TAB_FADE` px; reduce-motion snaps.
        let spring = if t.accessibility.reduce_motion {
            pm_design::motion::Spring::SNAP
        } else {
            pm_design::motion::Spring::settling(0.16)
        };
        let slide = animate(values, close_key, hover, spring);
        let close_x = (1. - slide) * TAB_CLOSE_SLIDE as f32;
        let host_middle = host.clone();
        let mut cell = div()
            .id(format!("chrome-tab-{id}"))
            .flex_none()
            .relative()
            .w(px(width))
            .h(px(height))
            .rounded(px(TAB_RADIUS as f32))
            .when(selected || hover > 0.004, |d| {
                d.bg(kit::ink(
                    ink_color,
                    if selected {
                        pm_design::tab::FILL
                    } else {
                        pm_design::tab::FILL_HOVER
                    },
                ))
            })
            .on_click(move |_: &ClickEvent, _, _| {
                host_select
                    .borrow()
                    .send_command(&format!("showPage:{index}"), vec![]);
            })
            .on_mouse_down(MouseButton::Middle, move |_, _, _| {
                host_middle
                    .borrow()
                    .send_command(&format!("closePage:{index}"), vec![]);
            })
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(TAB_PAD as f32))
                    .right(px(TAB_PAD as f32))
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .child(
                        div()
                            .text_size(px(t.typography.title))
                            .text_color(rgb(if selected { c.text } else { c.secondary }))
                            .whitespace_nowrap()
                            .child(title.clone()),
                    ),
            );
        // The title's end fades out under the close button (the Mac's
        // gradient mask): the title itself never moves. GPUI has no mask,
        // so an overlay in the cell's own fill goes clear to opaque across
        // `TAB_FADE` px before the button's rest edge.
        if slide > 0.004 {
            let rest = width - TAB_CLOSE_PAD as f32 - TAB_CLOSE as f32;
            let (ground, _) = t.ground();
            let fill = if selected {
                pm_design::tab::FILL
            } else {
                pm_design::tab::FILL_HOVER
            };
            let mix = |shift: u32| -> u32 {
                ((ground >> shift & 255) as f32 * (1. - fill)
                    + (ink_color >> shift & 255) as f32 * fill)
                    .round() as u32
            };
            let base = rgb(mix(16) << 16 | mix(8) << 8 | mix(0));
            cell = cell.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(rest - TAB_FADE as f32))
                    .w(px(TAB_FADE as f32))
                    .opacity(slide)
                    .bg(linear_gradient(
                        90.,
                        linear_color_stop(gpui::transparent_black(), 0.),
                        linear_color_stop(base, 1.),
                    )),
            );
            cell = cell.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(rest))
                    .right(px(TAB_PAD as f32))
                    .opacity(slide)
                    .bg(base),
            );
        }
        // The close button, slid in by `slide` and faded in with it.
        if slide > 0.004 {
            cell = cell.child(
                div()
                    .id(format!("chrome-tab-x-{id}"))
                    .absolute()
                    .right(px(TAB_CLOSE_PAD as f32 - close_x))
                    .top(px((height - TAB_CLOSE as f32) / 2.))
                    .size(px(TAB_CLOSE as f32))
                    .opacity(slide)
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(m.control_radius))
                    .hover(move |s| s.bg(kit::ink(ink_color, 0.12)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_: &ClickEvent, _, _| {
                        host_close
                            .borrow()
                            .send_command(&format!("closePage:{index}"), vec![]);
                    })
                    .child(symbol::symbol(
                        "xmark",
                        m.symbol_inline - 2.,
                        Weight::Medium,
                        c.secondary,
                        w,
                    )),
            );
        }
        strip = strip.child(kit.wash(cell, wash_key, TAB_RADIUS as f32).into_any_element());
    }
    // New Project, as the strip's own cell.
    let host_new = host.clone();
    strip = strip.child(
        div()
            .id("chrome-new-tab")
            .flex_none()
            .size(px(height))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(TAB_RADIUS as f32))
            .hover(move |s| s.bg(kit::ink(ink_color, pm_design::tab::FILL_HOVER)))
            .tooltip(kit::tooltip(t, "New Project"))
            .on_click(move |_: &ClickEvent, _, _| {
                host_new.borrow().send_command("newProject", vec![]);
            })
            .child(toolbar_glyph("plus", t, c.secondary, w))
            .into_any_element(),
    );
    strip.into_any_element()
}

/// A caption button: a `window_control_area` hitbox, so the OS performs
/// minimise/maximise/close itself (Snap Layouts included); we draw the
/// glyph and the hover.
pub fn caption_button(
    id: &'static str,
    area: WindowControlArea,
    glyph: AnyElement,
    hover: Rgba,
    t: &pm_design::Tokens,
    label: &'static str,
) -> Stateful<Div> {
    div()
        .id(id)
        .occlude()
        .flex_none()
        .w(px(CAPTION))
        .h_full()
        .window_control_area(area)
        .flex()
        .items_center()
        .justify_center()
        .tooltip(kit::tooltip(t, label))
        .hover(move |s| s.bg(hover))
        .child(glyph)
}

/// The minimise glyph: a 1 px line in the toolbar ink.
pub fn caption_min(color: u32) -> AnyElement {
    div()
        .relative()
        .size(px(10.))
        .child(
            div()
                .absolute()
                .left_0()
                .bottom(px(1.))
                .w_full()
                .h(px(1.))
                .bg(rgb(color)),
        )
        .into_any_element()
}

/// The maximise glyph: a 1 px square; restore is two offset squares.
pub fn caption_max(zoomed: bool, color: u32) -> AnyElement {
    let mut d = div().relative().size(px(10.));
    if zoomed {
        d = d
            .child(
                div()
                    .absolute()
                    .left(px(2.))
                    .top_0()
                    .size(px(7.))
                    .border_1()
                    .border_color(rgb(color)),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top(px(3.))
                    .size(px(7.))
                    .border_1()
                    .border_color(rgb(color)),
            );
    } else {
        d = d.child(
            div()
                .absolute()
                .inset_0()
                .border_1()
                .border_color(rgb(color)),
        );
    }
    d.into_any_element()
}

/// The extension toolbar strips, one per zone (`ext_zone`'s index).
const EXT_TOOLBAR_STRIPS: [&str; 4] = [
    "extToolbarLeading",
    "extToolbarCenter",
    "extToolbar",
    "extToolbarTrailing",
];

/// Where each strip stands in the order: after, or at, its anchor item
/// (`native::Host::order_extension_toolbar`).
const EXT_TOOLBAR_ANCHORS: [(&str, &str, usize); 4] = [
    ("title", "extToolbarLeading", 1),
    ("tools", "extToolbarCenter", 0),
    ("add", "extToolbar", 1),
    ("settings", "extToolbarTrailing", 0),
];

/// An item's zone (`leading`, `center`, `after-add`, `trailing`, or the
/// strip's own id) as an index into [`EXT_TOOLBAR_STRIPS`].
fn ext_zone(zone: &str) -> usize {
    match zone {
        "leading" | "extToolbarLeading" => 0,
        "center" | "extToolbarCenter" => 1,
        "after-add" | "extToolbar" => 2,
        _ => 3,
    }
}

/// An extension item's menu as pop-up rows, submenus included.
fn extension_menu(items: &[host_model::ExtensionMenuItem]) -> Vec<host_model::MenuEntry> {
    items
        .iter()
        .map(|item| {
            if item.separator {
                return host_model::MenuEntry::separator();
            }
            let mut row = if item.submenu.is_empty() {
                host_model::MenuEntry::item(&item.label, item.command.as_deref().unwrap_or(""))
            } else {
                host_model::MenuEntry::submenu(&item.label, extension_menu(&item.submenu))
            };
            row.enabled &= !item.disabled;
            row.checked = item.checked;
            row
        })
        .collect()
}

/// An item's caption from its mod: the label (or `fallback`) with the badge
/// in parentheses; `None` when the mod sets neither (`native::toolbar_caption`).
fn toolbar_caption(
    patch: Option<&host_model::ExtensionToolbarMod>,
    fallback: impl FnOnce() -> String,
) -> Option<String> {
    let patch = patch.filter(|patch| patch.label.is_some() || patch.badge.is_some())?;
    let label = patch.label.clone().unwrap_or_else(fallback);
    Some(match patch.badge.as_deref().filter(|badge| !badge.is_empty()) {
        Some(badge) if label.is_empty() => badge.to_owned(),
        Some(badge) => format!("{label} ({badge})"),
        None => label,
    })
}

/// `TOOLBAR_ORDER` re-sorted by the mods' `order` (an item without one keeps
/// its index), Settings always last (`native::toolbar_order`).
fn toolbar_order(mods: &[host_model::ExtensionToolbarMod]) -> Vec<&'static str> {
    let order = &host_model::TOOLBAR_ORDER;
    let mut positions: Vec<_> = order[..order.len() - 1].iter().enumerate().collect();
    positions.sort_by_key(|(i, id)| {
        mods.iter()
            .find(|patch| patch.target == **id)
            .and_then(|patch| patch.order)
            .unwrap_or(*i as i32)
    });
    positions
        .into_iter()
        .map(|(_, id)| *id)
        .chain(["settings"])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        centered_ids, control_custom_id, declared_menu_entries, declaration_action,
        declaration_enabled, ext_zone, measured, normalized_toolbar_mods, resolved_order,
        split_centered_order, toolbar_caption, toolbar_order, toolbar_paint_rect,
        toolbar_tool_segments,
    };
    use crate::host_model::{self, ExtensionToolbarMod, VECTOR_TOOLS};
    use gpui::{
        Context, InteractiveElement, IntoElement, Modifiers, MouseButton, ParentElement, Render,
        StatefulInteractiveElement, Styled, TestAppContext, Window, WindowControlArea, div, point, px,
    };
    use serde_json::{Value, json};
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeMap, BTreeSet};
    use std::rc::Rc;

    fn mod_with(target: &str) -> ExtensionToolbarMod {
        ExtensionToolbarMod {
            target: target.into(),
            ..Default::default()
        }
    }

    #[::core::prelude::v1::test]
    fn toolbar_mods_merge_reorder_and_spare_settings() {
        let mods = normalized_toolbar_mods(None, &[
            ExtensionToolbarMod {
                target: "SETTINGS".into(),
                hidden: Some(true),
                ..Default::default()
            },
            ExtensionToolbarMod {
                target: "export".into(),
                label: Some("Deliver".into()),
                order: Some(0),
                ..Default::default()
            },
            ExtensionToolbarMod {
                target: "export".into(),
                badge: Some("2".into()),
                ..Default::default()
            },
            ExtensionToolbarMod {
                target: "nowhere".into(),
                hidden: Some(true),
                ..Default::default()
            },
        ]);
        assert_eq!(mods.len(), 1, "settings and unknown targets take no mods");
        assert_eq!(
            toolbar_caption(mods.first(), || "Export".into()).as_deref(),
            Some("Deliver (2)")
        );
        let order = toolbar_order(&mods);
        let at = |id: &str| order.iter().position(|item| *item == id).unwrap();
        assert!(at("export") < at("add"));
        assert_eq!(order.last(), Some(&"settings"));
        assert_eq!(toolbar_order(&[]), host_model::TOOLBAR_ORDER);
        assert_eq!(ext_zone("after-add"), 2);
        assert_eq!(ext_zone("extToolbarLeading"), 0);
    }

    #[::core::prelude::v1::test]
    fn toolbar_declaration_order_override_repeated_spaces_and_centering() {
        let declaration = json!([
            {"id":"title","kind":"builtin:title"},
            {"id":"tools","kind":"builtin:tools","visible":false},
            {"id":"snap","kind":"toggle","label":"Snap","command":"timeline.toggleSnapping","centered":true},
            {"id":"actions","kind":"menu","label":"Actions","items":[{"id":"pen","label":"Pen","command":"toolPen","args":[1]}]}
        ]);
        let declaration_items: Vec<Value> = declaration.as_array().unwrap().clone();
        let present = vec![
            "title".to_owned(),
            "snap".to_owned(),
            "actions".to_owned(),
            "settings".to_owned(),
        ];
        let order = resolved_order(Some(&declaration_items), None, &[], &present, &[]);
        assert_eq!(order, ["title", "snap", "actions", "settings"]);

        let centered = centered_ids(Some(&declaration_items), None, &present);
        assert_eq!(centered, ["snap"]);
        let (leading, center, trailing) = split_centered_order(&order, &centered);
        assert_eq!(leading, ["title"]);
        assert_eq!(center, ["snap"]);
        assert_eq!(trailing, ["actions", "settings"]);

        let requested = vec![
            "actions".to_owned(),
            "space".to_owned(),
            "space".to_owned(),
            "flexibleSpace".to_owned(),
            "settings".to_owned(),
        ];
        let order = resolved_order(
            Some(&declaration_items),
            Some(&requested),
            &[],
            &present,
            &[],
        );
        assert_eq!(
            order,
            [
                "title",
                "actions",
                host_model::SPACE,
                host_model::SPACE,
                host_model::FLEXIBLE,
                "snap",
                "settings",
            ]
        );
        assert_eq!(order.iter().filter(|id| id.as_str() == "settings").count(), 1);
    }

    #[::core::prelude::v1::test]
    fn toolbar_control_custom_zones_and_settings_protection() {
        let mut present: Vec<String> = host_model::TOOLBAR_ORDER
            .iter()
            .filter(|id| !id.starts_with('\0'))
            .map(|id| (*id).to_owned())
            .collect();
        present.push("custom".into());
        let custom = vec![
            json!({"id":"custom","label":"Custom","command":"demo.custom","zone":"after-add","order":0}),
            json!({"type":"space","zone":"after-add","order":1}),
            json!({"id":"settings","label":"Bad","command":"demo.bad"}),
        ];
        let order = resolved_order(None, None, &[], &present, &custom);
        let at = |id: &str| order.iter().position(|item| item == id).unwrap();
        assert!(at("add") < at("custom"));
        assert!(at("custom") < at(host_model::SPACE));
        assert!(at(host_model::SPACE) < at("settings"));
        assert_eq!(order.last().map(String::as_str), Some("settings"));
        assert_eq!(order.iter().filter(|id| id.as_str() == "settings").count(), 1);
        assert!(control_custom_id(&custom[2]).is_none());
    }

    #[::core::prelude::v1::test]
    fn toolbar_declaration_patch_and_tool_segments_are_canonical() {
        let declaration = json!([
            {"id":"tools","kind":"builtin:tools","segments":["pen","shape","pen","bogus","toolText"],"label":"Declared"},
            {"id":"export","kind":"builtin:export","label":"Declared Export","tooltip":"Declared tip"}
        ]);
        let items: Vec<Value> = declaration.as_array().unwrap().clone();
        let mut extension = mod_with("export");
        extension.label = Some("Extension Export".into());
        extension.icon = Some("square.and.arrow.up".into());
        let mut control = mod_with("export");
        control.label = Some("Control Export".into());
        let mods = normalized_toolbar_mods(Some(&items), &[extension, control]);
        let export = mods.iter().find(|patch| patch.target == "export").unwrap();
        assert_eq!(export.label.as_deref(), Some("Control Export"));
        assert_eq!(export.icon.as_deref(), Some("square.and.arrow.up"));
        assert_eq!(export.tooltip.as_deref(), Some("Declared tip"));

        let tools = mods.iter().find(|patch| patch.target == "tools").unwrap();
        assert_eq!(
            tools.segments.as_deref(),
            Some(&["toolPen".to_owned(), "toolShape".to_owned(), "toolText".to_owned()][..])
        );
        let segments = toolbar_tool_segments(false, &mods);
        assert_eq!(
            segments.iter().map(|(command, ..)| *command).collect::<Vec<_>>(),
            ["toolPen", "toolShape", "toolText"]
        );
        assert_eq!(toolbar_tool_segments(true, &mods), VECTOR_TOOLS.to_vec());
    }

    #[::core::prelude::v1::test]
    fn toolbar_declared_menu_args_state_and_protection() {
        let parent = json!({
            "id":"actions",
            "kind":"menu",
            "label":"Actions",
            "items":[
                {"id":"run","label":"Run","command":"demo.run","args":[1,{"x":2}],"selectedWhen":"demo.checked"},
                {"id":"off","label":"Off","command":"demo.off","enabledWhen":"demo.offEnabled"},
                {"id":"protected","label":"Protected","command":"settings","args":[1]}
            ]
        });
        let disabled = BTreeSet::from(["demo.offEnabled".to_owned()]);
        let checked = BTreeSet::from(["demo.checked".to_owned()]);
        let entries = declared_menu_entries(&parent, true, &disabled, "toolSelect", &checked);
        assert_eq!(entries.len(), 2, "protected child commands are omitted");
        assert_eq!(entries[0].command, "demo.run");
        assert_eq!(entries[0].args, json!([1,{"x":2}]).as_array().unwrap().clone());
        assert!(entries[0].enabled);
        assert!(entries[0].checked);
        assert_eq!(entries[1].command, "demo.off");
        assert!(!entries[1].enabled);

        let disabled_parent = BTreeSet::from(["parent.enabledWhen".to_owned()]);
        let mut gated_parent = parent.clone();
        gated_parent["enabledWhen"] = json!("parent.enabledWhen");
        let entries = declared_menu_entries(&gated_parent, declaration_enabled(&gated_parent, &disabled_parent), &disabled_parent, "toolSelect", &checked);
        assert!(entries.iter().all(|entry| !entry.enabled));
        assert!(declaration_action(&json!({"command":"settings"})).is_none());
    }

    #[::core::prelude::v1::test]
    fn toolbar_paint_rect_rejects_zero_offscreen_caption_and_band_overlap() {
        assert!(toolbar_paint_rect(10., 2., 30., 20., 500., 52.).is_some());
        assert!(toolbar_paint_rect(10., 2., 0., 20., 500., 52.).is_none());
        assert!(toolbar_paint_rect(-2., 2., 30., 20., 500., 52.).is_none());
        assert!(toolbar_paint_rect(350., 2., 30., 20., 500., 52.).is_none());
        assert!(toolbar_paint_rect(10., 40., 30., 20., 500., 52.).is_none());
    }

    struct MeasuredFixture {
        bounds: Rc<RefCell<BTreeMap<String, crate::layout::Rect>>>,
        clipped: bool,
        visible: bool,
    }

    impl Render for MeasuredFixture {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.bounds.borrow_mut().clear();
            let mut root = div().size_full();
            if self.visible {
                let item = div().flex_none().w(px(20.)).h(px(20.)).into_any_element();
                let measured = measured("item", item, self.bounds.clone(), 500., 52.);
                let element = if self.clipped {
                    div()
                        .w(px(10.))
                        .h(px(20.))
                        .overflow_hidden()
                        .child(measured)
                        .into_any_element()
                } else {
                    measured
                };
                root = root.child(element);
            }
            root
        }
    }

    #[gpui::test]
    fn toolbar_measured_bounds_use_prepaint_clip_and_drop_stale_entries(cx: &mut TestAppContext) {
        let bounds = Rc::new(RefCell::new(BTreeMap::new()));
        let (view, cx) = cx.add_window_view(|_, _| MeasuredFixture {
            bounds: bounds.clone(),
            clipped: false,
            visible: true,
        });
        cx.run_until_parked();
        let rect = bounds.borrow().get("item").copied();
        assert!(rect.is_some_and(|rect| rect.w >= 19. && rect.h >= 19.));

        view.update(cx, |view, cx| {
            view.clipped = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(!bounds.borrow().contains_key("item"));

        view.update(cx, |view, cx| {
            view.clipped = false;
            view.visible = false;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(bounds.borrow().is_empty());
    }

    struct HitFixture {
        background: Rc<Cell<usize>>,
        clicks: Rc<Cell<usize>>,
    }

    impl Render for HitFixture {
        fn render(&mut self, w: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let background = self.background.clone();
            let clicks = self.clicks.clone();
            let item = div()
                .id("test-item")
                .size(px(30.))
                .on_click(move |_, _, _| clicks.set(clicks.get() + 1))
                .into_any_element();
            let t = pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default());
            div()
                .w(px(500.))
                .h(px(52.))
                .flex()
                .window_control_area(WindowControlArea::Drag)
                .on_mouse_down(MouseButton::Left, move |_, _, _| {
                    background.set(background.get() + 1)
                })
                .child(measured("item", item, Rc::default(), 500., 52.))
                .child(super::caption_controls(false, 1., 52., &t, w))
        }
    }

    #[gpui::test]
    fn toolbar_drag_only_reaches_empty_space(cx: &mut TestAppContext) {
        let background = Rc::new(Cell::new(0));
        let clicks = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view(|_, _| HitFixture {
            background: background.clone(),
            clicks: clicks.clone(),
        });
        cx.run_until_parked();

        cx.simulate_click(point(px(15.), px(15.)), Modifiers::default());
        cx.run_until_parked();
        cx.simulate_click(point(px(475.), px(25.)), Modifiers::default());
        cx.run_until_parked();
        assert_eq!(clicks.get(), 1);
        assert_eq!(background.get(), 0);

        cx.simulate_click(point(px(250.), px(25.)), Modifiers::default());
        cx.run_until_parked();
        assert_eq!(background.get(), 1);
    }
}
