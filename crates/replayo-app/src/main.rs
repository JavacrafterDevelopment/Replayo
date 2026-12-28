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
mod job_log;
mod log_file;
mod previews;
mod recording_encoder;
mod settings_view;
mod startup;
mod theme;
mod window_motion;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use chrono::TimeZone;
use craft::gpu::startup::{self as graphics_startup, Mode};
use eframe::egui_wgpu::WgpuSetup;
use egui::{Align2, Button, Color32, CornerRadius, Frame, Margin, RichText, Stroke, TextureHandle, Vec2};
use replayo_capture::audio_capture::{list_input_devices, log_audio_devices, prime_audio_host};
use replayo_capture::single_instance::{self, InstanceCommand, InstanceControl, Launch};
use replayo_capture::tray::{SystemTray, TrayAction};
use replayo_capture::{CaptureController, CaptureEvent, CaptureMode, CaptureStatus};
use replayo_core::bundle::append_clip_to_multiclip_session;
use replayo_core::library::{ClipEntry, ClipLibrary};
use replayo_core::settings::{
    ReplayoSettings, ThemePreference, app_data_dir, exports_dir, is_msi_install,
    is_portable_install, uninstaller_exe_path,
};
use replayo_capture::old_install::{NotRemoved, OldInstall};
use replayo_capture::splash::Splash;
use replayo_updater::{AvailableUpdate, UpdateState, check_for_updates, cleanup_after_update};
use serde_json::json;

use crate::capture_studio::{CaptureStudioState, StudioAction, show_capture_studio};
use crate::dashboard::{DashboardAction, DashboardState, show_dashboard};
use crate::editor_view::{
    EditorAction, EditorHostState, EditorMode, load_clip_into_filmcraft, open_multiclip_in_filmcraft,
    show_editor_view,
};
use crate::filmcraft_host::{FilmcraftHost, Opened, limit_decoder_memory};
use crate::previews::ClipPreviews;
use crate::settings_view::{SettingsAction, SettingsViewState, show_settings_view};
use crate::theme::{apply_theme_preference, format_duration, install_replayo_themes, palette};
use crate::window_motion::WindowMotion;

/// How often a running Replayo looks for updates.
const UPDATE_CHECK_INTERVAL: Duration = Duration::from_secs(3 * 60 * 60);
/// The user notices when the window does not react for this long.
const SLOW_FRAME: Duration = Duration::from_millis(500);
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

impl ToastNotice {
    fn log(&self) {
        let level = if self.is_error { log::Level::Warn } else { log::Level::Info };
        log::log!(level, "Message to the user: {}", self.message);
    }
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

/// Shared because a graphics mode that fails to start is followed by the next one.
type SharedSplash = Arc<Mutex<Option<Splash>>>;

/// What the main window needs to know about how this run began.
#[derive(Clone)]
struct StartedWith {
    splash: SharedSplash,
    problem: Option<String>,
    just_updated: bool,
    instance: InstanceControl,
}

enum PendingEditor {
    OpenSingleClip(Box<ClipEntry>),
    OpenMultiClip,
}

struct ReplayoApp {
    tab: AppTab,
    /// The tab the log last named.
    logged_tab: Option<AppTab>,
    /// The settings as the log last named them.
    logged_settings: BTreeMap<String, String>,
    /// When the frame that is being made was begun.
    frame_started: Instant,
    motion: WindowMotion,
    /// The start window, until this one has painted something.
    splash: SharedSplash,
    settings: ReplayoSettings,
    library: ClipLibrary,
    capture: CaptureController,
    /// Pending startup scans; `None` once they are in or a newer library scan replaced them.
    startup_scan: Option<Receiver<StartupScan>>,
    filmcraft: FilmcraftHost,
    /// Pending action to load when the Video Editor tab is ready.
    pending_editor: Option<PendingEditor>,
    /// The editor tab has painted its "opening" message, so creating the editor may block.
    editor_notice_shown: bool,
    previews: ClipPreviews,
    dashboard_state: DashboardState,
    studio_state: CaptureStudioState,
    editor_state: EditorHostState,
    settings_state: SettingsViewState,
    update_shared: Arc<SharedUpdateProgress>,
    pending_update: Option<AvailableUpdate>,
    next_update_check: Instant,
    toast: Option<ToastNotice>,
    logo_tex: Option<TextureHandle>,
    just_updated: bool,
    tray: SystemTray,
    instance: InstanceControl,
    hidden_to_tray: bool,
    hidden_at_frame: u64,
    allow_close: bool,
}

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().collect();
    if encoder_check::run_child(&args) {
        return Ok(());
    }
    if args.iter().any(|a| a == "--quit") {
        std::process::exit(single_instance::request_quit().exit_code());
    }
    let log = log_file::start();
    let logs_dir = log_file::dir();
    craft::platform::logs::crash::install("Replayo", APP_VERSION, Some(logs_dir.clone()));

    let reason = startup::Reason::from_args(&args);
    let instance = match single_instance::claim(reason.replaces_running_copy()) {
        Launch::Start(guard) => guard,
        Launch::AlreadyRunning => return Ok(()),
    };
    let instance_control = instance.control();
    if reason.replaces_running_copy() {
        // The other copy lets go of its log and its program file only as its process ends.
        std::thread::sleep(Duration::from_millis(500));
    }
    log.open(&logs_dir, APP_VERSION, reason.replaces_running_copy());
    log_start(&args);
    cleanup_after_update();
    let forced_mode = parse_graphics_arg(&args);

    let mut settings = ReplayoSettings::load();
    settings.log_changes(&mut BTreeMap::new());
    if is_msi_install()
        && settings.launch_at_startup
        && let Err(err) = replayo_capture::autostart::refresh_if_enabled(settings.launch_at_startup)
    {
        log::warn!("Could not refresh Windows startup entry: {err}");
    }
    let recording_problem = recording_encoder::turn_off_after_crash(&mut settings);
    let started_with = match startup::prepare(reason, &mut settings) {
        startup::Next::Open(splash, problem) => StartedWith {
            splash: Arc::new(Mutex::new(Some(splash))),
            problem: recording_problem.or(problem),
            just_updated: reason.updated,
            instance: instance_control.clone(),
        },
        startup::Next::Exit => {
            log_file::closed();
            return Ok(());
        }
    };
    if instance_control.poll_commands().contains(&InstanceCommand::Quit) {
        log::info!("Quit requested before opening the main window");
        log_file::closed();
        return Ok(());
    }

    limit_decoder_memory();
    start_font_catalog();
    let _ = std::fs::create_dir_all(settings.clips_root());

    let modes = graphics_startup_modes(forced_mode);
    let mut last_err: Option<eframe::Error> = None;

    for mode in modes {
        let options = build_native_options(mode);
        let run_settings = settings.clone();
        let started_with = started_with.clone();
        log::info!("Opening the window with graphics mode {}", mode.name());
        match eframe::run_native(
            "Replayo",
            options,
            Box::new(move |cc| Ok(Box::new(create_replayo_app(cc, run_settings, started_with)))),
        ) {
            Ok(()) => {
                log_file::closed();
                return Ok(());
            }
            Err(err) if graphics_startup::is_graphics_failure(&err) => {
                log::warn!("Graphics mode {} failed on startup: {err}", mode.name());
                craft::platform::logs::crash::record(&format!(
                    "Graphics mode {} failed on startup: {err}",
                    mode.name()
                ));
                last_err = Some(err);
            }
            Err(err) => {
                craft::platform::logs::crash::record(&format!("Fatal startup error: {err}"));
                log::error!("Replayo could not start: {err}");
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
    log::error!("No graphics mode works: {err}");
    show_startup_error_dialog(&err.to_string());
    Err(err)
}

/// Logs how this copy was started and on what computer.
fn log_start(args: &[String]) {
    log::info!("Started as {}", args.join(" "));
    log::info!(
        "{} copy, data in {}",
        if is_portable_install() { "Portable" } else { "Installed" },
        app_data_dir().display()
    );
    let described = thread::Builder::new()
        .name("replayo-computer".to_owned())
        .spawn(replayo_capture::system_info::log_computer);
    log_failure("The computer is not described", described);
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
            log_audio_devices();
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
        graphics_startup::apply(setup, mode);
        let base_desc = setup.device_descriptor.clone();
        setup.device_descriptor = Arc::new(move |adapter| {
            let mut desc = base_desc(adapter);
            desc.required_features |= filmcraft_gpu::optional_features(adapter);
            // wgpu's own choice reserves hundreds of megabytes ahead, for games.
            desc.memory_hints = eframe::wgpu::MemoryHints::MemoryUsage;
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
    started_with: StartedWith,
) -> ReplayoApp {
    install_replayo_themes(&cc.egui_ctx, settings.theme);
    window_motion::draw_nothing_for_moves(&cc.egui_ctx);
    #[cfg(windows)]
    window_motion::keep_picture_while_dragged(cc);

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
        log::info!(
            "Window drawn by: {} ({:?}, {}, driver {} {})",
            gpu.name,
            gpu.device_type,
            gpu.backend,
            gpu.driver,
            gpu.driver_info
        );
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
    recording_encoder::offer(&settings);
    let capture = CaptureController::start(settings.clone());
    let studio_state = CaptureStudioState {
        visible_windows: Vec::new(),
        input_devices: Vec::new(),
    };

    let logo_tex = load_logo_texture(&cc.egui_ctx);
    let update_shared = SharedUpdateProgress::new(UpdateState::Idle);
    let wake_ctx = cc.egui_ctx.clone();
    let tray = SystemTray::start(Arc::new(move || {
        wake_ctx.request_repaint();
    }));

    let StartedWith { splash, problem, just_updated, instance } = started_with;
    let wake_instance_ctx = cc.egui_ctx.clone();
    instance.set_wake(Arc::new(move || {
        wake_instance_ctx.request_repaint();
    }));
    let toast = if let Some(message) = problem {
        Some(ToastNotice {
            message,
            clip_to_open: None,
            expires_at: Instant::now() + Duration::from_secs(20),
            is_error: true,
        })
    } else if just_updated {
        Some(ToastNotice {
            message: format!("Replayo was updated to version {APP_VERSION}."),
            clip_to_open: None,
            expires_at: Instant::now() + Duration::from_secs(7),
            is_error: false,
        })
    } else {
        None
    };

    if let Some(toast) = &toast {
        toast.log();
    }
    let logged_settings = settings.for_log();

    ReplayoApp {
        tab: AppTab::Dashboard,
        logged_tab: None,
        logged_settings,
        frame_started: Instant::now(),
        motion: WindowMotion::default(),
        splash,
        settings,
        library,
        capture,
        startup_scan: Some(startup_scan),
        filmcraft: FilmcraftHost::new(panels, cc.wgpu_render_state.clone()),
        pending_editor: None,
        editor_notice_shown: false,
        previews: ClipPreviews::new(&cc.egui_ctx),
        dashboard_state: DashboardState::new(),
        studio_state,
        editor_state: EditorHostState::default(),
        settings_state: SettingsViewState::default(),
        update_shared,
        pending_update: None,
        next_update_check: Instant::now() + UPDATE_CHECK_INTERVAL,
        toast,
        logo_tex,
        just_updated,
        tray,
        instance,
        hidden_to_tray: false,
        hidden_at_frame: 0,
        allow_close: false,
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

impl eframe::App for ReplayoApp {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        if self.settings_state.hotkey_target.is_some() {
            // These keys become the hotkey, and must not press buttons meanwhile.
            raw_input
                .events
                .retain(|e| !matches!(e, egui::Event::Key { .. } | egui::Event::Text(_)));
        }
        let active = self.tab == AppTab::Editor;
        if let Some(editor) = self.filmcraft.opened() {
            editor.embedded_active = active;
            editor.embedded_raw_input(ctx, raw_input);
        } else {
            filmcraft_ui_egui::framework::before_input_without_editor(ctx);
        }
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.frame_started = Instant::now();
        if self.logged_tab != Some(self.tab) {
            log::info!("Showing {:?}", self.tab);
            self.logged_tab = Some(self.tab);
        }
        self.filmcraft.log_jobs();
        apply_theme_preference(ctx, self.settings.theme);
        self.filmcraft.set_theme(self.settings.theme);
        self.filmcraft.poll_graphics();
        if let Some(editor) = self.filmcraft.opened() {
            editor.embedded_logic(ctx);
        }
        self.filmcraft.rest_when_away(self.tab == AppTab::Editor && !self.hidden_to_tray);
        self.poll_tray_actions(ctx);
        self.poll_instance_commands(ctx);
        if self.hidden_to_tray && ctx.input(|i| i.viewport().focused == Some(true)) {
            self.hidden_to_tray = false;
        }
        self.poll_startup_scan();
        self.process_capture_events();
        self.process_update_state(ctx);
        self.poll_hotkey_recorder(ctx);
        let busy = self.is_busy_for_quit();
        self.instance.set_busy(busy);
        // The first frame is on screen by the second pass.
        if ctx.cumulative_frame_nr() > 0
            && let Ok(mut splash) = self.splash.lock()
        {
            *splash = None;
        }
        if !self.handle_close_request(ctx) {
            craft::ui::shell::embed::logic(ctx, || craft::ui::shell::embed::CloseDecision::Close);
        }
        self.motion.request_live_refresh(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if self.hidden_to_tray && ui.ctx().cumulative_frame_nr() > self.hidden_at_frame {
            self.hidden_to_tray = false;
        }
        filmcraft_ui_egui::framework::before_ui(ui.ctx(), frame);
        let pal = palette(ui.ctx());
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
                self.render_sidebar(ui, &status);
            });

        egui::CentralPanel::default()
            .frame(Frame::new().fill(pal.bg_void).inner_margin(Margin::same(14)))
            .show(ui, |ui| {
                self.render_toast(ui);
                match self.tab {
                    AppTab::Dashboard => {
                        if let Some(act) = show_dashboard(
                            ui,
                            &mut self.dashboard_state,
                            &mut self.previews,
                            &self.library,
                            &status,
                        ) {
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
        let took = self.frame_started.elapsed();
        if took > SLOW_FRAME {
            log::warn!("The window did not react for {} ms while showing {:?}", took.as_millis(), self.tab);
        }
    }

    fn on_exit(&mut self) {
        log::info!("The window was closed");
        self.filmcraft.on_exit();
        recording_encoder::on_exit();
        self.save_settings();
    }
}

impl ReplayoApp {
    fn save_settings(&mut self) {
        self.settings.log_changes(&mut self.logged_settings);
        if let Err(err) = self.settings.save() {
            log::error!("Settings not saved: {err}");
        }
    }

    fn is_busy_for_quit(&mut self) -> bool {
        self.capture.is_recording()
            || self.filmcraft.is_exporting()
            || self.filmcraft.has_unsaved_changes()
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        self.hidden_to_tray = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn force_exit(&mut self, ctx: &egui::Context) {
        self.allow_close = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn request_exit_guarded(&mut self, ctx: &egui::Context) {
        if self.capture.is_recording() {
            self.show_window(ctx);
            let answer = rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Warning)
                .set_title("Recording in Progress")
                .set_description(
                    "Replayo is currently recording. Stop and save the recording, then quit Replayo?",
                )
                .set_buttons(rfd::MessageButtons::YesNo)
                .show();
            if answer != rfd::MessageDialogResult::Yes {
                return;
            }
        } else if self.filmcraft.is_exporting() {
            self.show_window(ctx);
            let answer = rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Warning)
                .set_title("Export in Progress")
                .set_description(
                    "The Video Editor is still exporting a video. Quitting now will cancel the export. Quit anyway?",
                )
                .set_buttons(rfd::MessageButtons::YesNo)
                .show();
            if answer != rfd::MessageDialogResult::Yes {
                return;
            }
        } else if self.filmcraft.has_unsaved_changes() {
            self.show_window(ctx);
            let answer = rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Warning)
                .set_title("Unsaved Video Editor Changes")
                .set_description(
                    "Your Video Editor project has unsaved changes. Save before quitting Replayo?",
                )
                .set_buttons(rfd::MessageButtons::YesNoCancel)
                .show();
            match answer {
                rfd::MessageDialogResult::Yes => {
                    if !self.save_filmcraft_project() {
                        return;
                    }
                }
                rfd::MessageDialogResult::No => {}
                _ => return,
            }
        }
        self.force_exit(ctx);
    }

    fn poll_tray_actions(&mut self, ctx: &egui::Context) {
        for action in self.tray.poll_actions() {
            match action {
                TrayAction::Show => self.show_window(ctx),
                TrayAction::SaveClip => self.capture.trigger_save_clip(),
                TrayAction::ToggleRecording => self.capture.toggle_recording(),
                TrayAction::Quit => self.request_exit_guarded(ctx),
            }
        }
    }

    fn poll_instance_commands(&mut self, ctx: &egui::Context) {
        for cmd in self.instance.poll_commands() {
            match cmd {
                InstanceCommand::Show => self.show_window(ctx),
                InstanceCommand::Quit => self.request_exit_guarded(ctx),
            }
        }
    }

    fn handle_close_request(&mut self, ctx: &egui::Context) -> bool {
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        if !close_requested || self.allow_close {
            return false;
        }
        if should_minimize_to_tray(
            self.settings.minimize_to_tray,
            self.allow_close,
            self.hidden_to_tray,
        ) {
            log::info!("Closing the window hid Replayo to the system tray");
            self.hidden_to_tray = true;
            self.hidden_at_frame = ctx.cumulative_frame_nr();
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            true
        } else if self.is_busy_for_quit() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.request_exit_guarded(ctx);
            true
        } else {
            false
        }
    }

    fn show_toast(&mut self, toast: ToastNotice) {
        toast.log();
        self.toast = Some(toast);
    }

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
                    log::info!("Microphones: {}", names.join("; "));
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
                    RichText::new("Opening Video Editor...")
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
            self.save_settings();
            self.show_toast(ToastNotice {
                message: "Replayo closed last time while the Video Editor was starting your graphics \
                          card, so the Video Editor now runs without it. You can turn it back on in \
                          Settings."
                    .to_owned(),
                clip_to_open: None,
                expires_at: Instant::now() + Duration::from_secs(20),
                is_error: true,
            });
        }
        if matches!(self.pending_editor, Some(PendingEditor::OpenSingleClip(_))) {
            self.filmcraft.watch_clip_start();
        }
        let Some(editor) = self.filmcraft.opened() else {
            return;
        };
        if let Some(pending) = self.pending_editor.take() {
            let res = match pending {
                PendingEditor::OpenSingleClip(clip) => {
                    let clip_id = clip.id.clone();
                    let opened = load_clip_into_filmcraft(editor, &mut self.editor_state, *clip);
                    if opened.is_ok()
                        && let Some(entry) =
                            self.library.clips.iter_mut().find(|c| c.id == clip_id)
                    {
                        entry.has_saved_project = true;
                    }
                    opened
                }
                PendingEditor::OpenMultiClip => {
                    open_multiclip_in_filmcraft(editor, &mut self.editor_state)
                }
            };
            if let Err(err) = res {
                self.tab = AppTab::Dashboard;
                self.show_toast(ToastNotice {
                    message: format!("Could not open Video Editor: {err}"),
                    clip_to_open: None,
                    expires_at: Instant::now() + Duration::from_secs(7),
                    is_error: true,
                });
                return;
            }
        }
        if let Some(act) = show_editor_view(
            ui,
            frame,
            editor,
            &mut self.editor_state,
            &self.library,
            &mut self.previews,
        ) {
            self.handle_editor_action(act);
        }
    }

    fn process_capture_events(&mut self) {
        for ev in self.capture.drain_events() {
            match ev {
                CaptureEvent::ClipSaved(entry) => {
                    self.library.clips.insert(0, entry.clone());
                    self.previews.forget(&entry.id);
                    let secs = (entry.duration_ms as f32) / 1000.0;
                    let editor_busy =
                        self.filmcraft.is_exporting() || self.filmcraft.has_unsaved_changes();
                    if self.settings.capture.open_editor_after_clip && !editor_busy {
                        self.open_clip_in_editor(entry);
                    } else {
                        let stem_count = entry.stems.len();
                        self.show_toast(ToastNotice {
                            message: format!(
                                "Saved {} clip ({secs:.0}s) with {stem_count} separate audio tracks",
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
                    self.previews.forget(&entry.id);
                    let secs = (entry.duration_ms as f32) / 1000.0;
                    self.show_toast(ToastNotice {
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
                    self.show_toast(ToastNotice {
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
                    self.show_toast(ToastNotice {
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
        if let UpdateState::Available(update) = self.update_shared.snapshot() {
            self.pending_update = Some(update);
        }
        // Replayo often stays open for days.
        if self.settings.updates.auto_update
            && self.pending_update.is_none()
            && self.next_update_check <= Instant::now()
        {
            self.check_for_updates(ctx);
        }
    }

    fn check_for_updates(&mut self, ctx: &egui::Context) {
        self.next_update_check = Instant::now() + UPDATE_CHECK_INTERVAL;
        spawn_update_check(
            &self.update_shared,
            update_channel(&self.settings).to_owned(),
            self.settings.updates.github_token.clone(),
            ctx.clone(),
        );
    }

    /// Restarts to install the update that was found, unless that would interrupt something.
    fn restart_to_update(&mut self, ctx: &egui::Context) {
        log::info!("The user asks for the update");
        if self.capture.status().mode == CaptureMode::PlainRecording {
            self.show_error("Stop the recording first, then update.".to_owned());
            return;
        }
        if self.filmcraft.is_exporting() {
            self.show_error("The Video Editor is still exporting. Update when it has finished.".to_owned());
            return;
        }
        if self.filmcraft.has_unsaved_changes()
            && rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Warning)
                .set_title("Update Replayo")
                .set_description(
                    "The project in the Video Editor has changes that are not saved. Update without \
                     saving them?",
                )
                .set_buttons(rfd::MessageButtons::YesNo)
                .show()
                != rfd::MessageDialogResult::Yes
        {
            return;
        }
        match startup::restart(startup::UPDATE_NOW_ARG) {
            Ok(()) => self.force_exit(ctx),
            Err(err) => self.show_error(err),
        }
    }

    fn show_error(&mut self, message: String) {
        self.show_toast(ToastNotice {
            message,
            clip_to_open: None,
            expires_at: Instant::now() + Duration::from_secs(9),
            is_error: true,
        });
    }

    /// Follows the hotkey the user is pressing in Settings, until it is complete or they leave.
    fn poll_hotkey_recorder(&mut self, ctx: &egui::Context) {
        if self.settings_state.hotkey_target.is_none() {
            return;
        }
        if self.tab == AppTab::Settings {
            self.settings_state.recorder = self.capture.hotkeys().poll_recorder();
            // The window itself hears nothing of media keys.
            ctx.request_repaint_after(Duration::from_millis(50));
        } else {
            self.capture.hotkeys().cancel_recorder();
            self.settings_state.hotkey_target = None;
        }
    }

    fn render_sidebar(
        &mut self,
        ui: &mut egui::Ui,
        status: &CaptureStatus,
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
            (AppTab::Editor, "Video Editor"),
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
                pal.accent
            } else {
                Color32::TRANSPARENT
            })
            .corner_radius(CornerRadius::same(8));
            if ui.add(btn).clicked() {
                if tab == AppTab::Editor {
                    self.open_multiclip_editor();
                } else {
                    self.tab = tab;
                    if tab == AppTab::Studio {
                        self.studio_state.visible_windows = self.capture.list_windows();
                    }
                }
            }
            ui.add_space(4.0);
        }

        self.render_sidebar_footer(ui, status);
    }

    fn render_sidebar_footer(
        &mut self,
        ui: &mut egui::Ui,
        status: &CaptureStatus,
    ) {
        let pal = palette(ui.ctx());
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            if self.settings.minimize_to_tray {
                let quit_btn = Button::new(
                    RichText::new("Quit Replayo")
                        .size(11.5)
                        .color(pal.text_secondary),
                )
                .min_size(Vec2::new(ui.available_width(), 28.0))
                .fill(pal.bg_card)
                .stroke(Stroke::new(1.0, pal.border_subtle))
                .corner_radius(CornerRadius::same(7));
                if ui
                    .add(quit_btn)
                    .on_hover_text("Close Replayo completely instead of minimizing to the system tray")
                    .clicked()
                {
                    self.request_exit_guarded(ui.ctx());
                }
                ui.add_space(6.0);
            }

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
                self.save_settings();
            }
            ui.add_space(6.0);

            if let Some(upd) = &self.pending_update {
                let text = format!("Restart to update to v{}", upd.version);
                if ui
                    .add(
                        Button::new(RichText::new(text).size(11.5).strong().color(Color32::WHITE))
                            .min_size(Vec2::new(ui.available_width(), 28.0))
                            .fill(pal.accent_green)
                            .corner_radius(CornerRadius::same(7)),
                    )
                    .clicked()
                {
                    self.restart_to_update(ui.ctx());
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
            .fill(pal.accent)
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
                                        RichText::new("Edit in Video Editor")
                                            .strong()
                                            .color(Color32::WHITE),
                                    )
                                    .fill(pal.accent),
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

    fn mark_clip_saved_project(&mut self, clip_id: &str) {
        if let Some(entry) = self.library.clips.iter_mut().find(|c| c.id == clip_id) {
            entry.has_saved_project = true;
        }
    }

    fn confirm_replace_editor_project(&mut self, action_desc: &str) -> bool {
        if self.filmcraft.is_exporting() {
            self.show_error(
                "The Video Editor is still exporting. Wait for it to finish first.".to_owned(),
            );
            return false;
        }
        if !self.filmcraft.has_unsaved_changes() {
            return true;
        }
        let answer = rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Warning)
            .set_title("Unsaved Video Editor Changes")
            .set_description(format!(
                "Your current Video Editor project has unsaved changes. Save before {action_desc}?"
            ))
            .set_buttons(rfd::MessageButtons::YesNoCancel)
            .show();
        match answer {
            rfd::MessageDialogResult::Yes => self.save_filmcraft_project(),
            rfd::MessageDialogResult::No => true,
            _ => false,
        }
    }

    fn open_clip_in_editor(&mut self, clip: ClipEntry) {
        if !self.confirm_replace_editor_project("opening another clip") {
            return;
        }
        self.pending_editor = Some(PendingEditor::OpenSingleClip(Box::new(clip)));
        self.tab = AppTab::Editor;
    }

    fn open_multiclip_editor(&mut self) {
        if matches!(self.editor_state.mode, EditorMode::MultiClip)
            && self.editor_state.multiclip_initialized
        {
            self.tab = AppTab::Editor;
            return;
        }
        if !self.confirm_replace_editor_project("opening the Multi-Clip Video Editor") {
            return;
        }
        self.pending_editor = Some(PendingEditor::OpenMultiClip);
        self.tab = AppTab::Editor;
    }

    fn save_filmcraft_project(&mut self) -> bool {
        let Some(editor) = self.filmcraft.opened() else {
            return false;
        };
        let res = editor.session.execute("file.save", json!({}));
        let saved = if res.is_ok() {
            true
        } else {
            if let Err(err) = &res {
                log::info!("The project has no file to save to yet ({err})");
            }
            let projects_dir = self.settings.projects_root();
            let _ = std::fs::create_dir_all(&projects_dir);
            if let Some(path) = rfd::FileDialog::new()
                .set_directory(&projects_dir)
                .add_filter("Video Editor Project", &["fcproj"])
                .set_file_name("replayo-edit.fcproj")
                .save_file()
            {
                log::info!("Saving the project to {}", path.display());
                let saved = editor.session.execute("file.saveAs", json!({ "path": path }));
                let ok = saved.is_ok();
                log_failure("The project was not saved", saved);
                ok
            } else {
                false
            }
        };
        if saved
            && let Some(clip_id) = self.editor_state.active_single_clip().map(|c| c.id.clone())
        {
            self.mark_clip_saved_project(&clip_id);
        }
        saved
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
                log_failure("The clip was not marked", self.library.toggle_favorite(&id));
            }
            DashboardAction::RenameClip(id, new_title) => {
                log_failure("The clip was not renamed", self.library.rename_clip(&id, new_title));
            }
            DashboardAction::DeleteClip(id) => {
                match self.library.delete_clip(&id) {
                    Ok(()) => {
                        log::info!("Deleted {id}");
                        self.previews.forget(&id);
                    }
                    Err(err) => log::error!("{id} was not deleted: {err}"),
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
                self.save_settings();
                self.capture.update_settings(self.settings.clone());
            }
        }
    }

    fn handle_editor_action(&mut self, action: EditorAction) {
        match action {
            EditorAction::BackToClips => self.tab = AppTab::Dashboard,
            EditorAction::ReloadCurrentClip => {
                if let Some(clip) = self.editor_state.active_single_clip().cloned()
                    && self.confirm_replace_editor_project("reloading this clip")
                {
                    self.pending_editor = Some(PendingEditor::OpenSingleClip(Box::new(clip)));
                    self.tab = AppTab::Editor;
                }
            }
            EditorAction::SaveFilmcraftProject => {
                self.save_filmcraft_project();
            }
            EditorAction::NewMontage => {
                if self.confirm_replace_editor_project("starting a new montage") {
                    self.pending_editor = Some(PendingEditor::OpenMultiClip);
                }
            }
            EditorAction::AddClipToMontage(clip) => {
                let Some(editor) = self.filmcraft.opened() else {
                    return;
                };
                match append_clip_to_multiclip_session(&mut editor.session, &clip) {
                    Ok(()) => {
                        editor.sync_after_replayo_open();
                        self.editor_state.added_clips_count += 1;
                        let note = if clip.has_saved_project || clip.fcproj_path.exists() {
                            format!("Added \"{}\" with saved edits to timeline", clip.title)
                        } else {
                            format!("Added \"{}\" to timeline", clip.title)
                        };
                        self.show_toast(ToastNotice {
                            message: note,
                            clip_to_open: None,
                            expires_at: Instant::now() + Duration::from_secs(4),
                            is_error: false,
                        });
                    }
                    Err(err) => {
                        self.show_error(format!("Could not add \"{}\": {err}", clip.title));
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
                self.save_settings();
                self.capture.update_settings(self.settings.clone());
                recording_encoder::offer(&self.settings);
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
                    self.save_settings();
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
                self.save_settings();
                let dir = self.settings.clips_root();
                let _ = std::fs::create_dir_all(&dir);
                self.capture.update_settings(self.settings.clone());
                self.rescan_library();
            }
            SettingsAction::LaunchUninstaller => {
                if let Some(uninstaller) = uninstaller_exe_path() {
                    log::info!("Starting {}", uninstaller.display());
                    match Command::new(&uninstaller).spawn() {
                        Ok(_) => {
                            self.force_exit(ctx);
                        }
                        Err(err) => {
                            self.show_toast(ToastNotice {
                                message: format!("Could not launch Replayo Uninstaller: {err}"),
                                clip_to_open: None,
                                expires_at: Instant::now() + Duration::from_secs(7),
                                is_error: true,
                            });
                        }
                    }
                } else {
                    self.show_toast(ToastNotice {
                        message: "Replayo Uninstaller is only available for MSI installations."
                            .to_owned(),
                        clip_to_open: None,
                        expires_at: Instant::now() + Duration::from_secs(5),
                        is_error: true,
                    });
                }
            }
            SettingsAction::CheckForUpdates => {
                self.pending_update = None;
                self.check_for_updates(ctx);
            }
            SettingsAction::InstallAvailableUpdate => self.restart_to_update(ctx),
            SettingsAction::RecordHotkey(true) => self.capture.hotkeys().start_recorder(),
            SettingsAction::RecordHotkey(false) => self.capture.hotkeys().cancel_recorder(),
            SettingsAction::OpenExportsFolder => {
                let dir = exports_dir();
                let _ = std::fs::create_dir_all(&dir);
                open_folder_in_os(&dir);
            }
            SettingsAction::RemoveOldCopy => {
                match OldInstall::find().map_or(Ok(()), |old| old.remove()) {
                    Ok(()) => self.settings.old_copy_kept_in = None,
                    Err(NotRemoved::Declined) => {}
                    Err(NotRemoved::Failed(err)) => {
                        self.show_error(format!("The older copy was not removed: {err}"));
                    }
                }
                self.save_settings();
            }
            SettingsAction::ToggleLaunchAtStartup(enabled) => {
                if let Err(err) = replayo_capture::autostart::set_enabled(enabled) {
                    log::error!("Windows startup setting was not updated: {err}");
                    self.settings.launch_at_startup = !enabled;
                    self.show_error(format!("Could not update startup setting: {err}"));
                }
                self.save_settings();
            }
        }
    }
}

fn should_minimize_to_tray(
    minimize_to_tray: bool,
    allow_close: bool,
    already_hidden: bool,
) -> bool {
    minimize_to_tray && !allow_close && !already_hidden
}

fn log_failure<T, E: std::fmt::Display>(what: &str, result: Result<T, E>) {
    if let Err(err) = result {
        log::error!("{what}: {err}");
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
    let program = "explorer";
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(all(unix, not(target_os = "macos")))]
    let program = "xdg-open";
    let opened = Command::new(program).arg(path).spawn();
    log_failure(&format!("{} was not opened", path.display()), opened);
}

#[allow(dead_code)]
fn _unused_align_anchor() -> Align2 {
    Align2::CENTER_CENTER
}

#[cfg(test)]
mod tests {
    use super::should_minimize_to_tray;

    #[test]
    fn hides_to_tray_only_when_enabled_visible_and_not_forced_to_close() {
        assert!(!should_minimize_to_tray(false, false, false));
        assert!(should_minimize_to_tray(true, false, false));
        assert!(!should_minimize_to_tray(true, true, false));
        assert!(!should_minimize_to_tray(true, false, true));
    }
}
