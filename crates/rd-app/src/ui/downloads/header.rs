//! Header (title, summary, speed meter, Start/Pause all), filter bar and the first-start empty state.

use eframe::egui::{
    self, Button, Frame, Layout, Margin, Panel, RichText, Role, Stroke, TextEdit, Ui, Vec2,
    WidgetInfo,
};

use super::DownloadsView;
use super::model::Filter;
use crate::core::{Command, Core};
use crate::ui::i18n::{t, tr};
use crate::ui::theme::{Palette, bold, semibold};
use crate::ui::toasts::Toasts;
use crate::ui::{COMMAND_KEY, format, widgets};

const MB: u64 = 1_000_000;
const LIMIT_PRESETS: [u64; 5] = [0, 1, 5, 10, 25];

/// Returns true when "Add links" was pressed.
pub fn show(view: &mut DownloadsView, ui: &mut Ui, core: &Core, toasts: &mut Toasts) -> bool {
    let p = Palette::of(ui.ctx());
    let frame = Frame::new()
        .fill(p.surface)
        .inner_margin(Margin::symmetric(24, 16))
        .stroke(Stroke::new(1.0, p.border));
    let mut add = false;
    Panel::top("header").frame(frame).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new(t("page.downloads")).font(bold(22.0)));
                summary(view, ui);
            });
            ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                add = primary(ui, t("header.add"), 36.0).clicked();
                if view.model.packages.is_empty() {
                    return;
                }
                let any_going = view.model.packages.iter().any(|p| p.status.is_going());
                let label = if any_going {
                    t("header.pause_all")
                } else {
                    t("header.start_all")
                };
                if ui
                    .add(Button::new(label).min_size(Vec2::new(0.0, 36.0)))
                    .clicked()
                {
                    view.start_or_pause_all(core);
                }
                clean_up(view, ui, core, toasts);
                meter(view, ui, core);
            });
        });
    });
    add
}

fn clean_up(view: &mut DownloadsView, ui: &mut Ui, core: &Core, toasts: &mut Toasts) {
    let any = !view.model.finished.is_empty();
    let label = t("header.clean_up");
    let button = Button::new(format!("✨  {label}")).min_size(Vec2::new(0.0, 36.0));
    let response = ui.add_enabled(any, button);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, any, label));
    if response
        .on_hover_text(t("header.clean_up_hint"))
        .on_disabled_hover_text(t("header.clean_up_none"))
        .clicked()
    {
        view.clean_up(core, toasts);
    }
}

fn primary(ui: &mut Ui, label: &str, height: f32) -> egui::Response {
    widgets::primary(ui, label, height)
        .on_hover_text(tr("header.add_hint", &[("key", &COMMAND_KEY)]))
}

fn summary(view: &DownloadsView, ui: &mut Ui) {
    let p = Palette::of(ui.ctx());
    let model = &view.model;
    if model.packages.is_empty() {
        ui.label(RichText::new(t("header.nothing")).size(13.0).color(p.text2));
        return;
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let text = tr(
            "header.summary",
            &[
                ("count", &model.downloading),
                ("left", &format::bytes(model.left)),
            ],
        );
        ui.label(RichText::new(text).size(13.0).color(p.text2));
        let attention = model.counts[2];
        if attention > 0 {
            let needs = if attention == 1 {
                t("header.needs_one").to_owned()
            } else {
                tr("header.needs_many", &[("count", &attention)])
            };
            ui.label(RichText::new(" · ").size(13.0).color(p.text2));
            ui.label(RichText::new(needs).font(semibold(13.0)).color(p.warn));
        }
    });
}

fn meter(view: &mut DownloadsView, ui: &mut Ui, core: &Core) {
    let p = Palette::of(ui.ctx());
    Frame::new()
        .fill(p.surface2)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(14)
        .inner_margin(Margin {
            left: 14,
            right: 6,
            top: 6,
            bottom: 6,
        })
        .show(ui, |ui| {
            // Added in reverse: the header's right side is laid out right to left.
            limit_menu(view, ui, core);
            let samples = view.speed_history.make_contiguous();
            widgets::sparkline(ui, samples, view.limit, Vec2::new(180.0, 40.0));
            let column = Layout::top_down(egui::Align::Min);
            ui.allocate_ui_with_layout(Vec2::new(96.0, 40.0), column, |ui| {
                let speed = format::speed(view.model.snapshot.speed);
                ui.label(RichText::new(speed).font(bold(17.0)));
                let limit = match view.limit {
                    Some(limit) => tr("header.limit", &[("speed", &format::speed(limit))]),
                    None => t("header.no_limit").to_owned(),
                };
                ui.label(RichText::new(limit).size(11.0).color(p.text2));
            });
        })
        .response
        .on_hover_text(t("header.meter_hint"));
}

fn limit_menu(view: &mut DownloadsView, ui: &mut Ui, core: &Core) {
    let response = ui.menu_button("⏱", |ui| {
        for preset in LIMIT_PRESETS {
            let limit = (preset > 0).then_some(preset * MB);
            let label = if preset == 0 {
                t("header.limit_none").to_owned()
            } else {
                format!("{preset} MB/s")
            };
            if ui
                .add(Button::selectable(view.limit == limit, label))
                .clicked()
            {
                view.limit = limit;
                core.send(Command::SetSpeedLimit {
                    enabled: limit.is_some(),
                    bytes_per_sec: limit.unwrap_or(MB),
                });
                ui.close();
            }
        }
    });
    let response = response.response.on_hover_text(t("header.speed_limit"));
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, t("header.speed_limit")));
}

pub fn toolbar(view: &mut DownloadsView, ui: &mut Ui) {
    let p = Palette::of(ui.ctx());
    ui.horizontal(|ui| {
        Frame::new()
            .fill(p.surface2)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(10)
            .inner_margin(3)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (filter, count) in Filter::ALL.into_iter().zip(view.model.counts) {
                    let count_color = if filter == Filter::NeedsYou && count > 0 {
                        p.warn
                    } else {
                        p.text3
                    };
                    let button = Button::selectable(
                        view.filter == filter,
                        (
                            RichText::new(filter.label()).font(semibold(14.0)),
                            RichText::new(count.to_string())
                                .size(12.0)
                                .color(count_color),
                        ),
                    );
                    if ui.add(button).clicked() && view.filter != filter {
                        view.filter = filter;
                        view.dirty = true;
                    }
                }
            });
        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new("/").size(11.0).color(p.text2))
                .on_hover_text(t("header.focus_filter"));
            let search = ui.add(
                TextEdit::singleline(&mut view.query)
                    .hint_text(t("header.filter_hint"))
                    .desired_width(240.0)
                    .min_size(Vec2::new(0.0, 36.0)),
            );
            if std::mem::take(&mut view.focus_search) {
                search.request_focus();
            }
            if search.changed() {
                view.dirty = true;
            }
        });
    });
    ui.add_space(8.0);
}

/// First start: no downloads yet. Returns true when "Add links" was pressed.
pub fn empty_state(ui: &mut Ui) -> bool {
    let p = Palette::of(ui.ctx());
    let mut add = false;
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() / 2.0 - 160.0).max(24.0));
        Frame::new()
            .stroke(Stroke::new(2.0, p.border))
            .corner_radius(20)
            .inner_margin(Margin::symmetric(56, 48))
            .show(ui, |ui| {
                ui.set_max_width(440.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("↓").size(30.0).color(p.accent));
                    ui.label(RichText::new(t("empty.title")).font(bold(22.0)));
                    ui.label(RichText::new(t("empty.text")).color(p.text2));
                    ui.add_space(8.0);
                    add = primary(ui, t("header.add"), 44.0).clicked();
                });
            });
    });
    add
}
