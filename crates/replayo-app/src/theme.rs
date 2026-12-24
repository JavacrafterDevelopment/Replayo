//! Adaptive Dark & Light theme palettes (following OS system theme by default)
//! and reusable UI helpers for Replayo.

use egui::{Color32, CornerRadius, FontFamily, FontId, Frame, Margin, RichText, Stroke, Ui, Vec2};
use replayo_core::settings::ThemePreference;

/// Resolved color palette for the active theme (Dark or Light).
#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub is_dark: bool,
    pub bg_void: Color32,
    pub bg_sidebar: Color32,
    pub bg_card: Color32,
    pub bg_card_alt: Color32,
    pub bg_elevated: Color32,
    pub border_subtle: Color32,
    pub accent_violet: Color32,
    pub accent_cyan: Color32,
    pub accent_amber: Color32,
    pub accent_crimson: Color32,
    pub accent_green: Color32,
    pub accent_discord: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub media_backdrop: Color32,
}

impl ThemePalette {
    pub const fn dark() -> Self {
        Self {
            is_dark: true,
            bg_void: Color32::from_rgb(10, 12, 18),
            bg_sidebar: Color32::from_rgb(15, 18, 28),
            bg_card: Color32::from_rgb(22, 26, 39),
            bg_card_alt: Color32::from_rgb(28, 33, 49),
            bg_elevated: Color32::from_rgb(35, 41, 61),
            border_subtle: Color32::from_rgb(42, 49, 71),
            accent_violet: Color32::from_rgb(139, 92, 246),
            accent_cyan: Color32::from_rgb(34, 211, 238),
            accent_amber: Color32::from_rgb(245, 158, 11),
            accent_crimson: Color32::from_rgb(244, 63, 94),
            accent_green: Color32::from_rgb(16, 185, 129),
            accent_discord: Color32::from_rgb(88, 101, 242),
            text_primary: Color32::from_rgb(241, 245, 249),
            text_secondary: Color32::from_rgb(165, 177, 200),
            text_muted: Color32::from_rgb(107, 119, 146),
            media_backdrop: Color32::from_rgb(10, 12, 18),
        }
    }

    pub const fn light() -> Self {
        Self {
            is_dark: false,
            bg_void: Color32::from_rgb(243, 245, 249),
            bg_sidebar: Color32::from_rgb(250, 251, 253),
            bg_card: Color32::from_rgb(255, 255, 255),
            bg_card_alt: Color32::from_rgb(238, 242, 248),
            bg_elevated: Color32::from_rgb(224, 231, 242),
            border_subtle: Color32::from_rgb(209, 217, 230),
            accent_violet: Color32::from_rgb(109, 40, 217),
            accent_cyan: Color32::from_rgb(8, 145, 178),
            accent_amber: Color32::from_rgb(217, 119, 6),
            accent_crimson: Color32::from_rgb(225, 29, 72),
            accent_green: Color32::from_rgb(5, 150, 105),
            accent_discord: Color32::from_rgb(71, 82, 196),
            text_primary: Color32::from_rgb(15, 23, 42),
            text_secondary: Color32::from_rgb(51, 65, 85),
            text_muted: Color32::from_rgb(100, 116, 139),
            media_backdrop: Color32::from_rgb(15, 18, 28),
        }
    }
}

/// Returns the active [`ThemePalette`] matching `ctx.theme()` (Dark or Light).
pub fn palette(ctx: &egui::Context) -> ThemePalette {
    if ctx.theme() == egui::Theme::Dark {
        ThemePalette::dark()
    } else {
        ThemePalette::light()
    }
}

fn build_visuals(pal: ThemePalette) -> egui::Visuals {
    let mut visuals = if pal.is_dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    visuals.panel_fill = pal.bg_void;
    visuals.window_fill = pal.bg_card;
    visuals.extreme_bg_color = if pal.is_dark {
        pal.bg_void
    } else {
        Color32::from_rgb(248, 250, 252)
    };
    visuals.faint_bg_color = pal.bg_card_alt;
    visuals.widgets.noninteractive.bg_fill = pal.bg_card;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, pal.border_subtle);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, pal.text_secondary);
    visuals.widgets.inactive.bg_fill = pal.bg_card_alt;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, pal.border_subtle);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, pal.text_primary);
    visuals.widgets.hovered.bg_fill = pal.bg_elevated;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, pal.accent_violet);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.5, pal.text_primary);
    visuals.widgets.active.bg_fill = pal.accent_violet;
    visuals.widgets.active.fg_stroke = Stroke::new(1.5, Color32::WHITE);
    let sel_alpha = if pal.is_dark { 95 } else { 52 };
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(
        pal.accent_violet.r(),
        pal.accent_violet.g(),
        pal.accent_violet.b(),
        sel_alpha,
    );
    visuals.selection.stroke = Stroke::new(1.0, pal.accent_violet);
    visuals.window_corner_radius = CornerRadius::same(10);
    visuals
}

/// Registers both Replayo Dark and Light visuals on `ctx` and applies the user's preference.
pub fn install_replayo_themes(ctx: &egui::Context, pref: ThemePreference) {
    ctx.style_mut_of(egui::Theme::Dark, |style| {
        style.visuals = build_visuals(ThemePalette::dark());
    });
    ctx.style_mut_of(egui::Theme::Light, |style| {
        style.visuals = build_visuals(ThemePalette::light());
    });
    apply_theme_preference(ctx, pref);
}

/// Updates `egui`'s active theme preference (`System`, `Dark`, or `Light`).
pub fn apply_theme_preference(ctx: &egui::Context, pref: ThemePreference) {
    let egui_pref = match pref {
        ThemePreference::System => egui::ThemePreference::System,
        ThemePreference::Dark => egui::ThemePreference::Dark,
        ThemePreference::Light => egui::ThemePreference::Light,
    };
    ctx.set_theme(egui_pref);
}

/// The semibold interface font, or the regular one until the framework has loaded it: egui panics
/// when asked for a family it does not have.
pub fn semibold(ctx: &egui::Context, size: f32) -> FontId {
    let family = FontFamily::Name("semibold".into());
    let known = ctx.fonts(|f| f.definitions().families.contains_key(&family));
    if known {
        FontId::new(size, family)
    } else {
        FontId::proportional(size)
    }
}

pub fn card_frame(ctx: &egui::Context) -> Frame {
    let pal = palette(ctx);
    Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0, pal.border_subtle))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
}

pub fn pill_badge(ui: &mut Ui, label: &str, color: Color32) {
    let is_dark = ui.ctx().theme() == egui::Theme::Dark;
    let fill = Color32::from_rgba_unmultiplied(
        color.r(),
        color.g(),
        color.b(),
        if is_dark { 36 } else { 26 },
    );
    let border = Color32::from_rgba_unmultiplied(
        color.r(),
        color.g(),
        color.b(),
        if is_dark { 120 } else { 110 },
    );
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(label).size(10.5).strong().color(color));
        });
}

pub fn format_duration(secs: f32) -> String {
    let total = secs.max(0.0).round() as u32;
    let m = total / 60;
    let s = total % 60;
    format!("{m}:{s:02}")
}

pub fn meter_bar(ui: &mut Ui, level: f32, accent: Color32, width: f32) {
    let pal = palette(ui.ctx());
    let desired = Vec2::new(width.max(60.0), 8.0);
    let (rect, _) = ui.allocate_exact_size(desired, egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(4), pal.bg_void);
        let clamped = level.clamp(0.0, 1.0);
        if clamped > 0.01 {
            let mut fill_rect = rect;
            fill_rect.set_width(rect.width() * clamped);
            let bar_col = if clamped > 0.9 {
                pal.accent_crimson
            } else {
                accent
            };
            p.rect_filled(fill_rect, CornerRadius::same(4), bar_col);
        }
        p.rect_stroke(
            rect,
            CornerRadius::same(4),
            Stroke::new(1.0, pal.border_subtle),
            egui::StrokeKind::Inside,
        );
    }
}
