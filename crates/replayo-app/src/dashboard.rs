//! Medal.tv-inspired Clip & Recording Dashboard with cursor left-to-right hover-to-scrub
//! filmstrip preview, instant filtering, favorites, rename/delete, and one-click FilmCraft opening.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

use egui::{
    Align2, Button, Color32, ColorImage, CornerRadius, FontId, Frame, Margin, Pos2, Rect,
    RichText, ScrollArea, Sense, Stroke, TextureHandle, TextureOptions, Ui, Vec2,
};
use replayo_capture::CaptureStatus;
use replayo_core::filmstrip::{DEFAULT_FRAME_COUNT, Filmstrip, generate_filmstrip_from_mp4, load_filmstrip};
use replayo_core::library::{AudioStemKind, ClipEntry, ClipKind, ClipLibrary, ClipSort};

use crate::theme::{
    ACCENT_AMBER, ACCENT_CRIMSON, ACCENT_CYAN, ACCENT_DISCORD, ACCENT_GREEN, ACCENT_VIOLET,
    BG_CARD, BG_CARD_ALT, BG_ELEVATED, BG_VOID, BORDER_BRIGHT, BORDER_SUBTLE, TEXT_MUTED,
    TEXT_PRIMARY, TEXT_SECONDARY, card_frame, format_duration, pill_badge,
};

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
            requested: HashSet::new(),
            failed: HashSet::new(),
            job_tx,
            ready_rx,
        }
    }

    pub fn invalidate_clip(&mut self, clip_id: &str) {
        self.textures.remove(clip_id);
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

    ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        let avail = ui.available_width();
        let cols = if avail >= 1220.0 {
            3
        } else if avail >= 740.0 {
            2
        } else {
            1
        };
        let spacing = 14.0;
        let card_w = ((avail - spacing * ((cols - 1) as f32)) / (cols as f32)).max(280.0);

        for row in clips.chunks(cols) {
            ui.horizontal_top(|ui| {
                for (col_idx, clip) in row.iter().enumerate() {
                    if col_idx > 0 {
                        ui.add_space(spacing);
                    }
                    state.ensure_strip_requested(clip);
                    show_clip_tile(ui, state, clip, card_w, &mut action);
                }
            });
            ui.add_space(spacing);
        }
    });

    action
}

fn show_active_game_hero(
    ui: &mut Ui,
    status: &CaptureStatus,
    action: &mut Option<DashboardAction>,
) {
    Frame::new()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let (badge_txt, dot_col, game_title, sub_txt) = if let Some(ov) = &status.target_override {
                    (
                        "LOCKED TARGET",
                        ACCENT_CYAN,
                        if ov.title.trim().is_empty() { ov.exe_name.clone() } else { ov.title.clone() },
                        format!("{} • Hover any tile below left-to-right to scrub before editing", ov.exe_name),
                    )
                } else if let Some(game) = &status.detected_game {
                    (
                        "GAME DETECTED",
                        ACCENT_GREEN,
                        game.name.clone(),
                        format!(
                            "{} (PID {}) • Separated stems: Game / Discord / Other / Mic",
                            game.exe_name, game.pid
                        ),
                    )
                } else {
                    (
                        "STANDBY CAPTURE",
                        ACCENT_AMBER,
                        "No game open — Desktop buffer active".to_owned(),
                        "Launch any game to auto-tag clips and isolate Game vs Discord audio".to_owned(),
                    )
                };

                pill_badge(ui, badge_txt, dot_col);
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new(game_title).size(15.0).strong().color(TEXT_PRIMARY));
                    ui.label(RichText::new(sub_txt).size(11.5).color(TEXT_SECONDARY));
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let is_rec = status.recording_secs > 0.0
                        || matches!(status.mode, replayo_capture::CaptureMode::PlainRecording);
                    let rec_label = if is_rec {
                        format!("Stop Recording ({})", format_duration(status.recording_secs))
                    } else {
                        "Record Session".to_owned()
                    };
                    let rec_fill = if is_rec { ACCENT_CRIMSON } else { BG_ELEVATED };
                    if ui
                        .add(
                            Button::new(RichText::new(rec_label).strong().color(Color32::WHITE))
                                .fill(rec_fill)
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
                                .fill(ACCENT_VIOLET)
                                .corner_radius(CornerRadius::same(7)),
                        )
                        .clicked()
                    {
                        *action = Some(DashboardAction::SaveClipNow);
                    }

                    if ui
                        .add(
                            Button::new(RichText::new("Audio & Target").color(TEXT_SECONDARY))
                                .fill(BG_CARD_ALT)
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
                    .color(if active { Color32::WHITE } else { TEXT_SECONDARY }),
            )
            .fill(if active { ACCENT_VIOLET } else { BG_CARD })
            .stroke(Stroke::new(1.0, if active { ACCENT_VIOLET } else { BORDER_SUBTLE }))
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
                    Button::new(RichText::new("Refresh").color(TEXT_SECONDARY))
                        .fill(BG_CARD)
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

fn show_clip_tile(
    ui: &mut Ui,
    state: &mut DashboardState,
    clip: &ClipEntry,
    card_w: f32,
    action: &mut Option<DashboardAction>,
) {
    let preview_h = (card_w * 9.0 / 16.0).round();

    Frame::new()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(card_w - 20.0);
            let inner_w = ui.available_width();
            let thumb_h = (inner_w * (preview_h / card_w)).round().max(140.0);

            let (rect, resp) = ui.allocate_exact_size(Vec2::new(inner_w, thumb_h), Sense::click());
            draw_scrub_preview(ui, rect, &resp, state.textures.get(&clip.id), clip);

            if resp.clicked() {
                *action = Some(DashboardAction::OpenInFilmcraft(Box::new(clip.clone())));
            }

            ui.add_space(8.0);
            show_tile_metadata(ui, state, clip, action);
        });
}

fn draw_scrub_preview(
    ui: &Ui,
    rect: Rect,
    resp: &egui::Response,
    textures: Option<&Vec<TextureHandle>>,
    clip: &ClipEntry,
) {
    let painter = ui.painter_at(rect);
    let rounding = CornerRadius::same(8);
    painter.rect_filled(rect, rounding, BG_VOID);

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
            format!("{}\nExtracting video preview...", clip.game_name),
            FontId::proportional(13.0),
            TEXT_MUTED,
        );
    }

    // Border & subtle hover glow
    let border_col = if hover_t.is_some() { ACCENT_CYAN } else { BORDER_SUBTLE };
    painter.rect_stroke(
        rect,
        rounding,
        Stroke::new(if hover_t.is_some() { 1.5 } else { 1.0 }, border_col),
        egui::StrokeKind::Inside,
    );

    // Top-left badge (KIND or SCRUBBING)
    let (badge_lbl, badge_bg) = if hover_t.is_some() {
        ("SCRUBBING", ACCENT_CYAN)
    } else {
        match clip.kind {
            ClipKind::Clip => ("CLIP", ACCENT_AMBER),
            ClipKind::Recording => ("RECORDING", ACCENT_CRIMSON),
        }
    };
    let badge_rect = Rect::from_min_size(rect.min + Vec2::new(8.0, 8.0), Vec2::new(78.0, 20.0));
    painter.rect_filled(badge_rect, CornerRadius::same(5), Color32::from_rgba_unmultiplied(10, 12, 18, 205));
    painter.text(
        badge_rect.center(),
        Align2::CENTER_CENTER,
        badge_lbl,
        FontId::proportional(10.5),
        badge_bg,
    );

    // Top-right duration badge
    let dur_secs = (clip.duration_ms as f32) / 1000.0;
    let dur_txt = format_duration(dur_secs);
    let dur_rect = Rect::from_min_size(
        Pos2::new(rect.right() - 56.0, rect.top() + 8.0),
        Vec2::new(48.0, 20.0),
    );
    painter.rect_filled(dur_rect, CornerRadius::same(5), Color32::from_rgba_unmultiplied(10, 12, 18, 205));
    painter.text(
        dur_rect.center(),
        Align2::CENTER_CENTER,
        dur_txt,
        FontId::monospace(11.0),
        TEXT_PRIMARY,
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
            Color32::from_rgba_unmultiplied(8, 10, 16, 210),
        );

        let bar_rect = Rect::from_min_max(
            Pos2::new(rect.left() + 10.0, rect.bottom() - 9.0),
            Pos2::new(rect.right() - 10.0, rect.bottom() - 5.0),
        );
        painter.rect_filled(bar_rect, CornerRadius::same(2), BORDER_BRIGHT);

        let handle_x = bar_rect.left() + bar_rect.width() * t;
        let fill_rect = Rect::from_min_max(bar_rect.min, Pos2::new(handle_x, bar_rect.max.y));
        painter.rect_filled(fill_rect, CornerRadius::same(2), ACCENT_VIOLET);
        painter.circle_filled(Pos2::new(handle_x, bar_rect.center().y), 5.0, ACCENT_CYAN);

        let time_label = format!(
            "{} / {}",
            format_duration(dur_secs * t),
            format_duration(dur_secs)
        );
        painter.text(
            Pos2::new(rect.left() + 10.0, rect.bottom() - 19.0),
            Align2::LEFT_CENTER,
            time_label,
            FontId::monospace(11.0),
            TEXT_PRIMARY,
        );
        painter.text(
            Pos2::new(rect.right() - 10.0, rect.bottom() - 19.0),
            Align2::RIGHT_CENTER,
            "Click to edit in FilmCraft",
            FontId::proportional(10.5),
            ACCENT_CYAN,
        );
    }
}

fn show_tile_metadata(
    ui: &mut Ui,
    state: &mut DashboardState,
    clip: &ClipEntry,
    action: &mut Option<DashboardAction>,
) {
    let is_renaming = state.rename_target.as_ref().is_some_and(|(id, _)| id == &clip.id);
    if is_renaming {
        if let Some((id, buf)) = state.rename_target.as_mut() {
            let clip_id = id.clone();
            let mut commit = false;
            let mut cancel = false;
            ui.horizontal(|ui| {
                let edit_res = ui.add(egui::TextEdit::singleline(buf).desired_width(ui.available_width() - 95.0));
                if edit_res.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    commit = true;
                }
                if ui.button("Save").clicked() {
                    commit = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
            if cancel {
                state.rename_target = None;
            } else if commit && let Some((_, final_title)) = state.rename_target.take() {
                *action = Some(DashboardAction::RenameClip(clip_id, final_title));
            }
        }
    } else {
        ui.horizontal(|ui| {
            ui.label(RichText::new(&clip.title).size(13.5).strong().color(TEXT_PRIMARY));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let star = if clip.favorite { "★" } else { "☆" };
                let star_col = if clip.favorite { ACCENT_AMBER } else { TEXT_MUTED };
                if ui.add(Button::new(RichText::new(star).color(star_col)).frame(false)).clicked() {
                    *action = Some(DashboardAction::ToggleFavorite(clip.id.clone()));
                }
            });
        });
    }

    ui.horizontal(|ui| {
        ui.label(RichText::new(&clip.game_name).size(11.5).strong().color(ACCENT_VIOLET));
        ui.label(RichText::new(format!("• {}x{}", clip.width, clip.height)).size(11.0).color(TEXT_MUTED));
    });

    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        for stem in &clip.stems {
            let col = match stem.kind {
                AudioStemKind::Game => ACCENT_CYAN,
                AudioStemKind::Discord => ACCENT_DISCORD,
                AudioStemKind::Other => ACCENT_AMBER,
                AudioStemKind::Microphone => ACCENT_GREEN,
            };
            pill_badge(ui, stem.kind.short_badge(), col);
        }
    });

    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if ui
            .add(
                Button::new(RichText::new("Edit in FilmCraft").size(12.0).strong().color(Color32::WHITE))
                    .fill(ACCENT_VIOLET)
                    .corner_radius(CornerRadius::same(6)),
            )
            .clicked()
        {
            *action = Some(DashboardAction::OpenInFilmcraft(Box::new(clip.clone())));
        }

        if ui
            .add(Button::new(RichText::new("Rename").size(11.5).color(TEXT_SECONDARY)).fill(BG_CARD_ALT))
            .clicked()
        {
            state.rename_target = Some((clip.id.clone(), clip.title.clone()));
        }

        if ui
            .add(Button::new(RichText::new("Folder").size(11.5).color(TEXT_SECONDARY)).fill(BG_CARD_ALT))
            .clicked()
        {
            *action = Some(DashboardAction::OpenFolder(clip.folder.clone()));
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let confirming = state.confirm_delete.as_deref() == Some(clip.id.as_str());
            if confirming {
                if ui
                    .add(Button::new(RichText::new("Confirm").size(11.5).color(Color32::WHITE)).fill(ACCENT_CRIMSON))
                    .clicked()
                {
                    state.confirm_delete = None;
                    *action = Some(DashboardAction::DeleteClip(clip.id.clone()));
                }
                if ui.small_button("No").clicked() {
                    state.confirm_delete = None;
                }
            } else if ui
                .add(Button::new(RichText::new("Delete").size(11.5).color(TEXT_MUTED)).fill(BG_CARD_ALT))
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
    ui.add_space(24.0);
    card_frame().show(ui, |ui| {
        ui.vertical_centered(|ui| {
            ui.add_space(12.0);
            let title = if completely_empty {
                "Your Replayo library is ready for your first highlight"
            } else {
                "No clips match your current filters"
            };
            ui.label(RichText::new(title).size(17.0).strong().color(TEXT_PRIMARY));
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!(
                    "Press {} (default F8) to save the last {}s with separated Game, Discord, Other, and Mic tracks, or {} (default F9) to record a full session.",
                    "Save Clip", status.target_buffer_secs, "Record"
                ))
                .color(TEXT_SECONDARY),
            );
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if ui
                    .add(
                        Button::new(RichText::new("Save Instant Clip Now").strong().color(Color32::WHITE))
                            .fill(ACCENT_VIOLET)
                            .corner_radius(CornerRadius::same(8)),
                    )
                    .clicked()
                {
                    *action = Some(DashboardAction::SaveClipNow);
                }
                if ui
                    .add(
                        Button::new(RichText::new("Open Capture Studio").color(TEXT_PRIMARY))
                            .fill(BG_ELEVATED)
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
