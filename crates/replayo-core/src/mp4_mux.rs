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

    let avcc = AvcConfig::new(vec![sps], vec![pps], 4);
    let v_entry = SampleEntry::avc(avcc, width, height);
    let v_track = mux
        .add_track(TrackConfig::new(v_entry, timescale))
        .map_err(|e| format!("add video track failed: {e}"))?;

    let a_track_and_enc = if let Some(stereo) = mixed_stereo_48k {
        if stereo.len() >= 2 {
            let enc = AacEncoder::new(AacEncoderConfig::cbr(48_000, 2, 192_000))
                .map_err(|e| format!("AAC encoder init failed: {e}"))?;
            let a_entry = SampleEntry::aac(enc.audio_specific_config(), 2, 48_000);
            let mut a_cfg = TrackConfig::new(a_entry, 48_000);
            a_cfg.media_start = Some(i64::from(enc.priming_samples()));
            let track = mux
                .add_track(a_cfg)
                .map_err(|e| format!("add audio track failed: {e}"))?;
            Some((track, enc, stereo))
        } else {
            None
        }
    } else {
        None
    };

    for pkt in video_packets {
        mux.write_sample(
            v_track,
            WriteSample {
                data: &pkt.avcc_data,
                duration: pkt.duration_ticks.max(1),
                composition_offset: 0,
                is_sync: pkt.keyframe,
            },
        )
        .map_err(|e| format!("write video sample failed: {e}"))?;
    }

    if let Some((a_track, mut enc, stereo)) = a_track_and_enc {
        let frames = stereo.len() / 2;
        let mut left = Vec::with_capacity(frames);
        let mut right = Vec::with_capacity(frames);
        for [l, r] in stereo.as_chunks::<2>().0 {
            left.push(*l);
            right.push(*r);
        }
        for chunk_start in (0..frames).step_by(1024) {
            let end = (chunk_start + 1024).min(frames);
            let units = enc.encode(&[&left[chunk_start..end], &right[chunk_start..end]]);
            for au in units {
                mux.write_sample(
                    a_track,
                    WriteSample {
                        data: &au,
                        duration: 1024,
                        composition_offset: 0,
                        is_sync: true,
                    },
                )
                .map_err(|e| format!("write audio sample failed: {e}"))?;
            }
        }
        for au in enc.flush() {
            mux.write_sample(
                a_track,
                WriteSample {
                    data: &au,
                    duration: 1024,
                    composition_offset: 0,
                    is_sync: true,
                },
            )
            .map_err(|e| format!("flush audio sample failed: {e}"))?;
        }
    }

    mux.finish_faststart()
        .map_err(|e| format!("Mp4Writer finish failed: {e}"))?;
    Ok(())
}
