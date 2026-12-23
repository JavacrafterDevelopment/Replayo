use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use replayo_core::filmstrip::{DEFAULT_FRAME_COUNT, write_filmstrip_from_rgba_samples};
use replayo_core::library::{AudioStemInfo, AudioStemKind, ClipEntry, ClipKind, new_bundle_dir};
use replayo_core::mp4_mux::{EncodedVideoPacket, write_clip_mp4};
use replayo_core::wav::{
    SAMPLE_RATE, StreamingWavWriter, has_audible_signal, mix_stems_stereo, write_stereo_f32_as_i16_wav,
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
    /// Interleaved 48kHz stereo f32 samples per stem: [Game, Discord, Other, Mic].
    audio: [VecDeque<f32>; 4],
}

impl ReplayRingBuffer {
    pub fn new(window_secs: u32, width: u32, height: u32, fps: u32) -> Self {
        let window_ms = u64::from(window_secs.max(5)) * 1000;
        let max_audio_floats = Self::max_audio_floats(window_ms);
        Self {
            window_ms,
            width,
            height,
            fps: fps.max(1),
            sps: Vec::new(),
            pps: Vec::new(),
            video: VecDeque::with_capacity(fps as usize * window_secs as usize + 64),
            thumbs: VecDeque::with_capacity(64),
            audio: [
                VecDeque::with_capacity(max_audio_floats),
                VecDeque::with_capacity(max_audio_floats),
                VecDeque::with_capacity(max_audio_floats),
                VecDeque::with_capacity(max_audio_floats),
            ],
        }
    }

    fn max_audio_floats(window_ms: u64) -> usize {
        // Keep +2 seconds of headroom so audio never comes up shorter than the keyframe-aligned video.
        let secs = (window_ms / 1000) as usize + 2;
        secs * SAMPLE_RATE as usize * 2
    }

    pub fn set_window_secs(&mut self, window_secs: u32) {
        self.window_ms = u64::from(window_secs.max(5)) * 1000;
        self.trim_old();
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
        let ring = &mut self.audio[stem_idx];
        ring.extend(interleaved_lr_48k.iter().copied());
        let cap = Self::max_audio_floats(self.window_ms);
        if ring.len() > cap {
            let excess = ring.len() - cap;
            // Always drop pairs so stereo L/R alignment is never inverted.
            let drop_count = excess - (excess % 2);
            ring.drain(..drop_count);
        }
    }

    fn trim_old(&mut self) {
        let Some(latest_ts) = self.video.back().map(|v| v.timestamp_ms) else {
            return;
        };
        let keep_after = latest_ts.saturating_sub(self.window_ms + 2500);
        // Never discard the last keyframe before `keep_after` so snapshots start cleanly.
        while self.video.len() > 1 {
            let second_is_key_before_cutoff = self
                .video
                .get(1)
                .is_some_and(|p| p.packet.keyframe && p.timestamp_ms <= keep_after);
            let first_too_old = self.video.front().is_some_and(|p| p.timestamp_ms < keep_after);
            if second_is_key_before_cutoff || (first_too_old && self.video.get(1).is_some_and(|p| p.packet.keyframe)) {
                self.video.pop_front();
            } else {
                break;
            }
        }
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
        let packets: Vec<EncodedVideoPacket> = self.video.iter().skip(start_idx).map(|v| v.packet.clone()).collect();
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
                out[pad + dst_idx] = sample;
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
            self.fps,
            self.sps.clone(),
            self.pps.clone(),
            &self.video_packets,
            mixed.as_deref(),
        )?;

        if !self.thumbs.is_empty() {
            let _ = write_filmstrip_from_rgba_samples(&filmstrip_path, &self.thumbs);
        }

        let now = Utc::now();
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
    pub video_packets: Vec<EncodedVideoPacket>,
    pub thumbs: Vec<BufferedThumbSample>,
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
            video_packets: Vec::new(),
            thumbs: Vec::new(),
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
        self.video_packets.push(packet);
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

        // Build mixed preview audio from Game + Discord + Other + Mic WAVs if small enough, or from Game WAV.
        let mixed = build_mixed_preview_from_wavs(&stem_infos, &self.audio_settings);
        write_clip_mp4(
            &clip_mp4,
            self.width as u16,
            self.height as u16,
            self.fps,
            self.sps,
            self.pps,
            &self.video_packets,
            mixed.as_deref(),
        )?;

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
        };
        entry.save_metadata()?;
        Ok(entry)
    }
}

fn build_mixed_preview_from_wavs(stems: &[AudioStemInfo], settings: &AudioTrackSettings) -> Option<Vec<f32>> {
    let mut loaded: Vec<(Vec<f32>, f32)> = Vec::new();
    let mut max_frames = 0usize;
    for stem in stems {
        if let Ok(samples) = read_i16_wav_as_stereo_f32(&stem.path) {
            let gain = match stem.kind {
                AudioStemKind::Game => settings.game_gain_db,
                AudioStemKind::Discord => settings.discord_gain_db,
                AudioStemKind::Other => settings.other_gain_db,
                AudioStemKind::Microphone => settings.mic_gain_db,
            };
            max_frames = max_frames.max(samples.len() / 2);
            loaded.push((samples, gain));
        }
    }
    if max_frames == 0 {
        return None;
    }
    let refs: Vec<(&[f32], f32)> = loaded.iter().map(|(v, g)| (v.as_slice(), *g)).collect();
    Some(mix_stems_stereo(&refs, max_frames))
}

fn read_i16_wav_as_stereo_f32(path: &Path) -> Result<Vec<f32>, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("invalid WAV".into());
    }
    let pcm = &bytes[44..];
    let mut out = Vec::with_capacity(pcm.len() / 2);
    for &[b0, b1] in pcm.as_chunks::<2>().0 {
        let s = i16::from_le_bytes([b0, b1]);
        out.push(f32::from(s) / 32768.0);
    }
    Ok(out)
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
