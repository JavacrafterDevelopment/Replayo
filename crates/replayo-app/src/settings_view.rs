//! Replayo Settings view: video capture quality, hotkeys, multi-track Discord/mic audio,
//! custom game detection rules, clip storage folder, and self-updater controls.

use egui::{Button, Color32, CornerRadius, RichText, ScrollArea, Slider, Ui};
use replayo_core::settings::{
    CustomGameRule, ReplayoSettings, ResolutionPreset, default_clips_dir, is_msi_install,
    is_portable_install, uninstaller_exe_path,
};
use replayo_updater::UpdateState;

use crate::theme::{
    ACCENT_AMBER, ACCENT_CRIMSON, ACCENT_CYAN, ACCENT_GREEN, ACCENT_VIOLET, BG_CARD_ALT,
    BG_ELEVATED, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, card_frame, pill_badge,
};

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
    input_devices: &[String],
    update_state: &UpdateState,
    current_version: &str,
) -> Option<SettingsAction> {
    let mut action = None;
    let mut dirty = false;

    ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        dirty |= show_video_capture_card(ui, settings);
        ui.add_space(12.0);
        dirty |= show_hotkeys_card(ui, settings);
        ui.add_space(12.0);
        dirty |= show_audio_rules_card(ui, view, settings, input_devices);
        ui.add_space(12.0);
        dirty |= show_custom_games_card(ui, view, settings);
        ui.add_space(12.0);
        show_storage_card(ui, settings, &mut action);
        ui.add_space(12.0);
        dirty |= show_updates_card(ui, view, settings, update_state, current_version, &mut action);
        ui.add_space(20.0);
    });

    if dirty && action.is_none() {
        action = Some(SettingsAction::Changed);
    }
    action
}

fn show_video_capture_card(ui: &mut Ui, settings: &mut ReplayoSettings) -> bool {
    let mut dirty = false;
    card_frame().show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Screen Capture & Replay Buffer")
                    .size(15.5)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                pill_badge(ui, "DEFAULT 30S REPLAY", ACCENT_VIOLET);
            });
        });
        ui.add_space(8.0);

        egui::Grid::new("settings_video_grid")
            .num_columns(2)
            .spacing([18.0, 10.0])
            .show(ui, |ui| {
                ui.label(RichText::new("Capture Resolution").color(TEXT_SECONDARY));
                egui::ComboBox::from_id_salt("settings_res_preset")
                    .selected_text(settings.capture.resolution.label())
                    .show_ui(ui, |ui| {
                        for preset in ResolutionPreset::ALL {
                            if ui
                                .selectable_value(&mut settings.capture.resolution, preset, preset.label())
                                .changed()
                            {
                                dirty = true;
                            }
                        }
                    });
                ui.end_row();

                ui.label(RichText::new("Frame Rate").color(TEXT_SECONDARY));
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

                ui.label(RichText::new("Video Bitrate").color(TEXT_SECONDARY));
                if ui
                    .add(Slider::new(&mut settings.capture.video_bitrate_mbps, 4..=80).suffix(" Mbps"))
                    .changed()
                {
                    dirty = true;
                }
                ui.end_row();

                ui.label(RichText::new("Instant Replay Clip Length").color(TEXT_SECONDARY));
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

                ui.label(RichText::new("Capture Behavior").color(TEXT_SECONDARY));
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
    let mut dirty = false;
    card_frame().show(ui, |ui| {
        ui.label(RichText::new("Global Hotkeys").size(15.5).strong().color(TEXT_PRIMARY));
        ui.label(
            RichText::new("Examples: F8, F9, Alt+F10, Ctrl+Shift+S — active globally while playing games.")
                .size(11.5)
                .color(TEXT_MUTED),
        );
        ui.add_space(8.0);

        egui::Grid::new("settings_hotkeys_grid")
            .num_columns(3)
            .spacing([16.0, 10.0])
            .show(ui, |ui| {
                ui.label(RichText::new("Save Instant Replay Clip").color(TEXT_SECONDARY));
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

                ui.label(RichText::new("Start / Stop Full Recording").color(TEXT_SECONDARY));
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

                ui.label(RichText::new("Toggle Microphone Mute").color(TEXT_SECONDARY));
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
    input_devices: &[String],
) -> bool {
    let mut dirty = false;
    card_frame().show(ui, |ui| {
        ui.label(
            RichText::new("Audio Track Separation & Devices")
                .size(15.5)
                .strong()
                .color(TEXT_PRIMARY),
        );
        ui.add_space(6.0);

        ui.horizontal(|ui| {
            ui.label(RichText::new("Microphone Input Device:").color(TEXT_SECONDARY));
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
                .checkbox(&mut settings.audio.separate_game_audio, "Separate Game Audio (A1)")
                .changed()
            {
                dirty = true;
            }
            if ui
                .checkbox(
                    &mut settings.audio.separate_discord_audio,
                    "Separate Discord Audio (A2)",
                )
                .changed()
            {
                dirty = true;
            }
            if ui
                .checkbox(
                    &mut settings.audio.separate_other_audio,
                    "Separate Other System Audio (A3)",
                )
                .changed()
            {
                dirty = true;
            }
            if ui
                .checkbox(&mut settings.audio.capture_microphone, "Record Microphone Track (A4)")
                .changed()
            {
                dirty = true;
            }
        });

        ui.add_space(8.0);
        ui.label(
            RichText::new("Discord / Voice Process Executables (isolated to Track A2):")
                .color(TEXT_SECONDARY),
        );
        let mut remove_idx = None;
        ui.horizontal_wrapped(|ui| {
            for (idx, proc_name) in settings.audio.discord_processes.iter().enumerate() {
                egui::Frame::new()
                    .fill(BG_CARD_ALT)
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(egui::Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(proc_name).size(12.0).color(TEXT_PRIMARY));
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

        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut view.new_discord_proc)
                    .desired_width(190.0)
                    .hint_text("e.g. Vesktop.exe"),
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
    dirty
}

fn show_custom_games_card(
    ui: &mut Ui,
    view: &mut SettingsViewState,
    settings: &mut ReplayoSettings,
) -> bool {
    let mut dirty = false;
    card_frame().show(ui, |ui| {
        ui.label(
            RichText::new("Custom Game Detection Rules")
                .size(15.5)
                .strong()
                .color(TEXT_PRIMARY),
        );
        ui.label(
            RichText::new("Built-in catalog recognizes popular competitive & AAA games automatically. Add custom executables here.")
                .size(11.5)
                .color(TEXT_MUTED),
        );
        ui.add_space(6.0);

        let mut remove_idx = None;
        for (idx, rule) in settings.custom_games.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&rule.exe_name).monospace().color(ACCENT_CYAN));
                ui.label("->");
                ui.label(RichText::new(&rule.name).strong().color(TEXT_PRIMARY));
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

fn show_storage_card(
    ui: &mut Ui,
    settings: &ReplayoSettings,
    action: &mut Option<SettingsAction>,
) {
    card_frame().show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Projects, Clips & Recordings Folder")
                    .size(15.5)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let badge = if is_msi_install() {
                    "MSI DEFAULT: DOCUMENTS\\REPLAYO"
                } else {
                    "PORTABLE STORAGE"
                };
                pill_badge(ui, badge, ACCENT_CYAN);
            });
        });
        ui.label(
            RichText::new("Clips, full recordings, separated audio stems, and FilmCraft .fcproj projects are saved here.")
                .size(11.5)
                .color(TEXT_MUTED),
        );
        ui.add_space(6.0);
        let root = settings.clips_root();
        let def = default_clips_dir();
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(root.to_string_lossy()).monospace().color(TEXT_PRIMARY));
            if ui
                .add(
                    Button::new("Change Location...")
                        .fill(BG_ELEVATED)
                        .corner_radius(CornerRadius::same(6)),
                )
                .clicked()
            {
                *action = Some(SettingsAction::BrowseClipsFolder);
            }
            if ui
                .add(
                    Button::new("Open Folder")
                        .fill(BG_CARD_ALT)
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
    let mut dirty = false;
    card_frame().show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Instant Self-Updater & Release Info")
                    .size(15.5)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mode_label = if is_portable_install() {
                    "PORTABLE ZIP (LAUNCHER COMPATIBLE)"
                } else {
                    "WINDOWS MSI INSTALL"
                };
                pill_badge(ui, mode_label, ACCENT_GREEN);
                pill_badge(ui, &format!("v{current_version}"), ACCENT_VIOLET);
            });
        });
        ui.add_space(8.0);

        ui.horizontal(|ui| {
            ui.label(RichText::new("Update Channel:").color(TEXT_SECONDARY));
            let ch_label = if settings.updates.prereleases { "beta" } else { "stable" };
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
                .checkbox(&mut settings.updates.auto_update, "Auto-check and install updates on launch")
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
                    .color(TEXT_MUTED),
            );
            let tok_buf = settings.updates.github_token.get_or_insert_with(String::new);
            let te = egui::TextEdit::singleline(tok_buf)
                .password(!view.show_token)
                .desired_width(220.0)
                .hint_text("ghp_... (optional)");
            if ui.add(te).changed() {
                dirty = true;
            }
            if ui.small_button(if view.show_token { "Hide" } else { "Show" }).clicked() {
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
                    Button::new(RichText::new("Check for Updates Now").strong().color(Color32::WHITE))
                        .fill(ACCENT_VIOLET)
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
                            .color(TEXT_MUTED),
                    );
                }
                UpdateState::Checking => {
                    ui.spinner();
                    ui.label(RichText::new("Checking updates...").color(ACCENT_CYAN));
                }
                UpdateState::UpToDate => {
                    ui.label(
                        RichText::new(format!("You are on the latest version (v{current_version})."))
                            .color(ACCENT_GREEN),
                    );
                }
                UpdateState::Available(upd) => {
                    ui.label(
                        RichText::new(format!("Update v{} available!", upd.version))
                            .strong()
                            .color(ACCENT_CYAN),
                    );
                    if ui
                        .add(
                            Button::new(
                                RichText::new(format!("Download & Update to v{}", upd.version))
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(ACCENT_GREEN)
                            .corner_radius(CornerRadius::same(7)),
                        )
                        .clicked()
                    {
                        *action = Some(SettingsAction::InstallAvailableUpdate);
                    }
                }
                UpdateState::Downloading { version, downloaded, total } => {
                    let pct = total
                        .filter(|&t| t > 0)
                        .map(|t| (*downloaded as f32) / (t as f32))
                        .unwrap_or(0.0);
                    ui.add(
                        egui::ProgressBar::new(pct).desired_width(220.0).text(format!(
                            "Downloading v{version} ({:.1} MB)",
                            (*downloaded as f32) / 1_048_576.0
                        )),
                    );
                }
                UpdateState::Applying { version } | UpdateState::ReadyToRestart { version } => {
                    ui.spinner();
                    ui.label(
                        RichText::new(format!("Installing v{version} and relaunching..."))
                            .color(ACCENT_GREEN),
                    );
                }
                UpdateState::Failed(err) => {
                    ui.label(RichText::new(format!("Update notice: {err}")).color(ACCENT_AMBER));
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
                        .color(TEXT_MUTED),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            Button::new(RichText::new("Uninstall Replayo...").color(Color32::WHITE))
                                .fill(ACCENT_CRIMSON)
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
