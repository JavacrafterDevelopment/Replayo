use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use replayo_core::filmstrip::{DEFAULT_FRAME_COUNT, write_filmstrip_from_rgba_samples};
use replayo_core::library::{
    AudioStemInfo, AudioStemKind, ClipEntry, ClipKind, file_size, new_bundle_dir,
};
use replayo_core::mp4_mux::{CAPTURE_TIMESCALE, ClipMuxer, EncodedVideoPacket, write_clip_mp4};
use replayo_core::wav::{
    SAMPLE_RATE, StreamingWavWriter, f32_to_i16, has_audible_signal, mix_stems_stereo, write_stereo_f32_as_i16_wav,
};
use replayo_core::AudioTrackSettings;

/// Timestamped encoded video packet stored in the rolling replay buffer.
#[derive(Clone)]
pub struct BufferedVideoPacket {
    pub timestamp_ms: u64,
    pub packet: EncodedVideoPacket,
}

/// Low-resolution RGBA sample retained alongside video packets so hover-scrub filmstrips
/// can be generated instantaneously when clipping without re-decoding the entire MP4.
#[derive(Clone)]
pub struct BufferedThumbSample {
    pub timestamp_ms: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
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
pub struct ReplayRingBuffer {
    window_ms: u64,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
    video: VecDeque<BufferedVideoPacket>,
    thumbs: VecDeque<BufferedThumbSample>,
    /// Interleaved 48kHz stereo samples per stem: [Game, Discord, Other, Mic]. Held at the 16-bit
    /// precision the WAV stems are written with, which halves the audio share of the buffer.
    audio: [VecDeque<i16>; 4],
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
            video: VecDeque::new(),
            thumbs: VecDeque::new(),
            audio: Default::default(),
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
        for ring in &mut self.audio {
            let excess = ring.len().saturating_sub(cap);
            ring.drain(..excess);
            ring.shrink_to(cap);
        }
    }

    /// Bytes of encoded video, thumbnails and audio currently held.
    #[cfg(test)]
    fn buffered_bytes(&self) -> usize {
        let video: usize = self.video.iter().map(|v| v.packet.avcc_data.len()).sum();
        let thumbs: usize = self.thumbs.iter().map(|t| t.rgba.len()).sum();
        let audio: usize = self.audio.iter().map(|a| a.capacity() * size_of::<i16>()).sum();
        video + thumbs + audio
    }

    pub fn reconfigure_video(&mut self, width: u32, height: u32, fps: u32) {
        if self.width != width || self.height != height || self.fps != fps.max(1) {
            self.width = width;
            self.height = height;
            self.fps = fps.max(1);
            self.sps.clear();
            self.pps.clear();
            self.video.clear();
            self.thumbs.clear();
        }
    }

    pub fn set_sps_pps(&mut self, sps: Vec<u8>, pps: Vec<u8>) {
        if !sps.is_empty() {
            self.sps = sps;
        }
        if !pps.is_empty() {
            self.pps = pps;
        }
    }

    pub fn push_video(&mut self, timestamp_ms: u64, packet: EncodedVideoPacket) {
        self.video.push_back(BufferedVideoPacket { timestamp_ms, packet });
        self.trim_old();
    }

    pub fn push_thumb(&mut self, timestamp_ms: u64, width: u32, height: u32, rgba: Arc<[u8]>) {
        if let Some(last) = self.thumbs.back()
            && timestamp_ms.saturating_sub(last.timestamp_ms) < 250
        {
            return;
        }
        self.thumbs.push_back(BufferedThumbSample {
            timestamp_ms,
            width,
            height,
            rgba,
        });
        while let (Some(front), Some(back)) = (self.thumbs.front(), self.thumbs.back()) {
            if back.timestamp_ms.saturating_sub(front.timestamp_ms) > self.window_ms + 3000 {
                self.thumbs.pop_front();
            } else {
                break;
            }
        }
    }

    pub fn push_audio(&mut self, stem_idx: usize, interleaved_lr_48k: &[f32]) {
        if stem_idx >= 4 || interleaved_lr_48k.is_empty() {
            return;
        }
        let cap = Self::max_audio_samples(self.window_ms);
        // Whole L/R pairs only, so stereo alignment is never inverted.
        let whole = &interleaved_lr_48k[..interleaved_lr_48k.len() & !1];
        let incoming = &whole[whole.len().saturating_sub(cap)..];
        let ring = &mut self.audio[stem_idx];
        // Make room first: growing past `cap` would double the allocation.
        let excess = (ring.len() + incoming.len()).saturating_sub(cap);
        ring.drain(..excess);
        if ring.capacity() < cap {
            ring.reserve_exact(cap - ring.len());
        }
        ring.extend(incoming.iter().map(|&s| f32_to_i16(s)));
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
            .filter(|(_, v)| v.packet.keyframe)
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

    /// Snapshots the rolling replay window (default 30s) starting on the earliest keyframe inside
    /// or immediately preceding the window, plus matching aligned segments of all 4 audio stems.
    pub fn snapshot(&self) -> Result<ReplaySnapshot, String> {
        if self.video.is_empty() || self.sps.is_empty() || self.pps.is_empty() {
            return Err("Replay buffer has no video frames yet.".into());
        }
        let end_ts = self.video.back().map_or(0, |v| v.timestamp_ms);
        let desired_start = end_ts.saturating_sub(self.window_ms);

        // Pick the last keyframe <= desired_start, or the first keyframe in the ring.
        let start_idx = self
            .video
            .iter()
            .rposition(|v| v.packet.keyframe && v.timestamp_ms <= desired_start)
            .or_else(|| self.video.iter().position(|v| v.packet.keyframe))
            .ok_or_else(|| "Replay buffer is waiting for a keyframe.".to_string())?;

        let start_ts = self.video[start_idx].timestamp_ms;
        let mut grid = FrameGrid::default();
        let mut packets: Vec<EncodedVideoPacket> = Vec::with_capacity(self.video.len() - start_idx);
        for v in self.video.iter().skip(start_idx) {
            let step = grid.advance(v.timestamp_ms, self.fps);
            if let Some(previous) = packets.last_mut() {
                previous.duration_ticks = previous.duration_ticks.saturating_mul(step);
            }
            packets.push(v.packet.clone());
        }
        let duration_ms = end_ts.saturating_sub(start_ts).max(1000 / u64::from(self.fps.max(1)));

        let target_audio_frames = ((duration_ms as f64 / 1000.0) * f64::from(SAMPLE_RATE)).round() as usize;
        let target_floats = target_audio_frames * 2;
        let mut stems = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
        for (i, ring) in self.audio.iter().enumerate() {
            let take = ring.len().min(target_floats);
            let skip = ring.len() - take;
            let mut out = vec![0.0f32; target_floats];
            let pad = target_floats - take;
            for (dst_idx, &sample) in ring.iter().skip(skip).enumerate() {
                out[pad + dst_idx] = f32::from(sample) / 32767.0;
            }
            stems[i] = out;
        }

        let thumbs = sample_thumbs(&self.thumbs, start_ts, end_ts, DEFAULT_FRAME_COUNT);

        Ok(ReplaySnapshot {
            width: self.width,
            height: self.height,
            fps: self.fps,
            duration_ms,
            sps: self.sps.clone(),
            pps: self.pps.clone(),
            video_packets: packets,
            stems,
            thumbs,
        })
    }
}

pub struct ReplaySnapshot {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub duration_ms: u64,
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
    pub video_packets: Vec<EncodedVideoPacket>,
    pub stems: [Vec<f32>; 4],
    pub thumbs: Vec<(u32, u32, Arc<[u8]>)>,
}

impl ReplaySnapshot {
    /// Persists this snapshot as a complete Replayo clip bundle (`clip.mp4`, 4 separate WAV stems,
    /// `filmstrip.bin`, and `clip.json`) ready for Dashboard hover-scrubbing and FilmCraft editing.
    pub fn write_bundle(
        &self,
        clips_root: &Path,
        game_name: &str,
        exe_name: &str,
        audio_settings: &AudioTrackSettings,
    ) -> Result<ClipEntry, String> {
        let folder = new_bundle_dir(clips_root, game_name, ClipKind::Clip);
        std::fs::create_dir_all(&folder).map_err(|e| format!("failed to create {}: {e}", folder.display()))?;

        let clip_mp4 = folder.join("clip.mp4");
        let filmstrip_path = folder.join("filmstrip.bin");
        let fcproj_path = folder.join("project.fcproj");

        let stem_kinds = [
            (AudioStemKind::Game, audio_settings.separate_game_audio, audio_settings.game_gain_db),
            (AudioStemKind::Discord, audio_settings.separate_discord_audio, audio_settings.discord_gain_db),
            (AudioStemKind::Other, audio_settings.separate_other_audio, audio_settings.other_gain_db),
            (AudioStemKind::Microphone, audio_settings.capture_microphone, audio_settings.mic_gain_db),
        ];

        let mut stem_infos = Vec::new();
        let mut mix_inputs: Vec<(&[f32], f32)> = Vec::new();
        let audio_frames = self.stems[0].len() / 2;

        for (idx, (kind, enabled, gain_db)) in stem_kinds.into_iter().enumerate() {
            if !enabled {
                continue;
            }
            let active = has_audible_signal(&self.stems[idx]);
            // Never attach an empty Discord stem when Discord was not open / had no audio.
            if kind == AudioStemKind::Discord && !active {
                continue;
            }
            let wav_path = folder.join(kind.file_name());
            write_stereo_f32_as_i16_wav(&wav_path, SAMPLE_RATE, &self.stems[idx])?;
            mix_inputs.push((&self.stems[idx], gain_db));
            stem_infos.push(AudioStemInfo {
                kind,
                track_name: kind.display_name().into(),
                path: wav_path,
                has_audio: active,
            });
        }

        let mixed = (!mix_inputs.is_empty()).then(|| mix_stems_stereo(&mix_inputs, audio_frames));
        write_clip_mp4(
            &clip_mp4,
            self.width as u16,
            self.height as u16,
            CAPTURE_TIMESCALE,
            self.sps.clone(),
            self.pps.clone(),
            &self.video_packets,
            mixed.as_deref(),
        )?;

        if !self.thumbs.is_empty() {
            let _ = write_filmstrip_from_rgba_samples(&filmstrip_path, &self.thumbs);
        }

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
    pub thumbs: Vec<BufferedThumbSample>,
    /// Opened with the first video packet; packets are written to disk instead of piling up in RAM.
    muxer: Option<ClipMuxer>,
    /// The newest packet, written once the next one shows how long it stays on screen.
    pending: Option<EncodedVideoPacket>,
    grid: FrameGrid,
    write_error: Option<String>,
    wav_writers: [Option<StreamingWavWriter>; 4],
    stem_audible: [bool; 4],
    audio_frames_written: usize,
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
            thumbs: Vec::new(),
            muxer: None,
            pending: None,
            grid: FrameGrid::default(),
            write_error: None,
            wav_writers: writers,
            stem_audible: [false; 4],
            audio_frames_written: 0,
            audio_settings,
        })
    }

    pub fn push_video(&mut self, ts_ms: u64, sps: &[u8], pps: &[u8], packet: EncodedVideoPacket) {
        if self.sps.is_empty() && !sps.is_empty() {
            self.sps = sps.to_vec();
        }
        if self.pps.is_empty() && !pps.is_empty() {
            self.pps = pps.to_vec();
        }
        self.last_ms = ts_ms.max(self.last_ms);
        if self.sps.is_empty() || self.pps.is_empty() {
            return;
        }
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

    pub fn push_thumb(&mut self, ts_ms: u64, width: u32, height: u32, rgba: Arc<[u8]>) {
        if let Some(last) = self.thumbs.last()
            && ts_ms.saturating_sub(last.timestamp_ms) < 500
        {
            return;
        }
        if self.thumbs.len() < 48 {
            self.thumbs.push(BufferedThumbSample {
                timestamp_ms: ts_ms,
                width,
                height,
                rgba,
            });
        }
    }

    pub fn push_audio(&mut self, stem_idx: usize, interleaved_lr_48k: &[f32]) {
        if stem_idx >= 4 || interleaved_lr_48k.is_empty() {
            return;
        }
        if !self.stem_audible[stem_idx] && has_audible_signal(interleaved_lr_48k) {
            self.stem_audible[stem_idx] = true;
        }
        if let Some(w) = self.wav_writers[stem_idx].as_mut() {
            let _ = w.write_stereo_f32(interleaved_lr_48k);
        }
        if stem_idx == 0 {
            self.audio_frames_written += interleaved_lr_48k.len() / 2;
        }
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.last_ms.saturating_sub(self.start_ms)
    }

    pub fn finish(mut self) -> Result<ClipEntry, String> {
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

        if !self.thumbs.is_empty() {
            let sampled: Vec<(u32, u32, Arc<[u8]>)> = if self.thumbs.len() <= DEFAULT_FRAME_COUNT {
                self.thumbs.iter().map(|t| (t.width, t.height, Arc::clone(&t.rgba))).collect()
            } else {
                (0..DEFAULT_FRAME_COUNT)
                    .map(|i| {
                        let idx = i * (self.thumbs.len() - 1) / (DEFAULT_FRAME_COUNT - 1);
                        let t = &self.thumbs[idx];
                        (t.width, t.height, Arc::clone(&t.rgba))
                    })
                    .collect()
            };
            let _ = write_filmstrip_from_rgba_samples(&filmstrip_path, &sampled);
        }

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

fn sample_thumbs(
    thumbs: &VecDeque<BufferedThumbSample>,
    start_ts: u64,
    end_ts: u64,
    count: usize,
) -> Vec<(u32, u32, Arc<[u8]>)> {
    let in_range: Vec<&BufferedThumbSample> = thumbs
        .iter()
        .filter(|t| t.timestamp_ms >= start_ts && t.timestamp_ms <= end_ts)
        .collect();
    if in_range.is_empty() {
        return Vec::new();
    }
    if in_range.len() <= count {
        return in_range.iter().map(|t| (t.width, t.height, Arc::clone(&t.rgba))).collect();
    }
    (0..count)
        .map(|i| {
            let idx = i * (in_range.len() - 1) / (count - 1);
            let t = in_range[idx];
            (t.width, t.height, Arc::clone(&t.rgba))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video_capture::{CraftH264Encoder, VideoEncoder, blank_yuv};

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
        let audio = vec![0.1f32; SAMPLE_RATE as usize * 2 / fps as usize];
        let mut bytes_after = Vec::new();
        for frame in 0..fps * 600 {
            ring.push_video(frame * 1000 / fps, packet(frame, fps, packet_bytes));
            for stem in 0..4 {
                ring.push_audio(stem, &audio);
            }
            if frame == fps * 60 || frame == fps * 600 - 1 {
                bytes_after.push(ring.buffered_bytes());
            }
        }
        // 30 s window + 2.5 s margin + the keyframe group the cutoff falls in.
        assert!(ring.video.len() <= 34 * fps as usize, "{} packets kept", ring.video.len());
        assert!(ring.video[0].packet.keyframe);
        let audio_cap = ReplayRingBuffer::max_audio_samples(30_000);
        assert!(ring.audio.iter().all(|a| a.capacity() == audio_cap));
        let growth = bytes_after[1].abs_diff(bytes_after[0]);
        assert!(growth <= fps as usize * packet_bytes, "grew by {growth} bytes in nine minutes");
    }

    #[test]
    fn shortening_the_window_releases_audio() {
        let mut ring = ReplayRingBuffer::new(60, 1280, 720, 60);
        ring.push_audio(0, &vec![0.5f32; SAMPLE_RATE as usize * 2 * 62]);
        ring.set_window_secs(15);
        assert!(ring.audio[0].capacity() < SAMPLE_RATE as usize * 2 * 20);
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
            rec.push_audio(0, &audio);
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
            .snapshot()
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
        let packets = ring.snapshot().unwrap().video_packets;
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
            ring.push_audio(0, &vec![0.1f32; SAMPLE_RATE as usize * 2]);
            ring.push_audio(1, &vec![0.2f32; SAMPLE_RATE as usize * 2]);
            ring.push_audio(2, &vec![0.05f32; SAMPLE_RATE as usize * 2]);
            ring.push_audio(3, &vec![0.3f32; SAMPLE_RATE as usize * 2]);
        }

        let snap = ring.snapshot().unwrap();
        assert!(snap.video_packets[0].keyframe);
        assert!(snap.duration_ms >= 29_000 && snap.duration_ms <= 32_500);
        assert_eq!(snap.stems[0].len(), snap.stems[1].len());
        assert_eq!(snap.stems[1].len(), snap.stems[3].len());
    }
}
