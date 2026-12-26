//! Cohesive embedded FilmCraft multi-track timeline editor panel inside Replayo.
//!
//! Supports two modes:
//! - **Multi-Clip** (opened from the left `Video Editor` tab): shows a collapsible drawer with
//!   all clips from `Clips & Library` so multiple clips can be combined into one montage. Clips
//!   that have a saved `project.fcproj` are imported with all their saved edits preserved.
//! - **Single-Clip** (opened by clicking Edit on a clip card in `Clips & Library`): opens just
//!   that clip's own project directly without the all-clips drawer.

use std::time::Instant;

use egui::text::{LayoutJob, TextWrapping};
use egui::{
    Align2, Button, Color32, CornerRadius, FontId, Frame, Margin, Pos2, Rect, RichText,
    ScrollArea, Sense, Stroke, StrokeKind, Ui, Vec2,
};
use filmcraft_ui_egui::FilmcraftApp;
use replayo_core::bundle::{init_multiclip_session, open_clip_in_filmcraft_session};
use replayo_core::library::{AudioStemKind, ClipEntry, ClipLibrary, ClipSort, VIDEO_TRACK_NAME};

use crate::dashboard::cover_uv;
use crate::previews::ClipPreviews;
use crate::theme::{format_duration, palette, pill_badge, semibold};

const DRAWER_WIDTH: f32 = 276.0;
const ON_THUMB: Color32 = Color32::from_rgba_premultiplied(10, 10, 11, 205);

#[derive(Default)]
pub enum EditorMode {
    #[default]
    MultiClip,
    SingleClip(Box<ClipEntry>),
}

pub struct EditorHostState {
    pub mode: EditorMode,
    pub multiclip_initialized: bool,
    pub show_clips_drawer: bool,
    pub drawer_search: String,
    pub drawer_game: Option<String>,
    pub added_clips_count: usize,
}

impl Default for EditorHostState {
    fn default() -> Self {
        Self {
            mode: EditorMode::MultiClip,
            multiclip_initialized: false,
            show_clips_drawer: true,
            drawer_search: String::new(),
            drawer_game: None,
            added_clips_count: 0,
        }
    }
}

impl EditorHostState {
    pub fn active_single_clip(&self) -> Option<&ClipEntry> {
        match &self.mode {
            EditorMode::SingleClip(clip) => Some(clip),
            EditorMode::MultiClip => None,
        }
    }
}

pub enum EditorAction {
    BackToClips,
    ReloadCurrentClip,
    SaveFilmcraftProject,
    NewMontage,
    AddClipToMontage(Box<ClipEntry>),
}

pub fn load_clip_into_filmcraft(
    filmcraft: &mut FilmcraftApp,
    editor: &mut EditorHostState,
    clip: ClipEntry,
) -> Result<(), String> {
    let started = Instant::now();
    log::info!("Loading {} into FilmCraft", clip.folder.display());
    open_clip_in_filmcraft_session(&mut filmcraft.session, &clip)?;
    filmcraft.sync_after_replayo_open();
    log::info!("The clip is in FilmCraft after {} ms", started.elapsed().as_millis());
    editor.mode = EditorMode::SingleClip(Box::new(clip));
    editor.multiclip_initialized = false;
    Ok(())
}

pub fn open_multiclip_in_filmcraft(
    filmcraft: &mut FilmcraftApp,
    editor: &mut EditorHostState,
) -> Result<(), String> {
    let started = Instant::now();
    log::info!("Opening Multi-Clip montage workspace in FilmCraft");
    init_multiclip_session(&mut filmcraft.session)?;
    filmcraft.sync_after_replayo_open();
    log::info!("Multi-Clip workspace ready in {} ms", started.elapsed().as_millis());
    editor.mode = EditorMode::MultiClip;
    editor.multiclip_initialized = true;
    editor.show_clips_drawer = true;
    editor.added_clips_count = 0;
    Ok(())
}

pub fn show_editor_view(
    ui: &mut Ui,
    frame: &mut eframe::Frame,
    filmcraft: &mut FilmcraftApp,
    editor: &mut EditorHostState,
    library: &ClipLibrary,
    previews: &mut ClipPreviews,
) -> Option<EditorAction> {
    let mut action = None;
    show_toolbar(ui, editor, &mut action);

    if matches!(editor.mode, EditorMode::MultiClip) && editor.show_clips_drawer {
        previews.poll(ui.ctx());
        let pal = palette(ui.ctx());
        egui::Panel::left("replayo_editor_clips_drawer")
            .resizable(false)
            .exact_size(DRAWER_WIDTH)
            .frame(
                Frame::new()
                    .fill(pal.bg_sidebar)
                    .stroke(Stroke::new(1.0, pal.border_subtle))
                    .inner_margin(Margin::same(10)),
            )
            .show(ui, |ui| {
                show_clips_drawer(ui, editor, library, previews, &mut action);
            });
        previews.unload_unused(ui.ctx().cumulative_frame_nr());
    }

    filmcraft.embedded_ui(ui, frame);
    action
}

fn show_toolbar(ui: &mut Ui, editor: &mut EditorHostState, action: &mut Option<EditorAction>) {
    let pal = palette(ui.ctx());
    Frame::new()
        .fill(pal.bg_sidebar)
        .stroke(Stroke::new(1.0, pal.border_subtle))
        .inner_margin(Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let back_btn =
                    Button::new(RichText::new("<- Clips Library").strong().color(pal.text_primary))
                        .fill(pal.bg_elevated)
                        .stroke(Stroke::new(1.0, pal.border_subtle))
                        .corner_radius(CornerRadius::same(6));
                if ui.add(back_btn).clicked() {
                    *action = Some(EditorAction::BackToClips);
                }

                ui.add_space(6.0);
                match &editor.mode {
                    EditorMode::SingleClip(clip) => show_single_clip_header(ui, clip),
                    EditorMode::MultiClip => show_multiclip_header(ui, editor),
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            Button::new(RichText::new("Save Project").color(pal.text_primary))
                                .fill(pal.bg_card)
                                .stroke(Stroke::new(1.0, pal.border_subtle))
                                .corner_radius(CornerRadius::same(6)),
                        )
                        .clicked()
                    {
                        *action = Some(EditorAction::SaveFilmcraftProject);
                    }
                    if editor.active_single_clip().is_some() {
                        if ui
                            .add(
                                Button::new(
                                    RichText::new("Reload Stems").color(pal.text_secondary),
                                )
                                .fill(pal.bg_card)
                                .stroke(Stroke::new(1.0, pal.border_subtle))
                                .corner_radius(CornerRadius::same(6)),
                            )
                            .clicked()
                        {
                            *action = Some(EditorAction::ReloadCurrentClip);
                        }
                    } else {
                        if ui
                            .add(
                                Button::new(RichText::new("New Montage").color(pal.text_secondary))
                                    .fill(pal.bg_card)
                                    .stroke(Stroke::new(1.0, pal.border_subtle))
                                    .corner_radius(CornerRadius::same(6)),
                            )
                            .clicked()
                        {
                            *action = Some(EditorAction::NewMontage);
                        }
                        let drawer_label = if editor.show_clips_drawer {
                            "Hide Clips"
                        } else {
                            "Show Clips"
                        };
                        if ui
                            .add(
                                Button::new(RichText::new(drawer_label).color(pal.text_primary))
                                    .fill(pal.bg_card)
                                    .stroke(Stroke::new(1.0, pal.border_subtle))
                                    .corner_radius(CornerRadius::same(6)),
                            )
                            .clicked()
                        {
                            editor.show_clips_drawer = !editor.show_clips_drawer;
                        }
                    }
                });
            });
        });
}

fn show_single_clip_header(ui: &mut Ui, clip: &ClipEntry) {
    let pal = palette(ui.ctx());
    ui.label(
        RichText::new(format!("{}  •  {}", clip.game_name, clip.title))
            .strong()
            .color(pal.text_primary),
    );
    ui.add_space(6.0);
    pill_badge(ui, VIDEO_TRACK_NAME, pal.accent_text);
    for (index, stem) in clip.stems.iter().enumerate() {
        let color = match stem.kind {
            AudioStemKind::Game => pal.accent_cyan,
            AudioStemKind::Discord => pal.accent_discord,
            AudioStemKind::Other => pal.accent_amber,
            AudioStemKind::Microphone => pal.accent_green,
        };
        pill_badge(ui, &stem.kind.track_name(index), color);
    }
}

fn show_multiclip_header(ui: &mut Ui, editor: &EditorHostState) {
    let pal = palette(ui.ctx());
    ui.label(
        RichText::new("Multi-Clip Video Editor")
            .strong()
            .color(pal.text_primary),
    );
    ui.add_space(6.0);
    let badge = if editor.added_clips_count == 1 {
        "1 clip added".to_owned()
    } else {
        format!("{} clips added", editor.added_clips_count)
    };
    pill_badge(ui, &badge, pal.accent_text);
}

fn show_clips_drawer(
    ui: &mut Ui,
    editor: &mut EditorHostState,
    library: &ClipLibrary,
    previews: &mut ClipPreviews,
    action: &mut Option<EditorAction>,
) {
    let pal = palette(ui.ctx());
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Your Clips")
                .font(semibold(ui.ctx(), 14.5))
                .color(pal.text_primary),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let count = library.clips.len();
            ui.label(RichText::new(count.to_string()).size(12.0).color(pal.text_muted));
        });
    });
    ui.label(
        RichText::new("Click a clip to add it to the timeline. Saved edits are included.")
            .size(11.0)
            .color(pal.text_muted),
    );
    ui.add_space(6.0);

    ui.add(
        egui::TextEdit::singleline(&mut editor.drawer_search)
            .desired_width(ui.available_width())
            .hint_text("Search clips..."),
    );
    ui.add_space(4.0);

    let games = library.games();
    let selected_label = editor.drawer_game.as_deref().unwrap_or("All Games");
    egui::ComboBox::from_id_salt("editor_drawer_game_filter")
        .width(ui.available_width())
        .selected_text(selected_label)
        .show_ui(ui, |ui| {
            if ui
                .selectable_label(editor.drawer_game.is_none(), "All Games")
                .clicked()
            {
                editor.drawer_game = None;
            }
            for g in games {
                let is_sel = editor.drawer_game.as_deref() == Some(g.as_str());
                if ui.selectable_label(is_sel, &g).clicked() {
                    editor.drawer_game = Some(g);
                }
            }
        });

    ui.add_space(8.0);
    let clips = library.filtered(
        None,
        false,
        editor.drawer_game.as_deref(),
        &editor.drawer_search,
        ClipSort::Newest,
    );

    if clips.is_empty() {
        ui.add_space(16.0);
        ui.vertical_centered(|ui| {
            let msg = if library.clips.is_empty() {
                "No clips saved yet.\nPress F8 while gaming to save one."
            } else {
                "No clips match your filter."
            };
            ui.label(RichText::new(msg).size(12.0).color(pal.text_muted));
        });
        return;
    }

    ScrollArea::vertical()
        .id_salt("editor_clips_drawer_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for clip in clips {
                if show_drawer_clip_card(ui, clip, previews) {
                    *action = Some(EditorAction::AddClipToMontage(Box::new(clip.clone())));
                }
                ui.add_space(8.0);
            }
        });
}

fn show_drawer_clip_card(ui: &mut Ui, clip: &ClipEntry, previews: &mut ClipPreviews) -> bool {
    let pal = palette(ui.ctx());
    let width = ui.available_width();
    let thumb_h = (width * 9.0 / 16.0).round().clamp(84.0, 140.0);
    let footer_h = 46.0;
    let (card, resp) = ui.allocate_exact_size(Vec2::new(width, thumb_h + footer_h), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hovered = resp.hovered();

    ui.painter().rect_filled(card, 7.0, pal.bg_card);
    let thumb = card.with_max_y(card.top() + thumb_h);
    let rounding = CornerRadius { nw: 7, ne: 7, sw: 0, se: 0 };
    ui.painter().rect_filled(thumb, rounding, pal.media_backdrop);

    let preview = previews.show(clip, false, ui.ctx().cumulative_frame_nr());
    if let Some(tex) = preview.picture(None) {
        let shape = egui::epaint::RectShape::filled(thumb, rounding, Color32::WHITE)
            .with_texture(tex.id(), cover_uv(tex.size_vec2(), thumb.size()));
        ui.painter().add(shape);
    } else {
        let text = if preview.failed { "No preview" } else { "Loading..." };
        ui.painter().text(
            thumb.center(),
            Align2::CENTER_CENTER,
            text,
            FontId::proportional(11.0),
            Color32::from_rgb(180, 180, 185),
        );
    }

    draw_thumb_badges(ui, thumb, clip);
    draw_drawer_footer(ui, card.with_min_y(thumb.bottom()), clip, hovered);

    let border = if hovered { pal.accent_text } else { pal.border_subtle };
    ui.painter().rect_stroke(card, 7.0, Stroke::new(1.0, border), StrokeKind::Inside);

    resp.clicked()
}

fn draw_thumb_badges(ui: &Ui, thumb: Rect, clip: &ClipEntry) {
    let pal = palette(ui.ctx());
    let painter = ui.painter();
    let secs = clip.duration_ms as f32 / 1000.0;
    let dur_galley =
        painter.layout_no_wrap(format_duration(secs), semibold(ui.ctx(), 11.0), Color32::WHITE);
    let dur_rect = Align2::RIGHT_BOTTOM.anchor_size(
        thumb.right_bottom() - Vec2::splat(6.0),
        dur_galley.size() + Vec2::new(10.0, 6.0),
    );
    painter.rect_filled(dur_rect, 5.0, ON_THUMB);
    painter.galley(dur_rect.center() - dur_galley.size() * 0.5, dur_galley, Color32::WHITE);

    if clip.fcproj_path.exists() {
        let tag = painter.layout_no_wrap("Edited".to_owned(), semibold(ui.ctx(), 10.5), Color32::WHITE);
        let tag_rect = Align2::LEFT_TOP.anchor_size(
            thumb.left_top() + Vec2::splat(6.0),
            tag.size() + Vec2::new(10.0, 5.0),
        );
        painter.rect_filled(tag_rect, 5.0, pal.accent_green);
        painter.galley(tag_rect.center() - tag.size() * 0.5, tag, Color32::WHITE);
    }
}

fn draw_drawer_footer(ui: &Ui, footer: Rect, clip: &ClipEntry, hovered: bool) {
    let pal = palette(ui.ctx());
    let painter = ui.painter();
    let add_w = 52.0;
    let text_rect = footer.with_max_x(footer.right() - add_w).shrink2(Vec2::new(8.0, 4.0));

    let mut title_job = LayoutJob::simple_singleline(
        clip.title.clone(),
        semibold(ui.ctx(), 12.5),
        pal.text_primary,
    );
    title_job.wrap = TextWrapping::truncate_at_width(text_rect.width().max(20.0));
    let title = painter.layout_job(title_job);
    painter.galley(Pos2::new(text_rect.left(), text_rect.top() + 2.0), title, pal.text_primary);

    let mut game_job = LayoutJob::simple_singleline(
        clip.game_name.clone(),
        FontId::proportional(11.0),
        pal.text_secondary,
    );
    game_job.wrap = TextWrapping::truncate_at_width(text_rect.width().max(20.0));
    let game = painter.layout_job(game_job);
    painter.galley(
        Pos2::new(text_rect.left(), text_rect.bottom() - game.size().y - 2.0),
        game,
        pal.text_secondary,
    );

    let btn_rect = Rect::from_center_size(
        Pos2::new(footer.right() - add_w * 0.5 - 4.0, footer.center().y),
        Vec2::new(46.0, 24.0),
    );
    let (fill, color) = if hovered {
        (pal.accent, Color32::WHITE)
    } else {
        (pal.bg_elevated, pal.text_primary)
    };
    painter.rect_filled(btn_rect, 5.0, fill);
    painter.text(
        btn_rect.center(),
        Align2::CENTER_CENTER,
        "+ Add",
        semibold(ui.ctx(), 11.0),
        color,
    );
}
