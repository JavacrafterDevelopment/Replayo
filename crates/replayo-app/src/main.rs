//! Replayo — Windows game clipping, separated Game/Discord/Other/Mic audio capture,
//! hover-to-scrub dashboard, instant self-updating, and bundled FilmCraft timeline editor.

#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]

mod capture_studio;
mod dashboard;
mod editor_view;
mod filmcraft_audio;
mod filmcraft_audio_in;
mod settings_view;
mod theme;

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use chrono::TimeZone;
use craft::gpu::startup::{self, Mode};
use eframe::egui_wgpu::WgpuSetup;
use egui::{Align2, Button, Color32, CornerRadius, Frame, Margin, RichText, Stroke, TextureHandle, Vec2};
use filmcraft_engine::Session;
use filmcraft_engine::autosave::AutosaveConfig;
use filmcraft_ui_egui::FilmcraftApp;
use replayo_capture::{CaptureController, CaptureEvent, CaptureMode, CaptureStatus};
use replayo_core::library::{ClipEntry, ClipLibrary};
use replayo_core::settings::{ReplayoSettings, app_data_dir};
use replayo_updater::{
    AvailableUpdate, UpdateOutcome, UpdateState, check_for_updates, cleanup_after_update,
    install_update_and_relaunch,
};
use serde_json::json;

use crate::capture_studio::{CaptureStudioState, StudioAction, show_capture_studio};
use crate::dashboard::{DashboardAction, DashboardState, show_dashboard};
use crate::editor_view::{EditorAction, EditorHostState, load_clip_into_filmcraft, show_editor_view};
use crate::settings_view::{SettingsAction, SettingsViewState, show_settings_view};
use crate::theme::{
    ACCENT_AMBER, ACCENT_CRIMSON, ACCENT_CYAN, ACCENT_GREEN, ACCENT_VIOLET, BG_CARD,
    BG_ELEVATED, BG_SIDEBAR, BG_VOID, BORDER_SUBTLE, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
    apply_replayo_visuals, format_duration, pill_badge,
};

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppTab {
    Dashboard,
    Studio,
    Editor,
    Settings,
}

struct ToastNotice {
    message: String,
    clip_to_open: Option<ClipEntry>,
    expires_at: Instant,
    is_error: bool,
}

struct SharedUpdateProgress {
    state: Mutex<UpdateState>,
}

impl SharedUpdateProgress {
    fn new(initial: UpdateState) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(initial),
        })
    }

    fn set(&self, state: UpdateState) {
        if let Ok(mut g) = self.state.lock() {
            *g = state;
        }
    }

    fn snapshot(&self) -> UpdateState {
        self.state
            .lock()
            .map(|g| g.clone())
            .unwrap_or(UpdateState::Idle)
    }
}

struct ReplayoApp {
    tab: AppTab,
    show_splash: bool,
    splash_started: Instant,
    splash_install_triggered: bool,
    settings: ReplayoSettings,
    library: ClipLibrary,
    capture: CaptureController,
    filmcraft: FilmcraftApp,
    dashboard_state: DashboardState,
    studio_state: CaptureStudioState,
    editor_state: EditorHostState,
    settings_state: SettingsViewState,
    update_shared: Arc<SharedUpdateProgress>,
    pending_update: Option<AvailableUpdate>,
    should_exit_for_update: bool,
    toast: Option<ToastNotice>,
    logo_tex: Option<TextureHandle>,
    just_updated: bool,
}

fn main() -> eframe::Result {
    cleanup_after_update();
    let just_updated = std::env::args().any(|a| a == "--updated");

    let _hw_decoders = filmcraft_platform::register();
    register_gpu_frame_renderer();

    let fonts_dir = app_data_dir().join("Fonts");
    let fonts = craft::font_catalog::app::AppFonts {
        dirs: vec![fonts_dir],
        ..Default::default()
    };
    filmcraft_ui_egui::framework::start_font_catalog(fonts);

    let settings = ReplayoSettings::load();
    let options = build_native_options();

    eframe::run_native(
        "Replayo",
        options,
        Box::new(move |cc| Ok(Box::new(create_replayo_app(cc, settings, just_updated)))),
    )
}

fn build_native_options() -> eframe::NativeOptions {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/replayo.png"))
        .unwrap_or_default();
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Replayo")
            .with_app_id("replayo")
            .with_inner_size([1480.0, 920.0])
            .with_min_inner_size([980.0, 620.0])
            .with_icon(Arc::new(icon)),
        ..Default::default()
    };
    if let WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        startup::apply(setup, Mode::Default);
        let base_desc = setup.device_descriptor.clone();
        setup.device_descriptor = Arc::new(move |adapter| {
            let mut desc = base_desc(adapter);
            desc.required_features |= filmcraft_gpu::optional_features(adapter);
            desc
        });
    }
    options
}

fn frame_decision() -> craft::window::policy::Decision {
    let backend = craft::host::target::Backend::from_env();
    craft::window::policy::decide_for_family(
        craft::window::Prefix::new("REPLAYO"),
        backend,
        craft::window::policy::TitleBarPref::default(),
        craft::window::policy::CaptionFamily::Windows,
    )
}

fn create_replayo_app(
    cc: &eframe::CreationContext<'_>,
    settings: ReplayoSettings,
    just_updated: bool,
) -> ReplayoApp {
    apply_replayo_visuals(&cc.egui_ctx);

    let wake = cc.egui_ctx.clone();
    let (files_service, panels) =
        craft::dialogs::service::FileService::new(craft::host::Wake::new(move || {
            wake.request_repaint();
        }));
    let services = filmcraft_ui_egui::framework::HostServices {
        files: Arc::new(files_service),
        clipboard: craft::platform::clipboard::Clipboard::new(
            craft::platform::clipboard::SystemClipboard::new(),
        ),
    };
    if let Err(err) =
        filmcraft_ui_egui::framework::install(&cc.egui_ctx, "replayo", services, frame_decision())
    {
        log::warn!("FilmCraft UI framework install note: {err}");
    }

    cc.egui_ctx.on_end_pass(
        "display-color",
        Arc::new(|_| {
            filmcraft_platform::display_color::tag_windows_srgb();
        }),
    );

    let mut session = Session::default();
    let fc_data = app_data_dir().join("filmcraft_autosave");
    let mut autosave_cfg = AutosaveConfig::new(fc_data);
    autosave_cfg.local_offset = local_offset;
    let _ = session.start_autosave(autosave_cfg);
    session.voiceover.input = Some(Box::new(filmcraft_audio_in::CpalIn::new(
        &session.prefs.audio_hardware.device_class,
    )));
    session.memory_probe = Some(filmcraft_platform::memory::available_physical_memory);

    let mut filmcraft = FilmcraftApp::new_embedded(session, &cc.egui_ctx).with_file_panels(panels);
    filmcraft.disable_updates();
    if let Some(rs) = cc.wgpu_render_state.clone() {
        filmcraft.set_wgpu(rs);
    }
    filmcraft.audio = Some(Box::new(filmcraft_audio::CpalOut::new()));
    let doc_rate = filmcraft
        .session
        .active_sequence()
        .map(|s| s.settings.sample_rate);
    filmcraft.scrub_out = Some(Box::new(filmcraft_audio::CpalScrubOut::new(
        &filmcraft.session.prefs.audio_hardware,
        doc_rate,
    )));

    let library = ClipLibrary::scan(settings.clips_root());
    let capture = CaptureController::start(settings.clone());
    let studio_state = CaptureStudioState {
        visible_windows: capture.list_windows(),
        input_devices: capture.list_microphones(),
    };

    let logo_tex = load_logo_texture(&cc.egui_ctx);
    let show_splash = settings.updates.auto_update;
    let update_shared = SharedUpdateProgress::new(if show_splash {
        UpdateState::Checking
    } else {
        UpdateState::Idle
    });

    if show_splash {
        let channel = update_channel(&settings);
        spawn_update_check(
            &update_shared,
            channel.to_owned(),
            settings.updates.github_token.clone(),
            cc.egui_ctx.clone(),
        );
    }

    let toast = if just_updated {
        Some(ToastNotice {
            message: format!("Replayo updated cleanly to v{APP_VERSION}!"),
            clip_to_open: None,
            expires_at: Instant::now() + Duration::from_secs(7),
            is_error: false,
        })
    } else {
        None
    };

    ReplayoApp {
        tab: AppTab::Dashboard,
        show_splash,
        splash_started: Instant::now(),
        splash_install_triggered: false,
        settings,
        library,
        capture,
        filmcraft,
        dashboard_state: DashboardState::new(&cc.egui_ctx),
        studio_state,
        editor_state: EditorHostState::default(),
        settings_state: SettingsViewState::default(),
        update_shared,
        pending_update: None,
        should_exit_for_update: false,
        toast,
        logo_tex,
        just_updated,
    }
}

fn load_logo_texture(ctx: &egui::Context) -> Option<TextureHandle> {
    let png_bytes = include_bytes!("../../../assets/replayo.png");
    let img = eframe::icon_data::from_png_bytes(png_bytes).ok()?;
    let color_img = egui::ColorImage::from_rgba_unmultiplied(
        [img.width as usize, img.height as usize],
        &img.rgba,
    );
    Some(ctx.load_texture("replayo_logo", color_img, egui::TextureOptions::LINEAR))
}

fn spawn_update_check(
    shared: &Arc<SharedUpdateProgress>,
    channel: String,
    token: Option<String>,
    ctx: egui::Context,
) {
    let shared_c = Arc::clone(shared);
    shared_c.set(UpdateState::Checking);
    let _ = thread::Builder::new()
        .name("replayo-update-check".to_owned())
        .spawn(move || {
            let next = match check_for_updates(APP_VERSION, &channel, token.as_deref()) {
                Ok(Some(upd)) => UpdateState::Available(upd),
                Ok(None) => UpdateState::UpToDate,
                Err(err) => UpdateState::Failed(err),
            };
            shared_c.set(next);
            ctx.request_repaint();
        });
}

fn spawn_update_install(
    shared: &Arc<SharedUpdateProgress>,
    update: AvailableUpdate,
    token: Option<String>,
    ctx: egui::Context,
) {
    let shared_c = Arc::clone(shared);
    let version = update.version.clone();
    shared_c.set(UpdateState::Downloading {
        version: version.clone(),
        downloaded: 0,
        total: None,
    });
    let _ = thread::Builder::new()
        .name("replayo-update-install".to_owned())
        .spawn(move || {
            let prog_ctx = ctx.clone();
            let prog_shared = Arc::clone(&shared_c);
            let prog_ver = version.clone();
            let res = install_update_and_relaunch(&update, token.as_deref(), move |done, total| {
                prog_shared.set(UpdateState::Downloading {
                    version: prog_ver.clone(),
                    downloaded: done,
                    total,
                });
                prog_ctx.request_repaint();
            });
            match res {
                Ok(UpdateOutcome::PortableRelaunched | UpdateOutcome::MsiInstallerLaunched) => {
                    shared_c.set(UpdateState::ReadyToRestart { version });
                }
                Err(err) => {
                    shared_c.set(UpdateState::Failed(err));
                }
            }
            ctx.request_repaint();
        });
}

impl eframe::App for ReplayoApp {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        self.filmcraft.embedded_active = !self.show_splash && self.tab == AppTab::Editor;
        self.filmcraft.embedded_raw_input(ctx, raw_input);
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.filmcraft.embedded_logic(ctx);
        self.process_capture_events();
        self.process_update_state(ctx);

        if self.should_exit_for_update {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // Keep subtle UI animation responsive while recording/monitoring meters.
        ctx.request_repaint_after(Duration::from_millis(66));
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if self.show_splash {
            let update_state = self.update_shared.snapshot();
            self.render_update_splash(ui, &update_state);
            return;
        }

        let status = self.capture.status();
        let update_state = self.update_shared.snapshot();

        egui::Panel::left("replayo_nav_sidebar")
            .resizable(false)
            .exact_size(224.0)
            .frame(
                Frame::new()
                    .fill(BG_SIDEBAR)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .inner_margin(Margin::same(12)),
            )
            .show(ui, |ui| {
                self.render_sidebar(ui, &status, &update_state);
            });

        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG_VOID).inner_margin(Margin::same(14)))
            .show(ui, |ui| {
                self.render_toast(ui);
                match self.tab {
                    AppTab::Dashboard => {
                        if let Some(act) =
                            show_dashboard(ui, &mut self.dashboard_state, &self.library, &status)
                        {
                            self.handle_dashboard_action(act);
                        }
                    }
                    AppTab::Studio => {
                        if let Some(act) = show_capture_studio(
                            ui,
                            &mut self.studio_state,
                            &mut self.settings,
                            &status,
                        ) {
                            self.handle_studio_action(act);
                        }
                    }
                    AppTab::Editor => {
                        if let Some(act) =
                            show_editor_view(ui, frame, &mut self.filmcraft, &mut self.editor_state)
                        {
                            self.handle_editor_action(act);
                        }
                    }
                    AppTab::Settings => {
                        if let Some(act) = show_settings_view(
                            ui,
                            &mut self.settings_state,
                            &mut self.settings,
                            &self.studio_state.input_devices,
                            &update_state,
                            APP_VERSION,
                        ) {
                            self.handle_settings_action(ui.ctx(), act);
                        }
                    }
                }
            });
    }

    fn on_exit(&mut self) {
        self.filmcraft.embedded_on_exit();
        let _ = self.settings.save();
    }
}

impl ReplayoApp {
    fn process_capture_events(&mut self) {
        for ev in self.capture.drain_events() {
            match ev {
                CaptureEvent::ClipSaved(entry) => {
                    self.library.clips.insert(0, entry.clone());
                    self.dashboard_state.invalidate_clip(&entry.id);
                    let secs = (entry.duration_ms as f32) / 1000.0;
                    if self.settings.capture.open_editor_after_clip {
                        self.open_clip_in_editor(entry);
                    } else {
                        self.toast = Some(ToastNotice {
                            message: format!(
                                "Saved {} clip ({secs:.0}s) with V1 + 4 audio stems",
                                entry.game_name
                            ),
                            clip_to_open: Some(entry),
                            expires_at: Instant::now() + Duration::from_secs(9),
                            is_error: false,
                        });
                    }
                }
                CaptureEvent::RecordingSaved(entry) => {
                    self.library.clips.insert(0, entry.clone());
                    self.dashboard_state.invalidate_clip(&entry.id);
                    let secs = (entry.duration_ms as f32) / 1000.0;
                    self.toast = Some(ToastNotice {
                        message: format!(
                            "Recording saved: {} ({})",
                            entry.game_name,
                            format_duration(secs)
                        ),
                        clip_to_open: Some(entry),
                        expires_at: Instant::now() + Duration::from_secs(9),
                        is_error: false,
                    });
                }
                CaptureEvent::MicMutedChanged(muted) => {
                    self.toast = Some(ToastNotice {
                        message: if muted {
                            "Microphone muted".to_owned()
                        } else {
                            "Microphone unmuted".to_owned()
                        },
                        clip_to_open: None,
                        expires_at: Instant::now() + Duration::from_secs(3),
                        is_error: false,
                    });
                }
                CaptureEvent::Error(err) => {
                    self.toast = Some(ToastNotice {
                        message: format!("Capture error: {err}"),
                        clip_to_open: None,
                        expires_at: Instant::now() + Duration::from_secs(7),
                        is_error: true,
                    });
                }
                CaptureEvent::GameChanged(_) => {}
            }
        }
    }

    fn process_update_state(&mut self, ctx: &egui::Context) {
        let state = self.update_shared.snapshot();
        match &state {
            UpdateState::Available(upd) => {
                self.pending_update = Some(upd.clone());
                if self.show_splash
                    && self.settings.updates.auto_update
                    && !self.splash_install_triggered
                {
                    self.splash_install_triggered = true;
                    spawn_update_install(
                        &self.update_shared,
                        upd.clone(),
                        self.settings.updates.github_token.clone(),
                        ctx.clone(),
                    );
                }
            }
            UpdateState::UpToDate | UpdateState::Failed(_) => {
                if self.show_splash && self.splash_started.elapsed() >= Duration::from_millis(450) {
                    self.show_splash = false;
                }
            }
            UpdateState::ReadyToRestart { .. } => {
                self.should_exit_for_update = true;
            }
            UpdateState::Checking => {
                if self.show_splash && self.splash_started.elapsed() >= Duration::from_millis(1_800) {
                    self.show_splash = false;
                }
            }
            UpdateState::Idle | UpdateState::Downloading { .. } | UpdateState::Applying { .. } => {}
        }
    }

    fn render_update_splash(&mut self, ui: &mut egui::Ui, state: &UpdateState) {
        let channel = update_channel(&self.settings);
        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG_VOID))
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.25);
                    Frame::new()
                        .fill(BG_CARD)
                        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(14))
                        .inner_margin(Margin::same(28))
                        .show(ui, |ui| {
                            ui.set_width(360.0);
                            ui.vertical_centered(|ui| {
                                if let Some(tex) = &self.logo_tex {
                                    ui.image((tex.id(), Vec2::splat(76.0)));
                                    ui.add_space(10.0);
                                }
                                ui.label(RichText::new("REPLAYO").size(24.0).strong().color(TEXT_PRIMARY));
                                ui.label(
                                    RichText::new(format!("v{APP_VERSION}  •  {channel}"))
                                        .size(12.0)
                                        .color(TEXT_MUTED),
                                );
                                ui.add_space(16.0);

                                match state {
                                    UpdateState::Checking => {
                                        ui.spinner();
                                        ui.add_space(8.0);
                                        ui.label(RichText::new("Checking for instant updates...").color(TEXT_SECONDARY));
                                    }
                                    UpdateState::Available(upd) => {
                                        ui.label(
                                            RichText::new(format!("Update v{} ready!", upd.version))
                                                .strong()
                                                .color(ACCENT_CYAN),
                                        );
                                        ui.add_space(8.0);
                                        if ui
                                            .add(
                                                Button::new(RichText::new("Install & Relaunch").strong().color(Color32::WHITE))
                                                    .fill(ACCENT_GREEN)
                                                    .corner_radius(CornerRadius::same(7)),
                                            )
                                            .clicked()
                                        {
                                            spawn_update_install(
                                                &self.update_shared,
                                                upd.clone(),
                                                self.settings.updates.github_token.clone(),
                                                ui.ctx().clone(),
                                            );
                                        }
                                    }
                                    UpdateState::Downloading { version, downloaded, total } => {
                                        let pct = total
                                            .filter(|&t| t > 0)
                                            .map(|t| (*downloaded as f32) / (t as f32))
                                            .unwrap_or(0.0);
                                        ui.add(
                                            egui::ProgressBar::new(pct)
                                                .fill(ACCENT_VIOLET)
                                                .text(format!("Updating to v{version}...")),
                                        );
                                    }
                                    UpdateState::Applying { version }
                                    | UpdateState::ReadyToRestart { version } => {
                                        ui.spinner();
                                        ui.label(RichText::new(format!("Applying v{version}...")).color(ACCENT_GREEN));
                                    }
                                    UpdateState::UpToDate | UpdateState::Idle | UpdateState::Failed(_) => {
                                        ui.label(RichText::new("Starting Replayo Studio...").color(TEXT_SECONDARY));
                                    }
                                }

                                ui.add_space(16.0);
                                if ui
                                    .add(Button::new("Continue to App").fill(BG_ELEVATED).corner_radius(CornerRadius::same(7)))
                                    .clicked()
                                {
                                    self.show_splash = false;
                                }
                            });
                        });
                });
            });
    }

    fn render_sidebar(
        &mut self,
        ui: &mut egui::Ui,
        status: &CaptureStatus,
        update_state: &UpdateState,
    ) {
        ui.horizontal(|ui| {
            if let Some(tex) = &self.logo_tex {
                ui.image((tex.id(), Vec2::splat(34.0)));
            }
            ui.vertical(|ui| {
                ui.label(RichText::new("REPLAYO").size(16.5).strong().color(TEXT_PRIMARY));
                ui.label(RichText::new(format!("v{APP_VERSION}")).size(11.0).color(TEXT_MUTED));
            });
        });

        ui.add_space(12.0);
        // Live Game / Buffer pill card
        Frame::new()
            .fill(BG_CARD)
            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(9))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                let (state_lbl, col) = match status.mode {
                    CaptureMode::PlainRecording => ("RECORDING", ACCENT_CRIMSON),
                    CaptureMode::ReplayBuffering => ("BUFFERING", ACCENT_GREEN),
                    CaptureMode::Idle => ("PAUSED", ACCENT_AMBER),
                };
                pill_badge(ui, state_lbl, col);
                ui.add_space(4.0);
                let game_lbl = status
                    .target_override
                    .as_ref()
                    .map(|o| {
                        if o.title.trim().is_empty() {
                            o.exe_name.as_str()
                        } else {
                            o.title.as_str()
                        }
                    })
                    .or_else(|| status.detected_game.as_ref().map(|g| g.name.as_str()))
                    .unwrap_or("Desktop Target");
                ui.label(RichText::new(game_lbl).size(12.5).strong().color(TEXT_PRIMARY));
                let sub = match status.mode {
                    CaptureMode::PlainRecording => format!("Elapsed {}", format_duration(status.recording_secs)),
                    CaptureMode::ReplayBuffering => format!(
                        "{:.0}s / {}s ring",
                        status.buffer_secs, status.target_buffer_secs
                    ),
                    CaptureMode::Idle => "Buffer paused".to_owned(),
                };
                ui.label(RichText::new(sub).size(11.0).color(TEXT_MUTED));
            });

        ui.add_space(14.0);
        for (tab, label) in [
            (AppTab::Dashboard, "Clips & Library"),
            (AppTab::Studio, "Capture Studio"),
            (AppTab::Editor, "FilmCraft Editor"),
            (AppTab::Settings, "Settings"),
        ] {
            let active = self.tab == tab;
            let btn = Button::new(
                RichText::new(label)
                    .size(13.5)
                    .strong()
                    .color(if active { Color32::WHITE } else { TEXT_SECONDARY }),
            )
            .min_size(Vec2::new(ui.available_width(), 34.0))
            .fill(if active { ACCENT_VIOLET } else { Color32::TRANSPARENT })
            .corner_radius(CornerRadius::same(8));
            if ui.add(btn).clicked() {
                self.tab = tab;
            }
            ui.add_space(4.0);
        }

        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            if let Some(upd) = &self.pending_update {
                let text = match update_state {
                    UpdateState::Downloading { version, .. } => format!("Downloading v{version}..."),
                    _ => format!("Update v{} ready ->", upd.version),
                };
                if ui
                    .add(
                        Button::new(RichText::new(text).size(11.5).strong().color(Color32::WHITE))
                            .min_size(Vec2::new(ui.available_width(), 28.0))
                            .fill(ACCENT_GREEN)
                            .corner_radius(CornerRadius::same(7)),
                    )
                    .clicked()
                {
                    spawn_update_install(
                        &self.update_shared,
                        upd.clone(),
                        self.settings.updates.github_token.clone(),
                        ui.ctx().clone(),
                    );
                }
                ui.add_space(6.0);
            } else if self.just_updated {
                ui.label(RichText::new("Updated cleanly").size(11.0).color(ACCENT_GREEN));
            }

            let is_rec = matches!(status.mode, CaptureMode::PlainRecording);
            let rec_btn = Button::new(
                RichText::new(if is_rec {
                    format!("Stop Rec ({})", self.settings.capture.record_hotkey)
                } else {
                    format!("Record ({})", self.settings.capture.record_hotkey)
                })
                .strong()
                .color(Color32::WHITE),
            )
            .min_size(Vec2::new(ui.available_width(), 32.0))
            .fill(if is_rec { ACCENT_CRIMSON } else { BG_ELEVATED })
            .corner_radius(CornerRadius::same(8));
            if ui.add(rec_btn).clicked() {
                self.capture.toggle_recording();
            }
            ui.add_space(6.0);

            let clip_btn = Button::new(
                RichText::new(format!(
                    "Save {}s Clip ({})",
                    self.settings.capture.clip_duration_secs, self.settings.capture.clip_hotkey
                ))
                .strong()
                .color(Color32::WHITE),
            )
            .min_size(Vec2::new(ui.available_width(), 34.0))
            .fill(ACCENT_VIOLET)
            .corner_radius(CornerRadius::same(8));
            if ui.add(clip_btn).clicked() {
                self.capture.trigger_save_clip();
            }
        });
    }

    fn render_toast(&mut self, ui: &mut egui::Ui) {
        let Some(t) = &self.toast else {
            return;
        };
        if Instant::now() >= t.expires_at {
            self.toast = None;
            return;
        }
        let msg = t.message.clone();
        let is_err = t.is_error;
        let clip_opt = t.clip_to_open.clone();
        let mut open_clip = None;
        let mut dismiss = false;

        Frame::new()
            .fill(BG_CARD)
            .stroke(Stroke::new(1.0, if is_err { ACCENT_AMBER } else { ACCENT_CYAN }))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(msg)
                            .strong()
                            .color(if is_err { ACCENT_AMBER } else { TEXT_PRIMARY }),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Dismiss").clicked() {
                            dismiss = true;
                        }
                        if let Some(c) = clip_opt
                            && ui
                                .add(
                                    Button::new(RichText::new("Edit in FilmCraft").strong().color(Color32::WHITE))
                                        .fill(ACCENT_VIOLET),
                                )
                                .clicked()
                        {
                            open_clip = Some(c);
                        }
                    });
                });
            });
        ui.add_space(8.0);

        if let Some(c) = open_clip {
            self.open_clip_in_editor(c);
            self.toast = None;
        } else if dismiss {
            self.toast = None;
        }
    }

    fn open_clip_in_editor(&mut self, clip: ClipEntry) {
        match load_clip_into_filmcraft(&mut self.filmcraft, &mut self.editor_state, clip) {
            Ok(()) => self.tab = AppTab::Editor,
            Err(err) => {
                self.toast = Some(ToastNotice {
                    message: format!("Could not open clip in FilmCraft: {err}"),
                    clip_to_open: None,
                    expires_at: Instant::now() + Duration::from_secs(7),
                    is_error: true,
                });
            }
        }
    }

    fn handle_dashboard_action(&mut self, action: DashboardAction) {
        match action {
            DashboardAction::OpenInFilmcraft(clip) => self.open_clip_in_editor(*clip),
            DashboardAction::SaveClipNow => self.capture.trigger_save_clip(),
            DashboardAction::ToggleRecording => self.capture.toggle_recording(),
            DashboardAction::OpenCaptureStudio => self.tab = AppTab::Studio,
            DashboardAction::ToggleFavorite(id) => {
                let _ = self.library.toggle_favorite(&id);
            }
            DashboardAction::RenameClip(id, new_title) => {
                let _ = self.library.rename_clip(&id, new_title);
            }
            DashboardAction::DeleteClip(id) => {
                if self.library.delete_clip(&id).is_ok() {
                    self.dashboard_state.invalidate_clip(&id);
                }
            }
            DashboardAction::OpenFolder(path) => open_folder_in_os(&path),
            DashboardAction::RefreshLibrary => {
                self.library = ClipLibrary::scan(self.settings.clips_root());
            }
        }
    }

    fn handle_studio_action(&mut self, action: StudioAction) {
        match action {
            StudioAction::SaveClip => self.capture.trigger_save_clip(),
            StudioAction::ToggleRecording => self.capture.toggle_recording(),
            StudioAction::ToggleReplayBuffer(on) => self.capture.set_replay_enabled(on),
            StudioAction::ToggleMicMute => self.capture.toggle_mic_mute(),
            StudioAction::SetTargetOverride(win) => self.capture.set_target_override(win),
            StudioAction::RefreshWindows => {
                self.studio_state.visible_windows = self.capture.list_windows();
                self.studio_state.input_devices = self.capture.list_microphones();
            }
            StudioAction::SettingsChanged => {
                let _ = self.settings.save();
                self.capture.update_settings(self.settings.clone());
            }
        }
    }

    fn handle_editor_action(&mut self, action: EditorAction) {
        match action {
            EditorAction::BackToClips => self.tab = AppTab::Dashboard,
            EditorAction::ReloadCurrentClip => {
                if let Some(clip) = self.editor_state.active_clip.clone() {
                    self.open_clip_in_editor(clip);
                }
            }
            EditorAction::SaveFilmcraftProject => {
                let res = self.filmcraft.session.execute("file.save", json!({}));
                if res.is_err()
                    && let Some(path) = rfd::FileDialog::new()
                        .add_filter("FilmCraft Project", &["fcproj"])
                        .set_file_name("replayo-edit.fcproj")
                        .save_file()
                {
                    let _ = self
                        .filmcraft
                        .session
                        .execute("file.saveAs", json!({ "path": path }));
                }
            }
        }
    }

    fn handle_settings_action(&mut self, ctx: &egui::Context, action: SettingsAction) {
        match action {
            SettingsAction::Changed => {
                let _ = self.settings.save();
                self.capture.update_settings(self.settings.clone());
            }
            SettingsAction::BrowseClipsFolder => {
                if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                    self.settings.clips_dir = Some(folder.to_string_lossy().into_owned());
                    let _ = self.settings.save();
                    self.capture.update_settings(self.settings.clone());
                    self.library = ClipLibrary::scan(self.settings.clips_root());
                }
            }
            SettingsAction::ResetClipsFolder => {
                self.settings.clips_dir = None;
                let _ = self.settings.save();
                self.capture.update_settings(self.settings.clone());
                self.library = ClipLibrary::scan(self.settings.clips_root());
            }
            SettingsAction::CheckForUpdates => {
                let channel = update_channel(&self.settings);
                spawn_update_check(
                    &self.update_shared,
                    channel.to_owned(),
                    self.settings.updates.github_token.clone(),
                    ctx.clone(),
                );
            }
            SettingsAction::InstallAvailableUpdate => {
                if let Some(upd) = self.pending_update.clone() {
                    spawn_update_install(
                        &self.update_shared,
                        upd,
                        self.settings.updates.github_token.clone(),
                        ctx.clone(),
                    );
                }
            }
        }
    }
}

fn update_channel(settings: &ReplayoSettings) -> &'static str {
    if settings.updates.prereleases {
        "beta"
    } else {
        "stable"
    }
}

struct GpuFrameRenderer(filmcraft_gpu::ExportRenderer);

impl filmcraft_export::FrameRenderer for GpuFrameRenderer {
    fn render(
        &mut self,
        project: &filmcraft_project::Project,
        seq: filmcraft_project::ItemId,
        t: filmcraft_time::Tick,
        opts: filmcraft_render::RenderOptions,
        sources: &dyn filmcraft_render::SourceProvider,
    ) -> Option<filmcraft_render::Image> {
        self.0.render(project, seq, t, opts, sources)
    }

    fn caps(&self) -> filmcraft_render::plan::DeviceCaps {
        self.0.caps()
    }

    fn render_rgba8(
        &mut self,
        project: &filmcraft_project::Project,
        seq: filmcraft_project::ItemId,
        t: filmcraft_time::Tick,
        opts: filmcraft_render::RenderOptions,
        sources: &dyn filmcraft_render::SourceProvider,
    ) -> Option<(usize, usize, Vec<u8>)> {
        self.0.render_rgba8(project, seq, t, opts, sources)
    }
}

fn register_gpu_frame_renderer() {
    filmcraft_export::register_frame_renderer(|| {
        let renderer = filmcraft_gpu::ExportRenderer::new()?;
        Some(Box::new(GpuFrameRenderer(renderer)))
    });
}

fn local_offset(unix: i64) -> i32 {
    chrono::Local
        .timestamp_opt(unix, 0)
        .single()
        .map(|d| d.offset().local_minus_utc())
        .unwrap_or(0)
}

fn open_folder_in_os(path: &PathBuf) {
    #[cfg(windows)]
    let _ = Command::new("explorer").arg(path).spawn();
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = Command::new("xdg-open").arg(path).spawn();
}

#[allow(dead_code)]
fn _unused_align_anchor() -> Align2 {
    Align2::CENTER_CENTER
}
