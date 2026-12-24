//! Counts what happens for every picture and every bit of sound, and logs a summary every ten
//! seconds.
//!
//! Capture must never wait for the log, so the threads that do the work only add up numbers here.
//! The thread that looks for games writes them down.

use std::fmt;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use replayo_core::wav::SAMPLE_RATE;

use crate::audio_timeline::AudioChunk;

/// Names of the audio tracks in the log.
pub const STEMS: [&str; 4] = ["game", "voice chat", "other sounds", "microphone"];

const EVERY: Duration = Duration::from_secs(10);

/// How long one kind of work took.
#[derive(Clone, Copy, Debug, Default)]
pub struct Timing {
    total: Duration,
    longest: Duration,
    count: u32,
}

impl Timing {
    pub fn add(&mut self, took: Duration) {
        self.total += took;
        self.longest = self.longest.max(took);
        self.count += 1;
    }
}

impl fmt::Display for Timing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ms = |d: Duration| d.as_secs_f64() * 1_000.0;
        write!(f, "{:.1} ms (longest {:.1})", ms(self.total) / f64::from(self.count.max(1)), ms(self.longest))
    }
}

/// What became of the pictures.
#[derive(Clone, Debug, Default)]
pub struct VideoCounts {
    /// Positions of the frame grid that passed.
    pub due: u64,
    /// The capture loop came too late for them.
    pub late: u64,
    /// Most positions missed in a row.
    pub longest_gap: u64,
    /// The encoder was still busy with earlier ones.
    pub refused: u64,
    /// The screen showed something new.
    pub changed: u64,
    /// Copied with the slow method because the fast one did not work.
    pub slow_copies: u64,
    pub capture_errors: u64,
    pub encode_errors: u64,
    /// Waiting for the screen to change. Not work.
    pub waiting: Timing,
    /// Getting the picture from the graphics card.
    pub reading: Timing,
    pub converting: Timing,
    pub encoding: Timing,
    pub pictures: u64,
    pub keyframes: u64,
    pub bytes: u64,
    /// The encoder and what it makes.
    pub encoder: String,
}

/// What became of the sound of one track.
#[derive(Clone, Copy, Debug, Default)]
struct AudioCounts {
    frames: u64,
    /// Stretches in which nothing arrived, and their length. Normal while nothing plays.
    gaps: u32,
    missing: u64,
    peak: f32,
    end: Option<i64>,
    /// Windows said that it had to throw sound away.
    lost: u32,
}

#[derive(Debug)]
pub struct CaptureStats {
    since: Mutex<Instant>,
    video: Mutex<VideoCounts>,
    audio: Mutex<[AudioCounts; 4]>,
}

impl Default for CaptureStats {
    fn default() -> Self {
        Self { since: Mutex::new(Instant::now()), video: Mutex::default(), audio: Mutex::default() }
    }
}

/// The numbers of this process, which has one capture engine.
pub fn stats() -> &'static CaptureStats {
    static STATS: LazyLock<CaptureStats> = LazyLock::new(CaptureStats::default);
    &STATS
}

fn lock<T>(counts: &Mutex<T>) -> MutexGuard<'_, T> {
    counts.lock().unwrap_or_else(PoisonError::into_inner)
}

impl CaptureStats {
    /// The numbers of the pictures, to add to.
    pub fn video(&self) -> MutexGuard<'_, VideoCounts> {
        lock(&self.video)
    }

    pub fn sound(&self, chunk: &AudioChunk) {
        let peak = chunk.samples.iter().fold(0.0_f32, |max, s| max.max(s.abs()));
        if let Some(counts) = lock(&self.audio).get_mut(chunk.stem_idx) {
            let gap = counts.end.map_or(0, |end| (chunk.start - end).max(0));
            counts.gaps += u32::from(gap > 0);
            counts.missing += gap as u64;
            counts.frames += (chunk.samples.len() / 2) as u64;
            counts.peak = counts.peak.max(peak);
            counts.end = Some(chunk.end());
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn sound_lost(&self, stem_idx: usize) {
        if let Some(counts) = lock(&self.audio).get_mut(stem_idx) {
            counts.lost += 1;
        }
    }

    /// Logs the numbers if ten seconds have passed. `more` adds lines of its own then.
    pub fn log_if_due(&self, more: impl FnOnce()) {
        let took = {
            let mut since = lock(&self.since);
            let took = since.elapsed();
            if took < EVERY {
                return;
            }
            *since = Instant::now();
            took
        };
        let (video, audio) = self.take();
        if video.due > 0 {
            let level = if video.is_choppy() { log::Level::Warn } else { log::Level::Info };
            log::log!(level, "{}", video.summary(took));
            log::info!("{}", audio_summary(&audio, took));
            more();
        }
    }

    /// Forgets what was counted, as capture has just begun.
    pub fn restart(&self) {
        *lock(&self.since) = Instant::now();
        self.take();
        *lock(&self.audio) = Default::default();
    }

    fn take(&self) -> (VideoCounts, [AudioCounts; 4]) {
        let video = {
            let mut now = self.video();
            let encoder = now.encoder.clone();
            std::mem::replace(&mut *now, VideoCounts { encoder, ..Default::default() })
        };
        let mut now = lock(&self.audio);
        let next = now.map(|c| AudioCounts { end: c.end, ..Default::default() });
        (video, std::mem::replace(&mut *now, next))
    }
}

impl VideoCounts {
    /// Whether enough pictures are missing to see it.
    fn is_choppy(&self) -> bool {
        (self.late + self.refused) * 50 > self.due
    }

    fn summary(&self, took: Duration) -> String {
        let secs = took.as_secs_f64().max(0.001);
        let missing = self.late + self.refused;
        let kept = self.due.saturating_sub(missing);
        format!(
            "Video{}: {:.1} of {:.1} frames a second in the last {secs:.0} s; {} missed by capture \
             (most in a row {}), {} refused by the busy encoder; the screen changed in {}; \
             slow copies {}, capture errors {}, encoder errors {}; waiting for the screen {}, \
             reading it {}, converting {}, encoding {}; {} pictures out, {} keyframes, {:.1} Mbit/s; \
             encoder {}",
            if self.is_choppy() { " is CHOPPY" } else { "" },
            kept as f64 / secs,
            self.due as f64 / secs,
            self.late,
            self.longest_gap,
            self.refused,
            self.changed,
            self.slow_copies,
            self.capture_errors,
            self.encode_errors,
            self.waiting,
            self.reading,
            self.converting,
            self.encoding,
            self.pictures,
            self.keyframes,
            self.bytes as f64 * 8.0 / 1e6 / secs,
            if self.encoder.is_empty() { "none" } else { &self.encoder },
        )
    }
}

fn audio_summary(audio: &[AudioCounts; 4], took: Duration) -> String {
    let secs = |frames: u64| frames as f64 / f64::from(SAMPLE_RATE);
    let tracks = audio.iter().zip(STEMS).map(|(c, name)| {
        if c.frames == 0 {
            return format!("{name}: nothing");
        }
        let mut text = format!("{name}: {:.1} s, loudest {:.0}%", secs(c.frames), c.peak * 100.0);
        if c.gaps > 0 {
            text += &format!(", {} silent gaps of {:.2} s in all", c.gaps, secs(c.missing));
        }
        if c.lost > 0 {
            text += &format!(", Windows lost sound {} times", c.lost);
        }
        text
    });
    format!("Sound in the last {:.0} s: {}", took.as_secs_f64(), tracks.collect::<Vec<_>>().join("; "))
}

/// Keeps a problem that repeats many times a second from filling the log.
#[derive(Debug, Default)]
pub struct Repeating {
    text: String,
    logged: Option<Instant>,
    skipped: u32,
    /// The last thing logged was the problem, not its end.
    open: bool,
}

impl Repeating {
    const AGAIN_AFTER: Duration = Duration::from_secs(60);

    /// What to log about `problem` now, if anything.
    pub fn problem(&mut self, problem: &str) -> Option<String> {
        let known = self.text == problem && self.logged.is_some_and(|at| at.elapsed() < Self::AGAIN_AFTER);
        if known {
            self.skipped += 1;
            return None;
        }
        let skipped = std::mem::take(&mut self.skipped);
        let same = self.text == problem && skipped > 0;
        self.text = problem.to_owned();
        self.logged = Some(Instant::now());
        self.open = true;
        Some(if same { format!("{problem} (and {skipped} times before)") } else { problem.to_owned() })
    }

    /// Whether the problem was still there when last looked at.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// It works. Whether that is worth logging, because the problem was.
    pub fn solved(&mut self) -> bool {
        std::mem::take(&mut self.open)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_pictures_and_silent_gaps_show_in_the_summary() {
        let stats = CaptureStats::default();
        {
            let mut v = stats.video();
            (v.due, v.late, v.refused, v.longest_gap) = (600, 150, 10, 4);
            v.encoder = "nvenc-h264".to_owned();
            v.encoding.add(Duration::from_millis(2));
            v.encoding.add(Duration::from_millis(4));
        }
        let chunk = |start, frames: usize| AudioChunk { stem_idx: 3, start, samples: vec![0.5; frames * 2] };
        stats.sound(&chunk(0, 48_000));
        stats.sound(&chunk(48_000, 48_000));
        stats.sound(&chunk(120_000, 48_000));

        let (video, audio) = stats.take();
        let text = video.summary(Duration::from_secs(10));
        assert!(text.contains("CHOPPY") && text.contains("44.0 of 60.0 frames a second"), "{text}");
        assert!(text.contains("encoding 3.0 ms (longest 4.0)"), "{text}");
        let text = audio_summary(&audio, Duration::from_secs(10));
        assert!(text.contains("microphone: 3.0 s, loudest 50%, 1 silent gaps of 0.50 s"), "{text}");
        assert!(text.contains("game: nothing"), "{text}");

        // The next ten seconds start at zero, but still know the encoder and where the sound ended.
        stats.sound(&chunk(168_000, 480));
        let (video, audio) = stats.take();
        assert_eq!((video.due, video.encoder.as_str()), (0, "nvenc-h264"));
        assert_eq!((audio[3].gaps, audio[3].frames), (0, 480));
    }

    #[test]
    fn a_repeating_problem_is_logged_once() {
        let mut log = Repeating::default();
        assert!(!log.solved());
        assert!(log.problem("lost").is_some());
        assert!((0..100).all(|_| log.problem("lost").is_none()) && log.is_open());
        assert!(log.problem("denied").is_some());
        assert!(log.solved() && !log.solved());
        assert!(log.problem("denied").is_none(), "it comes and goes");
        assert!(!log.solved());
    }
}
