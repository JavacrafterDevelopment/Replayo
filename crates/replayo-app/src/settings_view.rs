//! Replayo Settings: tabs for the general look and folders, recording quality, audio tracks,
//! anti-cheat-safe hotkeys, games Replayo does not know, and updates.

mod tabs;
mod widgets;

use egui::{
    Color32, CornerRadius, CursorIcon, Pos2, Rect, RichText, Role, ScrollArea, Sense, Stroke,
    StrokeKind, Ui, UiBuilder, Vec2, WidgetInfo,
};
use replayo_capture::CaptureStatus;
use replayo_capture::hotkeys::HotkeyRecorder;
use replayo_core::settings::{
    CaptureSettings, CustomGameRule, ReplayoSettings, ResolutionPreset, ThemePreference, default_clips_dir,
    exports_dir, is_msi_install, is_portable_install, uninstaller_exe_path,
};
use replayo_updater::UpdateState;

use self::tabs::{SettingsTab, show_tabs};
use self::widgets::{
    Group, SLIDER_WIDTH, choice, choice_width, filled_button, focus_ring, group, hotkey_button,
    remove_button, slider, text_button, text_field,
};
use crate::theme::{ThemePalette, palette, pill_badge, semibold};

pub enum SettingsAction {
    Changed,
    BrowseClipsFolder,
    OpenClipsFolder,
    ResetClipsFolder,
    CheckForUpdates,
    InstallAvailableUpdate,
    LaunchUninstaller,
    /// Begin or stop taking the next keys pressed as a hotkey.
    RecordHotkey(bool),
    OpenExportsFolder,
    RemoveOldCopy,
    ToggleLaunchAtStartup(bool),
}

#[derive(Default)]
pub struct SettingsViewState {
    tab: SettingsTab,
    pub new_discord_proc: String,
    pub new_rule_exe: String,
    pub new_rule_name: String,
    pub show_token: bool,
    /// Which hotkey is being recorded: clip, recording or microphone.
    pub hotkey_target: Option<usize>,
    pub recorder: HotkeyRecorder,
}

/// Wider than this, a row's title and its control are too far apart to be read together.
const COLUMN_WIDTH: f32 = 860.0;
const DEFAULT_CLIP_SECS: u32 = 30;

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
    let mut dirty = take_recorded_hotkey(view, settings);
    set_control_style(ui);

    column(ui, |ui| {
        let pal = palette(ui.ctx());
        ui.add_space(4.0);
        ui.label(
            RichText::new("Settings").font(semibold(ui.ctx(), 24.0)).color(pal.text_primary),
        );
        ui.add_space(6.0);
        let marked = matches!(update_state, UpdateState::Available(_)).then_some(SettingsTab::Updates);
        if let Some(tab) = show_tabs(ui, view.tab, marked) {
            view.tab = tab;
            if view.hotkey_target.take().is_some() {
                action = Some(SettingsAction::RecordHotkey(false));
            }
        }
        ui.add_space(14.0);
    });

    ScrollArea::vertical()
        .id_salt(("settings_page", view.tab.label()))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            column(ui, |ui| match view.tab {
                SettingsTab::General => dirty |= show_general(ui, settings, &mut action),
                SettingsTab::Recording => dirty |= show_recording(ui, settings),
                SettingsTab::Audio => {
                    dirty |= show_audio(ui, view, settings, status, input_devices);
                }
                SettingsTab::Hotkeys => dirty |= show_hotkeys(ui, view, settings, &mut action),
                SettingsTab::Games => dirty |= show_games(ui, view, settings),
                SettingsTab::Updates => {
                    dirty |= show_updates(
                        ui,
                        view,
                        settings,
                        update_state,
                        current_version,
                        &mut action,
                    );
                }
            });
        });

    if dirty && action.is_none() {
        action = Some(SettingsAction::Changed);
    }
    action
}

/// Lays `add_contents` out in a column in the middle of the page.
fn column(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui)) {
    let mut rect = ui.available_rect_before_wrap();
    let width = (rect.width() - 24.0).min(COLUMN_WIDTH);
    rect.min.x += ((rect.width() - width) * 0.5).floor();
    rect.set_width(width);
    ui.scope_builder(UiBuilder::new().max_rect(rect), add_contents);
}

fn set_control_style(ui: &mut Ui) {
    let pal = palette(ui.ctx());
    let spacing = ui.spacing_mut();
    spacing.button_padding = Vec2::new(12.0, 6.0);
    spacing.interact_size.y = 30.0;
    let widgets = &mut ui.visuals_mut().widgets;
    for (state, fill, line) in [
        (&mut widgets.inactive, pal.bg_card_alt, pal.border_subtle),
        (&mut widgets.hovered, pal.bg_elevated, pal.text_muted),
        (&mut widgets.active, pal.bg_elevated, pal.accent_text),
        (&mut widgets.open, pal.bg_elevated, pal.text_muted),
    ] {
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::new(1.0, line);
        state.fg_stroke.color = pal.text_primary;
        state.corner_radius = CornerRadius::same(8);
        state.expansion = 0.0;
    }
}

fn show_general(
    ui: &mut Ui,
    settings: &mut ReplayoSettings,
    action: &mut Option<SettingsAction>,
) -> bool {
    show_general_for(ui, settings, action, is_msi_install())
}

fn show_general_for(
    ui: &mut Ui,
    settings: &mut ReplayoSettings,
    action: &mut Option<SettingsAction>,
    is_msi: bool,
) -> bool {
    let mut dirty = false;
    group(ui, "Appearance", "Follow System uses the light or dark mode of Windows.", |g| {
        g.block(|ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                let width = (ui.available_width() - 28.0) / 3.0;
                for pref in ThemePreference::ALL {
                    if theme_card(ui, pref, settings.theme == pref, width) {
                        settings.theme = pref;
                        dirty = true;
                    }
                }
            });
        });
    });
    group(ui, "Startup and window", "", |g| {
        if is_msi {
            if g.switch(
                "Open when your PC starts",
                "Starts Replayo automatically when you sign in to Windows.",
                &mut settings.launch_at_startup,
            ) {
                *action = Some(SettingsAction::ToggleLaunchAtStartup(settings.launch_at_startup));
            }
        } else {
            g.disabled_switch(
                "Open when your PC starts",
                "Not available in the portable version. Only available in the MSI installer version.",
                false,
            );
        }
        dirty |= g.switch(
            "Minimize to system tray when pressing X",
            "Hides Replayo from the taskbar and keeps it running in the system tray (the ^ arrow) \
             so instant replay and hotkeys stay active. Click the tray icon to reopen or use Quit Replayo.",
            &mut settings.minimize_to_tray,
        );
    });
    show_folders(ui, settings, action);
    group(ui, "Video Editor", "", |g| {
        dirty |= g.switch(
            "Use the graphics card",
            "For the preview and for exports. Turn this off if opening the Video Editor closes \
             Replayo. Takes effect the next time Replayo starts.",
            &mut settings.editor_graphics,
        );
    });
    dirty
}

/// A small picture of Replayo in that theme, with its name below. True when the user picked it.
fn theme_card(ui: &mut Ui, pref: ThemePreference, chosen: bool, width: f32) -> bool {
    const PICTURE_HEIGHT: f32 = 104.0;
    let pal = palette(ui.ctx());
    let size = Vec2::new(width, PICTURE_HEIGHT + 30.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    resp.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, chosen, pref.label()));

    let picture = rect.with_max_y(rect.top() + PICTURE_HEIGHT);
    match pref {
        ThemePreference::Light => draw_theme(ui, picture, ThemePalette::light()),
        ThemePreference::Dark => draw_theme(ui, picture, ThemePalette::dark()),
        ThemePreference::System => {
            draw_theme(ui, picture, ThemePalette::light());
            let right = picture.with_min_x(picture.center().x);
            let mut half = ui.new_child(UiBuilder::new().max_rect(picture));
            half.set_clip_rect(right.intersect(ui.clip_rect()));
            draw_theme(&half, picture, ThemePalette::dark());
        }
    }
    let line = if chosen {
        Stroke::new(2.0, pal.accent_text)
    } else if resp.hovered() {
        Stroke::new(1.0, pal.text_muted)
    } else {
        Stroke::new(1.0, pal.border_subtle)
    };
    ui.painter().rect_stroke(picture, 9.0, line, StrokeKind::Inside);
    if resp.has_focus() {
        focus_ring(ui, picture.expand(1.0), 10.0);
    }
    ui.painter().text(
        Pos2::new(rect.center().x, picture.bottom() + 18.0),
        egui::Align2::CENTER_CENTER,
        pref.label(),
        semibold(ui.ctx(), 13.0),
        if chosen { pal.text_primary } else { pal.text_secondary },
    );
    resp.clicked() && !chosen
}

fn draw_theme(ui: &Ui, rect: Rect, pal: ThemePalette) {
    let painter = ui.painter();
    painter.rect_filled(rect, 9.0, pal.bg_void);
    let sidebar = rect.with_max_x(rect.left() + rect.width() * 0.27);
    painter.rect_filled(sidebar, CornerRadius { nw: 9, sw: 9, ne: 0, se: 0 }, pal.bg_elevated);
    for (row, color) in [pal.accent, pal.text_muted, pal.text_muted].into_iter().enumerate() {
        let left_top = sidebar.min + Vec2::new(9.0, 12.0 + 13.0 * row as f32);
        let bar = Rect::from_min_size(left_top, Vec2::new(sidebar.width() - 18.0, 6.0));
        painter.rect_filled(bar, 3.0, color.gamma_multiply(if row == 0 { 1.0 } else { 0.45 }));
    }
    let page = Rect::from_min_max(Pos2::new(sidebar.right(), rect.top()), rect.max).shrink(10.0);
    let gap = 7.0;
    let card = Vec2::new((page.width() - gap) * 0.5, (page.height() - gap) * 0.5);
    for column in 0..2 {
        for row in 0..2 {
            let offset = Vec2::new(column as f32 * (card.x + gap), row as f32 * (card.y + gap));
            let place = Rect::from_min_size(page.min + offset, card);
            painter.rect_filled(place, 4.0, pal.bg_card);
            let line = Stroke::new(1.0, pal.border_subtle);
            painter.rect_stroke(place, 4.0, line, StrokeKind::Inside);
        }
    }
}

fn show_folders(ui: &mut Ui, settings: &ReplayoSettings, action: &mut Option<SettingsAction>) {
    let clips = settings.clips_root();
    let moved = clips != default_clips_dir();
    group(ui, "Folders", "", |g| {
        let width = if moved { 270.0 } else { 190.0 };
        g.row("Clips, recordings and projects", &clips.to_string_lossy(), width, |ui| {
            if text_button(ui, "Change...").clicked() {
                *action = Some(SettingsAction::BrowseClipsFolder);
            }
            if text_button(ui, "Open").clicked() {
                *action = Some(SettingsAction::OpenClipsFolder);
            }
            if moved && text_button(ui, "Reset").on_hover_text("Use the usual folder again").clicked() {
                *action = Some(SettingsAction::ResetClipsFolder);
            }
        });
        let exports = exports_dir();
        g.row("Videos exported from the Video Editor", &exports.to_string_lossy(), 190.0, |ui| {
            if text_button(ui, "Open").clicked() {
                *action = Some(SettingsAction::OpenExportsFolder);
            }
        });
    });
}

fn show_recording(ui: &mut Ui, settings: &mut ReplayoSettings) -> bool {
    let pal = palette(ui.ctx());
    let capture = &mut settings.capture;
    let mut dirty = false;
    group(ui, "Video quality", "", |g| {
        g.row("Resolution", "", 230.0, |ui| {
            egui::ComboBox::from_id_salt("settings_res_preset")
                .width(230.0)
                .selected_text(capture.resolution.label())
                .show_ui(ui, |ui| {
                    for preset in ResolutionPreset::ALL {
                        dirty |= ui
                            .selectable_value(&mut capture.resolution, preset, preset.label())
                            .changed();
                    }
                });
        });
        g.row("Frame rate", "Frames per second. More looks smoother.", choice_width(3), |ui| {
            dirty |= choice(ui, &mut capture.fps, &[(30, "30"), (60, "60"), (120, "120")]);
        });
        let size = clip_megabytes(capture.video_bitrate_mbps, capture.clip_duration_secs);
        let detail = format!(
            "Higher looks sharper and makes bigger files. {} seconds of video are about {size} MB.",
            capture.clip_duration_secs
        );
        g.row("Bitrate", &detail, SLIDER_WIDTH, |ui| {
            dirty |= slider(ui, &mut capture.video_bitrate_mbps, 4..=80, " Mbps");
        });
        dirty |= g.switch(
            "Record with the graphics card (NVIDIA)",
            "Leaves more of the processor to your game. Without a suitable graphics card the \
             processor is used. Turn this off if Replayo closes while it records.",
            &mut capture.graphics_encoder,
        );
    });
    group(
        ui,
        "Instant replay",
        "Replayo keeps the last moments all the time, so you can save them after they happened. \
         It records the screen and never touches the game, so it is safe with anti-cheat.",
        |g| {
            show_clip_length(g, &mut capture.clip_duration_secs, &mut dirty);
            dirty |= show_buffer_place(g, capture, pal);
            dirty |= g.switch(
                "Turn on when Replayo opens",
                "Otherwise you turn it on yourself in the Capture Studio.",
                &mut capture.auto_start_replay_buffer,
            );
            dirty |= g.switch(
                "Only while a game is open",
                "Pauses instant replay while you are on the desktop.",
                &mut capture.only_buffer_when_game_open,
            );
        },
    );
    group(ui, "When you save a clip", "", |g| {
        dirty |= g.switch(
            "Show a notice over the game",
            "Appears when you press the clip hotkey, in borderless and windowed games.",
            &mut capture.clip_overlay,
        );
        dirty |= g.switch(
            "Open the Video Editor",
            "Goes straight to editing the new clip.",
            &mut capture.open_editor_after_clip,
        );
    });
    dirty
}

fn show_clip_length(g: &mut Group<'_>, secs: &mut u32, dirty: &mut bool) {
    let changed = *secs != DEFAULT_CLIP_SECS;
    let width = SLIDER_WIDTH + if changed { 76.0 } else { 0.0 };
    g.row("Clip length", "How far back a clip reaches.", width, |ui| {
        *dirty |= slider(ui, secs, 10..=180, " sec");
        let hint = format!("Back to {DEFAULT_CLIP_SECS} seconds");
        if changed && text_button(ui, "Reset").on_hover_text(hint).clicked() {
            *secs = DEFAULT_CLIP_SECS;
            *dirty = true;
        }
    });
}

fn show_buffer_place(g: &mut Group<'_>, capture: &mut CaptureSettings, pal: ThemePalette) -> bool {
    let megabytes = capture.buffer_memory_mb();
    let (detail, color) = if capture.buffer_in_memory {
        (
            format!("Higher RAM usage: about {megabytes} MB with these settings."),
            pal.accent_amber,
        )
    } else {
        (
            "Off: Replayo keeps the last moments in a temporary file, which uses little RAM."
                .to_owned(),
            pal.text_muted,
        )
    };
    let title = "Keep the replay buffer in RAM";
    g.switch_with_mark(None, title, (&detail, color), &mut capture.buffer_in_memory)
}

/// The size of the video in a clip. The recorder keeps to the bitrate whatever the picture shows.
fn clip_megabytes(mbps: u32, secs: u32) -> u32 {
    (mbps * secs).div_ceil(8)
}

fn show_audio(
    ui: &mut Ui,
    view: &mut SettingsViewState,
    settings: &mut ReplayoSettings,
    status: &CaptureStatus,
    input_devices: &[String],
) -> bool {
    const DEFAULT_MICROPHONE: &str = "System default";
    let pal = palette(ui.ctx());
    let audio = &mut settings.audio;
    let mut dirty = false;
    group(ui, "Microphone", "", |g| {
        g.row("Input device", "", 300.0, |ui| {
            egui::ComboBox::from_id_salt("settings_mic_device")
                .width(300.0)
                .truncate()
                .selected_text(audio.mic_device.as_deref().unwrap_or(DEFAULT_MICROPHONE))
                .show_ui(ui, |ui| {
                    let mut option = |device: Option<&String>, label: &str| {
                        if ui.selectable_label(audio.mic_device.as_ref() == device, label).clicked() {
                            audio.mic_device = device.cloned();
                            dirty = true;
                        }
                    };
                    option(None, DEFAULT_MICROPHONE);
                    for device in input_devices {
                        option(Some(device), device);
                    }
                });
        });
    });
    group(
        ui,
        "Tracks",
        "Each sound source gets a track of its own, so you can change or mute it later in the \
         Video Editor.",
        |g| {
            for (mark, color, title, detail, on) in [
                (
                    "A1",
                    pal.accent_cyan,
                    "Game Audio",
                    "The sound of the game you are playing.",
                    &mut audio.separate_game_audio,
                ),
                (
                    "A2",
                    pal.accent_discord,
                    "Voice Chat",
                    "Discord and the other voice apps listed below.",
                    &mut audio.separate_discord_audio,
                ),
                (
                    "A3",
                    pal.accent_amber,
                    "Other Sounds",
                    "Music, browsers and everything else on your PC.",
                    &mut audio.separate_other_audio,
                ),
                (
                    "A4",
                    pal.accent_green,
                    "Mic Input",
                    "Your own voice.",
                    &mut audio.capture_microphone,
                ),
            ] {
                dirty |= g.switch_with_mark(Some((mark, color)), title, (detail, pal.text_muted), on);
            }
        },
    );
    dirty |= show_voice_apps(ui, &mut view.new_discord_proc, &mut audio.discord_processes, status);
    dirty
}

fn show_voice_apps(
    ui: &mut Ui,
    new_app: &mut String,
    apps: &mut Vec<String>,
    status: &CaptureStatus,
) -> bool {
    let pal = palette(ui.ctx());
    let mut dirty = false;
    group(ui, "Voice apps", "The sound of these programs goes to the Voice Chat track.", |g| {
        g.block(|ui| {
            let mut removed = None;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::splat(8.0);
                for (index, app) in apps.iter().enumerate() {
                    if app_chip(ui, app) {
                        removed = Some(index);
                    }
                }
                if apps.is_empty() {
                    ui.label(RichText::new("No voice apps yet").color(pal.text_muted));
                }
            });
            if let Some(index) = removed {
                apps.remove(index);
                dirty = true;
            }
            ui.horizontal(|ui| {
                let field = ui.add(text_field(ui, new_app, "Program, such as Mumble.exe", 240.0));
                let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (text_button(ui, "Add").clicked() || entered) && add_voice_app(apps, new_app) {
                    dirty = true;
                }
            });
        });
        g.block(|ui| {
            ui.horizontal_wrapped(|ui| {
                let open = if status.open_voice_apps.is_empty() {
                    "None of them is open right now."
                } else {
                    "Open right now:"
                };
                ui.label(RichText::new(open).size(12.5).color(pal.text_muted));
                for app in &status.open_voice_apps {
                    pill_badge(ui, &app.name, pal.accent_discord);
                }
            });
        });
    });
    dirty
}

/// The name of a program with a button that takes it off the list. True when that was clicked.
fn app_chip(ui: &mut Ui, app: &str) -> bool {
    let pal = palette(ui.ctx());
    let font = egui::FontId::proportional(12.5);
    let name = ui.painter().layout_no_wrap(app.to_owned(), font, pal.text_primary);
    // One piece of a known size, so that a full line of chips continues on the next.
    let size = Vec2::new(name.size().x + 42.0, 28.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, 14.0, pal.bg_card_alt);
    let line = Stroke::new(1.0, pal.border_subtle);
    ui.painter().rect_stroke(rect, 14.0, line, StrokeKind::Inside);
    let left = Pos2::new(rect.left() + 12.0, rect.center().y - name.size().y * 0.5);
    ui.painter().galley(left, name, pal.text_primary);
    let button = Pos2::new(rect.right() - 16.0, rect.center().y);
    remove_button(ui, button, app)
}

/// Moves the program the user typed into the list, unless it is there already.
fn add_voice_app(apps: &mut Vec<String>, new_app: &mut String) -> bool {
    let name = new_app.trim();
    if name.is_empty() || apps.iter().any(|known| known.eq_ignore_ascii_case(name)) {
        return false;
    }
    apps.push(name.to_owned());
    new_app.clear();
    true
}

const HOTKEYS: [(&str, &str); 3] = [
    ("Save a clip", "Saves the last moments from instant replay."),
    ("Start or stop a recording", "Records until you press it again."),
    ("Mute or unmute the microphone", "For clips and recordings, not for your voice chat."),
];

/// Puts keys the user has just pressed in place of the hotkey they are changing.
fn take_recorded_hotkey(view: &mut SettingsViewState, settings: &mut ReplayoSettings) -> bool {
    let Some(target) = view.hotkey_target else {
        return false;
    };
    match std::mem::take(&mut view.recorder) {
        HotkeyRecorder::Recorded(keys) => {
            *hotkeys(settings)[target] = keys;
            view.hotkey_target = None;
            true
        }
        HotkeyRecorder::Idle => {
            view.hotkey_target = None;
            false
        }
        listening => {
            view.recorder = listening;
            false
        }
    }
}

fn hotkeys(settings: &mut ReplayoSettings) -> [&mut String; 3] {
    let capture = &mut settings.capture;
    [&mut capture.clip_hotkey, &mut capture.record_hotkey, &mut capture.mic_mute_hotkey]
}

fn show_hotkeys(
    ui: &mut Ui,
    view: &mut SettingsViewState,
    settings: &mut ReplayoSettings,
    action: &mut Option<SettingsAction>,
) -> bool {
    let pal = palette(ui.ctx());
    let mut dirty = false;
    let hotkeys = hotkeys(settings);
    let used_twice: Vec<bool> = hotkeys
        .iter()
        .map(|a| hotkeys.iter().filter(|b| b.eq_ignore_ascii_case(a)).count() > 1)
        .collect();

    group(
        ui,
        "Hotkeys",
        "Click a hotkey, then press up to 3 keys together, such as F8, Fn+F8 or Ctrl+F+Z. They \
         work in games without keyboard hooks, so they are safe with anti-cheat.",
        |g| {
            for (index, keys) in hotkeys.into_iter().enumerate() {
                let (title, purpose) = HOTKEYS[index];
                let listening = view.hotkey_target == Some(index);
                let detail = if listening {
                    ("Press Esc to keep the old hotkey.", pal.text_muted)
                } else if used_twice[index] {
                    ("Used twice, so only one of them works.", pal.accent_amber)
                } else {
                    (purpose, pal.text_muted)
                };
                g.row_with_mark(None, title, detail, 304.0, |ui| {
                    hotkey_presets(ui, title, keys, &mut dirty);
                    let prompt = match (&view.recorder, listening) {
                        (HotkeyRecorder::Listening(held), true) if !held.is_empty() => {
                            Some(held.as_str())
                        }
                        (_, true) => Some("Press your keys..."),
                        _ => None,
                    };
                    let id = ui.scope_id().with("record");
                    if hotkey_button(ui, id, title, keys, prompt).clicked() {
                        view.hotkey_target = (!listening).then_some(index);
                        view.recorder = HotkeyRecorder::Listening(String::new());
                        *action = Some(SettingsAction::RecordHotkey(!listening));
                    }
                });
            }
        },
    );
    group(ui, "Does a key only work together with Fn?", "", |g| {
        g.block(|ui| {
            ui.label(
                RichText::new(
                    "Then your keyboard sends a media key for F8 alone. Click the hotkey and \
                     press F8 by itself: Replayo remembers whatever your keyboard sends.\n\nMost \
                     keyboards do not tell Windows about Fn, so a hotkey with Fn can show up here \
                     without it and still need it.",
                )
                .size(12.5)
                .color(pal.text_secondary),
            );
        });
    });
    dirty
}

fn hotkey_presets(ui: &mut Ui, id: &str, target: &mut String, dirty: &mut bool) {
    egui::ComboBox::from_id_salt(id)
        .width(92.0)
        .selected_text("Presets")
        .show_ui(ui, |ui| {
            for preset in ["F6", "F7", "F8", "F9", "F10", "Alt+F9", "Alt+F10", "Ctrl+Shift+S"] {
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

fn show_games(
    ui: &mut Ui,
    view: &mut SettingsViewState,
    settings: &mut ReplayoSettings,
) -> bool {
    let pal = palette(ui.ctx());
    let mut dirty = false;
    group(
        ui,
        "Your games",
        "Replayo knows most popular games already, such as Rainbow Six Siege and Battlefield. Add \
         a game here if it is not recognized, or if you want another name for it. Replayo never \
         opens the process of a game to recognize it.",
        |g| {
            let mut removed = None;
            for (index, rule) in settings.custom_games.iter().enumerate() {
                let name = if rule.ignore { "Never treated as a game" } else { &rule.name };
                g.row(name, &rule.exe_name, 90.0, |ui| {
                    if text_button(ui, "Remove").clicked() {
                        removed = Some(index);
                    }
                });
            }
            if settings.custom_games.is_empty() {
                g.block(|ui| {
                    ui.label(RichText::new("You have not added any games.").color(pal.text_muted));
                });
            }
            if let Some(index) = removed {
                settings.custom_games.remove(index);
                dirty = true;
            }
            g.block(|ui| {
                ui.horizontal(|ui| {
                    let width = (ui.available_width() - 104.0) * 0.5;
                    let program = "Program, such as MyGame.exe";
                    let mut entered = false;
                    for (text, hint) in
                        [(&mut view.new_rule_exe, program), (&mut view.new_rule_name, "Name of the game")]
                    {
                        let field = ui.add(text_field(ui, text, hint, width));
                        entered |= field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    }
                    if text_button(ui, "Add game").clicked() || entered {
                        dirty |= add_game(settings, view);
                    }
                });
            });
        },
    );
    dirty
}

/// Adds the game the user typed, once both its program and its name are there.
fn add_game(settings: &mut ReplayoSettings, view: &mut SettingsViewState) -> bool {
    let exe = view.new_rule_exe.trim();
    let name = view.new_rule_name.trim();
    if exe.is_empty() || name.is_empty() {
        return false;
    }
    settings.custom_games.push(CustomGameRule {
        name: name.to_owned(),
        exe_name: exe.to_owned(),
        ignore: false,
    });
    view.new_rule_exe.clear();
    view.new_rule_name.clear();
    true
}

fn show_updates(
    ui: &mut Ui,
    view: &mut SettingsViewState,
    settings: &mut ReplayoSettings,
    update_state: &UpdateState,
    current_version: &str,
    action: &mut Option<SettingsAction>,
) -> bool {
    let pal = palette(ui.ctx());
    let mut dirty = false;
    group(ui, "This version", "", |g| {
        let kind = if is_portable_install() { "portable" } else { "installed" };
        let title = format!("Replayo {current_version} ({kind})");
        let (text, color) = update_text(update_state, settings.updates.auto_update, pal);
        g.row_with_mark(None, &title, (&text, color), 230.0, |ui| match update_state {
            UpdateState::Checking => {
                ui.spinner();
            }
            UpdateState::Available(update) => {
                let label = format!("Restart to update to {}", update.version);
                if filled_button(ui, &label, pal.accent_green).clicked() {
                    *action = Some(SettingsAction::InstallAvailableUpdate);
                }
            }
            _ => {
                if filled_button(ui, "Check for updates", pal.accent).clicked() {
                    *action = Some(SettingsAction::CheckForUpdates);
                }
            }
        });
        if settings.old_copy_kept_in.is_some() {
            let text = "It was installed for all users of this PC.";
            let detail = (text, pal.accent_amber);
            g.row_with_mark(None, "An older copy of Replayo is still here", detail, 110.0, |ui| {
                if text_button(ui, "Remove it").clicked() {
                    *action = Some(SettingsAction::RemoveOldCopy);
                }
            });
        }
    });
    group(ui, "Getting updates", "", |g| {
        dirty |= g.switch(
            "Install updates automatically",
            "Replayo looks for new versions by itself and installs them when it starts.",
            &mut settings.updates.auto_update,
        );
        let detail = "Beta versions come earlier and are less tested.";
        g.row("Versions", detail, choice_width(2), |ui| {
            let options = [(false, "Stable"), (true, "Beta")];
            dirty |= choice(ui, &mut settings.updates.prereleases, &options);
        });
        let detail = "Optional. Only needed to get updates from a private repository.";
        g.row("GitHub token", detail, 300.0, |ui| {
            if text_button(ui, if view.show_token { "Hide" } else { "Show" }).clicked() {
                view.show_token = !view.show_token;
            }
            let token = settings.updates.github_token.get_or_insert_with(String::new);
            let width = ui.available_width() - 20.0;
            let field = text_field(ui, token, "ghp_...", width).password(!view.show_token);
            dirty |= ui.add(field).changed();
        });
    });
    if settings.updates.github_token.as_deref().is_some_and(|t| t.trim().is_empty()) {
        settings.updates.github_token = None;
    }
    if is_msi_install() && uninstaller_exe_path().is_some() {
        group(ui, "Uninstall", "", |g| {
            let detail = "Removes the app and its data. Your clips stay unless you choose to \
                          delete them.";
            g.row("Remove Replayo from this PC", detail, 130.0, |ui| {
                if filled_button(ui, "Uninstall...", pal.accent_crimson).clicked() {
                    *action = Some(SettingsAction::LaunchUninstaller);
                }
            });
        });
    }
    dirty
}

fn update_text(state: &UpdateState, automatic: bool, pal: ThemePalette) -> (String, Color32) {
    match state {
        UpdateState::Idle if automatic => (
            "Replayo looks for updates when it starts and every 3 hours.".to_owned(),
            pal.text_muted,
        ),
        UpdateState::Idle => {
            ("Replayo does not look for updates by itself.".to_owned(), pal.text_muted)
        }
        UpdateState::Checking => ("Looking for updates...".to_owned(), pal.text_muted),
        UpdateState::UpToDate => ("You have the latest version.".to_owned(), pal.accent_green),
        UpdateState::Available(update) => {
            (format!("Version {} is ready.", update.version), pal.accent_green)
        }
        UpdateState::Failed(err) => (format!("Could not look for updates: {err}"), pal.accent_amber),
    }
}

#[cfg(test)]
mod tests {
    use replayo_capture::CaptureMode;

    use super::*;

    fn idle() -> CaptureStatus {
        CaptureStatus {
            mode: CaptureMode::Idle,
            detected_game: None,
            target_override: None,
            buffer_secs: 0.0,
            target_buffer_secs: 30,
            recording_secs: 0.0,
            encoder_backend: String::new(),
            audio_meters: [0.0; 4],
            mic_muted: false,
            discord_pid: None,
            open_voice_apps: Vec::new(),
            last_error: None,
        }
    }

    #[test]
    fn a_voice_app_is_added_once() {
        let mut apps = vec!["Discord.exe".to_owned()];
        let mut typed = " discord.EXE ".to_owned();
        assert!(!add_voice_app(&mut apps, &mut typed));
        typed = " Mumble.exe ".to_owned();
        assert!(add_voice_app(&mut apps, &mut typed));
        assert_eq!(apps, ["Discord.exe", "Mumble.exe"]);
        assert!(typed.is_empty());
    }

    #[test]
    fn a_game_needs_its_program_and_its_name() {
        let mut settings = ReplayoSettings::default();
        let mut view = SettingsViewState { new_rule_exe: "Game.exe".into(), ..Default::default() };
        assert!(!add_game(&mut settings, &mut view));
        view.new_rule_name = "Game".into();
        assert!(add_game(&mut settings, &mut view));
        assert_eq!(settings.custom_games[0].exe_name, "Game.exe");
        assert!(view.new_rule_exe.is_empty() && view.new_rule_name.is_empty());
    }

    #[test]
    fn a_recorded_hotkey_replaces_the_one_being_changed() {
        let mut settings = ReplayoSettings::default();
        let mut view = SettingsViewState {
            hotkey_target: Some(1),
            recorder: HotkeyRecorder::Listening("Ctrl".into()),
            ..Default::default()
        };
        assert!(!take_recorded_hotkey(&mut view, &mut settings));
        assert_eq!(view.recorder, HotkeyRecorder::Listening("Ctrl".into()));
        view.recorder = HotkeyRecorder::Recorded("Ctrl+F9".into());
        assert!(take_recorded_hotkey(&mut view, &mut settings));
        assert_eq!(settings.capture.record_hotkey, "Ctrl+F9");
        assert_eq!(settings.capture.clip_hotkey, "F8");
        assert_eq!(view.hotkey_target, None);
    }

    #[test]
    fn showing_the_tabs_changes_nothing() {
        for tab in SettingsTab::ALL {
            let mut settings = ReplayoSettings::default();
            let mut view = SettingsViewState { tab, ..Default::default() };
            let status = idle();
            egui::__run_test_ui(|ui| {
                let state = &UpdateState::Idle;
                let action =
                    show_settings_view(ui, &mut view, &mut settings, &status, &[], state, "1.0.0");
                assert!(action.is_none());
            });
            assert_eq!(settings, ReplayoSettings::default());
        }
    }

    #[test]
    fn general_tab_renders_cleanly_for_both_msi_and_portable() {
        for is_msi in [true, false] {
            let mut settings = ReplayoSettings::default();
            let mut action = None;
            egui::__run_test_ui(|ui| {
                assert!(!show_general_for(ui, &mut settings, &mut action, is_msi));
            });
            assert!(action.is_none());
            assert_eq!(settings, ReplayoSettings::default());
        }
    }
}
