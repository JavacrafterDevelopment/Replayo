//! Clip & Recording Dashboard rendered as a responsive grid of hover-to-scrub clip boxes
//! with instant filtering, favorites, rename/delete, adaptive Light/Dark/System theme,
//! and one-click FilmCraft opening.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

use egui::{
    Align2, Button, Color32, ColorImage, CornerRadius, FontId, Frame, Label, Margin, Pos2, Rect,
    RichText, ScrollArea, Sense, Stroke, TextureHandle, TextureOptions, Ui, Vec2,
};
use replayo_capture::CaptureStatus;
use replayo_core::filmstrip::{
    DEFAULT_FRAME_COUNT, Filmstrip, generate_filmstrip_from_mp4, load_filmstrip,
};
use replayo_core::library::{AudioStemKind, ClipEntry, ClipKind, ClipLibrary, ClipSort};

use crate::theme::{card_frame, format_duration, palette, pill_badge};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterTab {
    All,
    ClipsOnly,
    RecordingsOnly,
    FavoritesOnly,
}

pub enum DashboardAction {
    OpenInFilmcraft(Box<ClipEntry>),
    SaveClipNow,
    ToggleRecording,
    OpenCaptureStudio,
    ToggleFavorite(String),
    RenameClip(String, String),
    DeleteClip(String),
    OpenFolder(PathBuf),
    RefreshLibrary,
}

/// Clip previews kept loaded. One holds 16 thumbnails, about 4 MB.
const MAX_LOADED_STRIPS: usize = 24;

struct StripJob {
    clip_id: String,
    video_path: PathBuf,
    strip_path: PathBuf,
}

struct StripReady {
    clip_id: String,
    strip: Option<Filmstrip>,
}

pub struct DashboardState {
    pub filter_tab: FilterTab,
    pub selected_game: Option<String>,
    pub search_query: String,
    pub sort: ClipSort,
    pub rename_target: Option<(String, String)>,
    pub confirm_delete: Option<String>,
    textures: HashMap<String, Vec<TextureHandle>>,
    /// The frame each loaded clip was last on screen, to unload the ones scrolled away longest.
    last_shown: HashMap<String, u64>,
    requested: HashSet<String>,
    failed: HashSet<String>,
    job_tx: Sender<StripJob>,
    ready_rx: Receiver<StripReady>,
}

impl DashboardState {
    pub fn new(ctx: &egui::Context) -> Self {
        let (job_tx, job_rx) = channel::<StripJob>();
        let (ready_tx, ready_rx) = channel::<StripReady>();
        let wake = ctx.clone();

        let _ = thread::Builder::new()
            .name("replayo-strip-loader".to_owned())
            .spawn(move || {
                while let Ok(job) = job_rx.recv() {
                    let loaded = load_filmstrip(&job.strip_path).ok().or_else(|| {
                        if job.video_path.exists() {
                            generate_filmstrip_from_mp4(
                                &job.video_path,
                                &job.strip_path,
                                DEFAULT_FRAME_COUNT,
                            )
                            .ok()
                        } else {
                            None
                        }
                    });
                    let _ = ready_tx.send(StripReady {
                        clip_id: job.clip_id,
                        strip: loaded,
                    });
                    wake.request_repaint();
                }
            });

        Self {
            filter_tab: FilterTab::All,
            selected_game: None,
            search_query: String::new(),
            sort: ClipSort::Newest,
            rename_target: None,
            confirm_delete: None,
            textures: HashMap::new(),
            last_shown: HashMap::new(),
            requested: HashSet::new(),
            failed: HashSet::new(),
            job_tx,
            ready_rx,
        }
    }

    pub fn invalidate_clip(&mut self, clip_id: &str) {
        self.textures.remove(clip_id);
        self.last_shown.remove(clip_id);
        self.requested.remove(clip_id);
        self.failed.remove(clip_id);
    }

    fn poll_ready_strips(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.ready_rx.try_recv() {
            if let Some(strip) = msg.strip
                && !strip.frames.is_empty()
            {
                let mut handles = Vec::with_capacity(strip.frames.len());
                for (i, f) in strip.frames.into_iter().enumerate() {
                    let img = ColorImage::from_rgba_unmultiplied(
                        [f.width as usize, f.height as usize],
                        &f.rgba,
                    );
                    let tex = ctx.load_texture(
                        format!("clip_{}_{}", msg.clip_id, i),
                        img,
                        TextureOptions::LINEAR,
                    );
                    handles.push(tex);
                }
                self.textures.insert(msg.clip_id, handles);
            } else {
                self.failed.insert(msg.clip_id);
            }
        }
    }

    /// Loads the preview of a clip that is on screen.
    fn note_shown(&mut self, clip: &ClipEntry, frame: u64) {
        self.last_shown.insert(clip.id.clone(), frame);
        self.ensure_strip_requested(clip);
    }

    /// Unloads the previews that have been off screen longest once more than
    /// [`MAX_LOADED_STRIPS`] are loaded; they load again when scrolled back to.
    fn unload_hidden_strips(&mut self, frame: u64) {
        let excess = self.textures.len().saturating_sub(MAX_LOADED_STRIPS);
        if excess == 0 {
            return;
        }
        let mut hidden: Vec<(u64, String)> = self
            .textures
            .keys()
            .map(|id| (self.last_shown.get(id).copied().unwrap_or(0), id.clone()))
            .filter(|(shown, _)| *shown != frame)
            .collect();
        hidden.sort_unstable();
        for (_, id) in hidden.into_iter().take(excess) {
            self.invalidate_clip(&id);
        }
    }

    fn ensure_strip_requested(&mut self, clip: &ClipEntry) {
        if self.textures.contains_key(&clip.id)
            || self.requested.contains(&clip.id)
            || self.failed.contains(&clip.id)
        {
            return;
        }
        self.requested.insert(clip.id.clone());
        let _ = self.job_tx.send(StripJob {
            clip_id: clip.id.clone(),
            video_path: clip.video_path.clone(),
            strip_path: clip.filmstrip_path.clone(),
        });
    }
}

pub fn show_dashboard(
    ui: &mut Ui,
    state: &mut DashboardState,
    library: &ClipLibrary,
    capture_status: &CaptureStatus,
) -> Option<DashboardAction> {
    state.poll_ready_strips(ui.ctx());
    let mut action = None;

    show_active_game_hero(ui, capture_status, &mut action);
    ui.add_space(10.0);
    show_filter_toolbar(ui, state, library, &mut action);
    ui.add_space(10.0);

    let kind_filter = match state.filter_tab {
        FilterTab::All | FilterTab::FavoritesOnly => None,
        FilterTab::ClipsOnly => Some(ClipKind::Clip),
        FilterTab::RecordingsOnly => Some(ClipKind::Recording),
    };
    let fav_only = state.filter_tab == FilterTab::FavoritesOnly;
    let clips = library.filtered(
        kind_filter,
        fav_only,
        state.selected_game.as_deref(),
        &state.search_query,
        state.sort,
    );

    if clips.is_empty() {
        show_empty_library_card(ui, library.clips.is_empty(), capture_status, &mut action);
        return action;
    }

    ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let avail = ui.available_width().max(240.0);
            let spacing = 14.0;
            let target_box_w = 270.0;
            let cols =
                (((avail + spacing) / (target_box_w + spacing)).floor() as usize).clamp(1, 5);
            let card_w = ((avail - spacing * ((cols - 1) as f32)) / (cols as f32))
                .floor()
                .max(220.0);

            for row in clips.chunks(cols) {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = spacing;
                    for clip in row {
                        show_clip_box(ui, state, clip, card_w, &mut action);
                    }
                });
                ui.add_space(spacing);
            }
        });
    state.unload_hidden_strips(ui.ctx().cumulative_frame_nr());

    action
}

fn active_tracks_summary(status: &CaptureStatus) -> String {
    let mut tracks: Vec<String> = Vec::new();
    if let Some(game) = &status.detected_game {
        tracks.push(game.name.clone());
    } else if let Some(ov) = &status.target_override {
        tracks.push(if ov.title.trim().is_empty() {
            ov.exe_name.clone()
        } else {
            ov.title.clone()
        });
    }
    if let Some(voice) = status.open_voice_apps.first() {
        tracks.push(voice.name.clone());
    }
    tracks.push("System Audio".to_owned());
    tracks.push("Mic".to_owned());
    tracks.join(" • ")
}

fn show_active_game_hero(
    ui: &mut Ui,
    status: &CaptureStatus,
    action: &mut Option<DashboardAction>,
) {
    let pal = palette(ui.ctx());
    let active_tracks = active_tracks_summary(status);

    Frame::new()
        .fill(pal.bg_card)
        .stroke(Stroke::new(1.0, pal.border_subtle))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let (badge_txt, dot_col, game_title, sub_txt) =
                    if let Some(ov) = &status.target_override {
                        (
                            "LOCKED TARGET",
                            pal.accent_cyan,
                            if ov.title.trim().is_empty() {
                                ov.exe_name.clone()
                            } else {
                                ov.title.clone()
                            },
                            format!("{} • Active tracks: {active_tracks}", ov.exe_name),
                        )
                    } else if let Some(game) = &status.detected_game {
                        (
                            "GAME DETECTED",
                            pal.accent_green,
                            game.name.clone(),
                            format!(
                                "{} (PID {}) • Active tracks: {active_tracks}",
                                game.exe_name, game.pid
                            ),
                        )
                    } else {
                        (
                            "STANDBY CAPTURE",
                            pal.accent_amber,
                            "No game open — Desktop buffer active".to_owned(),
                            format!(
                                "Anti-cheat safe capture • Active tracks: {active_tracks}"
                            ),
                        )
                    };

                pill_badge(ui, badge_txt, dot_col);
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(game_title)
                            .size(15.0)
                            .strong()
                            .color(pal.text_primary),
                    );
                    ui.label(
                        RichText::new(sub_txt)
                            .size(11.5)
                            .color(pal.text_secondary),
                    );
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let is_rec = status.recording_secs > 0.0
                        || matches!(status.mode, replayo_capture::CaptureMode::PlainRecording);
                    let rec_label = if is_rec {
                        format!(
                            "Stop Recording ({})",
                            format_duration(status.recording_secs)
                        )
                    } else {
                        "Record Session".to_owned()
                    };
                    let (rec_fill, rec_text) = if is_rec {
                        (pal.accent_crimson, Color32::WHITE)
                    } else {
                        (pal.bg_elevated, pal.text_primary)
                    };
                    if ui
                        .add(
                            Button::new(RichText::new(rec_label).strong().color(rec_text))
                                .fill(rec_fill)
                                .stroke(Stroke::new(1.0, pal.border_subtle))
                                .corner_radius(CornerRadius::same(7)),
                        )
                        .clicked()
                    {
                        *action = Some(DashboardAction::ToggleRecording);
                    }

                    let clip_label = format!("Clip Last {}s", status.target_buffer_secs);
                    if ui
                        .add(
                            Button::new(RichText::new(clip_label).strong().color(Color32::WHITE))
                                .fill(pal.accent_violet)
                                .corner_radius(CornerRadius::same(7)),
                        )
                        .clicked()
                    {
                        *action = Some(DashboardAction::SaveClipNow);
                    }

                    if ui
                        .add(
                            Button::new(
                                RichText::new("Audio & Target").color(pal.text_secondary),
                            )
                            .fill(pal.bg_card_alt)
                            .stroke(Stroke::new(1.0, pal.border_subtle))
                            .corner_radius(CornerRadius::same(7)),
                        )
                        .clicked()
                    {
                        *action = Some(DashboardAction::OpenCaptureStudio);
                    }
                });
            });
        });
}

fn show_filter_toolbar(
    ui: &mut Ui,
    state: &mut DashboardState,
    library: &ClipLibrary,
    action: &mut Option<DashboardAction>,
) {
    let pal = palette(ui.ctx());

    ui.horizontal_wrapped(|ui| {
        for (tab, label) in [
            (FilterTab::All, "All Media"),
            (FilterTab::ClipsOnly, "Replay Clips"),
            (FilterTab::RecordingsOnly, "Full Recordings"),
            (FilterTab::FavoritesOnly, "Favorites"),
        ] {
            let active = state.filter_tab == tab;
            let btn = Button::new(
                RichText::new(label)
                    .size(12.5)
                    .strong()
                    .color(if active {
                        Color32::WHITE
                    } else {
                        pal.text_secondary
                    }),
            )
            .fill(if active {
                pal.accent_violet
            } else {
                pal.bg_card
            })
            .stroke(Stroke::new(
                1.0,
                if active {
                    pal.accent_violet
                } else {
                    pal.border_subtle
                },
            ))
            .corner_radius(CornerRadius::same(7));
            if ui.add(btn).clicked() {
                state.filter_tab = tab;
            }
        }

        ui.add_space(8.0);
        let games = library.games();
        let selected_label = state.selected_game.as_deref().unwrap_or("All Games");
        egui::ComboBox::from_id_salt("dash_game_filter")
            .selected_text(selected_label)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(state.selected_game.is_none(), "All Games")
                    .clicked()
                {
                    state.selected_game = None;
                }
                for g in games {
                    let is_sel = state.selected_game.as_deref() == Some(g.as_str());
                    if ui.selectable_label(is_sel, &g).clicked() {
                        state.selected_game = Some(g);
                    }
                }
            });

        egui::ComboBox::from_id_salt("dash_sort")
            .selected_text(match state.sort {
                ClipSort::Newest => "Newest first",
                ClipSort::Oldest => "Oldest first",
                ClipSort::Longest => "Longest",
                ClipSort::GameAsc => "By Game",
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut state.sort, ClipSort::Newest, "Newest first");
                ui.selectable_value(&mut state.sort, ClipSort::Oldest, "Oldest first");
                ui.selectable_value(&mut state.sort, ClipSort::Longest, "Longest");
                ui.selectable_value(&mut state.sort, ClipSort::GameAsc, "By Game");
            });

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add(
                    Button::new(RichText::new("Refresh").color(pal.text_secondary))
                        .fill(pal.bg_card)
                        .stroke(Stroke::new(1.0, pal.border_subtle))
                        .corner_radius(CornerRadius::same(7)),
                )
                .clicked()
            {
                *action = Some(DashboardAction::RefreshLibrary);
            }
            ui.add(
                egui::TextEdit::singleline(&mut state.search_query)
                    .desired_width(210.0)
                    .hint_text("Search clips or games..."),
            );
        });
    });
}

/// Renders a single uniform-width clip box strictly constrained to `card_w` so multiple
/// clip boxes sit cleanly side-by-side in a responsive multi-column grid.
fn show_clip_box(
    ui: &mut Ui,
    state: &mut DashboardState,
    clip: &ClipEntry,
    card_w: f32,
    action: &mut Option<DashboardAction>,
) {
    let pal = palette(ui.ctx());
    let inner_w = (card_w - 20.0).max(160.0);
    let thumb_h = (inner_w * 9.0 / 16.0).round().max(115.0);
    let box_h = thumb_h + 132.0;

    ui.allocate_ui_with_layout(
        Vec2::new(card_w, box_h),
        egui::Layout::top_down(egui::Align::LEFT),
        |ui| {
            ui.set_min_width(card_w);
            ui.set_max_width(card_w);

            Frame::new()
                .fill(pal.bg_card)
                .stroke(Stroke::new(1.0, pal.border_subtle))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.set_min_width(inner_w);
                    ui.set_max_width(inner_w);

                    let (rect, resp) =
                        ui.allocate_exact_size(Vec2::new(inner_w, thumb_h), Sense::click());
                    if ui.is_rect_visible(rect) {
                        state.note_shown(clip, ui.ctx().cumulative_frame_nr());
                    }
                    draw_scrub_preview(ui, rect, &resp, state.textures.get(&clip.id), clip);

                    if resp.clicked() {
                        *action = Some(DashboardAction::OpenInFilmcraft(Box::new(clip.clone())));
                    }

                    ui.add_space(8.0);
                    show_tile_metadata(ui, state, clip, inner_w, action);
                });
        },
    );
}

fn draw_scrub_preview(
    ui: &Ui,
    rect: Rect,
    resp: &egui::Response,
    textures: Option<&Vec<TextureHandle>>,
    clip: &ClipEntry,
) {
    let pal = palette(ui.ctx());
    let painter = ui.painter_at(rect);
    let rounding = CornerRadius::same(8);
    painter.rect_filled(rect, rounding, pal.media_backdrop);

    let hover_t = resp
        .hover_pos()
        .filter(|pos| rect.contains(*pos))
        .map(|pos| ((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0));

    if let Some(frames) = textures.filter(|v| !v.is_empty()) {
        let idx = if let Some(t) = hover_t {
            ((t * ((frames.len() - 1) as f32)).round() as usize).min(frames.len() - 1)
        } else {
            frames.len() / 2
        };
        let tex = &frames[idx];
        painter.image(
            tex.id(),
            rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            format!("{}\nExtracting preview...", clip.game_name),
            FontId::proportional(12.5),
            Color32::from_rgb(165, 177, 200),
        );
    }

    let border_col = if hover_t.is_some() {
        pal.accent_cyan
    } else {
        pal.border_subtle
    };
    painter.rect_stroke(
        rect,
        rounding,
        Stroke::new(if hover_t.is_some() { 1.5 } else { 1.0 }, border_col),
        egui::StrokeKind::Inside,
    );

    // Top-left badge (dark translucent overlay so it stays legible over any game frame)
    let (badge_lbl, badge_col) = if hover_t.is_some() {
        ("SCRUBBING", Color32::from_rgb(34, 211, 238))
    } else {
        match clip.kind {
            ClipKind::Clip => ("CLIP", Color32::from_rgb(245, 158, 11)),
            ClipKind::Recording => ("RECORDING", Color32::from_rgb(244, 63, 94)),
        }
    };
    let badge_rect = Rect::from_min_size(rect.min + Vec2::new(8.0, 8.0), Vec2::new(76.0, 20.0));
    painter.rect_filled(
        badge_rect,
        CornerRadius::same(5),
        Color32::from_rgba_unmultiplied(10, 12, 18, 210),
    );
    painter.text(
        badge_rect.center(),
        Align2::CENTER_CENTER,
        badge_lbl,
        FontId::proportional(10.0),
        badge_col,
    );

    // Top-right duration badge
    let dur_secs = (clip.duration_ms as f32) / 1000.0;
    let dur_txt = format_duration(dur_secs);
    let dur_rect = Rect::from_min_size(
        Pos2::new(rect.right() - 54.0, rect.top() + 8.0),
        Vec2::new(46.0, 20.0),
    );
    painter.rect_filled(
        dur_rect,
        CornerRadius::same(5),
        Color32::from_rgba_unmultiplied(10, 12, 18, 210),
    );
    painter.text(
        dur_rect.center(),
        Align2::CENTER_CENTER,
        dur_txt,
        FontId::monospace(10.5),
        Color32::WHITE,
    );

    // Bottom scrub timeline bar when hovering left -> right
    if let Some(t) = hover_t {
        let strip_rect = Rect::from_min_max(
            Pos2::new(rect.left(), rect.bottom() - 28.0),
            rect.max,
        );
        painter.rect_filled(
            strip_rect,
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(8, 10, 16, 215),
        );

        let bar_rect = Rect::from_min_max(
            Pos2::new(rect.left() + 10.0, rect.bottom() - 9.0),
            Pos2::new(rect.right() - 10.0, rect.bottom() - 5.0),
        );
        painter.rect_filled(
            bar_rect,
            CornerRadius::same(2),
            Color32::from_rgb(76, 89, 128),
        );

        let handle_x = bar_rect.left() + bar_rect.width() * t;
        let fill_rect = Rect::from_min_max(bar_rect.min, Pos2::new(handle_x, bar_rect.max.y));
        painter.rect_filled(
            fill_rect,
            CornerRadius::same(2),
            Color32::from_rgb(139, 92, 246),
        );
        painter.circle_filled(
            Pos2::new(handle_x, bar_rect.center().y),
            5.0,
            Color32::from_rgb(34, 211, 238),
        );

        let time_label = format!(
            "{} / {}",
            format_duration(dur_secs * t),
            format_duration(dur_secs)
        );
        painter.text(
            Pos2::new(rect.left() + 10.0, rect.bottom() - 19.0),
            Align2::LEFT_CENTER,
            time_label,
            FontId::monospace(10.5),
            Color32::WHITE,
        );
        painter.text(
            Pos2::new(rect.right() - 10.0, rect.bottom() - 19.0),
            Align2::RIGHT_CENTER,
            "Click to edit",
            FontId::proportional(10.0),
            Color32::from_rgb(34, 211, 238),
        );
    }
}

fn show_tile_metadata(
    ui: &mut Ui,
    state: &mut DashboardState,
    clip: &ClipEntry,
    inner_w: f32,
    action: &mut Option<DashboardAction>,
) {
    let pal = palette(ui.ctx());
    let is_renaming = state
        .rename_target
        .as_ref()
        .is_some_and(|(id, _)| id == &clip.id);

    if is_renaming {
        if let Some((id, buf)) = state.rename_target.as_mut() {
            let clip_id = id.clone();
            let mut commit = false;
            let mut cancel = false;
            ui.horizontal(|ui| {
                let edit_res = ui.add(
                    egui::TextEdit::singleline(buf).desired_width((inner_w - 92.0).max(80.0)),
                );
                if edit_res.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    commit = true;
                }
                if ui.small_button("Save").clicked() {
                    commit = true;
                }
                if ui.small_button("X").clicked() {
                    cancel = true;
                }
            });
            if cancel {
                state.rename_target = None;
            } else if commit
                && let Some((_, final_title)) = state.rename_target.take()
            {
                *action = Some(DashboardAction::RenameClip(clip_id, final_title));
            }
        }
    } else {
        ui.horizontal(|ui| {
            ui.add_sized(
                Vec2::new((inner_w - 28.0).max(90.0), 18.0),
                Label::new(
                    RichText::new(&clip.title)
                        .size(13.0)
                        .strong()
                        .color(pal.text_primary),
                )
                .truncate(),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let star = if clip.favorite { "★" } else { "☆" };
                let star_col = if clip.favorite {
                    pal.accent_amber
                } else {
                    pal.text_muted
                };
                if ui
                    .add(Button::new(RichText::new(star).color(star_col)).frame(false))
                    .clicked()
                {
                    *action = Some(DashboardAction::ToggleFavorite(clip.id.clone()));
                }
            });
        });
    }

    ui.horizontal(|ui| {
        ui.add(
            Label::new(
                RichText::new(&clip.game_name)
                    .size(11.5)
                    .strong()
                    .color(pal.accent_violet),
            )
            .truncate(),
        );
        ui.label(
            RichText::new(format!("• {}x{}", clip.width, clip.height))
                .size(10.5)
                .color(pal.text_muted),
        );
    });

    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        for stem in &clip.stems {
            // Only show Discord pill if Discord audio was actually recorded on this clip.
            if stem.kind == AudioStemKind::Discord && !stem.has_audio {
                continue;
            }
            let col = match stem.kind {
                AudioStemKind::Game => pal.accent_cyan,
                AudioStemKind::Discord => pal.accent_discord,
                AudioStemKind::Other => pal.accent_amber,
                AudioStemKind::Microphone => pal.accent_green,
            };
            pill_badge(ui, stem.kind.short_badge(), col);
        }
    });

    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if ui
            .add(
                Button::new(RichText::new("Edit").size(11.5).strong().color(Color32::WHITE))
                    .fill(pal.accent_violet)
                    .corner_radius(CornerRadius::same(6)),
            )
            .clicked()
        {
            *action = Some(DashboardAction::OpenInFilmcraft(Box::new(clip.clone())));
        }

        if ui
            .add(
                Button::new(RichText::new("Rename").size(11.0).color(pal.text_secondary))
                    .fill(pal.bg_card_alt)
                    .stroke(Stroke::new(1.0, pal.border_subtle))
                    .corner_radius(CornerRadius::same(6)),
            )
            .clicked()
        {
            state.rename_target = Some((clip.id.clone(), clip.title.clone()));
        }

        if ui
            .add(
                Button::new(RichText::new("Folder").size(11.0).color(pal.text_secondary))
                    .fill(pal.bg_card_alt)
                    .stroke(Stroke::new(1.0, pal.border_subtle))
                    .corner_radius(CornerRadius::same(6)),
            )
            .clicked()
        {
            *action = Some(DashboardAction::OpenFolder(clip.folder.clone()));
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let confirming = state.confirm_delete.as_deref() == Some(clip.id.as_str());
            if confirming {
                if ui
                    .add(
                        Button::new(RichText::new("Del").size(11.0).color(Color32::WHITE))
                            .fill(pal.accent_crimson)
                            .corner_radius(CornerRadius::same(6)),
                    )
                    .clicked()
                {
                    state.confirm_delete = None;
                    *action = Some(DashboardAction::DeleteClip(clip.id.clone()));
                }
                if ui.small_button("No").clicked() {
                    state.confirm_delete = None;
                }
            } else if ui
                .add(
                    Button::new(RichText::new("Delete").size(11.0).color(pal.text_muted))
                        .fill(pal.bg_card_alt)
                        .stroke(Stroke::new(1.0, pal.border_subtle))
                        .corner_radius(CornerRadius::same(6)),
                )
                .clicked()
            {
                state.confirm_delete = Some(clip.id.clone());
            }
        });
    });
}

fn show_empty_library_card(
    ui: &mut Ui,
    completely_empty: bool,
    status: &CaptureStatus,
    action: &mut Option<DashboardAction>,
) {
    let pal = palette(ui.ctx());
    ui.add_space(24.0);
    card_frame(ui.ctx()).show(ui, |ui| {
        ui.vertical_centered(|ui| {
            ui.add_space(12.0);
            let title = if completely_empty {
                "Your Replayo library is ready for your first highlight"
            } else {
                "No clips match your current filters"
            };
            ui.label(
                RichText::new(title)
                    .size(17.0)
                    .strong()
                    .color(pal.text_primary),
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!(
                    "Press Save Clip (default F8) to save the last {}s with isolated audio tracks for your open apps, or Record (default F9) for a full session.",
                    status.target_buffer_secs
                ))
                .color(pal.text_secondary),
            );
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if ui
                    .add(
                        Button::new(
                            RichText::new("Save Instant Clip Now")
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(pal.accent_violet)
                        .corner_radius(CornerRadius::same(8)),
                    )
                    .clicked()
                {
                    *action = Some(DashboardAction::SaveClipNow);
                }
                if ui
                    .add(
                        Button::new(
                            RichText::new("Open Capture Studio").color(pal.text_primary),
                        )
                        .fill(pal.bg_elevated)
                        .stroke(Stroke::new(1.0, pal.border_subtle))
                        .corner_radius(CornerRadius::same(8)),
                    )
                    .clicked()
                {
                    *action = Some(DashboardAction::OpenCaptureStudio);
                }
            });
            ui.add_space(12.0);
        });
    });
}
