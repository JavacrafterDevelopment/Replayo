//! The tabs at the top of Settings, with their icons.

use egui::{
    CornerRadius, CursorIcon, Painter, Pos2, Rect, Role, Sense, Shape, Stroke, StrokeKind, Ui,
    Vec2, WidgetInfo,
};

use super::widgets::focus_ring;
use crate::theme::{palette, semibold};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SettingsTab {
    #[default]
    General,
    Recording,
    Audio,
    Hotkeys,
    Games,
    Updates,
}

const TAB_HEIGHT: f32 = 38.0;
const BAR_PADDING: f32 = 4.0;
const ICON_SIZE: f32 = 16.0;
const ICON_GAP: f32 = 8.0;

impl SettingsTab {
    pub const ALL: [SettingsTab; 6] = [
        SettingsTab::General,
        SettingsTab::Recording,
        SettingsTab::Audio,
        SettingsTab::Hotkeys,
        SettingsTab::Games,
        SettingsTab::Updates,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SettingsTab::General => "General",
            SettingsTab::Recording => "Recording",
            SettingsTab::Audio => "Audio",
            SettingsTab::Hotkeys => "Hotkeys",
            SettingsTab::Games => "Games",
            SettingsTab::Updates => "Updates",
        }
    }
}

/// Shows the tabs across the whole width and returns the one the user clicked. A tab in `marked`
/// gets a dot: there is something to do in it.
pub fn show_tabs(
    ui: &mut Ui,
    current: SettingsTab,
    marked: Option<SettingsTab>,
) -> Option<SettingsTab> {
    let pal = palette(ui.ctx());
    let size = Vec2::new(ui.available_width(), TAB_HEIGHT + 2.0 * BAR_PADDING);
    let (bar, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(bar, CornerRadius::same(12), pal.bg_card);
    ui.painter().rect_stroke(
        bar,
        CornerRadius::same(12),
        Stroke::new(1.0, pal.border_subtle),
        StrokeKind::Inside,
    );

    let inner = bar.shrink(BAR_PADDING);
    let width = inner.width() / SettingsTab::ALL.len() as f32;
    let place = |index: f32| {
        Rect::from_min_size(
            Pos2::new(inner.left() + index * width, inner.top()),
            Vec2::new(width, inner.height()),
        )
    };
    let current_index = SettingsTab::ALL.iter().position(|t| *t == current).unwrap_or(0);
    let id = ui.scope_id().with("settings_tabs");
    let slide = ui.ctx().animate_value_with_time(id, current_index as f32, 0.16);
    ui.painter().rect_filled(place(slide), CornerRadius::same(9), pal.accent);

    let mut clicked = None;
    for (index, tab) in SettingsTab::ALL.into_iter().enumerate() {
        let rect = place(index as f32);
        let resp = ui
            .interact(rect, id.with(index), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let chosen = tab == current;
        resp.widget_info(|| WidgetInfo::selected(Role::Tab, true, chosen, tab.label()));
        if resp.clicked() && !chosen {
            clicked = Some(tab);
        }
        let color = if chosen {
            egui::Color32::WHITE
        } else if resp.hovered() {
            pal.text_primary
        } else {
            pal.text_secondary
        };
        if resp.has_focus() {
            focus_ring(ui, rect.shrink(1.0), 9.0);
        }
        let label =
            ui.painter().layout_no_wrap(tab.label().to_owned(), semibold(ui.ctx(), 13.5), color);
        let left = rect.center().x - (ICON_SIZE + ICON_GAP + label.size().x) * 0.5;
        let icon_center = Pos2::new(left + ICON_SIZE * 0.5, rect.center().y);
        draw_icon(ui.painter(), tab, icon_center, Stroke::new(1.5, color));
        let label_at = Pos2::new(left + ICON_SIZE + ICON_GAP, rect.center().y - label.size().y * 0.5);
        let dot = Pos2::new(label_at.x + label.size().x + 7.0, label_at.y + 4.0);
        ui.painter().galley(label_at, label, color);
        if marked == Some(tab) {
            ui.painter().circle_filled(dot, 3.0, pal.accent_green);
        }
    }
    clicked
}

fn draw_icon(painter: &Painter, tab: SettingsTab, center: Pos2, line: Stroke) {
    let at = |x: f32, y: f32| center + Vec2::new(x, y);
    let stroke = |from: Pos2, to: Pos2| {
        painter.line_segment([from, to], line);
    };
    let outline = |rect: Rect, rounding: f32| {
        painter.rect_stroke(rect, rounding, line, StrokeKind::Middle);
    };
    match tab {
        SettingsTab::General => {
            for (y, knob) in [(-5.0, 3.0), (0.0, -3.0), (5.0, 2.0)] {
                stroke(at(-7.0, y), at(knob - 2.0, y));
                stroke(at(knob + 2.0, y), at(7.0, y));
                painter.circle_stroke(at(knob, y), 1.8, line);
            }
        }
        SettingsTab::Recording => {
            outline(Rect::from_min_max(at(-7.5, -4.5), at(2.5, 4.5)), 2.5);
            let lens = vec![at(2.5, -1.0), at(7.5, -4.0), at(7.5, 4.0), at(2.5, 1.0)];
            painter.add(Shape::line(lens, line));
        }
        SettingsTab::Audio => {
            for (x, half) in [(-6.5, 2.0), (-3.25, 5.0), (0.0, 7.0), (3.25, 4.0), (6.5, 1.5)] {
                stroke(at(x, -half), at(x, half));
            }
        }
        SettingsTab::Hotkeys => {
            outline(Rect::from_min_max(at(-8.0, -5.0), at(8.0, 5.0)), 2.5);
            for x in [-4.5, -1.5, 1.5, 4.5] {
                painter.circle_filled(at(x, -1.7), 0.95, line.color);
            }
            stroke(at(-3.0, 1.9), at(3.0, 1.9));
        }
        SettingsTab::Games => {
            outline(Rect::from_min_max(at(-8.0, -5.0), at(8.0, 5.0)), 5.0);
            stroke(at(-5.5, 0.0), at(-1.5, 0.0));
            stroke(at(-3.5, -2.0), at(-3.5, 2.0));
            painter.circle_filled(at(2.6, 1.3), 1.1, line.color);
            painter.circle_filled(at(5.0, -1.3), 1.1, line.color);
        }
        SettingsTab::Updates => {
            stroke(at(0.0, -7.0), at(0.0, 2.5));
            painter.add(Shape::line(vec![at(-3.8, -1.2), at(0.0, 2.6), at(3.8, -1.2)], line));
            let tray = vec![at(-6.5, 2.5), at(-6.5, 6.5), at(6.5, 6.5), at(6.5, 2.5)];
            painter.add(Shape::line(tray, line));
        }
    }
}
