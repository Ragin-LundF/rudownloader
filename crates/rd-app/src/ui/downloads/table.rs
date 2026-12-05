//! The virtual package table: only visible rows are laid out, so 10,000 rows cost the same as 20.

use eframe::egui::{
    Align, Button, Color32, FontId, Label, Layout, Popup, Response, RichText, Role, Sense, Ui,
    WidgetInfo, vec2,
};
use egui_extras::{Column, TableBuilder, TableRow};

use super::DownloadsView;
use super::model::{Row, Selected, Status, fraction};
use crate::clipboard::ClipboardWatcher;
use crate::core::Core;
use crate::ui::i18n::{t, tr};
use crate::ui::theme::{Palette, semibold};
use crate::ui::toasts::Toasts;
use crate::ui::{format, widgets};

const PACKAGE_HEIGHT: f32 = 56.0;
const LINK_HEIGHT: f32 = 40.0;

/// What a row's buttons asked for; applied after the table so the model isn't borrowed.
enum Action {
    Select(Selected),
    Expand(Selected, bool),
    Toggle(Selected),
    ForceStart(Selected),
    OpenFolder(Selected),
    CopyLinks(Selected),
    Remove(Selected),
    DeleteFiles(Selected),
}

pub fn show(
    view: &mut DownloadsView,
    ui: &mut Ui,
    core: &Core,
    toasts: &mut Toasts,
    clipboard: Option<&ClipboardWatcher>,
) {
    if view.model.rows.is_empty() {
        no_match(view, ui);
        return;
    }
    let p = Palette::of(ui.ctx());
    let mut actions = Vec::new();
    let mut table = TableBuilder::new(ui)
        .id_salt("downloads")
        .sense(Sense::click())
        .cell_layout(Layout::left_to_right(Align::Center))
        .column(Column::exact(28.0))
        .column(Column::remainder().at_least(160.0).clip(true))
        .column(Column::exact(180.0))
        .column(Column::exact(84.0))
        .column(Column::exact(84.0))
        .column(Column::exact(150.0).clip(true))
        .column(Column::exact(64.0));
    if let Some(row) = view.scroll_to.take() {
        table = table.scroll_to_row(row, None);
    }
    table
        .header(28.0, |mut header| {
            let titles = [
                "",
                "col.name",
                "col.progress",
                "col.speed",
                "col.eta",
                "col.status",
                "",
            ];
            for (index, title) in titles.into_iter().map(t).enumerate() {
                let align = if matches!(index, 3 | 4) {
                    Layout::right_to_left(Align::Center)
                } else {
                    Layout::left_to_right(Align::Center)
                };
                header.col(|ui| {
                    ui.with_layout(align, |ui| {
                        ui.label(RichText::new(title).font(semibold(12.0)).color(p.text3));
                    });
                });
            }
        })
        .body(|body| {
            let open_menu = std::mem::take(&mut view.open_menu);
            let model = &view.model;
            let heights = model.rows.iter().map(|row| match row {
                Row::Package(_) => PACKAGE_HEIGHT,
                Row::Link { .. } => LINK_HEIGHT,
            });
            body.heterogeneous_rows(heights, |mut row| {
                let item = model.rows[row.index()];
                let selected = model.selected_of(item);
                row.set_selected(view.selected == Some(selected));
                let name = match item {
                    Row::Package(index) => package_row(view, &mut row, p, index, &mut actions),
                    Row::Link { package, link } => link_row(view, &mut row, p, package, link),
                };
                let response = row.response();
                response.widget_info(|| {
                    WidgetInfo::selected(Role::Row, true, view.selected == Some(selected), &name)
                });
                if response.clicked() || response.secondary_clicked() {
                    actions.push(Action::Select(selected));
                }
                let status = match item {
                    Row::Package(index) => model.packages[index].status,
                    Row::Link { package, link } => Status::of(model.link(package, link)),
                };
                let by_key = open_menu && view.selected == Some(selected);
                context_menu(&response, by_key, selected, status, &mut actions);
            });
        });
    for action in actions {
        match action {
            Action::Select(selected) => view.selected = Some(selected),
            Action::Expand(Selected::Package(id), open) => view.set_expanded(id, open),
            Action::Expand(Selected::Link(_), _) => {}
            Action::Toggle(selected) => view.toggle(selected, core),
            Action::ForceStart(selected) => view.force_start(selected, core),
            Action::OpenFolder(selected) => view.open_folder(selected, ui.ctx(), toasts),
            Action::CopyLinks(selected) => view.copy_links(selected, ui.ctx(), clipboard),
            Action::Remove(selected) => view.remove(selected, core, toasts),
            Action::DeleteFiles(selected) => view.ask_delete_files(selected),
        }
    }
}

/// Right click on a row, or Shift+F10 / Menu key on the selected row (opened below its name).
fn context_menu(
    response: &Response,
    by_key: bool,
    selected: Selected,
    status: Status,
    actions: &mut Vec<Action>,
) {
    let id = Popup::default_response_id(response);
    if by_key {
        Popup::open_id(&response.ctx, id);
    }
    let mut popup = Popup::context_menu(response);
    if Popup::position_of_id(&response.ctx, id).is_none() {
        popup = popup.at_position(response.rect.left_bottom() + vec2(60.0, 0.0));
    }
    popup.show(|ui| {
        ui.set_min_width(230.0);
        let p = Palette::of(ui.ctx());
        let mut item = |ui: &mut Ui, enabled: bool, label: &str, keys: &str, action: Action| {
            let button = Button::new(label).shortcut_text(keys);
            if ui.add_enabled(enabled, button).clicked() {
                actions.push(action);
            }
        };
        if status.is_going() {
            item(
                ui,
                true,
                t("menu.pause"),
                t("key.space"),
                Action::Toggle(selected),
            );
        } else {
            let label = match status {
                Status::Paused => t("menu.resume"),
                Status::Failed | Status::Offline => t("menu.retry"),
                _ => t("menu.start"),
            };
            item(
                ui,
                status.can_start(),
                label,
                t("key.space"),
                Action::Toggle(selected),
            );
        }
        let forceable = status != Status::Downloading && (status.is_going() || status.can_start());
        item(
            ui,
            forceable,
            t("menu.force"),
            "",
            Action::ForceStart(selected),
        );
        item(
            ui,
            true,
            t("menu.open_folder"),
            t("key.enter"),
            Action::OpenFolder(selected),
        );
        let copy = match selected {
            Selected::Package(_) => t("menu.copy_links"),
            Selected::Link(_) => t("menu.copy_link"),
        };
        item(ui, true, copy, "", Action::CopyLinks(selected));
        ui.separator();
        item(
            ui,
            true,
            t("menu.remove"),
            t("key.del"),
            Action::Remove(selected),
        );
        let delete = RichText::new(t("menu.delete_files")).color(p.err);
        if ui
            .add(Button::new(delete))
            .on_hover_text(t("menu.delete_hint"))
            .clicked()
        {
            actions.push(Action::DeleteFiles(selected));
        }
    });
}

/// Space above a vertical block of `lines` (font, gap below) so it sits in the middle of the cell.
fn center_block(ui: &mut Ui, lines: &[(FontId, f32)], extra: f32) {
    let height: f32 = ui.fonts_mut(|fonts| {
        lines
            .iter()
            .map(|(font, gap)| fonts.row_height(font) + gap)
            .sum()
    });
    ui.add_space(((ui.available_height() - height - extra) / 2.0).max(0.0));
}

/// `text3` is too faint on the selected-row fill (dark: 4.09:1); `text2` passes 4.5:1.
fn dim(p: &Palette, selected: bool) -> Color32 {
    if selected { p.text2 } else { p.text3 }
}

fn package_row(
    view: &DownloadsView,
    row: &mut TableRow<'_, '_>,
    p: &Palette,
    index: usize,
    actions: &mut Vec<Action>,
) -> String {
    let model = &view.model;
    let summary = &model.packages[index];
    let package = model.package(summary);
    let selected = Selected::Package(package.id);
    let open = view.expanded.contains(&package.id);
    row.col(|ui| {
        let (icon, hint) = if open {
            ("⏷", t("row.collapse"))
        } else {
            ("⏵", t("row.expand"))
        };
        if icon_button(ui, icon, hint).clicked() {
            actions.push(Action::Expand(selected, !open));
        }
    });
    let is_selected = view.selected == Some(selected);
    row.col(|ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            center_block(
                ui,
                &[(semibold(14.0), 2.0), (FontId::proportional(12.0), 0.0)],
                0.0,
            );
            ui.add(Label::new(RichText::new(&package.name).font(semibold(14.0))).truncate());
            let reason = package.links.iter().find_map(|link| match &link.status {
                rd_core::LinkStatus::Failed { reason } => Some(reason.as_str()),
                _ => None,
            });
            let meta = match reason {
                Some(reason) => RichText::new(reason).color(p.err),
                None => {
                    let host = package
                        .links
                        .first()
                        .and_then(|link| link.url.host_str())
                        .unwrap_or("");
                    let key = if summary.links == 1 {
                        "row.files_one"
                    } else {
                        "row.files_many"
                    };
                    let text = tr(key, &[("host", &host), ("count", &summary.links)]);
                    RichText::new(text).color(p.text2)
                }
            };
            ui.add(Label::new(meta.size(12.0)).truncate());
        });
    });
    row.col(|ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 5.0;
            center_block(ui, &[(FontId::proportional(12.0), 0.0)], 6.0 + 5.0);
            widgets::progress_bar(ui, summary.fraction(), summary.status, 6.0);
            let text = match (summary.status, summary.total) {
                (Status::Finished, Some(total)) => {
                    tr("progress.done", &[("total", &format::bytes(total))])
                }
                (_, Some(total)) => tr(
                    "progress.of",
                    &[
                        ("done", &format::bytes(summary.downloaded)),
                        ("total", &format::bytes(total)),
                        ("percent", &(summary.fraction() * 100.0).floor()),
                    ],
                ),
                (_, None) => tr(
                    "progress.unknown",
                    &[("done", &format::bytes(summary.downloaded))],
                ),
            };
            ui.add(Label::new(RichText::new(text).size(12.0).color(p.text2)).truncate());
        });
    });
    right_aligned(row, RichText::new(format::speed(summary.speed)).size(13.0));
    let eta = format::eta(summary.remaining(), summary.speed);
    right_aligned(
        row,
        RichText::new(eta).size(13.0).color(dim(p, is_selected)),
    );
    row.col(|ui| {
        widgets::pill(ui, summary.status);
    });
    let show_actions = is_selected || row.response().hovered();
    row.col(|ui| {
        if !show_actions {
            return;
        }
        let button = match summary.status {
            status if status.is_going() => Some(("⏸", t("row.pause"))),
            Status::Paused => Some(("▶", t("row.resume"))),
            Status::Failed | Status::Offline => Some(("⟳", t("row.retry"))),
            _ => None,
        };
        if let Some((icon, hint)) = button
            && icon_button(ui, icon, hint).clicked()
        {
            actions.push(Action::Toggle(selected));
        }
    });
    package.name.clone()
}

fn link_row(
    view: &DownloadsView,
    row: &mut TableRow<'_, '_>,
    p: &Palette,
    package: usize,
    link: usize,
) -> String {
    let link = view.model.link(package, link);
    let status = Status::of(link);
    let muted = dim(
        p,
        view.selected == Some(super::model::Selected::Link(link.id)),
    );
    row.col(|_| {});
    row.col(|ui| {
        ui.add_space(42.0);
        if let Some((note, problem)) = super::model::account_note(link) {
            let (icon, color) = if problem {
                ("⚠", p.err)
            } else {
                ("👤", p.text3)
            };
            let mark = ui.add(Label::new(RichText::new(icon).size(12.0).color(color)));
            mark.on_hover_text(&note)
                .widget_info(|| WidgetInfo::labeled(Role::Label, true, &note));
        }
        ui.add(Label::new(RichText::new(&link.file_name).size(13.0)).truncate());
    });
    row.col(|ui| {
        widgets::progress_bar(
            ui,
            fraction(status, link.downloaded, link.total),
            status,
            6.0,
        );
    });
    let size = link.total.map_or_else(|| "–".to_owned(), format::bytes);
    right_aligned(row, RichText::new(size).size(13.0).color(muted));
    row.col(|_| {});
    let word = match status {
        Status::Finished => t("row.done"),
        Status::Downloading if link.downloaded == 0 => t("row.waiting"),
        Status::Downloading => t("row.loading"),
        other => other.label(),
    };
    row.col(|ui| {
        ui.label(RichText::new(word).size(12.0).color(muted));
    });
    row.col(|_| {});
    link.file_name.clone()
}

/// A frameless glyph button; screen readers get `hint` instead of the glyph.
fn icon_button(ui: &mut Ui, icon: &str, hint: &str) -> Response {
    let response = ui.add(Button::new(icon).frame(false)).on_hover_text(hint);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, hint));
    response
}

fn right_aligned(row: &mut TableRow<'_, '_>, text: RichText) {
    row.col(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(text);
        });
    });
}

fn no_match(view: &DownloadsView, ui: &mut Ui) {
    let p = Palette::of(ui.ctx());
    let hint = if view.filter == super::model::Filter::NeedsYou {
        t("table.all_good")
    } else {
        t("table.try_other")
    };
    ui.vertical_centered(|ui| {
        ui.add_space(64.0);
        ui.label(RichText::new(t("table.no_match")).font(semibold(17.0)));
        ui.label(RichText::new(hint).color(p.text2));
    });
}
