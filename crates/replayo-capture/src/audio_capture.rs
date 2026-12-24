//! Cross-platform audio device enumeration, microphone capture, and Windows WASAPI
//! process-isolated multi-track audio capture (Game / Discord / Other / Microphone).

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use replayo_core::wav::SAMPLE_RATE;

use crate::audio_timeline::{AudioChunk, StemClock, StreamResampler, clock_frames};
use crate::stats::Repeating;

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

/// Callback receiving captured sound for stem index `0..=3`. It is called on the threads that empty
/// the audio devices, so it must return at once: sound arriving meanwhile can be lost.
pub type AudioSampleSink = Arc<dyn Fn(AudioChunk) + Send + Sync>;

/// Static runtime routing handles shared with the audio worker threads.
#[derive(Clone)]
pub struct AudioRuntimeContext {
    /// Start of the capture clock that sound and video are placed on.
    pub clock_start: Instant,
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
            names.push(device_name(&dev));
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
            names.push(device_name(&dev));
        }
        names
    }))
    .unwrap_or_default()
}

/// Logs the sound devices, and which of them Windows uses when nothing else is chosen.
pub fn log_audio_devices() {
    let default = std::panic::catch_unwind(|| {
        let host = cpal::default_host();
        let describe = |device: Option<cpal::Device>, format: fn(&cpal::Device) -> Option<cpal::SupportedStreamConfig>| {
            device.map_or_else(
                || "none".to_owned(),
                |d| match format(&d) {
                    Some(f) => format!("{} ({})", device_name(&d), describe_format(&f)),
                    None => format!("{} (format unknown)", device_name(&d)),
                },
            )
        };
        (
            describe(host.default_output_device(), |d| d.default_output_config().ok()),
            describe(host.default_input_device(), |d| d.default_input_config().ok()),
        )
    });
    match default {
        Ok((output, input)) => {
            log::info!("Default sound output: {output}");
            log::info!("Default microphone: {input}");
        }
        Err(_) => log::error!("The sound devices could not be asked"),
    }
    log::info!("Sound outputs: {}", list_output_devices().join("; "));
}

fn device_name(device: &cpal::Device) -> String {
    device.description().map_or_else(|_| device.to_string(), |d| d.name().to_owned())
}

fn describe_format(format: &cpal::SupportedStreamConfig) -> String {
    format!("{} Hz, {} channels, {:?}", format.sample_rate(), format.channels(), format.sample_format())
}

fn select_input_device(preferred: Option<&str>) -> Option<cpal::Device> {
    let host = cpal::default_host();
    if let Some(wanted) = preferred.filter(|s| !s.trim().is_empty())
        && let Ok(devices) = host.input_devices()
    {
        for dev in devices {
            if device_name(&dev).eq_ignore_ascii_case(wanted) {
                return Some(dev);
            }
        }
        log::warn!("The chosen microphone {wanted} is not there; using the default one");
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

/// Turns the microphone's packets into the microphone stem.
struct MicStem {
    channels: usize,
    resampler: StreamResampler,
    clock: StemClock,
    runtime: AudioRuntimeContext,
}

impl MicStem {
    fn push(&mut self, raw: impl ExactSizeIterator<Item = f32>) {
        let now = clock_frames(self.runtime.clock_start);
        let muted = self.runtime.mic_muted.load(Ordering::Relaxed);
        let channels = self.channels.max(1);
        let mut stereo = Vec::with_capacity(raw.len() / channels * 2);
        for (i, s) in raw.enumerate() {
            let s = if muted || !s.is_finite() { 0.0 } else { s };
            match i % channels {
                0 if channels == 1 => stereo.extend([s, s]),
                0 => stereo.push(s),
                1 => stereo.push(s),
                _ => {}
            }
        }
        let stereo = self.resampler.process(stereo);
        if stereo.is_empty() {
            return;
        }
        if muted {
            self.runtime.meters.clear_peak(3);
        } else {
            self.runtime.meters.set_peak(3, &stereo);
        }
        (self.runtime.sample_sink)(self.clock.place(3, now, stereo));
    }
}

fn run_mic_capture(
    stop: Arc<AtomicBool>,
    preferred: Option<String>,
    runtime: AudioRuntimeContext,
) {
    let meters = Arc::clone(&runtime.meters);
    let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        run_mic_capture_inner(stop, preferred, runtime);
    }));
    if ended.is_err() {
        log::error!("The microphone thread crashed; the microphone is not recorded");
    }
    meters.clear_peak(3);
}

fn run_mic_capture_inner(
    stop: Arc<AtomicBool>,
    preferred: Option<String>,
    runtime: AudioRuntimeContext,
) {
    let Some(device) = select_input_device(preferred.as_deref()) else {
        log::warn!("There is no microphone, so its track stays silent");
        runtime.meters.clear_peak(3);
        return;
    };
    let name = device_name(&device);
    let Some(supported) = pick_input_config(&device) else {
        log::warn!("The microphone {name} has no usable format, so its track stays silent");
        runtime.meters.clear_peak(3);
        return;
    };

    log::info!("Opening the microphone {name}: {}", describe_format(&supported));
    let format = supported.sample_format();
    let cfg: cpal::StreamConfig = supported.into();
    let channels = cfg.channels as usize;
    let src_rate = cfg.sample_rate;
    let mut trouble = Repeating::default();
    let err_fn = move |err: cpal::Error| {
        if let Some(err) = trouble.problem(&err.to_string()) {
            log::warn!("Microphone problem: {err}");
        }
    };
    let stem = Arc::new(Mutex::new(MicStem {
        channels,
        resampler: StreamResampler::new(src_rate, SAMPLE_RATE),
        clock: StemClock::default(),
        runtime: runtime.clone(),
    }));
    let lock = |stem: &Mutex<MicStem>, raw: &mut dyn FnMut(&mut MicStem)| {
        raw(&mut stem.lock().unwrap_or_else(PoisonError::into_inner));
    };

    let stream = match format {
        cpal::SampleFormat::F32 => {
            device.build_input_stream(
                cfg,
                move |data: &[f32], _| lock(&stem, &mut |s| s.push(data.iter().copied())),
                err_fn,
                None,
            )
        }
        cpal::SampleFormat::I16 => {
            device.build_input_stream(
                cfg,
                move |data: &[i16], _| {
                    lock(&stem, &mut |s| s.push(data.iter().map(|&x| f32::from(x) / 32_768.0)));
                },
                err_fn,
                None,
            )
        }
        _ => {
            device.build_input_stream(
                cfg,
                move |data: &[u16], _| {
                    lock(&stem, &mut |s| {
                        s.push(data.iter().map(|&x| (f32::from(x) - 32_768.0) / 32_768.0));
                    });
                },
                err_fn,
                None,
            )
        }
    };

    let started = stream
        .map_err(|e| e.to_string())
        .and_then(|s| s.play().map(|()| s).map_err(|e| e.to_string()));
    let stream = match started {
        Ok(stream) => stream,
        Err(err) => {
            log::error!("The microphone {name} could not be opened: {err}");
            runtime.meters.clear_peak(3);
            return;
        }
    };
    log::info!("The microphone is recorded");

    while !stop.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(25));
    }
    runtime.meters.clear_peak(3);
    drop(stream);
    log::info!("The microphone is closed");
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use std::ffi::c_void;
    use std::mem::ManuallyDrop;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    use replayo_core::wav::SAMPLE_RATE;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, RPC_E_CHANGED_MODE, WAIT_OBJECT_0};
    use windows::Win32::Media::Audio::{
        AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT,
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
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

    use super::{AudioCaptureTarget, AudioRuntimeContext};
    use crate::audio_timeline::{StemClock, StreamResampler, clock_frames};
    use crate::stats::{Repeating, STEMS, stats};
    use crate::thread_priority;

    /// How much sound Windows keeps for a capture thread that a busy game holds up: one second, in
    /// 100 ns units. Whatever does not fit is lost, which is heard as a click or a skip.
    const DEVICE_BUFFER: i64 = 10_000_000;

    #[derive(Clone, Copy, Debug)]
    enum StemMode {
        IncludePid { stem_idx: usize, pid: u32 },
        OtherExclude { exclude_pid: Option<u32> },
        DefaultEndpointLoopback { stem_idx: usize },
    }

    pub fn spawn_wasapi_stems(
        target: &AudioCaptureTarget,
        stop: &Arc<AtomicBool>,
        threads: &mut Vec<JoinHandle<()>>,
    ) {
        if target.capture_game && let Some(pid) = target.game_pid {
            spawn_stem_thread(
                "replayo-audio-game",
                StemMode::IncludePid { stem_idx: 0, pid },
                stop,
                &target.runtime,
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
                threads,
            );
        } else {
            target.runtime.meters.clear_peak(1);
        }

        if target.capture_other {
            let mode = match (target.game_pid, target.discord_pid) {
                (Some(gpid), _) if target.capture_game => StemMode::OtherExclude {
                    exclude_pid: Some(gpid),
                },
                (_, Some(dpid)) if target.capture_discord => StemMode::OtherExclude {
                    exclude_pid: Some(dpid),
                },
                _ => StemMode::DefaultEndpointLoopback { stem_idx: 2 },
            };
            spawn_stem_thread(
                "replayo-audio-other",
                mode,
                stop,
                &target.runtime,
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
        threads: &mut Vec<JoinHandle<()>>,
    ) {
        let stop_flag = Arc::clone(stop);
        let rt = runtime.clone();
        match thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || run_wasapi_stem(mode, stop_flag, rt))
        {
            Ok(handle) => threads.push(handle),
            Err(err) => log::error!("Sound capture {name} not started: {err}"),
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
            unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, DEVICE_BUFFER, 0, &wanted, None) };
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
                    DEVICE_BUFFER,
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

    fn open_stem_client(mode: StemMode) -> Result<(IAudioClient, u32, usize), String> {
        match mode {
            StemMode::IncludePid { pid, .. } => {
                let client = activate_process_loopback(pid, true)?;
                let fmt = stereo_float_format();
                // SAFETY: Valid stack `WAVEFORMATEX` passed to `IAudioClient::Initialize`.
                unsafe {
                    client.Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        AUDCLNT_STREAMFLAGS_LOOPBACK,
                        DEVICE_BUFFER,
                        0,
                        &fmt,
                        None,
                    )
                }
                .map_err(|e| format!("Initialize process loopback: {e}"))?;
                Ok((client, fmt.nSamplesPerSec, 2))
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
                                DEVICE_BUFFER,
                                0,
                                &fmt,
                                None,
                            )
                        } {
                            log::warn!("Exclude process loopback init failed ({err}); falling back to device loopback");
                            let (fb, rate, ch, _) = activate_default_render_loopback()?;
                            return Ok((fb, rate, ch as usize));
                        }
                        Ok((client, fmt.nSamplesPerSec, 2))
                    }
                    Err(err) => {
                        log::warn!("Exclude loopback unavailable ({err}); falling back to device loopback");
                        let (fb, rate, ch, _) = activate_default_render_loopback()?;
                        Ok((fb, rate, ch as usize))
                    }
                }
            }
            StemMode::OtherExclude { exclude_pid: None, .. }
            | StemMode::DefaultEndpointLoopback { .. } => {
                let (fb, rate, ch, _) = activate_default_render_loopback()?;
                Ok((fb, rate, ch as usize))
            }
        }
    }

    fn run_wasapi_stem(mode: StemMode, stop: Arc<AtomicBool>, runtime: AudioRuntimeContext) {
        let stem_idx = match mode {
            StemMode::IncludePid { stem_idx, .. } => stem_idx,
            StemMode::OtherExclude { .. } => 2,
            StemMode::DefaultEndpointLoopback { stem_idx } => stem_idx,
        };
        let meters = Arc::clone(&runtime.meters);
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _com = ComScope::enter();
            let _priority = thread_priority::audio();
            let mut clock = StemClock::default();
            let mut trouble = Repeating::default();
            // The device goes away when headphones are unplugged or the default device changes.
            while !stop.load(Ordering::Relaxed) {
                if !trouble.is_open() {
                    log::debug!("Opening sound track \"{}\": {mode:?}", STEMS[stem_idx]);
                }
                if let Err(err) = capture_stem(mode, stem_idx, &stop, &runtime, &mut clock) {
                    // Without a sound device this repeats every second.
                    if let Some(err) = trouble.problem(&err) {
                        log::warn!("Sound track \"{}\" stopped: {err}", STEMS[stem_idx]);
                    }
                }
                runtime.meters.clear_peak(stem_idx);
                for _ in 0..20 {
                    if !stop.load(Ordering::Relaxed) {
                        thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        }));
        if ended.is_err() {
            log::error!("Sound track \"{}\" crashed", STEMS[stem_idx]);
        }
        meters.clear_peak(stem_idx);
    }

    /// Captures until asked to stop, or until the device fails.
    fn capture_stem(
        mode: StemMode,
        stem_idx: usize,
        stop: &AtomicBool,
        runtime: &AudioRuntimeContext,
        clock: &mut StemClock,
    ) -> Result<(), String> {
        let started = Instant::now();
        let (client, src_rate, channels) = open_stem_client(mode)?;
        if channels == 0 {
            return Err("the device has no channels".to_owned());
        }
        // SAFETY: Valid initialized `IAudioClient`.
        let capture = unsafe { client.GetService::<IAudioCaptureClient>() }
            .map_err(|e| format!("IAudioCaptureClient: {e}"))?;
        // SAFETY: Starting valid initialized capture client.
        unsafe { client.Start() }.map_err(|e| format!("Start: {e}"))?;

        log::info!(
            "Sound track \"{}\" is open: {src_rate} Hz, {channels} channels, after {} ms, {mode:?}",
            STEMS[stem_idx],
            started.elapsed().as_millis()
        );

        let mut resampler = StreamResampler::new(src_rate, SAMPLE_RATE);
        let mut result = Ok(());
        let mut begun = false;
        while !stop.load(Ordering::Relaxed) {
            let mut batch = Vec::new();
            let drained = drain_packets(&capture, channels, &mut batch);
            // The first sound always counts as following a gap.
            if begun && drained == Ok(true) {
                stats().sound_lost(stem_idx);
            }
            begun |= !batch.is_empty();
            result = drained.map(|_| ());
            let now = clock_frames(runtime.clock_start);
            let stereo = resampler.process(batch);
            if !stereo.is_empty() {
                runtime.meters.set_peak(stem_idx, &stereo);
                (runtime.sample_sink)(clock.place(stem_idx, now, stereo));
            }
            if result.is_err() {
                break;
            }
            thread::sleep(Duration::from_millis(8));
        }

        // SAFETY: Stopping started audio client on exit.
        unsafe {
            let _ = client.Stop();
        }
        log::debug!("Sound track \"{}\" is closed", STEMS[stem_idx]);
        result
    }

    /// Appends everything the device holds to `out` as interleaved stereo. Returns whether Windows
    /// had to throw sound away before it.
    fn drain_packets(
        capture: &IAudioCaptureClient,
        channels: usize,
        out: &mut Vec<f32>,
    ) -> Result<bool, String> {
        let mut lost = false;
        loop {
            // SAFETY: Polling packet size on valid `IAudioCaptureClient`.
            let waiting = unsafe { capture.GetNextPacketSize() }
                .map_err(|e| format!("GetNextPacketSize: {e}"))?;
            if waiting == 0 {
                return Ok(lost);
            }
            let mut data_ptr: *mut u8 = ptr::null_mut();
            let mut num_frames = 0u32;
            let mut flags = 0u32;
            // SAFETY: Output pointers are valid; `data_ptr` lives until `ReleaseBuffer`.
            unsafe { capture.GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None) }
                .map_err(|e| format!("GetBuffer: {e}"))?;
            lost |= flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0;
            let frames = num_frames as usize;
            if (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null() {
                out.resize(out.len() + frames * 2, 0.0);
            } else {
                let f32_ptr = data_ptr as *const f32;
                let right = usize::from(channels >= 2);
                for base in (0..frames).map(|f| f * channels) {
                    // SAFETY: `GetBuffer` guarantees `frames * channels` `f32` samples at `data_ptr`
                    // while locked, `right` is 0 for one channel, and `read_unaligned` handles
                    // arbitrary alignment.
                    let (l, r) = unsafe {
                        (
                            ptr::read_unaligned(f32_ptr.add(base)),
                            ptr::read_unaligned(f32_ptr.add(base + right)),
                        )
                    };
                    out.push(if l.is_finite() { l } else { 0.0 });
                    out.push(if r.is_finite() { r } else { 0.0 });
                }
            }
            // SAFETY: Must match successful `GetBuffer` call with exact frame count read.
            let _ = unsafe { capture.ReleaseBuffer(num_frames) };
        }
    }
}
