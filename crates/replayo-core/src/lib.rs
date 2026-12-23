pub mod bundle;
pub mod filmstrip;
pub mod games;
pub mod library;
pub mod mp4_mux;
pub mod settings;
pub mod wav;

pub use games::{DetectedGame, GameEntry, classify_process};
pub use library::{AudioStemInfo, AudioStemKind, ClipEntry, ClipKind, ClipLibrary, ClipSort};
pub use settings::{
    AudioTrackSettings, CaptureSettings, CustomGameRule, MSI_INSTALL_MARKER, ReplayoSettings,
    ResolutionPreset, ThemePreference, UNINSTALLER_EXE_NAME, UpdateSettings, app_data_dir,
    default_clips_dir, is_msi_install, is_portable_install, uninstaller_exe_path,
};
