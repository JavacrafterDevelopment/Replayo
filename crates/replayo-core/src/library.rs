use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClipKind {
    /// Rolling instant replay buffer clip (default 30s).
    Clip,
    /// Full manual session recording ("plain recording").
    Recording,
}

/// Name of the editor track with the picture.
pub const VIDEO_TRACK_NAME: &str = "V1 - Game Video";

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
            AudioStemKind::Discord => "Voice Chat",
            AudioStemKind::Other => "Other Sounds",
            AudioStemKind::Microphone => "Mic Input",
        }
    }

    /// Name of the editor track this stem is on, counted from 0: "A4 - Mic Input".
    pub fn track_name(self, index: usize) -> String {
        format!("A{} - {}", index + 1, self.display_name())
    }

    /// What versions up to 0.3.2 named this stem's track.
    pub fn old_track_name(self) -> &'static str {
        match self {
            AudioStemKind::Game => "Game Audio",
            AudioStemKind::Discord => "Discord",
            AudioStemKind::Other => "Other Audio",
            AudioStemKind::Microphone => "Microphone",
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
    /// Size of the video file, read from disk when the clip is listed.
    #[serde(skip)]
    pub size_bytes: u64,
    /// Whether `fcproj_path` existed on disk when scanned or saved, avoiding per-frame stat calls.
    #[serde(skip)]
    pub has_saved_project: bool,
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
            size_bytes: 0,
            has_saved_project: false,
        }
    }
}

/// Size of the file at `path`, or 0 when it cannot be read.
pub fn file_size(path: &Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

impl ClipEntry {
    /// When the clip was made, in the PC's time zone.
    pub fn created_local(&self) -> Option<DateTime<Local>> {
        DateTime::parse_from_rfc3339(&self.created_utc)
            .ok()
            .map(|dt| dt.with_timezone(&Local))
    }

    /// The video's size as "31.3 MB".
    pub fn formatted_size(&self) -> String {
        const MB: f64 = 1024.0 * 1024.0;
        let mb = self.size_bytes as f64 / MB;
        if mb >= 1024.0 {
            format!("{:.1} GB", mb / 1024.0)
        } else {
            format!("{mb:.1} MB")
        }
    }

    /// Where the still picture shown on the clip's card is kept.
    pub fn poster_path(&self) -> PathBuf {
        Self::poster_path_for(&self.filmstrip_path)
    }

    /// Where the still picture of the clip with this filmstrip is kept.
    pub fn poster_path_for(filmstrip_path: &Path) -> PathBuf {
        filmstrip_path.with_extension("poster.jpg")
    }

    pub fn formatted_duration(&self) -> String {
        let total_secs = self.duration_ms / 1000;
        let mins = total_secs / 60;
        let secs = total_secs % 60;
        format!("{mins}:{secs:02}")
    }

    pub fn formatted_date(&self) -> String {
        match self.created_local() {
            Some(local) => local.format("%b %d • %H:%M").to_string(),
            None => self.created_utc.clone(),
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
        let started = Instant::now();
        let mut clips = Vec::new();
        let entries = fs::read_dir(&root)
            .map_err(|err| log::warn!("The clips folder {} is not readable: {err}", root.display()));
        if let Ok(entries) = entries {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    match load_bundle_dir(&path) {
                        Some(clip) => clips.push(clip),
                        None => log::debug!("Not a clip that can be shown: {}", path.display()),
                    }
                } else if is_standalone_video(&path)
                    && let Some(clip) = adopt_standalone_video(&path)
                {
                    clips.push(clip);
                }
            }
        }
        clips.sort_by(|a, b| b.created_utc.cmp(&a.created_utc));
        log::info!(
            "{} clips and recordings in {}, listed in {} ms",
            clips.len(),
            root.display(),
            started.elapsed().as_millis()
        );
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
            let _ = fs::remove_file(clip.poster_path());
        } else if clip.folder.exists() {
            fs::remove_dir_all(&clip.folder).map_err(|e| format!("failed to remove {}: {e}", clip.folder.display()))?;
        }
        self.clips.remove(pos);
        Ok(())
    }
}

/// Clips listed under one caption of the library grid.
#[derive(Clone, Debug, PartialEq)]
pub struct ClipGroup<'a> {
    /// The day ("June 18"), or the game when the grid is sorted by game.
    pub title: String,
    /// The game played that day; empty when `title` already names it.
    pub detail: String,
    pub clips: Vec<&'a ClipEntry>,
}

/// A headed part of the library grid: a month ("June 2026") of [`ClipGroup`]s, or a run without a
/// heading for the sort orders that do not follow the calendar.
#[derive(Clone, Debug, PartialEq)]
pub struct ClipSection<'a> {
    pub heading: Option<String>,
    pub groups: Vec<ClipGroup<'a>>,
}

/// Splits `clips`, already in `sort` order, into the sections the library grid shows. A game's
/// clips of one day stay together even when another game was played in between.
pub fn group_clips<'a>(clips: &[&'a ClipEntry], sort: ClipSort) -> Vec<ClipSection<'a>> {
    let mut sections: Vec<ClipSection<'a>> = Vec::new();
    for &clip in clips {
        let (heading, title, detail) = match sort {
            ClipSort::Newest | ClipSort::Oldest => match clip.created_local() {
                Some(at) => (
                    Some(at.format("%B %Y").to_string()),
                    at.format("%B %-d").to_string(),
                    clip.game_name.clone(),
                ),
                None => (Some("Unknown date".to_owned()), clip.game_name.clone(), String::new()),
            },
            ClipSort::GameAsc => (None, clip.game_name.clone(), String::new()),
            ClipSort::Longest => (None, String::new(), String::new()),
        };
        if sections.last().is_none_or(|s| s.heading != heading) {
            sections.push(ClipSection { heading, groups: Vec::new() });
        }
        let Some(section) = sections.last_mut() else {
            continue;
        };
        let known = section.groups.iter_mut().find(|g| {
            g.title.eq_ignore_ascii_case(&title) && g.detail.eq_ignore_ascii_case(&detail)
        });
        match known {
            Some(group) => group.clips.push(clip),
            None => section.groups.push(ClipGroup { title, detail, clips: vec![clip] }),
        }
    }
    sections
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
            clip.size_bytes = file_size(&clip.video_path);
            clip.has_saved_project = clip.fcproj_path.exists();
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
    let metadata = fs::metadata(path).ok()?;
    let modified = metadata.modified().ok()?;
    let dt: DateTime<Utc> = modified.into();
    let filmstrip_path = parent.join(format!(".{stem_name}.filmstrip.bin"));
    let fcproj_path = parent.join(format!("{stem_name}.fcproj"));
    let has_saved_project = fcproj_path.exists();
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
        size_bytes: metadata.len(),
        has_saved_project,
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

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn clip(id: &str, game: &str, local: (i32, u32, u32, u32)) -> ClipEntry {
        let (year, month, day, hour) = local;
        let at = Local.with_ymd_and_hms(year, month, day, hour, 0, 0).unwrap();
        ClipEntry {
            id: id.into(),
            game_name: game.into(),
            created_utc: at.with_timezone(&Utc).to_rfc3339(),
            ..ClipEntry::default()
        }
    }

    fn ids(group: &ClipGroup<'_>) -> Vec<String> {
        group.clips.iter().map(|c| c.id.clone()).collect()
    }

    #[test]
    fn newest_first_groups_by_month_then_day_and_game() {
        let library = ClipLibrary {
            root: PathBuf::new(),
            clips: vec![
                clip("a", "Battlefield 6", (2026, 6, 18, 21)),
                clip("b", "VALORANT", (2026, 6, 18, 20)),
                clip("c", "Battlefield 6", (2026, 6, 18, 19)),
                clip("d", "Battlefield 6", (2026, 6, 2, 12)),
                clip("e", "VALORANT", (2026, 5, 30, 12)),
            ],
        };
        let shown = library.filtered(None, false, None, "", ClipSort::Newest);
        let sections = group_clips(&shown, ClipSort::Newest);

        assert_eq!(
            sections.iter().map(|s| s.heading.as_deref()).collect::<Vec<_>>(),
            [Some("June 2026"), Some("May 2026")]
        );
        let june = &sections[0].groups;
        assert_eq!(june.len(), 3);
        assert_eq!((june[0].title.as_str(), june[0].detail.as_str()), ("June 18", "Battlefield 6"));
        assert_eq!(ids(&june[0]), ["a", "c"], "one game's clips of a day stay together");
        assert_eq!(ids(&june[1]), ["b"]);
        assert_eq!(june[2].title, "June 2");
    }

    #[test]
    fn other_sort_orders_have_no_month_headings() {
        let library = ClipLibrary {
            root: PathBuf::new(),
            clips: vec![
                clip("a", "VALORANT", (2026, 6, 18, 21)),
                clip("b", "Battlefield 6", (2026, 5, 1, 20)),
            ],
        };
        let by_game = library.filtered(None, false, None, "", ClipSort::GameAsc);
        let sections = group_clips(&by_game, ClipSort::GameAsc);
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].heading, None);
        assert_eq!(sections[0].groups[0].title, "Battlefield 6");

        let longest = library.filtered(None, false, None, "", ClipSort::Longest);
        let sections = group_clips(&longest, ClipSort::Longest);
        assert_eq!(sections[0].groups.len(), 1);
        assert!(sections[0].groups[0].title.is_empty());
        assert!(group_clips(&[], ClipSort::Newest).is_empty());
    }

    #[test]
    fn a_listed_clip_has_the_size_of_its_video_file() {
        let dir = std::env::temp_dir().join(format!("replayo_library_size_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let bundle = dir.join("clip_one");
        fs::create_dir_all(&bundle).unwrap();
        fs::write(bundle.join("clip.mp4"), vec![0u8; 3 * 512 * 1024]).unwrap();
        let saved = ClipEntry {
            id: "one".into(),
            folder: bundle.clone(),
            video_path: bundle.join("clip.mp4"),
            ..ClipEntry::default()
        };
        saved.save_metadata().unwrap();

        let library = ClipLibrary::scan(dir.clone());
        assert_eq!(library.clips.len(), 1);
        assert_eq!(library.clips[0].size_bytes, 3 * 512 * 1024);
        assert_eq!(library.clips[0].formatted_size(), "1.5 MB");
        assert_eq!(library.clips[0].poster_path(), bundle.join("filmstrip.poster.jpg"));
        let _ = fs::remove_dir_all(&dir);
    }
}
