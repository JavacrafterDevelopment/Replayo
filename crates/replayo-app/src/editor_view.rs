//! Cohesive embedded FilmCraft multi-track timeline editor panel inside Replayo.

use egui::{Button, CornerRadius, Frame, Margin, RichText, Stroke, Ui};
use filmcraft_ui_egui::FilmcraftApp;
use replayo_core::bundle::open_clip_in_filmcraft_session;
use replayo_core::library::ClipEntry;

use crate::theme::{
    ACCENT_AMBER, ACCENT_CYAN, ACCENT_DISCORD, ACCENT_GREEN, ACCENT_VIOLET, BG_CARD, BG_ELEVATED,
    BG_SIDEBAR, BORDER_SUBTLE, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, pill_badge,
};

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
        "Loaded {} ({}) with separated tracks V1 + A1..A4",
        clip.title, clip.game_name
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
    let mut action = None;

    Frame::new()
        .fill(BG_SIDEBAR)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .inner_margin(Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let back_btn = Button::new(RichText::new("<- Clips Library").strong().color(TEXT_PRIMARY))
                    .fill(BG_ELEVATED)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(6));
                if ui.add(back_btn).clicked() {
                    action = Some(EditorAction::BackToClips);
                }

                ui.add_space(6.0);
                if let Some(clip) = &editor.active_clip {
                    ui.label(
                        RichText::new(format!("{}  •  {}", clip.game_name, clip.title))
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.add_space(6.0);
                    pill_badge(ui, "V1 GAME", ACCENT_VIOLET);
                    for stem in &clip.stems {
                        let color = match stem.kind {
                            replayo_core::library::AudioStemKind::Game => ACCENT_CYAN,
                            replayo_core::library::AudioStemKind::Discord => ACCENT_DISCORD,
                            replayo_core::library::AudioStemKind::Other => ACCENT_AMBER,
                            replayo_core::library::AudioStemKind::Microphone => ACCENT_GREEN,
                        };
                        pill_badge(ui, stem.kind.short_badge(), color);
                    }
                } else {
                    ui.label(
                        RichText::new("FilmCraft Timeline Workspace (select a clip from Dashboard or edit freely)")
                            .color(TEXT_SECONDARY),
                    );
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            Button::new(RichText::new("Save Project").color(TEXT_PRIMARY))
                                .fill(BG_CARD)
                                .corner_radius(CornerRadius::same(6)),
                        )
                        .clicked()
                    {
                        action = Some(EditorAction::SaveFilmcraftProject);
                    }
                    if editor.active_clip.is_some()
                        && ui
                            .add(
                                Button::new(RichText::new("Reload Stems").color(TEXT_SECONDARY))
                                    .fill(BG_CARD)
                                    .corner_radius(CornerRadius::same(6)),
                            )
                            .clicked()
                    {
                        action = Some(EditorAction::ReloadCurrentClip);
                    }
                    if let Some(msg) = &editor.status_banner {
                        ui.label(RichText::new(msg).size(11.5).color(TEXT_MUTED));
                    }
                });
            });
        });

    filmcraft.embedded_ui(ui, frame);
    action
}
