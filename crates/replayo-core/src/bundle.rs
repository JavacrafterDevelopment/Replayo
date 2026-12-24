use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use serde_json::{Value, json};

use filmcraft_engine::Session;
use filmcraft_project::{Label, SequenceSettings, Track, TrackKind};
use filmcraft_time::{FrameRate, Tick, TimeRange};

use crate::library::{AudioStemKind, ClipEntry, VIDEO_TRACK_NAME};

/// Opens an existing FilmCraft `.fcproj` for `clip` if present, or constructs a cohesive
/// multi-track project directly in `session` with:
/// - `V1 - Game Video` (`clip.mp4` video stream only)
/// - `A1 - Game Audio` (`game.wav`)
/// - `A2 - Voice Chat` (`discord.wav`)
/// - `A3 - Other Sounds` (`other.wav`)
/// - `A4 - Mic Input` (`mic.wav`)
///
/// The numbers follow the tracks, so a clip without voice chat has its microphone on A3.
pub fn open_clip_in_filmcraft_session(session: &mut Session, clip: &ClipEntry) -> Result<(), String> {
    if clip.fcproj_path.exists() {
        log::info!("Opening the clip's project {}", clip.fcproj_path.display());
        session
            .execute(
                "file.open",
                json!({
                    "path": clip.fcproj_path.to_string_lossy(),
                    "force": true,
                }),
            )
            .map_err(|e| format!("failed to open {}: {e}", clip.fcproj_path.display()))?;
        rename_old_tracks(session);
        return Ok(());
    }

    log::info!("Making a project for {}", clip.video_path.display());
    session
        .execute(
            "file.newProject",
            json!({
                "name": clip.title,
                "force": true,
            }),
        )
        .map_err(|e| format!("failed to initialize Video Editor project: {e}"))?;

    let video_item_id = import_single_file(session, &clip.video_path.to_string_lossy())?;

    let mut imported_stems = Vec::new();
    for stem in &clip.stems {
        match import_single_file(session, &stem.path.to_string_lossy()) {
            Ok(item_id) => imported_stems.push((stem.kind, item_id)),
            Err(err) => log::warn!("The clip opens without its {} track: {err}", stem.kind.display_name()),
        }
    }

    let fps = match clip.fps {
        120 => FrameRate::new(120, 1),
        60 => FrameRate::FPS_60,
        30 => FrameRate::FPS_30,
        other if other > 0 => FrameRate::new(i64::from(other), 1),
        _ => FrameRate::FPS_60,
    };

    let seq_settings = SequenceSettings {
        width: clip.width.max(64),
        height: clip.height.max(64),
        frame_rate: fps,
        preset: format!("{}p {}", clip.height, clip.fps),
        sample_rate: 48_000,
        ..SequenceSettings::default()
    };
    if let Err(e) = seq_settings.validate() {
        return Err(format!("invalid sequence settings: {e}"));
    }

    let project = Arc::make_mut(&mut session.project);
    let seq_bin = project.add_bin("Clips", None);
    let audio_track_count = if imported_stems.is_empty() { 1 } else { imported_stems.len() };
    let seq_id = project.new_sequence(&clip.title, seq_settings, 1, audio_track_count, Some(seq_bin));

    // Rename tracks with clear Replayo labels and color-code each separated source.
    let v_dur = project
        .item(video_item_id)
        .map(|it| it.duration())
        .filter(|d| *d > Tick::ZERO)
        .unwrap_or_else(|| Tick::from_seconds_f64((clip.duration_ms.max(1000)) as f64 / 1000.0));

    let v_range = TimeRange::new(Tick::ZERO, fps.snap(v_dur).max(fps.frame_duration()));
    let mut v_item = project
        .make_track_item(video_item_id, TrackKind::Video, Tick::ZERO, v_range, fps)
        .ok_or_else(|| "failed to place video clip on V1".to_string())?;
    v_item.label = Label::Iris;
    v_item.scale_to_frame = true;
    v_item.name = VIDEO_TRACK_NAME.into();

    let mut audio_placements = Vec::new();
    if imported_stems.is_empty() {
        // Adopted standalone video file: place its embedded audio stream on A1.
        if let Some(mut a_item) = project.make_track_item(video_item_id, TrackKind::Audio, Tick::ZERO, v_range, fps) {
            a_item.label = Label::Cerulean;
            audio_placements.push((0usize, "A1 - Clip Audio".to_string(), Label::Cerulean, a_item));
        }
    } else {
        for (idx, (kind, item_id)) in imported_stems.iter().enumerate() {
            let a_dur = project
                .item(*item_id)
                .map(|it| it.duration())
                .filter(|d| *d > Tick::ZERO)
                .unwrap_or(v_range.duration);
            let a_range = TimeRange::new(Tick::ZERO, fps.snap(a_dur).max(fps.frame_duration()));
            if let Some(mut a_item) = project.make_track_item(*item_id, TrackKind::Audio, Tick::ZERO, a_range, fps) {
                let label = stem_label(*kind);
                a_item.label = label;
                let track_name = kind.track_name(idx);
                a_item.name = track_name.clone();
                audio_placements.push((idx, track_name, label, a_item));
            }
        }
    }

    let existing_audio = project
        .sequence(seq_id)
        .map(|s| s.audio_tracks.len())
        .unwrap_or(0);
    let extra_track_ids: Vec<_> = (existing_audio..audio_placements.len())
        .map(|_| filmcraft_project::TrackId(project.alloc_id()))
        .collect();

    if let Some(seq) = project.sequence_mut(seq_id) {
        if let Some(v1) = seq.video_tracks.get_mut(0) {
            v1.name = VIDEO_TRACK_NAME.into();
            v1.label = Some(Label::Iris);
            v1.items.push(v_item);
        }
        for next_id in extra_track_ids {
            seq.audio_tracks
                .push(Track::new(next_id, TrackKind::Audio, format!("A{}", seq.audio_tracks.len() + 1)));
        }
        for (idx, track_name, label, item) in audio_placements {
            if let Some(track) = seq.audio_tracks.get_mut(idx) {
                track.name = track_name;
                track.label = Some(label);
                track.items.push(item);
            }
        }
    }

    session.state.active_sequence = Some(seq_id);
    session.state.open_sequences = vec![seq_id];
    session.state.playheads.insert(seq_id, Tick::ZERO);
    session.revision += 1;

    if let Some(parent) = clip.fcproj_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let save_res = session.execute(
        "file.saveAs",
        json!({
            "path": clip.fcproj_path.to_string_lossy(),
        }),
    );
    match save_res {
        Ok(_) => session.saved_revision = session.revision,
        Err(err) => log::warn!("The clip's project was not saved to {}: {err}", clip.fcproj_path.display()),
    }
    Ok(())
}

/// Gives the tracks of a project from an older version the names new projects have. Tracks the user
/// named keep their names.
fn rename_old_tracks(session: &mut Session) {
    const KINDS: [AudioStemKind; 4] = [
        AudioStemKind::Game,
        AudioStemKind::Discord,
        AudioStemKind::Other,
        AudioStemKind::Microphone,
    ];
    let Some(seq_id) = session.state.active_sequence else {
        return;
    };
    let old_name = |name: &str| KINDS.into_iter().find(|k| k.old_track_name() == name);
    let is_old = session.project.sequence(seq_id).is_some_and(|seq| {
        seq.video_tracks.iter().any(|t| t.name == "Game Video")
            || seq.audio_tracks.iter().any(|t| old_name(&t.name).is_some())
    });
    if !is_old {
        return;
    }
    let Some(seq) = Arc::make_mut(&mut session.project).sequence_mut(seq_id) else {
        return;
    };
    if let Some(v1) = seq.video_tracks.first_mut().filter(|t| t.name == "Game Video") {
        v1.name = VIDEO_TRACK_NAME.into();
    }
    for (index, track) in seq.audio_tracks.iter_mut().enumerate() {
        let Some(kind) = old_name(&track.name) else {
            continue;
        };
        track.name = kind.track_name(index);
        for item in track.items.iter_mut().filter(|i| i.name == kind.old_track_name()) {
            item.name = track.name.clone();
        }
    }
    session.revision += 1;
    session.saved_revision = session.revision;
}

fn stem_label(kind: AudioStemKind) -> Label {
    match kind {
        AudioStemKind::Game => Label::Cerulean,
        AudioStemKind::Discord => Label::Blue,
        AudioStemKind::Other => Label::Teal,
        AudioStemKind::Microphone => Label::Mango,
    }
}

fn import_single_file(session: &mut Session, path: &str) -> Result<filmcraft_project::ItemId, String> {
    let started = Instant::now();
    if !Path::new(path).exists() {
        return Err(format!("{path} is missing"));
    }
    let val = session
        .execute("file.import", json!({ "paths": [path] }))
        .map_err(|e| format!("failed to import {path}: {e}"))?;
    let id = val
        .get("items")
        .or_else(|| val.get("imported"))
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_u64)
        .map(filmcraft_project::ItemId)
        .ok_or_else(|| {
            let reason = val
                .get("errors")
                .and_then(Value::as_array)
                .and_then(|e| e.first())
                .and_then(Value::as_str)
                .unwrap_or("the Video Editor returned no item id");
            format!("failed to import {path}: {reason}")
        })?;
    log::debug!("Imported {path} in {} ms", started.elapsed().as_millis());
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{AudioStemInfo, ClipKind};
    use crate::wav::{SAMPLE_RATE, write_stereo_f32_as_i16_wav};
    use filmcraft_engine::{FsServices, Session};
    use filmcraft_project::ItemKind;

    #[test]
    fn builds_multi_track_filmcraft_project_with_separated_audio_stems() {
        let dir = std::env::temp_dir().join(format!("replayo_bundle_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let game_wav = dir.join("game.wav");
        let discord_wav = dir.join("discord.wav");
        let other_wav = dir.join("other.wav");
        let mic_wav = dir.join("mic.wav");
        let samples = vec![0.1f32; SAMPLE_RATE as usize * 2];
        for p in [&game_wav, &discord_wav, &other_wav, &mic_wav] {
            write_stereo_f32_as_i16_wav(p, SAMPLE_RATE, &samples).unwrap();
        }

        // Write a tiny valid 4-frame H264 MP4 using craft_video + mp4_mux.
        let mut enc_cfg = craft_video::h264::EncoderConfig::new(64, 64, 30, 1);
        enc_cfg.profile = craft_video::h264::Profile::Baseline;
        enc_cfg.bframes = 0;
        let mut enc = craft_video::h264::Encoder::new(enc_cfg).unwrap();
        let y = vec![128u8; 64 * 64];
        let u = vec![128u8; 32 * 32];
        let v = vec![128u8; 32 * 32];
        let frame = craft_video::h264::YuvFrame { y: &y, u: &u, v: &v, y_stride: 64, uv_stride: 32 };
        let mut pkts = Vec::new();
        let mut sps = Vec::new();
        let mut pps = Vec::new();
        for idx in 0..4i64 {
            for p in enc.try_encode(&frame, idx).unwrap() {
                let (avcc, sps_l, pps_l) = crate::mp4_mux::annexb_to_avcc(&p.data);
                if let Some(s) = sps_l.into_iter().next() { sps = s; }
                if let Some(pp) = pps_l.into_iter().next() { pps = pp; }
                pkts.push(crate::mp4_mux::EncodedVideoPacket {
                    avcc_data: avcc,
                    keyframe: p.keyframe,
                    duration_ticks: 1,
                    pts_ticks: p.pts,
                });
            }
        }
        for p in enc.flush() {
            let (avcc, sps_l, pps_l) = crate::mp4_mux::annexb_to_avcc(&p.data);
            if let Some(s) = sps_l.into_iter().next() { sps = s; }
            if let Some(pp) = pps_l.into_iter().next() { pps = pp; }
            pkts.push(crate::mp4_mux::EncodedVideoPacket {
                avcc_data: avcc,
                keyframe: p.keyframe,
                duration_ticks: 1,
                pts_ticks: p.pts,
            });
        }
        let mp4_path = dir.join("clip.mp4");
        crate::mp4_mux::write_clip_mp4(&mp4_path, 64, 64, 30, sps, pps, &pkts, Some(&samples)).unwrap();

        let clip = ClipEntry {
            id: "test-1".into(),
            title: "VALORANT Ace".into(),
            game_name: "VALORANT".into(),
            exe_name: "VALORANT.exe".into(),
            kind: ClipKind::Clip,
            created_utc: "2026-12-22T00:00:00Z".into(),
            duration_ms: 1000,
            width: 64,
            height: 64,
            fps: 30,
            favorite: false,
            folder: dir.clone(),
            video_path: mp4_path,
            filmstrip_path: dir.join("filmstrip.bin"),
            fcproj_path: dir.join("project.fcproj"),
            stems: vec![
                AudioStemInfo { kind: AudioStemKind::Game, track_name: "Game Audio".into(), path: game_wav, has_audio: true },
                AudioStemInfo { kind: AudioStemKind::Discord, track_name: "Discord".into(), path: discord_wav, has_audio: true },
                AudioStemInfo { kind: AudioStemKind::Other, track_name: "Other Audio".into(), path: other_wav, has_audio: true },
                AudioStemInfo { kind: AudioStemKind::Microphone, track_name: "Microphone".into(), path: mic_wav, has_audio: true },
            ],
            size_bytes: 0,
        };

        let mut session = Session::new(Arc::new(FsServices));
        open_clip_in_filmcraft_session(&mut session, &clip).unwrap();

        let seq_id = session.state.active_sequence.unwrap();
        let ItemKind::Sequence(seq) = &session.project.item(seq_id).unwrap().kind else {
            panic!("active item should be a sequence");
        };
        assert_eq!(seq.video_tracks.len(), 1);
        assert_eq!(seq.video_tracks[0].name, "V1 - Game Video");
        assert_eq!(seq.video_tracks[0].items.len(), 1);
        assert_eq!(seq.audio_tracks.len(), 4);
        assert_eq!(seq.audio_tracks[0].name, "A1 - Game Audio");
        assert_eq!(seq.audio_tracks[1].name, "A2 - Voice Chat");
        assert_eq!(seq.audio_tracks[2].name, "A3 - Other Sounds");
        assert_eq!(seq.audio_tracks[3].name, "A4 - Mic Input");
        assert!(seq.audio_tracks.iter().all(|t| t.items.len() == 1));
        assert!(clip.fcproj_path.exists());

        // A project from an older version, in which the user renamed one track.
        let seq = Arc::make_mut(&mut session.project).sequence_mut(seq_id).unwrap();
        seq.video_tracks[0].name = "Game Video".into();
        for (track, name) in seq.audio_tracks.iter_mut().zip(["Game Audio", "Friends", "Other Audio", "Microphone"]) {
            track.name = name.into();
        }
        session.revision += 1;
        session.execute("file.save", json!({})).unwrap();
        open_clip_in_filmcraft_session(&mut session, &clip).unwrap();
        let seq = session.project.sequence(session.state.active_sequence.unwrap()).unwrap();
        assert_eq!(seq.video_tracks[0].name, "V1 - Game Video");
        let names: Vec<&str> = seq.audio_tracks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["A1 - Game Audio", "Friends", "A3 - Other Sounds", "A4 - Mic Input"]);
        assert!(!session.is_dirty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
