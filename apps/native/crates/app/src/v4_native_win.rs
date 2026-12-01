//! Windows: native `NSMenu`s and VoiceOver announcements are macOS-only.
//! The portable option plumbing is verbatim; presentation logs `pending`.
use crate::platform::Native;
use gpui::{App, Window};
use serde_json::Value;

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
/// picked index (none when dismissed). Pending until a Windows menu exists.
pub fn menu(
    _window: &mut Window,
    options: &[Value],
    cx: &mut App,
    choose: impl FnOnce(Option<usize>, &mut App) + 'static,
) {
    let _ = options;
    pm_shell::pending("v4 menu");
    choose(None, cx);
}
/// `menu` at an explicit placement.
pub fn menu_at(
    window: &mut Window,
    options: &[Value],
    _place: Place,
    cx: &mut App,
    choose: impl FnOnce(Option<usize>, &mut App) + 'static,
) {
    menu(window, options, cx, choose);
}
/// A screen-reader announcement; VoiceOver is macOS-only for now.
pub fn announce(_window: &Native, _message: &str) {
    pm_shell::pending("v4 announce");
}
