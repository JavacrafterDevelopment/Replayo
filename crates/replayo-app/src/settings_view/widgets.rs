//! Building blocks of the Settings pages: groups of rows with a title, an explanation and a
//! control, plus the switches, choices, sliders and key caps that go into them.

use std::ops::RangeInclusive;
use std::sync::Arc;

use egui::{
    Align, Align2, Button, Color32, CornerRadius, CursorIcon, FontId, Frame, Galley, Id, Label,
    Layout, Margin, Pos2, Rect, Response, RichText, Role, Sense, Slider, Stroke, StrokeKind,
    TextEdit, Ui, UiBuilder, Vec2, WidgetInfo,
};

use crate::theme::{ThemePalette, palette, semibold};

const ROW_PADDING: Vec2 = Vec2::new(18.0, 13.0);
const ROW_GAP: f32 = 20.0;
const CONTROL_HEIGHT: f32 = 32.0;
const SWITCH_SIZE: Vec2 = Vec2::new(42.0, 24.0);
const KEY_CAP_HEIGHT: f32 = 26.0;

/// A headed card. Its rows are divided by thin lines.
pub struct Group<'a> {
    ui: &'a mut Ui,
    rows: usize,
}

pub fn group(ui: &mut Ui, title: &str, detail: &str, add_rows: impl FnOnce(&mut Group<'_>)) {
    let pal = palette(ui.ctx());
    let heading = RichText::new(title).font(semibold(ui.ctx(), 15.0)).color(pal.text_primary);
    ui.add(Label::new(heading).selectable(false));
    if !detail.is_empty() {
        ui.add_space(-2.0);
        ui.label(RichText::new(detail).size(12.5).color(pal.text_muted));
    }
    ui.add_space(4.0);
    Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0, pal.border_subtle))
        .corner_radius(CornerRadius::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            add_rows(&mut Group { ui, rows: 0 });
        });
    ui.add_space(22.0);
}

impl Group<'_> {
    fn divide(&mut self) {
        if self.rows > 0 {
            let line = self.ui.available_rect_before_wrap();
            let pal = palette(self.ui.ctx());
            self.ui.painter().hline(
                line.x_range().shrink(ROW_PADDING.x),
                line.top(),
                Stroke::new(1.0, pal.border_subtle),
            );
        }
        self.rows += 1;
    }

    /// A title and an explanation on the left, and a control `control_width` wide on the right.
    pub fn row<R>(
        &mut self,
        title: &str,
        detail: &str,
        control_width: f32,
        add_control: impl FnOnce(&mut Ui) -> R,
    ) -> R {
        let detail_color = palette(self.ui.ctx()).text_muted;
        self.row_with_mark(None, title, (detail, detail_color), control_width, add_control)
    }

    /// Like [`Self::row`], with a small colored mark before the text and a color for the detail.
    pub fn row_with_mark<R>(
        &mut self,
        mark: Option<(&str, Color32)>,
        title: &str,
        (detail, detail_color): (&str, Color32),
        control_width: f32,
        add_control: impl FnOnce(&mut Ui) -> R,
    ) -> R {
        let pal = palette(self.ui.ctx());
        self.row_layout(
            mark,
            (title, pal.text_primary),
            (detail, detail_color),
            control_width,
            add_control,
        )
    }

    fn row_layout<R>(
        &mut self,
        mark: Option<(&str, Color32)>,
        (title, title_color): (&str, Color32),
        (detail, detail_color): (&str, Color32),
        control_width: f32,
        add_control: impl FnOnce(&mut Ui) -> R,
    ) -> R {
        self.divide();
        let mark_width = if mark.is_some() { 48.0 } else { 0.0 };
        let width = self.ui.available_width();
        let text_width =
            (width - 2.0 * ROW_PADDING.x - mark_width - control_width - ROW_GAP).max(80.0);
        let text =
            RowText::layout(self.ui, (title, title_color), detail, detail_color, text_width);
        let height = text.height().max(CONTROL_HEIGHT) + 2.0 * ROW_PADDING.y;
        let (row, _) = self.ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
        let inner = row.shrink2(ROW_PADDING);

        if let Some((mark, color)) = mark {
            let tile = Rect::from_center_size(
                Pos2::new(inner.left() + 17.0, inner.center().y),
                Vec2::new(34.0, 26.0),
            );
            self.ui.painter().rect_filled(tile, 7.0, color.gamma_multiply(0.16));
            self.ui.painter().text(
                tile.center(),
                Align2::CENTER_CENTER,
                mark,
                semibold(self.ui.ctx(), 12.5),
                color,
            );
        }
        text.show(self.ui, inner.left() + mark_width, inner.center().y);

        let control = Rect::from_min_max(
            Pos2::new(inner.right() - control_width, inner.top()),
            inner.max,
        );
        let mut control = self.ui.new_child(
            UiBuilder::new()
                .max_rect(control)
                .layout(Layout::right_to_left(Align::Center))
                .id_salt(title),
        );
        add_control(&mut control)
    }

    /// A row that is switched on and off by a click anywhere on it. True when it was.
    pub fn switch(&mut self, title: &str, detail: &str, on: &mut bool) -> bool {
        let detail_color = palette(self.ui.ctx()).text_muted;
        self.switch_with_mark(None, title, (detail, detail_color), on)
    }

    /// Like [`Self::switch`], with the extras of [`Self::row_with_mark`].
    pub fn switch_with_mark(
        &mut self,
        mark: Option<(&str, Color32)>,
        title: &str,
        detail: (&str, Color32),
        on: &mut bool,
    ) -> bool {
        let top = self.ui.cursor().top();
        let knob = self.row_with_mark(mark, title, detail, SWITCH_SIZE.x, |ui| {
            ui.allocate_exact_size(SWITCH_SIZE, Sense::hover()).0
        });
        let row = Rect::from_min_max(
            Pos2::new(self.ui.min_rect().left(), top),
            Pos2::new(self.ui.min_rect().right(), self.ui.cursor().top()),
        );
        let resp = self
            .ui
            .interact(row, self.ui.scope_id().with(("switch", title)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        if resp.clicked() {
            *on = !*on;
        }
        let enabled = self.ui.is_enabled();
        resp.widget_info(|| WidgetInfo::selected(Role::Switch, enabled, *on, title));
        paint_switch(self.ui, knob, &resp, *on, enabled);
        resp.clicked()
    }

    /// A switch row that cannot be toggled, rendered in muted colors.
    pub fn disabled_switch(&mut self, title: &str, detail: &str, on: bool) {
        let pal = palette(self.ui.ctx());
        let title_color = pal.text_muted;
        let detail_color = pal.text_muted.gamma_multiply(0.85);
        let top = self.ui.cursor().top();
        let knob = self.row_layout(
            None,
            (title, title_color),
            (detail, detail_color),
            SWITCH_SIZE.x,
            |ui| ui.allocate_exact_size(SWITCH_SIZE, Sense::hover()).0,
        );
        let row = Rect::from_min_max(
            Pos2::new(self.ui.min_rect().left(), top),
            Pos2::new(self.ui.min_rect().right(), self.ui.cursor().top()),
        );
        let resp = self.ui.interact(
            row,
            self.ui.scope_id().with(("switch", title)),
            Sense::hover(),
        );
        resp.widget_info(|| WidgetInfo::selected(Role::Switch, false, on, title));
        paint_switch(self.ui, knob, &resp, on, false);
    }

    /// Anything else, with the same space around it as the rows have.
    pub fn block<R>(&mut self, add_contents: impl FnOnce(&mut Ui) -> R) -> R {
        self.divide();
        Frame::new()
            .inner_margin(Margin::symmetric(ROW_PADDING.x as i8, ROW_PADDING.y as i8 + 1))
            .show(self.ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 8.0;
                add_contents(ui)
            })
            .inner
    }
}

struct RowText {
    title: Arc<Galley>,
    detail: Option<Arc<Galley>>,
}

impl RowText {
    const LINE_GAP: f32 = 3.0;

    fn layout(
        ui: &Ui,
        (title, title_color): (&str, Color32),
        detail: &str,
        detail_color: Color32,
        width: f32,
    ) -> Self {
        let line = |text: &str, font: FontId, color| {
            ui.painter().layout(text.to_owned(), font, color, width)
        };
        Self {
            title: line(title, semibold(ui.ctx(), 13.5), title_color),
            detail: (!detail.is_empty())
                .then(|| line(detail, FontId::proportional(12.5), detail_color)),
        }
    }

    fn height(&self) -> f32 {
        let detail = self.detail.as_ref().map_or(0.0, |d| d.size().y + Self::LINE_GAP);
        self.title.size().y + detail
    }

    fn show(self, ui: &mut Ui, left: f32, center_y: f32) {
        let mut at = Pos2::new(left, center_y - self.height() * 0.5);
        for line in [Some(self.title), self.detail].into_iter().flatten() {
            let rect = Rect::from_min_size(at, line.size());
            at.y = rect.bottom() + Self::LINE_GAP;
            let mut place = ui.new_child(UiBuilder::new().max_rect(rect));
            place.add(Label::new(line).selectable(false));
        }
    }
}

fn paint_switch(ui: &Ui, rect: Rect, resp: &Response, on: bool, enabled: bool) {
    let pal = palette(ui.ctx());
    let how_on = if enabled {
        ui.ctx().animate_bool_responsive(resp.id, on)
    } else if on {
        1.0
    } else {
        0.0
    };
    let (track_off, knob_off) = if pal.is_dark {
        (pal.bg_elevated, pal.text_muted)
    } else {
        (Color32::from_rgb(196, 205, 219), Color32::WHITE)
    };
    // The gray of dark mode is light when switched on, so the knob in it has to be dark.
    let knob_on = if pal.is_dark { pal.bg_void } else { Color32::WHITE };
    let (track, knob) = if enabled {
        (
            track_off.lerp_to_gamma(pal.accent_text, how_on),
            knob_off.lerp_to_gamma(knob_on, how_on),
        )
    } else {
        (track_off.gamma_multiply(0.55), knob_off.gamma_multiply(0.5))
    };
    let round = rect.height() * 0.5;
    ui.painter().rect_filled(rect, round, track);
    if enabled && (resp.hovered() || resp.has_focus()) {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            round + 2.0,
            Stroke::new(1.0, pal.text_muted),
            StrokeKind::Inside,
        );
    }
    let x = egui::lerp((rect.left() + round)..=(rect.right() - round), how_on);
    ui.painter().circle_filled(Pos2::new(x, rect.center().y), round - 4.0, knob);
}

/// The width [`choice`] needs for `options` options.
pub const fn choice_width(options: usize) -> f32 {
    options as f32 * CHOICE_WIDTH + 6.0
}

const CHOICE_WIDTH: f32 = 76.0;

/// A few options side by side, one of them chosen. True when the user chose another.
pub fn choice<T: Copy + PartialEq>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let pal = palette(ui.ctx());
    let size = Vec2::new(choice_width(options.len()), CONTROL_HEIGHT);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, 9.0, pal.bg_void);
    ui.painter().rect_stroke(
        rect,
        9.0,
        Stroke::new(1.0, pal.border_subtle),
        StrokeKind::Inside,
    );
    let mut changed = false;
    for (index, (option, label)) in options.iter().enumerate() {
        let left = rect.left() + 3.0 + index as f32 * CHOICE_WIDTH;
        let part = Rect::from_min_size(
            Pos2::new(left, rect.top() + 3.0),
            Vec2::new(CHOICE_WIDTH, rect.height() - 6.0),
        );
        let resp = ui
            .interact(part, ui.scope_id().with(("choice", index)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let chosen = *value == *option;
        resp.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, chosen, *label));
        if resp.clicked() && !chosen {
            *value = *option;
            changed = true;
        }
        let (fill, color) = choice_colors(pal, chosen, resp.hovered());
        ui.painter().rect_filled(part, 7.0, fill);
        if resp.has_focus() {
            focus_ring(ui, part, 7.0);
        }
        ui.painter().text(
            part.center(),
            Align2::CENTER_CENTER,
            label,
            semibold(ui.ctx(), 12.5),
            color,
        );
    }
    changed
}

/// The fill and text color of one of several things to choose from.
pub fn choice_colors(pal: ThemePalette, chosen: bool, hovered: bool) -> (Color32, Color32) {
    if chosen {
        (pal.accent, Color32::WHITE)
    } else if hovered {
        (pal.bg_card_alt, pal.text_primary)
    } else {
        (Color32::TRANSPARENT, pal.text_secondary)
    }
}

pub fn focus_ring(ui: &Ui, rect: Rect, rounding: f32) {
    let pal = palette(ui.ctx());
    let line = Stroke::new(1.5, pal.accent_text);
    ui.painter().rect_stroke(rect, rounding, line, StrokeKind::Outside);
}

/// The width a [`slider`] row needs.
pub const SLIDER_WIDTH: f32 = 290.0;

/// A slider with its value beside it. True once the user has settled on a value, not for every
/// step on the way: each change restarts work in the recorder.
pub fn slider(ui: &mut Ui, value: &mut u32, range: RangeInclusive<u32>, unit: &str) -> bool {
    let pal = palette(ui.ctx());
    ui.scope(|ui| {
        ui.spacing_mut().slider_width = SLIDER_WIDTH - 98.0;
        ui.spacing_mut().slider_rail_height = 5.0;
        let number = ui.add_sized(
            [86.0, CONTROL_HEIGHT - 2.0],
            egui::DragValue::new(value).range(range.clone()).suffix(unit),
        );
        ui.visuals_mut().selection.bg_fill = pal.accent_text;
        ui.visuals_mut().widgets.inactive.bg_fill = pal.bg_elevated;
        ui.visuals_mut().widgets.inactive.fg_stroke.color = pal.accent_text;
        let bar = ui.add(Slider::new(value, range).show_value(false).trailing_fill(true));
        settled(&number) || settled(&bar)
    })
    .inner
}

fn settled(resp: &Response) -> bool {
    resp.drag_stopped() || (resp.changed() && !resp.dragged())
}

pub fn text_button(ui: &mut Ui, label: &str) -> Response {
    let pal = palette(ui.ctx());
    ui.add(
        Button::new(RichText::new(label).size(13.0).color(pal.text_primary))
            .min_size(Vec2::new(0.0, CONTROL_HEIGHT - 2.0))
            .fill(pal.bg_card_alt)
            .stroke(Stroke::new(1.0, pal.border_subtle))
            .corner_radius(CornerRadius::same(8)),
    )
    .on_hover_cursor(CursorIcon::PointingHand)
}

/// A button that stands out: white text on `fill`.
pub fn filled_button(ui: &mut Ui, label: &str, fill: Color32) -> Response {
    let text = RichText::new(label).font(semibold(ui.ctx(), 13.0)).color(Color32::WHITE);
    ui.add(
        Button::new(text)
            .min_size(Vec2::new(0.0, CONTROL_HEIGHT))
            .fill(fill)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(8)),
    )
    .on_hover_cursor(CursorIcon::PointingHand)
}

pub fn text_field<'a>(ui: &Ui, text: &'a mut String, hint: &str, width: f32) -> TextEdit<'a> {
    let hint = RichText::new(hint).color(palette(ui.ctx()).text_muted);
    TextEdit::singleline(text)
        .hint_text(hint)
        .margin(Margin::symmetric(10, 7))
        .desired_width(width)
}

/// A small x that removes `what`, which it stands beside.
pub fn remove_button(ui: &Ui, center: Pos2, what: &str) -> bool {
    let pal = palette(ui.ctx());
    let rect = Rect::from_center_size(center, Vec2::splat(20.0));
    let resp = ui
        .interact(rect, ui.scope_id().with(("remove", what)), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Remove {what}")));
    let color = if resp.hovered() || resp.has_focus() {
        ui.painter().circle_filled(center, 10.0, pal.bg_elevated);
        pal.accent_crimson
    } else {
        pal.text_muted
    };
    let arm = Vec2::splat(3.5);
    let flip = Vec2::new(3.5, -3.5);
    for arm in [arm, flip] {
        let line = [center - arm, center + arm];
        ui.painter().line_segment(line, Stroke::new(1.5, color));
    }
    resp.clicked()
}

/// A hotkey as key caps on a button that records a new one.
pub fn hotkey_button(ui: &mut Ui, id: Id, name: &str, keys: &str, prompt: Option<&str>) -> Response {
    let pal = palette(ui.ctx());
    let size = Vec2::new(200.0, 36.0);
    let (_, rect) = ui.allocate_space(size);
    let resp = ui
        .interact(rect, id, Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    let label = format!("{name}: {}", prompt.unwrap_or(keys));
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label));
    let (fill, line) = match (prompt, resp.hovered() || resp.has_focus()) {
        (Some(_), _) => (pal.accent, pal.accent_text),
        (None, true) => (pal.bg_card_alt, pal.accent_text),
        (None, false) => (pal.bg_void, pal.border_subtle),
    };
    ui.painter().rect_filled(rect, 9.0, fill);
    ui.painter().rect_stroke(rect, 9.0, Stroke::new(1.0, line), StrokeKind::Inside);
    if let Some(prompt) = prompt {
        let font = semibold(ui.ctx(), 13.0);
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, prompt, font, Color32::WHITE);
    } else {
        paint_key_caps(ui, rect, keys, pal);
    }
    resp
}

fn paint_key_caps(ui: &Ui, rect: Rect, keys: &str, pal: ThemePalette) {
    const GAP: f32 = 5.0;
    let mut font = semibold(ui.ctx(), 12.5);
    let lay_out = |font: &FontId| -> (Vec<(Arc<Galley>, f32)>, f32) {
        let caps: Vec<_> = keys
            .split('+')
            .map(|key| {
                let text =
                    ui.painter().layout_no_wrap(key.trim().to_owned(), font.clone(), pal.text_primary);
                let width = (text.size().x + 14.0).max(KEY_CAP_HEIGHT);
                (text, width)
            })
            .collect();
        let total = caps.iter().map(|(_, w)| w + GAP).sum::<f32>() - GAP;
        (caps, total)
    };
    let (mut caps, mut total) = lay_out(&font);
    if total > rect.width() - 12.0 {
        font.size = 10.0;
        (caps, total) = lay_out(&font);
    }
    let mut left = rect.center().x - total * 0.5;
    for (text, width) in caps {
        let cap = Rect::from_min_size(
            Pos2::new(left, rect.center().y - KEY_CAP_HEIGHT * 0.5),
            Vec2::new(width, KEY_CAP_HEIGHT),
        );
        left += width + GAP;
        // The darker edge below makes it look like a key.
        ui.painter().rect_filled(cap, 6.0, pal.border_subtle);
        let top = cap.with_max_y(cap.bottom() - 2.0);
        ui.painter().rect_filled(top, 6.0, pal.bg_elevated);
        ui.painter().galley(top.center() - text.size() * 0.5, text, pal.text_primary);
    }
}
