//! Cohesive embedded FilmCraft multi-track timeline editor panel inside Replayo.

use egui::{Button, CornerRadius, Frame, Margin, RichText, Stroke, Ui};
use filmcraft_ui_egui::FilmcraftApp;
use replayo_core::bundle::open_clip_in_filmcraft_session;
use replayo_core::library::{AudioStemKind, ClipEntry};

use crate::theme::{palette, pill_badge};

#[derive(Default)]
pub struct EditorHostState {
    pub active_clip: Option<ClipEntry>,
    pub status_banner: Option<String>,
}

pub enum EditorAction {
    BackToClips,
    ReloadCurrentClip,
    SaveFilmcraftProject,
}

pub fn load_clip_into_filmcraft(
    filmcraft: &mut FilmcraftApp,
    editor: &mut EditorHostState,
    clip: ClipEntry,
) -> Result<(), String> {
    open_clip_in_filmcraft_session(&mut filmcraft.session, &clip)?;
    filmcraft.sync_after_replayo_open();
    editor.status_banner = Some(format!(
        "Loaded {} ({}) with {} audio track(s)",
        clip.title,
        clip.game_name,
        clip.stems.len()
    ));
    editor.active_clip = Some(clip);
    Ok(())
}

pub fn show_editor_view(
    ui: &mut Ui,
    frame: &mut eframe::Frame,
    filmcraft: &mut FilmcraftApp,
    editor: &mut EditorHostState,
) -> Option<EditorAction> {
    let pal = palette(ui.ctx());
    let mut action = None;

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
                    action = Some(EditorAction::BackToClips);
                }

                ui.add_space(6.0);
                if let Some(clip) = &editor.active_clip {
                    ui.label(
                        RichText::new(format!("{}  •  {}", clip.game_name, clip.title))
                            .strong()
                            .color(pal.text_primary),
                    );
                    ui.add_space(6.0);
                    pill_badge(ui, "V1 GAME", pal.accent_violet);
                    for stem in &clip.stems {
                        if stem.kind == AudioStemKind::Discord && !stem.has_audio {
                            continue;
                        }
                        let color = match stem.kind {
                            AudioStemKind::Game => pal.accent_cyan,
                            AudioStemKind::Discord => pal.accent_discord,
                            AudioStemKind::Other => pal.accent_amber,
                            AudioStemKind::Microphone => pal.accent_green,
                        };
                        pill_badge(ui, stem.kind.short_badge(), color);
                    }
                } else {
                    ui.label(
                        RichText::new(
                            "FilmCraft Timeline Workspace (select a clip from Dashboard or edit freely)",
                        )
                        .color(pal.text_secondary),
                    );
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
                        action = Some(EditorAction::SaveFilmcraftProject);
                    }
                    if editor.active_clip.is_some()
                        && ui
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
                        action = Some(EditorAction::ReloadCurrentClip);
                    }
                    if let Some(msg) = &editor.status_banner {
                        ui.label(RichText::new(msg).size(11.5).color(pal.text_muted));
                    }
                });
            });
        });

    filmcraft.embedded_ui(ui, frame);
    action
}
