use std::fs::File;
use std::io::{BufReader, BufWriter, Cursor, Read, Write};
use std::path::Path;
use std::sync::Arc;

use filmcraft_codecs::Mp4Source;
use filmcraft_engine::FsServices;
use filmcraft_engine::Services as _;
use filmcraft_frame::VideoFrame;
use filmcraft_media::cancel::with_background;
use filmcraft_media::{FrameRequest, MediaSource};
use filmcraft_time::Tick;
use image::imageops::FilterType;
use image::{ImageFormat, RgbImage, RgbaImage};

const MAGIC: &[u8; 4] = b"RFS1";
pub const DEFAULT_FRAME_COUNT: usize = 16;
const THUMB_MAX_WIDTH: u32 = 320;
const THUMB_MAX_HEIGHT: u32 = 180;
/// The still on a clip's card is drawn larger than the scrub frames, so it is kept sharper.
pub const POSTER_MAX_WIDTH: u32 = 640;
pub const POSTER_MAX_HEIGHT: u32 = 360;

/// Decoded filmstrip frames held in memory for instant cursor-scrub previews on Dashboard clip tiles.
#[derive(Clone)]
pub struct Filmstrip {
    pub frames: Vec<FilmstripFrame>,
}

#[derive(Clone)]
pub struct FilmstripFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Filmstrip {
    /// Picks the exact frame for a normalized cursor X position in `0.0..=1.0`.
    pub fn frame_at(&self, t: f32) -> Option<&FilmstripFrame> {
        if self.frames.is_empty() {
            return None;
        }
        let clamped = t.clamp(0.0, 1.0);
        let idx = ((clamped * (self.frames.len() - 1) as f32).round() as usize).min(self.frames.len() - 1);
        Some(&self.frames[idx])
    }
}

fn open_mp4(mp4_path: &Path) -> Result<Mp4Source, String> {
    let path_str = mp4_path.to_string_lossy();
    let reader = FsServices
        .reader(&path_str)
        .ok_or_else(|| "filesystem reader unavailable".to_string())?
        .map_err(|e| format!("failed to open {}: {e}", mp4_path.display()))?;
    Mp4Source::open_reader(&path_str, reader).map_err(|e| format!("failed to probe MP4 {}: {e}", mp4_path.display()))
}

/// Decodes on a few threads. Each one holds uncompressed pictures, 12 MB apiece at 4K.
fn preview_frame(source: &Mp4Source, time: Tick, scale: f32) -> filmcraft_media::Result<Arc<VideoFrame>> {
    with_background(true, || source.video_frame(FrameRequest { time, scale }))
}

/// Frees what decoding videos leaves behind for the next one: decoded frames, decoders and the
/// buffers they reuse. Whatever is in use stays.
pub fn free_decoders() {
    filmcraft_codecs::release_idle();
    filmcraft_frame::pool::trim_f32();
    filmcraft_frame::pool::trim_planes();
}

/// The still picture for a clip's card: the cached one at `poster_path`, or the frame at
/// `at_ms` of the video, which is then cached there.
pub fn load_or_create_poster(video_path: &Path, poster_path: &Path, at_ms: u64) -> Result<FilmstripFrame, String> {
    if let Ok(bytes) = std::fs::read(poster_path)
        && let Ok(img) = image::load_from_memory_with_format(&bytes, ImageFormat::Jpeg)
    {
        return Ok(frame_of(img.to_rgba8()));
    }

    let source = open_mp4(video_path)?;
    let end = source.info().duration.0.max(1);
    let at = Tick::from_seconds_f64(at_ms as f64 / 1000.0).0.clamp(0, end - 1);
    let decode = |time: Tick| preview_frame(&source, time, 0.5);
    let frame = decode(Tick(at))
        .or_else(|_| decode(Tick::ZERO))
        .map_err(|e| format!("failed decoding card picture: {e}"))?;
    let img = RgbaImage::from_raw(frame.width, frame.height, frame.to_rgba8())
        .ok_or_else(|| "invalid decoded RGBA frame size".to_string())?;
    let (w, h) = fit_dims(frame.width, frame.height, POSTER_MAX_WIDTH, POSTER_MAX_HEIGHT);
    let img = if (w, h) == img.dimensions() {
        img
    } else {
        image::imageops::resize(&img, w, h, FilterType::Triangle)
    };

    let jpeg = encode_jpeg(&image::DynamicImage::ImageRgba8(img.clone()).to_rgb8())?;
    // A read-only clips folder only costs the cache.
    let _ = write_poster(poster_path, &jpeg);
    Ok(frame_of(img))
}

fn frame_of(img: RgbaImage) -> FilmstripFrame {
    let (width, height) = img.dimensions();
    FilmstripFrame {
        width,
        height,
        rgba: img.into_raw(),
    }
}

/// Generates a 16-frame JPEG-packed filmstrip (`filmstrip.bin`) directly from an MP4 video file
/// in pure Rust so the Dashboard can scrub through every clip on hover with zero external binaries.
pub fn generate_filmstrip_from_mp4(mp4_path: &Path, out_path: &Path, frame_count: usize) -> Result<Filmstrip, String> {
    let source = open_mp4(mp4_path)?;
    let info = source.info().clone();
    let duration_ticks = info.duration.0.max(1);
    let count = frame_count.clamp(4, 32);

    let mut frames = Vec::with_capacity(count);
    let mut encoded_jpegs = Vec::with_capacity(count);

    for i in 0..count {
        let frac = if count == 1 {
            0.0
        } else {
            i as f64 / (count - 1) as f64
        };
        // Avoid requesting the exact last tick where the last frame might already have ended.
        let tick = Tick(((duration_ticks as f64 * frac * 0.96).round() as i64).clamp(0, duration_ticks - 1));
        let frame = match preview_frame(&source, tick, 0.35) {
            Ok(f) => f,
            // Fallback to tick 0 if a late keyframe seek failed.
            Err(_) => preview_frame(&source, Tick::ZERO, 0.35)
                .map_err(|e| format!("failed decoding preview frame: {e}"))?,
        };

        let raw_rgba = frame.to_rgba8();
        let img = RgbaImage::from_raw(frame.width, frame.height, raw_rgba)
            .ok_or_else(|| "invalid decoded RGBA frame size".to_string())?;
        let (tw, th) = fit_dims(frame.width, frame.height, THUMB_MAX_WIDTH, THUMB_MAX_HEIGHT);
        let resized = if frame.width != tw || frame.height != th {
            image::imageops::resize(&img, tw, th, FilterType::Triangle)
        } else {
            img
        };
        encoded_jpegs.push(encode_jpeg(&image::DynamicImage::ImageRgba8(resized.clone()).to_rgb8())?);
        frames.push(FilmstripFrame {
            width: tw,
            height: th,
            rgba: resized.into_raw(),
        });
    }

    write_filmstrip_file(out_path, &encoded_jpegs)?;
    Ok(Filmstrip { frames })
}

/// Compresses a picture that was taken while recording, `rgb` in rows from the top, so that keeping
/// it costs kilobytes.
pub fn encode_still(width: u32, height: u32, rgb: Vec<u8>) -> Result<Vec<u8>, String> {
    let img = RgbImage::from_raw(width, height, rgb).ok_or_else(|| "invalid still size".to_string())?;
    encode_jpeg(&img)
}

fn encode_jpeg(img: &RgbImage) -> Result<Vec<u8>, String> {
    let mut jpeg = Cursor::new(Vec::new());
    img.write_to(&mut jpeg, ImageFormat::Jpeg)
        .map_err(|e| format!("failed encoding JPEG: {e}"))?;
    Ok(jpeg.into_inner())
}

/// Writes the previews of a new clip from `stills`, JPEGs in the order they were taken: the scrub
/// frames, and the middle one as the picture on its card. The video is not decoded for either.
pub fn write_previews(strip_path: &Path, poster_path: &Path, stills: &[Arc<[u8]>]) -> Result<(), String> {
    let mut frames = Vec::with_capacity(stills.len());
    for still in stills {
        let img = image::load_from_memory_with_format(still, ImageFormat::Jpeg)
            .map_err(|e| format!("failed decoding a still: {e}"))?
            .to_rgb8();
        let (w, h) = fit_dims(img.width(), img.height(), THUMB_MAX_WIDTH, THUMB_MAX_HEIGHT);
        frames.push(encode_jpeg(&image::imageops::resize(&img, w, h, FilterType::Triangle))?);
    }
    let middle = stills.get(stills.len() / 2).ok_or("no stills")?;
    write_filmstrip_file(strip_path, &frames)?;
    write_poster(poster_path, middle)
}

fn write_poster(path: &Path, jpeg: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("jpg.tmp");
    std::fs::write(&tmp, jpeg)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| format!("failed to write {}: {e}", path.display()))
}

fn write_filmstrip_file(out_path: &Path, jpegs: &[Vec<u8>]) -> Result<(), String> {
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    let tmp = out_path.with_extension("bin.tmp");
    let file = File::create(&tmp).map_err(|e| format!("failed to create {}: {e}", tmp.display()))?;
    let mut w = BufWriter::new(file);
    w.write_all(MAGIC).map_err(|e| e.to_string())?;
    w.write_all(&(jpegs.len() as u32).to_le_bytes()).map_err(|e| e.to_string())?;
    for jpeg in jpegs {
        w.write_all(&(jpeg.len() as u32).to_le_bytes()).map_err(|e| e.to_string())?;
        w.write_all(jpeg).map_err(|e| e.to_string())?;
    }
    w.flush().map_err(|e| e.to_string())?;
    drop(w);
    std::fs::rename(&tmp, out_path).map_err(|e| format!("failed to write {}: {e}", out_path.display()))
}

/// Loads a cached `filmstrip.bin` from disk into RGBA frames for dashboard tile scrubbing.
pub fn load_filmstrip(path: &Path) -> Result<Filmstrip, String> {
    let file = File::open(path).map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    let mut r = BufReader::new(file);
    let mut magic = [0u8; 4];
    r.read_exact(&mut magic).map_err(|e| e.to_string())?;
    if &magic != MAGIC {
        return Err("invalid filmstrip magic".into());
    }
    let mut count_bytes = [0u8; 4];
    r.read_exact(&mut count_bytes).map_err(|e| e.to_string())?;
    let count = u32::from_le_bytes(count_bytes).min(64) as usize;

    let mut frames = Vec::with_capacity(count);
    for _ in 0..count {
        let mut len_bytes = [0u8; 4];
        r.read_exact(&mut len_bytes).map_err(|e| e.to_string())?;
        let len = u32::from_le_bytes(len_bytes) as usize;
        if len == 0 || len > 8 * 1024 * 1024 {
            return Err("invalid thumbnail frame length".into());
        }
        let mut jpeg = vec![0u8; len];
        r.read_exact(&mut jpeg).map_err(|e| e.to_string())?;
        let img = image::load_from_memory_with_format(&jpeg, ImageFormat::Jpeg)
            .map_err(|e| format!("failed decoding filmstrip JPEG: {e}"))?
            .to_rgba8();
        let (width, height) = img.dimensions();
        frames.push(FilmstripFrame {
            width,
            height,
            rgba: img.into_raw(),
        });
    }
    Ok(Filmstrip { frames })
}

/// The size of a picture shrunk to fit `max_w` x `max_h`, keeping its shape.
pub fn fit_dims(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let sw = src_w.max(1) as f32;
    let sh = src_h.max(1) as f32;
    let scale = (max_w as f32 / sw).min(max_h as f32 / sh).min(1.0);
    let w = ((sw * scale).round() as u32).max(2);
    let h = ((sh * scale).round() as u32).max(2);
    (w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stills_become_scrub_frames_and_the_picture_on_the_card() {
        let dir = std::env::temp_dir().join(format!("replayo_fs_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (strip, poster) = (dir.join("filmstrip.bin"), dir.join("filmstrip.poster.jpg"));

        let stills: Vec<Arc<[u8]>> = (0..8u8)
            .map(|i| encode_still(640, 360, [i * 30, 100, 200].repeat(640 * 360)).unwrap().into())
            .collect();
        write_previews(&strip, &poster, &stills).unwrap();

        let loaded = load_filmstrip(&strip).unwrap();
        assert_eq!(loaded.frames.len(), 8);
        assert_eq!((loaded.frames[0].width, loaded.frames[0].height), (320, 180));
        assert!(loaded.frame_at(0.0).unwrap().rgba[0] < loaded.frame_at(1.0).unwrap().rgba[0]);
        // The cached picture is used, as there is no video here to take one from.
        let card = load_or_create_poster(&dir.join("clip.mp4"), &poster, 0).unwrap();
        assert_eq!((card.width, card.height), (640, 360));
        assert!(card.rgba[0].abs_diff(120) < 4, "the middle still, not {}", card.rgba[0]);
        assert!(write_previews(&strip, &poster, &[]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
