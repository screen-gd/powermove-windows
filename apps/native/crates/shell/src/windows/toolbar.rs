//! The window's GPUI chrome on Windows: the Mac toolbar band drawn as
//! elements — Home and the project title or tab strip at the left, the
//! tool and Add capsules centred, tasks/Agent/Export/Panels/Settings at
//! the right, then the Win32 caption buttons. The band's empty space and
//! the caption buttons are `window_control_area` hitboxes, so window
//! dragging, double-click maximise and Snap Layouts are the OS's own.
use gpui::{prelude::*, *};
use std::cell::RefCell;
use std::rc::Rc;

use crate::host_model::{
    self, ADD, ADD_3D, SEGMENT_MENU_INDICATOR, SHAPE_SEGMENT, SHAPES, TAB_CLEAR, TAB_CLOSE,
    TAB_CLOSE_PAD, TAB_CLOSE_SLIDE, TAB_DOT_GAP, TAB_FADE, TAB_GAP, TAB_LEADING, TAB_MAX,
    TAB_MIN, TAB_PAD, TAB_RADIUS, TOOL_SEGMENT, TOOLS, VECTOR_TOOLS,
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

/// The toolbar band: `m.toolbar` tall, over the transparent title bar.
pub fn chrome(
    host: &Rc<RefCell<Host>>,
    tool: &str,
    viewport_w: f32,
    in_home: bool,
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
    let ext_mods = h.ext_toolbar_mods.borrow().clone();
    drop(h);

    // Extension toolbar mods can hide a built-in item; badge/label patches
    // apply where the Mac item id maps to a Windows piece.
    let hidden = |target: &str| {
        ext_mods
            .iter()
            .any(|md| md.target == target && md.hidden == Some(true))
    };
    let hide_tools = hidden("tools");
    let hide_add = hidden("add");
    let hide_task = hidden("tasks");
    let hide_agent = hidden("agent");
    let hide_export = hidden("export");
    let hide_panels = hidden("panelLibrary");
    // Tooltip/label/badge mods on the mapped pieces (`order`/`icon` have no
    // Windows analogue yet — the strip isn't user-reorderable and extension
    // icons aren't rasterised).
    let mod_tip = |target: &str, fallback: &str| -> String {
        ext_mods
            .iter()
            .find(|md| md.target == target)
            .and_then(|md| md.tooltip.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback.to_string())
    };
    let export_mod = ext_mods.iter().find(|md| md.target == "export");
    let export_label_mod = export_mod.and_then(|md| {
        let base = md.label.clone().unwrap_or_default();
        match &md.badge {
            Some(b) if !b.is_empty() => Some(format!("{base} ({b})")),
            _ if !base.is_empty() => Some(base),
            _ => md.badge.clone().filter(|b| !b.is_empty()),
        }
    });
    let export_tip = mod_tip("export", "Export");
    let panels_tip = mod_tip("panelLibrary", "Panels");
    let settings_tip = mod_tip("settings", "Settings");

    let band = m.toolbar;
    let control = m.control;
    let send = |host: &Rc<RefCell<Host>>, name: &'static str| {
        let host = host.clone();
        move |_: &ClickEvent, _: &mut Window, _: &mut App| {
            host.borrow().send_command(name, vec![]);
        }
    };

    // A quiet toolbar button: a glyph in a `control`-squared cell with the
    // spring hover wash every Mac toolbar item has.
    let glyph_button = |id: &str,
                        icon: &str,
                        label: &str,
                        host: &Rc<RefCell<Host>>,
                        command: &'static str|
     -> Stateful<Div> {
        let tip = label.to_owned();
        let button = div()
            .id(id.to_string())
            .flex_none()
            .size(px(control))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(m.control_radius))
            .tooltip(kit::tooltip(t, tip))
            .on_click(send(host, command))
            .child(toolbar_glyph(icon, t, c.secondary, w));
        kit.wash(button, kit::key(&format!("chrome-{id}")), m.control_radius)
    };

    // --- Left: Home, then the project title or the tab strip -------------
    let mut left = div().flex_none().flex().items_center().pl(px(m.inset));
    left = left.child(
        kit.wash(
            div()
                .id("chrome-home")
                .flex_none()
                .size(px(control))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(TAB_RADIUS as f32))
                .tooltip(kit::tooltip(t, "Projects"))
                .when(in_home, |d| d.bg(kit::ink(tab_ink(t), pm_design::tab::FILL)))
                .on_click(send(host, "home"))
                .child(toolbar_glyph(
                    "house",
                    t,
                    if in_home { c.text } else { c.secondary },
                    w,
                )),
            kit::key("chrome-home"),
            TAB_RADIUS as f32,
        ),
    );
    left = left.child(div().w(px(TAB_GAP as f32)));
    if crate::tabs_mode() || grouped {
        left = left.child(tab_strip(host, &pages.0, pages.1, &title, in_home, viewport_w, kit, values, w));
    } else if !in_home && !title.is_empty() {
        // The project cell: title over the state line, then the menu's
        // chevron; the click opens the project menu.
        let menu_host = host.clone();
        let cell = div()
            .id("chrome-title")
            .flex_none()
            .flex()
            .items_center()
            .gap(px(TAB_PAD as f32 * 0.5))
            .h(px(control))
            .px(px(TAB_PAD as f32))
            .rounded(px(TAB_RADIUS as f32))
            .on_click(move |e: &ClickEvent, _, _| {
                let host = menu_host.borrow();
                let (current, _) = host.document_title();
                let entries = host_model::project_menu_entries(&current, &[]);
                host.context_menu(&entries, f32::from(e.position().x), f32::from(e.position().y));
            })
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
    let vector = VECTOR_TOOLS.iter().any(|(cmd, ..)| *cmd == tool);
    let segments: &[(&str, &str, &str)] = if vector { &VECTOR_TOOLS } else { &TOOLS };
    let mut tools = div().flex_none().flex().items_center().h_full();
    for (i, (command, icon, label)) in segments.iter().enumerate() {
        let selected = *command == tool;
        let menu = i == SHAPE_SEGMENT as usize && !vector;
        // The shape segment shows the chosen variant's glyph.
        let icon = if menu {
            SHAPES
                .iter()
                .find(|(variant, ..)| *variant == host.borrow().shape_variant.borrow().as_str())
                .map(|(.., glyph)| glyph)
                .unwrap_or(icon)
        } else {
            icon
        };
        let width = TOOL_SEGMENT as f32 + if menu { SEGMENT_MENU_INDICATOR as f32 } else { 0. };
        let host_for_tool = host.clone();
        let host_for_menu = host.clone();
        let command: &'static str = command;
        let mut seg = div()
            .id(format!("chrome-tool-{command}"))
            .flex_none()
            .relative()
            .w(px(width))
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .tooltip(kit::tooltip(t, crate::win::popup::windows_label(label)))
            .on_click(move |_: &ClickEvent, _, _| {
                host_for_tool.borrow().send_command(command, vec![]);
            })
            .child(toolbar_glyph(
                icon,
                t,
                if selected { c.text } else { c.secondary },
                w,
            ));
        if menu {
            // The shape variant menu's indicator, at the segment's edge.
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
                    .on_click(move |e: &ClickEvent, _, _| {
                        let entries: Vec<host_model::MenuEntry> = SHAPES
                            .iter()
                            .map(|(variant, label, _)| {
                                host_model::MenuEntry::item(*label, format!("shape:{variant}"))
                            })
                            .collect();
                        host_for_menu.borrow().context_menu(
                            &entries,
                            f32::from(e.position().x),
                            f32::from(e.position().y),
                        );
                    })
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
    let add = capsule(
        div()
            .id("chrome-add")
            .flex_none()
            .h_full()
            .w(px(TOOL_SEGMENT as f32 + SEGMENT_MENU_INDICATOR as f32))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(2.))
            .tooltip(kit::tooltip(t, "Add Layer or Media"))
            .on_click(move |e: &ClickEvent, _, _| {
                let mut entries: Vec<host_model::MenuEntry> = ADD
                    .iter()
                    .chain(ADD_3D.iter())
                    .map(|(command, label)| {
                        if command.is_empty() {
                            host_model::MenuEntry::separator()
                        } else {
                            host_model::MenuEntry::item(*label, *command)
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
                    entries.push(host_model::MenuEntry::item(&entry.label, &entry.command));
                }
                add_host.borrow().context_menu(
                    &entries,
                    f32::from(e.position().x),
                    f32::from(e.position().y),
                );
            })
            .child(toolbar_glyph("plus", t, c.secondary, w))
            .child(symbol::symbol(
                "chevron.down",
                m.symbol_inline - 4.,
                Weight::Medium,
                c.muted,
                w,
            ))
            .opacity(capsules_fade),
    );

    // --- Right: tasks, Agent, Export, Panels, Settings, caption buttons --
    let mut right = div().flex_1().flex().items_center().justify_end();
    if !hide_task && task.as_ref().filter(|task| !task.title.is_empty()).is_some() {
        let task = task.as_ref().unwrap();
        let label = format!("{} {}", task.title, task.pill()).trim().to_string();
        right = right.child(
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
                .tooltip(kit::tooltip(t, task.spoken()))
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
                ),
        );
    }
    if !hide_agent && crate::agent_launcher::show_agent_button(agent_ctx.0, agent_ctx.1) {
        let agent_button = div()
            .id("chrome-agent")
            .flex_none()
            .size(px(control))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(m.control_radius))
            .tooltip(kit::tooltip(t, agent.tooltip()))
            .on_click(send(host, "agent"))
            .child(toolbar_glyph(
                "sparkles",
                t,
                if agent.attention || agent.working {
                    c.accent
                } else {
                    c.secondary
                },
                w,
            ));
        right = right.child(
            kit.wash(agent_button, kit::key("chrome-agent"), m.control_radius)
                .into_any_element(),
        );
    }
    if !hide_export {
        // The bar's one prominent item: accent-tinted, titled, with a
        // progress state while an export runs.
        let (label, exporting) = match &export {
            Some(a) => (a.title(), true),
            None => (export_label_mod.clone().unwrap_or_else(|| "Export".into()), false),
        };
        right = right.child(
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
                        .unwrap_or_else(|| export_tip.clone()),
                ))
                .on_click(send(host, "export"))
                .child(if exporting {
                    div()
                        .flex_none()
                        .size(px(m.symbol_toolbar))
                        .rounded_full()
                        .border_2()
                        .border_color(rgb(c.selected_text))
                        .into_any_element()
                } else {
                    toolbar_glyph("square.and.arrow.up", t, c.selected_text, w)
                })
                .child(
                    div()
                        .text_size(px(t.typography.title))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(c.selected_text))
                        .child(label),
                ),
        );
    }
    if !hide_panels {
        right = right.child(glyph_button(
            "panels",
            "square.grid.2x2",
            &panels_tip,
            host,
            "panelLibrary",
        ));
    }
    right = right.child(glyph_button(
        "settings",
        "gearshape",
        &settings_tip,
        host,
        "settings",
    ));

    // The caption buttons share the band's ink; Close's hover is red.
    right = right.child(caption_button(
        "chrome-min",
        WindowControlArea::Min,
        caption_min(c.secondary),
        kit::ink(c.text, tr.hover),
        t,
        "Minimize",
    ));
    right = right.child(caption_button(
        "chrome-max",
        WindowControlArea::Max,
        caption_max(zoomed, c.secondary),
        kit::ink(c.text, tr.hover),
        t,
        if zoomed { "Restore" } else { "Maximize" },
    ));
    right = right.child(caption_button(
        "chrome-close",
        WindowControlArea::Close,
        symbol::symbol("xmark", 10., Weight::Regular, c.secondary, w),
        rgb(CLOSE_HOVER).into(),
        t,
        "Close",
    ));

    // Extension toolbar items anchor to the Mac's four zones: leading,
    // center, after-add and trailing. Click runs the item's command, or
    // opens its submenu when it contributes one.
    let mut ext_sorted = ext_items;
    ext_sorted.sort_by_key(|e| e.order);
    let mut ext_zones: [Vec<AnyElement>; 4] = [vec![], vec![], vec![], vec![]];
    for entry in &ext_sorted {
        let label = match &entry.badge {
            Some(b) if !b.is_empty() => format!("{} ({})", entry.label, b),
            _ => entry.label.clone(),
        };
        let tip = if entry.tooltip.is_empty() {
            entry.label.clone()
        } else {
            entry.tooltip.clone()
        };
        let mut button = div()
            .id(format!("chrome-ext-{}", entry.id))
            .flex_none()
            .h_full()
            .px(px(TAB_PAD as f32))
            .flex()
            .items_center()
            .rounded(px(m.segment_radius))
            .tooltip(kit::tooltip(t, tip))
            .child(
                div()
                    .text_size(px(t.typography.label))
                    .text_color(rgb(if entry.active { c.accent } else { c.text }))
                    .child(label),
            );
        if !entry.disabled {
            let menu: Vec<host_model::MenuEntry> = entry
                .menu
                .iter()
                .map(|mi| {
                    if mi.separator {
                        host_model::MenuEntry::separator()
                    } else {
                        let mut row = host_model::MenuEntry::item(
                            &mi.label,
                            mi.command.as_deref().unwrap_or(""),
                        );
                        row.enabled = !mi.disabled;
                        row.checked = mi.checked;
                        row
                    }
                })
                .collect();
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
        let z = match entry.zone.as_str() {
            "extToolbarLeading" => 0,
            "extToolbarCenter" => 1,
            "extToolbar" => 2,
            _ => 3,
        };
        ext_zones[z].push(button.into_any_element());
    }
    let ext_capsule = |rows: Vec<AnyElement>, id: &str| -> Option<AnyElement> {
        if rows.is_empty() {
            return None;
        }
        let mut row = div().flex_none().h_full().flex().items_center();
        for b in rows {
            row = row.child(b);
        }
        Some(capsule(row.id(id.to_string()).opacity(capsules_fade)).into_any_element())
    };
    let ext_leading = ext_capsule(std::mem::take(&mut ext_zones[0]), "chrome-ext-leading");
    let ext_center = ext_capsule(std::mem::take(&mut ext_zones[1]), "chrome-ext-center");
    let ext_after_add = ext_capsule(std::mem::take(&mut ext_zones[2]), "chrome-ext-add");
    let ext_trailing = ext_capsule(std::mem::take(&mut ext_zones[3]), "chrome-ext-trailing");

    div()
        .absolute()
        .top_0()
        .left_0()
        .w_full()
        .h(px(band))
        .flex()
        .items_center()
        // Empty bar space drags the window (and double-click maximises) —
        // HTCAPTION from the control area.
        .window_control_area(WindowControlArea::Drag)
        .child(left)
        .child(div().flex_1())
        .when_some(ext_leading, |d, el| {
            d.child(el).child(div().w(px(m.gap)))
        })
        .when(!hide_tools, |d| {
            d.child(tools_capsule).child(div().w(px(m.gap)))
        })
        .when(!hide_add, |d| d.child(add))
        .when_some(ext_after_add, |d, el| {
            d.child(div().w(px(m.gap))).child(el)
        })
        .child(div().flex_1())
        .when_some(ext_center, |d, el| d.child(el).child(div().flex_1()))
        .when_some(ext_trailing, |d, el| {
            d.child(el).child(div().w(px(m.gap)))
        })
        .child(right)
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
    let tools = TOOL_SEGMENT as f32 * TOOLS.len() as f32 + SEGMENT_MENU_INDICATOR as f32;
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
