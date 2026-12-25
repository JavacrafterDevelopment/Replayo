use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

/// Standard sample rate used across all Replayo separated audio stems.
pub const SAMPLE_RATE: u32 = 48_000;

/// Quantizes one `f32` sample to 16-bit PCM; non-finite samples become silence.
pub fn f32_to_i16(s: f32) -> i16 {
    let clamped = if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 };
    (clamped * 32767.0).round() as i16
}

/// Writes interleaved stereo `f32` PCM samples (`L, R, L, R, ...`) as a 16-bit PCM WAV file.
pub fn write_stereo_f32_as_i16_wav(path: &Path, sample_rate: u32, interleaved_lr: &[f32]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    let file = File::create(path).map_err(|e| format!("failed to create {}: {e}", path.display()))?;
    let mut w = BufWriter::new(file);
    let channels: u16 = 2;
    let bits_per_sample: u16 = 16;
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = sample_rate * u32::from(block_align);
    let sample_count = interleaved_lr.len() - (interleaved_lr.len() % 2);
    let data_bytes = (sample_count * 2) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);

    w.write_all(b"RIFF").map_err(|e| e.to_string())?;
    w.write_all(&riff_size.to_le_bytes()).map_err(|e| e.to_string())?;
    w.write_all(b"WAVE").map_err(|e| e.to_string())?;
    w.write_all(b"fmt ").map_err(|e| e.to_string())?;
    w.write_all(&16u32.to_le_bytes()).map_err(|e| e.to_string())?;
    w.write_all(&1u16.to_le_bytes()).map_err(|e| e.to_string())?;
    w.write_all(&channels.to_le_bytes()).map_err(|e| e.to_string())?;
    w.write_all(&sample_rate.to_le_bytes()).map_err(|e| e.to_string())?;
    w.write_all(&byte_rate.to_le_bytes()).map_err(|e| e.to_string())?;
    w.write_all(&block_align.to_le_bytes()).map_err(|e| e.to_string())?;
    w.write_all(&bits_per_sample.to_le_bytes()).map_err(|e| e.to_string())?;
    w.write_all(b"data").map_err(|e| e.to_string())?;
    w.write_all(&data_bytes.to_le_bytes()).map_err(|e| e.to_string())?;

    for &s in &interleaved_lr[..sample_count] {
        let q = f32_to_i16(s);
        w.write_all(&q.to_le_bytes()).map_err(|e| e.to_string())?;
    }
    w.flush().map_err(|e| e.to_string())
}

/// Streaming WAV writer for plain full-length recordings so audio doesn't accumulate unboundedly in RAM.
pub struct StreamingWavWriter {
    writer: BufWriter<File>,
    data_bytes: u64,
}

impl StreamingWavWriter {
    pub fn create(path: &Path, sample_rate: u32) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
        let file = File::create(path).map_err(|e| format!("failed to create {}: {e}", path.display()))?;
        let mut writer = BufWriter::new(file);
        let channels: u16 = 2;
        let bits_per_sample: u16 = 16;
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * u32::from(block_align);

        writer.write_all(b"RIFF").map_err(|e| e.to_string())?;
        writer.write_all(&36u32.to_le_bytes()).map_err(|e| e.to_string())?;
        writer.write_all(b"WAVE").map_err(|e| e.to_string())?;
        writer.write_all(b"fmt ").map_err(|e| e.to_string())?;
        writer.write_all(&16u32.to_le_bytes()).map_err(|e| e.to_string())?;
        writer.write_all(&1u16.to_le_bytes()).map_err(|e| e.to_string())?;
        writer.write_all(&channels.to_le_bytes()).map_err(|e| e.to_string())?;
        writer.write_all(&sample_rate.to_le_bytes()).map_err(|e| e.to_string())?;
        writer.write_all(&byte_rate.to_le_bytes()).map_err(|e| e.to_string())?;
        writer.write_all(&block_align.to_le_bytes()).map_err(|e| e.to_string())?;
        writer.write_all(&bits_per_sample.to_le_bytes()).map_err(|e| e.to_string())?;
        writer.write_all(b"data").map_err(|e| e.to_string())?;
        writer.write_all(&0u32.to_le_bytes()).map_err(|e| e.to_string())?;
        Ok(Self { writer, data_bytes: 0 })
    }

    pub fn write_stereo_f32(&mut self, interleaved_lr: &[f32]) -> Result<(), String> {
        let count = interleaved_lr.len() - (interleaved_lr.len() % 2);
        for &s in &interleaved_lr[..count] {
            let q = f32_to_i16(s);
            self.writer.write_all(&q.to_le_bytes()).map_err(|e| e.to_string())?;
        }
        self.data_bytes += (count * 2) as u64;
        Ok(())
    }

    /// Writes samples that are 16-bit already.
    pub fn write_stereo_i16(&mut self, interleaved_lr: &[i16]) -> Result<(), String> {
        for s in interleaved_lr {
            self.writer.write_all(&s.to_le_bytes()).map_err(|e| e.to_string())?;
        }
        self.data_bytes += (interleaved_lr.len() * 2) as u64;
        Ok(())
    }

    pub fn finish(mut self) -> Result<(), String> {
        self.writer.flush().map_err(|e| e.to_string())?;
        let data_u32 = self.data_bytes.min(u64::from(u32::MAX - 36)) as u32;
        let riff_u32 = 36 + data_u32;
        let file = self.writer.get_mut();
        file.seek(SeekFrom::Start(4)).map_err(|e| e.to_string())?;
        file.write_all(&riff_u32.to_le_bytes()).map_err(|e| e.to_string())?;
        file.seek(SeekFrom::Start(40)).map_err(|e| e.to_string())?;
        file.write_all(&data_u32.to_le_bytes()).map_err(|e| e.to_string())?;
        file.flush().map_err(|e| e.to_string())
    }
}

/// Linearly resamples interleaved stereo `f32` audio from `src_rate` to `dst_rate`.
pub fn resample_stereo_linear(input: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    let frames_in = input.len() / 2;
    if frames_in == 0 || src_rate == 0 || dst_rate == 0 || src_rate == dst_rate {
        return input.to_vec();
    }
    let ratio = src_rate as f64 / dst_rate as f64;
    let frames_out = ((frames_in as f64) / ratio).round().max(1.0) as usize;
    let mut out = Vec::with_capacity(frames_out * 2);
    for i in 0..frames_out {
        let pos = i as f64 * ratio;
        let idx = (pos.floor() as usize).min(frames_in - 1);
        let next = (idx + 1).min(frames_in - 1);
        let frac = (pos - idx as f64) as f32;
        let l = input[idx * 2] * (1.0 - frac) + input[next * 2] * frac;
        let r = input[idx * 2 + 1] * (1.0 - frac) + input[next * 2 + 1] * frac;
        out.push(l);
        out.push(r);
    }
    out
}

/// Mixes multiple aligned stereo `f32` buffers (with optional dB gain per stem) into one clipped stereo buffer.
pub fn mix_stems_stereo(stems: &[(&[f32], f32)], target_frames: usize) -> Vec<f32> {
    let mut mixed = vec![0.0f32; target_frames * 2];
    for &(samples, gain_db) in stems {
        let lin = if gain_db <= -90.0 { 0.0 } else { 10.0f32.powf(gain_db / 20.0) };
        let copy_len = samples.len().min(mixed.len());
        for (dst, &src) in mixed[..copy_len].iter_mut().zip(&samples[..copy_len]) {
            *dst += src * lin;
        }
    }
    for s in &mut mixed {
        *s = if s.is_finite() { s.clamp(-0.99, 0.99) } else { 0.0 };
    }
    mixed
}

/// Simple true-zero-crossing check to measure whether a WAV buffer actually contains non-silent audio.
pub fn has_audible_signal(interleaved_lr: &[f32]) -> bool {
    interleaved_lr.iter().any(|&s| s.abs() > 0.0005)
}

/// [`has_audible_signal`] for 16-bit samples.
pub fn has_audible_i16(interleaved_lr: &[i16]) -> bool {
    interleaved_lr.iter().any(|s| s.unsigned_abs() > 16)
}
