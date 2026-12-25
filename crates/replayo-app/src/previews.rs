//! The pictures of the clips in the library. A card holds one still; the frames to scrub through
//! are loaded when the mouse is on it, and only for the last few cards it was on.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::Duration;

use egui::{ColorImage, TextureHandle, TextureOptions};
use replayo_core::filmstrip::{
    DEFAULT_FRAME_COUNT, Filmstrip, FilmstripFrame, free_decoders, generate_filmstrip_from_mp4,
    load_filmstrip, load_or_create_poster,
};
use replayo_core::library::ClipEntry;

/// Clips whose still stays loaded. One takes about 1 MB.
const MAX_CLIPS: usize = 24;
/// Clips whose scrub frames stay loaded. They take about 4 MB a clip.
const MAX_SCRUBBED: usize = 2;
/// How long decoders are kept for the next clip that has no pictures yet.
const DECODERS_REST: Duration = Duration::from_secs(3);

#[derive(Default)]
pub struct ClipPreview {
    still: Option<TextureHandle>,
    frames: Vec<TextureHandle>,
    /// The video gave no picture.
    pub failed: bool,
    frames_wanted: bool,
    /// The last frame of the window with this clip on screen, and with the mouse on it.
    shown: u64,
    hovered: u64,
}

impl ClipPreview {
    /// The picture for the mouse at `t` of the card's width, or the still without a mouse.
    pub fn picture(&self, t: Option<f32>) -> Option<&TextureHandle> {
        let last = self.frames.len().saturating_sub(1);
        t.and_then(|t| self.frames.get((t * last as f32).round() as usize))
            .or(self.still.as_ref())
    }
}

pub struct ClipPreviews {
    clips: HashMap<String, ClipPreview>,
    jobs: Sender<Job>,
    ready: Receiver<Ready>,
}

impl ClipPreviews {
    pub fn new(ctx: &egui::Context) -> Self {
        let (jobs, waiting) = channel();
        let (done, ready) = channel();
        let ctx = ctx.clone();
        let spawned = thread::Builder::new()
            .name("replayo-strip-loader".to_owned())
            .spawn(move || {
                Loader::default().run(&waiting, |loaded| {
                    let _ = done.send(loaded);
                    ctx.request_repaint();
                });
            });
        if let Err(err) = spawned {
            log::warn!("Clips show no pictures: {err}");
        }
        Self { clips: HashMap::new(), jobs, ready }
    }

    /// The clip was deleted or has other pictures now.
    pub fn forget(&mut self, clip_id: &str) {
        self.clips.remove(clip_id);
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        let load = |name: String, frame: &FilmstripFrame| {
            let size = [frame.width as usize, frame.height as usize];
            let image = ColorImage::from_rgba_unmultiplied(size, &frame.rgba);
            ctx.load_texture(name, image, TextureOptions::LINEAR)
        };
        while let Ok(ready) = self.ready.try_recv() {
            // A clip unloaded since it was asked for stays unloaded.
            match ready {
                Ready::Still(id, still) => {
                    if let Some(preview) = self.clips.get_mut(&id) {
                        preview.failed = still.is_none();
                        preview.still = still.map(|s| load(format!("clip_{id}_still"), &s));
                    }
                }
                Ready::Frames(id, strip) => {
                    if let Some(preview) = self.clips.get_mut(&id).filter(|p| p.frames_wanted) {
                        let frames = strip.frames.iter().enumerate();
                        preview.frames =
                            frames.map(|(i, f)| load(format!("clip_{id}_{i}"), f)).collect();
                    }
                }
            }
        }
    }

    /// The pictures of a clip that is on screen, which are loaded if they are not. `frame` counts
    /// the frames of the window.
    pub fn show(&mut self, clip: &ClipEntry, hovered: bool, frame: u64) -> &ClipPreview {
        let mut wanted = Vec::new();
        let preview = self.clips.entry(clip.id.clone()).or_insert_with(|| {
            wanted.push(Wanted::Still);
            ClipPreview::default()
        });
        preview.shown = frame;
        if hovered {
            preview.hovered = frame;
            if !preview.frames_wanted {
                preview.frames_wanted = true;
                wanted.push(Wanted::Frames);
            }
        }
        for wanted in wanted {
            let _ = self.jobs.send(Job::new(clip, wanted));
        }
        preview
    }

    /// Unloads the pictures that were used longest ago. They load again when they are needed.
    pub fn unload_unused(&mut self, frame: u64) {
        for id in self.oldest(MAX_CLIPS, |p| Some(p.shown)) {
            if self.clips.get(&id).is_some_and(|p| p.shown != frame) {
                self.clips.remove(&id);
            }
        }
        for id in self.oldest(MAX_SCRUBBED, |p| p.frames_wanted.then_some(p.hovered)) {
            if let Some(preview) = self.clips.get_mut(&id) {
                preview.frames = Vec::new();
                preview.frames_wanted = false;
            }
        }
    }

    /// The clips past the `keep` most recently used ones, of those that have a `last_use`.
    fn oldest(&self, keep: usize, last_use: impl Fn(&ClipPreview) -> Option<u64>) -> Vec<String> {
        if self.clips.len() <= keep {
            return Vec::new();
        }
        let mut used: Vec<(u64, &String)> =
            self.clips.iter().filter_map(|(id, p)| Some((last_use(p)?, id))).collect();
        used.sort_unstable();
        let excess = used.len().saturating_sub(keep);
        used.into_iter().take(excess).map(|(_, id)| id.clone()).collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wanted {
    Still,
    Frames,
}

struct Job {
    wanted: Wanted,
    clip_id: String,
    video: PathBuf,
    strip: PathBuf,
    still: PathBuf,
    /// The moment of the video the still shows.
    still_ms: u64,
}

impl Job {
    fn new(clip: &ClipEntry, wanted: Wanted) -> Self {
        Self {
            wanted,
            clip_id: clip.id.clone(),
            video: clip.video_path.clone(),
            strip: clip.filmstrip_path.clone(),
            still: clip.poster_path(),
            still_ms: clip.duration_ms / 2,
        }
    }
}

enum Ready {
    Still(String, Option<FilmstripFrame>),
    Frames(String, Filmstrip),
}

/// Reads pictures from disk. Clips of earlier versions, or from elsewhere, may have none yet; those
/// are made from the video, the scrub frames ahead of their use, when nothing is waiting.
#[derive(Default)]
struct Loader {
    without_frames: VecDeque<Job>,
    decoded: bool,
}

impl Loader {
    fn run(mut self, jobs: &Receiver<Job>, done: impl Fn(Ready)) {
        loop {
            let wait = match (self.without_frames.is_empty(), self.decoded) {
                (false, _) => Duration::ZERO,
                (true, true) => DECODERS_REST,
                (true, false) => Duration::from_hours(1),
            };
            match jobs.recv_timeout(wait) {
                Ok(job) if job.wanted == Wanted::Still => {
                    done(Ready::Still(job.clip_id.clone(), self.still(&job)));
                    if !job.strip.exists() && job.video.exists() {
                        self.without_frames.push_back(job);
                    }
                }
                Ok(job) => {
                    if let Some(strip) = self.frames(&job) {
                        done(Ready::Frames(job.clip_id, strip));
                    }
                }
                Err(RecvTimeoutError::Timeout) => self.idle(),
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn idle(&mut self) {
        if let Some(job) = self.without_frames.pop_front() {
            if !job.strip.exists() {
                self.frames(&job);
            }
        } else if self.decoded {
            free_decoders();
            self.decoded = false;
        }
    }

    fn still(&mut self, job: &Job) -> Option<FilmstripFrame> {
        self.decoded |= !job.still.exists();
        load_or_create_poster(&job.video, &job.still, job.still_ms).ok().or_else(|| {
            let mut frames = load_filmstrip(&job.strip).ok()?.frames;
            (!frames.is_empty()).then(|| frames.swap_remove(frames.len() / 2))
        })
    }

    fn frames(&mut self, job: &Job) -> Option<Filmstrip> {
        load_filmstrip(&job.strip).ok().filter(|s| !s.frames.is_empty()).or_else(|| {
            self.decoded = true;
            generate_filmstrip_from_mp4(&job.video, &job.strip, DEFAULT_FRAME_COUNT).ok()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(id: usize) -> ClipEntry {
        ClipEntry { id: format!("clip{id}"), ..ClipEntry::default() }
    }

    #[test]
    fn only_the_last_clips_seen_and_scrubbed_stay_loaded() {
        let (jobs, asked) = channel();
        let (_done, ready) = channel();
        let mut previews = ClipPreviews { clips: HashMap::new(), jobs, ready };
        for i in 0..40 {
            previews.show(&clip(i), i % 10 == 0, i as u64);
            previews.unload_unused(i as u64);
        }
        assert_eq!(previews.clips.len(), MAX_CLIPS);
        assert!(previews.clips.contains_key("clip39") && !previews.clips.contains_key("clip15"));
        let scrubbed = previews.clips.values().filter(|p| p.frames_wanted).count();
        assert_eq!(scrubbed, MAX_SCRUBBED);
        // A still for each clip, frames only for those under the mouse.
        let asked: Vec<Job> = asked.try_iter().collect();
        assert_eq!(asked.iter().filter(|j| j.wanted == Wanted::Still).count(), 40);
        assert_eq!(asked.iter().filter(|j| j.wanted == Wanted::Frames).count(), 4);
    }

    #[test]
    fn clips_on_screen_stay_loaded_however_many_they_are() {
        let (jobs, _asked) = channel();
        let (_done, ready) = channel();
        let mut previews = ClipPreviews { clips: HashMap::new(), jobs, ready };
        for i in 0..40 {
            previews.show(&clip(i), false, 7);
        }
        previews.unload_unused(7);
        assert_eq!(previews.clips.len(), 40);
    }
}
