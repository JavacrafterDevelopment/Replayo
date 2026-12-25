//! Records with the graphics card's own video encoder (NVIDIA's NVENC), which leaves the processor
//! to the game.
//!
//! A driver that faults ends the process it runs in. So a second Replayo process records a moment of
//! nothing first, and only if that worked is the encoder offered to the capture engine. While it
//! starts in this process a [`StartMark`] is on disk: if Replayo dies there, the next run records
//! with the processor.

use std::sync::{Once, OnceLock};
use std::thread;
use std::time::Instant;

use filmcraft_platform::nvenc::{Config, Nvenc, Packet, Profile};
use replayo_capture::video_capture::{
    VideoEncoder, YuvPlanes, blank_yuv, expect_hardware_encoder, offer_hardware_encoder,
};
use replayo_core::mp4_mux::EncodedVideoPacket;
use replayo_core::settings::{ReplayoSettings, app_data_dir};

use crate::editor_graphics::{MarkHeld, SETTLE, StartMark};
use crate::encoder_check::{ANSWER_TIMEOUT, CheckingProcess, say};

/// Starts Replayo as the process that tries the encoder.
pub const CHILD_ARG: &str = "--try-recording-encoder";
const WORKS: &str = "works";
const FAILED: &str = "failed ";
/// Pictures the card may still be working on. A clip is written 300 ms after its hotkey, so the last
/// ones must be out by then, also at 30 frames a second.
const IN_FLIGHT: usize = 2;
/// The pictures in flight and the one being handed over. At 4K each takes 13 MB of RAM.
const BUFFERS: usize = IN_FLIGHT + 1;
/// More than the encoder holds back, so that pictures also come out before the end.
const TRIAL_FRAMES: i64 = 30;

fn start_mark() -> &'static StartMark {
    static MARK: OnceLock<StartMark> = OnceLock::new();
    MARK.get_or_init(|| StartMark::new(app_data_dir().join("recording-graphics-start")))
}

/// Turns the graphics card's encoder off if Replayo ended while it was starting. Returns what to
/// tell the user.
pub fn turn_off_after_crash(settings: &mut ReplayoSettings) -> Option<String> {
    if !start_mark().take_failure() || !settings.capture.graphics_encoder {
        return None;
    }
    log::error!("Replayo closed last time while the graphics card's video encoder was starting");
    settings.capture.graphics_encoder = false;
    if let Err(err) = settings.save() {
        log::warn!("Settings not saved: {err}");
    }
    Some(
        "Replayo closed last time while it was starting to record with your graphics card, so it \
         now records with the processor. You can turn it back on in Settings."
            .to_owned(),
    )
}

/// Lets capture use the graphics card once a trial has worked. The trial runs once per start, in
/// the background. Call this before capture starts, so that it waits for the result.
pub fn offer(settings: &ReplayoSettings) {
    static TRIAL: Once = Once::new();
    if !settings.capture.graphics_encoder {
        if !TRIAL.is_completed() {
            log::info!("Recording with the processor: the graphics card's encoder is off in Settings");
        }
        return;
    }
    TRIAL.call_once(|| {
        expect_hardware_encoder(true);
        let spawned = thread::Builder::new()
            .name("replayo-encoder-trial".to_owned())
            .spawn(|| {
                let started = Instant::now();
                let result = try_in_child();
                log::info!("Trying the graphics card's encoder took {} ms", started.elapsed().as_millis());
                match result {
                    Ok(()) => {
                        log::info!("The graphics card can record");
                        offer_hardware_encoder(open);
                    }
                    Err(why) => {
                        log::warn!("Recording with the processor: {why}");
                        expect_hardware_encoder(false);
                    }
                }
            });
        if let Err(err) = spawned {
            log::warn!("The graphics card's encoder was not tried: {err}");
            expect_hardware_encoder(false);
        }
    });
}

/// Replayo is closing normally.
pub fn on_exit() {
    start_mark().clear();
}

fn try_in_child() -> Result<(), String> {
    let mut process = CheckingProcess::start(&[CHILD_ARG]).map_err(|e| e.to_string())?;
    let answer = process.lines.recv_timeout(ANSWER_TIMEOUT).ok();
    read_answer(answer.as_deref()).map_err(|why| match answer {
        Some(_) => why,
        None => format!("{why}; {}", process.ending()),
    })
}

fn read_answer(line: Option<&str>) -> Result<(), String> {
    match line {
        Some(WORKS) => Ok(()),
        Some(line) => Err(line.strip_prefix(FAILED).unwrap_or(line).to_owned()),
        None => Err("the graphics card's encoder crashed or did not answer".to_owned()),
    }
}

/// The checking process's side of [`try_in_child`].
pub fn answer_trial() {
    let (width, height, fps) = (1920, 1080, 60);
    let result = Nvenc::new(&config(width, height, fps, 24_000))
        .and_then(|card| try_out(&mut CardRecorder::new(card, (width, height), None), fps));
    match result {
        Ok(()) => say(WORKS, ""),
        Err(why) => say(FAILED, &why.replace(['\r', '\n'], " ")),
    }
}

/// Encodes a moment of black and checks that a playable stream comes out.
fn try_out<E: CardEncoder>(recorder: &mut CardRecorder<E>, fps: u32) -> Result<(), String> {
    let started = Instant::now();
    let picture = blank_yuv(recorder.size.0, recorder.size.1);
    let ticks = 90_000 / fps;
    let mut packets = Vec::new();
    for frame in 0..TRIAL_FRAMES {
        packets.extend(recorder.encode_yuv(&picture, frame * i64::from(ticks), ticks)?);
    }
    let early = packets.len();
    packets.extend(recorder.flush(ticks));
    log::info!(
        "The trial made {} pictures of {TRIAL_FRAMES} in {} ms, {early} of them before the end",
        packets.len(),
        started.elapsed().as_millis()
    );
    let (sps, pps) = recorder.sps_pps();
    let in_order = packets.iter().map(|p| p.pts_ticks).eq((0..TRIAL_FRAMES).map(|f| f * i64::from(ticks)));
    if !in_order || !packets[0].keyframe || sps.is_empty() || pps.is_empty() {
        return Err(format!("the encoder returned {} unusable pictures", packets.len()));
    }
    Ok(())
}

/// Constant bitrate and a keyframe every second, as the replay buffer drops whole keyframe groups.
/// Without B-frames and lookahead, pictures come back in order and soon.
fn config(width: u32, height: u32, fps: u32, bitrate_kbps: u32) -> Config {
    Config {
        width,
        height,
        fps: (fps, 1),
        bitrate_kbps,
        max_bitrate_kbps: bitrate_kbps,
        cbr: true,
        keyint: fps,
        profile: Profile::High,
        bframes: false,
        lookahead: None,
        buffers: Some(BUFFERS),
        ..Config::default()
    }
}

fn open(width: u32, height: u32, fps: u32, bitrate_kbps: u32) -> Result<Box<dyn VideoEncoder>, String> {
    let mark = start_mark().hold();
    let card = Nvenc::new(&config(width, height, fps, bitrate_kbps))?;
    Ok(Box::new(CardRecorder::new(card, (width, height), Some(mark))))
}

/// What [`CardRecorder`] needs of [`Nvenc`], so that it can be tested without a graphics card.
trait CardEncoder: Send {
    fn encode(&mut self, picture: &YuvPlanes, index: u64) -> Result<Vec<Packet>, String>;
    fn flush(&mut self) -> Result<Vec<Packet>, String>;
    fn parameter_sets(&self) -> (&[u8], &[u8]);
}

impl CardEncoder for Nvenc {
    fn encode(&mut self, picture: &YuvPlanes, index: u64) -> Result<Vec<Packet>, String> {
        let mut out = Nvenc::encode(self, &picture.y, &picture.u, &picture.v, index)?;
        out.extend(self.read_ready(IN_FLIGHT)?);
        Ok(out)
    }

    fn flush(&mut self) -> Result<Vec<Packet>, String> {
        Nvenc::flush(self)
    }

    fn parameter_sets(&self) -> (&[u8], &[u8]) {
        Nvenc::parameter_sets(self)
    }
}

struct CardRecorder<E> {
    // Closed before `starting` lets go of its mark, as the driver can also fault while closing.
    card: E,
    size: (u32, u32),
    starting: Option<(MarkHeld, Instant)>,
}

impl<E: CardEncoder> CardRecorder<E> {
    fn new(card: E, size: (u32, u32), mark: Option<MarkHeld>) -> Self {
        Self {
            card,
            size,
            starting: mark.map(|mark| (mark, Instant::now())),
        }
    }
}

/// The card counts pictures; capture counts ticks.
fn in_ticks(packets: Vec<Packet>, duration_ticks: u32) -> Vec<EncodedVideoPacket> {
    packets
        .into_iter()
        .map(|p| EncodedVideoPacket {
            avcc_data: p.data,
            keyframe: p.key,
            duration_ticks,
            pts_ticks: p.pts.saturating_mul(i64::from(duration_ticks)),
        })
        .collect()
}

impl<E: CardEncoder> VideoEncoder for CardRecorder<E> {
    fn encode_yuv(
        &mut self,
        yuv: &YuvPlanes,
        pts_ticks: i64,
        duration_ticks: u32,
    ) -> Result<Vec<EncodedVideoPacket>, String> {
        if (yuv.width, yuv.height) != self.size {
            return Err(format!(
                "a {}x{} picture for a {}x{} encoder",
                yuv.width, yuv.height, self.size.0, self.size.1
            ));
        }
        let index = u64::try_from(pts_ticks / i64::from(duration_ticks.max(1)))
            .map_err(|_| "a picture from before the start".to_owned())?;
        let packets = self.card.encode(yuv, index)?;
        if self.starting.as_ref().is_some_and(|(_, since)| since.elapsed() >= SETTLE) {
            log::info!("The graphics card's encoder has worked for {} s", SETTLE.as_secs());
            self.starting = None;
        }
        Ok(in_ticks(packets, duration_ticks))
    }

    fn flush(&mut self, duration_ticks: u32) -> Vec<EncodedVideoPacket> {
        match self.card.flush() {
            Ok(packets) => in_ticks(packets, duration_ticks),
            Err(err) => {
                log::warn!("The last pictures did not come out of the graphics card: {err}");
                Vec::new()
            }
        }
    }

    fn sps_pps(&self) -> (Vec<u8>, Vec<u8>) {
        let (sps, pps) = self.card.parameter_sets();
        (sps.to_vec(), pps.to_vec())
    }

    fn backend_name(&self) -> &'static str {
        "nvenc-h264"
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    /// Holds back pictures like NVENC does.
    #[derive(Default)]
    struct FakeCard {
        held: VecDeque<u64>,
        keyframes: bool,
        fails_at: Option<u64>,
    }

    impl FakeCard {
        fn packet(&self, index: u64) -> Packet {
            Packet {
                data: vec![0, 0, 0, 1, 0x65],
                key: self.keyframes && index.is_multiple_of(60),
                pts: index as i64,
                dts: index as i64,
            }
        }
    }

    impl CardEncoder for FakeCard {
        fn encode(&mut self, _: &YuvPlanes, index: u64) -> Result<Vec<Packet>, String> {
            if self.fails_at == Some(index) {
                return Err("device removed".to_owned());
            }
            self.held.push_back(index);
            let out = if self.held.len() > 8 { self.held.pop_front() } else { None };
            Ok(out.map(|i| self.packet(i)).into_iter().collect())
        }

        fn flush(&mut self) -> Result<Vec<Packet>, String> {
            let held = std::mem::take(&mut self.held);
            Ok(held.into_iter().map(|i| self.packet(i)).collect())
        }

        fn parameter_sets(&self) -> (&[u8], &[u8]) {
            (&[0x67, 1], &[0x68, 2])
        }
    }

    fn recorder(card: FakeCard) -> CardRecorder<FakeCard> {
        CardRecorder::new(card, (64, 36), None)
    }

    #[test]
    fn pictures_keep_their_times_when_frames_were_skipped() {
        let mut rec = recorder(FakeCard { keyframes: true, ..Default::default() });
        let picture = blank_yuv(64, 36);
        let given: Vec<i64> = (0..40).filter(|f| f % 7 != 3).map(|f| f * 1_500).collect();
        let mut out = Vec::new();
        for &pts in &given {
            out.extend(rec.encode_yuv(&picture, pts, 1_500).unwrap());
        }
        assert!(!out.is_empty());
        out.extend(rec.flush(1_500));
        assert_eq!(out.iter().map(|p| p.pts_ticks).collect::<Vec<_>>(), given);
        assert!(out[0].keyframe && !out[1].keyframe);
        assert_eq!(rec.sps_pps(), (vec![0x67, 1], vec![0x68, 2]));
    }

    #[test]
    fn a_failing_card_and_a_wrong_size_are_errors() {
        let mut rec = recorder(FakeCard { fails_at: Some(1), ..Default::default() });
        let picture = blank_yuv(64, 36);
        assert!(rec.encode_yuv(&picture, 0, 1_500).is_ok());
        assert_eq!(rec.encode_yuv(&picture, 1_500, 1_500).unwrap_err(), "device removed");
        assert!(rec.encode_yuv(&blank_yuv(32, 18), 3_000, 1_500).is_err());
    }

    #[test]
    fn the_trial_only_accepts_a_playable_stream() {
        let good = FakeCard { keyframes: true, ..Default::default() };
        assert_eq!(try_out(&mut recorder(good), 60), Ok(()));
        assert!(try_out(&mut recorder(FakeCard::default()), 60).is_err());
        let failing = FakeCard { keyframes: true, fails_at: Some(12), ..Default::default() };
        assert!(try_out(&mut recorder(failing), 60).is_err());
    }

    #[test]
    fn no_answer_means_the_driver_crashed() {
        assert_eq!(read_answer(Some("works")), Ok(()));
        assert_eq!(read_answer(Some("failed no NVIDIA adapter")).unwrap_err(), "no NVIDIA adapter");
        assert!(read_answer(None).is_err());
    }

    #[test]
    fn the_mark_goes_once_the_encoder_is_closed() {
        let path = std::env::temp_dir().join(format!("replayo-recording-{}", std::process::id()));
        let mark = StartMark::new(path.clone());
        let mut rec = CardRecorder::new(FakeCard::default(), (64, 36), Some(mark.hold()));
        rec.encode_yuv(&blank_yuv(64, 36), 0, 1_500).unwrap();
        assert!(path.exists());
        rec.starting.as_mut().unwrap().1 -= SETTLE;
        rec.encode_yuv(&blank_yuv(64, 36), 1_500, 1_500).unwrap();
        assert!(!path.exists(), "still marked after the encoder has settled");

        let closed_early = CardRecorder::new(FakeCard::default(), (64, 36), Some(mark.hold()));
        drop(closed_early);
        assert!(!path.exists());
    }
}
