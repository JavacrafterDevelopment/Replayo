use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use chrono::Utc;
use replayo_core::filmstrip::{DEFAULT_FRAME_COUNT, write_previews};
use replayo_core::library::{
    AudioStemInfo, AudioStemKind, ClipEntry, ClipKind, file_size, new_bundle_dir,
};
use replayo_core::mp4_mux::{CAPTURE_TIMESCALE, ClipMuxer, EncodedVideoPacket};
use replayo_core::wav::{
    SAMPLE_RATE, StreamingWavWriter, has_audible_i16, has_audible_signal, mix_stems_stereo,
};
use replayo_core::AudioTrackSettings;

use crate::audio_timeline::{AudioChunk, ms_to_frames};
use crate::spool::{Piece, Spool};
use crate::stem_buffer::{StemBuffer, StemSound};

/// Timestamped encoded video packet stored in the rolling replay buffer.
struct BufferedVideoPacket {
    timestamp_ms: u64,
    keyframe: bool,
    duration_ticks: u32,
    data: Arc<Piece>,
}

/// A small JPEG of the screen, kept alongside the video so that a new clip gets its previews
/// without decoding the video, which takes hundreds of megabytes for a moment.
#[derive(Clone)]
pub struct Still {
    pub timestamp_ms: u64,
    pub jpeg: Arc<[u8]>,
}

/// Places frames on the clip's frame grid by when they were captured. A computer too busy to capture
/// every frame then shows the previous one for longer, so video stays in step with the audio.
#[derive(Default)]
struct FrameGrid {
    first_ms: Option<u64>,
    slot: u64,
}

impl FrameGrid {
    /// Grid positions from the previous frame to the one captured at `ts_ms`: 1 when none were missed.
    fn advance(&mut self, ts_ms: u64, fps: u32) -> u32 {
        let Some(first) = self.first_ms else {
            self.first_ms = Some(ts_ms);
            return 0;
        };
        let captured_at = (ts_ms.saturating_sub(first) * u64::from(fps) + 500) / 1000;
        let slot = captured_at.max(self.slot + 1);
        let step = slot - self.slot;
        self.slot = slot;
        u32::try_from(step).unwrap_or(u32::MAX)
    }
}

/// Rolling replay buffer holding the last `window_secs` (default 30s) of encoded H.264 video
/// plus 4 completely isolated 48kHz stereo PCM audio stems (Game, Discord, Other, Microphone).
/// With a [`Spool`], both are kept on the disk.
pub struct ReplayRingBuffer {
    window_ms: u64,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
    spool: Option<Spool>,
    video: VecDeque<BufferedVideoPacket>,
    stills: VecDeque<Still>,
    /// Game, Discord, Other, Mic.
    audio: [StemBuffer; 4],
}

/// Bytes that the replay buffer holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Held {
    pub memory: usize,
    pub disk: usize,
}

impl ReplayRingBuffer {
    pub fn new(window_secs: u32, width: u32, height: u32, fps: u32) -> Self {
        let window_ms = u64::from(window_secs.max(5)) * 1000;
        Self {
            window_ms,
            width,
            height,
            fps: fps.max(1),
            sps: Vec::new(),
            pps: Vec::new(),
            spool: None,
            video: VecDeque::new(),
            stills: VecDeque::new(),
            audio: Default::default(),
        }
    }

    /// Lets `spool` move the buffer out of memory.
    pub fn with_spool(self, spool: Spool) -> Self {
        Self { spool: Some(spool), ..self }
    }

    /// Whether what is captured from now on is kept in memory.
    pub fn keep_in_memory(&self, memory: bool) {
        if let Some(spool) = &self.spool {
            spool.turn(!memory);
        }
    }

    fn max_audio_samples(window_ms: u64) -> usize {
        // Keep +2 seconds of headroom so audio never comes up shorter than the keyframe-aligned video.
        let secs = (window_ms / 1000) as usize + 2;
        secs * SAMPLE_RATE as usize * 2
    }

    pub fn set_window_secs(&mut self, window_secs: u32) {
        self.window_ms = u64::from(window_secs.max(5)) * 1000;
        self.trim_old();
        let cap = Self::max_audio_samples(self.window_ms);
        self.audio.iter_mut().for_each(|stem| stem.trim(cap));
    }

    /// Encoded video, stills and sound currently held.
    pub fn held(&self) -> Held {
        let mut held = Held::default();
        let sound = self.audio.iter().flat_map(StemBuffer::pieces);
        for piece in self.video.iter().map(|v| &v.data).chain(sound) {
            if piece.in_memory() {
                held.memory += piece.len();
            } else {
                held.disk += piece.len();
            }
        }
        held.memory += self.stills.iter().map(|s| s.jpeg.len()).sum::<usize>();
        held.memory += self.audio.iter().map(StemBuffer::unfinished_bytes).sum::<usize>();
        held
    }

    pub fn reconfigure_video(&mut self, width: u32, height: u32, fps: u32) {
        if self.width != width || self.height != height || self.fps != fps.max(1) {
            self.width = width;
            self.height = height;
            self.fps = fps.max(1);
            self.clear_video();
        }
    }

    /// Forgets the video. Pictures of one encoder cannot be decoded with the headers of another.
    pub fn clear_video(&mut self) {
        self.sps.clear();
        self.pps.clear();
        self.video.clear();
        self.stills.clear();
    }

    /// Sets the headers of the video that comes next. Video with other ones is forgotten.
    pub fn set_sps_pps(&mut self, sps: Vec<u8>, pps: Vec<u8>) {
        let differ = |old: &[u8], new: &[u8]| !old.is_empty() && !new.is_empty() && old != new;
        if differ(&self.sps, &sps) || differ(&self.pps, &pps) {
            self.clear_video();
        }
        if !sps.is_empty() {
            self.sps = sps;
        }
        if !pps.is_empty() {
            self.pps = pps;
        }
    }

    pub fn push_video(&mut self, timestamp_ms: u64, packet: EncodedVideoPacket) {
        let data = Piece::new(packet.avcc_data);
        if let Some(spool) = &self.spool {
            spool.store(&data);
        }
        self.video.push_back(BufferedVideoPacket {
            timestamp_ms,
            keyframe: packet.keyframe,
            duration_ticks: packet.duration_ticks,
            data,
        });
        self.trim_old();
    }

    pub fn push_still(&mut self, still: Still) {
        let newest = still.timestamp_ms;
        self.stills.push_back(still);
        let too_old = |s: &Still| newest.saturating_sub(s.timestamp_ms) > self.window_ms + 3000;
        while self.stills.front().is_some_and(too_old) {
            self.stills.pop_front();
        }
    }

    /// Adds captured sound at its place on the capture clock. Time in which nothing was captured
    /// becomes silence, so everything after it stays in step with the video.
    pub fn push_audio(&mut self, chunk: &AudioChunk) {
        let cap = Self::max_audio_samples(self.window_ms);
        if let Some(stem) = self.audio.get_mut(chunk.stem_idx)
            && chunk.samples.len() >= 2
        {
            stem.push(chunk, cap, self.spool.as_ref());
        }
    }

    fn trim_old(&mut self) {
        let Some(latest_ts) = self.video.back().map(|v| v.timestamp_ms) else {
            return;
        };
        let keep_after = latest_ts.saturating_sub(self.window_ms + 2500);
        // Drop every GOP that ended before the cutoff, keeping the last keyframe at or before it so
        // snapshots still start cleanly. Packets are in time order, so stop looking at the cutoff.
        let start = self
            .video
            .iter()
            .enumerate()
            .take_while(|(_, v)| v.timestamp_ms <= keep_after)
            .filter(|(_, v)| v.keyframe)
            .last()
            .map_or(0, |(idx, _)| idx);
        self.video.drain(..start);
    }

    pub fn buffered_duration_ms(&self) -> u64 {
        match (self.video.front(), self.video.back()) {
            (Some(a), Some(b)) => b.timestamp_ms.saturating_sub(a.timestamp_ms).min(self.window_ms),
            _ => 0,
        }
    }

    /// Snapshots the rolling replay window (default 30s) that ends at `end_ms`, starting on the
    /// keyframe at or just before its beginning, plus the same stretch of all 4 audio stems.
    /// Shares the encoded pictures instead of copying them: capture waits while this runs.
    pub fn snapshot(&self, end_ms: u64) -> Result<ReplaySnapshot, String> {
        if self.sps.is_empty() || self.pps.is_empty() {
            return Err("Replay buffer has no video frames yet.".into());
        }
        let end_idx = self
            .video
            .iter()
            .rposition(|v| v.timestamp_ms <= end_ms)
            .ok_or_else(|| "Replay buffer has no video frames yet.".to_string())?;
        let end_ts = self.video[end_idx].timestamp_ms;
        let desired_start = end_ts.saturating_sub(self.window_ms);

        // Pick the last keyframe <= desired_start, or the first keyframe in the ring.
        let start_idx = self
            .video
            .iter()
            .rposition(|v| v.keyframe && v.timestamp_ms <= desired_start)
            .or_else(|| self.video.iter().position(|v| v.keyframe))
            .filter(|&start| start <= end_idx)
            .ok_or_else(|| "Replay buffer is waiting for a keyframe.".to_string())?;

        let start_ts = self.video[start_idx].timestamp_ms;
        let mut grid = FrameGrid::default();
        let mut packets: Vec<TimedPacket> = Vec::with_capacity(end_idx + 1 - start_idx);
        for v in self.video.range(start_idx..=end_idx) {
            let step = grid.advance(v.timestamp_ms, self.fps);
            if let Some(previous) = packets.last_mut() {
                previous.duration_ticks = previous.duration_ticks.saturating_mul(step);
            }
            packets.push(TimedPacket {
                keyframe: v.keyframe,
                duration_ticks: v.duration_ticks,
                data: Arc::clone(&v.data),
            });
        }
        // The last picture is shown for one frame.
        let duration_ms = end_ts - start_ts + 1000 / u64::from(self.fps);
        let frames = ms_to_frames(duration_ms) as usize;
        let stems = self.audio.each_ref().map(|stem| stem.from(ms_to_frames(start_ts), frames));

        let shown: Vec<&Still> = self
            .stills
            .iter()
            .filter(|s| (start_ts..=end_ts).contains(&s.timestamp_ms))
            .collect();
        let stills = pick_stills(&shown);

        Ok(ReplaySnapshot {
            width: self.width,
            height: self.height,
            fps: self.fps,
            duration_ms,
            sps: self.sps.clone(),
            pps: self.pps.clone(),
            video_packets: packets,
            stems,
            stills,
        })
    }
}

/// An encoded picture and how long the clip shows it.
pub struct TimedPacket {
    pub data: Arc<Piece>,
    pub keyframe: bool,
    pub duration_ticks: u32,
}

pub struct ReplaySnapshot {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub duration_ms: u64,
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
    pub video_packets: Vec<TimedPacket>,
    /// The sound of each stem, as long as the video.
    pub stems: [StemSound; 4],
    pub stills: Vec<Arc<[u8]>>,
}

/// Writes the previews of a clip. Without them the library makes them from the video.
fn write_stills(filmstrip_path: &Path, stills: &[Arc<[u8]>]) {
    let poster = ClipEntry::poster_path_for(filmstrip_path);
    if stills.is_empty() {
        log::warn!("No pictures for the preview of {}", filmstrip_path.display());
    } else if let Err(err) = write_previews(filmstrip_path, &poster, stills) {
        log::warn!("The preview was not written to {}: {err}", filmstrip_path.display());
    }
}

/// Up to as many stills as a preview has scrub frames, evenly spread.
fn pick_stills(stills: &[&Still]) -> Vec<Arc<[u8]>> {
    let count = stills.len().min(DEFAULT_FRAME_COUNT);
    (0..count)
        .map(|i| Arc::clone(&stills[i * (stills.len() - 1) / (count - 1).max(1)].jpeg))
        .collect()
}

/// Writes one sound track of a clip a block at a time. Returns whether it can be heard.
fn write_stem(path: &Path, mut sound: StemSound) -> Result<bool, String> {
    let mut wav = StreamingWavWriter::create(path, SAMPLE_RATE)?;
    let mut audible = false;
    while let Some(samples) = sound.next_part()? {
        audible = audible || has_audible_i16(&samples);
        wav.write_stereo_i16(&samples)?;
    }
    wav.finish()?;
    Ok(audible)
}

impl ReplaySnapshot {
    /// The most frames that one picture stands for, because those after it are missing.
    fn longest_shown(&self) -> u32 {
        let frame = (CAPTURE_TIMESCALE / self.fps.max(1)).max(1);
        self.video_packets.iter().map(|p| p.duration_ticks / frame).max().unwrap_or(0)
    }

    /// Persists this snapshot as a complete Replayo clip bundle (`clip.mp4`, 4 separate WAV stems,
    /// `filmstrip.bin`, and `clip.json`) ready for Dashboard hover-scrubbing and FilmCraft editing.
    pub fn write_bundle(
        self,
        clips_root: &Path,
        game_name: &str,
        exe_name: &str,
        audio_settings: &AudioTrackSettings,
    ) -> Result<ClipEntry, String> {
        let folder = new_bundle_dir(clips_root, game_name, ClipKind::Clip);
        std::fs::create_dir_all(&folder).map_err(|e| format!("failed to create {}: {e}", folder.display()))?;

        let started = Instant::now();
        let given = self.video_packets.len();
        let wanted = self.duration_ms * u64::from(self.fps) / 1_000;
        log::info!(
            "Writing a clip of {:.1} s to {}: {given} pictures for {wanted} frames, the longest shown for {}",
            self.duration_ms as f64 / 1_000.0,
            folder.display(),
            self.longest_shown()
        );
        let clip_mp4 = folder.join("clip.mp4");
        let filmstrip_path = folder.join("filmstrip.bin");
        let fcproj_path = folder.join("project.fcproj");

        let stem_kinds = [
            (AudioStemKind::Game, audio_settings.separate_game_audio),
            (AudioStemKind::Discord, audio_settings.separate_discord_audio),
            (AudioStemKind::Other, audio_settings.separate_other_audio),
            (AudioStemKind::Microphone, audio_settings.capture_microphone),
        ];

        let mut stem_infos = Vec::new();
        for ((kind, enabled), sound) in stem_kinds.into_iter().zip(self.stems) {
            if !enabled {
                continue;
            }
            let wav_path = folder.join(kind.file_name());
            let has_audio = write_stem(&wav_path, sound)?;
            // Never attach an empty Discord stem when Discord was not open / had no audio.
            if kind == AudioStemKind::Discord && !has_audio {
                log::info!("The clip gets no voice chat track, as nobody spoke");
                let _ = std::fs::remove_file(&wav_path);
                continue;
            }
            stem_infos.push(AudioStemInfo {
                kind,
                track_name: kind.display_name().into(),
                path: wav_path,
                has_audio,
            });
        }

        log::debug!("The sound tracks of the clip took {} ms", started.elapsed().as_millis());
        let mut mux = ClipMuxer::create(
            &clip_mp4,
            self.width as u16,
            self.height as u16,
            CAPTURE_TIMESCALE,
            self.sps,
            self.pps,
        )?;
        let mut picture = Vec::new();
        for p in self.video_packets {
            p.data.read_into(&mut picture)?;
            mux.write_picture(&picture, p.keyframe, p.duration_ticks)?;
        }
        let mut preview = StemMixer::open(&stem_infos, audio_settings);
        mux.finish(|| preview.next_block())?;

        log::debug!("The video of the clip was finished after {} ms", started.elapsed().as_millis());
        write_stills(&filmstrip_path, &self.stills);

        let now = Utc::now();
        let size_bytes = file_size(&clip_mp4);
        let title = format!("{game_name} Clip • {}", chrono::Local::now().format("%b %d %H:%M:%S"));
        let entry = ClipEntry {
            id: format!("clip_{}", now.timestamp_millis()),
            title,
            game_name: game_name.to_string(),
            exe_name: exe_name.to_string(),
            kind: ClipKind::Clip,
            created_utc: now.to_rfc3339(),
            duration_ms: self.duration_ms,
            width: self.width,
            height: self.height,
            fps: self.fps,
            favorite: false,
            folder,
            video_path: clip_mp4,
            filmstrip_path,
            fcproj_path,
            stems: stem_infos,
            size_bytes,
        };
        entry.save_metadata()?;
        Ok(entry)
    }
}

/// Most stills a recording keeps for its preview.
const MAX_STILLS: usize = 48;

/// Active full-session plain recording (not capped to the replay window!).
pub struct PlainRecordingSession {
    pub folder: PathBuf,
    pub game_name: String,
    pub exe_name: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub start_ms: u64,
    pub last_ms: u64,
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
    stills: Vec<Still>,
    /// Milliseconds between stills. Doubles whenever there are [`MAX_STILLS`].
    still_every: u64,
    /// Opened with the first video packet; packets are written to disk instead of piling up in RAM.
    muxer: Option<ClipMuxer>,
    /// The newest packet, written once the next one shows how long it stays on screen.
    pending: Option<EncodedVideoPacket>,
    grid: FrameGrid,
    write_error: Option<String>,
    /// Sound could not be written, which was logged.
    sound_failed: bool,
    wav_writers: [Option<StreamingWavWriter>; 4],
    stem_audible: [bool; 4],
    /// Capture clock position of the first picture, where every stem starts.
    audio_start: Option<i64>,
    /// Frames written to each stem.
    audio_written: [i64; 4],
    /// Sound captured before the first picture was known.
    early_audio: Vec<AudioChunk>,
    /// Nothing captured after this belongs to the recording.
    stop_ms: Option<u64>,
    audio_settings: AudioTrackSettings,
}

impl PlainRecordingSession {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        clips_root: &Path,
        game_name: &str,
        exe_name: &str,
        width: u32,
        height: u32,
        fps: u32,
        start_ms: u64,
        audio_settings: AudioTrackSettings,
    ) -> Result<Self, String> {
        let folder = new_bundle_dir(clips_root, game_name, ClipKind::Recording);
        std::fs::create_dir_all(&folder).map_err(|e| format!("failed to create {}: {e}", folder.display()))?;

        let enabled = [
            (AudioStemKind::Game, audio_settings.separate_game_audio),
            (AudioStemKind::Discord, audio_settings.separate_discord_audio),
            (AudioStemKind::Other, audio_settings.separate_other_audio),
            (AudioStemKind::Microphone, audio_settings.capture_microphone),
        ];

        let mut writers: [Option<StreamingWavWriter>; 4] = [None, None, None, None];
        for (i, (kind, on)) in enabled.into_iter().enumerate() {
            if on {
                writers[i] = Some(StreamingWavWriter::create(&folder.join(kind.file_name()), SAMPLE_RATE)?);
            }
        }

        Ok(Self {
            folder,
            game_name: game_name.to_string(),
            exe_name: exe_name.to_string(),
            width,
            height,
            fps: fps.max(1),
            start_ms,
            last_ms: start_ms,
            sps: Vec::new(),
            pps: Vec::new(),
            stills: Vec::new(),
            still_every: 500,
            muxer: None,
            pending: None,
            grid: FrameGrid::default(),
            write_error: None,
            sound_failed: false,
            wav_writers: writers,
            stem_audible: [false; 4],
            audio_start: None,
            audio_written: [0; 4],
            early_audio: Vec::new(),
            stop_ms: None,
            audio_settings,
        })
    }

    /// Ends the recording at `ms`. Pictures and sound from before that may still be on their way.
    pub fn stop_at(&mut self, ms: u64) {
        self.stop_ms.get_or_insert(ms);
    }

    pub fn push_video(&mut self, ts_ms: u64, sps: &[u8], pps: &[u8], packet: EncodedVideoPacket) {
        if self.stop_ms.is_some_and(|stop| ts_ms > stop) {
            return;
        }
        // A video can only begin with a keyframe: anything before one shows as garbage.
        if self.audio_start.is_none() && (!packet.keyframe || ts_ms < self.start_ms) {
            return;
        }
        if self.sps.is_empty() && !sps.is_empty() {
            self.sps = sps.to_vec();
        }
        if self.pps.is_empty() && !pps.is_empty() {
            self.pps = pps.to_vec();
        }
        if self.sps.is_empty() || self.pps.is_empty() {
            return;
        }
        if !sps.is_empty() && self.sps != sps && self.write_error.is_none() {
            log::error!("The recording ends here, as the video encoder had to be restarted");
            self.write_error = Some("the video encoder had to be restarted".to_owned());
        }
        if self.write_error.is_some() {
            return;
        }
        if self.audio_start.is_none() {
            self.start_ms = ts_ms;
            self.audio_start = Some(ms_to_frames(ts_ms));
            for chunk in std::mem::take(&mut self.early_audio) {
                self.push_audio(&chunk);
            }
        }
        self.last_ms = ts_ms.max(self.last_ms);
        let step = self.grid.advance(ts_ms, self.fps);
        if let Some(mut previous) = self.pending.replace(packet) {
            previous.duration_ticks = previous.duration_ticks.saturating_mul(step);
            self.store_video(&previous);
        }
    }

    fn store_video(&mut self, packet: &EncodedVideoPacket) {
        if self.write_error.is_some() {
            return;
        }
        let muxer = match self.muxer.as_mut() {
            Some(m) => Ok(m),
            None => ClipMuxer::create(
                &self.folder.join("clip.mp4"),
                self.width as u16,
                self.height as u16,
                CAPTURE_TIMESCALE,
                self.sps.clone(),
                self.pps.clone(),
            )
            .map(|m| self.muxer.insert(m)),
        };
        if let Err(err) = muxer.and_then(|m| m.write_video(packet)) {
            log::error!("Recording video could not be written: {err}");
            self.write_error = Some(err);
        }
    }

    pub fn push_still(&mut self, still: Still) {
        let last = self.stills.last().map(|s| s.timestamp_ms);
        if last.is_some_and(|last| still.timestamp_ms.saturating_sub(last) < self.still_every) {
            return;
        }
        if self.stills.len() >= MAX_STILLS {
            // Every other one still covers the whole recording, however long it gets.
            let mut keep = false;
            self.stills.retain(|_| {
                keep = !keep;
                keep
            });
            self.still_every *= 2;
        }
        self.stills.push(still);
    }

    pub fn push_audio(&mut self, chunk: &AudioChunk) {
        let stem = chunk.stem_idx;
        if stem >= 4 || self.stop_ms.is_some_and(|stop| chunk.start > ms_to_frames(stop)) {
            return;
        }
        let Some(origin) = self.audio_start else {
            self.early_audio.push(chunk.clone());
            return;
        };
        let ahead = chunk.start - origin - self.audio_written[stem];
        self.write_silence(stem, ahead);
        let known = usize::try_from(-ahead).unwrap_or(0) * 2;
        let samples = &chunk.samples[known.min(chunk.samples.len())..];
        if !self.stem_audible[stem] && has_audible_signal(samples) {
            self.stem_audible[stem] = true;
        }
        self.write_sound(stem, samples);
        self.audio_written[stem] += (samples.len() / 2) as i64;
    }

    fn write_silence(&mut self, stem: usize, frames: i64) {
        const BLOCK: i64 = 4_800;
        let mut left = frames.max(0);
        self.audio_written[stem] += left;
        while self.wav_writers[stem].is_some() && left > 0 {
            self.write_sound(stem, &vec![0.0; left.min(BLOCK) as usize * 2]);
            left -= BLOCK;
        }
    }

    fn write_sound(&mut self, stem: usize, samples: &[f32]) {
        if let Some(w) = self.wav_writers[stem].as_mut()
            && let Err(err) = w.write_stereo_f32(samples)
            && !std::mem::replace(&mut self.sound_failed, true)
        {
            log::error!("Recording sound could not be written: {err}");
        }
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.last_ms.saturating_sub(self.start_ms)
    }

    pub fn finish(mut self) -> Result<ClipEntry, String> {
        // Every stem as long as the video, also those that fell silent before its end.
        let frames = ms_to_frames(self.elapsed_ms() + 1000 / u64::from(self.fps));
        for stem in 0..4 {
            self.write_silence(stem, frames - self.audio_written[stem]);
        }
        let mut stem_infos = Vec::new();
        let kinds = [
            (AudioStemKind::Game, self.audio_settings.separate_game_audio),
            (AudioStemKind::Discord, self.audio_settings.separate_discord_audio),
            (AudioStemKind::Other, self.audio_settings.separate_other_audio),
            (AudioStemKind::Microphone, self.audio_settings.capture_microphone),
        ];

        for (i, (kind, enabled)) in kinds.into_iter().enumerate() {
            if let Some(writer) = self.wav_writers[i].take() {
                writer.finish()?;
            }
            let path = self.folder.join(kind.file_name());
            if enabled {
                if kind == AudioStemKind::Discord && !self.stem_audible[i] {
                    let _ = std::fs::remove_file(&path);
                    continue;
                }
                stem_infos.push(AudioStemInfo {
                    kind,
                    track_name: kind.display_name().into(),
                    path,
                    has_audio: self.stem_audible[i],
                });
            }
        }

        let clip_mp4 = self.folder.join("clip.mp4");
        let filmstrip_path = self.folder.join("filmstrip.bin");
        let fcproj_path = self.folder.join("project.fcproj");

        let duration_ms = self.elapsed_ms().max(1000 / u64::from(self.fps));

        if let Some(last) = self.pending.take() {
            self.store_video(&last);
        }
        let muxer = self
            .muxer
            .take()
            .ok_or_else(|| self.write_error.clone().unwrap_or_else(|| "No video was recorded.".to_owned()))?;
        let mut preview = StemMixer::open(&stem_infos, &self.audio_settings);
        muxer.finish(|| preview.next_block())?;

        write_stills(&filmstrip_path, &pick_stills(&self.stills.iter().collect::<Vec<_>>()));

        let now = Utc::now();
        let size_bytes = file_size(&clip_mp4);
        let entry = ClipEntry {
            id: format!("rec_{}", now.timestamp_millis()),
            title: format!("{} Recording • {}", self.game_name, chrono::Local::now().format("%b %d %H:%M:%S")),
            game_name: self.game_name,
            exe_name: self.exe_name,
            kind: ClipKind::Recording,
            created_utc: now.to_rfc3339(),
            duration_ms,
            width: self.width,
            height: self.height,
            fps: self.fps,
            favorite: false,
            folder: self.folder,
            video_path: clip_mp4,
            filmstrip_path,
            fcproj_path,
            stems: stem_infos,
            size_bytes,
        };
        entry.save_metadata()?;
        match self.write_error {
            Some(err) => Err(format!(
                "Recording stopped early ({err}). The part before that was saved in {}.",
                entry.folder.display()
            )),
            None => Ok(entry),
        }
    }
}

/// Mixes the finished WAV stems a second at a time, so the preview track of a long recording never
/// needs whole stems in memory.
struct StemMixer {
    stems: Vec<(BufReader<File>, f32)>,
}

impl StemMixer {
    const BLOCK_FRAMES: usize = SAMPLE_RATE as usize;

    fn open(stems: &[AudioStemInfo], settings: &AudioTrackSettings) -> Self {
        let stems = stems
            .iter()
            .filter_map(|stem| {
                let gain = match stem.kind {
                    AudioStemKind::Game => settings.game_gain_db,
                    AudioStemKind::Discord => settings.discord_gain_db,
                    AudioStemKind::Other => settings.other_gain_db,
                    AudioStemKind::Microphone => settings.mic_gain_db,
                };
                let mut reader = BufReader::new(File::open(&stem.path).ok()?);
                let mut header = [0u8; 44];
                reader.read_exact(&mut header).ok()?;
                (header.starts_with(b"RIFF") && &header[8..12] == b"WAVE").then_some((reader, gain))
            })
            .collect();
        Self { stems }
    }

    /// The next mixed block; empty once every stem has ended.
    fn next_block(&mut self) -> Result<Vec<f32>, String> {
        let mut blocks: Vec<(Vec<f32>, f32)> = Vec::with_capacity(self.stems.len());
        for (reader, gain) in &mut self.stems {
            let mut bytes = Vec::with_capacity(Self::BLOCK_FRAMES * 4);
            reader
                .by_ref()
                .take(Self::BLOCK_FRAMES as u64 * 4)
                .read_to_end(&mut bytes)
                .map_err(|e| format!("failed reading audio stem: {e}"))?;
            let samples = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&b| f32::from(i16::from_le_bytes(b)) / 32768.0)
                .collect();
            blocks.push((samples, *gain));
        }
        let frames = blocks.iter().map(|(s, _)| s.len() / 2).max().unwrap_or(0);
        let refs: Vec<(&[f32], f32)> = blocks.iter().map(|(s, g)| (s.as_slice(), *g)).collect();
        Ok(mix_stems_stereo(&refs, frames))
    }
}

#[cfg(test)]
mod tests {
    use replayo_core::wav::f32_to_i16;

    use super::*;
    use crate::stem_buffer::BLOCK;
    use crate::video_capture::{CraftH264Encoder, VideoEncoder, blank_yuv};

    fn sound(stem_idx: usize, start_ms: u64, samples: Vec<f32>) -> AudioChunk {
        AudioChunk { stem_idx, start: ms_to_frames(start_ms), samples }
    }

    fn all(mut sound: StemSound) -> Vec<i16> {
        std::iter::from_fn(|| sound.next_part().unwrap()).flatten().collect()
    }

    fn packet(frame: u64, fps: u64, bytes: usize) -> EncodedVideoPacket {
        EncodedVideoPacket {
            avcc_data: vec![0; bytes],
            keyframe: frame.is_multiple_of(fps),
            duration_ticks: CAPTURE_TIMESCALE / fps as u32,
            pts_ticks: 0,
        }
    }

    #[test]
    fn replay_buffer_memory_stays_bounded() {
        let (fps, packet_bytes) = (60u64, 1_000usize);
        let mut ring = ReplayRingBuffer::new(30, 1920, 1080, fps as u32);
        let audio = SAMPLE_RATE as usize / fps as usize;
        let mut bytes_after = Vec::new();
        for frame in 0..fps * 600 {
            ring.push_video(frame * 1000 / fps, packet(frame, fps, packet_bytes));
            for stem in 0..4 {
                let start = (frame as usize * audio) as i64;
                ring.push_audio(&AudioChunk { stem_idx: stem, start, samples: vec![0.1; audio * 2] });
            }
            if frame == fps * 60 || frame == fps * 600 - 1 {
                bytes_after.push(ring.held());
            }
        }
        // 30 s window + 2.5 s margin + the keyframe group the cutoff falls in.
        assert!(ring.video.len() <= 34 * fps as usize, "{} packets kept", ring.video.len());
        assert!(ring.video[0].keyframe);
        let sound = 4 * ReplayRingBuffer::max_audio_samples(30_000) * 2;
        assert!(bytes_after[1].memory <= sound * 11 / 10 + 34 * fps as usize * packet_bytes);
        let growth = bytes_after[1].memory.abs_diff(bytes_after[0].memory);
        let block = BLOCK * 2 * 2;
        assert!(growth <= fps as usize * packet_bytes + 4 * block, "grew by {growth} bytes in nine minutes");
    }

    #[test]
    fn a_buffer_on_the_disk_leaves_memory_and_saves_the_same_clip() {
        let root = std::env::temp_dir().join(format!("replayo_disk_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let clip_from = |ring: &mut ReplayRingBuffer, name: &str| {
            ring.set_sps_pps(vec![0x67, 0x42, 0, 30], vec![0x68, 0xCE]);
            for frame in 0..60 * 12u64 {
                let mut picture = packet(frame, 60, 50_000);
                picture.avcc_data.iter_mut().enumerate().for_each(|(i, b)| *b = (i as u64 + frame) as u8);
                ring.push_video(frame * 1000 / 60, picture);
                let tone = (0..1_600).map(|i| ((i as u64 + frame * 7) % 500) as f32 / 1_000.0).collect();
                ring.push_audio(&AudioChunk { stem_idx: 0, start: frame as i64 * 800, samples: tone });
            }
            let snapshot = ring.snapshot(u64::MAX).unwrap();
            // Capture goes on while the clip is written, and turns the buffer over.
            ring.clear_video();
            let entry = snapshot.write_bundle(&root.join(name), "Game", "game.exe", &AudioTrackSettings::default());
            let folder = entry.unwrap().folder;
            ["clip.mp4", "game.wav"].map(|file| std::fs::read(folder.join(file)).unwrap())
        };
        let mut in_memory = ReplayRingBuffer::new(10, 64, 64, 60);
        let expected = clip_from(&mut in_memory, "memory");

        let mut ring = ReplayRingBuffer::new(10, 64, 64, 60).with_spool(Spool::start(root.join("buffer"), true));
        assert_eq!(clip_from(&mut ring, "disk"), expected);
        for frame in 0..60 * 12u64 {
            ring.push_video(frame * 1000 / 60, packet(frame, 60, 50_000));
        }
        let started = Instant::now();
        while ring.held().memory > 1 << 20 {
            assert!(started.elapsed().as_secs() < 20, "still in memory: {:?}", ring.held());
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(ring.held().disk > 30_000_000);
        drop(ring);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stills_of_a_long_recording_are_spread_over_all_of_it() {
        let root = std::env::temp_dir().join(format!("replayo_stills_{}", std::process::id()));
        let settings = AudioTrackSettings::default();
        let mut rec = PlainRecordingSession::start(&root, "Game", "game.exe", 64, 64, 60, 0, settings).unwrap();
        for i in 0..2_000u64 {
            rec.push_still(Still { timestamp_ms: i * 1_800, jpeg: vec![0].into() });
        }
        let times: Vec<u64> = rec.stills.iter().map(|s| s.timestamp_ms).collect();
        assert!(times.len() <= MAX_STILLS && times.len() >= MAX_STILLS / 2, "{} stills", times.len());
        assert_eq!(times[0], 0);
        assert!(*times.last().unwrap() > 3_300_000, "the last one is at {:?} ms", times.last());
        drop(rec);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn shortening_the_window_releases_audio() {
        let mut ring = ReplayRingBuffer::new(60, 1280, 720, 60);
        ring.push_audio(&sound(0, 0, vec![0.5; SAMPLE_RATE as usize * 2 * 62]));
        ring.set_window_secs(15);
        assert!(ring.held().memory < SAMPLE_RATE as usize * 2 * 2 * 20);
    }

    #[test]
    fn recording_streams_to_a_playable_mp4_of_the_right_length() {
        let root = std::env::temp_dir().join(format!("replayo_rec_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (w, h, fps, secs) = (64u32, 64u32, 30u32, 3u32);
        let mut rec = PlainRecordingSession::start(
            &root, "Test Game", "test.exe", w, h, fps, 0, AudioTrackSettings::default(),
        )
        .unwrap();
        let mut enc = CraftH264Encoder::new(w, h, fps, 1_000).unwrap();
        let ticks = CAPTURE_TIMESCALE / fps;
        let audio = vec![0.2f32; SAMPLE_RATE as usize * 2 / fps as usize];
        for i in 0..fps * secs {
            let mut packets = enc.encode_yuv(&blank_yuv(w, h), i64::from(i * ticks), ticks).unwrap();
            if i + 1 == fps * secs {
                packets.extend(enc.flush(ticks));
            }
            let (sps, pps) = enc.sps_pps();
            for p in packets {
                rec.push_video(u64::from(i) * 1000 / u64::from(fps), &sps, &pps, p);
            }
            rec.push_audio(&sound(0, u64::from(i) * 1000 / u64::from(fps), audio.clone()));
        }
        let entry = rec.finish().unwrap();
        let movie = std::fs::read(&entry.video_path).unwrap();
        let (timescale, duration) = mvhd_timing(&movie);
        let length = duration as f64 / f64::from(timescale);
        assert!((length - f64::from(secs)).abs() < 0.2, "movie lasts {length} s");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn saved_clip_plays_for_as_long_as_it_was_captured() {
        let root = std::env::temp_dir().join(format!("replayo_clip_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (w, h, fps, secs) = (64u32, 64u32, 30u32, 3u32);
        let mut ring = ReplayRingBuffer::new(30, w, h, fps);
        let mut enc = CraftH264Encoder::new(w, h, fps, 1_000).unwrap();
        let ticks = CAPTURE_TIMESCALE / fps;
        for i in 0..fps * secs {
            let mut packets = enc.encode_yuv(&blank_yuv(w, h), i64::from(i * ticks), ticks).unwrap();
            if i + 1 == fps * secs {
                packets.extend(enc.flush(ticks));
            }
            let (sps, pps) = enc.sps_pps();
            ring.set_sps_pps(sps, pps);
            for p in packets {
                ring.push_video(u64::from(i) * 1000 / u64::from(fps), p);
            }
        }
        let entry = ring
            .snapshot(u64::MAX)
            .unwrap()
            .write_bundle(&root, "Test Game", "test.exe", &AudioTrackSettings::default())
            .unwrap();
        let (timescale, duration) = mvhd_timing(&std::fs::read(&entry.video_path).unwrap());
        let length = duration as f64 / f64::from(timescale);
        assert!((length - f64::from(secs)).abs() < 0.2, "clip lasts {length} s");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missed_frames_do_not_shorten_the_video() {
        let mut ring = ReplayRingBuffer::new(30, 64, 64, 60);
        ring.set_sps_pps(vec![1], vec![1]);
        // 10 s at 60 fps, then 10 s in which only every other frame was captured.
        let times = (0..600u64).map(|i| i * 1000 / 60).chain((0..300).map(|i| 10_000 + i * 1000 / 30));
        for (i, ts) in times.enumerate() {
            ring.push_video(ts, packet(i as u64, 60, 10));
        }
        let packets = ring.snapshot(u64::MAX).unwrap().video_packets;
        let nominal = CAPTURE_TIMESCALE / 60;
        assert!(packets[..590].iter().all(|p| p.duration_ticks == nominal));
        assert!(packets[610..899].iter().all(|p| p.duration_ticks == nominal * 2));
        let total: u64 = packets.iter().map(|p| u64::from(p.duration_ticks)).sum();
        let secs = total as f64 / f64::from(CAPTURE_TIMESCALE);
        assert!((secs - 20.0).abs() < 0.05, "video lasts {secs} s");
    }

    /// Timescale and duration of a version 0 `mvhd` box.
    fn mvhd_timing(movie: &[u8]) -> (u32, u32) {
        let at = movie.windows(4).position(|w| w == b"mvhd").expect("mvhd");
        assert_eq!(movie[at + 4], 0, "version 0");
        let word = |o: usize| u32::from_be_bytes(movie[at + o..at + o + 4].try_into().unwrap());
        (word(16), word(20))
    }

    #[test]
    fn replay_buffer_respects_30s_window_and_keyframe_alignment() {
        let mut ring = ReplayRingBuffer::new(30, 1280, 720, 60);
        ring.set_sps_pps(vec![0x67, 0x42], vec![0x68, 0xCE]);

        // Push 45 seconds of synthetic GOP packets (keyframe every 1000ms).
        for sec in 0..45u64 {
            for frame in 0..30u64 {
                let ts = sec * 1000 + frame * 33;
                ring.push_video(
                    ts,
                    EncodedVideoPacket {
                        avcc_data: vec![0, 0, 0, 4, 1, 2, 3, 4],
                        keyframe: frame == 0,
                        duration_ticks: 1,
                        pts_ticks: (sec * 30 + frame) as i64,
                    },
                );
            }
            ring.push_audio(&sound(0, sec * 1000, vec![0.1; SAMPLE_RATE as usize * 2]));
            ring.push_audio(&sound(1, sec * 1000, vec![0.2; SAMPLE_RATE as usize * 2]));
            ring.push_audio(&sound(2, sec * 1000, vec![0.05; SAMPLE_RATE as usize * 2]));
            ring.push_audio(&sound(3, sec * 1000, vec![0.3; SAMPLE_RATE as usize * 2]));
        }

        let snap = ring.snapshot(u64::MAX).unwrap();
        assert!(snap.video_packets[0].keyframe);
        assert!(snap.duration_ms >= 29_000 && snap.duration_ms <= 32_500);
        assert_eq!(snap.stems[0].len(), snap.stems[1].len());
        assert_eq!(snap.stems[1].len(), snap.stems[3].len());
    }

    #[test]
    fn sound_stays_in_step_with_the_video_after_a_pause() {
        let mut ring = ReplayRingBuffer::new(10, 64, 64, 60);
        ring.set_sps_pps(vec![1], vec![1]);
        for frame in 0..60 * 20u64 {
            ring.push_video(frame * 1000 / 60, packet(frame, 60, 10));
        }
        // Music until 14 s, nothing at all until 16 s, then a tone; the device has delivered nothing
        // for the last second either.
        ring.push_audio(&sound(2, 0, vec![0.25; SAMPLE_RATE as usize * 2 * 14]));
        ring.push_audio(&sound(2, 16_000, vec![0.5; SAMPLE_RATE as usize * 2 * 3]));
        let snap = ring.snapshot(18_000).unwrap();
        assert_eq!((snap.video_packets.len(), snap.duration_ms), (601, 10_016));
        let [silent, _, music, _] = snap.stems.map(all);
        let at = |ms: u64| music[ms_to_frames(ms) as usize * 2];
        assert_eq!(at(5_990), f32_to_i16(0.25));
        assert_eq!((at(6_010), at(7_990)), (0, 0));
        assert_eq!(at(8_010), f32_to_i16(0.5));
        assert_eq!(silent, vec![0; ms_to_frames(10_016) as usize * 2]);

        let late = ring.snapshot(u64::MAX).unwrap();
        let [_, _, music, _] = late.stems.map(all);
        assert_eq!(music.len(), ms_to_frames(late.duration_ms) as usize * 2);
        assert_eq!(music.last(), Some(&0));
    }

    #[test]
    fn a_recording_starts_with_a_keyframe_and_its_sound() {
        let root = std::env::temp_dir().join(format!("replayo_rec_start_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut rec = PlainRecordingSession::start(
            &root, "Test Game", "test.exe", 64, 64, 10, 1_000, AudioTrackSettings::default(),
        )
        .unwrap();
        // Keyframes at 0 s, 2 s and 4 s; the recording starts at 1 s and stops at 5 s.
        for frame in 0..60u64 {
            let ms = frame * 100;
            rec.push_audio(&sound(0, ms, vec![ms as f32 / 10_000.0; ms_to_frames(100) as usize * 2]));
            if frame == 50 {
                rec.stop_at(5_000);
            }
            rec.push_video(ms, &[1], &[1], packet(frame, 20, 10));
        }
        let entry = rec.finish().unwrap();
        assert_eq!(entry.duration_ms, 3_000);
        let wav = std::fs::read(entry.folder.join("game.wav")).unwrap();
        let first = i16::from_le_bytes([wav[44], wav[45]]);
        assert_eq!(first, f32_to_i16(0.2));
        let frames = (wav.len() - 44) / 4;
        assert_eq!(frames, ms_to_frames(3_100) as usize);
        let silent = std::fs::read(entry.folder.join("mic.wav")).unwrap();
        assert_eq!(silent.len(), wav.len());
        let _ = std::fs::remove_dir_all(&root);
    }
}
