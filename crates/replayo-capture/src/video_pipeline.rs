//! Encodes captured frames on a thread of its own, so that a slow picture does not delay the
//! capture of the next one.

use std::fmt;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use replayo_core::filmstrip::{POSTER_MAX_HEIGHT, POSTER_MAX_WIDTH, encode_still};
use replayo_core::mp4_mux::EncodedVideoPacket;

use crate::SharedState;
use crate::ring::{ReplayRingBuffer, Still};
use crate::stats::{Repeating, stats};
use crate::thread_priority;
use crate::video_capture::{
    HardwareEncoderFactory, VideoEncoder, YuvPlanes, blank_yuv, create_h264_encoder,
    give_up_hardware_encoder,
};

/// Frames that may wait for the encoder. More would only hide that it cannot keep up.
const QUEUE: usize = 4;
/// How many pictures the processor's encoder works on at the same time. More are faster, but take
/// far more memory, so it is the first number with which it keeps up.
const AT_ONCE: [u32; 3] = [1, 4, 8];

/// The number after `now` for a processor with this many threads.
fn more_at_once(now: u32, threads: u32) -> Option<u32> {
    AT_ONCE.into_iter().map(|n| n.min(threads)).find(|&n| n > now)
}

/// Finds out with a few pictures how many at once the processor's encoder needs for `format`. That
/// cannot wait until it is too slow: another number makes a new video.
fn at_once_needed(format: VideoFormat, threads: u32) -> Result<u32, String> {
    let mut picture = blank_yuv(format.width, format.height);
    let mut noise = 1u32;
    for y in &mut picture.y {
        noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *y = 100 + (noise >> 27) as u8;
    }
    let mut now = AT_ONCE[0];
    // Nothing is left to choose after the last number.
    while let Some(more) = more_at_once(now, threads) {
        let mut encoder = create_h264_encoder(format, None, now)?;
        if encoder.pictures_at_once().is_none() {
            break;
        }
        let ticks = 90_000 / format.fps.max(1);
        let mut pts = 0;
        let mut encode = |pictures: u32| -> Result<Duration, String> {
            let mut spent = Duration::ZERO;
            for _ in 0..pictures {
                picture.y.rotate_left(2 * format.width as usize + 4);
                let started = Instant::now();
                encoder.encode_yuv(&picture, pts, ticks)?;
                spent += started.elapsed();
                pts += i64::from(ticks);
            }
            Ok(spent / pictures)
        };
        // The first ones only fill the encoder. Of the others, the best of three goes, as the
        // computer often is busy while Replayo starts.
        encode(now + 1)?;
        let round = now.max(2);
        let each = encode(round)?.min(encode(round)?).min(encode(round)?);
        // A game takes its share of the processor later on.
        let enough = each.as_secs_f64() * f64::from(format.fps) < 0.65;
        log::info!(
            "The processor needs {:.1} ms for a picture of {format} with {now} at once{}",
            each.as_secs_f64() * 1e3,
            if enough { "" } else { ", which is too long" }
        );
        if enough {
            break;
        }
        now = more;
    }
    Ok(now)
}

/// How busy the encoder is, to notice when it does not keep up after all.
#[derive(Debug)]
struct Load {
    /// Start of the second that is being measured.
    since: Instant,
    spent: Duration,
    full_seconds: u32,
}

impl Load {
    /// Full seconds in a row that are more than a hitch.
    const TOO_MANY: u32 = 5;

    fn measured_from(since: Instant) -> Self {
        Self { since, spent: Duration::ZERO, full_seconds: 0 }
    }

    /// Adds a picture that took `spent` until `now`. Returns whether the encoder has had next to no
    /// time left for a while.
    fn is_too_much(&mut self, spent: Duration, now: Instant) -> bool {
        self.spent += spent;
        let lasted = now.saturating_duration_since(self.since);
        if lasted >= Duration::from_secs(1) {
            let full = self.spent.as_secs_f64() > lasted.as_secs_f64() * 0.9;
            self.full_seconds = if full { self.full_seconds + 1 } else { 0 };
            (self.since, self.spent) = (now, Duration::ZERO);
        }
        self.full_seconds >= Self::TOO_MANY
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoFormat {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
}

impl fmt::Display for VideoFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { width, height, fps, bitrate_kbps } = self;
        write!(f, "{width}x{height} at {fps} frames a second, {bitrate_kbps} kbit/s")
    }
}

impl VideoFormat {
    /// Capture clock time of frame `slot`.
    pub fn slot_ms(&self, slot: u64) -> u64 {
        slot * 1000 / u64::from(self.fps)
    }
}

/// What the screen showed at one position of the frame grid.
pub struct FrameJob {
    /// Frames since the start of the capture clock.
    pub slot: u64,
    pub format: VideoFormat,
    /// `None` until the screen could be captured once.
    pub frame: Option<Arc<YuvPlanes>>,
    /// The graphics card's encoder, if it may be used.
    pub hardware: Option<HardwareEncoderFactory>,
}

enum Job {
    Frame(FrameJob),
    /// Capture is paused: close the encoder.
    Pause,
}

pub struct VideoPipeline {
    jobs: Option<SyncSender<Job>>,
    thread: Option<JoinHandle<()>>,
    paused: bool,
}

impl VideoPipeline {
    pub fn start(shared: Arc<Mutex<SharedState>>, ring: Arc<Mutex<ReplayRingBuffer>>) -> Self {
        let (jobs, queue) = sync_channel(QUEUE);
        let thread = thread::Builder::new()
            .name("replayo-encode".to_owned())
            .spawn(move || run(&queue, &shared, &ring))
            .map_err(|err| log::error!("Video encoder thread not started: {err}"))
            .ok();
        Self {
            jobs: Some(jobs),
            thread,
            paused: true,
        }
    }

    /// Queues a frame. `false` if the encoder is too far behind to take it.
    pub fn push(&mut self, job: FrameJob) -> bool {
        self.paused = false;
        self.jobs
            .as_ref()
            .is_some_and(|jobs| !matches!(jobs.try_send(Job::Frame(job)), Err(TrySendError::Full(_))))
    }

    pub fn pause(&mut self) {
        if !self.paused
            && let Some(jobs) = &self.jobs
        {
            self.paused = jobs.try_send(Job::Pause).is_ok();
        }
    }
}

impl Drop for VideoPipeline {
    fn drop(&mut self) {
        self.jobs = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct OpenEncoder {
    encoder: Box<dyn VideoEncoder>,
    format: VideoFormat,
    hardware: bool,
    first_slot: u64,
    load: Load,
}

struct Worker<'a> {
    shared: &'a Mutex<SharedState>,
    ring: &'a Mutex<ReplayRingBuffer>,
    open: Option<OpenEncoder>,
    /// Shown while the screen cannot be captured.
    blank: Option<Arc<YuvPlanes>>,
    last_still: Option<Instant>,
    /// How many pictures at once the processor's encoder needs for this format.
    at_once: Option<(VideoFormat, u32)>,
    /// Why nothing can be encoded.
    trouble: Repeating,
}

fn run(queue: &Receiver<Job>, shared: &Mutex<SharedState>, ring: &Mutex<ReplayRingBuffer>) {
    let _priority = thread_priority::video();
    let mut worker = Worker {
        shared,
        ring,
        open: None,
        blank: None,
        last_still: None,
        at_once: None,
        trouble: Repeating::default(),
    };
    while let Ok(job) = queue.recv() {
        match job {
            Job::Frame(job) => worker.encode(&job),
            Job::Pause => {
                worker.close("capture is paused");
                worker.blank = None;
            }
        }
    }
    worker.close("capture has ended");
}

impl Worker<'_> {
    fn close(&mut self, why: &str) {
        if let Some(open) = self.open.take() {
            let name = open.encoder.backend_name();
            log::info!("Closing the video encoder {name}: {why}");
            drop(open);
            log::debug!("The video encoder {name} is closed");
        }
        stats().video().encoder.clear();
    }

    /// Why the open encoder does not fit `job`.
    fn misfit(open: &OpenEncoder, job: &FrameJob) -> &'static str {
        match (open.format == job.format, job.hardware.is_some()) {
            (false, _) => "the size, frame rate or bitrate has changed",
            (true, true) => "the graphics card's encoder can be used now",
            (true, false) => "the graphics card's encoder may not be used any more",
        }
    }

    fn report_error(&mut self, err: String) {
        stats().video().encode_errors += 1;
        if let Some(err) = self.trouble.problem(&err) {
            log::error!("No video encoder could be opened: {err}");
        }
        if let Ok(mut st) = self.shared.lock() {
            st.last_error = Some(err);
        }
    }

    fn is_recording(&self) -> bool {
        self.shared.lock().is_ok_and(|st| st.recording.is_some())
    }

    /// Opens an encoder for `job` unless the current one fits.
    fn prepare(&mut self, job: &FrameJob) -> Result<(), String> {
        let hardware = job.hardware.is_some();
        if let Some(open) = &self.open
            && ((open.format == job.format && open.hardware == hardware)
                // A recording cannot change encoders halfway through its file.
                || (open.format.fps == job.format.fps && self.is_recording()))
        {
            return Ok(());
        }
        if let Some(open) = &self.open {
            self.close(Self::misfit(open, job));
        }
        let started = Instant::now();
        // While encoders fail, one is opened for every picture.
        let quiet = self.trouble.is_open();
        if !quiet {
            log::info!(
                "Opening a video encoder for {}, {} the graphics card's",
                job.format,
                if hardware { "first trying" } else { "without" }
            );
        }
        let at_once = if hardware { AT_ONCE[0] } else { self.at_once_for(job.format)? };
        let encoder = create_h264_encoder(job.format, job.hardware, at_once)?;
        let backend = encoder.backend_name().to_owned();
        if !quiet {
            log::info!("Video encoder {backend} opened in {} ms", started.elapsed().as_millis());
        }
        let working = encoder.pictures_at_once().map_or_else(String::new, |n| format!(" ({n} at once)"));
        stats().video().encoder = format!("{backend}{working}, {}", job.format);
        if let Ok(mut ring) = self.ring.lock() {
            let VideoFormat { width, height, fps, .. } = job.format;
            ring.reconfigure_video(width, height, fps);
            ring.clear_video();
        }
        if let Ok(mut st) = self.shared.lock() {
            st.encoder_backend = backend;
            st.last_error = None;
        }
        self.open = Some(OpenEncoder {
            encoder,
            format: job.format,
            hardware,
            first_slot: job.slot,
            load: Load::measured_from(Instant::now()),
        });
        Ok(())
    }

    fn at_once_for(&mut self, format: VideoFormat) -> Result<u32, String> {
        if let Some((_, n)) = self.at_once.filter(|(known, _)| *known == format) {
            return Ok(n);
        }
        let n = at_once_needed(format, processor_threads())?;
        self.at_once = Some((format, n));
        Ok(n)
    }

    /// Closes the processor's encoder if it can work on more pictures at once: it does so when it
    /// opens again for the next picture. The replay buffer starts anew then, as with any other
    /// encoder, but would be choppy from here on otherwise.
    fn speed_up(&mut self) {
        let Some(open) = self.open.as_ref().filter(|open| !open.hardware) else {
            return;
        };
        let more = open.encoder.pictures_at_once().and_then(|n| more_at_once(n, processor_threads()));
        if let Some(more) = more
            && !self.is_recording()
        {
            self.at_once = Some((open.format, more));
            self.close(&format!("it is too slow, and has to work on {more} pictures at once"));
        }
    }

    /// The picture for the encoder, which may still have the size of before: a recording keeps its
    /// size until it ends.
    fn picture(&mut self, job: &FrameJob, format: VideoFormat) -> Arc<YuvPlanes> {
        let (w, h) = (format.width, format.height);
        if let Some(frame) = &job.frame {
            self.blank = None;
            return if (frame.width, frame.height) == (w, h) {
                Arc::clone(frame)
            } else {
                Arc::new(frame.resized(w, h))
            };
        }
        let blank = self.blank.take().filter(|b| (b.width, b.height) == (w, h));
        let blank = blank.unwrap_or_else(|| Arc::new(blank_yuv(w, h)));
        self.blank = Some(Arc::clone(&blank));
        blank
    }

    fn encode(&mut self, job: &FrameJob) {
        if let Err(err) = self.prepare(job) {
            self.report_error(err);
            return;
        }
        let Some(format) = self.open.as_ref().map(|open| open.format) else {
            return;
        };
        let picture = self.picture(job, format);
        let Some(open) = self.open.as_mut() else {
            return;
        };
        let ticks = 90_000 / format.fps.max(1);
        let pts = (job.slot - open.first_slot) as i64 * i64::from(ticks);
        let started = Instant::now();
        let packets = match open.encoder.encode_yuv(&picture, pts, ticks) {
            Ok(packets) => {
                if self.trouble.solved() {
                    log::info!("{} encodes again", open.encoder.backend_name());
                }
                count(&packets, started.elapsed());
                packets
            }
            Err(err) => {
                stats().video().encode_errors += 1;
                if let Some(err) = self.trouble.problem(&err) {
                    log::error!(
                        "{} could not encode a picture ({err}); opening an encoder again",
                        open.encoder.backend_name()
                    );
                }
                if open.hardware {
                    give_up_hardware_encoder(&err);
                }
                self.open = None;
                return;
            }
        };
        let too_slow = open.load.is_too_much(started.elapsed(), Instant::now());
        let (sps, pps) = open.encoder.sps_pps();
        let first_slot = open.first_slot;
        // An encoder returns pictures some frames after it was given them.
        let shown_at = |pts: i64| {
            let frames = (pts + i64::from(ticks / 2)) / i64::from(ticks);
            format.slot_ms(first_slot + frames.max(0) as u64)
        };
        let now_ms = format.slot_ms(job.slot);
        let still = job.frame.is_some().then(|| self.still(&picture, now_ms)).flatten();

        if let Ok(mut ring) = self.ring.lock() {
            ring.set_sps_pps(sps.clone(), pps.clone());
            for packet in packets.iter().cloned() {
                ring.push_video(shown_at(packet.pts_ticks), packet);
            }
            if let Some(still) = &still {
                ring.push_still(still.clone());
            }
        }
        if let Ok(mut st) = self.shared.lock()
            && let Some(rec) = st.recording.as_mut()
        {
            if rec.sps.is_empty() {
                (rec.width, rec.height) = (format.width, format.height);
            }
            for packet in packets {
                rec.push_video(shown_at(packet.pts_ticks), &sps, &pps, packet);
            }
            if let Some(still) = still {
                rec.push_still(still);
            }
        }
        if too_slow {
            self.speed_up();
        }
    }

    /// Every now and then, a small JPEG of `picture` for the previews of clips.
    fn still(&mut self, picture: &YuvPlanes, timestamp_ms: u64) -> Option<Still> {
        const EVERY: Duration = Duration::from_millis(1_800);
        if self.last_still.is_some_and(|at| at.elapsed() < EVERY) {
            return None;
        }
        self.last_still = Some(Instant::now());
        let (width, height, rgb) = picture.still(POSTER_MAX_WIDTH, POSTER_MAX_HEIGHT);
        encode_still(width, height, rgb)
            .map_err(|err| log::warn!("No picture for previews: {err}"))
            .ok()
            .map(|jpeg| Still { timestamp_ms, jpeg: jpeg.into() })
    }
}

fn processor_threads() -> u32 {
    thread::available_parallelism().map_or(1, |n| n.get() as u32)
}

fn count(packets: &[EncodedVideoPacket], took: Duration) {
    let mut counts = stats().video();
    counts.encoding.add(took);
    for packet in packets {
        counts.pictures += 1;
        counts.keyframes += u64::from(packet.keyframe);
        counts.bytes += packet.avcc_data.len() as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_encoder_gets_more_pictures_at_once_only_while_it_cannot_keep_up() {
        assert_eq!([1, 4, 8].map(|now| more_at_once(now, 16)), [Some(4), Some(8), None]);
        assert_eq!([1, 4].map(|now| more_at_once(now, 6)), [Some(4), Some(6)]);
        assert_eq!([1, 2].map(|now| more_at_once(now, 2)), [Some(2), None]);
        assert_eq!(more_at_once(1, 1), None);

        let mut now = Instant::now();
        let mut load = Load::measured_from(now);
        // Pictures that take `ms` each, at most 60 a second, for `secs`.
        let mut is_too_much = |ms: u64, secs: u64| {
            let (end, picture) = (now + Duration::from_secs(secs), Duration::from_millis(ms));
            let mut too_much = false;
            while now < end {
                now += picture.max(Duration::from_micros(16_667));
                too_much |= load.is_too_much(picture, now);
            }
            too_much
        };
        assert!(!is_too_much(13, 10));
        assert!(!is_too_much(40, 3), "a hitch");
        assert!(!is_too_much(5, 3));
        assert!(is_too_much(25, 8));
    }

    /// Whatever encoder this computer has, it opens for the first picture and stays open.
    #[test]
    fn an_encoder_opens_and_fills_the_replay_buffer() {
        let shared = Mutex::new(SharedState {
            settings: replayo_core::settings::ReplayoSettings::default(),
            replay_enabled: true,
            detected_game: None,
            target_override: None,
            discord_pid: None,
            open_voice_apps: Vec::new(),
            recording: None,
            encoder_backend: String::new(),
            last_error: None,
            events: std::collections::VecDeque::new(),
        });
        let ring = Mutex::new(ReplayRingBuffer::new(5, 320, 180, 30));
        let (jobs, queue) = sync_channel(20);
        let format = VideoFormat { width: 320, height: 180, fps: 30, bitrate_kbps: 2_000 };
        for slot in 7..27 {
            assert!(jobs.send(Job::Frame(FrameJob { slot, format, frame: None, hardware: None })).is_ok());
        }
        drop(jobs);
        run(&queue, &shared, &ring);
        assert_eq!(shared.lock().unwrap().last_error, None);
        let ring = ring.lock().unwrap();
        assert!((400..=700).contains(&ring.buffered_duration_ms()), "{}", ring.buffered_duration_ms());
    }
}
