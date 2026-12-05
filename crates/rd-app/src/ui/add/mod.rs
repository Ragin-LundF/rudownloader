//! The Add links page (R1, R12–R14, UI-Q1): paste box, the links being checked, result cards per
//! package, then Start downloads / Add paused.

mod cards;
pub mod model;

use std::sync::Arc;

use eframe::egui::{
    self, Button, CentralPanel, Frame, Key, KeyboardShortcut, Margin, Modifiers, Panel, RichText,
    ScrollArea, Spinner, Stroke, TextEdit, Ui, Vec2,
};

use rd_core::PackageId;

use crate::core::{Command, Core, Snapshot};
use model::{Group, Model};

use super::i18n::{t, tr};
use super::theme::{Palette, bold, semibold};
use super::{format, widgets};

const COLUMN: f32 = 920.0;

#[derive(Default)]
pub struct AddView {
    text: String,
    deep_analyse: bool,
    editing: Option<Editing>,
    model: Model,
    snapshot: Arc<Snapshot>,
}

/// A package name or folder being edited inline.
struct Editing {
    package: PackageId,
    field: Field,
    text: String,
}

#[derive(PartialEq)]
enum Field {
    Name,
    Folder,
}

fn paste_box_id() -> egui::Id {
    egui::Id::unique("paste-box")
}

impl AddView {
    /// Returns true after Start downloads or Add paused, so the app shows Downloads.
    pub fn show(&mut self, ui: &mut Ui, core: &Core) -> bool {
        self.refresh(core.snapshot());
        let escape = ui.input(|i| i.key_pressed(Key::Escape));
        if escape && ui.memory(|m| m.has_focus(paste_box_id()) && m.top_modal_layer().is_none()) {
            self.text.clear();
        }
        let started = !self.model.startable.is_empty() && self.footer(ui, core);
        CentralPanel::default()
            .frame(Frame::central_panel(ui.style()).inner_margin(Margin::symmetric(24, 0)))
            .show(ui, |ui| {
                ScrollArea::vertical().show(ui, |ui| {
                    let width = ui.available_width().min(COLUMN);
                    ui.horizontal(|ui| {
                        ui.add_space((ui.available_width() - width) / 2.0);
                        ui.vertical(|ui| {
                            ui.set_width(width);
                            self.column(ui, core);
                        });
                    });
                });
            });
        started
    }

    fn refresh(&mut self, snapshot: Arc<Snapshot>) {
        if Arc::ptr_eq(&snapshot, &self.snapshot) {
            return;
        }
        self.model = Model::build(&snapshot);
        self.snapshot = snapshot;
    }

    fn column(&mut self, ui: &mut Ui, core: &Core) {
        let p = Palette::of(ui.ctx());
        ui.add_space(24.0);
        ui.label(RichText::new(t("page.add")).font(bold(22.0)));
        ui.label(RichText::new(self.subtitle()).color(p.text2));
        ui.add_space(12.0);
        self.paste_box(ui, core);
        for url in &self.model.checking {
            ui.horizontal(|ui| {
                ui.add(Spinner::new().size(16.0));
                ui.label(RichText::new(tr("add.checking", &[("url", url)])).color(p.text2));
            });
        }
        if self.model.packages.is_empty() {
            if self.model.checking.is_empty() {
                hint(ui);
            }
            return;
        }
        self.results(ui, core);
        ui.add_space(24.0);
    }

    fn subtitle(&self) -> String {
        let files = self.model.files;
        if files == 0 {
            return t("add.intro").to_owned();
        }
        let size = self
            .model
            .size
            .map_or(String::new(), |size| format!(" · ~{}", format::bytes(size)));
        let key = if files == 1 {
            "add.ready_one"
        } else {
            "add.ready_many"
        };
        tr(key, &[("count", &files), ("size", &size)])
    }

    fn paste_box(&mut self, ui: &mut Ui, core: &Core) {
        let p = Palette::of(ui.ctx());
        let mut frame = Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(14)
            .inner_margin(16)
            .begin(ui);
        // The stroke is set after the edit, so it follows the focus of this frame, not the last one.
        if self.paste_box_content(&mut frame.content_ui, core) {
            frame.frame.stroke = Stroke::new(1.0, p.accent);
        }
        frame.end(ui);
        ui.add_space(8.0);
    }

    /// Returns whether the paste box has the focus.
    fn paste_box_content(&mut self, ui: &mut Ui, core: &Core) -> bool {
        let edit = TextEdit::multiline(&mut self.text)
            .id(paste_box_id())
            .hint_text(t("add.paste_hint"))
            .desired_rows(3)
            .desired_width(f32::INFINITY)
            .frame(Frame::NONE)
            // Enter checks the links; Shift+Enter starts a new line.
            .return_key(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter));
        let response = ui.add(edit);
        let enter =
            response.has_focus() && ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift);
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.deep_analyse, t("add.deep"))
                .on_hover_text(t("add.deep_hint"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let empty = self.text.trim().is_empty();
                let check = ui
                    .add_enabled_ui(!empty, |ui| widgets::primary(ui, t("add.check"), 32.0))
                    .inner;
                if (check.clicked() || enter) && !empty {
                    core.send(Command::AddText {
                        text: std::mem::take(&mut self.text),
                        deep_analyse: self.deep_analyse,
                    });
                }
            });
        });
        response.has_focus()
    }

    fn results(&mut self, ui: &mut Ui, core: &Core) {
        ui.add_space(16.0);
        ui.horizontal(|ui| {
            let count = self.model.packages.len();
            let found = if count == 1 {
                t("add.found_one").to_owned()
            } else {
                tr("add.found_many", &[("count", &count)])
            };
            ui.label(RichText::new(found).font(semibold(17.0)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(t("add.clear_all")).clicked() {
                    core.send(Command::Remove {
                        links: self.model.links(),
                        delete_files: false,
                    });
                }
            });
        });
        for group in &self.model.packages {
            ui.add_space(12.0);
            let startable = self.model.startable.contains(&group.id);
            package_header(ui, group, startable, &mut self.editing, core);
            for card in &group.cards {
                cards::show(ui, card, core);
            }
        }
    }

    fn footer(&self, ui: &mut Ui, core: &Core) -> bool {
        let p = Palette::of(ui.ctx());
        let frame = Frame::new()
            .fill(p.surface)
            .inner_margin(Margin::symmetric(24, 12))
            .stroke(Stroke::new(1.0, p.border));
        let mut started = false;
        Panel::bottom("add-footer").frame(frame).show(ui, |ui| {
            ui.horizontal(|ui| {
                let files = self.model.files;
                let size = self
                    .model
                    .size
                    .map_or(t("add.size_unknown").to_owned(), |size| {
                        format!("~{}", format::bytes(size))
                    });
                let key = if files == 1 {
                    "add.files_one"
                } else {
                    "add.files_many"
                };
                let summary = tr(key, &[("count", &files), ("size", &size)]);
                ui.label(RichText::new(summary).color(p.text2));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let start = widgets::primary(ui, t("add.start"), 40.0).clicked();
                    let paused = ui
                        .add(Button::new(t("add.paused")).min_size(Vec2::new(0.0, 40.0)))
                        .clicked();
                    if start || paused {
                        core.send(Command::StartPending {
                            packages: self.model.startable.clone(),
                            paused,
                        });
                        started = true;
                    }
                });
            });
        });
        started
    }
}

/// Name and target folder (R13), each editable inline: Enter or clicking away saves, Esc cancels.
fn package_header(
    ui: &mut Ui,
    group: &Group,
    startable: bool,
    editing: &mut Option<Editing>,
    core: &Core,
) {
    let p = Palette::of(ui.ctx());
    ui.horizontal(|ui| {
        if !edit_field(ui, group.id, Field::Name, editing, core) {
            ui.label(RichText::new(&group.name).font(semibold(15.0)));
            if ui.small_button(t("add.rename")).clicked() {
                *editing = Some(Editing {
                    package: group.id,
                    field: Field::Name,
                    text: group.name.clone(),
                });
            }
        }
    });
    if !startable {
        return;
    }
    ui.horizontal(|ui| {
        if !edit_field(ui, group.id, Field::Folder, editing, core) {
            let saves_to = tr("add.saves_to", &[("folder", &group.folder.display())]);
            ui.label(RichText::new(saves_to).size(12.0).color(p.text3));
            if ui.small_button(t("add.change_folder")).clicked() {
                *editing = Some(Editing {
                    package: group.id,
                    field: Field::Folder,
                    text: String::new(),
                });
            }
        }
    });
}

/// Shows the text field when `field` of `package` is being edited; returns false when it isn't.
fn edit_field(
    ui: &mut Ui,
    package: PackageId,
    field: Field,
    editing: &mut Option<Editing>,
    core: &Core,
) -> bool {
    let Some(edit) = editing
        .as_mut()
        .filter(|edit| edit.package == package && edit.field == field)
    else {
        return false;
    };
    let (hint, label) = match field {
        Field::Name => (t("add.package_name"), t("add.package_name")),
        Field::Folder => (t("add.folder_hint"), t("add.target_folder")),
    };
    let response = ui.add(
        TextEdit::singleline(&mut edit.text)
            .hint_text(hint)
            .desired_width(360.0),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, label));
    if !response.has_focus() && !response.lost_focus() {
        response.request_focus();
    }
    if response.lost_focus() {
        if !ui.input(|i| i.key_pressed(Key::Escape)) {
            let text = std::mem::take(&mut edit.text);
            core.send(match field {
                Field::Name => Command::RenamePackage {
                    package,
                    name: text,
                },
                Field::Folder => Command::SetPackageFolder {
                    package,
                    folder: text,
                },
            });
        }
        *editing = None;
    }
    true
}

fn hint(ui: &mut Ui) {
    let p = Palette::of(ui.ctx());
    ui.add_space(8.0);
    Frame::new()
        .fill(p.surface2)
        .corner_radius(10)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(t("add.clipboard_hint")).color(p.text2));
        });
}
