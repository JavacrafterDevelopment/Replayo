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
/// far more memory, so it starts with the first number and only moves on while it cannot keep up.
const AT_ONCE: [u32; 3] = [1, 4, 8];

/// The number after `now` for a processor with this many threads.
fn more_at_once(now: u32, threads: u32) -> Option<u32> {
    AT_ONCE.into_iter().map(|n| n.min(threads)).find(|&n| n > now)
}

/// How busy the encoder is, to find out whether it keeps up.
#[derive(Debug)]
struct Load {
    /// Start of the second that is being measured.
    since: Instant,
    spent: Duration,
    full_seconds: u32,
}

impl Load {
    /// Full seconds in a row that are more than a hitch.
    const TOO_MANY: u32 = 3;

    fn measured_from(since: Instant) -> Self {
        Self { since, spent: Duration::ZERO, full_seconds: 0 }
    }

    /// Adds a picture that took `spent` until `now`. Returns whether the encoder has had next to no
    /// time left for a while.
    fn is_too_much(&mut self, spent: Duration, now: Instant) -> bool {
        let lasted = now.saturating_duration_since(self.since);
        if lasted.is_zero() {
            return false;
        }
        self.spent += spent;
        if lasted < Duration::from_secs(1) {
            return false;
        }
        let full = self.spent.as_secs_f64() > lasted.as_secs_f64() * 0.9;
        self.full_seconds = if full { self.full_seconds + 1 } else { 0 };
        (self.since, self.spent) = (now, Duration::ZERO);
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

impl OpenEncoder {
    fn ticks(&self) -> u32 {
        90_000 / self.format.fps.max(1)
    }

    fn describe(&self) -> String {
        let at_once = self
            .encoder
            .pictures_at_once()
            .map_or_else(String::new, |n| format!(" with {n} pictures at once"));
        format!("{}{at_once}, {}", self.encoder.backend_name(), self.format)
    }
}

struct Worker<'a> {
    shared: &'a Mutex<SharedState>,
    ring: &'a Mutex<ReplayRingBuffer>,
    open: Option<OpenEncoder>,
    /// Shown while the screen cannot be captured.
    blank: Option<Arc<YuvPlanes>>,
    last_still: Option<Instant>,
    /// How many pictures at once the processor's encoder needs to keep up with this format.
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
        let VideoFormat { width, height, fps, .. } = job.format;
        let at_once = self.at_once.filter(|(format, _)| *format == job.format).map_or(AT_ONCE[0], |(_, n)| n);
        let encoder = create_h264_encoder(job.format, job.hardware, at_once)?;
        let backend = encoder.backend_name().to_owned();
        if !quiet {
            log::info!("Video encoder {backend} opened in {} ms", started.elapsed().as_millis());
        }
        if let Ok(mut ring) = self.ring.lock() {
            ring.reconfigure_video(width, height, fps);
            ring.clear_video();
        }
        if let Ok(mut st) = self.shared.lock() {
            st.encoder_backend = backend;
            st.last_error = None;
        }
        let open = self.open.insert(OpenEncoder {
            encoder,
            format: job.format,
            hardware,
            first_slot: job.slot,
            load: Load::measured_from(Instant::now()),
        });
        stats().video().encoder = open.describe();
        Ok(())
    }

    /// Replaces the processor's encoder by one that works on more pictures at once. The video goes
    /// on where it was: the headers are the same, and the new encoder begins with a keyframe.
    fn speed_up(&mut self, next_slot: u64) {
        let recording = self.is_recording();
        let Some(open) = self.open.as_mut().filter(|open| !open.hardware) else {
            return;
        };
        let threads = thread::available_parallelism().map_or(1, |n| n.get() as u32);
        let Some(more) = open.encoder.pictures_at_once().and_then(|now| more_at_once(now, threads)) else {
            return;
        };
        let faster = match create_h264_encoder(open.format, None, more) {
            Ok(faster) => faster,
            Err(err) => {
                log::warn!("The video encoder stays as it is: {err}");
                return;
            }
        };
        if recording && faster.sps_pps() != open.encoder.sps_pps() {
            log::warn!("The video encoder is too slow, but can only be replaced after the recording");
            open.load = Load::measured_from(Instant::now() + Duration::from_secs(30));
            return;
        }
        log::info!("The video encoder is too slow. It works on {more} pictures at once from now on");
        let late = open.encoder.flush(open.ticks());
        self.deliver(late, None);
        if let Some(open) = &mut self.open {
            open.encoder = faster;
            open.first_slot = next_slot;
            open.load = Load::measured_from(Instant::now());
            self.at_once = Some((open.format, more));
            stats().video().encoder = open.describe();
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
        let ticks = open.ticks();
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
        let too_much = open.load.is_too_much(started.elapsed(), Instant::now());
        let now_ms = format.slot_ms(job.slot);
        let still = job.frame.is_some().then(|| self.still(&picture, now_ms)).flatten();
        self.deliver(packets, still);
        if too_much {
            self.speed_up(job.slot + 1);
        }
    }

    /// Adds what the open encoder made to the replay buffer and the recording.
    fn deliver(&self, packets: Vec<EncodedVideoPacket>, still: Option<Still>) {
        let Some(open) = &self.open else {
            return;
        };
        let (sps, pps) = open.encoder.sps_pps();
        let ticks = i64::from(open.ticks());
        // An encoder returns pictures some frames after it was given them.
        let shown_at = |pts: i64| {
            let frames = (pts + ticks / 2) / ticks;
            open.format.slot_ms(open.first_slot + frames.max(0) as u64)
        };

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
                (rec.width, rec.height) = (open.format.width, open.format.height);
            }
            for packet in packets {
                rec.push_video(shown_at(packet.pts_ticks), &sps, &pps, packet);
            }
            if let Some(still) = still {
                rec.push_still(still);
            }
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

        /// Feeds pictures that take `ms` each, at most 60 a second, for ten seconds.
        fn seconds_until_too_much(load: &mut Load, now: &mut Instant, ms: u64) -> Option<u64> {
            let (started, picture) = (*now, Duration::from_millis(ms));
            while *now - started < Duration::from_secs(10) {
                *now += picture.max(Duration::from_micros(16_667));
                if load.is_too_much(picture, *now) {
                    return Some((*now - started).as_secs());
                }
            }
            None
        }
        let mut now = Instant::now();
        let mut load = Load::measured_from(now);
        assert_eq!(seconds_until_too_much(&mut load, &mut now, 13), None);
        assert_eq!(seconds_until_too_much(&mut load, &mut now, 25), Some(3));
        // Not measured yet.
        let mut load = Load::measured_from(now + Duration::from_secs(5));
        assert_eq!(seconds_until_too_much(&mut load, &mut now, 25), Some(8));
    }
}
