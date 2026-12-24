//! Replayo — Windows game clipping, separated Game/Discord/Other/Mic audio capture,
//! hover-to-scrub dashboard, instant self-updating, and bundled FilmCraft timeline editor.

#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]

mod capture_studio;
mod dashboard;
mod editor_graphics;
mod editor_view;
mod encoder_check;
mod filmcraft_audio;
mod filmcraft_audio_in;
mod filmcraft_host;
mod settings_view;
mod theme;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use chrono::TimeZone;
use craft::gpu::startup::{self, Mode};
use craft::platform::logs::{AppLogger, Filter, LogNames};
use eframe::egui_wgpu::WgpuSetup;
use egui::{Align2, Button, Color32, CornerRadius, Frame, Margin, RichText, Stroke, TextureHandle, Vec2};
use replayo_capture::audio_capture::{list_input_devices, prime_audio_host};
use replayo_capture::single_instance::{self, Launch};
use replayo_capture::{CaptureController, CaptureEvent, CaptureMode, CaptureStatus};
use replayo_core::library::{ClipEntry, ClipLibrary};
use replayo_core::settings::{
    ReplayoSettings, ThemePreference, app_data_dir, uninstaller_exe_path,
};
use replayo_updater::{
    AvailableUpdate, UpdateOutcome, UpdateState, check_for_updates, cleanup_after_update,
    install_update_and_relaunch,
};
use serde_json::json;

use crate::capture_studio::{CaptureStudioState, StudioAction, show_capture_studio};
use crate::dashboard::{DashboardAction, DashboardState, show_dashboard};
use crate::editor_view::{EditorAction, EditorHostState, load_clip_into_filmcraft, show_editor_view};
use crate::filmcraft_host::{FilmcraftHost, Opened, limit_decoder_memory};
use crate::settings_view::{SettingsAction, SettingsViewState, show_settings_view};
use crate::theme::{apply_theme_preference, format_duration, install_replayo_themes, palette};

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

/// Results of the disk and audio-device scans that run while the window is already on screen.
enum StartupScan {
    Library(ClipLibrary),
    Microphones(Vec<String>),
}

struct ReplayoApp {
    tab: AppTab,
    show_splash: bool,
    splash_started: Instant,
    splash_install_triggered: bool,
    settings: ReplayoSettings,
    library: ClipLibrary,
    capture: CaptureController,
    /// Pending startup scans; `None` once they are in or a newer library scan replaced them.
    startup_scan: Option<Receiver<StartupScan>>,
    filmcraft: FilmcraftHost,
    /// The clip the editor tab loads next.
    clip_to_edit: Option<ClipEntry>,
    /// The editor tab has painted its "opening" message, so creating the editor may block.
    editor_notice_shown: bool,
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
    let args: Vec<String> = std::env::args().collect();
    if encoder_check::run_child(&args) {
        return Ok(());
    }
    let logs_dir = app_data_dir().join("logs");
    craft::platform::logs::crash::install("Replayo", APP_VERSION, Some(logs_dir.clone()));

    let just_updated = args.iter().any(|a| a == "--updated");
    let _instance = match single_instance::claim(just_updated) {
        Launch::Start(guard) => guard,
        Launch::AlreadyRunning => return Ok(()),
    };
    start_log(&logs_dir);
    cleanup_after_update();
    let forced_mode = parse_graphics_arg(&args);

    limit_decoder_memory();
    start_font_catalog();

    let settings = ReplayoSettings::load();
    let _ = std::fs::create_dir_all(settings.clips_root());

    let modes = graphics_startup_modes(forced_mode);
    let mut last_err: Option<eframe::Error> = None;

    for mode in modes {
        let options = build_native_options(mode);
        let run_settings = settings.clone();
        match eframe::run_native(
            "Replayo",
            options,
            Box::new(move |cc| Ok(Box::new(create_replayo_app(cc, run_settings, just_updated)))),
        ) {
            Ok(()) => return Ok(()),
            Err(err) if startup::is_graphics_failure(&err) => {
                log::warn!("Graphics mode {} failed on startup: {err}", mode.name());
                craft::platform::logs::crash::record(&format!(
                    "Graphics mode {} failed on startup: {err}",
                    mode.name()
                ));
                last_err = Some(err);
            }
            Err(err) => {
                craft::platform::logs::crash::record(&format!("Fatal startup error: {err}"));
                show_startup_error_dialog(&err.to_string());
                return Err(err);
            }
        }
    }

    let err = last_err.unwrap_or_else(|| {
        eframe::Error::AppCreation(Box::new(std::io::Error::other(
            "No compatible graphics backend could be initialized.",
        )))
    });
    craft::platform::logs::crash::record(&format!(
        "All graphics startup modes failed: {err}"
    ));
    show_startup_error_dialog(&err.to_string());
    Err(err)
}

/// What `replayo.log` holds unless `RUST_LOG` says otherwise. The app's own crate is `Replayo`.
const LOG_FILTER: &str = "warn,Replayo*=info,replayo*=info,filmcraft*=info";

/// Writes `replayo.log`, and keeps the logs of the last two runs. A crash inside a driver leaves no
/// crash log, so the last lines here are what tells where it happened.
fn start_log(logs_dir: &Path) {
    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| LOG_FILTER.to_owned());
    let logger: &'static AppLogger = Box::leak(Box::new(AppLogger::new(
        LogNames::new("replayo"),
        Filter::parse(&filter),
        true,
    )));
    if log::set_logger(logger).is_err() {
        return;
    }
    log::set_max_level(Filter::parse(&filter).max());
    if let Err(err) = logger.attach_dir(logs_dir) {
        log::warn!("No log file: {err}");
    }
    log::info!("Replayo {APP_VERSION}");
}

/// Indexes the bundled fonts while the window and graphics device are being created. The editor
/// framework waits for it if it needs the catalog first.
fn start_font_catalog() {
    let start = || {
        filmcraft_ui_egui::framework::start_font_catalog(craft::font_catalog::app::AppFonts {
            dirs: vec![app_data_dir().join("Fonts")],
            ..Default::default()
        });
    };
    if thread::Builder::new()
        .name("replayo-font-catalog".to_owned())
        .spawn(start)
        .is_err()
    {
        start();
    }
}

/// Reads the clip library and lists microphones off the UI thread: a large or cloud-synced clips
/// folder and slow audio drivers must not hold back the window.
fn spawn_startup_scan(clips_root: PathBuf, ctx: egui::Context) -> Receiver<StartupScan> {
    let (tx, rx) = channel();
    let _ = thread::Builder::new()
        .name("replayo-startup-scan".to_owned())
        .spawn(move || {
            let _ = tx.send(StartupScan::Library(ClipLibrary::scan(clips_root)));
            ctx.request_repaint();
            let _ = tx.send(StartupScan::Microphones(list_input_devices()));
            ctx.request_repaint();
        });
    rx
}

fn parse_graphics_arg(args: &[String]) -> Option<Mode> {
    args.windows(2)
        .find(|w| w[0] == "--graphics")
        .and_then(|w| Mode::parse(&w[1]))
}

fn graphics_startup_modes(forced: Option<Mode>) -> Vec<Mode> {
    if let Some(m) = forced {
        return vec![m];
    }
    #[cfg(windows)]
    {
        // Prefer DX12 first on Windows to avoid buggy Vulkan ICDs and AMD OpenGL driver crashes,
        // then fall back to Default and Software (WARP) automatically.
        vec![Mode::Dx12, Mode::Default, Mode::Software]
    }
    #[cfg(not(windows))]
    {
        vec![Mode::Default, Mode::LowPower, Mode::Software]
    }
}

fn show_startup_error_dialog(detail: &str) {
    let log_hint = app_data_dir().join("logs");
    let _ = rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title("Replayo failed to start")
        .set_description(format!(
            "Replayo could not initialize its window or graphics device.\n\nDetails: {detail}\n\nCrash logs: {}",
            log_hint.display()
        ))
        .show();
}

fn build_native_options(mode: Mode) -> eframe::NativeOptions {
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
        startup::apply(setup, mode);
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
        craft::window::policy::TitleBarPref::System,
        craft::window::policy::CaptionFamily::Windows,
    )
}

fn theme_mode_str(pref: ThemePreference) -> &'static str {
    match pref {
        ThemePreference::System => "system",
        ThemePreference::Light => "light",
        ThemePreference::Dark => "dark",
    }
}

fn create_replayo_app(
    cc: &eframe::CreationContext<'_>,
    settings: ReplayoSettings,
    just_updated: bool,
) -> ReplayoApp {
    install_replayo_themes(&cc.egui_ctx, settings.theme);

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
    filmcraft_ui_egui::i18n::install_system_fonts(&cc.egui_ctx);

    cc.egui_ctx.on_end_pass(
        "display-color",
        Arc::new(|_| {
            filmcraft_platform::display_color::tag_windows_srgb();
        }),
    );

    if let Some(rs) = &cc.wgpu_render_state {
        let gpu = rs.adapter.get_info();
        log::info!("Graphics: {} ({}, {})", gpu.name, gpu.backend, gpu.driver_info);
        // wgpu panics on an uncaptured device error by default.
        rs.device.on_uncaptured_error(Arc::new(|err: eframe::wgpu::Error| {
            log::error!("GPU error: {err}");
        }));
    }

    prime_audio_host();
    let startup_scan = spawn_startup_scan(settings.clips_root(), cc.egui_ctx.clone());
    let library = ClipLibrary {
        root: settings.clips_root(),
        clips: Vec::new(),
    };
    let capture = CaptureController::start(settings.clone());
    let studio_state = CaptureStudioState {
        visible_windows: Vec::new(),
        input_devices: Vec::new(),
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
        startup_scan: Some(startup_scan),
        filmcraft: FilmcraftHost::new(panels, cc.wgpu_render_state.clone()),
        clip_to_edit: None,
        editor_notice_shown: false,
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
        let active = !self.show_splash && self.tab == AppTab::Editor;
        if let Some(editor) = self.filmcraft.opened() {
            editor.embedded_active = active;
            editor.embedded_raw_input(ctx, raw_input);
        } else {
            filmcraft_ui_egui::framework::before_input_without_editor(ctx);
        }
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        apply_theme_preference(ctx, self.settings.theme);
        self.filmcraft.set_theme(self.settings.theme);
        self.filmcraft.poll_graphics();
        if let Some(editor) = self.filmcraft.opened() {
            editor.embedded_logic(ctx);
        }
        self.poll_startup_scan();
        self.process_capture_events();
        self.process_update_state(ctx);

        if self.should_exit_for_update {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        craft::ui::shell::embed::logic(ctx, || craft::ui::shell::embed::CloseDecision::Close);
        // Keep subtle UI animation responsive while recording/monitoring meters.
        ctx.request_repaint_after(Duration::from_millis(66));
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        filmcraft_ui_egui::framework::before_ui(ui.ctx(), frame);
        let pal = palette(ui.ctx());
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
                    .fill(pal.bg_sidebar)
                    .stroke(Stroke::new(1.0, pal.border_subtle))
                    .inner_margin(Margin::same(12)),
            )
            .show(ui, |ui| {
                self.render_sidebar(ui, &status, &update_state);
            });

        egui::CentralPanel::default()
            .frame(Frame::new().fill(pal.bg_void).inner_margin(Margin::same(14)))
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
                        self.show_editor_tab(ui, frame);
                    }
                    AppTab::Settings => {
                        if let Some(act) = show_settings_view(
                            ui,
                            &mut self.settings_state,
                            &mut self.settings,
                            &status,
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
        self.filmcraft.on_exit();
        let _ = self.settings.save();
    }
}

impl ReplayoApp {
    fn poll_startup_scan(&mut self) {
        while let Some(Ok(scan)) = self.startup_scan.as_ref().map(Receiver::try_recv) {
            match scan {
                StartupScan::Library(mut found) => {
                    // Keep clips saved while the scan ran, listed once.
                    let mut clips = std::mem::take(&mut self.library.clips);
                    found
                        .clips
                        .retain(|c| clips.iter().all(|known| known.id != c.id));
                    clips.append(&mut found.clips);
                    self.library.clips = clips;
                }
                StartupScan::Microphones(names) => {
                    self.studio_state.input_devices = names;
                    self.startup_scan = None;
                }
            }
        }
    }

    fn rescan_library(&mut self) {
        // An unfinished startup scan of the old folder must not land on top of this one.
        if self.startup_scan.take().is_some() {
            self.studio_state.input_devices = self.capture.list_microphones();
        }
        self.library = ClipLibrary::scan(self.settings.clips_root());
    }

    /// The first visit creates the editor, which blocks for a moment: paint a notice first.
    fn show_editor_tab(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if self.filmcraft.opened().is_none() && !self.editor_notice_shown {
            self.editor_notice_shown = true;
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new("Opening FilmCraft Editor...")
                        .size(16.0)
                        .color(palette(ui.ctx()).text_secondary),
                );
            });
            ui.ctx().request_repaint();
            return;
        }
        if self.filmcraft.opened().is_none()
            && self.filmcraft.open(ui.ctx(), &mut self.settings) == Opened::GraphicsTurnedOff
        {
            let _ = self.settings.save();
            self.toast = Some(ToastNotice {
                message: "Replayo closed last time while FilmCraft was starting your graphics \
                          card, so FilmCraft now runs without it. You can turn it back on in \
                          Settings."
                    .to_owned(),
                clip_to_open: None,
                expires_at: Instant::now() + Duration::from_secs(20),
                is_error: true,
            });
        }
        if self.clip_to_edit.is_some() {
            self.filmcraft.watch_clip_start();
        }
        let Some(editor) = self.filmcraft.opened() else {
            return;
        };
        if let Some(clip) = self.clip_to_edit.take()
            && let Err(err) = load_clip_into_filmcraft(editor, &mut self.editor_state, clip)
        {
            self.tab = AppTab::Dashboard;
            self.toast = Some(ToastNotice {
                message: format!("Could not open clip in FilmCraft: {err}"),
                clip_to_open: None,
                expires_at: Instant::now() + Duration::from_secs(7),
                is_error: true,
            });
            return;
        }
        if let Some(act) = show_editor_view(ui, frame, editor, &mut self.editor_state) {
            self.handle_editor_action(act);
        }
    }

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
                        let stem_count = entry.stems.len();
                        self.toast = Some(ToastNotice {
                            message: format!(
                                "Saved {} clip ({secs:.0}s) with V1 + {stem_count} audio track(s)",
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
        let pal = palette(ui.ctx());
        let channel = update_channel(&self.settings);
        egui::CentralPanel::default()
            .frame(Frame::new().fill(pal.bg_void))
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.25);
                    Frame::new()
                        .fill(pal.bg_card)
                        .stroke(Stroke::new(1.0, pal.border_subtle))
                        .corner_radius(CornerRadius::same(14))
                        .inner_margin(Margin::same(28))
                        .show(ui, |ui| {
                            ui.set_width(360.0);
                            ui.vertical_centered(|ui| {
                                if let Some(tex) = &self.logo_tex {
                                    ui.image((tex.id(), Vec2::splat(76.0)));
                                    ui.add_space(10.0);
                                }
                                ui.label(
                                    RichText::new("REPLAYO")
                                        .size(24.0)
                                        .strong()
                                        .color(pal.text_primary),
                                );
                                ui.label(
                                    RichText::new(format!("v{APP_VERSION}  •  {channel}"))
                                        .size(12.0)
                                        .color(pal.text_muted),
                                );
                                ui.add_space(16.0);

                                match state {
                                    UpdateState::Checking => {
                                        ui.spinner();
                                        ui.add_space(8.0);
                                        ui.label(
                                            RichText::new("Checking for instant updates...")
                                                .color(pal.text_secondary),
                                        );
                                    }
                                    UpdateState::Available(upd) => {
                                        ui.label(
                                            RichText::new(format!("Update v{} ready!", upd.version))
                                                .strong()
                                                .color(pal.accent_cyan),
                                        );
                                        ui.add_space(8.0);
                                        if ui
                                            .add(
                                                Button::new(
                                                    RichText::new("Install & Relaunch")
                                                        .strong()
                                                        .color(Color32::WHITE),
                                                )
                                                .fill(pal.accent_green)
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
                                                .fill(pal.accent_violet)
                                                .text(format!("Updating to v{version}...")),
                                        );
                                    }
                                    UpdateState::Applying { version }
                                    | UpdateState::ReadyToRestart { version } => {
                                        ui.spinner();
                                        ui.label(
                                            RichText::new(format!("Applying v{version}..."))
                                                .color(pal.accent_green),
                                        );
                                    }
                                    UpdateState::UpToDate
                                    | UpdateState::Idle
                                    | UpdateState::Failed(_) => {
                                        ui.label(
                                            RichText::new("Starting Replayo Studio...")
                                                .color(pal.text_secondary),
                                        );
                                    }
                                }

                                ui.add_space(16.0);
                                if ui
                                    .add(
                                        Button::new(
                                            RichText::new("Continue to App")
                                                .color(pal.text_primary),
                                        )
                                        .fill(pal.bg_elevated)
                                        .stroke(Stroke::new(1.0, pal.border_subtle))
                                        .corner_radius(CornerRadius::same(7)),
                                    )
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
        let pal = palette(ui.ctx());
        ui.horizontal(|ui| {
            if let Some(tex) = &self.logo_tex {
                ui.image((tex.id(), Vec2::splat(34.0)));
            }
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("REPLAYO")
                        .size(16.5)
                        .strong()
                        .color(pal.text_primary),
                );
                ui.label(
                    RichText::new(format!("v{APP_VERSION}"))
                        .size(11.0)
                        .color(pal.text_muted),
                );
            });
        });

        ui.add_space(16.0);
        for (tab, label) in [
            (AppTab::Dashboard, "Clips & Library"),
            (AppTab::Studio, "Capture Studio"),
            (AppTab::Editor, "FilmCraft Editor"),
            (AppTab::Settings, "Settings"),
        ] {
            let active = self.tab == tab;
            let btn = Button::new(
                RichText::new(label).size(13.5).strong().color(if active {
                    Color32::WHITE
                } else {
                    pal.text_secondary
                }),
            )
            .min_size(Vec2::new(ui.available_width(), 34.0))
            .fill(if active {
                pal.accent_violet
            } else {
                Color32::TRANSPARENT
            })
            .corner_radius(CornerRadius::same(8));
            if ui.add(btn).clicked() {
                self.tab = tab;
                if tab == AppTab::Studio {
                    self.studio_state.visible_windows = self.capture.list_windows();
                }
            }
            ui.add_space(4.0);
        }

        self.render_sidebar_footer(ui, status, update_state);
    }

    fn render_sidebar_footer(
        &mut self,
        ui: &mut egui::Ui,
        status: &CaptureStatus,
        update_state: &UpdateState,
    ) {
        let pal = palette(ui.ctx());
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            let theme_btn = Button::new(
                RichText::new(format!("Theme: {}", self.settings.theme.label()))
                    .size(11.5)
                    .color(pal.text_secondary),
            )
            .min_size(Vec2::new(ui.available_width(), 28.0))
            .fill(pal.bg_card)
            .stroke(Stroke::new(1.0, pal.border_subtle))
            .corner_radius(CornerRadius::same(7));
            if ui.add(theme_btn).clicked() {
                self.settings.theme = self.settings.theme.next();
                apply_theme_preference(ui.ctx(), self.settings.theme);
                self.filmcraft.set_theme(self.settings.theme);
                let _ = self.settings.save();
            }
            ui.add_space(6.0);

            if let Some(upd) = &self.pending_update {
                let text = match update_state {
                    UpdateState::Downloading { version, .. } => {
                        format!("Downloading v{version}...")
                    }
                    _ => format!("Update v{} ready ->", upd.version),
                };
                if ui
                    .add(
                        Button::new(RichText::new(text).size(11.5).strong().color(Color32::WHITE))
                            .min_size(Vec2::new(ui.available_width(), 28.0))
                            .fill(pal.accent_green)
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
                ui.label(
                    RichText::new("Updated cleanly")
                        .size(11.0)
                        .color(pal.accent_green),
                );
            }

            let is_rec = matches!(status.mode, CaptureMode::PlainRecording);
            let (rec_fill, rec_text) = if is_rec {
                (pal.accent_crimson, Color32::WHITE)
            } else {
                (pal.bg_elevated, pal.text_primary)
            };
            let rec_btn = Button::new(
                RichText::new(if is_rec {
                    format!(
                        "Stop Rec {} ({})",
                        format_duration(status.recording_secs),
                        self.settings.capture.record_hotkey
                    )
                } else {
                    format!("Record ({})", self.settings.capture.record_hotkey)
                })
                .strong()
                .color(rec_text),
            )
            .min_size(Vec2::new(ui.available_width(), 32.0))
            .fill(rec_fill)
            .stroke(Stroke::new(1.0, pal.border_subtle))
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
            .fill(pal.accent_violet)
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
        let pal = palette(ui.ctx());
        let msg = t.message.clone();
        let is_err = t.is_error;
        let clip_opt = t.clip_to_open.clone();
        let mut open_clip = None;
        let mut dismiss = false;

        Frame::new()
            .fill(pal.bg_card)
            .stroke(Stroke::new(
                1.0,
                if is_err {
                    pal.accent_amber
                } else {
                    pal.accent_cyan
                },
            ))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                egui::Sides::new().shrink_left().wrap().show(
                    ui,
                    |ui| {
                        ui.label(RichText::new(msg).strong().color(if is_err {
                            pal.accent_amber
                        } else {
                            pal.text_primary
                        }))
                    },
                    |ui| {
                        if ui.small_button("Dismiss").clicked() {
                            dismiss = true;
                        }
                        if let Some(c) = clip_opt
                            && ui
                                .add(
                                    Button::new(
                                        RichText::new("Edit in FilmCraft")
                                            .strong()
                                            .color(Color32::WHITE),
                                    )
                                    .fill(pal.accent_violet),
                                )
                                .clicked()
                        {
                            open_clip = Some(c);
                        }
                    },
                );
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
        self.clip_to_edit = Some(clip);
        self.tab = AppTab::Editor;
    }

    fn handle_dashboard_action(&mut self, action: DashboardAction) {
        match action {
            DashboardAction::OpenInFilmcraft(clip) => self.open_clip_in_editor(*clip),
            DashboardAction::SaveClipNow => self.capture.trigger_save_clip(),
            DashboardAction::OpenCaptureStudio => {
                self.studio_state.visible_windows = self.capture.list_windows();
                self.tab = AppTab::Studio;
            }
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
                self.rescan_library();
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
                let Some(editor) = self.filmcraft.opened() else {
                    return;
                };
                let res = editor.session.execute("file.save", json!({}));
                if res.is_err() {
                    let projects_dir = self.settings.projects_root();
                    let _ = std::fs::create_dir_all(&projects_dir);
                    if let Some(path) = rfd::FileDialog::new()
                        .set_directory(&projects_dir)
                        .add_filter("FilmCraft Project", &["fcproj"])
                        .set_file_name("replayo-edit.fcproj")
                        .save_file()
                    {
                        let _ = editor
                            .session
                            .execute("file.saveAs", json!({ "path": path }));
                    }
                }
            }
        }
    }

    fn handle_settings_action(&mut self, ctx: &egui::Context, action: SettingsAction) {
        match action {
            SettingsAction::Changed => {
                apply_theme_preference(ctx, self.settings.theme);
                self.filmcraft.set_theme(self.settings.theme);
                let _ = self.settings.save();
                self.capture.update_settings(self.settings.clone());
            }
            SettingsAction::BrowseClipsFolder => {
                let current_dir = self.settings.clips_root();
                let mut dialog = rfd::FileDialog::new();
                if current_dir.exists() {
                    dialog = dialog.set_directory(&current_dir);
                }
                if let Some(folder) = dialog.pick_folder() {
                    let _ = std::fs::create_dir_all(&folder);
                    self.settings.clips_dir = Some(folder.to_string_lossy().into_owned());
                    let _ = self.settings.save();
                    self.capture.update_settings(self.settings.clone());
                    self.rescan_library();
                }
            }
            SettingsAction::OpenClipsFolder => {
                let dir = self.settings.clips_root();
                let _ = std::fs::create_dir_all(&dir);
                open_folder_in_os(&dir);
            }
            SettingsAction::ResetClipsFolder => {
                self.settings.clips_dir = None;
                let _ = self.settings.save();
                let dir = self.settings.clips_root();
                let _ = std::fs::create_dir_all(&dir);
                self.capture.update_settings(self.settings.clone());
                self.rescan_library();
            }
            SettingsAction::LaunchUninstaller => {
                if let Some(uninstaller) = uninstaller_exe_path() {
                    match Command::new(&uninstaller).spawn() {
                        Ok(_) => {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        Err(err) => {
                            self.toast = Some(ToastNotice {
                                message: format!("Could not launch Replayo Uninstaller: {err}"),
                                clip_to_open: None,
                                expires_at: Instant::now() + Duration::from_secs(7),
                                is_error: true,
                            });
                        }
                    }
                } else {
                    self.toast = Some(ToastNotice {
                        message: "Replayo Uninstaller is only available for MSI installations."
                            .to_owned(),
                        clip_to_open: None,
                        expires_at: Instant::now() + Duration::from_secs(5),
                        is_error: true,
                    });
                }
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
