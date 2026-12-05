//! The Accounts page (04 R13, prototype `#accounts`): one row per account in the user's order with
//! its source, state pill and reason, a "…" menu per row, "Check all", the add dialog and an empty
//! state. Accounts and their states come from the core snapshot; this page keeps no copy.

mod dialog;
pub mod model;

use std::path::{Path, PathBuf};

use eframe::egui::{
    self, Align2, CentralPanel, Color32, Frame, Margin, Modal, RichText, ScrollArea, Sense, Stroke,
    Ui, Vec2,
};
use rd_core::{AccountId, AccountSource};
use rd_ytdlp::CheckProblem;

use crate::core::{AccountRefusal, AccountView, Command, Core, Snapshot};
use dialog::AddDialog;
use model::{Pill, browser_label, pill, problem, problem_key, site_label, source_line};

use super::i18n::{t, tr};
use super::theme::{Palette, bold, semibold};
use super::toasts::Toasts;
use super::widgets;

const COLUMN: f32 = 760.0;
/// YouTube's red behind the avatar letter.
const SITE_COLOR: Color32 = Color32::from_rgb(0xC4, 0x30, 0x2B);

pub struct AccountsView {
    /// For the browser list of the add dialog (R12).
    home: Option<PathBuf>,
    dialog: Option<AddDialog>,
    confirm_remove: Option<AccountId>,
}

impl AccountsView {
    pub fn new() -> Self {
        Self {
            home: std::env::home_dir(),
            dialog: None,
            confirm_remove: None,
        }
    }

    /// Whether a dropped file belongs to the open add dialog (a cookies.txt), not to Add links.
    pub fn takes_files(&self) -> bool {
        self.dialog.as_ref().is_some_and(AddDialog::takes_files)
    }

    pub fn dropped(&mut self, path: &Path) {
        if let Some(dialog) = &mut self.dialog {
            dialog.dropped(path);
        }
    }

    /// The add dialog or the Remove confirmation is open: the rest of the app takes no input.
    pub fn modal_open(&self) -> bool {
        self.dialog.is_some() || self.confirm_remove.is_some()
    }

    /// Shown in the dialog that sent it. A closed dialog was cancelled: its account is gone anyway.
    pub fn refused(&mut self, id: AccountId, reason: AccountRefusal) {
        if let Some(dialog) = &mut self.dialog {
            dialog.refused(id, reason);
        }
    }

    /// The rail badge: `bad` accounts, without the one the add dialog still waits on.
    pub fn badge(&self, snapshot: &Snapshot) -> usize {
        let pending = self.pending();
        snapshot
            .accounts
            .iter()
            .filter(|view| Some(view.account.id) != pending && view.is_bad())
            .count()
    }

    /// Until the user picks "Save anyway", the dialog's account is not on the page yet.
    fn pending(&self) -> Option<AccountId> {
        self.dialog.as_ref().and_then(AddDialog::pending)
    }

    pub fn show(&mut self, ui: &mut Ui, core: &Core, toasts: &mut Toasts) {
        let snapshot = core.snapshot();
        CentralPanel::default()
            .frame(Frame::central_panel(ui.style()).inner_margin(Margin::symmetric(24, 0)))
            .show(ui, |ui| {
                let full = ui.available_rect_before_wrap();
                let width = full.width().min(COLUMN);
                let column =
                    egui::Rect::from_center_size(full.center(), egui::vec2(width, full.height()));
                let pending = self.pending();
                let shown: Vec<&AccountView> = snapshot
                    .accounts
                    .iter()
                    .filter(|view| Some(view.account.id) != pending)
                    .collect();
                ui.scope_builder(egui::UiBuilder::new().max_rect(column), |ui| {
                    self.header(ui, core, !shown.is_empty());
                    ScrollArea::vertical().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        if shown.is_empty() {
                            self.empty(ui);
                        }
                        let last = shown.len().saturating_sub(1);
                        for (index, view) in shown.iter().copied().enumerate() {
                            self.row(ui, core, view, (index > 0, index < last));
                            ui.add_space(8.0);
                        }
                        ui.add_space(8.0);
                        let hint = RichText::new(t("accounts.hint")).size(12.0);
                        ui.label(hint.color(Palette::of(ui.ctx()).text2));
                        ui.add_space(24.0);
                    });
                });
            });
        if let Some(dialog) = &mut self.dialog
            && !dialog.show(ui.ctx(), core, &snapshot, toasts)
        {
            self.dialog = None;
        }
        self.confirm_remove(ui.ctx(), core);
    }

    fn open_dialog(&mut self) {
        self.dialog = Some(AddDialog::new(self.home.as_deref()));
    }

    fn header(&mut self, ui: &mut Ui, core: &Core, any: bool) {
        let p = Palette::of(ui.ctx());
        ui.add_space(24.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("page.accounts")).font(bold(22.0)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::primary(ui, t("accounts.add"), 32.0).clicked() {
                    self.open_dialog();
                }
                if any && ui.button(t("accounts.check_all")).clicked() {
                    core.send(Command::CheckAllAccounts);
                }
            });
        });
        let subtitle = RichText::new(t("accounts.subtitle")).color(p.text2);
        ui.add(egui::Label::new(subtitle).wrap());
        ui.add_space(16.0);
    }

    fn empty(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui.ctx());
        ui.vertical_centered(|ui| {
            ui.add_space(48.0);
            ui.label(RichText::new(t("accounts.empty_title")).font(semibold(17.0)));
            ui.label(RichText::new(t("accounts.empty_text")).color(p.text2));
            ui.add_space(12.0);
            if widgets::primary(ui, t("accounts.add"), 32.0).clicked() {
                self.open_dialog();
            }
            ui.add_space(36.0);
        });
    }

    /// `movable`: (up, down).
    fn row(&mut self, ui: &mut Ui, core: &Core, view: &AccountView, movable: (bool, bool)) {
        let p = Palette::of(ui.ctx());
        let state = pill(view);
        let border = if state == Pill::Problem {
            p.err.gamma_multiply(0.6)
        } else {
            p.border
        };
        Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, border))
            .corner_radius(12)
            .inner_margin(14)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                // Pill and menu first, from the right: the texts and fix buttons wrap in what is left.
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                    self.menu(ui, core, view, movable);
                    state_pill(ui, state);
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
                        let site = site_label(&view.account.site);
                        avatar(ui, site);
                        ui.vertical(|ui| {
                            texts(ui, view, site);
                            fix(ui, core, view, state);
                        });
                    });
                });
            });
    }

    fn menu(&mut self, ui: &mut Ui, core: &Core, view: &AccountView, (up, down): (bool, bool)) {
        let id = view.account.id;
        let response = ui.menu_button("···", |ui| {
            ui.set_min_width(180.0);
            let item = |ui: &mut Ui, enabled: bool, label: &str, command: Command| {
                if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                    core.send(command);
                    ui.close();
                }
            };
            item(
                ui,
                !view.checking,
                t("accounts.check_again"),
                Command::CheckAccount(id),
            );
            let enabled = view.account.enabled;
            let toggle = if enabled {
                t("accounts.disable")
            } else {
                t("accounts.enable")
            };
            let command = Command::EnableAccount {
                id,
                enabled: !enabled,
            };
            item(ui, true, toggle, command);
            item(
                ui,
                up,
                t("accounts.move_up"),
                Command::MoveAccount { id, up: true },
            );
            let command = Command::MoveAccount { id, up: false };
            item(ui, down, t("accounts.move_down"), command);
            ui.separator();
            let remove = RichText::new(t("accounts.remove")).color(Palette::of(ui.ctx()).err);
            if ui.button(remove).clicked() {
                self.confirm_remove = Some(id);
                ui.close();
            }
        });
        let response = response.response.on_hover_text(t("accounts.actions"));
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, t("accounts.actions"))
        });
    }

    /// Cancel has the focus, so Enter and Esc never remove.
    fn confirm_remove(&mut self, ctx: &egui::Context, core: &Core) {
        let Some(id) = self.confirm_remove else {
            return;
        };
        let p = Palette::of(ctx);
        let mut answer = None;
        let modal = Modal::new(egui::Id::unique("remove-account")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.label(RichText::new(t("accounts.remove_title")).font(bold(17.0)));
            ui.label(t("accounts.remove_text"));
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let cancel = ui.button(t("delete.cancel"));
                if ui.memory(|m| m.focused().is_none()) {
                    cancel.request_focus();
                }
                if cancel.clicked() {
                    answer = Some(false);
                }
                let remove = RichText::new(t("accounts.remove_confirm")).color(p.err);
                if ui.button(remove).clicked() {
                    answer = Some(true);
                }
            });
        });
        if modal.should_close() {
            answer.get_or_insert(false);
        }
        match answer {
            Some(true) => core.send(Command::RemoveAccount(id)),
            Some(false) => {}
            None => return,
        }
        self.confirm_remove = None;
    }
}

/// The site's first letter on a round tile.
fn avatar(ui: &mut Ui, site: &str) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(36.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 18.0, SITE_COLOR);
    let letter: String = site.chars().take(1).collect();
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        letter,
        bold(16.0),
        Color32::WHITE,
    );
}

/// Site, source line, the keychain hint while a check runs (R9), and the reason of the last failed
/// check: in the error colour when the account is `bad`, else muted (the check proved nothing, or
/// the account is off).
fn texts(ui: &mut Ui, view: &AccountView, site: &str) {
    let p = Palette::of(ui.ctx());
    ui.label(RichText::new(site).font(semibold(14.0)));
    let source = RichText::new(source_line(&view.account.source)).size(12.0);
    ui.label(source.color(p.text2));
    if let AccountSource::Browser { browser, .. } = &view.account.source
        && view.checking
        && view.keychain_prompt
    {
        let hint = tr(
            "accounts.keychain_hint",
            &[("browser", &browser_label(browser))],
        );
        ui.add(egui::Label::new(RichText::new(hint).size(12.0).color(p.text2)).wrap());
    }
    if let Some(problem) = problem(view) {
        let (prefix, color) = if view.is_bad() {
            ("⚠  ", p.err)
        } else {
            ("", p.text2)
        };
        let reason = format!("{prefix}{}", t(problem_key(problem)));
        ui.add(egui::Label::new(RichText::new(reason).size(12.0).color(color)).wrap());
    }
}

fn state_pill(ui: &mut Ui, state: Pill) {
    let p = Palette::of(ui.ctx());
    let (icon, label, fg, bg) = match state {
        Pill::Checking => {
            widgets::spinner_tag(ui, t("accounts.state.checking"), p.accent, p.accent_soft);
            return;
        }
        Pill::Off => ("⏸", t("accounts.state.off"), p.text2, p.surface3),
        Pill::Unchecked => ("○", t("accounts.state.unchecked"), p.text2, p.surface3),
        Pill::Active => ("✓", t("accounts.state.active"), p.ok, p.ok_soft),
        Pill::Problem => ("⚠", t("accounts.state.problem"), p.err, p.err_soft),
    };
    widgets::tag(ui, icon, label, fg, bg);
}

/// The way out of a `bad` state, under its reason: another check, or Safari's Full Disk Access pane.
fn fix(ui: &mut Ui, core: &Core, view: &AccountView, state: Pill) {
    if state != Pill::Problem {
        return;
    }
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        if ui.button(t("accounts.check_again")).clicked() {
            core.send(Command::CheckAccount(view.account.id));
        }
        if problem(view) == Some(CheckProblem::SafariNeedsFullDiskAccess) {
            dialog::full_disk_access_button(ui);
        }
    });
}
