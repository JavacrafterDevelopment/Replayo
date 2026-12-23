//! Game detection, desktop capture, multi-track WASAPI/mic audio capture,
//! rolling replay buffer, plain full-session recording, and global hotkeys.

pub mod audio_capture;
pub mod game_detect;
pub mod hotkeys;
pub mod ring;
pub mod single_instance;
pub mod video_capture;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use audio_capture::{
    AudioCaptureHandle, AudioCaptureTarget, AudioMeters, AudioRuntimeContext, list_input_devices,
};
use game_detect::{
    DetectedVoiceApp, RunningWindow, detect_active_game, find_open_voice_apps,
    list_visible_windows,
};
use hotkeys::{HotkeyAction, HotkeyConfig, HotkeyHandle, spawn_hotkey_listener};
use replayo_core::games::DetectedGame;
use replayo_core::library::ClipEntry;
use replayo_core::settings::ReplayoSettings;
use ring::{PlainRecordingSession, ReplayRingBuffer, ReplaySnapshot};
use video_capture::{
    BgraFrame, BgraScaler, ScreenCapturer, VideoEncoder, blank_yuv, create_h264_encoder,
    downscale_bgra_to_rgba,
};

const STRIP_THUMB_W: u32 = 320;
const STRIP_THUMB_H: u32 = 180;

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
    SaveClip,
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

        let ring = Arc::new(Mutex::new(ReplayRingBuffer::new(
            window_secs,
            init_w,
            init_h,
            fps,
        )));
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
        self.hotkey_handle.update(HotkeyConfig {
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
        self.push_msg(ControlMsg::SaveClip);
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

    pub fn set_target_override(&self, window: Option<RunningWindow>) {
        self.push_msg(ControlMsg::SetTargetOverride(window));
    }

    pub fn list_windows(&self) -> Vec<RunningWindow> {
        list_visible_windows()
    }

    pub fn list_microphones(&self) -> Vec<String> {
        list_input_devices()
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
        } else if st.replay_enabled
            && (!st.settings.capture.only_buffer_when_game_open
                || st.detected_game.is_some()
                || st.target_override.is_some())
        {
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

#[derive(Clone, PartialEq, Eq)]
struct AudioRouteKey {
    game_pid: Option<u32>,
    discord_pid: Option<u32>,
    separate_game_audio: bool,
    separate_discord_audio: bool,
    separate_other_audio: bool,
    capture_microphone: bool,
    mic_device: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
struct VideoKey {
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
}

struct CoordinatorRuntime {
    started_at: Instant,
    capturer: ScreenCapturer,
    scaler: BgraScaler,
    encoder: Option<Box<dyn VideoEncoder>>,
    video_key: Option<VideoKey>,
    audio_handle: Option<AudioCaptureHandle>,
    audio_key: Option<AudioRouteKey>,
    last_frame: Option<BgraFrame>,
    frame_index: i64,
    last_thumb_at: Instant,
    last_detect_at: Instant,
}

impl CoordinatorRuntime {
    fn now_ms(&self) -> u64 {
        self.started_at.elapsed().as_millis() as u64
    }
}

fn push_event(shared: &Mutex<SharedState>, ev: CaptureEvent) {
    if let Ok(mut st) = shared.lock() {
        st.events.push_back(ev);
    }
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

fn run_capture_coordinator(
    shared: Arc<Mutex<SharedState>>,
    ring: Arc<Mutex<ReplayRingBuffer>>,
    meters: Arc<AudioMeters>,
    mic_muted: Arc<AtomicBool>,
    inbox: Arc<Mutex<VecDeque<ControlMsg>>>,
    hk_rx: Receiver<HotkeyAction>,
    stop: Arc<AtomicBool>,
) {
    let mut rt = CoordinatorRuntime {
        started_at: Instant::now(),
        capturer: ScreenCapturer::new(),
        scaler: BgraScaler::default(),
        encoder: None,
        video_key: None,
        audio_handle: None,
        audio_key: None,
        last_frame: None,
        frame_index: 0,
        last_thumb_at: Instant::now() - Duration::from_secs(5),
        last_detect_at: Instant::now() - Duration::from_secs(5),
    };

    while !stop.load(Ordering::Relaxed) {
        let frame_start = Instant::now();
        while let Ok(hk_act) = hk_rx.try_recv() {
            let msg = match hk_act {
                HotkeyAction::SaveClip => ControlMsg::SaveClip,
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

        if rt.last_detect_at.elapsed() >= Duration::from_millis(650) {
            refresh_game_and_discord(&shared);
            rt.last_detect_at = Instant::now();
        }

        let (active_capture, settings, game_pid, discord_pid) = {
            let Ok(st) = shared.lock() else {
                break;
            };
            let allow_buffer = st.replay_enabled
                && (!st.settings.capture.only_buffer_when_game_open
                    || st.detected_game.is_some()
                    || st.target_override.is_some());
            let active = allow_buffer || st.recording.is_some();
            let (gpid, _, _) = resolve_target_info(&st);
            (active, st.settings.clone(), gpid, st.discord_pid)
        };

        if active_capture {
            ensure_audio_route(
                &settings,
                game_pid,
                discord_pid,
                &shared,
                &ring,
                &meters,
                &mic_muted,
                &mut rt,
            );
            capture_video_tick(&settings, &shared, &ring, &mut rt);
        } else {
            rt.audio_handle = None;
            rt.audio_key = None;
            rt.encoder = None;
            rt.video_key = None;
            rt.last_frame = None;
        }

        let fps = settings.capture.fps.clamp(15, 120);
        let interval = Duration::from_secs_f64(1.0 / f64::from(fps));
        let elapsed = frame_start.elapsed();
        if elapsed < interval {
            thread::sleep(interval - elapsed);
        }
    }

    // Save an active recording first: the process ends once this thread does, and closing the
    // audio devices can stall.
    if let Some(saving) = finish_active_recording(&shared) {
        let _ = saving.join();
    }
    rt.audio_handle = None;
}

fn handle_control_messages(
    shared: &Arc<Mutex<SharedState>>,
    ring: &Arc<Mutex<ReplayRingBuffer>>,
    mic_muted: &Arc<AtomicBool>,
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
                if let Ok(mut r) = ring.lock() {
                    r.set_window_secs(new_cfg.capture.clip_duration_secs.clamp(5, 300));
                }
                if let Ok(mut st) = shared.lock() {
                    st.settings = *new_cfg;
                }
                rt.last_detect_at = Instant::now() - Duration::from_secs(5);
            }
            ControlMsg::SetReplayEnabled(on) => {
                if let Ok(mut st) = shared.lock() {
                    st.replay_enabled = on;
                }
            }
            ControlMsg::SetTargetOverride(win) => {
                if let Ok(mut st) = shared.lock() {
                    st.target_override = win;
                }
            }
            ControlMsg::ToggleMicMute => {
                let next = !mic_muted.load(Ordering::Relaxed);
                mic_muted.store(next, Ordering::SeqCst);
                if let Ok(mut st) = shared.lock() {
                    st.settings.audio.mic_muted = next;
                }
                push_event(shared, CaptureEvent::MicMutedChanged(next));
            }
            ControlMsg::SaveClip => spawn_clip_writer(Arc::clone(shared), Arc::clone(ring)),
            ControlMsg::StartRecording => start_plain_recording(shared, rt.now_ms()),
            ControlMsg::StopRecording => {
                finish_active_recording(shared);
            }
            ControlMsg::ToggleRecording => {
                let is_rec = shared.lock().is_ok_and(|st| st.recording.is_some());
                if is_rec {
                    finish_active_recording(shared);
                } else {
                    start_plain_recording(shared, rt.now_ms());
                }
            }
        }
    }
    true
}

fn refresh_game_and_discord(shared: &Mutex<SharedState>) {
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

    let next_game = detect_active_game(&custom_rules);
    let open_voice_apps = find_open_voice_apps(&discord_procs);
    let next_discord = open_voice_apps.first().map(|app| app.pid);

    if let Ok(mut st) = shared.lock() {
        st.discord_pid = next_discord;
        st.open_voice_apps = open_voice_apps;
        if next_game.as_ref().map(|g| g.pid) != prev_game_pid {
            st.detected_game = next_game.clone();
            st.events.push_back(CaptureEvent::GameChanged(next_game));
        } else if next_game.is_some() {
            st.detected_game = next_game;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn ensure_audio_route(
    settings: &ReplayoSettings,
    game_pid: Option<u32>,
    discord_pid: Option<u32>,
    shared: &Arc<Mutex<SharedState>>,
    ring: &Arc<Mutex<ReplayRingBuffer>>,
    meters: &Arc<AudioMeters>,
    mic_muted: &Arc<AtomicBool>,
    rt: &mut CoordinatorRuntime,
) {
    let key = AudioRouteKey {
        game_pid,
        discord_pid,
        separate_game_audio: settings.audio.separate_game_audio,
        separate_discord_audio: settings.audio.separate_discord_audio,
        separate_other_audio: settings.audio.separate_other_audio,
        capture_microphone: settings.audio.capture_microphone,
        mic_device: settings.audio.mic_device.clone(),
    };

    if rt.audio_key.as_ref() == Some(&key) && rt.audio_handle.is_some() {
        return;
    }

    rt.audio_handle = None;
    let ring_sink = Arc::clone(ring);
    let shared_sink = Arc::clone(shared);
    let sink: audio_capture::AudioSampleSink = Arc::new(move |stem_idx, samples| {
        if let Ok(mut r) = ring_sink.lock() {
            r.push_audio(stem_idx, samples);
        }
        if let Ok(mut st) = shared_sink.lock()
            && let Some(rec) = st.recording.as_mut()
        {
            rec.push_audio(stem_idx, samples);
        }
    });

    let handle = AudioCaptureHandle::start(AudioCaptureTarget {
        game_pid: key.game_pid,
        discord_pid: key.discord_pid,
        capture_game: key.separate_game_audio,
        capture_discord: key.separate_discord_audio,
        capture_other: key.separate_other_audio,
        capture_mic: key.capture_microphone,
        mic_device: key.mic_device.clone(),
        exclude_discord_from_other: key.separate_discord_audio,
        runtime: AudioRuntimeContext {
            sample_sink: sink,
            meters: Arc::clone(meters),
            mic_muted: Arc::clone(mic_muted),
        },
    });
    rt.audio_handle = Some(handle);
    rt.audio_key = Some(key);
}

fn capture_video_tick(
    settings: &ReplayoSettings,
    shared: &Mutex<SharedState>,
    ring: &Mutex<ReplayRingBuffer>,
    rt: &mut CoordinatorRuntime,
) {
    match rt.capturer.capture(None) {
        Ok(Some(frame)) => {
            rt.last_frame = Some(frame);
        }
        Ok(None) => {}
        Err(err) => {
            if let Ok(mut st) = shared.lock() {
                st.last_error = Some(err);
            }
        }
    }

    let (src_w, src_h) = rt
        .last_frame
        .as_ref()
        .map(|f| (f.width, f.height))
        .unwrap_or_else(|| rt.capturer.fallback_dimensions(None));
    let (dst_w, dst_h) = settings.capture.resolution.resolve(src_w, src_h);
    let dst_w = (dst_w & !1).max(16);
    let dst_h = (dst_h & !1).max(16);
    let fps = settings.capture.fps.clamp(15, 120);
    let bitrate_kbps = settings
        .capture
        .video_bitrate_mbps
        .saturating_mul(1000)
        .clamp(2_000, 80_000);

    let key = VideoKey {
        width: dst_w,
        height: dst_h,
        fps,
        bitrate_kbps,
    };

    if rt.video_key.as_ref() != Some(&key) || rt.encoder.is_none() {
        match create_h264_encoder(dst_w, dst_h, fps, bitrate_kbps) {
            Ok(enc) => {
                let backend = enc.backend_name().to_owned();
                rt.encoder = Some(enc);
                rt.video_key = Some(key);
                rt.frame_index = 0;
                if let Ok(mut r) = ring.lock() {
                    r.reconfigure_video(dst_w, dst_h, fps);
                }
                if let Ok(mut st) = shared.lock() {
                    st.encoder_backend = backend;
                    st.last_error = None;
                }
            }
            Err(err) => {
                if let Ok(mut st) = shared.lock() {
                    st.last_error = Some(err);
                }
                return;
            }
        }
    }

    let Some(encoder) = rt.encoder.as_mut() else {
        return;
    };

    let yuv = if let Some(frame) = &rt.last_frame {
        rt.scaler
            .convert(&frame.data, frame.width, frame.height, dst_w, dst_h)
    } else {
        blank_yuv(dst_w, dst_h)
    };

    let duration_ticks = 90_000u32 / fps.max(1);
    let pts_ticks = rt.frame_index.saturating_mul(i64::from(duration_ticks));
    rt.frame_index += 1;

    let packets = match encoder.encode_yuv(&yuv, pts_ticks, duration_ticks) {
        Ok(pkts) => pkts,
        Err(err) => {
            log::warn!("Video encode failed ({err}); resetting encoder");
            rt.encoder = None;
            return;
        }
    };
    let (sps, pps) = encoder.sps_pps();
    let ts_ms = rt.now_ms();

    let emit_thumb = rt.last_thumb_at.elapsed() >= Duration::from_millis(1_800);
    let thumb_arc: Option<Arc<[u8]>> = if emit_thumb {
        rt.last_thumb_at = Instant::now();
        rt.last_frame.as_ref().map(|f| {
            let rgba = downscale_bgra_to_rgba(
                &f.data,
                f.width,
                f.height,
                STRIP_THUMB_W,
                STRIP_THUMB_H,
            );
            Arc::from(rgba.into_boxed_slice())
        })
    } else {
        None
    };

    if let Ok(mut r) = ring.lock() {
        r.set_sps_pps(sps.clone(), pps.clone());
        for pkt in packets.iter().cloned() {
            r.push_video(ts_ms, pkt);
        }
        if let Some(ref arc) = thumb_arc {
            r.push_thumb(ts_ms, STRIP_THUMB_W, STRIP_THUMB_H, Arc::clone(arc));
        }
    }

    if let Ok(mut st) = shared.lock()
        && let Some(rec) = st.recording.as_mut()
    {
        for pkt in packets {
            rec.push_video(ts_ms, &sps, &pps, pkt);
        }
        if let Some(arc) = thumb_arc {
            rec.push_thumb(ts_ms, STRIP_THUMB_W, STRIP_THUMB_H, arc);
        }
    }
}

fn spawn_clip_writer(shared: Arc<Mutex<SharedState>>, ring: Arc<Mutex<ReplayRingBuffer>>) {
    let snapshot: Result<ReplaySnapshot, String> = ring
        .lock()
        .map_err(|_| "ring lock poisoned".to_owned())
        .and_then(|r| r.snapshot());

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
            push_event(&shared, CaptureEvent::Error(err));
            return;
        }
    };

    let _ = thread::Builder::new()
        .name("replayo-clip-save".to_owned())
        .spawn(move || {
            match snap.write_bundle(&clips_root, &game_name, &exe_name, &audio_settings) {
                Ok(entry) => push_event(&shared, CaptureEvent::ClipSaved(entry)),
                Err(err) => push_event(&shared, CaptureEvent::Error(err)),
            }
        });
}

fn start_plain_recording(shared: &Mutex<SharedState>, now_ms: u64) {
    let Ok(mut st) = shared.lock() else {
        return;
    };
    if st.recording.is_some() {
        return;
    }
    let (w, h) = st.settings.capture.resolution.resolve(1920, 1080);
    let w = (w & !1).max(16);
    let h = (h & !1).max(16);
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
        Ok(sess) => st.recording = Some(sess),
        Err(err) => st.events.push_back(CaptureEvent::Error(err)),
    }
}

/// Takes the active recording, if any, and saves it on the returned thread.
fn finish_active_recording(shared: &Arc<Mutex<SharedState>>) -> Option<JoinHandle<()>> {
    let rec = shared.lock().ok()?.recording.take()?;
    let shared_c = Arc::clone(shared);
    thread::Builder::new()
        .name("replayo-rec-finalize".to_owned())
        .spawn(move || match rec.finish() {
            Ok(entry) => push_event(&shared_c, CaptureEvent::RecordingSaved(entry)),
            Err(err) => push_event(&shared_c, CaptureEvent::Error(err)),
        })
        .ok()
}
