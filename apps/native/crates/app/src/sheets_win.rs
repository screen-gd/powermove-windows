//! Windows: the AppKit sheets from `sheets.rs` have no native counterpart
//! yet. `OpenSheet` keeps the same control-id API over values seeded from the
//! authored `Surface`; presenting is `pending`, so no action ever arrives.
use crate::dialogs::{
    NativePiece, Surface,
    sheet_layout::native::{Button, Control, Field, Sheet},
};
use pm_design::Tokens;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

/// The sheet and its fields' description lines (unused on Windows).
pub type SheetParts = (Sheet, BTreeMap<String, ()>);

/// A presented sheet stub: reads come from the seeded controls and no action
/// ever arrives, so a sheet is inert beyond one `pending` log line.
pub struct OpenSheet {
    pub sheet: Sheet,
    /// Never yields: the GPUI sheet UI is pending.
    pub actions: async_channel::Receiver<String>,
}
impl OpenSheet {
    pub fn present(
        (mut sheet, _): SheetParts,
        owner: &crate::platform::Native,
        _first: Option<&str>,
    ) -> Self {
        pm_shell::pending("sheets");
        sheet.window = *owner;
        let (_tx, actions) = async_channel::unbounded();
        Self { sheet, actions }
    }
    pub fn use_sheet_keys(&self) {}
    pub fn describe(&self, _id: &str, _text: &str, _rgb: u32) {}
    pub fn mark(&self, _id: &str, _offset: Option<usize>, _rgb: u32) {}
    pub fn text(&self, id: &str) -> String {
        if let Some(editor) = self.sheet.editors.get(id) {
            return editor.text.borrow().clone();
        }
        if let Some(control) = self.sheet.controls.get(id)
            && control.switch
        {
            return control.on.get().to_string();
        }
        self.sheet
            .fields
            .get(id)
            .map(|field| field.text.borrow().clone())
            .unwrap_or_default()
    }
    pub fn popup(&self, id: &str) -> Option<usize> {
        self.sheet.controls.get(id)?.selected.get()
    }
    pub fn select(&self, id: &str, index: usize) {
        if let Some(control) = self.sheet.controls.get(id) {
            control.selected.set(Some(index));
        }
    }
    pub fn set_text(&self, id: &str, value: &str) {
        if let Some(field) = self.sheet.fields.get(id) {
            *field.text.borrow_mut() = value.to_string();
        }
    }
    pub fn enable(&self, id: &str, enabled: bool) {
        if let Some(button) = self.sheet.buttons.get(id) {
            button.enabled.set(enabled);
        }
    }
    /// Wells are seeded only; a well never reports a change until the GPUI
    /// sheet can present one.
    pub fn changed_colour(&self, _id: &str) -> Option<String> {
        None
    }
    pub fn close(&self) {}
}
/// `#RGB` or `#RRGGBB`. Anything else leaves a well unseeded.
pub fn hex_colour(hex: &str) -> Option<u32> {
    let digits = hex.strip_prefix('#')?;
    let value = u32::from_str_radix(digits, 16).ok()?;
    match digits.len() {
        6 => Some(value),
        3 => {
            let (r, g, b) = ((value >> 8) & 15, (value >> 4) & 15, value & 15);
            Some(r * 0x110000 + g * 0x1100 + b * 0x11)
        }
        _ => None,
    }
}
/// `Surface` forms seeded into the stub sheet, in spec order. Labels, notes
/// and layout resolve when the GPUI sheet lands; values are all a caller
/// reads back.
pub fn from_surface(surface: &Surface, tokens: &Tokens) -> SheetParts {
    let mut sheet = Sheet::pending(tokens, surface.expression_editor);
    for field in &surface.fields {
        let value = field.values.first().map_or("", String::as_str);
        match field.piece {
            NativePiece::NumberField if field.values.len() == 2 => {
                for (suffix, value) in ["0", "1"].into_iter().zip(&field.values) {
                    sheet.fields.insert(
                        format!("{}.{suffix}", field.id),
                        Field { text: RefCell::new(value.clone()) },
                    );
                }
            }
            NativePiece::ColourWell => {
                sheet.controls.insert(
                    field.id.clone(),
                    Control {
                        selected: Cell::new(None),
                        switch: false,
                        on: Cell::new(false),
                        value: RefCell::new(value.to_string()),
                    },
                );
            }
            NativePiece::PopUpButton => {
                sheet.controls.insert(
                    field.id.clone(),
                    Control {
                        selected: Cell::new(Some(field.selected)),
                        switch: false,
                        on: Cell::new(false),
                        value: RefCell::new(String::new()),
                    },
                );
            }
            NativePiece::Checkbox => {
                sheet.controls.insert(
                    field.id.clone(),
                    Control {
                        selected: Cell::new(None),
                        switch: true,
                        on: Cell::new(value == "true"),
                        value: RefCell::new(String::new()),
                    },
                );
            }
            _ if surface.expression_editor => {
                sheet.editors.insert(
                    field.id.clone(),
                    Field { text: RefCell::new(value.to_string()) },
                );
            }
            _ => {
                sheet.fields.insert(
                    field.id.clone(),
                    Field { text: RefCell::new(value.to_string()) },
                );
            }
        }
    }
    for button in &surface.buttons {
        sheet.buttons.insert(
            button.id.to_string(),
            Button { enabled: Cell::new(button.enabled) },
        );
    }
    (sheet, BTreeMap::new())
}
/// The New Project sheet seeded from its form, as `new_project_sheet` in
/// `library_surface::appkit` builds it on macOS.
pub fn new_project_sheet(
    form: &crate::library_surface::form::NewProjectForm,
    tokens: &Tokens,
) -> Sheet {
    use crate::library_surface::form::*;
    let mut sheet = Sheet::pending(tokens, false);
    let on = !form.submitting;
    let field = |text: &str| Field { text: RefCell::new(text.to_string()) };
    sheet.fields.insert("name".into(), field(&form.name));
    sheet.fields.insert("width".into(), field(&form.width));
    sheet.fields.insert("height".into(), field(&form.height));
    sheet.fields.insert("fps".into(), field(&form.fps));
    sheet.fields.insert("duration".into(), field(&form.duration));
    sheet.controls.insert(
        "resolution".into(),
        Control {
            selected: Cell::new(Some(
                form.preset.unwrap_or(pm_builtins::RESOLUTIONS.len() + 1),
            )),
            switch: false,
            on: Cell::new(false),
            value: RefCell::new(String::new()),
        },
    );
    sheet.controls.insert(
        "background".into(),
        Control {
            selected: Cell::new(None),
            switch: false,
            on: Cell::new(false),
            value: RefCell::new(form.background.clone()),
        },
    );
    let (label, create, cancel) = form.buttons();
    sheet.buttons.insert("link".into(), Button { enabled: Cell::new(on) });
    sheet.buttons.insert("cancel".into(), Button { enabled: Cell::new(cancel) });
    sheet.buttons.insert("create".into(), Button { enabled: Cell::new(create) });
    let _ = (label, SHEET_TITLE);
    sheet
}
