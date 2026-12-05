//! The Settings page (R28, prototype `#settings`): plain-language rows in groups, one search box,
//! saved at once with a "Saved" tick; no Save button.

mod passwords;
// The i18n tests check the keys of its rows.
pub(super) mod rows;

use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, CentralPanel, Frame, Margin, RichText, ScrollArea, Stroke, TextEdit, Ui};
use rd_core::Settings;
use rd_store::PasswordStore;

use crate::core::{Command, Core, Snapshot};
use passwords::PasswordEditor;
use rows::{GROUPS, Row, Texts};

use super::i18n::{t, tr};
use super::theme::{Palette, bold, semibold};

const COLUMN: f32 = 760.0;
const TICK_SHOWN: Duration = Duration::from_secs(2);

pub struct SettingsView {
    query: String,
    /// What the page shows: the saved settings plus the user's latest change.
    draft: Settings,
    /// Sent to the core but not yet in a snapshot; until then snapshots don't overwrite the draft.
    pending: Option<Settings>,
    texts: Texts,
    saved_at: Option<Instant>,
    /// A save failed before our change showed up in a snapshot: no tick for it.
    save_failed: bool,
    passwords: PasswordEditor,
}

impl SettingsView {
    pub fn new(settings: &Settings, store: Arc<dyn PasswordStore>) -> Self {
        Self {
            query: String::new(),
            draft: settings.clone(),
            pending: None,
            texts: Texts::of(settings),
            saved_at: None,
            save_failed: false,
            passwords: PasswordEditor::new(store),
        }
    }

    pub fn show(&mut self, ui: &mut Ui, core: &Core) {
        let snapshot = core.snapshot();
        // A drag value changes the draft every frame but is sent only when the drag ends.
        let dragging = ui.ctx().dragged_id().is_some();
        self.sync(&snapshot, dragging);
        CentralPanel::default()
            .frame(Frame::central_panel(ui.style()).inner_margin(Margin::symmetric(24, 0)))
            .show(ui, |ui| {
                ScrollArea::vertical().show(ui, |ui| {
                    let width = ui.available_width().min(COLUMN);
                    ui.horizontal(|ui| {
                        ui.add_space((ui.available_width() - width) / 2.0);
                        ui.vertical(|ui| {
                            ui.set_width(width);
                            self.header(ui);
                            self.groups(ui, core, &snapshot);
                            ui.add_space(24.0);
                        });
                    });
                });
            });
        self.passwords.show(ui.ctx());
    }

    /// Takes the saved settings unless a change of ours is still on its way; ticks once it arrived.
    fn sync(&mut self, snapshot: &Snapshot, dragging: bool) {
        let saved = &snapshot.settings;
        if let Some(sent) = &self.pending
            && same_choices(sent, saved)
        {
            self.pending = None;
            if !std::mem::take(&mut self.save_failed) {
                self.saved_at = Some(Instant::now());
            }
        }
        if self.pending.is_none() && !dragging && !same_choices(&self.draft, saved) {
            self.draft = (**saved).clone();
            self.texts = Texts::of(saved);
        }
    }

    /// Hides the "Saved" tick: the settings file was not written.
    pub fn save_failed(&mut self) {
        self.saved_at = None;
        self.save_failed = self.pending.is_some();
    }

    fn header(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        ui.add_space(24.0);
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new(t("page.settings")).font(bold(22.0)));
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t("settings.saved_at_once")).color(p.text2));
                    if let Some(at) = self.saved_at {
                        let left = TICK_SHOWN.saturating_sub(at.elapsed());
                        if left.is_zero() {
                            self.saved_at = None;
                        } else {
                            ui.label(RichText::new(t("settings.saved")).color(p.ok));
                            ui.ctx().request_repaint_after(left);
                        }
                    }
                });
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(
                    TextEdit::singleline(&mut self.query)
                        .hint_text(t("settings.search"))
                        .desired_width(260.0),
                );
            });
        });
        ui.add_space(16.0);
    }

    fn groups(&mut self, ui: &mut Ui, core: &Core, snapshot: &Snapshot) {
        let p = Palette::of(ui.ctx());
        let query = self.query.trim().to_lowercase();
        let mut any = false;
        for (group, rows) in GROUPS {
            let shown: Vec<Row> = rows
                .iter()
                .copied()
                .filter(|row| query.is_empty() || row.matches(group, &query))
                .collect();
            if shown.is_empty() {
                continue;
            }
            any = true;
            Frame::new()
                .fill(p.surface)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(12)
                .inner_margin(16)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(t(group)).font(semibold(15.0)));
                    for row in shown {
                        ui.separator();
                        self.row(ui, row, core, snapshot);
                    }
                });
            ui.add_space(12.0);
        }
        if !any {
            ui.vertical_centered(|ui| {
                ui.add_space(48.0);
                let title = tr("settings.no_match", &[("query", &self.query.trim())]);
                ui.label(RichText::new(title).font(semibold(17.0)));
                ui.label(RichText::new(t("settings.no_match_hint")).color(p.text2));
            });
        }
    }

    fn row(&mut self, ui: &mut Ui, row: Row, core: &Core, snapshot: &Snapshot) {
        let p = Palette::of(ui.ctx());
        let (label, description) = row.texts();
        let mut changed = false;
        ui.horizontal(|ui| {
            let text_width = (ui.available_width() - 280.0).max(160.0);
            ui.allocate_ui(egui::vec2(text_width, 0.0), |ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new(t(label)).font(semibold(14.0)));
                    if let Some(description) = description {
                        ui.label(RichText::new(t(description)).size(12.0).color(p.text2));
                    }
                });
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                changed = rows::control(
                    ui,
                    row,
                    &mut self.draft,
                    &mut self.texts,
                    core,
                    snapshot,
                    &mut self.passwords,
                );
            });
        });
        if changed {
            self.pending = Some(self.draft.clone());
            core.send(Command::SetSettings(Box::new(self.draft.clone())));
        }
    }
}

/// Equal apart from the core's own bookkeeping (the yt-dlp release check time).
fn same_choices(a: &Settings, b: &Settings) -> bool {
    let a = Settings {
        ytdlp_release_checked: b.ytdlp_release_checked,
        ..a.clone()
    };
    a == *b
}
