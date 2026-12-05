//! Design tokens (specs/ui-prototype/DESIGN.md §3) as egui visuals plus a palette for custom painting.
//! The theme follows the system (UI-Q13).

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle,
    Theme, Visuals, epaint::text::FontTweak, epaint::text::VariationCoords,
};

/// Colours for widgets egui doesn't style itself (pills, bars, rail).
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub bg: Color32,
    pub surface: Color32,
    pub surface2: Color32,
    pub surface3: Color32,
    pub border: Color32,
    pub text: Color32,
    pub text2: Color32,
    pub text3: Color32,
    pub accent: Color32,
    pub accent_ink: Color32,
    pub accent_soft: Color32,
    pub ok: Color32,
    pub ok_soft: Color32,
    pub warn: Color32,
    pub err: Color32,
    pub err_soft: Color32,
}

const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

const fn soft(rgb: u32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied_const((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, alpha)
}

const DARK: Palette = Palette {
    bg: hex(0x12151C),
    surface: hex(0x191D26),
    surface2: hex(0x212632),
    surface3: hex(0x2A303D),
    border: hex(0x2C3240),
    text: hex(0xE9ECF2),
    text2: hex(0xA9B0BE),
    text3: hex(0x808999),
    accent: hex(0x8FA6FF),
    accent_ink: hex(0x0E1430),
    accent_soft: soft(0x8FA6FF, 36),
    ok: hex(0x5AD48A),
    ok_soft: soft(0x5AD48A, 33),
    warn: hex(0xF5BF4F),
    err: hex(0xFF7A7A),
    err_soft: soft(0xFF7A7A, 33),
};

const LIGHT: Palette = Palette {
    bg: hex(0xF3F5F8),
    surface: hex(0xFFFFFF),
    surface2: hex(0xF0F2F6),
    surface3: hex(0xE4E8EF),
    border: hex(0xDDE2EA),
    text: hex(0x161A22),
    text2: hex(0x465063),
    text3: hex(0x636D80),
    accent: hex(0x3F5FE0),
    accent_ink: hex(0xFFFFFF),
    accent_soft: soft(0x3F5FE0, 26),
    ok: hex(0x17803F),
    ok_soft: soft(0x17803F, 26),
    warn: hex(0x9A6200),
    err: hex(0xC62E2E),
    err_soft: soft(0xC62E2E, 26),
};

impl Palette {
    pub fn of(ctx: &egui::Context) -> &'static Palette {
        match ctx.theme() {
            Theme::Dark => &DARK,
            Theme::Light => &LIGHT,
        }
    }
}

/// Semi-bold (600) and bold (700) cuts of the bundled variable Inter.
pub const SEMIBOLD: &str = "semibold";
pub const BOLD: &str = "bold";

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(BOLD.into()))
}

pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    for (theme, palette) in [(Theme::Dark, &DARK), (Theme::Light, &LIGHT)] {
        ctx.style_mut_of(theme, |style| {
            style.visuals = visuals(theme, palette);
            style.spacing.item_spacing = egui::vec2(8.0, 8.0);
            style.spacing.button_padding = egui::vec2(12.0, 6.0);
            style.spacing.interact_size.y = 30.0;
            style.text_styles = [
                (TextStyle::Small, FontId::proportional(12.0)),
                (TextStyle::Body, FontId::proportional(14.0)),
                (TextStyle::Button, FontId::proportional(14.0)),
                (TextStyle::Heading, bold(22.0)),
                (TextStyle::Monospace, FontId::monospace(13.0)),
            ]
            .into();
        });
    }
}

fn fonts() -> FontDefinitions {
    let inter: &'static [u8] = include_bytes!("../../assets/fonts/InterVariable.ttf");
    let mut fonts = FontDefinitions::default();
    for (name, weight, family) in [
        ("inter", 400.0, FontFamily::Proportional),
        (SEMIBOLD, 600.0, FontFamily::Name(SEMIBOLD.into())),
        (BOLD, 700.0, FontFamily::Name(BOLD.into())),
    ] {
        let tweak = FontTweak {
            coords: VariationCoords::new([(b"wght", weight)]),
            ..FontTweak::default()
        };
        fonts.font_data.insert(
            name.to_owned(),
            Arc::new(FontData::from_static(inter).tweak(tweak)),
        );
        // Named families fall back to the default fonts for symbols Inter lacks.
        let mut chain = vec![name.to_owned()];
        if family != FontFamily::Proportional {
            chain.extend(fonts.families[&FontFamily::Proportional].iter().cloned());
        }
        let list = fonts.families.entry(family).or_default();
        chain.extend(list.drain(..).filter(|font| font != name));
        *list = chain;
    }
    fonts
}

fn visuals(theme: Theme, p: &Palette) -> Visuals {
    let mut v = match theme {
        Theme::Dark => Visuals::dark(),
        Theme::Light => Visuals::light(),
    };
    let radius = CornerRadius::same(10);
    v.override_text_color = Some(p.text);
    v.weak_text_color = Some(p.text2);
    v.hyperlink_color = p.accent;
    v.panel_fill = p.bg;
    v.window_fill = p.surface;
    v.window_stroke = Stroke::new(1.0, p.border);
    v.window_corner_radius = CornerRadius::same(14);
    v.menu_corner_radius = radius;
    v.faint_bg_color = p.surface;
    v.extreme_bg_color = p.surface;
    v.text_edit_bg_color = Some(p.surface);
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.err;
    v.selection.bg_fill = p.accent_soft;
    v.selection.stroke = Stroke::new(1.0, p.accent);
    v.table.hovered_row_fill = Some(p.surface);
    v.table.selected_row_fill = Some(p.accent_soft);
    let w = &mut v.widgets;
    for (state, fill) in [
        (&mut w.noninteractive, p.surface),
        (&mut w.inactive, p.surface2),
        (&mut w.hovered, p.surface3),
        (&mut w.active, p.surface3),
        (&mut w.open, p.surface3),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.corner_radius = radius;
        state.bg_stroke = Stroke::new(1.0, p.border);
        state.fg_stroke = Stroke::new(1.0, p.text);
    }
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.text2);
    w.hovered.bg_stroke = Stroke::new(1.0, p.text3);
    w.active.bg_stroke = Stroke::new(2.0, p.accent);
    v
}
