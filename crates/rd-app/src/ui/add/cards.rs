//! Result cards: one per media item (mode switch, quality options) and one per link that couldn't be read.

use eframe::egui::{
    self, Align2, Button, CornerRadius, FontId, Frame, Margin, RadioButton, RichText, Role, Sense,
    Stroke, Ui, Vec2, WidgetInfo,
};

use super::model::{BrokenCard, Card, Choice, MediaCard, Mode, Problem};
use crate::core::{Command, Core};
use crate::ui::format;
use crate::ui::i18n::t;
use crate::ui::theme::{Palette, semibold};

/// Narrowest quality tile, gap included; the tiles of a row share the card's width.
const TILE_MIN_WIDTH: f32 = 230.0;

pub fn show(ui: &mut Ui, card: &Card, core: &Core) {
    let p = Palette::of(ui.ctx());
    let stroke = match card {
        Card::Media(_) => p.border,
        Card::Broken(_) => p.err,
    };
    ui.add_space(8.0);
    Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, stroke))
        .corner_radius(14)
        .inner_margin(16)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            match card {
                Card::Media(card) => media(ui, card, core),
                Card::Broken(card) => broken(ui, card, core),
            }
        });
}

fn media(ui: &mut Ui, card: &MediaCard, core: &Core) {
    let p = Palette::of(ui.ctx());
    let select = |index: usize| {
        core.send(Command::SelectVariant {
            link: card.link,
            index,
        });
    };
    // A plain file: one variant, nothing to choose; its size goes into the source line.
    let single = card.choices.len() == 1 && card.best_audio.is_none();
    ui.horizontal_top(|ui| {
        let icon = match card.mode {
            _ if single => "↓",
            Mode::Video => "▶",
            Mode::Audio => "♪",
        };
        thumbnail(ui, icon);
        ui.vertical(|ui| {
            ui.set_width(ui.available_width() - 40.0);
            ui.add(egui::Label::new(RichText::new(&card.title).font(semibold(16.0))).truncate());
            let mut source = format!("{} · {}", card.host, card.file_name);
            if let Some(size) = card.choices.first().and_then(|c| c.size).filter(|_| single) {
                source = format!("{source} · {}", format::bytes(size));
            }
            ui.add(egui::Label::new(RichText::new(source).size(13.0).color(p.text2)).truncate());
            if let (Some(video), Some(audio)) = (card.best_video, card.best_audio) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let on_video = card.mode == Mode::Video;
                    if ui.selectable_label(on_video, t("card.video")).clicked() && !on_video {
                        select(video);
                    }
                    if ui
                        .selectable_label(!on_video, t("card.audio_only"))
                        .clicked()
                        && on_video
                    {
                        select(audio);
                    }
                });
            }
        });
        remove_button(ui, card.link, core);
    });
    if single {
        return;
    }
    ui.add_space(8.0);
    let field = match card.mode {
        Mode::Video => t("card.quality"),
        Mode::Audio => t("card.audio_format"),
    };
    ui.label(RichText::new(field).size(12.0).color(p.text2));
    let gap = ui.spacing().item_spacing.x;
    let columns = ((ui.available_width() + gap) / TILE_MIN_WIDTH)
        .floor()
        .max(1.0);
    let tile_width = (ui.available_width() + gap) / columns - gap;
    // Rows by hand: `horizontal_wrapped` can't wrap frames, it doesn't know their width up front.
    for row in card.choices.chunks(columns as usize) {
        ui.horizontal_top(|ui| {
            for choice in row {
                if option(ui, choice, tile_width) && !choice.selected {
                    select(choice.index);
                }
            }
        });
    }
}

fn thumbnail(ui: &mut Ui, icon: &str) {
    let p = Palette::of(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(Vec2::new(168.0, 94.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(10), p.surface3);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        icon,
        FontId::proportional(28.0),
        p.text3,
    );
}

/// A radio tile: label, codecs and size, tag; returns true when its radio button is clicked.
fn option(ui: &mut Ui, choice: &Choice, width: f32) -> bool {
    let p = Palette::of(ui.ctx());
    let (fill, stroke) = if choice.selected {
        (p.accent_soft, p.accent)
    } else {
        (p.surface, p.border)
    };
    let tile = Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, stroke))
        .corner_radius(10)
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            // Inner margin and stroke on both sides.
            ui.set_width(width - 26.0);
            ui.vertical(|ui| {
                let label = RichText::new(&choice.label).font(semibold(14.0));
                let radio = ui.add(RadioButton::new(choice.selected, label));
                let size = choice.size.map(|size| format!("~{}", format::bytes(size)));
                let detail: Vec<&str> = [Some(choice.detail.as_str()), size.as_deref()]
                    .into_iter()
                    .flatten()
                    .filter(|text| !text.is_empty())
                    .collect();
                if !detail.is_empty() {
                    ui.label(RichText::new(detail.join(" · ")).size(12.0).color(p.text2));
                }
                if let Some(tag) = choice.tag {
                    ui.label(RichText::new(tag).font(semibold(11.0)).color(p.accent));
                }
                radio.clicked()
            })
            .inner
        });
    tile.inner
}

fn broken(ui: &mut Ui, card: &BrokenCard, core: &Core) {
    let p = Palette::of(ui.ctx());
    ui.horizontal_top(|ui| {
        ui.label(RichText::new("⚠").size(22.0).color(p.err));
        ui.vertical(|ui| {
            ui.set_width(ui.available_width() - 40.0);
            ui.label(RichText::new(card.problem.title()).font(semibold(15.0)));
            ui.label(RichText::new(card.url.as_str()).size(13.0).color(p.text3));
            ui.label(RichText::new(card.problem.hint()).size(13.0).color(p.text2));
            if let Some(action) = card.problem.action()
                && ui.add(Button::new(action).small()).clicked()
            {
                core.send(Command::Recheck {
                    link: card.link,
                    allow_local: card.problem == Problem::LocalAddress,
                });
            }
        });
        remove_button(ui, card.link, core);
    });
}

fn remove_button(ui: &mut Ui, link: rd_core::LinkId, core: &Core) {
    let remove = ui
        .add(Button::new("×").frame(false))
        .on_hover_text(t("card.remove"));
    remove.widget_info(|| WidgetInfo::labeled(Role::Button, true, t("card.remove")));
    if remove.clicked() {
        core.send(Command::Remove {
            links: vec![link],
            delete_files: false,
        });
    }
}
