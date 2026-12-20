//! Windows: native `NSMenu`s and VoiceOver announcements are macOS-only.
//! Menus present on the GPUI pop-up surface; announcements use the host's
//! UIA status node.
use crate::platform::Native;
use gpui::{App, Window};
use serde_json::Value;

#[cfg(test)]
thread_local! {
    static SHOWN: std::cell::RefCell<Vec<Value>> = const { std::cell::RefCell::new(Vec::new()) };
}
/// Tests: the items of the last menu asked for in a headless window, each its
/// label ("" a separator) and whether it is checked.
#[cfg(test)]
pub fn last_menu() -> Vec<(String, bool)> {
    SHOWN.with(|shown| {
        shown
            .borrow()
            .iter()
            .map(|o| {
                let label = o.get("label").and_then(Value::as_str).unwrap_or_default();
                (
                    label.to_owned(),
                    o.get("checked") == Some(&Value::Bool(true)),
                )
            })
            .collect()
    })
}

pub enum Place {
    Pointer,
    Below(gpui::Bounds<gpui::Pixels>),
    Above(gpui::Bounds<gpui::Pixels>),
}
/// `option`'s `children` array (empty when absent).
fn children(option: &Value) -> &[Value] {
    option["children"].as_array().map_or(&[], Vec::as_slice)
}
pub fn menu_item(options: &[Value], index: usize) -> Option<&Value> {
    fn find<'a>(options: &'a [Value], index: usize, next: &mut usize) -> Option<&'a Value> {
        for option in options {
            let current = *next;
            *next += 1;
            if current == index {
                return Some(option);
            }
            if let Some(found) = find(children(option), index, next) {
                return Some(found);
            }
        }
        None
    }
    find(options, index, &mut 0)
}
pub fn effect_options(state: &pm_kernel::state::StateSnapshot) -> Vec<Value> {
    use serde_json::json;
    use std::collections::{BTreeMap, BTreeSet};
    let mut providers = BTreeMap::new();
    for entry in state.registries.get("effects").into_iter().flatten() {
        providers.insert(entry.id.clone(), &entry.definition);
    }
    let item = |id: &str, definition: &pm_model::Value| json!({"id":id,"label":definition.get("label").and_then(pm_model::Value::as_str).unwrap_or(id)});
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    let recent = state
        .settings
        .get("ext.builtin.effects")
        .and_then(|v| v.get("pm.fx.recent"))
        .and_then(pm_model::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(pm_model::Value::as_str)
        .filter(|id| seen.insert((*id).to_owned()))
        .filter_map(|id| providers.get(id).map(|definition| item(id, definition)))
        .take(8)
        .collect::<Vec<_>>();
    if !recent.is_empty() {
        result.push(json!({"label":"Recent","children":recent}));
    }
    let mut groups = BTreeMap::<String, Vec<Value>>::new();
    for (id, definition) in providers {
        let group = definition
            .get("group")
            .and_then(pm_model::Value::as_str)
            .unwrap_or("");
        groups
            .entry(group.into())
            .or_default()
            .push(item(&id, definition));
    }
    for (group, items) in groups {
        if group.is_empty() {
            result.extend(items);
        } else {
            result.push(json!({"label":group,"children":items}));
        }
    }
    result
}
/// Show `options` as a context menu in `window`, calling `choose` with the
/// picked flattened index (`menu_item` order), none when dismissed.
/// Presented on the GPUI pop-up surface.
pub fn menu(
    window: &mut Window,
    options: &[Value],
    cx: &mut App,
    choose: impl FnOnce(Option<usize>, &mut App) + 'static,
) {
    menu_at(window, options, Place::Pointer, cx, choose);
}
/// `menu` at an explicit placement.
pub fn menu_at(
    window: &mut Window,
    options: &[Value],
    place: Place,
    cx: &mut App,
    choose: impl FnOnce(Option<usize>, &mut App) + 'static,
) {
    use pm_shell::host_model::MenuEntry;
    // The flattened option index (`menu_item`'s pre-order) rides the row's
    // command as `pick:N`; the pop-up fulfils the choose closure from it.
    fn build(options: &[Value], next: &mut usize) -> Vec<MenuEntry> {
        options
            .iter()
            .map(|o| {
                let index = *next;
                *next += 1;
                let label = o["label"].as_str().unwrap_or_default();
                if label == "-" || o["separator"].as_bool().unwrap_or(false) {
                    return MenuEntry::separator();
                }
                let kids = children(o);
                let mut e = MenuEntry::item(label, format!("pick:{index}"));
                if let Some(enabled) = o["enabled"].as_bool() {
                    e.enabled = enabled;
                }
                if o["checked"].as_bool().unwrap_or(false) {
                    e.checked = true;
                }
                if !kids.is_empty() {
                    e.children = build(kids, next);
                }
                e
            })
            .collect()
    }
    #[cfg(test)]
    SHOWN.with(|shown| *shown.borrow_mut() = options.to_vec());
    let mut next = 0;
    let items = build(options, &mut next);
    let anchor = match place {
        Place::Pointer => {
            let p = window.mouse_position();
            [f32::from(p.x), f32::from(p.y), 0., 0.]
        }
        Place::Below(b) => [
            f32::from(b.origin.x),
            f32::from(b.origin.y),
            f32::from(b.size.width),
            f32::from(b.size.height),
        ],
        Place::Above(b) => [
            f32::from(b.origin.x),
            f32::from(b.origin.y),
            f32::from(b.size.width),
            0.,
        ],
    };
    let pick: pm_shell::popup::Pick = std::rc::Rc::new(std::cell::RefCell::new(Some(Box::new(
        choose,
    )
        as Box<dyn FnOnce(Option<usize>, &mut App)>)));
    if let Some(host) = pm_shell::host_for_window(window) {
        host.borrow().popup_requests.borrow_mut().push(
            pm_shell::popup::Request::MenuPick { items, at: anchor, pick },
        );
        window.refresh();
    } else if pick.borrow_mut().is_some() {
        // No installed host (a headless test window): close unchosen after the
        // caller's update returns, as a real menu's dismissal arrives.
        cx.defer(move |cx| {
            if let Some(choose) = pick.borrow_mut().take() {
                choose(None, cx);
            }
        });
    }
}
/// A screen-reader announcement. VoiceOver on macOS; on Windows a hidden
/// UIA Status node in the editor window's accesskit tree (`Host::announce`)
/// names the message, and the tree update speaks it.
pub fn announce(window: &Native, message: &str) {
    if let Some(host) = pm_shell::host_for_native(window).or_else(pm_shell::any_host) {
        host.borrow().announce(message);
    }
}
