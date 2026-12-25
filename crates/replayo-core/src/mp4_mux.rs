use std::fs::File;
use std::path::Path;

use craft_audio::aac::{Encoder as AacEncoder, EncoderConfig as AacEncoderConfig};
use filmcraft_isobmff::{AvcConfig, Brand, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};

/// One encoded H.264 video packet in AVCC format (4-byte big-endian NAL length prefixes).
#[derive(Clone, Debug)]
pub struct EncodedVideoPacket {
    pub avcc_data: Vec<u8>,
    pub keyframe: bool,
    pub duration_ticks: u32,
    pub pts_ticks: i64,
}

/// Converts an Annex-B H.264 byte stream (0x000001 / 0x00000001 start codes) into
/// length-prefixed AVCC packets and extracts any SPS/PPS NAL units seen.
pub fn annexb_to_avcc(annexb: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let mut nals = Vec::new();
    let mut i = 0usize;
    let mut start = None;

    while i < annexb.len() {
        let sc_len = if i + 4 <= annexb.len() && annexb[i..i + 4] == [0, 0, 0, 1] {
            4
        } else if i + 3 <= annexb.len() && annexb[i..i + 3] == [0, 0, 1] {
            3
        } else {
            0
        };
        if sc_len > 0 {
            if let Some(s) = start
                && s < i
            {
                nals.push(&annexb[s..i]);
            }
            i += sc_len;
            start = Some(i);
        } else {
            i += 1;
        }
    }
    if let Some(s) = start
        && s < annexb.len()
    {
        nals.push(&annexb[s..]);
    }

    let mut avcc = Vec::with_capacity(annexb.len() + 16);
    let mut sps_list = Vec::new();
    let mut pps_list = Vec::new();

    for nal in nals {
        if nal.is_empty() {
            continue;
        }
        let nal_type = nal[0] & 0x1F;
        if nal_type == 7 {
            sps_list.push(nal.to_vec());
        } else if nal_type == 8 {
            pps_list.push(nal.to_vec());
        }
        let len = (nal.len() as u32).to_be_bytes();
        avcc.extend_from_slice(&len);
        avcc.extend_from_slice(nal);
    }

    (avcc, sps_list, pps_list)
}

/// Ticks per second of [`EncodedVideoPacket::duration_ticks`] as produced by the capture encoders.
pub const CAPTURE_TIMESCALE: u32 = 90_000;

/// Writes an MP4 incrementally: video packets go straight to disk as they are encoded, so a long
/// recording needs only the sample index in RAM instead of the whole encoded stream.
pub struct ClipMuxer {
    mux: Mp4Writer<File>,
    video_track: usize,
    video_samples: u64,
}

impl ClipMuxer {
    pub fn create(
        out_path: &Path,
        width: u16,
        height: u16,
        timescale: u32,
        sps: Vec<u8>,
        pps: Vec<u8>,
    ) -> Result<Self, String> {
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(out_path)
            .map_err(|e| format!("failed to open {}: {e}", out_path.display()))?;
        let mut mux = Mp4Writer::new(file, WriterOptions::new(Brand::Mp4))
            .map_err(|e| format!("Mp4Writer init failed: {e}"))?;
        let entry = SampleEntry::avc(AvcConfig::new(vec![sps], vec![pps], 4), width, height);
        let video_track = mux
            .add_track(TrackConfig::new(entry, timescale))
            .map_err(|e| format!("add video track failed: {e}"))?;
        Ok(Self { mux, video_track, video_samples: 0 })
    }

    pub fn write_video(&mut self, pkt: &EncodedVideoPacket) -> Result<(), String> {
        self.write_picture(&pkt.avcc_data, pkt.keyframe, pkt.duration_ticks)
    }

    /// Writes an encoded picture in AVCC format, shown for `duration_ticks`.
    pub fn write_picture(&mut self, avcc_data: &[u8], keyframe: bool, duration_ticks: u32) -> Result<(), String> {
        self.mux
            .write_sample(
                self.video_track,
                WriteSample {
                    data: avcc_data,
                    duration: duration_ticks.max(1),
                    composition_offset: 0,
                    is_sync: keyframe,
                },
            )
            .map_err(|e| format!("write video sample failed: {e}"))?;
        self.video_samples += 1;
        Ok(())
    }

    /// Finishes the file. `next_audio` yields consecutive interleaved 48 kHz stereo blocks until it
    /// returns an empty one; a file whose first block is empty gets no audio track.
    pub fn finish(mut self, mut next_audio: impl FnMut() -> Result<Vec<f32>, String>) -> Result<(), String> {
        if self.video_samples == 0 {
            return Err("cannot mux an MP4 with zero video frames".into());
        }
        let mut block = next_audio()?;
        if block.len() >= 2 {
            let mut enc = AacEncoder::new(AacEncoderConfig::cbr(48_000, 2, 192_000))
                .map_err(|e| format!("AAC encoder init failed: {e}"))?;
            let entry = SampleEntry::aac(enc.audio_specific_config(), 2, 48_000);
            let mut cfg = TrackConfig::new(entry, 48_000);
            cfg.media_start = Some(i64::from(enc.priming_samples()));
            let track = self
                .mux
                .add_track(cfg)
                .map_err(|e| format!("add audio track failed: {e}"))?;
            while block.len() >= 2 {
                for frames in block.chunks(2048) {
                    let (left, right): (Vec<f32>, Vec<f32>) =
                        frames.as_chunks::<2>().0.iter().map(|&[l, r]| (l, r)).unzip();
                    for au in enc.encode(&[&left, &right]) {
                        self.write_audio(track, &au)?;
                    }
                }
                block = next_audio()?;
            }
            for au in enc.flush() {
                self.write_audio(track, &au)?;
            }
        }
        self.mux
            .finish_faststart()
            .map_err(|e| format!("Mp4Writer finish failed: {e}"))?;
        Ok(())
    }

    fn write_audio(&mut self, track: usize, data: &[u8]) -> Result<(), String> {
        self.mux
            .write_sample(track, WriteSample { data, duration: 1024, composition_offset: 0, is_sync: true })
            .map_err(|e| format!("write audio sample failed: {e}"))
    }
}

/// Muxes H.264 AVCC video packets + mixed stereo f32 audio (AAC-LC 48 kHz) into a faststart MP4 file.
#[allow(clippy::too_many_arguments)]
pub fn write_clip_mp4(
    out_path: &Path,
    width: u16,
    height: u16,
    timescale: u32,
    sps: Vec<u8>,
    pps: Vec<u8>,
    video_packets: &[EncodedVideoPacket],
    mixed_stereo_48k: Option<&[f32]>,
) -> Result<(), String> {
    if video_packets.is_empty() {
        return Err("cannot mux an MP4 with zero video frames".into());
    }
    let mut mux = ClipMuxer::create(out_path, width, height, timescale, sps, pps)?;
    for pkt in video_packets {
        mux.write_video(pkt)?;
    }
    let mut blocks = mixed_stereo_48k.unwrap_or_default().chunks(96_000);
    mux.finish(|| Ok(blocks.next().map(<[f32]>::to_vec).unwrap_or_default()))
}
