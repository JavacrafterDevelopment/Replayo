use serde::{Deserialize, Serialize};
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
    /// Instant replay buffer window length in seconds. Defaults to 30 seconds.
    pub clip_duration_secs: u32,
    /// Global hotkey for saving the instant replay clip (e.g., "F8", "Alt+F10").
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
}

impl Default for CaptureSettings {
    fn default() -> Self {
        Self {
            resolution: ResolutionPreset::Fhd1080p,
            fps: 60,
            video_bitrate_mbps: 24,
            clip_duration_secs: 30,
            clip_hotkey: "F8".into(),
            record_hotkey: "F9".into(),
            mic_mute_hotkey: "F10".into(),
            monitor_index: 0,
            auto_start_replay_buffer: true,
            only_buffer_when_game_open: false,
            open_editor_after_clip: false,
            clip_sound_feedback: true,
        }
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ReplayoSettings {
    pub capture: CaptureSettings,
    pub audio: AudioTrackSettings,
    pub custom_games: Vec<CustomGameRule>,
    pub updates: UpdateSettings,
    /// Directory where clips, recordings, WAV stems, and `.fcproj` files are stored.
    pub clips_dir: Option<String>,
    /// Minimize to system tray / run quietly when window is closed.
    pub minimize_to_tray: bool,
    /// Launch Replayo automatically when Windows starts.
    pub launch_at_startup: bool,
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
            clips_dir: None,
            minimize_to_tray: false,
            launch_at_startup: false,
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

    pub fn load() -> Self {
        let path = settings_path();
        let Ok(raw) = fs::read_to_string(&path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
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

/// Directory containing the running Replayo executable.
pub fn app_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// True when running from a writable portable folder (such as Javacrafter Launcher) rather than a
/// read-only Program Files MSI install.
pub fn is_portable_install() -> bool {
    let dir = app_dir();
    if dir.join("launcher-manifest.json").exists() || dir.join("portable.txt").exists() {
        return true;
    }
    is_dir_writable(&dir)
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

/// Default folder where Replayo stores captured clips, recordings, and multi-track FilmCraft projects.
pub fn default_clips_dir() -> PathBuf {
    if is_portable_install() {
        return app_data_dir().join("clips");
    }
    dirs::video_dir()
        .or_else(dirs::document_dir)
        .unwrap_or_else(app_data_dir)
        .join("Replayo")
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn resolution_presets_preserve_aspect_and_even_dimensions() {
        assert_eq!(ResolutionPreset::Fhd1080p.resolve(2560, 1440), (1920, 1080));
        assert_eq!(ResolutionPreset::Hd720p.resolve(1920, 1080), (1280, 720));
        assert_eq!(ResolutionPreset::Native.resolve(2560, 1440), (2560, 1440));
        assert_eq!(ResolutionPreset::Uhd4k.resolve(1920, 1080), (3840, 2160));
        let (w, h) = ResolutionPreset::Fhd1080p.resolve(3440, 1440);
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
    }
}
