use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClipKind {
    /// Rolling instant replay buffer clip (default 30s).
    Clip,
    /// Full manual session recording ("plain recording").
    Recording,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AudioStemKind {
    Game,
    Discord,
    Other,
    Microphone,
}

impl AudioStemKind {
    pub fn display_name(self) -> &'static str {
        match self {
            AudioStemKind::Game => "Game Audio",
            AudioStemKind::Discord => "Discord",
            AudioStemKind::Other => "Other Audio",
            AudioStemKind::Microphone => "Microphone",
        }
    }

    pub fn short_badge(self) -> &'static str {
        match self {
            AudioStemKind::Game => "GAME",
            AudioStemKind::Discord => "DISCORD",
            AudioStemKind::Other => "SYSTEM",
            AudioStemKind::Microphone => "MIC",
        }
    }

    pub fn file_name(self) -> &'static str {
        match self {
            AudioStemKind::Game => "game.wav",
            AudioStemKind::Discord => "discord.wav",
            AudioStemKind::Other => "other.wav",
            AudioStemKind::Microphone => "mic.wav",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioStemInfo {
    pub kind: AudioStemKind,
    pub track_name: String,
    pub path: PathBuf,
    pub has_audio: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ClipEntry {
    pub id: String,
    pub title: String,
    pub game_name: String,
    pub exe_name: String,
    pub kind: ClipKind,
    pub created_utc: String,
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub favorite: bool,
    pub folder: PathBuf,
    pub video_path: PathBuf,
    pub filmstrip_path: PathBuf,
    pub fcproj_path: PathBuf,
    pub stems: Vec<AudioStemInfo>,
}

impl Default for ClipEntry {
    fn default() -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            game_name: "Desktop".into(),
            exe_name: String::new(),
            kind: ClipKind::Clip,
            created_utc: Utc::now().to_rfc3339(),
            duration_ms: 0,
            width: 1920,
            height: 1080,
            fps: 60,
            favorite: false,
            folder: PathBuf::new(),
            video_path: PathBuf::new(),
            filmstrip_path: PathBuf::new(),
            fcproj_path: PathBuf::new(),
            stems: Vec::new(),
        }
    }
}

impl ClipEntry {
    pub fn formatted_duration(&self) -> String {
        let total_secs = self.duration_ms / 1000;
        let mins = total_secs / 60;
        let secs = total_secs % 60;
        format!("{mins}:{secs:02}")
    }

    pub fn formatted_date(&self) -> String {
        if let Ok(dt) = DateTime::parse_from_rfc3339(&self.created_utc) {
            let local: DateTime<Local> = dt.with_timezone(&Local);
            local.format("%b %d • %H:%M").to_string()
        } else {
            self.created_utc.clone()
        }
    }

    pub fn save_metadata(&self) -> Result<(), String> {
        fs::create_dir_all(&self.folder).map_err(|e| format!("failed to create {}: {e}", self.folder.display()))?;
        let meta_path = self.folder.join("clip.json");
        let tmp = self.folder.join("clip.json.tmp");
        let body = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(&tmp, body).map_err(|e| format!("failed to write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, &meta_path).map_err(|e| format!("failed to save {}: {e}", meta_path.display()))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClipSort {
    #[default]
    Newest,
    Oldest,
    Longest,
    GameAsc,
}

#[derive(Clone, Debug, Default)]
pub struct ClipLibrary {
    pub root: PathBuf,
    pub clips: Vec<ClipEntry>,
}

impl ClipLibrary {
    pub fn scan(root: PathBuf) -> Self {
        let mut clips = Vec::new();
        if let Ok(entries) = fs::read_dir(&root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if let Some(clip) = load_bundle_dir(&path) {
                        clips.push(clip);
                    }
                } else if is_standalone_video(&path)
                    && let Some(clip) = adopt_standalone_video(&path)
                {
                    clips.push(clip);
                }
            }
        }
        clips.sort_by(|a, b| b.created_utc.cmp(&a.created_utc));
        Self { root, clips }
    }

    pub fn games(&self) -> Vec<String> {
        let mut names: Vec<String> = self.clips.iter().map(|c| c.game_name.clone()).collect();
        names.sort_by_key(|a| a.to_ascii_lowercase());
        names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        names
    }

    pub fn filtered(
        &self,
        kind_filter: Option<ClipKind>,
        favorites_only: bool,
        game_filter: Option<&str>,
        query: &str,
        sort: ClipSort,
    ) -> Vec<&ClipEntry> {
        let q = query.trim().to_ascii_lowercase();
        let mut out: Vec<&ClipEntry> = self
            .clips
            .iter()
            .filter(|c| kind_filter.is_none_or(|k| c.kind == k))
            .filter(|c| !favorites_only || c.favorite)
            .filter(|c| game_filter.is_none_or(|g| c.game_name.eq_ignore_ascii_case(g)))
            .filter(|c| {
                q.is_empty()
                    || c.title.to_ascii_lowercase().contains(&q)
                    || c.game_name.to_ascii_lowercase().contains(&q)
                    || c.exe_name.to_ascii_lowercase().contains(&q)
            })
            .collect();

        match sort {
            ClipSort::Newest => out.sort_by(|a, b| b.created_utc.cmp(&a.created_utc)),
            ClipSort::Oldest => out.sort_by(|a, b| a.created_utc.cmp(&b.created_utc)),
            ClipSort::Longest => out.sort_by_key(|a| std::cmp::Reverse(a.duration_ms)),
            ClipSort::GameAsc => out.sort_by_key(|a| a.game_name.to_ascii_lowercase()),
        }
        out
    }

    pub fn toggle_favorite(&mut self, id: &str) -> Result<(), String> {
        let Some(clip) = self.clips.iter_mut().find(|c| c.id == id) else {
            return Err("clip not found".into());
        };
        clip.favorite = !clip.favorite;
        clip.save_metadata()
    }

    pub fn rename_clip(&mut self, id: &str, title: String) -> Result<(), String> {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Err("clip title cannot be empty".into());
        }
        let Some(clip) = self.clips.iter_mut().find(|c| c.id == id) else {
            return Err("clip not found".into());
        };
        clip.title = trimmed.to_string();
        clip.save_metadata()
    }

    pub fn delete_clip(&mut self, id: &str) -> Result<(), String> {
        let Some(pos) = self.clips.iter().position(|c| c.id == id) else {
            return Err("clip not found".into());
        };
        let clip = &self.clips[pos];
        if clip.folder == self.root {
            if clip.video_path.exists() {
                fs::remove_file(&clip.video_path).map_err(|e| format!("failed to remove {}: {e}", clip.video_path.display()))?;
            }
            if clip.filmstrip_path.exists() {
                let _ = fs::remove_file(&clip.filmstrip_path);
            }
        } else if clip.folder.exists() {
            fs::remove_dir_all(&clip.folder).map_err(|e| format!("failed to remove {}: {e}", clip.folder.display()))?;
        }
        self.clips.remove(pos);
        Ok(())
    }
}

fn load_bundle_dir(dir: &Path) -> Option<ClipEntry> {
    let meta_path = dir.join("clip.json");
    if let Ok(raw) = fs::read_to_string(&meta_path)
        && let Ok(mut clip) = serde_json::from_str::<ClipEntry>(&raw)
    {
        clip.folder = dir.to_path_buf();
        if clip.video_path.as_os_str().is_empty() || !clip.video_path.exists() {
            let candidate = dir.join("clip.mp4");
            if candidate.exists() {
                clip.video_path = candidate;
            }
        }
        if clip.filmstrip_path.as_os_str().is_empty() {
            clip.filmstrip_path = dir.join("filmstrip.bin");
        }
        if clip.fcproj_path.as_os_str().is_empty() {
            clip.fcproj_path = dir.join("project.fcproj");
        }
        for stem in &mut clip.stems {
            if !stem.path.exists() {
                let local = dir.join(stem.kind.file_name());
                if local.exists() {
                    stem.path = local;
                }
            }
        }
        if clip.video_path.exists() {
            return Some(clip);
        }
    }
    None
}

fn is_standalone_video(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "mp4" | "mkv" | "mov"))
}

fn adopt_standalone_video(path: &Path) -> Option<ClipEntry> {
    let stem_name = path.file_stem()?.to_string_lossy().into_owned();
    let parent = path.parent()?.to_path_buf();
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    let dt: DateTime<Utc> = modified.into();
    let filmstrip_path = parent.join(format!(".{stem_name}.filmstrip.bin"));
    let fcproj_path = parent.join(format!("{stem_name}.fcproj"));
    Some(ClipEntry {
        id: format!("file:{stem_name}"),
        title: stem_name,
        game_name: "Imported".into(),
        exe_name: String::new(),
        kind: ClipKind::Recording,
        created_utc: dt.to_rfc3339(),
        duration_ms: 0,
        width: 1920,
        height: 1080,
        fps: 60,
        favorite: false,
        folder: parent,
        video_path: path.to_path_buf(),
        filmstrip_path,
        fcproj_path,
        stems: Vec::new(),
    })
}

/// Allocates a timestamped folder name for a new clip or recording bundle.
pub fn new_bundle_dir(root: &Path, game_name: &str, kind: ClipKind) -> PathBuf {
    let ts = Local::now().format("%Y%m%d_%H%M%S");
    let prefix = match kind {
        ClipKind::Clip => "clip",
        ClipKind::Recording => "rec",
    };
    let slug: String = game_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
        .collect();
    let slug = slug.trim_matches('_');
    let slug = if slug.is_empty() { "desktop" } else { slug };
    let mut candidate = root.join(format!("{ts}_{prefix}_{slug}"));
    let mut idx = 2u32;
    while candidate.exists() {
        candidate = root.join(format!("{ts}_{prefix}_{slug}_{idx}"));
        idx += 1;
    }
    candidate
}
