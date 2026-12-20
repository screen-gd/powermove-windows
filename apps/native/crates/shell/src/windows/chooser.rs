//! Windows Agent chooser (PM-727's two menus, GPUI): the composer's model
//! picker and reasoning menu as a `Request::View` card above the pill.
//! The Models card is a rail of harness tiles beside a searchable list of
//! model rows under account headings, with the usage monitor at its foot;
//! the Effort menu is one short list. Choosing a row sends `agentPick:i`,
//! a `stays` row keeps the card open, and closing without a pick sends the
//! request's `dismiss` command. `Host::open_chooser`/`update_chooser` drive
//! it; `update_open` swaps an open card's rows in place.
use crate::host_model::{Menu, Part, Row, Spec};
use crate::text::{TextEvent, TextField, TextKind};
use gpui::{prelude::*, *};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use windows::Win32::Foundation::RECT;

thread_local! {
    /// The open chooser's view, for `update_chooser` (one at a time).
    static OPEN: RefCell<Option<WeakEntity<Chooser>>> = const { RefCell::new(None) };
}

/// The card's view: the spec's rows filtered by the search query.
pub struct Chooser {
    spec: Spec,
    tokens: pm_design::Tokens,
    query: String,
    lit: Option<usize>,
    /// The window the card was anchored over (its host gets the commands).
    owner: crate::NativeWindow,
    picked: Rc<Cell<bool>>,
    /// The command sent when the card closes unpicked (`update_chooser`
    /// may swap it, as `update_menu` does for pickers).
    dismiss: Rc<RefCell<Option<String>>>,
    slot: crate::popup::GuestSlot,
    search: Option<Entity<TextField>>,
    focus: FocusHandle,
}

impl Chooser {
    fn host_command(&self, name: &str) {
        if let Some(host) = crate::host_for_native(&self.owner).or_else(crate::any_host) {
            host.borrow().send_command(name, vec![]);
        }
    }
    fn close(&self, cx: &mut App) {
        if let Some(handle) = self.slot.borrow().as_ref() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }
    /// Row `i` (an index into `spec.rows`) pressed.
    fn pick(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(row) = self.spec.rows.get(i) else {
            return;
        };
        if row.disabled {
            return;
        }
        self.host_command(&format!("agentPick:{i}"));
        if !row.stays {
            self.picked.set(true);
            self.close(cx);
            return;
        }
        cx.notify();
    }
    fn key(&mut self, e: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let m = &e.keystroke.modifiers;
        let listed = self.spec.listed(&self.query);
        // Ctrl+1…9 picks the row outright, as ⌘1…9 does on the Mac.
        if (m.control || m.platform)
            && let Some(digit) = e
                .keystroke
                .key
                .parse::<usize>()
                .ok()
                .filter(|d| (1..=9).contains(d))
        {
            if let Some(i) = listed.get(digit - 1).copied() {
                self.pick(i, cx);
            }
            return true;
        }
        match e.keystroke.key.as_str() {
            "up" | "down" => {
                let at = listed.iter().position(|i| Some(*i) == self.lit);
                let next = match (e.keystroke.key.as_str(), at) {
                    ("down", None) => 0,
                    ("up", None) => listed.len().saturating_sub(1),
                    ("down", Some(a)) => (a + 1) % listed.len().max(1),
                    (_, Some(a)) => a.checked_sub(1).unwrap_or(listed.len().saturating_sub(1)),
                    _ => 0,
                };
                self.lit = listed.get(next).copied();
                cx.notify();
                true
            }
            "enter" => {
                if let Some(i) = self.lit {
                    self.pick(i, cx);
                }
                true
            }
            _ => false,
        }
    }
}

/// The card's content height, capped at `chooser_height` (rows scroll).
fn height(spec: &Spec, query: &str, t: &pm_design::Tokens) -> f32 {
    let m = &t.metrics;
    let rows = spec.listed(query).len() as f32;
    let search = if spec.menu == Menu::Models {
        m.control + t.space.md
    } else {
        0.
    };
    let usage = spec.usage.len() as f32 * m.field;
    (m.row * rows + m.list_gap * rows.max(1.) + search + usage + t.space.md * 2.)
        .min(m.chooser_height + search + usage + t.space.md * 2.)
}

/// One list row by its part.
fn row_element(
    i: usize,
    row: &Row,
    lit: bool,
    t: &pm_design::Tokens,
    cx: &mut Context<Chooser>,
) -> Option<AnyElement> {
    let c = &t.colors;
    let m = &t.metrics;
    match row.part {
        Some(Part::Heading) => Some(
            div()
                .h(px(m.hit))
                .flex()
                .items_center()
                .px(px(t.space.lg))
                .text_size(px(t.typography.label))
                .text_color(rgb(c.muted))
                .child(row.label.clone())
                .into_any_element(),
        ),
        Some(Part::Status) => Some(
            div()
                .px(px(t.space.lg))
                .py(px(t.space.xs))
                .text_size(px(t.typography.label))
                .text_color(rgb(c.muted))
                .child(row.label.clone())
                .into_any_element(),
        ),
        Some(_) | None => {
            let mut el = div()
                .id(SharedString::from(format!("chooser-row-{i}")))
                .h(px(m.row))
                .mx(px(t.space.xs))
                .rounded(px(t.radius.nested(m.popover_radius, t.space.md)))
                .flex()
                .items_center()
                .px(px(t.space.sm))
                .gap(px(t.space.sm))
                .child(
                    div()
                        .w(px(m.chooser_mark))
                        .flex_none()
                        .text_color(rgb(c.accent))
                        .child(if row.checked { "✓" } else { "" }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(t.typography.body))
                        .text_color(rgb(if row.disabled { c.muted } else { c.text }))
                        .truncate()
                        .child(row.label.clone()),
                );
            if !row.detail.is_empty() {
                el = el.child(
                    div()
                        .text_size(px(t.typography.label))
                        .text_color(rgb(c.muted))
                        .truncate()
                        .child(row.detail.clone()),
                );
            }
            if lit {
                el = el.bg(rgb(c.fill));
            }
            if row.disabled {
                el = el.opacity(0.45);
            } else {
                el = el.on_click(cx.listener(move |this, _, _w, cx| this.pick(i, cx)));
            }
            Some(el.into_any_element())
        }
    }
}

impl Render for Chooser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = &self.tokens;
        let c = &t.colors;
        let m = &t.metrics;
        let listed = self.spec.listed(&self.query);
        let models = self.spec.menu == Menu::Models;
        // The rail: a tile per harness mark and the "+" tile; the current
        // harness's tile is lit (its card is the one showing).
        let mut rail = div()
            .w(px(m.chooser_rail))
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(t.space.hair))
            .py(px(t.space.sm));
        if models {
            for (i, row) in self.spec.rows.iter().enumerate() {
                let (part, icon) = match row.part {
                    Some(Part::Harness) => (true, row.icon.as_deref().unwrap_or("sparkles")),
                    Some(Part::Add) => (true, "plus"),
                    _ => (false, ""),
                };
                if !part {
                    continue;
                }
                let mut d = div()
                    .id(SharedString::from(format!("chooser-rail-{i}")))
                    .w(px(m.control))
                    .h(px(m.control))
                    .rounded(px(m.control / 4.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_click(cx.listener(move |this, _, _w, cx| this.pick(i, cx)));
                if row.checked {
                    d = d.bg(rgb(c.fill_strong));
                }
                rail = rail.child(d.child(crate::symbol::symbol(
                    icon,
                    m.chooser_mark,
                    crate::symbol::Weight::Medium,
                    c.text,
                    window,
                )));
            }
        }
        // The card: search (Models), the listed rows, the usage monitor.
        let mut rows_el: Vec<AnyElement> = Vec::new();
        for i in listed.iter().copied() {
            if let Some(el) = row_element(i, &self.spec.rows[i], self.lit == Some(i), t, cx) {
                rows_el.push(el);
            }
        }
        let mut card = div().flex_1().min_w(px(0.)).flex().flex_col();
        if models && let Some(search) = &self.search {
            card = card.child(
                div()
                    .h(px(m.control + t.space.md))
                    .flex()
                    .items_center()
                    .px(px(t.space.sm))
                    .child(search.clone()),
            );
        }
        card = card.child(
            div()
                .id("chooser-list")
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .pb(px(t.space.xs))
                .children(rows_el),
        );
        if !self.spec.usage.is_empty() {
            let mut usage = div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .px(px(t.space.lg))
                .py(px(t.space.sm))
                .border_t_1()
                .border_color(rgb(c.separator));
            for (label, value) in &self.spec.usage {
                usage = usage.child(
                    div()
                        .h(px(m.field))
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_size(px(t.typography.label))
                                .text_color(rgb(c.muted))
                                .child(label.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(t.typography.label))
                                .text_color(rgb(c.text))
                                .child(value.clone()),
                        ),
                );
            }
            card = card.child(usage);
        }
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _w, cx| {
                if this.key(e, cx) {
                    cx.stop_propagation();
                }
            }))
            .size_full()
            .flex()
            .gap(px(t.space.md))
            .p(px(t.space.md))
            .bg(rgb(c.floating))
            .rounded(px(m.popover_radius))
            .when(models, |d| d.child(rail))
            .child(card)
    }
}

/// `update_chooser` on an open card: swap its rows, keep the search text.
/// Host methods carry no `App`, so the update rides the request queue.
pub fn update_open(
    host: &mut crate::win::host::Host,
    spec: Spec,
    dismiss: Option<String>,
) -> bool {
    if OPEN
        .with(|o| o.borrow().clone())
        .and_then(|w| w.upgrade())
        .is_none()
    {
        return false;
    }
    host.popup_requests
        .borrow_mut()
        .push(crate::popup::Request::ViewApply(Rc::new(move |cx| {
            let Some(view) = OPEN.with(|o| o.borrow().clone()).and_then(|w| w.upgrade()) else {
                return;
            };
            let _ = view.update(cx, |this, cx| {
                this.spec = spec.clone();
                if let Some(d) = &dismiss {
                    *this.dismiss.borrow_mut() = Some(d.clone());
                }
                this.lit = None;
                cx.notify();
            });
        })));
    true
}

/// `Host::open_chooser` on Windows: a `Request::View` card over the pill.
pub fn open(
    host: &mut crate::win::host::Host,
    owner: Option<crate::NativeWindow>,
    anchor: crate::layout::Rect,
    spec: Spec,
    dismiss: Option<String>,
) {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let owner = owner.unwrap_or(host.window);
    // `anchor` is in the owner's content points (the Agent popover's);
    // `Request::View` anchors to the editor this request drains through.
    // Translate through both windows' origins.
    let mut a = anchor;
    if owner != host.window {
        let (mut pop, mut edit) = (RECT::default(), RECT::default());
        unsafe {
            let _ = GetWindowRect(owner.0, &mut pop);
            let _ = GetWindowRect(host.window.0, &mut edit);
        }
        let s = host.scale() as f32;
        a.x += (pop.left - edit.left) as f32 / s;
        a.y += (pop.top - edit.top) as f32 / s;
    }
    let t = host.tokens.clone();
    let m = t.metrics;
    let width = match spec.menu {
        Menu::Models => m.chooser_rail + t.space.md + m.chooser_list + t.space.md * 2.,
        Menu::Effort => m.chooser_list + t.space.md * 2.,
    };
    let size = (width, height(&spec, "", &t));
    let picked: Rc<Cell<bool>> = Rc::new(Cell::new(false));
    let picked2 = picked.clone();
    let dismiss = Rc::new(RefCell::new(dismiss));
    let dismiss2 = dismiss.clone();
    host.popup_requests.borrow_mut().push(crate::popup::Request::View {
        anchor: Some([a.x, a.y, a.w, a.h]),
        size,
        fullscreen: false,
        close_on_deactivate: true,
        make: Rc::new(move |window, cx, slot| {
            let search = (spec.menu == Menu::Models).then(|| {
                let field = cx.new(|cx| {
                    TextField::new(TextKind::Form, "Search", "", t.clone(), window, cx)
                });
                field.update(cx, |f, _| f.set_placeholder(&spec.placeholder));
                field
            });
            let view = cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                let chooser = Chooser {
                    spec: spec.clone(),
                    tokens: t.clone(),
                    query: String::new(),
                    lit: None,
                    owner,
                    picked: picked2.clone(),
                    dismiss: dismiss2.clone(),
                    slot,
                    search,
                    focus,
                };
                // Typing refilters the list live.
                if let Some(field) = &chooser.search {
                    let weak = cx.entity().downgrade();
                    cx.subscribe(field, move |_, _field, event: &TextEvent, cx| {
                        if let TextEvent::Changed(text) = event {
                            let _ = weak.update(cx, |this: &mut Chooser, cx| {
                                this.query = text.clone();
                                this.lit = None;
                                cx.notify();
                            });
                        }
                    })
                    .detach();
                }
                chooser
            });
            OPEN.with(|o| *o.borrow_mut() = Some(view.downgrade()));
            view.into()
        }),
        on_close: Some(Rc::new(move |cx| {
            OPEN.with(|o| *o.borrow_mut() = None);
            // A close that was not a pick sends the dismissal command.
            if !picked.get()
                && let Some(command) = dismiss.borrow().clone()
                && let Some(host) = crate::any_host()
            {
                host.borrow().send_command(&command, vec![]);
            }
            let _ = cx;
        })),
    });
}
