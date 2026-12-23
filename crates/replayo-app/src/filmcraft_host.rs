//! Owns the embedded FilmCraft editor and creates it the first time it is needed. Its GPU
//! pipelines, codec probes, audio devices and worker threads cost seconds and a lot of memory, so
//! sessions that only record and clip never pay for them.

use std::panic::{AssertUnwindSafe, catch_unwind};

use craft::dialogs::service::FilePanels;
use eframe::egui_wgpu::RenderState;
use filmcraft_engine::Session;
use filmcraft_engine::autosave::AutosaveConfig;
use filmcraft_engine::settings::MemoryPrefs;
use filmcraft_ui_egui::FilmcraftApp;
use replayo_core::settings::{ThemePreference, app_data_dir};

use crate::{filmcraft_audio, filmcraft_audio_in, local_offset, theme_mode_str};

/// Decoded video FilmCraft may cache. Its own default (1 GiB) suits long projects of many sources;
/// this still holds several seconds of 1080p60, plenty for a clip.
const DECODED_VIDEO_BUDGET: usize = 384 << 20;
/// Composited monitor frames FilmCraft may cache, in place of its 768 MB default.
const MONITOR_CACHE_MB: u32 = 256;

/// Applies the decoder cache limit, which clip preview generation shares with the editor.
pub fn limit_decoder_memory() {
    filmcraft_codecs::set_frame_budget(DECODED_VIDEO_BUDGET);
}

pub struct FilmcraftHost {
    app: Option<Box<FilmcraftApp>>,
    panels: Option<FilePanels>,
    render_state: Option<RenderState>,
}

impl FilmcraftHost {
    pub fn new(panels: FilePanels, render_state: Option<RenderState>) -> Self {
        Self {
            app: None,
            panels: Some(panels),
            render_state,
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

    /// The editor, created now if this is its first use.
    pub fn open(&mut self, ctx: &egui::Context, theme: ThemePreference) -> &mut FilmcraftApp {
        let (panels, render_state) = (&mut self.panels, &mut self.render_state);
        self.app
            .get_or_insert_with(|| Box::new(create(ctx, theme, panels.take(), render_state.take())))
    }
}

fn create(
    ctx: &egui::Context,
    theme: ThemePreference,
    panels: Option<FilePanels>,
    render_state: Option<RenderState>,
) -> FilmcraftApp {
    let _hw_decoders = filmcraft_platform::register();
    limit_decoder_memory();

    let mut session = Session::default();
    let mut autosave_cfg = AutosaveConfig::new(app_data_dir().join("filmcraft_autosave"));
    autosave_cfg.local_offset = local_offset;
    let _ = session.start_autosave(autosave_cfg);
    if session.prefs.memory.frame_cache_mb == MemoryPrefs::default().frame_cache_mb {
        session.prefs.memory.frame_cache_mb = MONITOR_CACHE_MB;
    }
    session.voiceover.input = Some(Box::new(filmcraft_audio_in::CpalIn::new(
        &session.prefs.audio_hardware.device_class,
    )));
    session.memory_probe = Some(filmcraft_platform::memory::available_physical_memory);

    let mut app = FilmcraftApp::new_embedded(session, ctx);
    if let Some(panels) = panels {
        app = app.with_file_panels(panels);
    }
    app.disable_updates();
    app.set_embedded_theme_mode(theme_mode_str(theme));
    if let Some(rs) = render_state {
        app.set_wgpu(rs);
    }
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
