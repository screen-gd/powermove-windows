//! The composition flowchart (main-delta-ui.md §3): a transient card under
//! the viewer — headings and empty notes muted, each composition a row
//! that opens it (the Mac's NSPopover of buttons). No document writes here.
use crate::host_model::{Command, FlowchartRow};
use gpui::{prelude::*, *};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// One flowchart card: the rows, the document they belong to and the
/// command channel a pick sends `composition.open` on.
pub(crate) struct Flowchart {
    rows: Vec<FlowchartRow>,
    document: u64,
    sender: async_channel::Sender<Command>,
    tokens: pm_design::Tokens,
    slot: crate::win::popup::GuestSlot,
    /// Shared with the host's `flowchart_open` (Guest teardown clears it).
    open: Rc<Cell<bool>>,
}

impl Flowchart {
    pub(crate) fn new(
        rows: Vec<FlowchartRow>,
        document: u64,
        sender: async_channel::Sender<Command>,
        tokens: pm_design::Tokens,
        slot: crate::win::popup::GuestSlot,
        open: Rc<Cell<bool>>,
    ) -> Self {
        Self {
            rows,
            document,
            sender,
            tokens,
            slot,
            open,
        }
    }
    /// Closes its own window (a pick, or the host's `close_flowchart`).
    pub(crate) fn close_it(&self, cx: &mut Context<Self>) {
        if let Some(handle) = *self.slot.borrow() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }
    fn pick(&self, id: &str, cx: &mut Context<Self>) {
        let _ = self.sender.try_send(Command {
            name: "composition.open".into(),
            args: vec![serde_json::json!(id), serde_json::json!(self.document)],
            token: None,
        });
        self.close_it(cx);
    }
}

impl Render for Flowchart {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = self.open;
        let t = &self.tokens;
        let (m, c) = (t.metrics, &t.colors);
        let mut list = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(c.floating))
            .rounded(px(m.popover_radius))
            .overflow_hidden();
        for row in &self.rows {
            match row {
                FlowchartRow::Heading(text) | FlowchartRow::Empty(text) => {
                    list = list.child(
                        div()
                            .h(px(m.row))
                            .flex()
                            .items_center()
                            .px(px(m.inset))
                            .text_size(px(t.typography.minimum))
                            .text_color(rgb(c.muted))
                            .child(text.clone()),
                    );
                }
                FlowchartRow::Composition { id, name, current } => {
                    let id = id.clone();
                    list = list.child(
                        div()
                            .id(format!("flowchart-{id}"))
                            .h(px(m.row))
                            .flex()
                            .items_center()
                            .gap(px(m.inset / 2.))
                            .px(px(m.inset))
                            .text_size(px(t.typography.body))
                            .text_color(rgb(c.text))
                            .when(*current, |d| d.bg(rgb(c.selected_fill)))
                            .hover(|s| s.bg(rgb(c.hover)))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.pick(&id, cx);
                            }))
                            .child(crate::symbol::symbol(
                                "rectangle.stack",
                                m.symbol_inline,
                                crate::symbol::Weight::Medium,
                                c.secondary,
                                window,
                            ))
                            .child(name.clone()),
                    );
                }
            }
        }
        list
    }
}
