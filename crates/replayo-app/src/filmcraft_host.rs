//! Owns the embedded FilmCraft editor and creates it the first time it is needed. Its GPU
//! pipelines, codec probes, audio devices and worker threads cost seconds and a lot of memory, so
//! sessions that only record and clip never pay for them.
//!
//! Everything that runs in a graphics driver is kept off the UI thread, and out of this process
//! where possible: a slow driver would freeze the window and a faulty one would close it.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use craft::dialogs::service::FilePanels;
use eframe::egui_wgpu::RenderState;
use filmcraft_engine::Session;
use filmcraft_engine::autosave::AutosaveConfig;
use filmcraft_engine::settings::MemoryPrefs;
use filmcraft_ui_egui::FilmcraftApp;
use replayo_core::filmstrip::free_decoders;
use replayo_core::settings::{ReplayoSettings, ThemePreference, app_data_dir, exports_dir};

use crate::editor_graphics::{self, Prepared, StartMark};
use crate::job_log::JobLog;
use crate::{
    encoder_check, filmcraft_audio, filmcraft_audio_in, local_offset, register_gpu_frame_renderer,
    theme_mode_str,
};

/// Decoded video FilmCraft may cache. Its own default (1 GiB) suits long projects of many sources;
/// this still holds several seconds of 1080p60, plenty for a clip.
const DECODED_VIDEO_BUDGET: usize = 384 << 20;
/// Composited monitor frames FilmCraft may cache, in place of its 768 MB default.
const MONITOR_CACHE_MB: u32 = 256;
/// How long the editor keeps its caches after another page was opened, for a quick look elsewhere.
const REST_AFTER: Duration = Duration::from_secs(5);

/// Applies the decoder cache limit, which clip preview generation shares with the editor.
pub fn limit_decoder_memory() {
    filmcraft_codecs::set_frame_budget(DECODED_VIDEO_BUDGET);
}

pub struct FilmcraftHost {
    app: Option<Box<FilmcraftApp>>,
    panels: Option<FilePanels>,
    render_state: Option<RenderState>,
    /// The preview's pipelines while they are being built. The preview uses the CPU until then.
    graphics: Option<Receiver<Prepared>>,
    graphics_mark: StartMark,
    /// The editor may use the graphics card in this run.
    uses_graphics: bool,
    jobs: JobLog,
    /// Since when another page is shown, and whether the editor's caches were freed since.
    away: Option<Instant>,
    resting: bool,
}

/// What the first visit to the editor found out.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Opened {
    Normally,
    /// Replayo closed while the editor was starting on the graphics card, so that is now off.
    GraphicsTurnedOff,
}

impl FilmcraftHost {
    pub fn new(panels: FilePanels, render_state: Option<RenderState>) -> Self {
        Self {
            app: None,
            panels: Some(panels),
            render_state,
            graphics: None,
            graphics_mark: StartMark::new(app_data_dir().join("editor-graphics-start")),
            uses_graphics: false,
            jobs: JobLog::default(),
            away: None,
            resting: false,
        }
    }

    /// The editor, if it has been opened in this run.
    pub fn opened(&mut self) -> Option<&mut FilmcraftApp> {
        self.app.as_deref_mut()
    }

    pub fn set_theme(&mut self, theme: ThemePreference) {
        if let Some(app) = self.opened() {
            app.set_embedded_theme_mode(theme_mode_str(theme));
        }
    }

    /// Creates the editor. Turns `editor_graphics` off in `settings` if it closed Replayo last time.
    pub fn open(&mut self, ctx: &egui::Context, settings: &mut ReplayoSettings) -> Opened {
        let failed = self.graphics_mark.take_failure() && settings.editor_graphics;
        if failed {
            settings.editor_graphics = false;
            log::error!("Replayo closed last time while the editor was starting on the graphics card");
        }
        self.uses_graphics = settings.editor_graphics;
        let started = Instant::now();
        log::info!(
            "Opening FilmCraft {}",
            if self.uses_graphics { "with the graphics card" } else { "without the graphics card" }
        );
        if self.uses_graphics {
            encoder_check::start();
            let _hw_decoders = filmcraft_platform::register();
            log::debug!("Hardware decoders registered after {} ms", started.elapsed().as_millis());
            register_gpu_frame_renderer();
            if let Some(render_state) = self.render_state.take() {
                let mark = self.graphics_mark.hold();
                self.graphics = Some(editor_graphics::build(render_state, mark, ctx.clone()));
            }
        }
        self.app = Some(Box::new(create(ctx, settings.theme, self.panels.take())));
        log::info!("FilmCraft is open after {} ms", started.elapsed().as_millis());
        if failed {
            Opened::GraphicsTurnedOff
        } else {
            Opened::Normally
        }
    }

    /// Hands the pipelines to the editor once they are built.
    pub fn poll_graphics(&mut self) {
        let Some(built) = self.graphics.as_ref().map(Receiver::try_recv) else {
            return;
        };
        match (built, &mut self.app) {
            (Ok(prepared), Some(app)) => {
                app.install_gpu(prepared);
                log::info!("FilmCraft's preview uses what was built from now on");
                self.graphics = None;
            }
            (Err(TryRecvError::Disconnected), _) => self.graphics = None,
            _ => {}
        }
    }

    /// A clip is about to be decoded and drawn, which is when a driver sees its first real work.
    pub fn watch_clip_start(&self) {
        if self.uses_graphics {
            self.graphics_mark.hold().settle_in_background();
        }
    }

    /// Logs exports and other work in the background.
    pub fn log_jobs(&mut self) {
        if let Some(app) = &self.app {
            self.jobs.follow(&app.session.jobs);
        }
    }

    pub fn is_exporting(&mut self) -> bool {
        self.opened().is_some_and(|app| {
            let running = |job: &filmcraft_engine::Job| {
                !job.progress.finished.load(std::sync::atomic::Ordering::Relaxed)
            };
            app.session.export_queue.is_active() || app.session.jobs.iter().any(running)
        })
    }

    /// Frees the editor's caches once the user has been on another page for a moment and nothing
    /// plays or exports. The project stays open; the caches fill again when it is shown.
    pub fn rest_when_away(&mut self, on_screen: bool) {
        if on_screen || self.app.is_none() {
            self.away = None;
            self.resting = false;
            return;
        }
        let away = *self.away.get_or_insert_with(Instant::now);
        if self.resting || away.elapsed() < REST_AFTER || self.is_exporting() {
            return;
        }
        self.resting = self.opened().is_some_and(FilmcraftApp::embedded_free_frames);
        if self.resting {
            filmcraft_export::release_idle_renderers();
            free_decoders();
            log::info!("FilmCraft is not on screen and freed its caches");
        }
    }

    pub fn has_unsaved_changes(&mut self) -> bool {
        self.opened().is_some_and(|app| app.session.is_dirty())
    }

    pub fn on_exit(&mut self) {
        if let Some(app) = self.opened() {
            app.embedded_on_exit();
        }
        self.graphics_mark.clear();
    }
}

/// Exports go to `Videos/Replayo` unless the user chose another folder in FilmCraft.
fn use_exports_folder(session: &mut Session) {
    let dir = exports_dir();
    let folder = &mut session.prefs.general.default_output_folder;
    if !folder.trim().is_empty() {
        return;
    }
    match std::fs::create_dir_all(&dir) {
        Ok(()) => *folder = dir.to_string_lossy().into_owned(),
        Err(err) => log::warn!("Exports do not go to {}: {err}", dir.display()),
    }
}

fn create(
    ctx: &egui::Context,
    theme: ThemePreference,
    panels: Option<FilePanels>,
) -> FilmcraftApp {
    limit_decoder_memory();

    let mut session = Session::default();
    let mut autosave_cfg = AutosaveConfig::new(app_data_dir().join("filmcraft_autosave"));
    autosave_cfg.local_offset = local_offset;
    if let Err(err) = session.start_autosave(autosave_cfg) {
        log::warn!("FilmCraft does not save automatically: {err}");
    }
    use_exports_folder(&mut session);
    if session.prefs.memory.frame_cache_mb == MemoryPrefs::default().frame_cache_mb {
        session.prefs.memory.frame_cache_mb = MONITOR_CACHE_MB;
    }
    session.voiceover.input = Some(Box::new(filmcraft_audio_in::CpalIn::new(
        &session.prefs.audio_hardware.device_class,
    )));
    session.memory_probe = Some(filmcraft_platform::memory::available_physical_memory);

    log::debug!("Creating FilmCraft's interface");
    let mut app = FilmcraftApp::new_embedded(session, ctx);
    log::debug!("Opening FilmCraft's sound output");
    if let Some(panels) = panels {
        app = app.with_file_panels(panels);
    }
    app.disable_updates();
    app.set_embedded_theme_mode(theme_mode_str(theme));
    if let Ok(audio_out) = catch_unwind(AssertUnwindSafe(filmcraft_audio::CpalOut::new)) {
        app.audio = Some(Box::new(audio_out));
    } else {
        log::warn!("Audio output initialization panicked; FilmCraft playback will run silently.");
    }
    let doc_rate = app
        .session
        .active_sequence()
        .map(|s| s.settings.sample_rate);
    let hw_prefs = app.session.prefs.audio_hardware.clone();
    if let Ok(scrub_out) =
        catch_unwind(AssertUnwindSafe(|| filmcraft_audio::CpalScrubOut::new(&hw_prefs, doc_rate)))
    {
        app.scrub_out = Some(Box::new(scrub_out));
    } else {
        log::warn!("Audio scrub initialization panicked; scrubbing will run silently.");
    }
    app
}
