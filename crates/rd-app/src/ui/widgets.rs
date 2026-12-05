//! Custom-painted pieces of the design: progress bar, status pill, sparkline, rail and nav items.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Pos2, Response, Role, Sense, Shape, Stroke, Ui,
    Vec2, WidgetInfo, epaint::Mesh,
};

use super::downloads::model::Status;
use super::theme::{Palette, semibold};

/// Bar colour, pill text and pill background for a status; colour never stands alone (icon + word).
pub fn status_colors(status: Status, p: &Palette) -> (Color32, Color32) {
    match status {
        Status::Downloading => (p.accent, p.accent_soft),
        Status::Finished => (p.ok, p.ok_soft),
        Status::Failed
        | Status::Offline
        | Status::Unreadable
        | Status::OfflineAtCheck
        | Status::Drm => (p.err, p.err_soft),
        Status::Queued | Status::Paused | Status::Ready | Status::Unknown => (p.text2, p.surface3),
    }
}

pub fn status_icon(status: Status) -> &'static str {
    match status {
        Status::Downloading => "↓",
        Status::Finished => "✓",
        Status::Failed | Status::Offline | Status::Unreadable | Status::OfflineAtCheck => "⚠",
        Status::Drm => "⊘",
        Status::Queued | Status::Ready | Status::Unknown => "⏱",
        Status::Paused => "⏸",
    }
}

pub fn progress_bar(ui: &mut Ui, fraction: f32, status: Status, height: f32) -> Response {
    let p = Palette::of(ui.ctx());
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
    let radius = CornerRadius::same((height / 2.0) as u8);
    let painter = ui.painter();
    painter.rect_filled(rect, radius, p.surface3);
    let fill = match status {
        Status::Queued | Status::Paused | Status::Ready | Status::Unknown => p.text3,
        _ => status_colors(status, p).0,
    };
    if fraction > 0.0 {
        let mut done = rect;
        done.set_width(rect.width() * fraction.clamp(0.0, 1.0));
        painter.rect_filled(done, radius, fill);
    }
    response.widget_info(|| {
        WidgetInfo::labeled(
            Role::ProgressIndicator,
            true,
            format!("{:.0} %", fraction * 100.0),
        )
    });
    response
}

pub fn pill(ui: &mut Ui, status: Status) -> Response {
    let (fg, bg) = status_colors(status, Palette::of(ui.ctx()));
    tag(ui, status_icon(status), status.label(), fg, bg)
}

/// A rounded icon-and-word pill; screen readers get the word.
pub fn tag(ui: &mut Ui, icon: &str, label: &str, fg: Color32, bg: Color32) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(format!("{icon}  {label}"), semibold(12.0), fg);
    let (rect, response) = tag_shape(ui, galley.size().x, label, bg);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, fg);
    response
}

/// A [`tag`] whose icon is a spinner: work in progress.
pub fn spinner_tag(ui: &mut Ui, label: &str, fg: Color32, bg: Color32) -> Response {
    const SPIN: f32 = 12.0;
    const GAP: f32 = 6.0;
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), semibold(12.0), fg);
    let (rect, response) = tag_shape(ui, SPIN + GAP + galley.size().x, label, bg);
    let left = rect.left() + TAG_PADDING;
    let spinner = egui::Rect::from_min_size(
        Pos2::new(left, rect.center().y - SPIN / 2.0),
        Vec2::splat(SPIN),
    );
    egui::Spinner::new().color(fg).paint_at(ui, spinner);
    let text = Pos2::new(left + SPIN + GAP, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(text, galley, fg);
    response
}

const TAG_PADDING: f32 = 9.0;

fn tag_shape(ui: &mut Ui, content_width: f32, label: &str, bg: Color32) -> (egui::Rect, Response) {
    let size = Vec2::new(content_width + 2.0 * TAG_PADDING, 24.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(12), bg);
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, label));
    (rect, response)
}

/// Line plus soft fill of the last samples; `limit` draws a dashed line.
pub fn sparkline(ui: &mut Ui, samples: &[u64], limit: Option<u64>, size: Vec2) {
    let p = Palette::of(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let peak = samples
        .iter()
        .copied()
        .chain(limit)
        .max()
        .unwrap_or(0)
        .max(1) as f32
        * 1.15;
    let y = |value: u64| rect.bottom() - value as f32 / peak * rect.height();
    let step = rect.width() / (samples.len().max(2) - 1) as f32;
    let points: Vec<Pos2> = samples
        .iter()
        .enumerate()
        .map(|(i, &value)| Pos2::new(rect.left() + i as f32 * step, y(value)))
        .collect();
    let mut fill = Mesh::default();
    let soft = p.accent.gamma_multiply(0.18);
    for pair in points.windows(2) {
        let base = fill.vertices.len() as u32;
        for pos in [
            pair[0],
            pair[1],
            Pos2::new(pair[1].x, rect.bottom()),
            Pos2::new(pair[0].x, rect.bottom()),
        ] {
            fill.colored_vertex(pos, soft);
        }
        fill.add_triangle(base, base + 1, base + 2);
        fill.add_triangle(base, base + 2, base + 3);
    }
    let painter = ui.painter_at(rect);
    painter.add(Shape::mesh(fill));
    painter.add(Shape::line(points, Stroke::new(2.0, p.accent)));
    if let Some(limit) = limit {
        let y = y(limit);
        painter.extend(Shape::dashed_line(
            &[Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)],
            Stroke::new(1.5, p.text3),
            6.0,
            6.0,
        ));
    }
}

/// The one accent-filled action of a screen.
pub fn primary(ui: &mut Ui, label: &str, height: f32) -> Response {
    let p = Palette::of(ui.ctx());
    let text = egui::RichText::new(label)
        .font(semibold(14.0))
        .color(p.accent_ink);
    ui.add(
        egui::Button::new(text)
            .fill(p.accent)
            .min_size(Vec2::new(0.0, height)),
    )
}

/// Small count in the top right corner of `rect` (rail item).
/// `ink` is the text colour on `fill`.
pub fn badge(ui: &Ui, rect: egui::Rect, count: usize, fill: Color32, ink: Color32) {
    let center = rect.right_top() + Vec2::new(-14.0, 10.0);
    ui.painter().circle_filled(center, 9.0, fill);
    ui.painter().text(
        center,
        Align2::CENTER_CENTER,
        if count > 99 {
            "99+".to_owned()
        } else {
            count.to_string()
        },
        semibold(11.0),
        ink,
    );
}

/// Icon over label, accent-tinted when current.
pub fn rail_item(ui: &mut Ui, icon: &str, label: &str, current: bool, hint: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(64.0, 56.0), Sense::click());
    let fg = item_background(ui, &response, current);
    let painter = ui.painter();
    painter.text(
        rect.center_top() + Vec2::new(0.0, 20.0),
        Align2::CENTER_CENTER,
        icon,
        FontId::proportional(18.0),
        fg,
    );
    painter.text(
        rect.center_bottom() - Vec2::new(0.0, 14.0),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(11.0),
        fg,
    );
    focus_ring(ui, &response);
    response.widget_info(|| WidgetInfo::selected(Role::Button, true, current, label));
    response.on_hover_text(hint)
}

/// Icon beside label, full width, for a page's sub-navigation; `dimmed` greys out an entry that
/// has nothing to show (no search match).
pub fn nav_item(ui: &mut Ui, icon: &str, label: &str, current: bool, dimmed: bool) -> Response {
    let p = Palette::of(ui.ctx());
    let size = Vec2::new(ui.available_width(), 36.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let fg = item_background(ui, &response, current);
    let fg = if dimmed {
        p.text3.gamma_multiply(0.6)
    } else {
        fg
    };
    let painter = ui.painter();
    let left = rect.left_center();
    painter.text(
        left + Vec2::new(18.0, 0.0),
        Align2::CENTER_CENTER,
        icon,
        FontId::proportional(16.0),
        fg,
    );
    let font = if current {
        semibold(13.0)
    } else {
        FontId::proportional(13.0)
    };
    painter.text(
        left + Vec2::new(36.0, 0.0),
        Align2::LEFT_CENTER,
        label,
        font,
        fg,
    );
    focus_ring(ui, &response);
    response.widget_info(|| WidgetInfo::selected(Role::Button, !dimmed, current, label));
    response
}

/// Paints the rounded background of a rail or nav item; returns its text colour.
fn item_background(ui: &Ui, response: &Response, current: bool) -> Color32 {
    let p = Palette::of(ui.ctx());
    let (fg, bg) = match (current, response.hovered()) {
        (true, _) => (p.accent, p.accent_soft),
        (false, true) => (p.text, p.surface2),
        (false, false) => (p.text2, Color32::TRANSPARENT),
    };
    ui.painter()
        .rect_filled(response.rect, CornerRadius::same(10), bg);
    fg
}

fn focus_ring(ui: &Ui, response: &Response) {
    if response.has_focus() {
        let p = Palette::of(ui.ctx());
        ui.painter().rect_stroke(
            response.rect,
            CornerRadius::same(10),
            Stroke::new(2.0, p.accent),
            egui::StrokeKind::Inside,
        );
    }
}
