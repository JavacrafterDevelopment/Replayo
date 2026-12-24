//! Encodes captured frames on a thread of its own, so that a slow picture does not delay the
//! capture of the next one.

use std::fmt;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use replayo_core::mp4_mux::EncodedVideoPacket;

use crate::ring::ReplayRingBuffer;
use crate::stats::{Repeating, stats};
use crate::thread_priority;
use crate::video_capture::{
    BgraFrame, BgraScaler, HardwareEncoderFactory, VideoEncoder, blank_yuv, create_h264_encoder,
    downscale_bgra_to_rgba, give_up_hardware_encoder,
};
use crate::{SharedState, STRIP_THUMB_H, STRIP_THUMB_W};

/// Frames that may wait for the encoder. More would only hide that it cannot keep up.
const QUEUE: usize = 4;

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
    pub frame: Option<Arc<BgraFrame>>,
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
}

struct Worker<'a> {
    shared: &'a Mutex<SharedState>,
    ring: &'a Mutex<ReplayRingBuffer>,
    open: Option<OpenEncoder>,
    scaler: BgraScaler,
    /// The frame the scaler holds. An unchanged screen is not converted again.
    converted: Option<(Arc<BgraFrame>, u32, u32)>,
    last_thumb: Option<Instant>,
    /// Why nothing can be encoded.
    trouble: Repeating,
}

fn run(queue: &Receiver<Job>, shared: &Mutex<SharedState>, ring: &Mutex<ReplayRingBuffer>) {
    let _priority = thread_priority::video();
    let mut worker = Worker {
        shared,
        ring,
        open: None,
        scaler: BgraScaler::default(),
        converted: None,
        last_thumb: None,
        trouble: Repeating::default(),
    };
    while let Ok(job) = queue.recv() {
        match job {
            Job::Frame(job) => worker.encode(&job),
            Job::Pause => {
                worker.close("capture is paused");
                worker.converted = None;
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
        let VideoFormat { width, height, fps, bitrate_kbps } = job.format;
        let encoder = create_h264_encoder(width, height, fps, bitrate_kbps, job.hardware)?;
        let backend = encoder.backend_name().to_owned();
        if !quiet {
            log::info!("Video encoder {backend} opened in {} ms", started.elapsed().as_millis());
        }
        stats().video().encoder = format!("{backend}, {}", job.format);
        if let Ok(mut ring) = self.ring.lock() {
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
        });
        Ok(())
    }

    fn convert(&mut self, job: &FrameJob, format: VideoFormat) {
        let (w, h) = (format.width, format.height);
        let Some(frame) = &job.frame else {
            return;
        };
        let known = self
            .converted
            .as_ref()
            .is_some_and(|(f, cw, ch)| Arc::ptr_eq(f, frame) && (*cw, *ch) == (w, h));
        if !known {
            // Let go of the old frame first, so capture can use its buffer again.
            self.converted = None;
            let started = Instant::now();
            self.scaler.convert(&frame.data, frame.width, frame.height, w, h);
            stats().video().converting.add(started.elapsed());
            self.converted = Some((Arc::clone(frame), w, h));
        }
    }

    fn encode(&mut self, job: &FrameJob) {
        if let Err(err) = self.prepare(job) {
            self.report_error(err);
            return;
        }
        let Some(format) = self.open.as_ref().map(|open| open.format) else {
            return;
        };
        self.convert(job, format);
        let Some(open) = self.open.as_mut() else {
            return;
        };
        let ticks = 90_000 / format.fps.max(1);
        let pts = (job.slot - open.first_slot) as i64 * i64::from(ticks);
        let started = Instant::now();
        let encoded = if job.frame.is_some() {
            open.encoder.encode_yuv(self.scaler.planes(), pts, ticks)
        } else {
            open.encoder.encode_yuv(&blank_yuv(format.width, format.height), pts, ticks)
        };
        let packets = match encoded {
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
        let (sps, pps) = open.encoder.sps_pps();
        let first_slot = open.first_slot;
        // An encoder returns pictures some frames after it was given them.
        let shown_at = |pts: i64| {
            let frames = (pts + i64::from(ticks / 2)) / i64::from(ticks);
            format.slot_ms(first_slot + frames.max(0) as u64)
        };
        let now_ms = format.slot_ms(job.slot);
        let thumb = self.thumbnail(job);

        if let Ok(mut ring) = self.ring.lock() {
            ring.set_sps_pps(sps.clone(), pps.clone());
            for packet in packets.iter().cloned() {
                ring.push_video(shown_at(packet.pts_ticks), packet);
            }
            if let Some(thumb) = &thumb {
                ring.push_thumb(now_ms, STRIP_THUMB_W, STRIP_THUMB_H, Arc::clone(thumb));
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
            if let Some(thumb) = thumb {
                rec.push_thumb(now_ms, STRIP_THUMB_W, STRIP_THUMB_H, thumb);
            }
        }
    }

    fn thumbnail(&mut self, job: &FrameJob) -> Option<Arc<[u8]>> {
        const EVERY: Duration = Duration::from_millis(1_800);
        let frame = job.frame.as_ref()?;
        if self.last_thumb.is_some_and(|at| at.elapsed() < EVERY) {
            return None;
        }
        self.last_thumb = Some(Instant::now());
        let rgba = downscale_bgra_to_rgba(
            &frame.data,
            frame.width,
            frame.height,
            STRIP_THUMB_W,
            STRIP_THUMB_H,
        );
        Some(rgba.into())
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
