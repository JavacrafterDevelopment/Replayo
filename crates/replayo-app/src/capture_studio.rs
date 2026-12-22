//! Live Capture Studio: active game detection, target window override, rolling buffer gauge,
//! plain full-session recording toggle, and live 4-track audio isolation mixer.

use egui::{Button, Color32, CornerRadius, RichText, ScrollArea, Slider, Ui};
use replayo_capture::CaptureStatus;
use replayo_capture::game_detect::RunningWindow;
use replayo_core::settings::ReplayoSettings;

use crate::theme::{
    ACCENT_AMBER, ACCENT_CRIMSON, ACCENT_CYAN, ACCENT_DISCORD, ACCENT_GREEN, ACCENT_VIOLET,
    BG_CARD_ALT, BG_ELEVATED, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, card_frame,
    format_duration, meter_bar, pill_badge,
};

pub enum StudioAction {
    SaveClip,
    ToggleRecording,
    ToggleReplayBuffer(bool),
    ToggleMicMute,
    SetTargetOverride(Option<RunningWindow>),
    RefreshWindows,
    SettingsChanged,
}

#[derive(Default)]
pub struct CaptureStudioState {
    pub visible_windows: Vec<RunningWindow>,
    pub input_devices: Vec<String>,
}

pub fn show_capture_studio(
    ui: &mut Ui,
    studio: &mut CaptureStudioState,
    settings: &mut ReplayoSettings,
    status: &CaptureStatus,
) -> Option<StudioAction> {
    let mut action = None;

    ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.columns(2, |cols| {
            show_target_and_buffer_col(&mut cols[0], studio, settings, status, &mut action);
            show_audio_isolation_col(&mut cols[1], studio, settings, status, &mut action);
        });
    });

    action
}

fn show_target_and_buffer_col(
    ui: &mut Ui,
    studio: &mut CaptureStudioState,
    settings: &ReplayoSettings,
    status: &CaptureStatus,
    action: &mut Option<StudioAction>,
) {
    card_frame().show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Game Detection & Capture Target")
                    .size(15.5)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                pill_badge(
                    ui,
                    if status.encoder_backend.is_empty() {
                        "IDLE"
                    } else {
                        &status.encoder_backend
                    },
                    ACCENT_CYAN,
                );
            });
        });
        ui.add_space(8.0);

        if let Some(game) = &status.detected_game {
            ui.horizontal(|ui| {
                pill_badge(ui, "AUTO DETECTED", ACCENT_GREEN);
                ui.label(RichText::new(&game.name).strong().color(TEXT_PRIMARY));
                ui.label(
                    RichText::new(format!("({} • PID {})", game.exe_name, game.pid)).color(TEXT_MUTED),
                );
            });
        } else {
            ui.horizontal(|ui| {
                pill_badge(ui, "NO GAME", ACCENT_AMBER);
                ui.label(
                    RichText::new("Capturing active display automatically").color(TEXT_SECONDARY),
                );
            });
        }

        ui.add_space(10.0);
        ui.label(RichText::new("Manual Window / Target Override").size(12.0).color(TEXT_SECONDARY));
        ui.horizontal(|ui| {
            let current_override = status
                .target_override
                .as_ref()
                .map(|o| format!("{} ({})", o.title, o.exe_name))
                .unwrap_or_else(|| "Auto (Follow Open Game / Display)".to_owned());
            egui::ComboBox::from_id_salt("studio_target_override")
                .width(ui.available_width() - 95.0)
                .selected_text(current_override)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(
                            status.target_override.is_none(),
                            "Auto (Follow Open Game / Display)",
                        )
                        .clicked()
                    {
                        *action = Some(StudioAction::SetTargetOverride(None));
                    }
                    for win in &studio.visible_windows {
                        let is_sel =
                            status.target_override.as_ref().map(|o| o.pid) == Some(win.pid);
                        let label = format!("{} — {}", win.title, win.exe_name);
                        if ui.selectable_label(is_sel, label).clicked() {
                            *action = Some(StudioAction::SetTargetOverride(Some(win.clone())));
                        }
                    }
                });
            if ui
                .add(Button::new("Scan").fill(BG_CARD_ALT).corner_radius(CornerRadius::same(6)))
                .clicked()
            {
                *action = Some(StudioAction::RefreshWindows);
            }
        });
    });

    ui.add_space(12.0);

    card_frame().show(ui, |ui| {
        ui.label(
            RichText::new("Instant Replay Buffer & Plain Recording")
                .size(15.5)
                .strong()
                .color(TEXT_PRIMARY),
        );
        ui.add_space(8.0);

        let is_buffering = !matches!(status.mode, replayo_capture::CaptureMode::Idle);
        let target = status.target_buffer_secs.max(1) as f32;
        let fill_frac = (status.buffer_secs / target).clamp(0.0, 1.0);

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!(
                    "Rolling Buffer: {:.1}s / {}s",
                    status.buffer_secs, status.target_buffer_secs
                ))
                .color(TEXT_PRIMARY),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let toggle_lbl = if is_buffering {
                    "Pause Buffer"
                } else {
                    "Enable Buffer"
                };
                if ui
                    .add(Button::new(toggle_lbl).fill(BG_ELEVATED).corner_radius(CornerRadius::same(6)))
                    .clicked()
                {
                    *action = Some(StudioAction::ToggleReplayBuffer(!is_buffering));
                }
            });
        });
        ui.add(egui::ProgressBar::new(fill_frac).fill(ACCENT_VIOLET));

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let clip_btn = Button::new(
                RichText::new(format!(
                    "Clip Last {}s ({})",
                    settings.capture.clip_duration_secs, settings.capture.clip_hotkey
                ))
                .strong()
                .color(Color32::WHITE),
            )
            .fill(ACCENT_VIOLET)
            .corner_radius(CornerRadius::same(7));
            if ui.add(clip_btn).clicked() {
                *action = Some(StudioAction::SaveClip);
            }

            let is_rec = matches!(status.mode, replayo_capture::CaptureMode::PlainRecording);
            let rec_btn = Button::new(
                RichText::new(if is_rec {
                    format!("Stop Full Recording ({})", format_duration(status.recording_secs))
                } else {
                    format!("Start Full Recording ({})", settings.capture.record_hotkey)
                })
                .strong()
                .color(Color32::WHITE),
            )
            .fill(if is_rec { ACCENT_CRIMSON } else { ACCENT_GREEN })
            .corner_radius(CornerRadius::same(7));
            if ui.add(rec_btn).clicked() {
                *action = Some(StudioAction::ToggleRecording);
            }
        });

        ui.add_space(8.0);
        ui.label(
            RichText::new(format!(
                "Profile: {} @ {} FPS • {} Mbps • Default 30s replay or unlimited plain recording",
                settings.capture.resolution.label(),
                settings.capture.fps,
                settings.capture.video_bitrate_mbps
            ))
            .size(11.5)
            .color(TEXT_MUTED),
        );
        if let Some(err) = &status.last_error {
            ui.add_space(6.0);
            ui.label(RichText::new(format!("Capture note: {err}")).size(11.5).color(ACCENT_AMBER));
        }
    });
}

fn show_audio_isolation_col(
    ui: &mut Ui,
    studio: &mut CaptureStudioState,
    settings: &mut ReplayoSettings,
    status: &CaptureStatus,
    action: &mut Option<StudioAction>,
) {
    card_frame().show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Separated Multi-Track Audio (FilmCraft A1-A4)")
                    .size(15.5)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                pill_badge(ui, "WASAPI ISOLATED", ACCENT_GREEN);
            });
        });
        ui.label(
            RichText::new("Every clip stores isolated WAV stems alongside your MP4 so you can adjust or mute Game, Discord, Music, and Mic independently inside FilmCraft.")
                .size(11.5)
                .color(TEXT_SECONDARY),
        );
        ui.add_space(10.0);

        let mut changed = false;

        changed |= draw_stem_row(
            ui,
            "A1  Game Audio",
            if status.detected_game.is_some() {
                "Isolated to open game PID tree"
            } else {
                "Standby until a game is detected or locked"
            },
            ACCENT_CYAN,
            status.audio_meters[0],
            &mut settings.audio.separate_game_audio,
            &mut settings.audio.game_gain_db,
        );

        let discord_sub = if let Some(dpid) = status.discord_pid {
            format!("Discord voice isolated (PID {dpid})")
        } else {
            "Waiting for Discord.exe process tree".to_owned()
        };
        changed |= draw_stem_row(
            ui,
            "A2  Discord / Voice Chat",
            &discord_sub,
            ACCENT_DISCORD,
            status.audio_meters[1],
            &mut settings.audio.separate_discord_audio,
            &mut settings.audio.discord_gain_db,
        );

        changed |= draw_stem_row(
            ui,
            "A3  Other System Audio",
            "Browser, Spotify, & desktop audio excluding Game & Discord",
            ACCENT_AMBER,
            status.audio_meters[2],
            &mut settings.audio.separate_other_audio,
            &mut settings.audio.other_gain_db,
        );

        changed |= draw_stem_row(
            ui,
            "A4  Microphone",
            if status.mic_muted {
                "MUTED (hotkey active)"
            } else {
                "Dedicated voiceover stem"
            },
            ACCENT_GREEN,
            status.audio_meters[3],
            &mut settings.audio.capture_microphone,
            &mut settings.audio.mic_gain_db,
        );

        ui.horizontal(|ui| {
            let mute_lbl = if status.mic_muted { "Unmute Mic" } else { "Mute Mic" };
            if ui
                .add(
                    Button::new(mute_lbl)
                        .fill(if status.mic_muted {
                            ACCENT_CRIMSON
                        } else {
                            BG_ELEVATED
                        })
                        .corner_radius(CornerRadius::same(6)),
                )
                .clicked()
            {
                *action = Some(StudioAction::ToggleMicMute);
            }
            let current_mic = settings
                .audio
                .mic_device
                .as_deref()
                .unwrap_or("System Default Microphone");
            egui::ComboBox::from_id_salt("studio_mic_picker")
                .width(ui.available_width())
                .selected_text(current_mic)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(
                            settings.audio.mic_device.is_none(),
                            "System Default Microphone",
                        )
                        .clicked()
                    {
                        settings.audio.mic_device = None;
                        changed = true;
                    }
                    for dev in &studio.input_devices {
                        let is_sel = settings.audio.mic_device.as_deref() == Some(dev.as_str());
                        if ui.selectable_label(is_sel, dev).clicked() {
                            settings.audio.mic_device = Some(dev.clone());
                            changed = true;
                        }
                    }
                });
        });

        if changed {
            *action = Some(StudioAction::SettingsChanged);
        }
    });
}

fn draw_stem_row(
    ui: &mut Ui,
    title: &str,
    subtitle: &str,
    accent: Color32,
    meter: f32,
    enabled: &mut bool,
    gain_db: &mut f32,
) -> bool {
    let mut changed = false;
    egui::Frame::new()
        .fill(BG_CARD_ALT)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.checkbox(enabled, "").changed() {
                    changed = true;
                }
                ui.vertical(|ui| {
                    ui.label(RichText::new(title).strong().color(TEXT_PRIMARY));
                    ui.label(RichText::new(subtitle).size(11.0).color(TEXT_MUTED));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            Slider::new(gain_db, -36.0..=12.0)
                                .fixed_decimals(1)
                                .suffix(" dB"),
                        )
                        .changed()
                    {
                        changed = true;
                    }
                    meter_bar(ui, meter, accent, 110.0);
                });
            });
        });
    ui.add_space(6.0);
    changed
}
