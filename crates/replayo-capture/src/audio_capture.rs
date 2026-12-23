//! Cross-platform audio device enumeration, microphone capture, and Windows WASAPI
//! process-isolated multi-track audio capture (Game / Discord / Other / Microphone).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use replayo_core::wav::{SAMPLE_RATE, resample_stereo_linear};

/// Live normalized RMS/peak audio levels (`0.0..=1.0`) for all 4 stems.
#[derive(Debug, Default)]
pub struct AudioMeters {
    peaks: [AtomicU32; 4],
}

impl AudioMeters {
    pub fn set_peak(&self, stem_idx: usize, interleaved_stereo: &[f32]) {
        let Some(slot) = self.peaks.get(stem_idx) else {
            return;
        };
        let mut peak = 0.0_f32;
        for &s in interleaved_stereo {
            let a = s.abs();
            if a > peak {
                peak = a;
            }
        }
        let prev = f32::from_bits(slot.load(Ordering::Relaxed));
        let smoothed = peak.max(prev * 0.72).clamp(0.0, 1.0);
        slot.store(smoothed.to_bits(), Ordering::Relaxed);
    }

    pub fn clear_peak(&self, stem_idx: usize) {
        if let Some(slot) = self.peaks.get(stem_idx) {
            slot.store(0.0_f32.to_bits(), Ordering::Relaxed);
        }
    }

    pub fn peaks(&self) -> [f32; 4] {
        [
            f32::from_bits(self.peaks[0].load(Ordering::Relaxed)),
            f32::from_bits(self.peaks[1].load(Ordering::Relaxed)),
            f32::from_bits(self.peaks[2].load(Ordering::Relaxed)),
            f32::from_bits(self.peaks[3].load(Ordering::Relaxed)),
        ]
    }
}

/// Callback receiving resampled `48_000 Hz` interleaved stereo `f32` audio for stem index `0..=3`.
pub type AudioSampleSink = Arc<dyn Fn(usize, &[f32]) + Send + Sync>;

/// Static runtime routing handles shared with the audio worker threads.
#[derive(Clone)]
pub struct AudioRuntimeContext {
    pub sample_sink: AudioSampleSink,
    pub meters: Arc<AudioMeters>,
    pub mic_muted: Arc<AtomicBool>,
}

/// Target configuration for starting the multi-stem audio capture threads.
#[derive(Clone)]
pub struct AudioCaptureTarget {
    pub game_pid: Option<u32>,
    pub discord_pid: Option<u32>,
    pub capture_game: bool,
    pub capture_discord: bool,
    pub capture_other: bool,
    pub capture_mic: bool,
    pub mic_device: Option<String>,
    pub exclude_discord_from_other: bool,
    pub runtime: AudioRuntimeContext,
}

/// Running multi-stem audio capture handle. Stops all worker threads on drop.
pub struct AudioCaptureHandle {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl AudioCaptureHandle {
    pub fn start(target: AudioCaptureTarget) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();

        if target.capture_mic {
            let stop_flag = Arc::clone(&stop);
            let device_pref = target.mic_device.clone();
            let runtime = target.runtime.clone();
            threads.push(
                thread::Builder::new()
                    .name("replayo-mic".to_owned())
                    .spawn(move || run_mic_capture(stop_flag, device_pref, runtime))
                    .unwrap_or_else(|_| thread::spawn(|| {})),
            );
        }

        #[cfg(windows)]
        {
            win::spawn_wasapi_stems(&target, &stop, &mut threads);
        }

        Self { stop, threads }
    }

    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for h in self.threads.drain(..) {
            let _ = h.join();
        }
        #[cfg(not(windows))]
        let _ = SAMPLE_RATE;
    }
}

impl Drop for AudioCaptureHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

/// Creates the audio library's process-wide device enumerator. Call once on the main thread before
/// anything else uses audio devices: on Windows the enumerator belongs to the COM apartment of the
/// first thread that uses it and becomes invalid when that thread ends.
pub fn prime_audio_host() {
    let _ = std::panic::catch_unwind(|| {
        let _ = cpal::default_host().output_devices().map(|_| ());
    });
}

/// Enumerates all available microphone/input device names.
pub fn list_input_devices() -> Vec<String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let host = cpal::default_host();
        let Ok(devices) = host.input_devices() else {
            return Vec::new();
        };
        let mut names = Vec::new();
        for dev in devices {
            if let Ok(desc) = dev.description() {
                names.push(desc.name().to_owned());
            } else {
                names.push(dev.to_string());
            }
        }
        names
    }))
    .unwrap_or_default()
}

/// Enumerates all available playback/output device names.
pub fn list_output_devices() -> Vec<String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let host = cpal::default_host();
        let Ok(devices) = host.output_devices() else {
            return Vec::new();
        };
        let mut names = Vec::new();
        for dev in devices {
            if let Ok(desc) = dev.description() {
                names.push(desc.name().to_owned());
            } else {
                names.push(dev.to_string());
            }
        }
        names
    }))
    .unwrap_or_default()
}

fn select_input_device(preferred: Option<&str>) -> Option<cpal::Device> {
    let host = cpal::default_host();
    if let Some(wanted) = preferred.filter(|s| !s.trim().is_empty())
        && let Ok(devices) = host.input_devices()
    {
        for dev in devices {
            let name = dev
                .description()
                .ok()
                .map(|d| d.name().to_owned())
                .unwrap_or_else(|| dev.to_string());
            if name.eq_ignore_ascii_case(wanted) {
                return Some(dev);
            }
        }
    }
    host.default_input_device()
}

fn pick_input_config(device: &cpal::Device) -> Option<cpal::SupportedStreamConfig> {
    if let Ok(def) = device.default_input_config() {
        return Some(def);
    }
    let mut ranges = device.supported_input_configs().ok()?;
    ranges.next().map(|range| range.with_max_sample_rate())
}

fn interleaved_to_stereo_48k(raw: &[f32], channels: usize, src_rate: u32) -> Vec<f32> {
    if raw.is_empty() || channels == 0 {
        return Vec::new();
    }
    let frames = raw.len() / channels;
    let mut stereo = Vec::with_capacity(frames * 2);
    for f in 0..frames {
        let base = f * channels;
        let left = raw[base];
        let right = if channels >= 2 { raw[base + 1] } else { left };
        stereo.push(left);
        stereo.push(right);
    }
    if src_rate == SAMPLE_RATE {
        stereo
    } else {
        resample_stereo_linear(&stereo, src_rate, SAMPLE_RATE)
    }
}

fn push_mic_chunk(raw_f32: &[f32], channels: usize, src_rate: u32, runtime: &AudioRuntimeContext) {
    let stereo = if runtime.mic_muted.load(Ordering::Relaxed) {
        let frames = (raw_f32.len() / channels.max(1)) * (SAMPLE_RATE as usize)
            / (src_rate.max(1) as usize);
        runtime.meters.clear_peak(3);
        vec![0.0_f32; frames.max(1) * 2]
    } else {
        let resampled = interleaved_to_stereo_48k(raw_f32, channels, src_rate);
        runtime.meters.set_peak(3, &resampled);
        resampled
    };
    if !stereo.is_empty() {
        (runtime.sample_sink)(3, &stereo);
    }
}

fn run_mic_capture(
    stop: Arc<AtomicBool>,
    preferred: Option<String>,
    runtime: AudioRuntimeContext,
) {
    let meters = Arc::clone(&runtime.meters);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        run_mic_capture_inner(stop, preferred, runtime);
    }));
    meters.clear_peak(3);
}

fn run_mic_capture_inner(
    stop: Arc<AtomicBool>,
    preferred: Option<String>,
    runtime: AudioRuntimeContext,
) {
    let Some(device) = select_input_device(preferred.as_deref()) else {
        runtime.meters.clear_peak(3);
        return;
    };
    let Some(supported) = pick_input_config(&device) else {
        runtime.meters.clear_peak(3);
        return;
    };

    let format = supported.sample_format();
    let cfg: cpal::StreamConfig = supported.into();
    let channels = cfg.channels as usize;
    let src_rate = cfg.sample_rate;
    let err_fn = |err| log::warn!("microphone stream error: {err}");

    let stream = match format {
        cpal::SampleFormat::F32 => {
            let rt = runtime.clone();
            device.build_input_stream(
                cfg,
                move |data: &[f32], _| push_mic_chunk(data, channels, src_rate, &rt),
                err_fn,
                None,
            )
        }
        cpal::SampleFormat::I16 => {
            let rt = runtime.clone();
            device.build_input_stream(
                cfg,
                move |data: &[i16], _| {
                    let converted: Vec<f32> = data
                        .iter()
                        .map(|&s| f32::from(s) / f32::from(i16::MAX))
                        .collect();
                    push_mic_chunk(&converted, channels, src_rate, &rt);
                },
                err_fn,
                None,
            )
        }
        _ => {
            let rt = runtime.clone();
            device.build_input_stream(
                cfg,
                move |data: &[u16], _| {
                    let converted: Vec<f32> = data
                        .iter()
                        .map(|&s| (f32::from(s) - 32_768.0) / 32_768.0)
                        .collect();
                    push_mic_chunk(&converted, channels, src_rate, &rt);
                },
                err_fn,
                None,
            )
        }
    };

    let Ok(stream) = stream else {
        log::warn!("failed to open microphone capture stream");
        runtime.meters.clear_peak(3);
        return;
    };

    if stream.play().is_err() {
        runtime.meters.clear_peak(3);
        return;
    }

    while !stop.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(25));
    }
    runtime.meters.clear_peak(3);
    drop(stream);
}

/// Time-aligned echo canceller that removes captured Discord voice audio from the
/// `Other` (`EXCLUDE game_pid`) system loopback stream without introducing echo artifacts.
#[derive(Debug)]
pub struct DiscordEchoCanceller {
    /// Rolling `48_000 Hz` interleaved stereo samples from Discord (`<= 12_000` frames).
    history: VecDeque<f32>,
    max_floats: usize,
    last_discord_peak: f32,
}

impl Default for DiscordEchoCanceller {
    fn default() -> Self {
        Self::new()
    }
}

impl DiscordEchoCanceller {
    pub fn new() -> Self {
        Self {
            history: VecDeque::with_capacity(24_000),
            max_floats: 24_000, // 250 ms at 48kHz stereo
            last_discord_peak: 0.0,
        }
    }

    pub fn push_discord(&mut self, stereo: &[f32]) {
        let mut peak = 0.0_f32;
        for &s in stereo {
            let a = s.abs();
            if a > peak {
                peak = a;
            }
            self.history.push_back(s);
        }
        while self.history.len() > self.max_floats {
            let _ = self.history.pop_front();
        }
        self.last_discord_peak = peak.max(self.last_discord_peak * 0.75);
    }

    pub fn subtract_from_other(&self, other: &mut [f32]) {
        if other.len() < 8 || self.last_discord_peak < 0.002 || self.history.len() < other.len() {
            return;
        }
        let hist = self.history.make_contiguous_view();
        if hist.len() < other.len() {
            return;
        }
        let Some((best_start, alpha)) = find_aligned_gain(&hist, other) else {
            return;
        };
        apply_verified_subtraction(other, &hist[best_start..best_start + other.len()], alpha);
    }
}

trait DequeSliceView {
    fn make_contiguous_view(&self) -> Vec<f32>;
}

impl DequeSliceView for VecDeque<f32> {
    fn make_contiguous_view(&self) -> Vec<f32> {
        let mut out = Vec::with_capacity(self.len());
        let (a, b) = self.as_slices();
        out.extend_from_slice(a);
        out.extend_from_slice(b);
        out
    }
}

fn find_aligned_gain(hist: &[f32], other: &[f32]) -> Option<(usize, f32)> {
    let n = other.len();
    let max_lag_floats = hist.len().saturating_sub(n);
    let max_lag_frames = max_lag_floats / 2;

    let other_energy: f64 = other.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
    if other_energy < 1e-6 {
        return None;
    }

    let mut best_frame = 0usize;
    let mut best_corr = 0.0_f64;
    let mut best_alpha = 0.0_f64;

    // Coarse search (step 4 frames) from newest tail backward up to 120ms.
    let search_frames = max_lag_frames.min(5_760);
    let base_frame = max_lag_frames - search_frames;
    for f_off in (0..=search_frames).step_by(4) {
        let start = (base_frame + f_off) * 2;
        evaluate_offset(hist, other, other_energy, start, &mut best_corr, &mut best_alpha, &mut best_frame, base_frame + f_off);
    }

    // Fine refinement ±4 frames around coarse peak.
    let coarse_center = best_frame;
    let refine_lo = coarse_center.saturating_sub(4);
    let refine_hi = (coarse_center + 4).min(max_lag_frames);
    for frame_idx in refine_lo..=refine_hi {
        let start = frame_idx * 2;
        evaluate_offset(hist, other, other_energy, start, &mut best_corr, &mut best_alpha, &mut best_frame, frame_idx);
    }

    if best_corr > 0.25 && (0.35..=1.25).contains(&best_alpha) {
        Some((best_frame * 2, best_alpha.clamp(0.4, 1.1) as f32))
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn evaluate_offset(
    hist: &[f32],
    other: &[f32],
    other_energy: f64,
    start: usize,
    best_corr: &mut f64,
    best_alpha: &mut f64,
    best_frame: &mut usize,
    frame_idx: usize,
) {
    let cand = &hist[start..start + other.len()];
    let mut dot = 0.0_f64;
    let mut d_energy = 0.0_f64;
    for i in (0..other.len()).step_by(2) {
        let o = f64::from(other[i]) + f64::from(other[i + 1]);
        let d = f64::from(cand[i]) + f64::from(cand[i + 1]);
        dot += o * d;
        d_energy += d * d;
    }
    if d_energy < 1e-6 || dot <= 0.0 {
        return;
    }
    let mono_other_energy = other_energy * 2.0;
    let corr = dot / (mono_other_energy.sqrt() * d_energy.sqrt()).max(1e-9);
    if corr > *best_corr {
        *best_corr = corr;
        *best_alpha = dot / d_energy;
        *best_frame = frame_idx;
    }
}

fn apply_verified_subtraction(other: &mut [f32], discord: &[f32], alpha: f32) {
    let before_e: f64 = other.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
    let mut after_e = 0.0_f64;
    for i in 0..other.len() {
        let r = f64::from(other[i] - alpha * discord[i]);
        after_e += r * r;
    }
    if after_e < before_e * 0.96 {
        for i in 0..other.len() {
            other[i] = (other[i] - alpha * discord[i]).clamp(-1.0, 1.0);
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use std::ffi::c_void;
    use std::mem::ManuallyDrop;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use replayo_core::wav::{SAMPLE_RATE, resample_stereo_linear};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, RPC_E_CHANGED_MODE, WAIT_OBJECT_0};
    use windows::Win32::Media::Audio::{
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
        AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
        ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
        IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
        IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
        PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        WAVEFORMATEX, eConsole, eRender,
    };
    use windows::Win32::System::Com::StructuredStorage::{
        PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
    };
    use windows::Win32::System::Com::{
        BLOB, CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize,
    };
    use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
    use windows::Win32::System::Variant::VT_BLOB;
    use windows::core::{HRESULT, IUnknown, Interface, implement};

    use super::{AudioCaptureTarget, AudioRuntimeContext, DiscordEchoCanceller};

    #[derive(Clone, Copy)]
    enum StemMode {
        IncludePid { stem_idx: usize, pid: u32 },
        OtherExclude { exclude_pid: Option<u32>, subtract_discord: bool },
        DefaultEndpointLoopback { stem_idx: usize },
    }

    pub fn spawn_wasapi_stems(
        target: &AudioCaptureTarget,
        stop: &Arc<AtomicBool>,
        threads: &mut Vec<JoinHandle<()>>,
    ) {
        let canceller = Arc::new(Mutex::new(DiscordEchoCanceller::new()));
        let discord_active = target.capture_discord && target.discord_pid.is_some();

        if target.capture_game && let Some(pid) = target.game_pid {
            spawn_stem_thread(
                "replayo-audio-game",
                StemMode::IncludePid { stem_idx: 0, pid },
                stop,
                &target.runtime,
                &canceller,
                threads,
            );
        } else {
            target.runtime.meters.clear_peak(0);
        }

        if target.capture_discord && let Some(pid) = target.discord_pid {
            spawn_stem_thread(
                "replayo-audio-discord",
                StemMode::IncludePid { stem_idx: 1, pid },
                stop,
                &target.runtime,
                &canceller,
                threads,
            );
        } else {
            target.runtime.meters.clear_peak(1);
        }

        if target.capture_other {
            let mode = match (target.game_pid, target.discord_pid) {
                (Some(gpid), _) if target.capture_game => StemMode::OtherExclude {
                    exclude_pid: Some(gpid),
                    subtract_discord: target.exclude_discord_from_other && discord_active,
                },
                (None, Some(dpid)) if target.exclude_discord_from_other => StemMode::OtherExclude {
                    exclude_pid: Some(dpid),
                    subtract_discord: false,
                },
                _ => StemMode::DefaultEndpointLoopback { stem_idx: 2 },
            };
            spawn_stem_thread(
                "replayo-audio-other",
                mode,
                stop,
                &target.runtime,
                &canceller,
                threads,
            );
        } else if target.capture_game && target.game_pid.is_none() {
            // Even when no game is focused yet, keep system output warm if Other is off? No, respect toggle.
            target.runtime.meters.clear_peak(2);
        }
    }

    fn spawn_stem_thread(
        name: &str,
        mode: StemMode,
        stop: &Arc<AtomicBool>,
        runtime: &AudioRuntimeContext,
        canceller: &Arc<Mutex<DiscordEchoCanceller>>,
        threads: &mut Vec<JoinHandle<()>>,
    ) {
        let stop_flag = Arc::clone(stop);
        let rt = runtime.clone();
        let ec = Arc::clone(canceller);
        if let Ok(handle) = thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || run_wasapi_stem(mode, stop_flag, rt, ec))
        {
            threads.push(handle);
        }
    }

    struct WinEvent(HANDLE);

    // SAFETY: Win32 event handles can safely be signaled and waited on across threads.
    unsafe impl Send for WinEvent {}
    // SAFETY: Win32 event handles are thread-safe kernel objects.
    unsafe impl Sync for WinEvent {}

    impl Drop for WinEvent {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` is an owned Win32 event handle from `CreateEventW`.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    #[implement(IActivateAudioInterfaceCompletionHandler)]
    struct ActivationHandler {
        event: Arc<WinEvent>,
    }

    impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationHandler_Impl {
        fn ActivateCompleted(
            &self,
            _activateoperation: windows::core::Ref<'_, IActivateAudioInterfaceAsyncOperation>,
        ) -> windows::core::Result<()> {
            // SAFETY: `self.event.0` is owned by `Arc<WinEvent>` and remains valid for the
            // entire lifetime of this COM callback object.
            unsafe { SetEvent(self.event.0) }
        }
    }

    struct ComScope(bool);

    impl ComScope {
        fn enter() -> Self {
            // SAFETY: Initializing COM MTA for the dedicated capture worker thread.
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let should_uninit = hr.is_ok() && hr != HRESULT(RPC_E_CHANGED_MODE.0);
            Self(should_uninit)
        }
    }

    impl Drop for ComScope {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: Paired with successful `CoInitializeEx` on this same thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    fn stereo_float_format() -> WAVEFORMATEX {
        const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
        WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
            nChannels: 2,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        }
    }

    fn activate_process_loopback(pid: u32, include: bool) -> Result<IAudioClient, String> {
        let mode = if include {
            PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
        } else {
            PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
        };
        let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: mode,
                },
            },
        };
        // CRITICAL: Wrap `PROPVARIANT` in `ManuallyDrop` so `PROPVARIANT::drop` does NOT invoke
        // `PropVariantClear` -> `CoTaskMemFree` on the stack pointer `&mut params` (which causes
        // immediate STATUS_HEAP_CORRUPTION 0xC0000374 on Windows!).
        let propvar = ManuallyDrop::new(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_BLOB,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 {
                        blob: BLOB {
                            cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                            pBlobData: (&mut params as *mut AUDIOCLIENT_ACTIVATION_PARAMS).cast(),
                        },
                    },
                }),
            },
        });

        // SAFETY: Creating a Win32 manual-reset event object with default security attributes.
        let raw_event = unsafe { CreateEventW(None, true, false, None) }
            .map_err(|e| format!("CreateEventW: {e}"))?;
        let event = Arc::new(WinEvent(raw_event));
        let handler: IActivateAudioInterfaceCompletionHandler = ActivationHandler {
            event: Arc::clone(&event),
        }
        .into();

        // SAFETY: `VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK` and `propvar` point to live stack memory
        // for the synchronous wait below until activation completes. `propvar` is `ManuallyDrop`
        // so `PropVariantClear` will never attempt to `CoTaskMemFree` `&mut params`.
        let op = unsafe {
            ActivateAudioInterfaceAsync(
                VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                &IAudioClient::IID,
                Some(&*propvar),
                &handler,
            )
        }
        .map_err(|e| format!("ActivateAudioInterfaceAsync: {e}"))?;

        // SAFETY: `event.0` is kept alive by `Arc<WinEvent>` until both caller and handler drop.
        let wait_res = unsafe { WaitForSingleObject(event.0, 5_000) };
        if wait_res != WAIT_OBJECT_0 {
            return Err("WASAPI process loopback activation timed out".to_owned());
        }

        let mut hr = HRESULT(0);
        let mut unk: Option<IUnknown> = None;
        // SAFETY: `op` is completed; output pointers point to valid initialized locals.
        unsafe { op.GetActivateResult(&mut hr, &mut unk) }
            .map_err(|e| format!("GetActivateResult: {e}"))?;
        hr.ok().map_err(|e| format!("Process loopback unsupported: {e}"))?;
        let unk = unk.ok_or_else(|| "Process loopback returned null interface".to_owned())?;
        unk.cast::<IAudioClient>()
            .map_err(|e| format!("Cast IAudioClient: {e}"))
    }

    fn activate_default_render_loopback() -> Result<(IAudioClient, u32, u16, u16), String> {
        // SAFETY: COM is initialized via `ComScope` on this thread; `MMDeviceEnumerator` is standard.
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
                .map_err(|e| format!("MMDeviceEnumerator: {e}"))?;
        // SAFETY: Standard Win32 call retrieving default render endpoint.
        let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
            .map_err(|e| format!("GetDefaultAudioEndpoint: {e}"))?;
        // SAFETY: Activating `IAudioClient` on valid `IMMDevice`.
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
            .map_err(|e| format!("IMMDevice::Activate: {e}"))?;
        // SAFETY: `GetMixFormat` allocates a `WAVEFORMATEX` block freed via `CoTaskMemFree`.
        let pwfx = unsafe { client.GetMixFormat() }.map_err(|e| format!("GetMixFormat: {e}"))?;
        if pwfx.is_null() {
            return Err("GetMixFormat returned null format".to_owned());
        }
        // SAFETY: Verified non-null `pwfx` returned by successful `GetMixFormat`.
        let fmt = unsafe { *pwfx };
        let wanted = WAVEFORMATEX {
            wFormatTag: 3, // IEEE float
            nChannels: 2,
            nSamplesPerSec: fmt.nSamplesPerSec.max(8_000),
            nAvgBytesPerSec: fmt.nSamplesPerSec.max(8_000) * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        // SAFETY: Valid initialized `WAVEFORMATEX` for shared loopback mode.
        let init_wanted =
            unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 200_000, 0, &wanted, None) };
        if init_wanted.is_ok() {
            // SAFETY: Free COM-allocated format struct from `GetMixFormat`.
            unsafe { CoTaskMemFree(Some(pwfx as *const c_void)) };
            return Ok((client, wanted.nSamplesPerSec, wanted.nChannels, wanted.wBitsPerSample));
        }

        // Some audio drivers reject AUTOCONVERTPCM on loopback; fall back to native 32-bit float mix format.
        let is_float32 = fmt.wBitsPerSample == 32 && fmt.nChannels > 0;
        let native_res = if is_float32 {
            // SAFETY: `pwfx` is the device's own mix format returned by `GetMixFormat`.
            unsafe {
                client.Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_LOOPBACK,
                    200_000,
                    0,
                    pwfx,
                    None,
                )
            }
        } else {
            init_wanted
        };
        // SAFETY: Free COM-allocated format struct from `GetMixFormat`.
        unsafe { CoTaskMemFree(Some(pwfx as *const c_void)) };
        native_res.map_err(|e| format!("IAudioClient::Initialize fallback loopback: {e}"))?;
        Ok((client, fmt.nSamplesPerSec.max(8_000), fmt.nChannels, fmt.wBitsPerSample))
    }

    fn open_stem_client(mode: StemMode) -> Result<(IAudioClient, u32, usize, bool), String> {
        match mode {
            StemMode::IncludePid { pid, .. } => {
                let client = activate_process_loopback(pid, true)?;
                let fmt = stereo_float_format();
                // SAFETY: Valid stack `WAVEFORMATEX` passed to `IAudioClient::Initialize`.
                unsafe {
                    client.Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        AUDCLNT_STREAMFLAGS_LOOPBACK,
                        200_000,
                        0,
                        &fmt,
                        None,
                    )
                }
                .map_err(|e| format!("Initialize process loopback: {e}"))?;
                Ok((client, fmt.nSamplesPerSec, 2, false))
            }
            StemMode::OtherExclude { exclude_pid: Some(pid), .. } => {
                match activate_process_loopback(pid, false) {
                    Ok(client) => {
                        let fmt = stereo_float_format();
                        // SAFETY: Valid stack `WAVEFORMATEX` passed to `IAudioClient::Initialize`.
                        if let Err(err) = unsafe {
                            client.Initialize(
                                AUDCLNT_SHAREMODE_SHARED,
                                AUDCLNT_STREAMFLAGS_LOOPBACK,
                                200_000,
                                0,
                                &fmt,
                                None,
                            )
                        } {
                            log::warn!("Exclude process loopback init failed ({err}); falling back to device loopback");
                            let (fb, rate, ch, _) = activate_default_render_loopback()?;
                            return Ok((fb, rate, ch as usize, true));
                        }
                        Ok((client, fmt.nSamplesPerSec, 2, false))
                    }
                    Err(err) => {
                        log::warn!("Exclude loopback unavailable ({err}); falling back to device loopback");
                        let (fb, rate, ch, _) = activate_default_render_loopback()?;
                        Ok((fb, rate, ch as usize, true))
                    }
                }
            }
            StemMode::OtherExclude { exclude_pid: None, .. }
            | StemMode::DefaultEndpointLoopback { .. } => {
                let (fb, rate, ch, _) = activate_default_render_loopback()?;
                Ok((fb, rate, ch as usize, false))
            }
        }
    }

    fn run_wasapi_stem(
        mode: StemMode,
        stop: Arc<AtomicBool>,
        runtime: AudioRuntimeContext,
        canceller: Arc<Mutex<DiscordEchoCanceller>>,
    ) {
        let stem_idx = match mode {
            StemMode::IncludePid { stem_idx, .. } => stem_idx,
            StemMode::OtherExclude { .. } => 2,
            StemMode::DefaultEndpointLoopback { stem_idx } => stem_idx,
        };
        let meters = Arc::clone(&runtime.meters);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            run_wasapi_stem_inner(mode, stem_idx, stop, runtime, canceller);
        }));
        meters.clear_peak(stem_idx);
    }

    fn run_wasapi_stem_inner(
        mode: StemMode,
        stem_idx: usize,
        stop: Arc<AtomicBool>,
        runtime: AudioRuntimeContext,
        canceller: Arc<Mutex<DiscordEchoCanceller>>,
    ) {
        let _com = ComScope::enter();
        let subtract_discord = matches!(
            mode,
            StemMode::OtherExclude { subtract_discord: true, .. }
        );

        let Ok((client, src_rate, channels, is_fallback_device)) = open_stem_client(mode) else {
            return;
        };
        if channels == 0 {
            return;
        }
        // SAFETY: Valid initialized `IAudioClient`.
        let Ok(capture) = (unsafe { client.GetService::<IAudioCaptureClient>() }) else {
            return;
        };
        // SAFETY: Starting valid initialized capture client.
        if unsafe { client.Start() }.is_err() {
            return;
        }

        let _ = is_fallback_device;
        pump_capture_loop(
            &capture,
            stem_idx,
            src_rate,
            channels,
            subtract_discord,
            &stop,
            &runtime,
            &canceller,
        );

        // SAFETY: Stopping started audio client on exit.
        unsafe {
            let _ = client.Stop();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn pump_capture_loop(
        capture: &IAudioCaptureClient,
        stem_idx: usize,
        src_rate: u32,
        channels: usize,
        subtract_discord: bool,
        stop: &AtomicBool,
        runtime: &AudioRuntimeContext,
        canceller: &Mutex<DiscordEchoCanceller>,
    ) {
        while !stop.load(Ordering::Relaxed) {
            let mut got_packet = false;
            loop {
                // SAFETY: Polling packet size on valid `IAudioCaptureClient`.
                let Ok(packet_frames) = (unsafe { capture.GetNextPacketSize() }) else {
                    return;
                };
                if packet_frames == 0 {
                    break;
                }
                got_packet = true;
                let mut data_ptr: *mut u8 = ptr::null_mut();
                let mut num_frames = 0u32;
                let mut flags = 0u32;
                // SAFETY: Output pointers are valid; `data_ptr` lives until `ReleaseBuffer`.
                if unsafe { capture.GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None) }.is_err() {
                    return;
                }
                let frames = num_frames as usize;
                let mut stereo = if frames == 0 {
                    Vec::new()
                } else if (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null() {
                    let silent = vec![0.0_f32; frames * 2];
                    if src_rate != SAMPLE_RATE {
                        resample_stereo_linear(&silent, src_rate, SAMPLE_RATE)
                    } else {
                        silent
                    }
                } else {
                    let mut st = Vec::with_capacity(frames * 2);
                    let f32_ptr = data_ptr as *const f32;
                    for f in 0..frames {
                        let base = f * channels;
                        // SAFETY: `GetBuffer` guarantees `frames * channels` `f32` samples at
                        // `data_ptr` while locked; `read_unaligned` handles arbitrary alignment.
                        let l = unsafe { ptr::read_unaligned(f32_ptr.add(base)) };
                        let r = if channels >= 2 {
                            // SAFETY: `channels >= 2` guarantees `base + 1` is in-bounds.
                            unsafe { ptr::read_unaligned(f32_ptr.add(base + 1)) }
                        } else {
                            l
                        };
                        st.push(if l.is_finite() { l } else { 0.0 });
                        st.push(if r.is_finite() { r } else { 0.0 });
                    }
                    if src_rate != SAMPLE_RATE {
                        resample_stereo_linear(&st, src_rate, SAMPLE_RATE)
                    } else {
                        st
                    }
                };
                // SAFETY: Must match successful `GetBuffer` call with exact frame count read.
                let _ = unsafe { capture.ReleaseBuffer(num_frames) };

                if stem_idx == 1 {
                    if let Ok(mut ec) = canceller.lock() {
                        ec.push_discord(&stereo);
                    }
                } else if stem_idx == 2 && subtract_discord && let Ok(ec) = canceller.lock() {
                    ec.subtract_from_other(&mut stereo);
                }

                if !stereo.is_empty() {
                    runtime.meters.set_peak(stem_idx, &stereo);
                    (runtime.sample_sink)(stem_idx, &stereo);
                }
            }

            if !got_packet {
                thread::sleep(Duration::from_millis(8));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::DiscordEchoCanceller;

    #[test]
    fn discord_echo_canceller_removes_aligned_discord_bleed() {
        let mut ec = DiscordEchoCanceller::new();
        let n = 480usize;
        let mut discord_pkt = Vec::with_capacity(n * 2);
        let mut other_mix = Vec::with_capacity(n * 2);
        let mut clean_music = Vec::with_capacity(n * 2);

        for i in 0..n {
            let d = (i as f32 * 0.13).sin() * 0.4;
            let m = (i as f32 * 0.047).sin() * 0.25;
            discord_pkt.push(d);
            discord_pkt.push(d * 0.9);
            clean_music.push(m);
            clean_music.push(m * 0.8);
            other_mix.push(m + d);
            other_mix.push(m * 0.8 + d * 0.9);
        }

        // Push extra padding + Discord packet with slight delay offset.
        ec.push_discord(&discord_pkt);
        ec.push_discord(&vec![0.0_f32; 40]);

        ec.subtract_from_other(&mut other_mix);

        let err: f32 = other_mix
            .iter()
            .zip(clean_music.iter())
            .map(|(a, b)| (a - b).abs())
            .sum::<f32>()
            / (other_mix.len() as f32);
        assert!(err < 0.03, "expected clean residual music, avg err={err}");
    }
}
