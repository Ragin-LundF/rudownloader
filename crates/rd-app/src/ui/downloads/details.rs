//! Details of the selected package or file: status, actions, where it goes, its files.

use eframe::egui::{Button, Grid, Label, RichText, Ui};

use super::DownloadsView;
use super::model::{Selected, Status, fraction};
use crate::core::{Core, LinkView, PackageView};
use crate::ui::i18n::{t, tr};
use crate::ui::theme::{Palette, bold, semibold};
use crate::ui::toasts::Toasts;
use crate::ui::{format, widgets};

pub fn show(
    view: &mut DownloadsView,
    ui: &mut Ui,
    selected: Selected,
    core: &Core,
    toasts: &mut Toasts,
) {
    let Some((package, status, downloaded, total)) = facts(view, selected) else {
        return;
    };
    let p = Palette::of(ui.ctx());
    let name = match selected {
        Selected::Package(_) => package.name.clone(),
        Selected::Link(id) => link(package, id)
            .map(|l| l.file_name.clone())
            .unwrap_or_default(),
    };
    widgets::pill(ui, status);
    ui.add(Label::new(RichText::new(&name).font(bold(17.0))).wrap());
    let progress = match total {
        Some(total) => tr(
            "progress.of",
            &[
                ("done", &format::bytes(downloaded)),
                ("total", &format::bytes(total)),
                (
                    "percent",
                    &(fraction(status, downloaded, Some(total)) * 100.0).floor(),
                ),
            ],
        ),
        None => tr("progress.unknown", &[("done", &format::bytes(downloaded))]),
    };
    ui.label(RichText::new(progress).size(13.0).color(p.text2));
    if let Some(reason) = failure(package, selected) {
        ui.label(RichText::new(reason).size(13.0).color(p.err));
    }
    if let Selected::Link(id) = selected
        && let Some((note, problem)) = link(package, id).and_then(super::model::account_note)
    {
        let color = if problem { p.err } else { p.text2 };
        ui.label(RichText::new(note).size(13.0).color(color));
    }
    if status.is_dead() {
        let hint = t("details.dead_hint");
        ui.label(RichText::new(hint).size(13.0).color(p.text2));
    }
    ui.add_space(12.0);
    let mut remove = false;
    ui.horizontal_wrapped(|ui| {
        let toggle = match status {
            s if s.is_going() => Some(t("action.pause_icon")),
            Status::Paused => Some(t("action.resume_icon")),
            Status::Failed | Status::Offline => Some(t("action.retry_icon")),
            _ => None,
        };
        if let Some(label) = toggle
            && ui.button(label).clicked()
        {
            view.toggle(selected, core);
        }
        let button = Button::new(RichText::new(t("action.remove_icon")).color(p.err)).frame(false);
        remove = ui
            .add(button)
            .on_hover_text(t("details.remove_hint"))
            .clicked();
    });
    ui.add_space(24.0);
    section(ui, t("details.title"));
    let host = package
        .links
        .first()
        .and_then(|l| l.url.host_str())
        .unwrap_or("–")
        .to_owned();
    Grid::new("details-kv")
        .num_columns(2)
        .spacing([10.0, 6.0])
        .show(ui, |ui| {
            let row = |ui: &mut Ui, key: &str, value: String| {
                ui.label(RichText::new(key).size(13.0).color(p.text2));
                ui.add(Label::new(RichText::new(value).size(13.0)).wrap());
                ui.end_row();
            };
            row(
                ui,
                t("details.saved_to"),
                package.folder.display().to_string(),
            );
            row(ui, t("details.from"), host);
            row(
                ui,
                t("details.size"),
                total.map_or_else(|| "–".to_owned(), format::bytes),
            );
        });
    if let Selected::Package(_) = selected {
        ui.add_space(24.0);
        section(ui, t("details.files"));
        for link in view.model.shown_links(package) {
            ui.horizontal(|ui| {
                let size = link.total.map_or_else(|| "–".to_owned(), format::bytes);
                ui.add(Label::new(RichText::new(&link.file_name).size(13.0)).truncate());
                ui.label(RichText::new(size).size(13.0).color(p.text3));
            });
        }
    }
    if remove {
        view.remove(selected, core, toasts);
    }
}

/// The package behind the selection plus status and progress of what is selected.
fn facts(
    view: &DownloadsView,
    selected: Selected,
) -> Option<(&PackageView, Status, u64, Option<u64>)> {
    let model = &view.model;
    model.packages.iter().find_map(|row| {
        let package = model.package(row);
        match selected {
            Selected::Package(id) => {
                (id == package.id).then_some((package, row.status, row.downloaded, row.total))
            }
            Selected::Link(id) => {
                link(package, id).map(|l| (package, Status::of(l), l.downloaded, l.total))
            }
        }
    })
}

fn link(package: &PackageView, id: rd_core::LinkId) -> Option<&LinkView> {
    package.links.iter().find(|link| link.id == id)
}

fn failure(package: &PackageView, selected: Selected) -> Option<&str> {
    package
        .links
        .iter()
        .filter(|l| matches!(selected, Selected::Package(_)) || Selected::Link(l.id) == selected)
        .find_map(|l| match &l.status {
            rd_core::LinkStatus::Failed { reason } => Some(reason.as_str()),
            _ => None,
        })
}

fn section(ui: &mut Ui, title: &str) {
    let p = Palette::of(ui.ctx());
    ui.label(RichText::new(title).font(semibold(13.0)).color(p.text2));
}
