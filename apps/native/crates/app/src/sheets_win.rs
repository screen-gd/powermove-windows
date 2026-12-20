//! Windows sheets. The `OpenSheet` API is the AppKit one's: controls enqueue
//! their stable ids on `actions` and the caller reads values and validates on
//! its own turn. Presentation is the GPUI overlay (`pm_shell::sheet`) — a
//! scrim plus the card dropping from under the toolbar — driven from the
//! `spec` the `from_surface` callers fill in spec order.
use crate::dialogs::{
    NativePiece, Surface,
    sheet_layout::native::{Button, Control, Field, Sheet},
};
use pm_design::Tokens;
use pm_shell::sheet::{self, Item, Note, SheetButton};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

/// The lines an expression's editor shows before it scrolls.
const EXPRESSION_LINES: usize = 7;

/// The sheet and its fields' note handles, for `describe`.
pub type SheetParts = (Sheet, BTreeMap<String, Note>);

/// A presented sheet: values are read back from the `Rc` cells the overlay
/// writes; `actions` yields each control's id (and `changed:{id}` for text
/// edits, `apply`/`cancel` once `use_sheet_keys` is set).
pub struct OpenSheet {
    pub sheet: Sheet,
    /// The overlay's id stream (the AppKit `control:` target's contract).
    pub actions: async_channel::Receiver<String>,
    /// The colour wells' presented values; `changed_colour` fires once the
    /// live value differs (the AppKit `colourChanged:` contract).
    seeded: BTreeMap<String, String>,
}
impl OpenSheet {
    pub fn present(
        (mut sheet, _): SheetParts,
        owner: &crate::platform::Native,
        first: Option<&str>,
    ) -> Self {
        sheet.window = *owner;
        let seeded: BTreeMap<String, String> = sheet
            .wells
            .iter()
            .filter_map(|id| {
                sheet
                    .controls
                    .get(id)
                    .map(|c| (id.clone(), c.value.borrow().clone()))
            })
            .collect();
        let (tx, actions) = async_channel::unbounded();
        let mut spec = std::mem::take(&mut sheet.spec);
        spec.first = first.map(str::to_owned);
        spec.colour_well = Some(crate::colour_panel::well_picker());
        if let Some(host) = pm_shell::host_for_native(owner) {
            host.borrow().sheet_open(spec, tx);
        } else {
            // Never begun (no host): the loop hears Cancel, as on the Mac.
            pm_shell::pending("sheets");
            let _ = actions;
            return Self {
                sheet,
                actions: {
                    let (tx, rx) = async_channel::unbounded();
                    let _ = tx.try_send("cancel".into());
                    rx
                },
                seeded,
            };
        }
        Self {
            sheet,
            actions,
            seeded,
        }
    }
    /// Sends the sheet's Return and Escape actions from its text editor.
    pub fn use_sheet_keys(&self) {
        if let Some(host) = pm_shell::host_for_native(&self.sheet.window)
            && let Some(open) = host.borrow().sheet.borrow().as_ref()
        {
            open.sheet_keys.set(true);
        }
    }

    /// Rewrites a field's description line.
    pub fn describe(&self, id: &str, text: &str, rgb: u32) {
        if let Some(host) = pm_shell::host_for_native(&self.sheet.window)
            && let Some(open) = host.borrow().sheet.borrow().as_ref()
            && let Some(note) = open.spec.notes.get(id)
        {
            *note.text.borrow_mut() = text.to_owned();
            note.rgb.set(rgb);
        }
    }
    /// Underlines the character at `offset` of a multi-line editor; pending
    /// (no marked-range drawing in the overlay yet).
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
    /// The well's colour only once it changed (`colourChanged:`): the picker's
    /// live callback writes the value cell continuously, so this reports the
    /// live value while it differs from the seeded one.
    pub fn changed_colour(&self, id: &str) -> Option<String> {
        let control = self.sheet.controls.get(id)?;
        let value = control.value.borrow().clone();
        if self.seeded.get(id) != Some(&value) {
            Some(value)
        } else {
            None
        }
    }
    /// `endSheet`: takes the overlay down.
    pub fn close(&self) {
        if let Some(host) = pm_shell::host_for_native(&self.sheet.window) {
            host.borrow().sheet_close();
        }
    }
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
fn text_cell(text: &str) -> Rc<RefCell<String>> {
    Rc::new(RefCell::new(text.to_owned()))
}
/// Attach `note` to the last item: a row's notes grow under its title; after
/// an editor or a line the note is a line of its own (the Mac `sheet.note`).
fn attach_note(spec: &mut sheet::Spec, note: Note, label_size: f32) {
    if let Some(Item::Row { notes, .. }) = spec.items.last_mut() {
        notes.push(note);
    } else {
        spec.items.push(Item::Line {
            note,
            size: label_size,
            semibold: false,
        });
    }
}
/// `Surface` forms seeded into the sheet, in spec order: labelled controls,
/// their description and error lines, and the footer buttons — the same
/// recipe `sheets.rs` runs through the AppKit `Sheet` on macOS.
pub fn from_surface(surface: &Surface, tokens: &Tokens) -> SheetParts {
    let mut sheet = Sheet::pending(tokens, surface.expression_editor);
    let spec = &mut sheet.spec;
    spec.title = surface.title.clone();
    if let Some(line) = &surface.line {
        spec.items.push(Item::Line {
            note: Note::new(line, tokens.colors.secondary),
            size: tokens.typography.body,
            semibold: false,
        });
    }
    for field in &surface.fields {
        let value = field.values.first().map_or("", String::as_str);
        if let Some(group) = surface
            .groups
            .iter()
            .find(|g| g.fields.first() == Some(&field.id.as_str()))
        {
            spec.items.push(Item::Heading(group.title.to_owned()));
        }
        let mut row: Option<sheet::Control> = None;
        match field.piece {
            NativePiece::NumberField if field.values.len() == 2 => {
                let (a, b) = (format!("{}.0", field.id), format!("{}.1", field.id));
                let (va, vb) = (text_cell(&field.values[0]), text_cell(&field.values[1]));
                sheet.fields.insert(a.clone(), Field { text: va.clone() });
                sheet.fields.insert(b.clone(), Field { text: vb.clone() });
                spec.items.push(Item::Row {
                    label: field.label.clone(),
                    notes: Vec::new(),
                    numeric: true,
                    lead: None,
                    controls: vec![sheet::Control::Pair {
                        a: (a, va),
                        b: (b, vb),
                        unit: field.unit.clone(),
                        enabled: field.enabled,
                    }],
                });
            }
            NativePiece::NumberField => {
                let v = text_cell(value);
                sheet.fields.insert(field.id.clone(), Field { text: v.clone() });
                row = Some(sheet::Control::Number {
                    id: field.id.clone(),
                    value: v,
                    unit: field.unit.clone(),
                    enabled: field.enabled,
                });
            }
            NativePiece::ColourWell => {
                let v = text_cell(value);
                sheet.wells.push(field.id.clone());
                sheet.controls.insert(
                    field.id.clone(),
                    Control {
                        selected: Rc::new(Cell::new(None)),
                        switch: false,
                        on: Rc::new(Cell::new(false)),
                        value: v.clone(),
                    },
                );
                row = Some(sheet::Control::Swatch { id: field.id.clone(), value: v });
            }
            NativePiece::PopUpButton => {
                let selected = Rc::new(Cell::new(Some(field.selected)));
                sheet.controls.insert(
                    field.id.clone(),
                    Control {
                        selected: selected.clone(),
                        switch: false,
                        on: Rc::new(Cell::new(false)),
                        value: text_cell(""),
                    },
                );
                row = Some(sheet::Control::Popup {
                    id: field.id.clone(),
                    items: field.values.clone(),
                    selected,
                    enabled: field.enabled,
                });
            }
            // A radio is the switch's look; its group stays exclusive because
            // the caller clears the sibling when its id arrives (AppKit's
            // radio matrix does the same inside `respond`).
            NativePiece::Checkbox | NativePiece::Radio => {
                let on = Rc::new(Cell::new(value == "true"));
                sheet.controls.insert(
                    field.id.clone(),
                    Control {
                        selected: Rc::new(Cell::new(None)),
                        switch: true,
                        on: on.clone(),
                        value: text_cell(""),
                    },
                );
                spec.items.push(Item::Row {
                    label: field.label.clone(),
                    notes: Vec::new(),
                    numeric: false,
                    lead: Some(sheet::Control::Switch {
                        id: field.id.clone(),
                        on,
                        enabled: field.enabled,
                    }),
                    controls: Vec::new(),
                });
            }
            _ if surface.expression_editor => {
                let v = text_cell(value);
                sheet.editors.insert(field.id.clone(), Field { text: v.clone() });
                spec.items.push(Item::Editor {
                    id: field.id.clone(),
                    value: v,
                    lines: EXPRESSION_LINES,
                });
            }
            _ => {
                let v = text_cell(value);
                sheet.fields.insert(field.id.clone(), Field { text: v.clone() });
                row = Some(sheet::Control::Text {
                    id: field.id.clone(),
                    value: v,
                    secure: field.secure,
                    enabled: field.enabled,
                    placeholder: field.placeholder,
                });
            }
        }
        if let Some(control) = row {
            spec.items.push(Item::Row {
                label: field.label.clone(),
                notes: Vec::new(),
                numeric: matches!(control, sheet::Control::Number { .. } | sheet::Control::Pair { .. }),
                lead: None,
                controls: vec![control],
            });
        }
        if let Some(text) = &field.description {
            // Reserve the longest thing the line says (a duration's cut-off
            // warning).
            let reserve = if field.id == "duration" {
                crate::dialogs::cut_many(99)
            } else {
                text.clone()
            };
            let rgb = if field.warning {
                tokens.colors.warning
            } else {
                tokens.colors.muted
            };
            let mut note = Note::new(text, rgb);
            note.reserve = reserve;
            spec.notes.insert(field.id.clone(), note.clone());
            if surface.expression_editor {
                // What the parser makes of what is typed (two lines kept, so
                // the sheet never changes height), then the names an
                // expression can use.
                let (status, bad) = crate::expression_sheet::status(value);
                let mut status_note = Note::new(&status, if bad { tokens.colors.danger } else { rgb });
                status_note.reserve = "\n".into();
                spec.notes.insert(field.id.clone(), status_note.clone());
                spec.items.push(Item::Line { note: status_note, size: tokens.typography.label, semibold: false });
                spec.items.push(Item::Line {
                    note,
                    size: tokens.typography.minimum,
                    semibold: false,
                });
            } else {
                attach_note(spec, note, tokens.typography.label);
            }
        }
        if let Some(error) = field.error {
            attach_note(spec, Note::new(error, tokens.colors.danger), tokens.typography.label);
        }
    }
    if let Some(warning) = &surface.warning {
        spec.items.push(Item::Line {
            note: Note::new(warning, tokens.colors.warning),
            size: tokens.typography.minimum,
            semibold: false,
        });
    }
    for button in &surface.buttons {
        let enabled = Rc::new(Cell::new(button.enabled));
        sheet.buttons.insert(
            button.id.to_string(),
            Button { enabled: enabled.clone() },
        );
        spec.buttons.push(SheetButton {
            id: button.id.to_string(),
            label: button.label.to_string(),
            enabled,
            default: button.default,
            cancel: button.label == "Cancel",
            destructive: button.destructive,
            key: None,
        });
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
    let errors = form.validation();
    let field = |text: &str| Field { text: text_cell(text) };
    let spec = &mut sheet.spec;
    spec.title = SHEET_TITLE.to_string();
    let mut row = |spec: &mut pm_shell::sheet::Spec,
                   label: &str,
                   controls: Vec<sheet::Control>| {
        spec.items.push(Item::Row {
            label: label.into(),
            notes: Vec::new(),
            numeric: true,
            lead: None,
            controls,
        });
    };
    /// Adds a popup row whose selection cell is shared by the app's registry
    /// and the overlay control, so reads back see the live menu choice.
    let choice = |registry: &mut BTreeMap<String, Control>,
                  spec: &mut pm_shell::sheet::Spec,
                  id: &str,
                  label: &str,
                  items: Vec<String>,
                  selection: Option<usize>| {
        let selected = Rc::new(Cell::new(selection));
        registry.insert(
            id.into(),
            Control {
                selected: selected.clone(),
                switch: false,
                on: Rc::new(Cell::new(false)),
                value: text_cell(""),
            },
        );
        spec.items.push(Item::Row {
            label: label.into(),
            notes: Vec::new(),
            numeric: true,
            lead: None,
            controls: vec![sheet::Control::Popup {
                id: id.into(),
                items,
                selected,
                enabled: on,
            }],
        });
    };
    // Name, resolution pop-up, the `1920 × 1080` pair with its aspect link,
    // rate, duration, the background swatch — `new_project_sheet`'s order.
    let name = text_cell(&form.name);
    sheet.fields.insert("name".into(), Field { text: name.clone() });
    row(
        spec,
        "Name",
        vec![sheet::Control::Text {
            id: "name".into(),
            value: name,
            secure: false,
            enabled: on,
            placeholder: None,
        }],
    );
    if let Some(error) = errors.name {
        attach_note(spec, Note::new(error, tokens.colors.danger), tokens.typography.label);
    }
    let mut items: Vec<String> = pm_builtins::RESOLUTIONS
        .iter()
        .map(|(name, _, _)| (*name).to_owned())
        .collect();
    items.push(CUSTOM_PRESET.into());
    let selected = Rc::new(Cell::new(Some(
        form.preset.unwrap_or(pm_builtins::RESOLUTIONS.len()),
    )));
    sheet.controls.insert(
        "resolution".into(),
        Control {
            selected: selected.clone(),
            switch: false,
            on: Rc::new(Cell::new(false)),
            value: text_cell(""),
        },
    );
    row(
        spec,
        "Resolution",
        vec![sheet::Control::Popup {
            id: "resolution".into(),
            items,
            selected,
            enabled: on,
        }],
    );
    sheet.fields.insert("width".into(), field(&form.width));
    sheet.fields.insert("height".into(), field(&form.height));
    let (w, h) = (
        sheet.fields["width"].text.clone(),
        sheet.fields["height"].text.clone(),
    );
    // The aspect link stands in the pair's unit column on the Mac; the
    // overlay draws it as the row's trailing switch.
    let link = Rc::new(Cell::new(form.linked == Some(true)));
    sheet.buttons.insert("link".into(), Button { enabled: Rc::new(Cell::new(on)) });
    row(
        spec,
        "Size",
        vec![
            sheet::Control::Pair {
                a: ("width".into(), w),
                b: ("height".into(), h),
                unit: String::new(),
                enabled: on,
            },
            sheet::Control::Switch {
                id: "link".into(),
                on: link,
                enabled: on,
            },
        ],
    );
    if let Some(error) = errors.size {
        attach_note(spec, Note::new(error, tokens.colors.danger), tokens.typography.label);
    }
    sheet.fields.insert("fps".into(), field(&form.fps));
    let fps = sheet.fields["fps"].text.clone();
    row(
        spec,
        "Frame Rate",
        vec![sheet::Control::Number {
            id: "fps".into(),
            value: fps,
            unit: "fps".into(),
            enabled: on,
        }],
    );
    if let Some(error) = errors.fps {
        attach_note(spec, Note::new(error, tokens.colors.danger), tokens.typography.label);
    }
    sheet.fields.insert("duration".into(), field(&form.duration));
    let duration = sheet.fields["duration"].text.clone();
    row(
        spec,
        "Duration",
        vec![sheet::Control::Number {
            id: "duration".into(),
            value: duration,
            unit: "s".into(),
            enabled: on,
        }],
    );
    if let Some(error) = errors.duration {
        attach_note(spec, Note::new(error, tokens.colors.danger), tokens.typography.label);
    }
    let background = text_cell(&form.background);
    sheet.wells.push("background".into());
    sheet.controls.insert(
        "background".into(),
        Control {
            selected: Rc::new(Cell::new(None)),
            switch: false,
            on: Rc::new(Cell::new(false)),
            value: background.clone(),
        },
    );
    row(
        spec,
        "Background",
        vec![sheet::Control::Swatch {
            id: "background".into(),
            value: background,
        }],
    );
    // Settings › Project › Color's Output, with its Mastering Peak only for HDR.
    choice(
        &mut sheet.controls,
        spec,
        "output",
        "Output",
        ProjectOutput::ALL.iter().map(|o| o.label().to_owned()).collect(),
        ProjectOutput::ALL.iter().position(|o| *o == form.output),
    );
    choice(
        &mut sheet.controls,
        spec,
        "masteringPeak",
        "Mastering Peak",
        pm_builtins::MASTERING_PEAKS
            .iter()
            .map(|p| format!("{p} nits"))
            .collect(),
        pm_builtins::MASTERING_PEAKS
            .iter()
            .position(|p| *p == form.mastering_peak),
    );
    let (label, create, cancel) = form.buttons();
    for (id, label, enabled, default, cancel_key) in [
        ("cancel", "Cancel", cancel, false, true),
        ("create", label, create, true, false),
    ] {
        let flag = Rc::new(Cell::new(enabled));
        sheet.buttons.insert(id.into(), Button { enabled: flag.clone() });
        spec.buttons.push(SheetButton {
            id: id.into(),
            label: label.into(),
            enabled: flag,
            default,
            cancel: cancel_key,
            destructive: false,
            key: None,
        });
    }
    sheet.show_row("masteringPeak", form.output.hdr());
    sheet
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library_surface::form::{Format, NewProjectForm, ProjectOutput};

    fn form() -> NewProjectForm {
        NewProjectForm::new(
            "owner".into(),
            None,
            &Format {
                width: 1920,
                height: 1080,
                fps: 30.,
                duration: 10.,
                background: "#000000".into(),
            },
            &[],
        )
    }

    fn popup<'a>(
        sheet: &'a crate::dialogs::sheet_layout::native::Sheet,
        id: &str,
    ) -> &'a sheet::Control {
        sheet
            .spec
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Row { controls, .. } => Some(controls),
                _ => None,
            })
            .flatten()
            .find(|control| match control {
                sheet::Control::Popup { id: control, .. } => control == id,
                _ => false,
            })
            .unwrap_or_else(|| panic!("{id} popup row"))
    }

    /// New Project lists Output and Mastering Peak in the macOS sheet's
    /// order, and registry/menu selection cells are one shared live cell.
    #[test]
    fn new_project_output_rows_share_their_live_selection_cells() {
        let form = form();
        let sheet = new_project_sheet(&form, &Tokens::new(Default::default(), Default::default()));
        let labels: Vec<&str> = sheet
            .spec
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Row { label, .. } => Some(label.as_str()),
                _ => None,
            })
            .collect();
        let background = labels.iter().position(|label| *label == "Background").unwrap();
        assert_eq!(labels[background + 1], "Output");
        assert_eq!(labels[background + 2], "Mastering Peak");

        for id in ["resolution", "output", "masteringPeak"] {
            let sheet::Control::Popup { selected, .. } = popup(&sheet, id) else {
                panic!("{id} is a popup")
            };
            assert!(Rc::ptr_eq(selected, &sheet.controls[id].selected), "{id} selection is shared");
        }
        let sheet::Control::Popup { items, selected, .. } = popup(&sheet, "output") else {
            unreachable!()
        };
        let labels_wanted: Vec<String> = ProjectOutput::ALL
            .iter()
            .map(|output| output.label().to_owned())
            .collect();
        assert_eq!(items, &labels_wanted);
        assert_eq!(selected.get(), ProjectOutput::ALL.iter().position(|o| *o == ProjectOutput::Sdr));
        let sheet::Control::Popup { items, selected, .. } = popup(&sheet, "masteringPeak") else {
            unreachable!()
        };
        assert!(items.iter().all(|item| item.ends_with(" nits")));
        assert_eq!(
            selected.get(),
            pm_builtins::MASTERING_PEAKS.iter().position(|peak| *peak == form.mastering_peak)
        );
    }

    /// The menu is presets plus Custom, so no preset selects the final row —
    /// not one past it.
    #[test]
    fn new_project_custom_resolution_is_the_actual_final_menu_index() {
        let mut form = form();
        form.preset = None;
        let sheet = new_project_sheet(&form, &Tokens::new(Default::default(), Default::default()));
        let sheet::Control::Popup { items, selected, .. } = popup(&sheet, "resolution") else {
            unreachable!()
        };
        assert_eq!(items.len(), pm_builtins::RESOLUTIONS.len() + 1);
        assert_eq!(selected.get(), Some(pm_builtins::RESOLUTIONS.len()));
    }

    /// SDR hides Mastering Peak before presentation; HDR reveals it, hiding
    /// again keeps the row state and its selection cell intact.
    #[test]
    fn new_project_mastering_peak_hides_reveals_and_retains_selection() {
        let mut form = form();
        let sheet = new_project_sheet(&form, &Tokens::new(Default::default(), Default::default()));
        assert_eq!(sheet.spec.hidden_rows.borrow().get("masteringPeak"), Some(&true));

        sheet.show_row("masteringPeak", true);
        assert_eq!(sheet.spec.hidden_rows.borrow().get("masteringPeak"), Some(&false));
        sheet.controls["masteringPeak"].selected.set(Some(1));
        sheet.show_row("masteringPeak", false);
        assert_eq!(sheet.spec.hidden_rows.borrow().get("masteringPeak"), Some(&true));
        assert_eq!(sheet.controls["masteringPeak"].selected.get(), Some(1));

        form.output = ProjectOutput::Pq;
        let hdr = new_project_sheet(&form, &Tokens::new(Default::default(), Default::default()));
        assert_eq!(hdr.spec.hidden_rows.borrow().get("masteringPeak"), Some(&false));
    }
}
