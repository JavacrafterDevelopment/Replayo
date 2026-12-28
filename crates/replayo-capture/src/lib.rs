//! Game detection, desktop capture, multi-track WASAPI/mic audio capture,
//! rolling replay buffer, plain full-session recording, and global hotkeys.

mod app_window;
pub mod audio_capture;
mod audio_timeline;
pub mod autostart;
pub mod game_detect;
pub mod hotkeys;
pub mod old_install;
mod overlay;
pub mod ring;
pub mod single_instance;
pub mod splash;
mod spool;
mod stats;
mod stem_buffer;
pub mod system_info;
mod thread_priority;
pub mod tray;
pub mod video_capture;
mod video_pipeline;
#[cfg(windows)]
pub mod window_drag;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use audio_timeline::{AudioChunk, VoiceCanceller, clock_frames};
use audio_capture::{
    AudioCaptureHandle, AudioCaptureTarget, AudioMeters, AudioRuntimeContext, list_input_devices,
};
use game_detect::{
    DetectedVoiceApp, RunningWindow, detect_active_game, find_open_voice_apps,
    list_visible_windows,
};
use hotkeys::{HotkeyAction, HotkeyConfig, HotkeyHandle, spawn_hotkey_listener};
use overlay::{Notice, Overlay};
use replayo_core::games::DetectedGame;
use replayo_core::library::ClipEntry;
use replayo_core::settings::{AudioTrackSettings, CaptureSettings, ReplayoSettings, app_data_dir};
use ring::{PlainRecordingSession, ReplayRingBuffer, ReplaySnapshot};
use spool::Spool;
use stats::{Repeating, stats};
use system_info::Load;
use video_capture::{
    CaptureTarget, ScreenCapturer, YuvPlanes, hardware_encoder, hardware_encoder_is_expected,
};
use video_pipeline::{FrameJob, VideoFormat, VideoPipeline};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureMode {
    Idle,
    ReplayBuffering,
    PlainRecording,
}

#[derive(Debug, Clone)]
pub struct CaptureStatus {
    pub mode: CaptureMode,
    pub detected_game: Option<DetectedGame>,
    pub target_override: Option<RunningWindow>,
    pub buffer_secs: f32,
    pub target_buffer_secs: u32,
    pub recording_secs: f32,
    pub encoder_backend: String,
    pub audio_meters: [f32; 4],
    pub mic_muted: bool,
    pub discord_pid: Option<u32>,
    /// Voice-chat applications (e.g., Discord, Vesktop, TeamSpeak) currently open on the PC.
    pub open_voice_apps: Vec<DetectedVoiceApp>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum CaptureEvent {
    ClipSaved(ClipEntry),
    RecordingSaved(ClipEntry),
    GameChanged(Option<DetectedGame>),
    MicMutedChanged(bool),
    Error(String),
}

enum ControlMsg {
    UpdateSettings(Box<ReplayoSettings>),
    SetReplayEnabled(bool),
    SaveClip { from_hotkey: bool },
    StartRecording,
    StopRecording,
    ToggleRecording,
    ToggleMicMute,
    SetTargetOverride(Option<RunningWindow>),
    Shutdown,
}

struct SharedState {
    settings: ReplayoSettings,
    replay_enabled: bool,
    detected_game: Option<DetectedGame>,
    target_override: Option<RunningWindow>,
    discord_pid: Option<u32>,
    open_voice_apps: Vec<DetectedVoiceApp>,
    recording: Option<PlainRecordingSession>,
    encoder_backend: String,
    last_error: Option<String>,
    events: VecDeque<CaptureEvent>,
}

impl SharedState {
    fn is_buffering(&self) -> bool {
        self.replay_enabled
            && (!self.settings.capture.only_buffer_when_game_open
                || self.detected_game.is_some()
                || self.target_override.is_some())
    }

    fn is_capturing(&self) -> bool {
        self.is_buffering() || self.recording.is_some()
    }
}

/// Thread-safe handle to Replayo's background capture engine.
pub struct CaptureController {
    shared: Arc<Mutex<SharedState>>,
    ring: Arc<Mutex<ReplayRingBuffer>>,
    meters: Arc<AudioMeters>,
    mic_muted: Arc<AtomicBool>,
    inbox: Arc<Mutex<VecDeque<ControlMsg>>>,
    stop: Arc<AtomicBool>,
    workers: Vec<JoinHandle<()>>,
    hotkey_handle: HotkeyHandle,
}

impl CaptureController {
    pub fn start(settings: ReplayoSettings) -> Self {
        let window_secs = settings.capture.clip_duration_secs.clamp(5, 300);
        let (init_w, init_h) = settings.capture.resolution.resolve(1920, 1080);
        let fps = settings.capture.fps.clamp(15, 120);

        let spool = Spool::start(app_data_dir().join("replay-buffer"), !settings.capture.buffer_in_memory);
        let ring = Arc::new(Mutex::new(
            ReplayRingBuffer::new(window_secs, init_w, init_h, fps).with_spool(spool),
        ));
        let meters = Arc::new(AudioMeters::default());
        let mic_muted = Arc::new(AtomicBool::new(settings.audio.mic_muted));
        let stop = Arc::new(AtomicBool::new(false));
        let inbox = Arc::new(Mutex::new(VecDeque::new()));
        let replay_enabled = settings.capture.auto_start_replay_buffer;

        let shared = Arc::new(Mutex::new(SharedState {
            settings: settings.clone(),
            replay_enabled,
            detected_game: None,
            target_override: None,
            discord_pid: None,
            open_voice_apps: Vec::new(),
            recording: None,
            encoder_backend: "initializing".to_owned(),
            last_error: None,
            events: VecDeque::new(),
        }));

        let (hk_tx, hk_rx) = channel();
        let hotkey_handle = spawn_hotkey_listener(
            HotkeyConfig {
                clip: settings.capture.clip_hotkey.clone(),
                record: settings.capture.record_hotkey.clone(),
                mic_mute: settings.capture.mic_mute_hotkey.clone(),
            },
            hk_tx,
        );

        let mut workers = Vec::new();
        {
            let shared_c = Arc::clone(&shared);
            let ring_c = Arc::clone(&ring);
            let meters_c = Arc::clone(&meters);
            let mic_c = Arc::clone(&mic_muted);
            let inbox_c = Arc::clone(&inbox);
            let stop_c = Arc::clone(&stop);
            if let Ok(h) = thread::Builder::new()
                .name("replayo-capture-main".to_owned())
                .spawn(move || {
                    let shared_err = Arc::clone(&shared_c);
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                        run_capture_coordinator(
                            shared_c, ring_c, meters_c, mic_c, inbox_c, hk_rx, stop_c,
                        );
                    }))
                    .is_err()
                    {
                        log::error!("The capture thread crashed; nothing is recorded any more");
                        push_event(
                            &shared_err,
                            CaptureEvent::Error(
                                "Background capture worker encountered an unexpected error."
                                    .to_owned(),
                            ),
                        );
                    }
                })
            {
                workers.push(h);
            }
        }

        Self {
            shared,
            ring,
            meters,
            mic_muted,
            inbox,
            stop,
            workers,
            hotkey_handle,
        }
    }

    pub fn update_settings(&self, settings: ReplayoSettings) {
        self.hotkey_handle.update(&HotkeyConfig {
            clip: settings.capture.clip_hotkey.clone(),
            record: settings.capture.record_hotkey.clone(),
            mic_mute: settings.capture.mic_mute_hotkey.clone(),
        });
        self.mic_muted
            .store(settings.audio.mic_muted, Ordering::SeqCst);
        self.push_msg(ControlMsg::UpdateSettings(Box::new(settings)));
    }

    pub fn set_replay_enabled(&self, enabled: bool) {
        self.push_msg(ControlMsg::SetReplayEnabled(enabled));
    }

    pub fn trigger_save_clip(&self) {
        self.push_msg(ControlMsg::SaveClip { from_hotkey: false });
    }

    pub fn start_recording(&self) {
        self.push_msg(ControlMsg::StartRecording);
    }

    pub fn stop_recording(&self) {
        self.push_msg(ControlMsg::StopRecording);
    }

    pub fn toggle_recording(&self) {
        self.push_msg(ControlMsg::ToggleRecording);
    }

    pub fn toggle_mic_mute(&self) {
        self.push_msg(ControlMsg::ToggleMicMute);
    }

    /// The global hotkeys, to record new ones.
    pub fn hotkeys(&self) -> &HotkeyHandle {
        &self.hotkey_handle
    }

    pub fn set_target_override(&self, window: Option<RunningWindow>) {
        self.push_msg(ControlMsg::SetTargetOverride(window));
    }

    pub fn list_windows(&self) -> Vec<RunningWindow> {
        list_visible_windows()
    }

    pub fn list_microphones(&self) -> Vec<String> {
        list_input_devices()
    }

    pub fn is_recording(&self) -> bool {
        self.shared.lock().is_ok_and(|st| st.recording.is_some())
    }

    pub fn status(&self) -> CaptureStatus {
        let buf_secs = self
            .ring
            .lock()
            .map(|r| (r.buffered_duration_ms() as f32) / 1000.0)
            .unwrap_or(0.0);
        let meters = self.meters.peaks();
        let mic_muted = self.mic_muted.load(Ordering::Relaxed);
        let Ok(st) = self.shared.lock() else {
            return CaptureStatus {
                mode: CaptureMode::Idle,
                detected_game: None,
                target_override: None,
                buffer_secs: buf_secs,
                target_buffer_secs: 30,
                recording_secs: 0.0,
                encoder_backend: String::new(),
                audio_meters: meters,
                mic_muted,
                discord_pid: None,
                open_voice_apps: Vec::new(),
                last_error: None,
            };
        };
        let (mode, recording_secs) = if let Some(rec) = &st.recording {
            (
                CaptureMode::PlainRecording,
                (rec.elapsed_ms() as f32) / 1000.0,
            )
        } else if st.is_buffering() {
            (CaptureMode::ReplayBuffering, 0.0)
        } else {
            (CaptureMode::Idle, 0.0)
        };

        CaptureStatus {
            mode,
            detected_game: st.detected_game.clone(),
            target_override: st.target_override.clone(),
            buffer_secs: buf_secs,
            target_buffer_secs: st.settings.capture.clip_duration_secs,
            recording_secs,
            encoder_backend: st.encoder_backend.clone(),
            audio_meters: meters,
            mic_muted,
            discord_pid: st.discord_pid,
            open_voice_apps: st.open_voice_apps.clone(),
            last_error: st.last_error.clone(),
        }
    }

    pub fn drain_events(&self) -> Vec<CaptureEvent> {
        let Ok(mut st) = self.shared.lock() else {
            return Vec::new();
        };
        st.events.drain(..).collect()
    }

    fn push_msg(&self, msg: ControlMsg) {
        if let Ok(mut q) = self.inbox.lock() {
            q.push_back(msg);
        }
    }
}

impl Drop for CaptureController {
    fn drop(&mut self) {
        self.push_msg(ControlMsg::Shutdown);
        self.stop.store(true, Ordering::SeqCst);
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}

/// How long after its end a clip or recording is written. The newest pictures and sounds are still
/// being encoded and aligned until then.
const SETTLE: Duration = Duration::from_millis(300);

struct CoordinatorRuntime {
    clock_start: Instant,
    capturer: ScreenCapturer,
    last_frame: Option<Arc<YuvPlanes>>,
    last_target_pid: Option<u32>,
    /// Grid position of the screen image that the next capture call returns.
    capturing_slot: Option<u64>,
    due_clips: Vec<DueClip>,
    overlay: Overlay,
    recording_due: Option<Instant>,
    pace: Pace,
    /// Why the screen cannot be captured.
    trouble: Repeating,
}

impl CoordinatorRuntime {
    fn now_ms(&self) -> u64 {
        self.clock_start.elapsed().as_millis() as u64
    }
}

struct DueClip {
    write_at: Instant,
    requested: Instant,
    /// Where it ends on the capture clock.
    end_ms: u64,
    /// Where to say that it failed, if not in the main window.
    overlay: Option<Overlay>,
}

/// Counts what became of the frames, for the log.
#[derive(Default)]
struct Pace {
    /// Grid positions that passed.
    due: u64,
    /// The capture loop came too late for them.
    late: u64,
    /// The encoder was still busy with earlier ones.
    refused: u64,
}

impl Pace {
    fn log_and_reset(&mut self) {
        let Self { due, late, refused } = std::mem::take(self);
        log::info!("Since the last clip: {due} frames due, {late} missed by capture, {refused} by the encoder");
    }
}

fn push_event(shared: &Mutex<SharedState>, ev: CaptureEvent) {
    if let Ok(mut st) = shared.lock() {
        st.events.push_back(ev);
    }
}

fn push_error(shared: &Mutex<SharedState>, what: &str, err: String) {
    log::error!("{what}: {err}");
    push_event(shared, CaptureEvent::Error(err));
}

fn resolve_target_info(st: &SharedState) -> (Option<u32>, String, String) {
    if let Some(ov) = &st.target_override {
        let name = if ov.title.trim().is_empty() {
            ov.exe_name.clone()
        } else {
            ov.title.clone()
        };
        return (Some(ov.pid), name, ov.exe_name.clone());
    }
    if let Some(det) = &st.detected_game {
        return (Some(det.pid), det.name.clone(), det.exe_name.clone());
    }
    (None, "Desktop Capture".to_owned(), "desktop.exe".to_owned())
}

fn resolve_capture_target(st: &SharedState) -> Option<CaptureTarget> {
    if let Some(ov) = &st.target_override {
        return Some(CaptureTarget {
            pid: ov.pid,
            hwnd: ov.hwnd,
        });
    }
    st.detected_game.as_ref().map(|det| CaptureTarget {
        pid: det.pid,
        hwnd: det.hwnd,
    })
}

fn run_capture_coordinator(
    shared: Arc<Mutex<SharedState>>,
    ring: Arc<Mutex<ReplayRingBuffer>>,
    meters: Arc<AudioMeters>,
    mic_muted: Arc<AtomicBool>,
    inbox: Arc<Mutex<VecDeque<ControlMsg>>>,
    hk_rx: Receiver<HotkeyAction>,
    stop: Arc<AtomicBool>,
) {
    log::info!("Capture starts");
    let _priority = thread_priority::video();
    let clock_start = Instant::now();
    let mut rt = CoordinatorRuntime {
        clock_start,
        capturer: ScreenCapturer::new(),
        last_frame: None,
        last_target_pid: None,
        capturing_slot: None,
        due_clips: Vec::new(),
        overlay: Overlay::start(),
        recording_due: None,
        pace: Pace::default(),
        trouble: Repeating::default(),
    };
    let mut video = VideoPipeline::start(Arc::clone(&shared), Arc::clone(&ring));
    let watcher = {
        let (shared, ring, stop) = (Arc::clone(&shared), Arc::clone(&ring), Arc::clone(&stop));
        let mic_muted = Arc::clone(&mic_muted);
        thread::Builder::new()
            .name("replayo-watch".to_owned())
            .spawn(move || watch_games_and_audio(clock_start, &shared, &ring, &meters, &mic_muted, &stop))
            .map_err(|err| log::error!("Games and sound are not looked for: {err}"))
    };

    while !stop.load(Ordering::Relaxed) {
        while let Ok(hk_act) = hk_rx.try_recv() {
            let msg = match hk_act {
                HotkeyAction::SaveClip => ControlMsg::SaveClip { from_hotkey: true },
                HotkeyAction::ToggleRecording => ControlMsg::ToggleRecording,
                HotkeyAction::ToggleMicMute => ControlMsg::ToggleMicMute,
            };
            if let Ok(mut q) = inbox.lock() {
                q.push_back(msg);
            }
        }
        if !handle_control_messages(&shared, &ring, &mic_muted, &inbox, &mut rt) {
            break;
        }
        finish_what_is_due(&shared, &ring, &mut rt);

        let Some(capture) = shared.lock().ok().map(|st| {
            st.is_capturing().then(|| {
                let mut capture = st.settings.capture.clone();
                // A file has one frame rate from start to end.
                if let Some(rec) = &st.recording {
                    capture.fps = rec.fps;
                }
                capture
            })
        }) else {
            break;
        };
        // What is being captured already goes on.
        let waits = |c: &CaptureSettings| {
            rt.capturing_slot.is_none() && c.graphics_encoder && hardware_encoder_is_expected()
        };
        if let Some(settings) = capture.filter(|c| !waits(c)) {
            capture_video_tick(&settings, &shared, &mut video, &mut rt);
        } else {
            video.pause();
            if rt.capturing_slot.take().is_some() {
                rt.last_frame = None;
                rt.capturer.pause();
            }
            thread::sleep(Duration::from_millis(15));
        }
    }

    log::info!("Capture ends");
    // Save an active recording first: the process ends once this thread does, and closing the
    // audio devices can stall.
    drop(video);
    if let Some(saving) = finish_active_recording(&shared) {
        let _ = saving.join();
    }
    stop.store(true, Ordering::SeqCst);
    if let Ok(watcher) = watcher {
        let _ = watcher.join();
    }
    log::info!("Capture has ended");
}

fn handle_control_messages(
    shared: &Arc<Mutex<SharedState>>,
    ring: &Arc<Mutex<ReplayRingBuffer>>,
    mic_muted: &AtomicBool,
    inbox: &Mutex<VecDeque<ControlMsg>>,
    rt: &mut CoordinatorRuntime,
) -> bool {
    let msgs: Vec<ControlMsg> = if let Ok(mut q) = inbox.lock() {
        q.drain(..).collect()
    } else {
        return false;
    };

    for msg in msgs {
        match msg {
            ControlMsg::Shutdown => return false,
            ControlMsg::UpdateSettings(new_cfg) => {
                log::debug!("Capture uses the new settings");
                if let Ok(mut r) = ring.lock() {
                    r.set_window_secs(new_cfg.capture.clip_duration_secs.clamp(5, 300));
                    r.keep_in_memory(new_cfg.capture.buffer_in_memory);
                }
                if let Ok(mut st) = shared.lock() {
                    st.settings = *new_cfg;
                }
            }
            ControlMsg::SetReplayEnabled(on) => {
                log::info!("Replay buffer turned {}", if on { "on" } else { "off" });
                if let Ok(mut st) = shared.lock() {
                    st.replay_enabled = on;
                }
            }
            ControlMsg::SetTargetOverride(win) => {
                match &win {
                    Some(win) => log::info!("The user chose {} (process {}) as the game", win.exe_name, win.pid),
                    None => log::info!("The game is found automatically"),
                }
                if let Ok(mut st) = shared.lock() {
                    st.target_override = win;
                }
            }
            ControlMsg::ToggleMicMute => {
                let muted = !mic_muted.load(Ordering::Relaxed);
                mic_muted.store(muted, Ordering::SeqCst);
                log::info!("Microphone {}", if muted { "muted" } else { "unmuted" });
                if let Ok(mut st) = shared.lock() {
                    st.settings.audio.mic_muted = muted;
                }
                push_event(shared, CaptureEvent::MicMutedChanged(muted));
            }
            ControlMsg::SaveClip { from_hotkey } => request_clip(shared, ring, rt, from_hotkey),
            ControlMsg::StartRecording => start_plain_recording(shared, rt.now_ms()),
            ControlMsg::StopRecording => stop_recording(shared, rt),
            ControlMsg::ToggleRecording => {
                let is_rec = shared.lock().is_ok_and(|st| st.recording.is_some());
                if is_rec {
                    stop_recording(shared, rt);
                } else {
                    start_plain_recording(shared, rt.now_ms());
                }
            }
        }
    }
    true
}

/// Announces the clip at once and has it written when its last moments have arrived.
fn request_clip(
    shared: &Mutex<SharedState>,
    ring: &Mutex<ReplayRingBuffer>,
    rt: &mut CoordinatorRuntime,
    from_hotkey: bool,
) {
    let (wanted, game_name) = shared
        .lock()
        .ok()
        .map(|st| {
            let (_, name, _) = resolve_target_info(&st);
            (from_hotkey && st.settings.capture.clip_overlay, name)
        })
        .unwrap_or((false, String::new()));
    let overlay = wanted.then(|| rt.overlay.clone());
    let buffered = ring.lock().map_or(0, |r| r.buffered_duration_ms());
    log::info!(
        "Clip requested with {}: {:.1} s are in the replay buffer",
        if from_hotkey { "the hotkey" } else { "a button" },
        buffered as f64 / 1_000.0
    );
    if let Some(overlay) = &overlay {
        overlay.show(match buffered {
            0 => Notice::NothingToSave,
            ms => Notice::Clip {
                seconds: ((ms + 500) / 1000).max(1) as u32,
                game_name,
            },
        });
    }
    let requested = Instant::now();
    rt.due_clips.push(DueClip {
        write_at: requested + SETTLE,
        requested,
        end_ms: rt.now_ms(),
        overlay,
    });
}

fn stop_recording(shared: &Mutex<SharedState>, rt: &mut CoordinatorRuntime) {
    if let Ok(mut st) = shared.lock()
        && let Some(rec) = st.recording.as_mut()
    {
        log::info!("Recording is asked to stop after {:.1} s", rec.elapsed_ms() as f64 / 1_000.0);
        rec.stop_at(rt.now_ms());
        rt.recording_due.get_or_insert(Instant::now() + SETTLE);
    }
}

fn finish_what_is_due(
    shared: &Arc<Mutex<SharedState>>,
    ring: &Mutex<ReplayRingBuffer>,
    rt: &mut CoordinatorRuntime,
) {
    let now = Instant::now();
    if rt.recording_due.is_some_and(|due| due <= now) {
        rt.recording_due = None;
        finish_active_recording(shared);
    }
    for clip in rt.due_clips.extract_if(.., |clip| clip.write_at <= now) {
        spawn_clip_writer(Arc::clone(shared), ring, clip);
        rt.pace.log_and_reset();
    }
}

/// Looks for games and voice apps, and keeps the right sounds being captured. Asking Windows for
/// every process and window can take longer than a frame, so capture does not wait for it.
fn watch_games_and_audio(
    clock_start: Instant,
    shared: &Arc<Mutex<SharedState>>,
    ring: &Arc<Mutex<ReplayRingBuffer>>,
    meters: &Arc<AudioMeters>,
    mic_muted: &Arc<AtomicBool>,
    stop: &AtomicBool,
) {
    let (sounds, queue) = channel();
    let store = {
        let (shared, ring) = (Arc::clone(shared), Arc::clone(ring));
        thread::Builder::new()
            .name("replayo-audio-store".to_owned())
            .spawn(move || store_audio(clock_start, &queue, &shared, &ring))
    };
    let sink = Mutex::new(sounds.clone());
    let mut audio = AudioRoutes {
        runtime: AudioRuntimeContext {
            clock_start,
            sample_sink: Arc::new(move |chunk| {
                if let Ok(tx) = sink.lock() {
                    let _ = tx.send(Sound::Captured(chunk));
                }
            }),
            meters: Arc::clone(meters),
            mic_muted: Arc::clone(mic_muted),
        },
        sounds,
        apps: None,
        mic: None,
    };
    let mut last_look: Option<Instant> = None;
    let mut load = Load::default();
    let mut capturing = None;
    while !stop.load(Ordering::Relaxed) {
        if last_look.is_none_or(|at| at.elapsed() >= Duration::from_millis(650)) {
            refresh_game_and_discord(shared, ring);
            last_look = Some(Instant::now());
        }
        let Ok(wanted) = shared.lock().map(|st| {
            let (game_pid, _, _) = resolve_target_info(&st);
            st.is_capturing()
                .then(|| (st.settings.audio.clone(), game_pid, st.discord_pid))
        }) else {
            break;
        };
        if capturing != Some(wanted.is_some()) {
            capturing = Some(wanted.is_some());
            log_capturing(shared, wanted.is_some());
            stats().restart();
            load.since_last();
        }
        stats().log_if_due(|| log_buffer(shared, ring, &mut load));
        match wanted {
            Some((settings, game_pid, discord_pid)) => audio.follow(&settings, game_pid, discord_pid),
            None => audio.close(),
        }
        thread::sleep(Duration::from_millis(50));
    }
    drop(audio);
    if let Ok(store) = store {
        let _ = store.join();
    }
}

/// Why capture runs now, or why it does not.
fn log_capturing(shared: &Mutex<SharedState>, capturing: bool) {
    let Ok(st) = shared.lock() else {
        return;
    };
    let capture = &st.settings.capture;
    if capturing {
        log::info!(
            "Capturing: {:?}, {} frames a second, {} Mbit/s, clips of {} s, graphics card's encoder {}",
            capture.resolution,
            capture.fps,
            capture.video_bitrate_mbps,
            capture.clip_duration_secs,
            if capture.graphics_encoder { "allowed" } else { "turned off in Settings" }
        );
    } else if st.replay_enabled {
        log::info!("Not capturing: no game is open, and only games are to be buffered");
    } else {
        log::info!("Not capturing: the replay buffer is off");
    }
}

/// What the ten-second summary says besides the counts.
fn log_buffer(shared: &Mutex<SharedState>, ring: &Mutex<ReplayRingBuffer>, load: &mut Load) {
    let (secs, held) =
        ring.lock().map_or_else(|_| Default::default(), |r| (r.buffered_duration_ms() / 1_000, r.held()));
    let recording = shared
        .lock()
        .ok()
        .and_then(|st| st.recording.as_ref().map(|rec| rec.elapsed_ms() / 1_000))
        .map_or_else(String::new, |secs| format!(", recording for {secs} s"));
    log::info!(
        "Replay buffer: {secs} s, {:.1} MB in memory and {:.0} MB on the disk{recording}; {}",
        held.memory as f64 / f64::from(1 << 20),
        held.disk as f64 / f64::from(1 << 20),
        load.since_last().unwrap_or_else(|| "load unknown".to_owned())
    );
}

fn log_voice_apps(apps: &[DetectedVoiceApp]) {
    if apps.is_empty() {
        log::info!("No voice chat is open");
    }
    for app in apps {
        log::info!("Voice chat open: {} (process {})", app.exe_name, app.pid);
    }
}

fn log_game(game: Option<&DetectedGame>) {
    match game {
        Some(game) => log::info!(
            "Game found: {} (process {}), {}x{}, {}, {}",
            game.exe_name,
            game.pid,
            game.resolution.0,
            game.resolution.1,
            if game.is_fullscreen { "covers the screen" } else { "in a window" },
            if game.from_catalog { "known game" } else { "taken for a game" }
        ),
        None => log::info!("No game is open"),
    }
}

fn refresh_game_and_discord(shared: &Mutex<SharedState>, ring: &Mutex<ReplayRingBuffer>) {
    let (custom_rules, discord_procs, prev_game_pid) = {
        let Ok(st) = shared.lock() else {
            return;
        };
        (
            st.settings.custom_games.clone(),
            st.settings.audio.discord_processes.clone(),
            st.detected_game.as_ref().map(|g| g.pid),
        )
    };

    let started = Instant::now();
    let next_game = detect_active_game(&custom_rules, prev_game_pid);
    let open_voice_apps = find_open_voice_apps(&discord_procs);
    if started.elapsed() > Duration::from_secs(1) {
        log::warn!("Looking for games took {} ms", started.elapsed().as_millis());
    }
    let next_discord = open_voice_apps.first().map(|app| app.pid);

    let mut clear_buffer = false;
    if let Ok(mut st) = shared.lock() {
        if st.discord_pid != next_discord {
            log_voice_apps(&open_voice_apps);
        }
        st.discord_pid = next_discord;
        st.open_voice_apps = open_voice_apps;
        let next_pid = next_game.as_ref().map(|g| g.pid);
        if next_pid != prev_game_pid {
            log_game(next_game.as_ref());
            if next_pid.is_some() && st.recording.is_none() && st.target_override.is_none() {
                clear_buffer = true;
            }
            st.detected_game = next_game.clone();
            st.events.push_back(CaptureEvent::GameChanged(next_game));
        } else if next_game.is_some() {
            st.detected_game = next_game;
        }
    }
    if clear_buffer && let Ok(mut r) = ring.lock() {
        log::info!("Clearing pre-game frames from the replay buffer");
        r.clear_all();
    }
}

enum Sound {
    Captured(AudioChunk),
    /// The app sounds are captured in a new way. The other stem now contains the voice chat, or not.
    Rerouted { voice_in_other: bool },
}

/// The devices being captured. App sounds and the microphone are separate, so a game that starts
/// or closes does not interrupt the microphone.
struct AudioRoutes {
    runtime: AudioRuntimeContext,
    sounds: Sender<Sound>,
    apps: Option<(AppsKey, AudioCaptureHandle)>,
    mic: Option<(Option<String>, AudioCaptureHandle)>,
}

#[derive(Clone, PartialEq, Eq)]
struct AppsKey {
    game_pid: Option<u32>,
    discord_pid: Option<u32>,
    game: bool,
    discord: bool,
    other: bool,
}

impl AudioRoutes {
    fn follow(&mut self, settings: &AudioTrackSettings, game_pid: Option<u32>, discord_pid: Option<u32>) {
        let nothing = AudioCaptureTarget {
            game_pid: None,
            discord_pid: None,
            capture_game: false,
            capture_discord: false,
            capture_other: false,
            capture_mic: false,
            mic_device: None,
            runtime: self.runtime.clone(),
        };

        let key = AppsKey {
            game_pid,
            discord_pid,
            game: settings.separate_game_audio,
            discord: settings.separate_discord_audio,
            other: settings.separate_other_audio,
        };
        if self.apps.as_ref().is_none_or(|(open, _)| *open != key) {
            self.apps = None;
            let voice_in_other =
                key.game && game_pid.is_some() && key.discord && discord_pid.is_some();
            log::info!(
                "Sound tracks: game {}, voice chat {}, other sounds {}{}",
                route(key.game, game_pid),
                route(key.discord, discord_pid),
                if key.other { "on" } else { "off" },
                if voice_in_other { " with the voice chat taken out" } else { "" }
            );
            let _ = self.sounds.send(Sound::Rerouted { voice_in_other });
            let handle = AudioCaptureHandle::start(AudioCaptureTarget {
                game_pid,
                discord_pid,
                capture_game: key.game,
                capture_discord: key.discord,
                capture_other: key.other,
                ..nothing.clone()
            });
            self.apps = Some((key, handle));
        }

        if !settings.capture_microphone {
            self.mic = None;
        } else if self.mic.as_ref().is_none_or(|(open, _)| *open != settings.mic_device) {
            self.mic = None;
            let handle = AudioCaptureHandle::start(AudioCaptureTarget {
                capture_mic: true,
                mic_device: settings.mic_device.clone(),
                ..nothing
            });
            self.mic = Some((settings.mic_device.clone(), handle));
        }
    }

    fn close(&mut self) {
        if self.apps.is_some() || self.mic.is_some() {
            log::info!("Sound is not captured any more");
        }
        self.apps = None;
        self.mic = None;
    }
}

fn route(on: bool, pid: Option<u32>) -> String {
    match pid {
        _ if !on => "off".to_owned(),
        Some(pid) => format!("from process {pid}"),
        None => "waiting for one to open".to_owned(),
    }
}

/// Puts captured sound into the replay buffer and the recording. On a thread of its own because
/// both can be busy, and a thread that empties an audio device must never wait.
fn store_audio(
    clock_start: Instant,
    queue: &Receiver<Sound>,
    shared: &Mutex<SharedState>,
    ring: &Mutex<ReplayRingBuffer>,
) {
    let store = |chunk: &AudioChunk| {
        if let Ok(mut r) = ring.lock() {
            r.push_audio(chunk);
        }
        if let Ok(mut st) = shared.lock()
            && let Some(rec) = st.recording.as_mut()
        {
            rec.push_audio(chunk);
        }
    };
    let mut canceller: Option<VoiceCanceller> = None;
    loop {
        match queue.recv_timeout(Duration::from_millis(20)) {
            Ok(Sound::Rerouted { voice_in_other }) => {
                if let Some(mut old) = canceller.take() {
                    old.take_ready(i64::MAX).iter().for_each(store);
                }
                canceller = voice_in_other.then(VoiceCanceller::default);
            }
            Ok(Sound::Captured(chunk)) => {
                stats().sound(&chunk);
                match &mut canceller {
                    Some(c) if chunk.stem_idx == 2 => c.push_other(chunk),
                    Some(c) if chunk.stem_idx == 1 => {
                        c.push_voice(&chunk);
                        store(&chunk);
                    }
                    _ => store(&chunk),
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if let Some(c) = &mut canceller {
            c.take_ready(clock_frames(clock_start)).iter().for_each(store);
        }
    }
}

/// Waits for the next position on the frame grid and captures the screen there.
fn capture_video_tick(
    settings: &CaptureSettings,
    shared: &Mutex<SharedState>,
    video: &mut VideoPipeline,
    rt: &mut CoordinatorRuntime,
) {
    let fps = settings.fps.clamp(15, 120);
    let interval = Duration::from_secs(1) / fps;
    let elapsed = rt.clock_start.elapsed();
    let mut slot = (elapsed.as_secs_f64() * f64::from(fps)) as u64;
    if rt.capturing_slot == Some(slot) {
        slot += 1;
        let start = Duration::from_secs_f64(slot as f64 / f64::from(fps));
        thread::sleep(start.saturating_sub(elapsed));
    }

    let (target, is_recording) = shared
        .lock()
        .ok()
        .map(|st| (resolve_capture_target(&st), st.recording.is_some()))
        .unwrap_or((None, false));
    let target_pid = target.map(|t| t.pid);
    if target_pid != rt.last_target_pid {
        rt.last_target_pid = target_pid;
        if !is_recording {
            rt.last_frame = None;
        }
    }

    let size = |src_w, src_h| {
        let (width, height) = settings.resolution.resolve(src_w, src_h);
        ((width & !1).max(16), (height & !1).max(16))
    };
    let captured = rt.capturer.capture(target, interval / 2, size);
    let captured_slot = rt.capturing_slot.replace(slot);
    let changed = matches!(captured, Ok(Some(_)));
    let failed = captured.is_err();
    match captured {
        Ok(frame) => {
            if rt.trouble.solved() {
                log::info!("The screen is captured again");
            }
            rt.last_frame = frame.or(rt.last_frame.take());
        }
        Err(err) => {
            if let Some(err) = rt.trouble.problem(&err) {
                log::error!("The screen could not be captured: {err}");
            }
            if let Ok(mut st) = shared.lock() {
                st.last_error = Some(err);
            }
        }
    }
    // Changing the frame rate renumbers the grid.
    let Some(captured_slot) = captured_slot.filter(|&s| s < slot) else {
        return;
    };

    let (width, height) = rt.last_frame.as_ref().map_or_else(
        || {
            let (src_w, src_h) = rt.capturer.fallback_dimensions(target);
            size(src_w, src_h)
        },
        |f| (f.width, f.height),
    );
    let taken = video.push(FrameJob {
        slot: captured_slot,
        format: VideoFormat {
            width,
            height,
            fps,
            bitrate_kbps: settings
                .video_bitrate_mbps
                .saturating_mul(1000)
                .clamp(2_000, 80_000),
        },
        frame: rt.last_frame.clone(),
        hardware: hardware_encoder().filter(|_| settings.graphics_encoder),
    });
    rt.pace.due += slot - captured_slot;
    rt.pace.late += slot - captured_slot - 1;
    rt.pace.refused += u64::from(!taken);
    let late = slot - captured_slot - 1;
    let mut counts = stats().video();
    counts.due += late + 1;
    counts.late += late;
    counts.longest_gap = counts.longest_gap.max(late);
    counts.refused += u64::from(!taken);
    counts.changed += u64::from(changed);
    counts.capture_errors += u64::from(failed);
}

fn spawn_clip_writer(shared: Arc<Mutex<SharedState>>, ring: &Mutex<ReplayRingBuffer>, clip: DueClip) {
    let snapshot: Result<ReplaySnapshot, String> = ring
        .lock()
        .map_err(|_| "ring lock poisoned".to_owned())
        .and_then(|r| r.snapshot(clip.end_ms));

    let (clips_root, game_name, exe_name, audio_settings) = {
        let Ok(st) = shared.lock() else {
            return;
        };
        let (_, game, exe) = resolve_target_info(&st);
        (
            st.settings.clips_root(),
            game,
            exe,
            st.settings.audio.clone(),
        )
    };

    let snap = match snapshot {
        Ok(s) => s,
        Err(err) => {
            push_error(&shared, "Nothing to make a clip of", err);
            return;
        }
    };

    let writer = thread::Builder::new()
        .name("replayo-clip-save".to_owned())
        .spawn(move || {
            match snap.write_bundle(&clips_root, &game_name, &exe_name, &audio_settings) {
                Ok(entry) => {
                    log::info!(
                        "Clip saved {} ms after it was requested: {}",
                        clip.requested.elapsed().as_millis(),
                        describe(&entry)
                    );
                    push_event(&shared, CaptureEvent::ClipSaved(entry));
                }
                Err(err) => {
                    if let Some(overlay) = clip.overlay {
                        overlay.show(Notice::Failed);
                    }
                    push_error(&shared, "Clip not saved", err);
                }
            }
        });
    if let Err(err) = writer {
        log::error!("Clip not saved: {err}");
    }
}

/// A saved clip or recording, for the log.
fn describe(entry: &ClipEntry) -> String {
    let tracks: Vec<String> = entry
        .stems
        .iter()
        .map(|s| format!("{}{}", s.kind.display_name(), if s.has_audio { "" } else { " (silent)" }))
        .collect();
    format!(
        "{:.1} s, {}x{} at {}, {:.1} MB, sound tracks: {}, in {}",
        entry.duration_ms as f64 / 1_000.0,
        entry.width,
        entry.height,
        entry.fps,
        entry.size_bytes as f64 / f64::from(1 << 20),
        if tracks.is_empty() { "none".to_owned() } else { tracks.join(", ") },
        entry.folder.display()
    )
}

fn start_plain_recording(shared: &Mutex<SharedState>, now_ms: u64) {
    let Ok(mut st) = shared.lock() else {
        return;
    };
    if st.recording.is_some() {
        return;
    }
    // The encoder's real size replaces this with the first picture.
    let (w, h) = st.settings.capture.resolution.resolve(1920, 1080);
    let fps = st.settings.capture.fps.clamp(15, 120);
    let (_, game_name, exe_name) = resolve_target_info(&st);
    let clips_root = st.settings.clips_root();
    let audio_cfg = st.settings.audio.clone();

    match PlainRecordingSession::start(
        &clips_root,
        &game_name,
        &exe_name,
        w,
        h,
        fps,
        now_ms,
        audio_cfg,
    ) {
        Ok(sess) => {
            log::info!("Recording into {}", sess.folder.display());
            st.recording = Some(sess);
        }
        Err(err) => {
            log::error!("Recording not started: {err}");
            st.events.push_back(CaptureEvent::Error(err));
        }
    }
}

/// Takes the active recording, if any, and saves it on the returned thread.
fn finish_active_recording(shared: &Arc<Mutex<SharedState>>) -> Option<JoinHandle<()>> {
    let rec = shared.lock().ok()?.recording.take()?;
    let shared_c = Arc::clone(shared);
    let started = Instant::now();
    thread::Builder::new()
        .name("replayo-rec-finalize".to_owned())
        .spawn(move || match rec.finish() {
            Ok(entry) => {
                log::info!(
                    "Recording saved in {} ms: {}",
                    started.elapsed().as_millis(),
                    describe(&entry)
                );
                push_event(&shared_c, CaptureEvent::RecordingSaved(entry));
            }
            Err(err) => push_error(&shared_c, "Recording not saved completely", err),
        })
        .map_err(|err| log::error!("Recording not saved: {err}"))
        .ok()
}
