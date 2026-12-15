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
    let mods = toolbar_mods(&h.toolbar_mods());
    let hide_extension_items = h.hide_extension_items.get();
    let control_styles = h.control_styles.clone();
    let open_panels = h.open_panels.clone();
    let timeline_tool = h.timeline_tool.borrow().clone();
    let toolbar_declaration = h.toolbar_declaration.borrow().clone();
    let order_override = h.control_toolbar_order.clone();
    let toolbar_ink = h.toolbar_ink.get() as f32;
    drop(h);

    // Extension toolbar mods patch the built-in items by their Mac ids, as
    // `native::Host::apply_toolbar_appearance` does: hide, caption (label
    // and badge), tooltip, icon and order. Settings is never patched.
    let patch = |target: &str| mods.iter().find(|p| p.target == target);
    let style_hidden = |target: &str| {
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

    let band = m.toolbar;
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
            .on_click(send(host, command))
            .child(toolbar_glyph(&mod_icon(target, glyph), t, c.secondary, w))
            .when_some(shown, |d, text| d.child(caption_text(text, c.secondary)));
        kit.wash(button, kit::key(&format!("chrome-{id}")), m.control_radius)
    };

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
                .on_click(send(host, "home"))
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
    let segments: Vec<(&str, &str, &str)> = if vector {
        VECTOR_TOOLS.to_vec()
    } else if let Some(wanted) = mods
        .iter()
        .find(|patch| patch.target == "tools")
        .and_then(|patch| patch.segments.as_ref())
    {
        let mut chosen: Vec<(&str, &str, &str)> = Vec::new();
        for command in wanted {
            if let Some(tool) = TOOLS.iter().find(|(c, ..)| c == command).copied()
                && !chosen.iter().any(|(c, ..)| *c == tool.0)
            {
                chosen.push(tool);
            }
        }
        if chosen.is_empty() { TOOLS[..STOCK_TOOLS].to_vec() } else { chosen }
    } else {
        TOOLS[..STOCK_TOOLS].to_vec()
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
            .on_click(move |_: &ClickEvent, _, _| {
                host_for_tool.borrow().send_command(command, vec![]);
            })
            .child(toolbar_glyph(&icon, t, ink, w))
            .when_some(tool_caption, |d, text| d.child(caption_text(text, ink)));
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
    let mut items: std::collections::HashMap<&str, AnyElement> = Default::default();
    if !hidden("title") {
        items.insert("title", left.into_any_element());
    }
    if !hidden("tools") {
        items.insert("tools", tools_capsule.into_any_element());
    }
    if !hidden("add") {
        items.insert("add", add.into_any_element());
    }
    if !hidden("tasks")
        && let Some(task) = task.as_ref().filter(|task| !task.title.is_empty())
    {
        let label = caption("tasks", &format!("{} {}", task.title, task.pill()))
            .unwrap_or_else(|| format!("{} {}", task.title, task.pill()))
            .trim()
            .to_string();
        items.insert(
            "tasks",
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
            .on_click(send(host, "agent"))
            .child(toolbar_glyph(&mod_icon("agent", "sparkles"), t, ink, w))
            .when_some(agent_caption, |d, text| d.child(caption_text(text, ink)));
        items.insert(
            "agent",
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
            "export",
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
            "panelLibrary",
            glyph_button("panels", "panelLibrary", "square.grid.2x2", "Panels", host, "panelLibrary")
                .into_any_element(),
        );
    }
    // Settings takes no mods (`toolbar_mods` drops them), as on the Mac.
    items.insert(
        "settings",
        glyph_button("settings", "settings", "gearshape", "Settings", host, "settings")
            .into_any_element(),
    );

    // Extension toolbar items fill the Mac's four zones: leading, center,
    // after-add and trailing. Click runs the item's command, or opens its
    // menu when it contributes one.
    let mut ext_sorted = ext_items;
    ext_sorted.sort_by_key(|e| e.order);
    let mut ext_zones: [Vec<AnyElement>; 4] = [vec![], vec![], vec![], vec![]];
    for entry in &ext_sorted {
        if hide_extension_items {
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
        ext_zones[ext_zone(&entry.zone)].push(kit.wash(button, key, m.segment_radius).into_any_element());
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
            strip,
            capsule(row.id(format!("chrome-{strip}")).opacity(capsules_fade)).into_any_element(),
        );
    }

    // A toolbar v4 declaration replaces the stock order, as on the Mac:
    // omitted built-ins are absent and Settings remains reachable. Without
    // one, mods or the control plane order the stock band.
    let mut order: Vec<String> = if let Some(declaration) = toolbar_declaration.as_deref() {
        let mut out: Vec<String> = declaration
            .iter()
            .filter(|item| item["visible"] != false)
            .filter_map(|item| {
                let id = match item["kind"].as_str() {
                    Some("space") => host_model::SPACE,
                    Some("flexibleSpace") => host_model::FLEXIBLE,
                    _ => item["id"].as_str().unwrap_or_default(),
                };
                (!id.is_empty() && id != "settings").then(|| id.to_owned())
            })
            .collect();
        out.push("settings".into());
        out
    } else {
        match order_override.as_deref() {
        None => toolbar_order(&mods)
            .into_iter()
            .map(str::to_owned)
            .collect(),
        Some(requested) => {
            let mut out: Vec<String> = Vec::new();
            for raw in requested {
                match raw.as_str() {
                    "space" | host_model::SPACE => out.push(host_model::SPACE.to_owned()),
                    "flexibleSpace" | "flexible" | host_model::FLEXIBLE => {
                        out.push(host_model::FLEXIBLE.to_owned())
                    }
                    id if !id.eq_ignore_ascii_case("toolbar.settings") => {
                        let id = if id.eq_ignore_ascii_case("settings") { "settings" } else { id };
                        if items.contains_key(id) && !out.iter().any(|existing| existing == id) {
                            out.push(id.to_owned());
                        }
                    }
                    _ => {}
                }
            }
            let mut remaining: Vec<String> = host_model::TOOLBAR_ORDER
                .iter()
                .filter(|id| !id.starts_with('\0') && **id != "settings")
                .filter(|id| items.contains_key(*id) && !out.iter().any(|existing| existing.as_str() == **id))
                .map(|id| (*id).to_owned())
                .collect();
            if let Some(title) = remaining.iter().position(|id| id == "title") {
                out.insert(0, remaining.remove(title));
            }
            if let Some(settings_pos) = out.iter().position(|id| id == "settings") {
                for (offset, id) in remaining.into_iter().enumerate() {
                    out.insert(settings_pos + offset, id);
                }
            } else {
                out.extend(remaining);
                if items.contains_key("settings") && !out.iter().any(|id| id == "settings") {
                    out.push("settings".to_owned());
                }
            }
            out
        }
        }
    };
    for (anchor, strip, offset) in EXT_TOOLBAR_ANCHORS {
        if items.contains_key(strip)
            && !order.iter().any(|id| id == strip)
            && let Some(index) = order.iter().position(|id| id == anchor)
        {
            order.insert(index + offset, strip.to_owned());
        }
    }
    let mut bar = div()
        .absolute()
        .top_0()
        .left_0()
        .w_full()
        .h(px(band))
        .flex()
        .items_center()
        // Empty bar space drags the window (and double-click maximises) —
        // HTCAPTION from the control area.
        .window_control_area(WindowControlArea::Drag);
    let mut previous_capsule = None;
    for id in order {
        match id.as_str() {
            host_model::FLEXIBLE => {
                bar = bar.child(div().flex_1());
                previous_capsule = None;
            }
            host_model::SPACE => {
                bar = bar.child(div().flex_none().w(px(m.gap)));
                previous_capsule = None;
            }
            _ => {
                let Some(item) = items.remove(id.as_str()) else {
                    continue;
                };
                let capsule = id == "tools" || id == "add" || id.starts_with("extToolbar");
                if previous_capsule.is_some_and(|before: bool| before || capsule) {
                    bar = bar.child(div().flex_none().w(px(m.gap)));
                }
                bar = bar.child(item);
                previous_capsule = Some(capsule);
            }
        }
    }

    // The caption buttons share the band's ink; Close's hover is red.
    let bar = bar.opacity(toolbar_ink);
    bar.child(caption_button(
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
    let tools = TOOL_SEGMENT as f32 * STOCK_TOOLS as f32 + SEGMENT_MENU_INDICATOR as f32;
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

/// The mods merged per target, later patches winning field by field.
/// Settings and targets that are not toolbar items take none
/// (`native::toolbar_mods`).
fn toolbar_mods(mods: &[host_model::ExtensionToolbarMod]) -> Vec<host_model::ExtensionToolbarMod> {
    let mut merged: Vec<host_model::ExtensionToolbarMod> = Vec::new();
    for patch in mods {
        if patch.target.eq_ignore_ascii_case("settings")
            || !host_model::TOOLBAR_ORDER.contains(&patch.target.as_str())
        {
            continue;
        }
        if let Some(old) = merged.iter_mut().find(|item| item.target == patch.target) {
            old.hidden = patch.hidden.or(old.hidden);
            old.label = patch.label.clone().or(old.label.take());
            old.icon = patch.icon.clone().or(old.icon.take());
            old.tooltip = patch.tooltip.clone().or(old.tooltip.take());
            old.badge = patch.badge.clone().or(old.badge.take());
            old.order = patch.order.or(old.order);
        } else {
            merged.push(patch.clone());
        }
    }
    merged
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
    use super::{ext_zone, toolbar_caption, toolbar_mods, toolbar_order};
    use crate::host_model::{self, ExtensionToolbarMod};

    #[test]
    fn toolbar_mods_merge_reorder_and_spare_settings() {
        let mods = toolbar_mods(&[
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
}
