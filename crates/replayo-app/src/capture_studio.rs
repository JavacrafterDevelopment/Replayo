//! Live Capture Studio: anti-cheat-safe game detection, target window override, rolling buffer
//! gauge, plain full-session recording toggle, and live multi-track audio mixer that only lists
//! external apps (such as open games or Discord) when they are actually running on your PC.

use egui::{Button, Color32, CornerRadius, RichText, ScrollArea, Slider, Stroke, Ui};
use replayo_capture::{CaptureMode, CaptureStatus};
use replayo_capture::game_detect::RunningWindow;
use replayo_core::settings::ReplayoSettings;

use crate::theme::{card_frame, format_duration, meter_bar, palette, pill_badge};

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

    ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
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
    let pal = palette(ui.ctx());

    card_frame(ui.ctx()).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Game Detection & Capture Target")
                    .size(15.5)
                    .strong()
                    .color(pal.text_primary),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                pill_badge(
                    ui,
                    if status.encoder_backend.is_empty() {
                        "IDLE"
                    } else {
                        &status.encoder_backend
                    },
                    pal.accent_cyan,
                );
                pill_badge(ui, "ANTI-CHEAT SAFE", pal.accent_green);
            });
        });
        ui.add_space(4.0);
        ui.label(
            RichText::new("Uses pure OS display capture (DXGI), WASAPI audio, and Windows Raw Input and RegisterHotKey for hotkeys — zero DLL injection, zero hooks, and zero OpenProcess on games (safe with BattlEye, EA Anticheat, EAC & Vanguard).")
                .size(11.0)
                .color(pal.text_muted),
        );
        ui.add_space(8.0);

        if let Some(game) = &status.detected_game {
            ui.horizontal(|ui| {
                pill_badge(ui, "OPEN GAME", pal.accent_green);
                ui.label(RichText::new(&game.name).strong().color(pal.text_primary));
                ui.label(
                    RichText::new(format!("({} • PID {})", game.exe_name, game.pid))
                        .color(pal.text_muted),
                );
            });
        } else {
            ui.horizontal(|ui| {
                pill_badge(ui, "DESKTOP", pal.accent_amber);
                ui.label(
                    RichText::new("No game currently open — capturing active display")
                        .color(pal.text_secondary),
                );
            });
        }

        ui.add_space(10.0);
        ui.label(
            RichText::new("Manual Window / Target Override (open windows)")
                .size(12.0)
                .color(pal.text_secondary),
        );
        ui.horizontal(|ui| {
            let current_override = status
                .target_override
                .as_ref()
                .map(|o| format!("{} ({})", o.title, o.exe_name))
                .unwrap_or_else(|| "Auto (Follow Open Game / Display)".to_owned());
            egui::ComboBox::from_id_salt("studio_target_override")
                .width((ui.available_width() - 95.0).max(120.0))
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
                .add(
                    Button::new(RichText::new("Scan").color(pal.text_primary))
                        .fill(pal.bg_card_alt)
                        .stroke(Stroke::new(1.0, pal.border_subtle))
                        .corner_radius(CornerRadius::same(6)),
                )
                .clicked()
            {
                *action = Some(StudioAction::RefreshWindows);
            }
        });
    });

    ui.add_space(12.0);

    card_frame(ui.ctx()).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Instant Replay Buffer & Plain Recording")
                    .size(15.5)
                    .strong()
                    .color(pal.text_primary),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (state, color) = match status.mode {
                    CaptureMode::PlainRecording => ("RECORDING", pal.accent_crimson),
                    CaptureMode::ReplayBuffering => ("BUFFERING", pal.accent_green),
                    CaptureMode::Idle => ("PAUSED", pal.accent_amber),
                };
                pill_badge(ui, state, color);
            });
        });
        ui.add_space(8.0);

        let is_buffering = !matches!(status.mode, CaptureMode::Idle);
        let target = status.target_buffer_secs.max(1) as f32;
        let fill_frac = (status.buffer_secs / target).clamp(0.0, 1.0);

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!(
                    "Rolling Buffer: {:.1}s / {}s",
                    status.buffer_secs, status.target_buffer_secs
                ))
                .color(pal.text_primary),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let toggle_lbl = if is_buffering {
                    "Pause Buffer"
                } else {
                    "Enable Buffer"
                };
                if ui
                    .add(
                        Button::new(RichText::new(toggle_lbl).color(pal.text_primary))
                            .fill(pal.bg_elevated)
                            .stroke(Stroke::new(1.0, pal.border_subtle))
                            .corner_radius(CornerRadius::same(6)),
                    )
                    .clicked()
                {
                    *action = Some(StudioAction::ToggleReplayBuffer(!is_buffering));
                }
            });
        });
        ui.add(egui::ProgressBar::new(fill_frac).fill(pal.accent_text));

        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            let clip_btn = Button::new(
                RichText::new(format!(
                    "Clip Last {}s ({})",
                    settings.capture.clip_duration_secs, settings.capture.clip_hotkey
                ))
                .strong()
                .color(Color32::WHITE),
            )
            .fill(pal.accent)
            .corner_radius(CornerRadius::same(7));
            if ui.add(clip_btn).clicked() {
                *action = Some(StudioAction::SaveClip);
            }

            let is_rec = matches!(status.mode, CaptureMode::PlainRecording);
            let rec_btn = Button::new(
                RichText::new(if is_rec {
                    format!(
                        "Stop Full Recording ({})",
                        format_duration(status.recording_secs)
                    )
                } else {
                    format!("Start Full Recording ({})", settings.capture.record_hotkey)
                })
                .strong()
                .color(Color32::WHITE),
            )
            .fill(if is_rec {
                pal.accent_crimson
            } else {
                pal.accent_green
            })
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
            .color(pal.text_muted),
        );
        if let Some(err) = &status.last_error {
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!("Capture note: {err}"))
                    .size(11.5)
                    .color(pal.accent_amber),
            );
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
    let pal = palette(ui.ctx());

    card_frame(ui.ctx()).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Active Audio Tracks")
                    .size(15.5)
                    .strong()
                    .color(pal.text_primary),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                pill_badge(ui, "WASAPI ISOLATED", pal.accent_green);
            });
        });
        ui.label(
            RichText::new("Only currently open apps appear below. Each active source is saved as an isolated WAV stem for the Video Editor.")
                .size(11.5)
                .color(pal.text_secondary),
        );
        ui.add_space(10.0);

        let mut changed = false;

        // Only list Game Audio when a game or target window is actually open.
        if let Some(game) = &status.detected_game {
            let title = format!("A1 - Game Audio ({})", game.name);
            let sub = format!("Isolated to {} (PID {})", game.exe_name, game.pid);
            changed |= draw_stem_row(
                ui,
                &title,
                &sub,
                pal.accent_cyan,
                status.audio_meters[0],
                &mut settings.audio.separate_game_audio,
                &mut settings.audio.game_gain_db,
            );
        } else if let Some(ov) = &status.target_override {
            let label = if ov.title.trim().is_empty() {
                ov.exe_name.as_str()
            } else {
                ov.title.as_str()
            };
            let title = format!("A1 - Game Audio ({label})");
            let sub = format!("Locked window audio ({} • PID {})", ov.exe_name, ov.pid);
            changed |= draw_stem_row(
                ui,
                &title,
                &sub,
                pal.accent_cyan,
                status.audio_meters[0],
                &mut settings.audio.separate_game_audio,
                &mut settings.audio.game_gain_db,
            );
        }

        // Only list Discord / voice chat when a voice app is ACTUALLY OPEN on the computer.
        if let Some(voice_app) = status.open_voice_apps.first() {
            let title = format!("A2 - Voice Chat ({})", voice_app.name);
            let sub = format!(
                "Detected open ({} • PID {}) — kept on a track of its own",
                voice_app.exe_name, voice_app.pid
            );
            changed |= draw_stem_row(
                ui,
                &title,
                &sub,
                pal.accent_discord,
                status.audio_meters[1],
                &mut settings.audio.separate_discord_audio,
                &mut settings.audio.discord_gain_db,
            );
        }

        let other_sub = match (
            status.detected_game.is_some() || status.target_override.is_some(),
            !status.open_voice_apps.is_empty(),
        ) {
            (true, true) => "Desktop & browser audio excluding active game and voice chat",
            (true, false) => "Desktop & browser audio excluding active game",
            (false, true) => "Desktop & browser audio excluding open voice chat",
            (false, false) => "Desktop, browser, and system audio",
        };
        changed |= draw_stem_row(
            ui,
            "A3 - Other Sounds",
            other_sub,
            pal.accent_amber,
            status.audio_meters[2],
            &mut settings.audio.separate_other_audio,
            &mut settings.audio.other_gain_db,
        );

        changed |= draw_stem_row(
            ui,
            "A4 - Mic Input",
            if status.mic_muted {
                "MUTED (hotkey active)"
            } else {
                "Dedicated voiceover stem"
            },
            pal.accent_green,
            status.audio_meters[3],
            &mut settings.audio.capture_microphone,
            &mut settings.audio.mic_gain_db,
        );

        if status.detected_game.is_none()
            && status.target_override.is_none()
            && status.open_voice_apps.is_empty()
        {
            ui.label(
                RichText::new(
                    "Open a game or voice app (e.g. Discord) and its isolated track will appear here automatically.",
                )
                .size(11.0)
                .italics()
                .color(pal.text_muted),
            );
            ui.add_space(6.0);
        }

        ui.horizontal(|ui| {
            let mute_lbl = if status.mic_muted {
                "Unmute Mic"
            } else {
                "Mute Mic"
            };
            let mute_text_col = if status.mic_muted {
                Color32::WHITE
            } else {
                pal.text_primary
            };
            if ui
                .add(
                    Button::new(RichText::new(mute_lbl).color(mute_text_col))
                        .fill(if status.mic_muted {
                            pal.accent_crimson
                        } else {
                            pal.bg_elevated
                        })
                        .stroke(Stroke::new(1.0, pal.border_subtle))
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
    let pal = palette(ui.ctx());
    let mut changed = false;
    egui::Frame::new()
        .fill(pal.bg_card_alt)
        .stroke(Stroke::new(1.0, pal.border_subtle))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.checkbox(enabled, "").changed() {
                    changed = true;
                }
                ui.vertical(|ui| {
                    ui.label(RichText::new(title).strong().color(pal.text_primary));
                    ui.label(RichText::new(subtitle).size(11.0).color(pal.text_muted));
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
