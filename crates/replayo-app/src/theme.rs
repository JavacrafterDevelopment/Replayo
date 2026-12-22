//! Medal.tv-inspired obsidian dark theme palette and reusable UI helpers for Replayo.

use egui::{Color32, CornerRadius, Frame, Margin, RichText, Stroke, Ui, Vec2};

pub const BG_VOID: Color32 = Color32::from_rgb(10, 12, 18);
pub const BG_SIDEBAR: Color32 = Color32::from_rgb(15, 18, 28);
pub const BG_CARD: Color32 = Color32::from_rgb(22, 26, 39);
pub const BG_CARD_ALT: Color32 = Color32::from_rgb(28, 33, 49);
pub const BG_ELEVATED: Color32 = Color32::from_rgb(35, 41, 61);
pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(42, 49, 71);
pub const BORDER_BRIGHT: Color32 = Color32::from_rgb(76, 89, 128);

pub const ACCENT_VIOLET: Color32 = Color32::from_rgb(139, 92, 246);
pub const ACCENT_CYAN: Color32 = Color32::from_rgb(34, 211, 238);
pub const ACCENT_AMBER: Color32 = Color32::from_rgb(245, 158, 11);
pub const ACCENT_CRIMSON: Color32 = Color32::from_rgb(244, 63, 94);
pub const ACCENT_GREEN: Color32 = Color32::from_rgb(16, 185, 129);
pub const ACCENT_DISCORD: Color32 = Color32::from_rgb(88, 101, 242);

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(241, 245, 249);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(165, 177, 200);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(107, 119, 146);

pub fn apply_replayo_visuals(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG_VOID;
    visuals.window_fill = BG_CARD;
    visuals.extreme_bg_color = BG_VOID;
    visuals.faint_bg_color = BG_CARD_ALT;
    visuals.widgets.noninteractive.bg_fill = BG_CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_SECONDARY);
    visuals.widgets.inactive.bg_fill = BG_CARD_ALT;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.hovered.bg_fill = BG_ELEVATED;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT_VIOLET);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.5, TEXT_PRIMARY);
    visuals.widgets.active.bg_fill = ACCENT_VIOLET;
    visuals.widgets.active.fg_stroke = Stroke::new(1.5, Color32::WHITE);
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(139, 92, 246, 95);
    visuals.selection.stroke = Stroke::new(1.0, ACCENT_VIOLET);
    visuals.window_corner_radius = CornerRadius::same(10);
    ctx.set_visuals(visuals);
}

pub fn card_frame() -> Frame {
    Frame::new()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
}

pub fn pill_badge(ui: &mut Ui, label: &str, color: Color32) {
    let fill = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 36);
    let border = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 120);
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
    let desired = Vec2::new(width.max(60.0), 8.0);
    let (rect, _) = ui.allocate_exact_size(desired, egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(4), BG_VOID);
        let clamped = level.clamp(0.0, 1.0);
        if clamped > 0.01 {
            let mut fill_rect = rect;
            fill_rect.set_width(rect.width() * clamped);
            let bar_col = if clamped > 0.9 { ACCENT_CRIMSON } else { accent };
            p.rect_filled(fill_rect, CornerRadius::same(4), bar_col);
        }
        p.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, BORDER_SUBTLE), egui::StrokeKind::Inside);
    }
}
