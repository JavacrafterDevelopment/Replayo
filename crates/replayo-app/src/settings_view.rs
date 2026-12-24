//! Replayo Settings view: Appearance (Follow System / Light / Dark), video capture quality,
//! anti-cheat-safe hotkeys, open voice-app audio separation, custom game rules, clip storage,
//! self-updater controls, and MSI uninstaller launcher.

use egui::{Button, Color32, CornerRadius, RichText, ScrollArea, Slider, Stroke, Ui};
use replayo_capture::CaptureStatus;
use replayo_core::settings::{
    CustomGameRule, ReplayoSettings, ResolutionPreset, ThemePreference, default_clips_dir,
    is_msi_install, is_portable_install, uninstaller_exe_path,
};
use replayo_updater::UpdateState;

use crate::theme::{card_frame, palette, pill_badge};

pub enum SettingsAction {
    Changed,
    BrowseClipsFolder,
    OpenClipsFolder,
    ResetClipsFolder,
    CheckForUpdates,
    InstallAvailableUpdate,
    LaunchUninstaller,
}

#[derive(Default)]
pub struct SettingsViewState {
    pub new_discord_proc: String,
    pub new_rule_exe: String,
    pub new_rule_name: String,
    pub show_token: bool,
}

pub fn show_settings_view(
    ui: &mut Ui,
    view: &mut SettingsViewState,
    settings: &mut ReplayoSettings,
    status: &CaptureStatus,
    input_devices: &[String],
    update_state: &UpdateState,
    current_version: &str,
) -> Option<SettingsAction> {
    let mut action = None;
    let mut dirty = false;

    ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            dirty |= show_appearance_card(ui, settings);
            ui.add_space(12.0);
            dirty |= show_video_capture_card(ui, settings);
            ui.add_space(12.0);
            dirty |= show_hotkeys_card(ui, settings);
            ui.add_space(12.0);
            dirty |= show_audio_rules_card(ui, view, settings, status, input_devices);
            ui.add_space(12.0);
            dirty |= show_custom_games_card(ui, view, settings);
            ui.add_space(12.0);
            dirty |= show_editor_card(ui, settings);
            ui.add_space(12.0);
            show_storage_card(ui, settings, &mut action);
            ui.add_space(12.0);
            dirty |=
                show_updates_card(ui, view, settings, update_state, current_version, &mut action);
            ui.add_space(20.0);
        });

    if dirty && action.is_none() {
        action = Some(SettingsAction::Changed);
    }
    action
}

fn show_appearance_card(ui: &mut Ui, settings: &mut ReplayoSettings) -> bool {
    let pal = palette(ui.ctx());
    let mut dirty = false;

    card_frame(ui.ctx()).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Appearance & Theme")
                    .size(15.5)
                    .strong()
                    .color(pal.text_primary),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let active_lbl = if ui.ctx().theme() == egui::Theme::Dark {
                    "ACTIVE: DARK"
                } else {
                    "ACTIVE: LIGHT"
                };
                pill_badge(ui, active_lbl, pal.accent_violet);
            });
        });
        ui.label(
            RichText::new("Follow System automatically matches your Windows Light or Dark theme in real time.")
                .size(11.5)
                .color(pal.text_muted),
        );
        ui.add_space(8.0);

        ui.horizontal(|ui| {
            ui.label(RichText::new("Theme Mode:").color(pal.text_secondary));
            for pref in ThemePreference::ALL {
                let selected = settings.theme == pref;
                let btn = Button::new(
                    RichText::new(pref.label())
                        .strong()
                        .color(if selected {
                            Color32::WHITE
                        } else {
                            pal.text_primary
                        }),
                )
                .fill(if selected {
                    pal.accent_violet
                } else {
                    pal.bg_card_alt
                })
                .stroke(Stroke::new(
                    1.0,
                    if selected {
                        pal.accent_violet
                    } else {
                        pal.border_subtle
                    },
                ))
                .corner_radius(CornerRadius::same(7));
                if ui.add(btn).clicked() && !selected {
                    settings.theme = pref;
                    dirty = true;
                }
            }
        });
    });

    dirty
}

fn show_video_capture_card(ui: &mut Ui, settings: &mut ReplayoSettings) -> bool {
    let pal = palette(ui.ctx());
    let mut dirty = false;
    card_frame(ui.ctx()).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Screen Capture & Replay Buffer")
                    .size(15.5)
                    .strong()
                    .color(pal.text_primary),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                pill_badge(ui, "ANTI-CHEAT SAFE", pal.accent_green);
                pill_badge(ui, "DEFAULT 30S REPLAY", pal.accent_violet);
            });
        });
        ui.add_space(8.0);

        egui::Grid::new("settings_video_grid")
            .num_columns(2)
            .spacing([18.0, 10.0])
            .show(ui, |ui| {
                ui.label(RichText::new("Capture Resolution").color(pal.text_secondary));
                egui::ComboBox::from_id_salt("settings_res_preset")
                    .selected_text(settings.capture.resolution.label())
                    .show_ui(ui, |ui| {
                        for preset in ResolutionPreset::ALL {
                            if ui
                                .selectable_value(
                                    &mut settings.capture.resolution,
                                    preset,
                                    preset.label(),
                                )
                                .changed()
                            {
                                dirty = true;
                            }
                        }
                    });
                ui.end_row();

                ui.label(RichText::new("Frame Rate").color(pal.text_secondary));
                ui.horizontal(|ui| {
                    for fps in [30u32, 60, 120] {
                        if ui
                            .selectable_value(&mut settings.capture.fps, fps, format!("{fps} FPS"))
                            .changed()
                        {
                            dirty = true;
                        }
                    }
                });
                ui.end_row();

                ui.label(RichText::new("Video Bitrate").color(pal.text_secondary));
                if ui
                    .add(
                        Slider::new(&mut settings.capture.video_bitrate_mbps, 4..=80)
                            .suffix(" Mbps"),
                    )
                    .changed()
                {
                    dirty = true;
                }
                ui.end_row();

                ui.label(RichText::new("Instant Replay Clip Length").color(pal.text_secondary));
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            Slider::new(&mut settings.capture.clip_duration_secs, 10..=180)
                                .suffix(" sec"),
                        )
                        .changed()
                    {
                        dirty = true;
                    }
                    if ui.button("Reset 30s Default").clicked() {
                        settings.capture.clip_duration_secs = 30;
                        dirty = true;
                    }
                });
                ui.end_row();

                ui.label(RichText::new("Capture Behavior").color(pal.text_secondary));
                ui.vertical(|ui| {
                    if ui
                        .checkbox(
                            &mut settings.capture.auto_start_replay_buffer,
                            "Start rolling replay buffer automatically on launch",
                        )
                        .changed()
                    {
                        dirty = true;
                    }
                    if ui
                        .checkbox(
                            &mut settings.capture.only_buffer_when_game_open,
                            "Only capture rolling replay while a game is detected",
                        )
                        .changed()
                    {
                        dirty = true;
                    }
                    if ui
                        .checkbox(
                            &mut settings.capture.open_editor_after_clip,
                            "Open FilmCraft Editor immediately after saving a clip",
                        )
                        .changed()
                    {
                        dirty = true;
                    }
                });
                ui.end_row();
            });
    });
    dirty
}

fn show_hotkeys_card(ui: &mut Ui, settings: &mut ReplayoSettings) -> bool {
    let pal = palette(ui.ctx());
    let mut dirty = false;
    card_frame(ui.ctx()).show(ui, |ui| {
        ui.label(
            RichText::new("Global Hotkeys (RegisterHotKey — Anti-Cheat Safe)")
                .size(15.5)
                .strong()
                .color(pal.text_primary),
        );
        ui.label(
            RichText::new("Examples: F8, F9, Alt+F10, Ctrl+Shift+S — uses official Windows RegisterHotKey with zero keyboard hooks or polling.")
                .size(11.5)
                .color(pal.text_muted),
        );
        ui.add_space(8.0);

        egui::Grid::new("settings_hotkeys_grid")
            .num_columns(3)
            .spacing([16.0, 10.0])
            .show(ui, |ui| {
                ui.label(RichText::new("Save Instant Replay Clip").color(pal.text_secondary));
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut settings.capture.clip_hotkey)
                            .desired_width(140.0),
                    )
                    .changed()
                {
                    dirty = true;
                }
                hotkey_quick_picker(
                    ui,
                    "hk_clip_presets",
                    &mut settings.capture.clip_hotkey,
                    &mut dirty,
                );
                ui.end_row();

                ui.label(RichText::new("Start / Stop Full Recording").color(pal.text_secondary));
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut settings.capture.record_hotkey)
                            .desired_width(140.0),
                    )
                    .changed()
                {
                    dirty = true;
                }
                hotkey_quick_picker(
                    ui,
                    "hk_rec_presets",
                    &mut settings.capture.record_hotkey,
                    &mut dirty,
                );
                ui.end_row();

                ui.label(RichText::new("Toggle Microphone Mute").color(pal.text_secondary));
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut settings.capture.mic_mute_hotkey)
                            .desired_width(140.0),
                    )
                    .changed()
                {
                    dirty = true;
                }
                hotkey_quick_picker(
                    ui,
                    "hk_mic_presets",
                    &mut settings.capture.mic_mute_hotkey,
                    &mut dirty,
                );
                ui.end_row();
            });
    });
    dirty
}

fn hotkey_quick_picker(ui: &mut Ui, id: &str, target: &mut String, dirty: &mut bool) {
    egui::ComboBox::from_id_salt(id)
        .selected_text("Presets")
        .show_ui(ui, |ui| {
            for preset in [
                "F6",
                "F7",
                "F8",
                "F9",
                "F10",
                "F11",
                "F12",
                "Alt+F9",
                "Alt+F10",
                "Ctrl+Shift+S",
                "Ctrl+Shift+R",
            ] {
                if ui
                    .selectable_label(target.eq_ignore_ascii_case(preset), preset)
                    .clicked()
                {
                    *target = preset.to_owned();
                    *dirty = true;
                }
            }
        });
}

fn show_audio_rules_card(
    ui: &mut Ui,
    view: &mut SettingsViewState,
    settings: &mut ReplayoSettings,
    status: &CaptureStatus,
    input_devices: &[String],
) -> bool {
    let pal = palette(ui.ctx());
    let mut dirty = false;
    card_frame(ui.ctx()).show(ui, |ui| {
        ui.label(
            RichText::new("Audio Track Separation & Devices")
                .size(15.5)
                .strong()
                .color(pal.text_primary),
        );
        ui.add_space(6.0);

        ui.horizontal(|ui| {
            ui.label(RichText::new("Microphone Input Device:").color(pal.text_secondary));
            let label = settings
                .audio
                .mic_device
                .as_deref()
                .unwrap_or("System Default Microphone");
            egui::ComboBox::from_id_salt("settings_mic_device")
                .selected_text(label)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(
                            settings.audio.mic_device.is_none(),
                            "System Default Microphone",
                        )
                        .clicked()
                    {
                        settings.audio.mic_device = None;
                        dirty = true;
                    }
                    for dev in input_devices {
                        let sel = settings.audio.mic_device.as_deref() == Some(dev.as_str());
                        if ui.selectable_label(sel, dev).clicked() {
                            settings.audio.mic_device = Some(dev.clone());
                            dirty = true;
                        }
                    }
                });
        });

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            if ui
                .checkbox(
                    &mut settings.audio.separate_game_audio,
                    "Separate Open Game Audio (A1)",
                )
                .changed()
            {
                dirty = true;
            }
            if ui
                .checkbox(
                    &mut settings.audio.separate_discord_audio,
                    "Separate Open Voice Chat Audio (A2)",
                )
                .changed()
            {
                dirty = true;
            }
            if ui
                .checkbox(
                    &mut settings.audio.separate_other_audio,
                    "Separate System Audio (A3)",
                )
                .changed()
            {
                dirty = true;
            }
            if ui
                .checkbox(
                    &mut settings.audio.capture_microphone,
                    "Record Microphone Track (A4)",
                )
                .changed()
            {
                dirty = true;
            }
        });

        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Open Voice Apps Detected Now:")
                    .size(12.0)
                    .color(pal.text_secondary),
            );
            if status.open_voice_apps.is_empty() {
                ui.label(
                    RichText::new("None currently open")
                        .size(12.0)
                        .italics()
                        .color(pal.text_muted),
                );
            } else {
                for app in &status.open_voice_apps {
                    pill_badge(ui, &format!("{} (PID {})", app.name, app.pid), pal.accent_discord);
                }
            }
        });

        ui.add_space(4.0);
        egui::CollapsingHeader::new(
            RichText::new("Configure tracked voice app process names")
                .size(12.0)
                .color(pal.text_muted),
        )
        .id_salt("settings_voice_proc_rules")
        .show(ui, |ui| {
            let mut remove_idx = None;
            ui.horizontal_wrapped(|ui| {
                for (idx, proc_name) in settings.audio.discord_processes.iter().enumerate() {
                    egui::Frame::new()
                        .fill(pal.bg_card_alt)
                        .stroke(Stroke::new(1.0, pal.border_subtle))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(proc_name)
                                        .size(12.0)
                                        .color(pal.text_primary),
                                );
                                if ui.small_button("x").clicked() {
                                    remove_idx = Some(idx);
                                }
                            });
                        });
                }
            });
            if let Some(i) = remove_idx {
                settings.audio.discord_processes.remove(i);
                dirty = true;
            }

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut view.new_discord_proc)
                        .desired_width(190.0)
                        .hint_text("e.g. Mumble.exe"),
                );
                if ui.button("Add Voice App").clicked() {
                    let trimmed = view.new_discord_proc.trim();
                    if !trimmed.is_empty()
                        && !settings
                            .audio
                            .discord_processes
                            .iter()
                            .any(|n| n.eq_ignore_ascii_case(trimmed))
                    {
                        settings.audio.discord_processes.push(trimmed.to_owned());
                        view.new_discord_proc.clear();
                        dirty = true;
                    }
                }
            });
        });
    });
    dirty
}

fn show_custom_games_card(
    ui: &mut Ui,
    view: &mut SettingsViewState,
    settings: &mut ReplayoSettings,
) -> bool {
    let pal = palette(ui.ctx());
    let mut dirty = false;
    card_frame(ui.ctx()).show(ui, |ui| {
        ui.label(
            RichText::new("Custom Game Detection Rules")
                .size(15.5)
                .strong()
                .color(pal.text_primary),
        );
        ui.label(
            RichText::new("Built-in catalog recognizes popular competitive & AAA games (including Rainbow Six Siege and Battlefield) automatically without calling OpenProcess.")
                .size(11.5)
                .color(pal.text_muted),
        );
        ui.add_space(6.0);

        let mut remove_idx = None;
        for (idx, rule) in settings.custom_games.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(&rule.exe_name)
                        .monospace()
                        .color(pal.accent_cyan),
                );
                ui.label("->");
                ui.label(RichText::new(&rule.name).strong().color(pal.text_primary));
                if ui.small_button("Remove").clicked() {
                    remove_idx = Some(idx);
                }
            });
        }
        if let Some(i) = remove_idx {
            settings.custom_games.remove(i);
            dirty = true;
        }

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut view.new_rule_exe)
                    .desired_width(170.0)
                    .hint_text("Process e.g. MyGame.exe"),
            );
            ui.add(
                egui::TextEdit::singleline(&mut view.new_rule_name)
                    .desired_width(190.0)
                    .hint_text("Display Title e.g. My Game"),
            );
            if ui.button("Add Rule").clicked() {
                let exe = view.new_rule_exe.trim();
                let name = view.new_rule_name.trim();
                if !exe.is_empty() && !name.is_empty() {
                    settings.custom_games.push(CustomGameRule {
                        name: name.to_owned(),
                        exe_name: exe.to_owned(),
                        ignore: false,
                    });
                    view.new_rule_exe.clear();
                    view.new_rule_name.clear();
                    dirty = true;
                }
            }
        });
    });
    dirty
}

fn show_editor_card(ui: &mut Ui, settings: &mut ReplayoSettings) -> bool {
    let pal = palette(ui.ctx());
    card_frame(ui.ctx())
        .show(ui, |ui| {
            ui.label(
                RichText::new("FilmCraft Editor")
                    .size(15.5)
                    .strong()
                    .color(pal.text_primary),
            );
            ui.label(
                RichText::new("Turn this off if opening the editor closes Replayo. Takes effect the next time Replayo starts.")
                    .size(11.5)
                    .color(pal.text_muted),
            );
            ui.add_space(6.0);
            ui.checkbox(
                &mut settings.editor_graphics,
                "Use the graphics card for preview and export",
            )
            .changed()
        })
        .inner
}

fn show_storage_card(
    ui: &mut Ui,
    settings: &ReplayoSettings,
    action: &mut Option<SettingsAction>,
) {
    let pal = palette(ui.ctx());
    card_frame(ui.ctx()).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Projects, Clips & Recordings Folder")
                    .size(15.5)
                    .strong()
                    .color(pal.text_primary),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let badge = if is_msi_install() {
                    "MSI DEFAULT: DOCUMENTS\\REPLAYO"
                } else {
                    "PORTABLE STORAGE"
                };
                pill_badge(ui, badge, pal.accent_cyan);
            });
        });
        ui.label(
            RichText::new("Clips, full recordings, separated audio stems, and FilmCraft .fcproj projects are saved here.")
                .size(11.5)
                .color(pal.text_muted),
        );
        ui.add_space(6.0);
        let root = settings.clips_root();
        let def = default_clips_dir();
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(root.to_string_lossy())
                    .monospace()
                    .color(pal.text_primary),
            );
            if ui
                .add(
                    Button::new(RichText::new("Change Location...").color(pal.text_primary))
                        .fill(pal.bg_elevated)
                        .stroke(Stroke::new(1.0, pal.border_subtle))
                        .corner_radius(CornerRadius::same(6)),
                )
                .clicked()
            {
                *action = Some(SettingsAction::BrowseClipsFolder);
            }
            if ui
                .add(
                    Button::new(RichText::new("Open Folder").color(pal.text_primary))
                        .fill(pal.bg_card_alt)
                        .stroke(Stroke::new(1.0, pal.border_subtle))
                        .corner_radius(CornerRadius::same(6)),
                )
                .clicked()
            {
                *action = Some(SettingsAction::OpenClipsFolder);
            }
            if root != def && ui.button("Reset Default").clicked() {
                *action = Some(SettingsAction::ResetClipsFolder);
            }
        });
    });
}

fn show_updates_card(
    ui: &mut Ui,
    view: &mut SettingsViewState,
    settings: &mut ReplayoSettings,
    update_state: &UpdateState,
    current_version: &str,
    action: &mut Option<SettingsAction>,
) -> bool {
    let pal = palette(ui.ctx());
    let mut dirty = false;
    card_frame(ui.ctx()).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Instant Self-Updater & Release Info")
                    .size(15.5)
                    .strong()
                    .color(pal.text_primary),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mode_label = if is_portable_install() {
                    "PORTABLE ZIP (LAUNCHER COMPATIBLE)"
                } else {
                    "WINDOWS MSI INSTALL"
                };
                pill_badge(ui, mode_label, pal.accent_green);
                pill_badge(ui, &format!("v{current_version}"), pal.accent_violet);
            });
        });
        ui.add_space(8.0);

        ui.horizontal(|ui| {
            ui.label(RichText::new("Update Channel:").color(pal.text_secondary));
            let ch_label = if settings.updates.prereleases {
                "beta"
            } else {
                "stable"
            };
            egui::ComboBox::from_id_salt("settings_upd_channel")
                .selected_text(ch_label)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(!settings.updates.prereleases, "stable")
                        .clicked()
                    {
                        settings.updates.prereleases = false;
                        dirty = true;
                    }
                    if ui
                        .selectable_label(settings.updates.prereleases, "beta")
                        .clicked()
                    {
                        settings.updates.prereleases = true;
                        dirty = true;
                    }
                });
            if ui
                .checkbox(
                    &mut settings.updates.auto_update,
                    "Auto-check and install updates on launch",
                )
                .changed()
            {
                dirty = true;
            }
        });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("GitHub Token (optional for private repos):")
                    .size(12.0)
                    .color(pal.text_muted),
            );
            let tok_buf = settings
                .updates
                .github_token
                .get_or_insert_with(String::new);
            let te = egui::TextEdit::singleline(tok_buf)
                .password(!view.show_token)
                .desired_width(220.0)
                .hint_text("ghp_... (optional)");
            if ui.add(te).changed() {
                dirty = true;
            }
            if ui
                .small_button(if view.show_token { "Hide" } else { "Show" })
                .clicked()
            {
                view.show_token = !view.show_token;
            }
        });
        if settings
            .updates
            .github_token
            .as_deref()
            .is_some_and(|t| t.trim().is_empty())
        {
            settings.updates.github_token = None;
        }

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if ui
                .add(
                    Button::new(
                        RichText::new("Check for Updates Now")
                            .strong()
                            .color(Color32::WHITE),
                    )
                    .fill(pal.accent_violet)
                    .corner_radius(CornerRadius::same(7)),
                )
                .clicked()
            {
                *action = Some(SettingsAction::CheckForUpdates);
            }

            match update_state {
                UpdateState::Idle => {
                    ui.label(
                        RichText::new("Ready to check GitHub Releases + updates branch")
                            .color(pal.text_muted),
                    );
                }
                UpdateState::Checking => {
                    ui.spinner();
                    ui.label(RichText::new("Checking updates...").color(pal.accent_cyan));
                }
                UpdateState::UpToDate => {
                    ui.label(
                        RichText::new(format!("You are on the latest version (v{current_version})."))
                            .color(pal.accent_green),
                    );
                }
                UpdateState::Available(upd) => {
                    ui.label(
                        RichText::new(format!("Update v{} available!", upd.version))
                            .strong()
                            .color(pal.accent_cyan),
                    );
                    if ui
                        .add(
                            Button::new(
                                RichText::new(format!("Download & Update to v{}", upd.version))
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(pal.accent_green)
                            .corner_radius(CornerRadius::same(7)),
                        )
                        .clicked()
                    {
                        *action = Some(SettingsAction::InstallAvailableUpdate);
                    }
                }
                UpdateState::Downloading {
                    version,
                    downloaded,
                    total,
                } => {
                    let pct = total
                        .filter(|&t| t > 0)
                        .map(|t| (*downloaded as f32) / (t as f32))
                        .unwrap_or(0.0);
                    ui.add(
                        egui::ProgressBar::new(pct)
                            .desired_width(220.0)
                            .text(format!(
                                "Downloading v{version} ({:.1} MB)",
                                (*downloaded as f32) / 1_048_576.0
                            )),
                    );
                }
                UpdateState::Applying { version } | UpdateState::ReadyToRestart { version } => {
                    ui.spinner();
                    ui.label(
                        RichText::new(format!("Installing v{version} and relaunching..."))
                            .color(pal.accent_green),
                    );
                }
                UpdateState::Failed(err) => {
                    ui.label(
                        RichText::new(format!("Update notice: {err}")).color(pal.accent_amber),
                    );
                }
            }
        });

        if is_msi_install() && uninstaller_exe_path().is_some() {
            ui.add_space(10.0);
            ui.separator();
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("MSI Uninstall: removes Replayo and all app data while keeping clips unless you choose to delete them.")
                        .size(11.5)
                        .color(pal.text_muted),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            Button::new(
                                RichText::new("Uninstall Replayo...").color(Color32::WHITE),
                            )
                            .fill(pal.accent_crimson)
                            .corner_radius(CornerRadius::same(7)),
                        )
                        .clicked()
                    {
                        *action = Some(SettingsAction::LaunchUninstaller);
                    }
                });
            });
        }
    });
    dirty
}
