//! The Settings page (R28, prototype `#settings`): a sub-navigation of groups beside the selected
//! group's plain-language rows, one search box over all groups, saved at once with a "Saved" tick;
//! no Save button.

mod passwords;
// The i18n tests check the keys of its rows.
pub(super) mod rows;

use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, CentralPanel, Frame, Id, Key, Margin, Popup, RichText, ScrollArea, Stroke, TextEdit, Ui,
};
use rd_core::Settings;
use rd_store::PasswordStore;

use crate::core::{Command, Core, Snapshot};
use passwords::PasswordEditor;
use rows::{GROUPS, Row, Texts};

use super::widgets;

use super::i18n::{t, tr};
use super::theme::{Palette, bold, semibold};

const COLUMN: f32 = 960.0;
const NAV_WIDTH: f32 = 190.0;
const TICK_SHOWN: Duration = Duration::from_secs(2);

pub struct SettingsView {
    query: String,
    /// Index in [`GROUPS`] shown while the search box is empty; kept for the session.
    selected: usize,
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
            selected: 0,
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
                let full = ui.available_rect_before_wrap();
                let width = full.width().min(COLUMN);
                let column =
                    egui::Rect::from_center_size(full.center(), egui::vec2(width, full.height()));
                ui.scope_builder(egui::UiBuilder::new().max_rect(column), |ui| {
                    self.header(ui);
                    let query = self.query.trim().to_lowercase();
                    let found = (!query.is_empty()).then(|| rows::search(&query));
                    let body = egui::Layout::left_to_right(egui::Align::Min);
                    ui.allocate_ui_with_layout(ui.available_size(), body, |ui| {
                        let mut go_to = self.nav(ui, found.as_deref());
                        ui.add_space(24.0);
                        ScrollArea::vertical().show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(ui.available_width());
                                match &found {
                                    Some(found) => {
                                        go_to = go_to.or(self.results(ui, found, core, &snapshot));
                                    }
                                    None => self.group(ui, core, &snapshot),
                                }
                                ui.add_space(24.0);
                            });
                        });
                        // Only after the rows were drawn: a text field that loses the focus to
                        // this click must be drawn once more to save its edit.
                        if let Some(index) = go_to {
                            self.open(index);
                        }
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

    /// One entry per group; during a search the groups without a match are dimmed. Returns the
    /// group to open.
    fn nav(&self, ui: &mut Ui, found: Option<&[(usize, Vec<Row>)]>) -> Option<usize> {
        let mut items = Vec::with_capacity(GROUPS.len());
        let mut go_to = None;
        let size = egui::vec2(NAV_WIDTH, 0.0);
        ui.allocate_ui_with_layout(size, egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for (index, group) in GROUPS.iter().enumerate() {
                let current = found.is_none() && self.selected == index;
                let dimmed = found.is_some_and(|found| found.iter().all(|(i, _)| *i != index));
                let item = widgets::nav_item(ui, group.icon, t(group.title), current, dimmed);
                if item.clicked() {
                    go_to = Some(index);
                }
                items.push(item.id);
            }
        });
        if found.is_some() {
            return go_to;
        }
        go_to.or_else(|| self.arrow_keys(ui.ctx(), &items))
    }

    /// Up/Down moves between groups unless another widget (search box, text field, stepper) or a
    /// dialog takes the keys.
    fn arrow_keys(&self, ctx: &egui::Context, nav_items: &[Id]) -> Option<usize> {
        let free = ctx.memory(|m| {
            m.top_modal_layer().is_none() && m.focused().is_none_or(|id| nav_items.contains(&id))
        });
        if !free || Popup::is_any_open(ctx) {
            return None;
        }
        let step = ctx.input(|i| {
            i32::from(i.key_pressed(Key::ArrowDown)) - i32::from(i.key_pressed(Key::ArrowUp))
        });
        let last = GROUPS.len() - 1;
        (step != 0).then(|| self.selected.saturating_add_signed(step as isize).min(last))
    }

    /// Shows a group and leaves the search.
    fn open(&mut self, index: usize) {
        self.selected = index;
        self.query.clear();
    }

    fn group(&mut self, ui: &mut Ui, core: &Core, snapshot: &Snapshot) {
        let p = Palette::of(ui.ctx());
        let group = &GROUPS[self.selected];
        ui.label(RichText::new(t(group.title)).font(semibold(18.0)));
        ui.label(RichText::new(t(group.description)).color(p.text2));
        ui.add_space(8.0);
        self.card(ui, group.rows, core, snapshot);
    }

    /// The matches of all groups, each under a small group label that jumps to the group; returns
    /// the group to open.
    fn results(
        &mut self,
        ui: &mut Ui,
        found: &[(usize, Vec<Row>)],
        core: &Core,
        snapshot: &Snapshot,
    ) -> Option<usize> {
        let p = Palette::of(ui.ctx());
        if found.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(48.0);
                let title = tr("settings.no_match", &[("query", &self.query.trim())]);
                ui.label(RichText::new(title).font(semibold(17.0)));
                ui.label(RichText::new(t("settings.no_match_hint")).color(p.text2));
            });
            return None;
        }
        let mut go_to = None;
        for (index, rows) in found {
            let group = &GROUPS[*index];
            let label = format!("{}  {}", group.icon, t(group.title));
            let link = ui.link(RichText::new(label).size(12.0));
            link.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Link, true, t(group.title)));
            if link.clicked() {
                go_to = Some(*index);
            }
            self.card(ui, rows, core, snapshot);
            ui.add_space(12.0);
        }
        go_to
    }

    fn card(&mut self, ui: &mut Ui, rows: &[Row], core: &Core, snapshot: &Snapshot) {
        let p = Palette::of(ui.ctx());
        Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(12)
            .inner_margin(16)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                for (i, row) in rows.iter().enumerate() {
                    if i > 0 {
                        ui.separator();
                    }
                    self.row(ui, *row, core, snapshot);
                }
            });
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
