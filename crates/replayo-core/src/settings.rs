use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Recording output resolution target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ResolutionPreset {
    Native,
    Uhd4k,
    Qhd1440p,
    #[default]
    Fhd1080p,
    Hd720p,
}

impl ResolutionPreset {
    pub const ALL: [ResolutionPreset; 5] = [
        ResolutionPreset::Native,
        ResolutionPreset::Uhd4k,
        ResolutionPreset::Qhd1440p,
        ResolutionPreset::Fhd1080p,
        ResolutionPreset::Hd720p,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ResolutionPreset::Native => "Native (Display / Game)",
            ResolutionPreset::Uhd4k => "4K (3840x2160)",
            ResolutionPreset::Qhd1440p => "1440p (2560x1440)",
            ResolutionPreset::Fhd1080p => "1080p (1920x1080)",
            ResolutionPreset::Hd720p => "720p (1280x720)",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            ResolutionPreset::Native => "Native",
            ResolutionPreset::Uhd4k => "2160p",
            ResolutionPreset::Qhd1440p => "1440p",
            ResolutionPreset::Fhd1080p => "1080p",
            ResolutionPreset::Hd720p => "720p",
        }
    }

    /// Resolves target dimensions given a captured source width/height, rounding to even dimensions for H.264.
    pub fn resolve(self, src_w: u32, src_h: u32) -> (u32, u32) {
        let sw = src_w.max(64);
        let sh = src_h.max(64);
        let target_h = match self {
            ResolutionPreset::Native => sh,
            ResolutionPreset::Uhd4k => 2160,
            ResolutionPreset::Qhd1440p => 1440,
            ResolutionPreset::Fhd1080p => 1080,
            ResolutionPreset::Hd720p => 720,
        };
        let out_h = (target_h.min(sh.max(target_h))).max(64) & !1;
        let scaled_w = ((sw as f64) * (out_h as f64) / (sh as f64)).round() as u32;
        let out_w = scaled_w.max(64) & !1;
        (out_w, out_h)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CaptureSettings {
    pub resolution: ResolutionPreset,
    pub fps: u32,
    pub video_bitrate_mbps: u32,
    /// Encode with the graphics card where that works, which leaves the processor to the game.
    pub graphics_encoder: bool,
    /// Keep the replay buffer in memory instead of in temporary files. Uses more RAM.
    pub buffer_in_memory: bool,
    /// Instant replay buffer window length in seconds. Defaults to 30 seconds.
    pub clip_duration_secs: u32,
    /// Global hotkey for saving the instant replay clip (e.g., "F8", "Ctrl+F+Z").
    pub clip_hotkey: String,
    /// Global hotkey for starting/stopping full plain recording (e.g., "F9", "Ctrl+F9").
    pub record_hotkey: String,
    /// Global hotkey for muting/unmuting the microphone track (e.g., "F10").
    pub mic_mute_hotkey: String,
    /// Display/monitor index to capture when no specific game monitor is selected.
    pub monitor_index: usize,
    /// Automatically keep the rolling replay buffer active when Replayo starts or detects a game.
    pub auto_start_replay_buffer: bool,
    /// Only buffer while a recognized game is open (otherwise buffer desktop/monitor too).
    pub only_buffer_when_game_open: bool,
    /// Immediately switch into the bundled FilmCraft editor after saving a clip.
    pub open_editor_after_clip: bool,
    /// Show desktop/overlay chime or toast confirmation when clipping.
    pub clip_sound_feedback: bool,
    /// Show a notice at the top right of the screen when the clip hotkey was pressed.
    pub clip_overlay: bool,
}

impl Default for CaptureSettings {
    fn default() -> Self {
        Self {
            resolution: ResolutionPreset::Fhd1080p,
            fps: 60,
            video_bitrate_mbps: 24,
            graphics_encoder: true,
            buffer_in_memory: false,
            clip_duration_secs: 30,
            clip_hotkey: "F8".into(),
            record_hotkey: "F9".into(),
            mic_mute_hotkey: "F10".into(),
            monitor_index: 0,
            auto_start_replay_buffer: true,
            only_buffer_when_game_open: false,
            open_editor_after_clip: false,
            clip_sound_feedback: true,
            clip_overlay: true,
        }
    }
}

impl CaptureSettings {
    /// About how many megabytes a full replay buffer with these settings holds: the video at its
    /// bitrate and four stereo sound tracks. With [`Self::buffer_in_memory`] all of it is RAM.
    pub fn buffer_memory_mb(&self) -> u32 {
        const SOUND_BYTES_A_SECOND: u64 = 4 * 48_000 * 2 * 2;
        // Old video goes a keyframe group at a time, so a little more than the clip is kept.
        let secs = u64::from(self.clip_duration_secs) + 3;
        let video = u64::from(self.video_bitrate_mbps) * 1_000_000 / 8;
        ((video + SOUND_BYTES_A_SECOND) * secs).div_ceil(1 << 20) as u32
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AudioTrackSettings {
    /// Separate detected game audio onto Track A1.
    pub separate_game_audio: bool,
    /// Separate Discord / voice chat apps onto Track A2.
    pub separate_discord_audio: bool,
    /// Capture remaining system/desktop audio onto Track A3.
    pub separate_other_audio: bool,
    /// Capture microphone input onto Track A4.
    pub capture_microphone: bool,
    /// Selected microphone input device name (`None` = system default).
    pub mic_device: Option<String>,
    /// Selected playback device name (`None` = system default render device).
    pub output_device: Option<String>,
    /// Process names treated as Discord / voice chat (routed into Track A2).
    pub discord_processes: Vec<String>,
    /// Track gain defaults in dB.
    pub game_gain_db: f32,
    pub discord_gain_db: f32,
    pub other_gain_db: f32,
    pub mic_gain_db: f32,
    /// Mic muted flag (toggleable via hotkey or Capture Studio).
    pub mic_muted: bool,
}

impl Default for AudioTrackSettings {
    fn default() -> Self {
        Self {
            separate_game_audio: true,
            separate_discord_audio: true,
            separate_other_audio: true,
            capture_microphone: true,
            mic_device: None,
            output_device: None,
            discord_processes: vec![
                "Discord.exe".into(),
                "DiscordPTB.exe".into(),
                "DiscordCanary.exe".into(),
                "vesktop.exe".into(),
                "TeamSpeak.exe".into(),
                "ts3client_win64.exe".into(),
            ],
            game_gain_db: 0.0,
            discord_gain_db: 0.0,
            other_gain_db: 0.0,
            mic_gain_db: 0.0,
            mic_muted: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CustomGameRule {
    pub name: String,
    pub exe_name: String,
    /// If true, never treat this executable as a game.
    pub ignore: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct UpdateSettings {
    pub auto_update: bool,
    pub check_every: String,
    pub prereleases: bool,
    pub last_check: Option<u64>,
    /// Optional GitHub PAT if checking releases on a private fork/repository without Launcher.
    pub github_token: Option<String>,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            auto_update: true,
            check_every: "auto".into(),
            prereleases: false,
            last_check: None,
            github_token: None,
        }
    }
}

/// Application color theme preference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThemePreference {
    #[default]
    System,
    Dark,
    Light,
}

impl ThemePreference {
    pub const ALL: [ThemePreference; 3] = [
        ThemePreference::System,
        ThemePreference::Light,
        ThemePreference::Dark,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ThemePreference::System => "Follow System",
            ThemePreference::Light => "Light",
            ThemePreference::Dark => "Dark",
        }
    }

    pub fn next(self) -> Self {
        match self {
            ThemePreference::System => ThemePreference::Light,
            ThemePreference::Light => ThemePreference::Dark,
            ThemePreference::Dark => ThemePreference::System,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ReplayoSettings {
    pub capture: CaptureSettings,
    pub audio: AudioTrackSettings,
    pub custom_games: Vec<CustomGameRule>,
    pub updates: UpdateSettings,
    /// Color theme preference: Follow System (default), Light, or Dark.
    pub theme: ThemePreference,
    /// Directory where clips, recordings, WAV stems, and `.fcproj` files are stored.
    pub clips_dir: Option<String>,
    /// Let the FilmCraft editor use the graphics card for its preview, decoding and export.
    pub editor_graphics: bool,
    /// Minimize Replayo to the Windows system tray (notification area) instead of exiting when pressing X.
    #[serde(alias = "minimizeToTaskbar")]
    pub minimize_to_tray: bool,
    /// Launch Replayo automatically when Windows starts (MSI installs only).
    pub launch_at_startup: bool,
    /// The version in which the user kept the copy that older versions installed for all users.
    pub old_copy_kept_in: Option<String>,
    /// Show the onboarding / quick guide banner on the Dashboard.
    pub show_welcome_banner: bool,
}

impl Default for ReplayoSettings {
    fn default() -> Self {
        Self {
            capture: CaptureSettings::default(),
            audio: AudioTrackSettings::default(),
            custom_games: Vec::new(),
            updates: UpdateSettings::default(),
            theme: ThemePreference::System,
            clips_dir: None,
            editor_graphics: true,
            minimize_to_tray: true,
            launch_at_startup: false,
            old_copy_kept_in: None,
            show_welcome_banner: true,
        }
    }
}

impl ReplayoSettings {
    pub fn clips_root(&self) -> PathBuf {
        self.clips_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(default_clips_dir)
    }

    /// Folder where FilmCraft projects and clip bundles are stored by default.
    /// Defaults to `Documents/Replayo` for MSI installs (or user-configured location).
    pub fn projects_root(&self) -> PathBuf {
        self.clips_root()
    }

    pub fn load() -> Self {
        let path = settings_path();
        let raw = match fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(err) => {
                log::info!("No settings in {} ({err}); using the defaults", path.display());
                return Self::default();
            }
        };
        match serde_json::from_str(&raw) {
            Ok(settings) => {
                log::info!("Settings read from {}", path.display());
                settings
            }
            Err(err) => {
                log::error!("Settings in {} are not readable ({err}); using the defaults", path.display());
                Self::default()
            }
        }
    }

    /// All settings by name for the log, without the user's GitHub token.
    pub fn for_log(&self) -> BTreeMap<String, String> {
        fn collect(name: &str, value: &Value, out: &mut BTreeMap<String, String>) {
            if let Value::Object(fields) = value {
                for (field, value) in fields {
                    let name = if name.is_empty() { field.clone() } else { format!("{name}.{field}") };
                    collect(&name, value, out);
                }
            } else {
                out.insert(name.to_owned(), value.to_string());
            }
        }
        let mut hidden = self.clone();
        if let Some(token) = &mut hidden.updates.github_token {
            *token = "(hidden)".to_owned();
        }
        let mut out = BTreeMap::new();
        collect("", &serde_json::to_value(&hidden).unwrap_or_default(), &mut out);
        out
    }

    /// Logs the settings that differ from those in `before`, which it updates.
    pub fn log_changes(&self, before: &mut BTreeMap<String, String>) {
        let now = self.for_log();
        for (name, value) in &now {
            match before.get(name) {
                Some(old) if old == value => {}
                Some(old) => log::info!("Setting {name} changed from {old} to {value}"),
                None => log::info!("Setting {name} is {value}"),
            }
        }
        *before = now;
    }

    pub fn save(&self) -> Result<(), String> {
        let path = settings_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
        let body = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, body).map_err(|e| format!("failed to write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, &path).map_err(|e| format!("failed to save {}: {e}", path.display()))
    }
}

/// Marker file placed inside the MSI installation directory by `Replayo.wxs`.
pub const MSI_INSTALL_MARKER: &str = "msi-install.marker";

/// Dedicated Windows uninstaller executable installed alongside `Replayo.exe` by the MSI.
pub const UNINSTALLER_EXE_NAME: &str = "Replayo-Uninstaller.exe";

/// Directory containing the running Replayo executable.
pub fn app_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Returns true when `dir` represents a Windows MSI installation rather than a portable zip folder.
pub fn is_msi_install_in_dir(dir: &Path) -> bool {
    if dir.join(MSI_INSTALL_MARKER).exists() || dir.join(UNINSTALLER_EXE_NAME).exists() {
        return true;
    }
    if dir.join("launcher-manifest.json").exists() || dir.join("portable.txt").exists() {
        return false;
    }
    !is_dir_writable(dir)
}

/// True when Replayo was installed via the Windows MSI installer (even if launched as Administrator).
pub fn is_msi_install() -> bool {
    is_msi_install_in_dir(&app_dir())
}

/// True when running from a writable portable folder (such as Javacrafter Launcher) rather than a
/// Windows MSI installation.
pub fn is_portable_install() -> bool {
    !is_msi_install()
}

/// Returns the path to `Replayo-Uninstaller.exe` if present next to the running executable.
pub fn uninstaller_exe_path() -> Option<PathBuf> {
    let candidate = app_dir().join(UNINSTALLER_EXE_NAME);
    candidate.exists().then_some(candidate)
}

fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(".replayo_write_probe");
    if fs::write(&probe, b"").is_ok() {
        let _ = fs::remove_file(&probe);
        true
    } else {
        false
    }
}

/// Application data directory (`<exe_dir>/data` for portable installs, `%LOCALAPPDATA%/Replayo` for MSI installs).
pub fn app_data_dir() -> PathBuf {
    let exe_dir = app_dir();
    if is_portable_install() {
        return exe_dir.join("data");
    }
    dirs::data_local_dir()
        .unwrap_or(exe_dir)
        .join("Replayo")
}

pub fn settings_path() -> PathBuf {
    app_data_dir().join("settings.json")
}

/// Resolves the default clips and projects directory for a given install mode and Documents root.
pub fn default_clips_dir_for(is_msi: bool, document_dir: Option<PathBuf>, app_data: PathBuf) -> PathBuf {
    if !is_msi {
        return app_data.join("clips");
    }
    document_dir.unwrap_or(app_data).join("Replayo")
}

/// Default folder where Replayo stores captured clips, recordings, and multi-track FilmCraft projects.
/// MSI installations default to `Documents/Replayo`; portable installs default to `<exe_dir>/data/clips`.
pub fn default_clips_dir() -> PathBuf {
    default_clips_dir_for(
        is_msi_install(),
        dirs::document_dir().or_else(dirs::home_dir),
        app_data_dir(),
    )
}

/// Folder for videos exported from FilmCraft: `Videos/Replayo`.
pub fn exports_dir() -> PathBuf {
    dirs::video_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join("Videos")))
        .unwrap_or_else(app_data_dir)
        .join("Replayo")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_tells_settings_apart_and_never_shows_the_token() {
        let mut settings = ReplayoSettings::default();
        settings.updates.github_token = Some("ghp_secret".into());
        let mut known = settings.for_log();
        assert_eq!(known["capture.fps"], "60");
        assert!(!format!("{known:?}").contains("ghp_secret"));
        settings.capture.fps = 30;
        settings.log_changes(&mut known);
        assert_eq!(known["capture.fps"], "30");
    }

    #[test]
    fn default_clip_buffer_is_30_seconds() {
        let settings = ReplayoSettings::default();
        assert_eq!(settings.capture.clip_duration_secs, 30);
        assert_eq!(settings.capture.fps, 60);
        assert!(settings.audio.separate_game_audio);
        assert!(settings.audio.separate_discord_audio);
        assert!(settings.audio.separate_other_audio);
        assert!(settings.audio.capture_microphone);
    }

    #[test]
    fn the_buffer_is_on_disk_unless_asked_and_its_size_is_known() {
        let capture = CaptureSettings::default();
        assert!(!capture.buffer_in_memory);
        assert_eq!(capture.buffer_memory_mb(), 119);
        let large = CaptureSettings { video_bitrate_mbps: 80, clip_duration_secs: 180, ..capture };
        assert_eq!(large.buffer_memory_mb(), 1880);
    }

    #[test]
    fn resolution_presets_preserve_aspect_and_even_dimensions() {
        assert_eq!(ResolutionPreset::Fhd1080p.resolve(2560, 1440), (1920, 1080));
        assert_eq!(ResolutionPreset::Hd720p.resolve(1920, 1080), (1280, 720));
        assert_eq!(ResolutionPreset::Native.resolve(2560, 1440), (2560, 1440));
        assert_eq!(ResolutionPreset::Uhd4k.resolve(1920, 1080), (3840, 2160));
        let (w, h) = ResolutionPreset::Fhd1080p.resolve(3440, 1440);
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
    }

    #[test]
    fn msi_marker_overrides_writable_dir_and_uses_documents_replayo() {
        let dir = std::env::temp_dir().join(format!("replayo_msi_detect_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        assert!(!is_msi_install_in_dir(&dir), "writable dir without marker is portable");
        fs::write(dir.join(MSI_INSTALL_MARKER), "mode=msi\n").unwrap();
        assert!(is_msi_install_in_dir(&dir), "marker forces MSI mode even when writable");

        let docs = PathBuf::from("/Users/Gamer/Documents");
        let app_data = PathBuf::from("/Users/Gamer/AppData/Local/Replayo");
        assert_eq!(
            default_clips_dir_for(true, Some(docs), app_data.clone()),
            PathBuf::from("/Users/Gamer/Documents/Replayo")
        );
        assert_eq!(
            default_clips_dir_for(false, Some(PathBuf::from("/Users/Gamer/Documents")), app_data),
            PathBuf::from("/Users/Gamer/AppData/Local/Replayo/clips")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn theme_preference_defaults_to_system_and_roundtrips() {
        let settings = ReplayoSettings::default();
        assert_eq!(settings.theme, ThemePreference::System);
        assert_eq!(ThemePreference::System.next(), ThemePreference::Light);
        assert_eq!(ThemePreference::Light.next(), ThemePreference::Dark);
        assert_eq!(ThemePreference::Dark.next(), ThemePreference::System);

        let raw = serde_json::to_string(&settings).unwrap();
        let parsed: ReplayoSettings = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed.theme, ThemePreference::System);
    }

    #[test]
    fn startup_and_minimize_settings_defaults_and_legacy_alias() {
        let defaults = ReplayoSettings::default();
        assert!(defaults.minimize_to_tray);
        assert!(!defaults.launch_at_startup);

        let disabled = ReplayoSettings {
            minimize_to_tray: false,
            launch_at_startup: true,
            ..defaults
        };
        let raw = serde_json::to_string(&disabled).unwrap();
        let round_tripped: ReplayoSettings = serde_json::from_str(&raw).unwrap();
        assert!(!round_tripped.minimize_to_tray);
        assert!(round_tripped.launch_at_startup);

        let legacy_off: ReplayoSettings = serde_json::from_str(r#"{"minimizeToTaskbar": false}"#).unwrap();
        assert!(!legacy_off.minimize_to_tray);
        assert!(!legacy_off.launch_at_startup);

        let legacy_on: ReplayoSettings = serde_json::from_str(r#"{"minimizeToTaskbar": true}"#).unwrap();
        assert!(legacy_on.minimize_to_tray);
    }
}
