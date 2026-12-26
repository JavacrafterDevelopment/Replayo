//! Screen capture (Windows DXGI Desktop Duplication + GDI BitBlt fallback), fast fixed-point
//! BGRA -> YUV420 scaling, thumbnail downscaling, and H.264 video encoding (Windows Media
//! Foundation MFT with pure-Rust `craft_video` fallback).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use craft_video::h264::{Encoder, EncoderConfig, PacketFormat, Preset, Profile, RateControl, YuvFrame};
use replayo_core::filmstrip::fit_dims;
use replayo_core::mp4_mux::{EncodedVideoPacket, annexb_to_avcc};

use crate::video_pipeline::VideoFormat;

/// Opens a hardware encoder for `(width, height, fps, bitrate_kbps)`.
pub type HardwareEncoderFactory = fn(u32, u32, u32, u32) -> Result<Box<dyn VideoEncoder>, String>;

static HARDWARE_ENCODER: OnceLock<HardwareEncoderFactory> = OnceLock::new();
static HARDWARE_ENCODER_FAILED: AtomicBool = AtomicBool::new(false);
/// Until when capture waits for the hardware encoder instead of starting with the processor's.
static HARDWARE_ENCODER_EXPECTED: Mutex<Option<Instant>> = Mutex::new(None);
/// A trial of the hardware encoder that takes longer than this is not worth waiting for.
const PATIENCE: Duration = Duration::from_secs(4);

/// Lets capture use the graphics card's encoder from now on. Without one, or once it has failed,
/// the processor encodes, which competes with the game for time.
pub fn offer_hardware_encoder(open: HardwareEncoderFactory) {
    let _ = HARDWARE_ENCODER.set(open);
    expect_hardware_encoder(false);
}

/// Whether [`offer_hardware_encoder`] is likely to be called within seconds. Capture does not start
/// until then: the processor's encoder would take far more memory for a moment, and the replay
/// buffer starts anew with the next encoder anyway.
pub fn expect_hardware_encoder(expected: bool) {
    *HARDWARE_ENCODER_EXPECTED.lock().unwrap_or_else(PoisonError::into_inner) =
        expected.then(|| Instant::now() + PATIENCE);
}

pub(crate) fn hardware_encoder_is_expected() -> bool {
    HARDWARE_ENCODER_EXPECTED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_some_and(|until| Instant::now() < until)
}

/// The hardware encoder to use, if there is one that has not failed.
pub fn hardware_encoder() -> Option<HardwareEncoderFactory> {
    HARDWARE_ENCODER
        .get()
        .copied()
        .filter(|_| !HARDWARE_ENCODER_FAILED.load(Ordering::Relaxed))
}

/// Stops using the hardware encoder for the rest of this run.
pub fn give_up_hardware_encoder(why: &str) {
    log::error!("The graphics card's encoder failed ({why}); the processor encodes from now on");
    HARDWARE_ENCODER_FAILED.store(true, Ordering::Relaxed);
}

/// The screen as Windows shows it: BGRA rows from the top, each `pitch` bytes after the one before.
/// Only looked at, never kept, as one 4K picture of it is 33 MB.
#[derive(Clone, Copy)]
pub struct BgraView<'a> {
    pub width: u32,
    pub height: u32,
    pub pitch: usize,
    pub data: &'a [u8],
}

impl BgraView<'_> {
    fn is_whole(&self) -> bool {
        let row = self.width as usize * 4;
        self.width > 0
            && self.height > 0
            && self.pitch >= row
            && self.data.len() >= self.pitch * (self.height as usize - 1) + row
    }

    fn row(&self, y: usize) -> &[[u8; 4]] {
        self.data[y * self.pitch..][..self.width as usize * 4].as_chunks().0
    }
}

/// Planar 8-bit 4:2:0 YUV frame ready for H.264 encoding (even dimensions).
#[derive(Debug, Clone, Default)]
pub struct YuvPlanes {
    pub width: u32,
    pub height: u32,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

impl YuvPlanes {
    /// A copy in another size. A recording keeps its size when the screen gets another one.
    pub fn resized(&self, width: u32, height: u32) -> Self {
        let mut out = blank_yuv(width, height);
        let plane = |from: &[u8], (sw, sh): (usize, usize), to: &mut [u8], (w, h): (usize, usize)| {
            for (y, row) in to.chunks_exact_mut(w).enumerate() {
                let line = &from[y * sh / h * sw..][..sw];
                for (x, out) in row.iter_mut().enumerate() {
                    *out = line[x * sw / w];
                }
            }
        };
        let from = (self.width as usize, self.height as usize);
        let to = (out.width as usize, out.height as usize);
        let half = |(w, h): (usize, usize)| (w / 2, h / 2);
        plane(&self.y, from, &mut out.y, to);
        plane(&self.u, half(from), &mut out.u, half(to));
        plane(&self.v, half(from), &mut out.v, half(to));
        out
    }

    /// The picture as RGB rows, shrunk to fit `max_w` x `max_h`. The encoder waits meanwhile, so
    /// each pixel is the mean of 3 x 3 of those it stands for, and not of all.
    pub fn still(&self, max_w: u32, max_h: u32) -> (u32, u32, Vec<u8>) {
        let (w, h) = fit_dims(self.width, self.height, max_w, max_h);
        let (sw, sh) = (self.width as usize, self.height as usize);
        // The middles of the first, second and last third of what pixel `at` stands for.
        let thirds = |at: u32, len: usize, of: u32| -> [usize; 3] {
            [1, 3, 5].map(|part| (at as usize * 6 + part) * len / (of as usize * 6))
        };
        let columns: Vec<[usize; 3]> = (0..w).map(|x| thirds(x, sw, w)).collect();
        let mut rgb = Vec::with_capacity(w as usize * h as usize * 3);
        for y in 0..h {
            let rows = thirds(y, sh, h);
            let luma = rows.map(|row| &self.y[row * sw..][..sw]);
            let chroma = |plane| -> &[u8] { &Vec::as_slice(plane)[rows[1] / 2 * (sw / 2)..][..sw / 2] };
            let (us, vs) = (chroma(&self.u), chroma(&self.v));
            for xs in &columns {
                let sum: i32 = luma.iter().flat_map(|row| xs.map(|x| i32::from(row[x]))).sum();
                // BT.709 back from limited range, in 1/1024.
                let light = (sum / 9 - 16) * 1192 + 512;
                let (u, v) = (i32::from(us[xs[1] / 2]) - 128, i32::from(vs[xs[1] / 2]) - 128);
                rgb.extend(
                    [light + 1836 * v, light - 218 * u - 546 * v, light + 2163 * u]
                        .map(|c| (c >> 10).clamp(0, 255) as u8),
                );
            }
        }
        (w, h, rgb)
    }
}

/// Trait implemented by H.264 encoder backends.
pub trait VideoEncoder: Send {
    fn encode_yuv(
        &mut self,
        yuv: &YuvPlanes,
        pts_ticks: i64,
        duration_ticks: u32,
    ) -> Result<Vec<EncodedVideoPacket>, String>;
    fn flush(&mut self, duration_ticks: u32) -> Vec<EncodedVideoPacket>;
    fn sps_pps(&self) -> (Vec<u8>, Vec<u8>);
    fn backend_name(&self) -> &'static str;
    /// How many pictures it works on at the same time, if that can be chosen.
    fn pictures_at_once(&self) -> Option<u32> {
        None
    }
}

/// Scales and converts BGRA to YUV420 (BT.709, limited range). Keeps its lookup table and rows
/// between frames.
#[derive(Debug, Default)]
pub struct BgraScaler {
    src_w: u32,
    dst_w: u32,
    /// Source pixel for each output column; empty when the widths match.
    x_map: Vec<usize>,
    row: Vec<[u8; 4]>,
    /// Luma and chroma of a source row that gets stretched.
    unstretched: [Vec<u8>; 3],
}

impl BgraScaler {
    /// Fills `out`, which gets the size `dst_w` x `dst_h`, both made even.
    pub fn convert(&mut self, src: BgraView<'_>, (dst_w, dst_h): (u32, u32), out: &mut YuvPlanes) {
        let dw = (dst_w & !1).max(2);
        let dh = (dst_h & !1).max(2);
        if (out.width, out.height) != (dw, dh) || !src.is_whole() {
            *out = blank_yuv(dw, dh);
        }
        if !src.is_whole() {
            return;
        }
        let (w, h) = (dw as usize, dh as usize);
        let (sw, sh) = (src.width as usize, src.height as usize);
        if self.src_w != src.width || self.dst_w != dw {
            self.src_w = src.width;
            self.dst_w = dw;
            self.x_map.clear();
            if sw != w {
                self.x_map.extend((0..w).map(|x| x * sw / w));
            }
        }

        let mut above = None;
        for dy in 0..h {
            let sy = dy * sh / h;
            let luma = dy * w..(dy + 1) * w;
            let chroma = (dy % 2 == 0).then(|| dy / 2 * (w / 2)..(dy / 2 + 1) * (w / 2));
            let repeats = above.replace(sy) == Some(sy);
            if repeats {
                out.y.copy_within((dy - 1) * w..dy * w, luma.start);
            }
            if repeats && chroma.is_none() {
                continue;
            }
            let line = src.row(sy);
            if sw < w {
                self.stretch(line, &mut out.y[luma], repeats);
                if let Some(c) = chroma {
                    self.stretch_chroma(line, &mut out.u[c.clone()], &mut out.v[c]);
                }
                continue;
            }
            let line = if self.x_map.is_empty() {
                line
            } else {
                self.row.clear();
                self.row.extend(self.x_map.iter().map(|&x| line[x]));
                &self.row
            };
            luma_row(line, &mut out.y[luma]);
            if let Some(c) = chroma {
                chroma_row(line, &mut out.u[c.clone()], &mut out.v[c]);
            }
        }
    }

    /// Converts before it repeats pixels: there are fewer of them then.
    fn stretch(&mut self, line: &[[u8; 4]], out: &mut [u8], done: bool) {
        if done {
            return;
        }
        let [luma, ..] = &mut self.unstretched;
        luma.resize(line.len(), 0);
        luma_row(line, luma);
        for (y, &x) in out.iter_mut().zip(&self.x_map) {
            *y = luma[x];
        }
    }

    fn stretch_chroma(&mut self, line: &[[u8; 4]], u_out: &mut [u8], v_out: &mut [u8]) {
        let [_, us, vs] = &mut self.unstretched;
        us.resize(line.len(), 0);
        vs.resize(line.len(), 0);
        for ((u, v), &pixel) in us.iter_mut().zip(vs.iter_mut()).zip(line) {
            (*u, *v) = chroma(pixel);
        }
        for ((u, v), &x) in u_out.iter_mut().zip(v_out).zip(self.x_map.iter().step_by(2)) {
            (*u, *v) = (us[x], vs[x]);
        }
    }
}

// Both rows stay within 16-bit arithmetic so the compiler can turn them into vector code.

fn luma_row(line: &[[u8; 4]], out: &mut [u8]) {
    for (y, &[b, g, r, _]) in out.iter_mut().zip(line) {
        let sum = 47 * u16::from(r) + 157 * u16::from(g) + 16 * u16::from(b) + 128;
        *y = (sum >> 8) as u8 + 16;
    }
}

fn chroma_row(line: &[[u8; 4]], u_out: &mut [u8], v_out: &mut [u8]) {
    let (pairs, _) = line.as_chunks::<2>();
    for ((u, v), &[pixel, _]) in u_out.iter_mut().zip(v_out).zip(pairs) {
        (*u, *v) = chroma(pixel);
    }
}

#[inline(always)]
fn chroma([b, g, r, _]: [u8; 4]) -> (u8, u8) {
    let (b, g, r) = (i16::from(b), i16::from(g), i16::from(r));
    let u = ((112 * b - 87 * g - 25 * r + 128) >> 8) + 128;
    let v = ((112 * r - 102 * g - 10 * b + 128) >> 8) + 128;
    (u as u8, v as u8)
}

pub fn blank_yuv(width: u32, height: u32) -> YuvPlanes {
    let w = (width & !1).max(2) as usize;
    let h = (height & !1).max(2) as usize;
    YuvPlanes {
        width: w as u32,
        height: h as u32,
        y: vec![16u8; w * h],
        u: vec![128u8; (w / 2) * (h / 2)],
        v: vec![128u8; (w / 2) * (h / 2)],
    }
}

/// Pure-Rust H.264 encoder powered by `craft_video::h264::Encoder`.
pub struct CraftH264Encoder {
    inner: Encoder,
    sps: Vec<u8>,
    pps: Vec<u8>,
    uv_stride: usize,
    y_stride: usize,
}

impl CraftH264Encoder {
    pub fn new(width: u32, height: u32, fps: u32, bitrate_kbps: u32) -> Result<Self, String> {
        let w = (width & !1).max(16);
        let h = (height & !1).max(16);
        let mut cfg = EncoderConfig::new(w, h, fps.max(1), 1);
        cfg.profile = Profile::Baseline;
        cfg.preset = Preset::Speed;
        cfg.bframes = 0;
        cfg.rate = RateControl::Cbr {
            kbps: bitrate_kbps.clamp(1_000, 120_000),
        };
        cfg.keyint = fps.max(1);
        cfg.format = PacketFormat::AnnexB;
        cfg.scenecut = false;
        cfg.aud = false;
        cfg.writer = "Replayo".to_owned();

        let inner = Encoder::new(cfg).map_err(|e| format!("H264 encoder init failed: {e}"))?;
        let (sps, pps) = parse_avcc_sps_pps(&inner.avcc());
        Ok(Self {
            inner,
            sps,
            pps,
            y_stride: w as usize,
            uv_stride: (w as usize) / 2,
        })
    }

    fn map_packets(&mut self, packets: Vec<craft_video::h264::Packet>, duration_ticks: u32) -> Vec<EncodedVideoPacket> {
        let mut out = Vec::with_capacity(packets.len());
        for pkt in packets {
            let (avcc, sps_list, pps_list) = annexb_to_avcc(&pkt.data);
            if let Some(first_sps) = sps_list.into_iter().next() {
                self.sps = first_sps;
            }
            if let Some(first_pps) = pps_list.into_iter().next() {
                self.pps = first_pps;
            }
            if !avcc.is_empty() {
                out.push(EncodedVideoPacket {
                    avcc_data: avcc,
                    keyframe: pkt.keyframe,
                    duration_ticks,
                    pts_ticks: pkt.pts.saturating_mul(i64::from(duration_ticks)),
                });
            }
        }
        out
    }
}

impl VideoEncoder for CraftH264Encoder {
    fn encode_yuv(
        &mut self,
        yuv: &YuvPlanes,
        pts_ticks: i64,
        duration_ticks: u32,
    ) -> Result<Vec<EncodedVideoPacket>, String> {
        let frame_idx = pts_ticks / i64::from(duration_ticks.max(1));
        let frame = YuvFrame {
            y: &yuv.y,
            u: &yuv.u,
            v: &yuv.v,
            y_stride: self.y_stride,
            uv_stride: self.uv_stride,
        };
        let packets = self
            .inner
            .encode(&frame, frame_idx)
            .map_err(|e| format!("H264 encode failed: {e}"))?;
        Ok(self.map_packets(packets, duration_ticks))
    }

    fn flush(&mut self, duration_ticks: u32) -> Vec<EncodedVideoPacket> {
        let packets = self.inner.flush();
        self.map_packets(packets, duration_ticks)
    }

    fn sps_pps(&self) -> (Vec<u8>, Vec<u8>) {
        (self.sps.clone(), self.pps.clone())
    }

    fn backend_name(&self) -> &'static str {
        "craft-h264"
    }
}

fn parse_avcc_sps_pps(avcc: &[u8]) -> (Vec<u8>, Vec<u8>) {
    if avcc.len() < 8 {
        return (Vec::new(), Vec::new());
    }
    let num_sps = (avcc[5] & 0x1F) as usize;
    let mut pos = 6usize;
    let mut sps = Vec::new();
    let mut pps = Vec::new();
    for i in 0..num_sps {
        if pos + 2 > avcc.len() {
            return (sps, pps);
        }
        let len = u16::from_be_bytes([avcc[pos], avcc[pos + 1]]) as usize;
        pos += 2;
        if pos + len > avcc.len() {
            return (sps, pps);
        }
        if i == 0 {
            sps = avcc[pos..pos + len].to_vec();
        }
        pos += len;
    }
    if pos >= avcc.len() {
        return (sps, pps);
    }
    let num_pps = avcc[pos] as usize;
    pos += 1;
    if num_pps > 0 && pos + 2 <= avcc.len() {
        let len = u16::from_be_bytes([avcc[pos], avcc[pos + 1]]) as usize;
        pos += 2;
        if pos + len <= avcc.len() {
            pps = avcc[pos..pos + len].to_vec();
        }
    }
    (sps, pps)
}

/// Creates the best available H.264 encoder for the host platform. `hardware` is tried first.
/// Windows' own works on `at_once` pictures at the same time.
pub fn create_h264_encoder(
    VideoFormat { width, height, fps, bitrate_kbps }: VideoFormat,
    hardware: Option<HardwareEncoderFactory>,
    at_once: u32,
) -> Result<Box<dyn VideoEncoder>, String> {
    if let Some(open) = hardware {
        match open(width, height, fps, bitrate_kbps) {
            Ok(enc) => return Ok(enc),
            Err(err) => give_up_hardware_encoder(&err),
        }
    }
    #[cfg(windows)]
    {
        static MF_FAILED: AtomicBool = AtomicBool::new(false);
        if !MF_FAILED.load(Ordering::Relaxed) {
            match win::MfH264Encoder::new(width, height, fps, bitrate_kbps, at_once) {
                Ok(enc) => return Ok(Box::new(enc)),
                Err(err) => {
                    log::warn!("Media Foundation H264 unavailable ({err}); falling back to craft-h264");
                    MF_FAILED.store(true, Ordering::Relaxed);
                }
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (&AtomicBool::new(false), Ordering::Relaxed, at_once);

    let enc = CraftH264Encoder::new(width, height, fps, bitrate_kbps)?;
    Ok(Box::new(enc))
}

/// Target process/window for game-only capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureTarget {
    pub pid: u32,
    pub hwnd: isize,
}

/// Stateful screen capturer matching either a specific game window (via Windows Graphics Capture
/// with foreground-gated DXGI fallback) or the primary display when no game is active.
#[derive(Default)]
pub struct ScreenCapturer {
    #[cfg(windows)]
    win: win::WinScreenCapturer,
}

impl ScreenCapturer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Captures the target game window (using per-window WGC so Alt+Tab never leaks desktop
    /// frames, falling back to foreground-gated DXGI if WGC cannot capture the window), or the
    /// primary display when `target` is `None`.
    ///
    /// Returns `Ok(None)` when no new frame is available, or when a target game is minimized or
    /// unfocused in DXGI fallback mode so the caller holds the last game frame.
    pub fn capture(
        &mut self,
        target: Option<CaptureTarget>,
        wait: Duration,
        size: impl Fn(u32, u32) -> (u32, u32),
    ) -> Result<Option<Arc<YuvPlanes>>, String> {
        #[cfg(windows)]
        {
            self.win.capture(target, wait, &size)
        }
        #[cfg(not(windows))]
        {
            let _ = (target, wait, size);
            Ok(None)
        }
    }

    /// Gives back the memory for pictures while nothing is captured.
    pub fn pause(&mut self) {
        #[cfg(windows)]
        self.win.pause();
    }

    pub fn fallback_dimensions(&self, target: Option<CaptureTarget>) -> (u32, u32) {
        #[cfg(windows)]
        {
            win::monitor_dimensions(target.map(|t| t.hwnd))
        }
        #[cfg(not(windows))]
        {
            let _ = target;
            (1920, 1080)
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use std::ffi::c_void;
    use std::mem::{ManuallyDrop, size_of};
    use std::ptr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use replayo_core::mp4_mux::{EncodedVideoPacket, annexb_to_avcc};
    use windows::Graphics::Capture::{
        Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
    };
    use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
    use windows::Graphics::DirectX::DirectXPixelFormat;
    use windows::Graphics::SizeInt32;
    use windows::Win32::Foundation::{HMODULE, HWND, RECT, RPC_E_CHANGED_MODE};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
        D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Dxgi::{
        DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter,
        IDXGIDevice, IDXGIOutput, IDXGIOutput1, IDXGIOutputDuplication,
    };
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC,
        CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW,
        HMONITOR, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromWindow, ReleaseDC, SRCCOPY,
        SelectObject,
    };
    use windows::Win32::Media::MediaFoundation::{
        CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncNumWorkerThreads,
        CODECAPI_AVLowLatencyMode, ICodecAPI, IMFActivate, IMFMediaBuffer, IMFSample, IMFTransform, MF_E_NOTACCEPTING,
        MF_E_TRANSFORM_NEED_MORE_INPUT, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
        MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MAX_KEYFRAME_SPACING, MF_MT_MPEG2_PROFILE, MF_MT_SUBTYPE,
        MF_VERSION, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
        MFSTARTUP_NOSOCKET, MFShutdown, MFStartup, MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_DRAIN,
        MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
        MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO,
        MFTEnumEx, eAVEncH264VProfile_Base, eAVEncH264VProfile_High, MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    };
    use windows::Win32::System::Com::{
        COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::System::WinRT::Direct3D11::{
        CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
    };
    use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    use windows::core::{HRESULT, Interface, PWSTR};

    use super::{BgraScaler, BgraView, CaptureTarget, VideoEncoder, YuvPlanes};
    use crate::game_detect::{is_pid_foreground, is_window_minimized};
    use crate::stats::{Repeating, stats};

    pub fn monitor_dimensions(target_hwnd: Option<isize>) -> (u32, u32) {
        let rect = target_monitor_rect(target_hwnd);
        let w = (rect.right - rect.left).max(640) as u32;
        let h = (rect.bottom - rect.top).max(360) as u32;
        (w & !1, h & !1)
    }

    fn target_monitor(target_hwnd: Option<isize>) -> HMONITOR {
        let hwnd = HWND(target_hwnd.unwrap_or(0) as *mut c_void);
        // SAFETY: `MonitorFromWindow` accepts null/invalid HWND with `MONITOR_DEFAULTTOPRIMARY`.
        unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY) }
    }

    fn target_monitor_rect(target_hwnd: Option<isize>) -> RECT {
        let mon = target_monitor(target_hwnd);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `info.cbSize` is initialized before calling `GetMonitorInfoW`.
        if unsafe { GetMonitorInfoW(mon, &mut info) }.as_bool() {
            return info.rcMonitor;
        }
        // SAFETY: Standard system metrics lookup.
        let w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1920);
        // SAFETY: Standard system metrics lookup.
        let h = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(1080);
        RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        }
    }

    /// Frames captured with GDI after Desktop Duplication failed, before trying it again.
    const RETRY_AFTER: u32 = 30;
    /// How long to wait for a first WGC frame from a foreground game before falling back to
    /// foreground-gated DXGI (e.g., for legacy exclusive-fullscreen titles).
    const WGC_FIRST_FRAME_TIMEOUT: Duration = Duration::from_millis(1500);

    struct WgcSession {
        hwnd: isize,
        d3d_device: IDirect3DDevice,
        pool: Direct3D11CaptureFramePool,
        session: GraphicsCaptureSession,
        size: SizeInt32,
        started_at: Instant,
        ever_got_frame: bool,
    }

    impl Drop for WgcSession {
        fn drop(&mut self) {
            let _ = self.session.Close();
            let _ = self.pool.Close();
        }
    }

    fn ensure_winrt_init() {
        // SAFETY: Initializing WinRT multithreaded apartment on the capture thread.
        let res = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        if let Err(err) = res
            && err.code() != RPC_E_CHANGED_MODE
        {
            log::warn!("WinRT RoInitialize failed: {err}");
        }
    }

    fn open_wgc_session(device: &ID3D11Device, hwnd: isize) -> Result<WgcSession, String> {
        ensure_winrt_init();
        let dxgi_dev: IDXGIDevice = device.cast().map_err(|e| format!("IDXGIDevice: {e}"))?;
        // SAFETY: Valid `IDXGIDevice` COM interface.
        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_dev) }
            .map_err(|e| format!("CreateDirect3D11DeviceFromDXGIDevice: {e}"))?;
        let d3d_device: IDirect3DDevice = inspectable
            .cast()
            .map_err(|e| format!("IDirect3DDevice cast: {e}"))?;

        let interop: IGraphicsCaptureItemInterop =
            windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .map_err(|e| format!("IGraphicsCaptureItemInterop factory: {e}"))?;
        let win_hwnd = HWND(hwnd as *mut c_void);
        // SAFETY: `win_hwnd` is a game window handle obtained from `EnumWindows` / `GetForegroundWindow`.
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(win_hwnd) }
            .map_err(|e| format!("CreateForWindow: {e}"))?;
        let raw_size = item.Size().map_err(|e| format!("item.Size: {e}"))?;
        let size = SizeInt32 {
            Width: raw_size.Width.max(1),
            Height: raw_size.Height.max(1),
        };
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &d3d_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size,
        )
        .map_err(|e| format!("CreateFreeThreaded: {e}"))?;
        let session = pool
            .CreateCaptureSession(&item)
            .map_err(|e| format!("CreateCaptureSession: {e}"))?;
        // Disable the yellow capture border on Windows 11 when permitted.
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetIsCursorCaptureEnabled(true);
        session
            .StartCapture()
            .map_err(|e| format!("StartCapture: {e}"))?;
        log::info!("Started per-window WGC capture for hwnd {hwnd:#x} ({}x{})", size.Width, size.Height);
        Ok(WgcSession {
            hwnd,
            d3d_device,
            pool,
            session,
            size,
            started_at: Instant::now(),
            ever_got_frame: false,
        })
    }

    #[derive(Default)]
    pub struct WinScreenCapturer {
        device: Option<ID3D11Device>,
        ctx: Option<ID3D11DeviceContext>,
        dupl: Option<IDXGIOutputDuplication>,
        wgc: Option<WgcSession>,
        /// Window handle where WGC failed or timed out without frames; uses foreground-gated DXGI.
        wgc_failed_hwnd: Option<isize>,
        last_target: Option<CaptureTarget>,
        /// Two CPU-readable copies: one is being filled while the other is read.
        staging: [Option<Staging>; 2],
        filling: usize,
        /// The copy in `staging[filling]` has not been read yet.
        copied: bool,
        /// The image a GDI capture took, for the next call.
        gdi_frame: Option<Arc<YuvPlanes>>,
        scaler: BgraScaler,
        /// Buffers of earlier frames, reused once nobody reads them any more.
        spare: Vec<Arc<YuvPlanes>>,
        active_monitor: isize,
        dxgi_broken_until_retry: u32,
        /// Why the fast way to capture does not work.
        trouble: Repeating,
    }

    struct Staging {
        texture: ID3D11Texture2D,
        size: (u32, u32),
    }

    impl WinScreenCapturer {
        pub fn capture(
            &mut self,
            target: Option<CaptureTarget>,
            wait: Duration,
            size: &dyn Fn(u32, u32) -> (u32, u32),
        ) -> Result<Option<Arc<YuvPlanes>>, String> {
            if target != self.last_target {
                self.copied = false;
                self.gdi_frame = None;
                if target.map(|t| t.hwnd) != self.last_target.map(|t| t.hwnd) {
                    self.wgc = None;
                    self.wgc_failed_hwnd = None;
                }
                self.last_target = target;
            }

            match target {
                Some(target) if target.hwnd != 0 => self.capture_game_window(target, wait, size),
                Some(target) => {
                    // No HWND known yet: only capture monitor if that PID is foreground.
                    if !is_pid_foreground(target.pid) {
                        return Ok(None);
                    }
                    self.wgc = None;
                    self.capture_monitor(Some(target.hwnd), wait, size)
                }
                None => {
                    self.wgc = None;
                    self.capture_monitor(None, wait, size)
                }
            }
        }

        fn capture_game_window(
            &mut self,
            target: CaptureTarget,
            wait: Duration,
            size: &dyn Fn(u32, u32) -> (u32, u32),
        ) -> Result<Option<Arc<YuvPlanes>>, String> {
            // While minimized (e.g., Alt+Tab out of exclusive fullscreen), hold the last game
            // frame and never capture desktop or other apps.
            if is_window_minimized(target.hwnd) {
                self.copied = false;
                self.gdi_frame = None;
                return Ok(None);
            }

            if self.wgc_failed_hwnd != Some(target.hwnd) {
                match self.capture_wgc(target, size) {
                    Ok(Some(frame)) => return Ok(Some(frame)),
                    Ok(None) => {
                        if let Some(wgc) = &self.wgc
                            && !wgc.ever_got_frame
                            && wgc.started_at.elapsed() >= WGC_FIRST_FRAME_TIMEOUT
                            && is_pid_foreground(target.pid)
                        {
                            log::warn!(
                                "WGC produced no frames for hwnd {:#x}; falling back to foreground-gated DXGI",
                                target.hwnd
                            );
                            self.wgc = None;
                            self.wgc_failed_hwnd = Some(target.hwnd);
                        } else {
                            return Ok(None);
                        }
                    }
                    Err(err) => {
                        log::warn!(
                            "WGC unavailable for hwnd {:#x} ({err}); falling back to foreground-gated DXGI",
                            target.hwnd
                        );
                        self.wgc = None;
                        self.wgc_failed_hwnd = Some(target.hwnd);
                    }
                }
            }

            // DXGI fallback for a game window: only capture when that game is actually foreground.
            if !is_pid_foreground(target.pid) {
                self.copied = false;
                self.gdi_frame = None;
                return Ok(None);
            }
            self.capture_monitor(Some(target.hwnd), wait, size)
        }

        fn capture_wgc(
            &mut self,
            target: CaptureTarget,
            size: &dyn Fn(u32, u32) -> (u32, u32),
        ) -> Result<Option<Arc<YuvPlanes>>, String> {
            self.ensure_d3d_device()?;
            if self.wgc.as_ref().is_none_or(|w| w.hwnd != target.hwnd) {
                let device = self.device.as_ref().ok_or("missing D3D11 device")?;
                self.wgc = Some(open_wgc_session(device, target.hwnd)?);
            }

            let earlier_copy = std::mem::take(&mut self.copied).then_some(self.filling);
            let mut latest = None;
            if let Some(wgc) = &self.wgc {
                while let Ok(frame) = wgc.pool.TryGetNextFrame() {
                    if let Some(prev) = latest.replace(frame) {
                        let _ = prev.Close();
                    }
                }
            }
            if let Some(frame) = latest {
                let content = frame.ContentSize().map_err(|e| format!("ContentSize: {e}"))?;
                if let Some(wgc) = &mut self.wgc {
                    wgc.ever_got_frame = true;
                    if content != wgc.size && content.Width > 0 && content.Height > 0 {
                        let _ = wgc.pool.Recreate(
                            &wgc.d3d_device,
                            DirectXPixelFormat::B8G8R8A8UIntNormalized,
                            2,
                            content,
                        );
                        wgc.size = content;
                    }
                }
                let surface = frame.Surface().map_err(|e| format!("frame.Surface: {e}"))?;
                let access: IDirect3DDxgiInterfaceAccess = surface
                    .cast()
                    .map_err(|e| format!("IDirect3DDxgiInterfaceAccess: {e}"))?;
                // SAFETY: `surface` wraps a D3D11 BGRA texture produced by WGC frame pool.
                let tex: ID3D11Texture2D = unsafe { access.GetInterface() }
                    .map_err(|e| format!("GetInterface ID3D11Texture2D: {e}"))?;
                self.copy_to_staging(&tex)?;
                let _ = frame.Close();
            }

            match earlier_copy {
                Some(index) => self.read_copy(index, size).map(Some),
                None => Ok(None),
            }
        }

        fn capture_monitor(
            &mut self,
            target_hwnd: Option<isize>,
            wait: Duration,
            size: &dyn Fn(u32, u32) -> (u32, u32),
        ) -> Result<Option<Arc<YuvPlanes>>, String> {
            let mon = target_monitor(target_hwnd);
            let mon_id = mon.0 as isize;
            if mon_id != self.active_monitor {
                log::debug!("The screen to capture has changed");
                self.dupl = None;
            }
            self.active_monitor = mon_id;

            let earlier_gdi = self.gdi_frame.take();
            let earlier_copy = std::mem::take(&mut self.copied).then_some(self.filling);

            if self.dxgi_broken_until_retry == 0 {
                if let Err(err) = self.start_dxgi(mon, wait) {
                    self.dupl = None;
                    self.dxgi_broken_until_retry = RETRY_AFTER;
                    if let Some(err) = self.trouble.problem(&err) {
                        log::warn!("Fast screen capture stopped, using the slow way for now: {err}");
                    }
                } else if self.trouble.solved() {
                    log::info!("Fast screen capture works again");
                }
            } else {
                self.dxgi_broken_until_retry -= 1;
            }
            let gdi = if self.dxgi_broken_until_retry == 0 {
                Ok(())
            } else {
                let started = Instant::now();
                let frame = capture_gdi(target_hwnd, |screen| {
                    let to = size(screen.width, screen.height);
                    self.convert(screen, to)
                });
                let mut counts = stats().video();
                counts.slow_copies += 1;
                counts.reading.add(started.elapsed());
                frame.map(|f| self.gdi_frame = Some(f))
            };

            let earlier = match earlier_copy {
                Some(index) => self.read_copy(index, size).map(Some),
                None => Ok(earlier_gdi),
            };
            gdi.and(earlier)
        }

        /// Lets go of everything as large as a picture, and of what the graphics driver holds.
        pub fn pause(&mut self) {
            self.wgc = None;
            self.wgc_failed_hwnd = None;
            self.last_target = None;
            self.dupl = None;
            self.ctx = None;
            self.device = None;
            self.staging = [None, None];
            self.copied = false;
            self.gdi_frame = None;
            self.spare.clear();
        }

        /// Converts the screen into a buffer that nobody reads any more, or a new one.
        fn convert(&mut self, screen: BgraView<'_>, size: (u32, u32)) -> Arc<YuvPlanes> {
            let mut frame = None;
            // One unused buffer is enough. More are left over when the encoder was behind.
            self.spare.retain_mut(|f| {
                let unused = Arc::get_mut(f).is_some();
                if unused && frame.is_none() {
                    frame = Some(std::mem::take(f));
                }
                !unused
            });
            let mut frame = frame.unwrap_or_default();
            if let Some(out) = Arc::get_mut(&mut frame) {
                self.scaler.convert(screen, size, out);
            }
            self.spare.push(Arc::clone(&frame));
            frame
        }

        fn ensure_d3d_device(&mut self) -> Result<(), String> {
            if self.device.is_some() && self.ctx.is_some() {
                return Ok(());
            }
            let mut dev = None;
            let mut ctx = None;
            // SAFETY: Standard Direct3D 11 device creation with null adapter (default GPU).
            unsafe {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut dev),
                    None,
                    Some(&mut ctx),
                )
            }
            .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
            // A game that keeps the graphics card full would otherwise make the small copies of
            // the screen wait their turn.
            if let Some(dxgi) = dev.as_ref().and_then(|d| d.cast::<IDXGIDevice>().ok()) {
                // SAFETY: Valid `IDXGIDevice`; 7 is the highest relative priority.
                let _ = unsafe { dxgi.SetGPUThreadPriority(7) };
            }
            log::debug!("Direct3D device for screen capture created");
            self.device = dev;
            self.ctx = ctx;
            Ok(())
        }

        fn ensure_dxgi(&mut self, mon: HMONITOR) -> Result<(), String> {
            self.ensure_d3d_device()?;

            if self.dupl.is_some() {
                return Ok(());
            }

            let device = self.device.as_ref().ok_or("missing D3D11 device")?;
            let dxgi_dev: IDXGIDevice = device.cast().map_err(|e| format!("IDXGIDevice: {e}"))?;
            // SAFETY: Valid `IDXGIDevice` COM interface.
            let adapter = unsafe { dxgi_dev.GetAdapter() }.map_err(|e| format!("GetAdapter: {e}"))?;

            let mut idx = 0u32;
            let mut fallback_out = None;
            loop {
                // SAFETY: Enumerating DXGI adapter outputs starting at index 0.
                let Ok(out) = (unsafe { adapter.EnumOutputs(idx) }) else {
                    break;
                };
                // SAFETY: Reading `DXGI_OUTPUT_DESC`.
                if let Ok(desc) = unsafe { out.GetDesc() } {
                    let is_match = desc.Monitor == mon;
                    if is_match || fallback_out.is_none() {
                        let candidate = Some(out.clone());
                        if is_match {
                            fallback_out = candidate;
                            break;
                        }
                        fallback_out = candidate;
                    }
                }
                idx += 1;
            }

            let output = fallback_out.ok_or("No DXGI output found")?;
            let output1: IDXGIOutput1 = output.cast().map_err(|e| format!("IDXGIOutput1: {e}"))?;
            // SAFETY: Valid `IDXGIOutput1` and D3D11 device.
            let dupl = unsafe { output1.DuplicateOutput(device) }
                .map_err(|e| format!("DuplicateOutput: {e}"))?;
            log_duplication(&adapter, &output, mon, &dupl);
            self.dupl = Some(dupl);
            Ok(())
        }

        /// Waits for a new desktop image and has the graphics card copy it. Leaves `copied` unset
        /// when there is none.
        fn start_dxgi(&mut self, mon: HMONITOR, wait: Duration) -> Result<(), String> {
            let first = self.dupl.is_none();
            self.ensure_dxgi(mon)?;
            let dupl = self.dupl.clone().ok_or("missing duplication")?;

            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res = None;
            let wait_ms = if first { 100 } else { wait.as_millis() as u32 };
            let started = Instant::now();
            // SAFETY: Valid `IDXGIOutputDuplication`.
            let acquired = unsafe { dupl.AcquireNextFrame(wait_ms, &mut info, &mut res) };
            stats().video().waiting.add(started.elapsed());
            if let Err(err) = acquired {
                if err.code() == DXGI_ERROR_WAIT_TIMEOUT {
                    return Ok(());
                }
                return Err(format!("AcquireNextFrame: {err}"));
            }
            // Without a present time only the mouse pointer moved, and it is not part of the image.
            let result = if first || info.LastPresentTime != 0 {
                res.ok_or_else(|| "missing acquired DXGI resource".to_owned())
                    .and_then(|r| r.cast::<ID3D11Texture2D>().map_err(|e| format!("ID3D11Texture2D: {e}")))
                    .and_then(|tex| self.copy_to_staging(&tex))
            } else {
                Ok(())
            };
            // SAFETY: Always release acquired DXGI frame.
            let _ = unsafe { dupl.ReleaseFrame() };
            result
        }

        fn copy_to_staging(&mut self, tex: &ID3D11Texture2D) -> Result<(), String> {
            let device = self.device.as_ref().ok_or("missing D3D11 device")?;
            let ctx = self.ctx.as_ref().ok_or("missing D3D11 context")?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: Valid `ID3D11Texture2D` pointer.
            unsafe { tex.GetDesc(&mut desc) };
            if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
                return Err(format!(
                    "the screen has pixel format {} (HDR?), not {}",
                    desc.Format.0, DXGI_FORMAT_B8G8R8A8_UNORM.0
                ));
            }
            let size = (desc.Width, desc.Height);
            self.filling = 1 - self.filling;
            let slot = &mut self.staging[self.filling];
            if slot.as_ref().is_none_or(|s| s.size != size) {
                desc.BindFlags = 0;
                desc.MiscFlags = 0;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                desc.Usage = D3D11_USAGE_STAGING;
                let mut made = None;
                // SAFETY: Creating a CPU-readable staging texture matching the desktop format.
                unsafe { device.CreateTexture2D(&desc, None, Some(&mut made)) }
                    .map_err(|e| format!("CreateTexture2D staging: {e}"))?;
                *slot = made.map(|texture| Staging { texture, size });
            }
            let staging = slot.as_ref().ok_or("missing staging texture")?;
            // SAFETY: Both resources have identical dimensions and format.
            unsafe { ctx.CopyResource(&staging.texture, tex) };
            // SAFETY: Hands the copy to the graphics card now rather than with the next command.
            unsafe { ctx.Flush() };
            self.copied = true;
            Ok(())
        }

        fn read_copy(
            &mut self,
            index: usize,
            size: &dyn Fn(u32, u32) -> (u32, u32),
        ) -> Result<Arc<YuvPlanes>, String> {
            let ctx = self.ctx.clone().ok_or("missing D3D11 context")?;
            let (texture, (width, height)) = self.staging[index]
                .as_ref()
                .map(|s| (s.texture.clone(), s.size))
                .ok_or("missing staging texture")?;
            let started = Instant::now();
            let row_bytes = width as usize * 4;

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            // SAFETY: Mapping staging texture for CPU read; paired with `Unmap`.
            unsafe { ctx.Map(&texture, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
                .map_err(|e| format!("Context::Map: {e}"))?;
            let ready = started.elapsed();
            let pitch = mapped.RowPitch as usize;
            let usable = !mapped.pData.is_null() && pitch >= row_bytes && height > 0;
            let frame = usable.then(|| {
                // SAFETY: `mapped.pData` is non-null and valid for `height` rows of `pitch` bytes
                // while mapped, of which the last may end after its pixels.
                let data = unsafe {
                    std::slice::from_raw_parts(
                        mapped.pData as *const u8,
                        pitch * (height as usize - 1) + row_bytes,
                    )
                };
                self.convert(BgraView { width, height, pitch, data }, size(width, height))
            });
            // SAFETY: Paired with `Map` above.
            unsafe { ctx.Unmap(&texture, 0) };
            let mut counts = stats().video();
            counts.reading.add(ready);
            counts.converting.add(started.elapsed() - ready);
            frame.ok_or_else(|| "DXGI staging map returned invalid pointer or pitch".to_owned())
        }
    }

    /// Which screen is captured, and by which graphics card.
    fn log_duplication(
        adapter: &IDXGIAdapter,
        output: &IDXGIOutput,
        wanted: HMONITOR,
        dupl: &IDXGIOutputDuplication,
    ) {
        let text = |wide: &[u16]| {
            String::from_utf16_lossy(wide).trim_end_matches('\0').to_owned()
        };
        // SAFETY: Valid adapter.
        let card = unsafe { adapter.GetDesc() }.map_or_else(|e| e.to_string(), |d| text(&d.Description));
        // SAFETY: Valid duplication.
        let mode = unsafe { dupl.GetDesc() };
        let refresh = mode.ModeDesc.RefreshRate;
        // SAFETY: Valid output.
        let Ok(desc) = (unsafe { output.GetDesc() }) else {
            return;
        };
        log::info!(
            "Capturing display {} with {card}: {}x{} at {:.1} Hz, pixel format {}, picture in {} memory",
            text(&desc.DeviceName),
            mode.ModeDesc.Width,
            mode.ModeDesc.Height,
            f64::from(refresh.Numerator) / f64::from(refresh.Denominator.max(1)),
            mode.ModeDesc.Format.0,
            if mode.DesktopImageInSystemMemory.as_bool() { "system" } else { "video" }
        );
        if desc.Monitor != wanted {
            log::warn!("{card} does not drive the wanted display, so another one is captured");
        }
    }

    /// Copies the screen with the oldest way that Windows has and shows it to `look`.
    fn capture_gdi<T>(
        target_hwnd: Option<isize>,
        look: impl FnOnce(BgraView<'_>) -> T,
    ) -> Result<T, String> {
        let rect = target_monitor_rect(target_hwnd);
        let width = (rect.right - rect.left).max(2);
        let height = (rect.bottom - rect.top).max(2);

        // SAFETY: Passing `HWND(null)` gets the virtual screen device context.
        let screen_dc = unsafe { GetDC(None) };
        if screen_dc.is_invalid() {
            return Err("GetDC(desktop) failed".to_owned());
        }

        // SAFETY: Valid screen HDC passed to `CreateCompatibleDC`.
        let mem_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
        if mem_dc.is_invalid() {
            // SAFETY: Balancing `GetDC`.
            unsafe {
                let _ = ReleaseDC(None, screen_dc);
            }
            return Err("CreateCompatibleDC failed".to_owned());
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut c_void = ptr::null_mut();
        // SAFETY: Creating a 32-bit DIB section owned until `DeleteObject`.
        let hbm = unsafe { CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) }
            .map_err(|e| {
                // SAFETY: Balancing earlier `CreateCompatibleDC` and `GetDC` on error path.
                unsafe {
                    let _ = DeleteDC(mem_dc);
                    let _ = ReleaseDC(None, screen_dc);
                }
                format!("CreateDIBSection: {e}")
            })?;

        // SAFETY: Selecting newly created DIB into compatible DC and restoring previous object before cleanup.
        let old_obj = unsafe { SelectObject(mem_dc, hbm.into()) };
        // SAFETY: Copying pixels from the target monitor rectangle on desktop DC into DIB DC.
        let blt_ok = unsafe {
            BitBlt(
                mem_dc,
                0,
                0,
                width,
                height,
                Some(screen_dc),
                rect.left,
                rect.top,
                SRCCOPY | CAPTUREBLT,
            )
        };

        let byte_len = (width as usize) * (height as usize) * 4;
        let out = if blt_ok.is_ok() && !bits.is_null() {
            // SAFETY: `CreateDIBSection` allocates exact `width * height * 4` writable pixel bytes.
            let slice = unsafe { std::slice::from_raw_parts(bits as *const u8, byte_len) };
            Ok(look(BgraView {
                width: width as u32,
                height: height as u32,
                pitch: width as usize * 4,
                data: slice,
            }))
        } else {
            Err("GDI BitBlt failed".to_owned())
        };

        // SAFETY: Restoring GDI selection and freeing DC/bitmap handles cleanly.
        unsafe {
            let _ = SelectObject(mem_dc, old_obj);
            let _ = DeleteObject(hbm.into());
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
        }
        out
    }

    struct ComMfScope {
        com_uninit: bool,
        mf_shutdown: bool,
    }

    impl ComMfScope {
        fn enter() -> Result<Self, String> {
            // SAFETY: Initializing COM MTA before calling Media Foundation APIs.
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let com_uninit = hr.is_ok() && hr != HRESULT(RPC_E_CHANGED_MODE.0);
            let mut scope = Self {
                com_uninit,
                mf_shutdown: false,
            };
            // SAFETY: Standard Media Foundation startup on Windows.
            unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }
                .map_err(|e| format!("MFStartup: {e}"))?;
            scope.mf_shutdown = true;
            Ok(scope)
        }
    }

    impl Drop for ComMfScope {
        fn drop(&mut self) {
            if self.mf_shutdown {
                // SAFETY: Paired with successful `MFStartup` in `ComMfScope::enter`.
                let _ = unsafe { MFShutdown() };
            }
            if self.com_uninit {
                // SAFETY: Paired with successful `CoInitializeEx` in `ComMfScope::enter`.
                unsafe { CoUninitialize() };
            }
        }
    }

    /// The encoder reordered pictures although it was asked not to.
    static MF_REORDERS: AtomicBool = AtomicBool::new(false);

    pub struct MfH264Encoder {
        transform: IMFTransform,
        /// Time of the newest packet.
        last_pts: i64,
        width: u32,
        height: u32,
        sps: Vec<u8>,
        pps: Vec<u8>,
        at_once: u32,
        out_buf_size: u32,
        provides_samples: bool,
        _com_mf: ComMfScope,
    }

    // SAFETY: `MfH264Encoder` is initialized on COM MTA and only owned/invoked by one capture thread at a time.
    unsafe impl Send for MfH264Encoder {}

    fn encoder_name(encoder: &IMFActivate) -> String {
        let mut name = PWSTR::null();
        let mut len = 0;
        // SAFETY: Both pointers are to live locals. The text is copied and then freed, once.
        unsafe {
            let found =
                encoder.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut name, &mut len);
            if found.is_err() || name.is_null() {
                return "an encoder without a name".to_owned();
            }
            let text = String::from_utf16_lossy(name.as_wide());
            CoTaskMemFree(Some(name.0 as *const c_void));
            text
        }
    }

    impl MfH264Encoder {
        pub fn new(
            width: u32,
            height: u32,
            fps: u32,
            bitrate_kbps: u32,
            at_once: u32,
        ) -> Result<Self, String> {
            let com_mf = ComMfScope::enter()?;

            let out_info = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: MFVideoFormat_H264,
            };
            let mut activates: *mut Option<IMFActivate> = ptr::null_mut();
            let mut count = 0u32;
            // SAFETY: Querying registered synchronous H.264 video encoder MFTs.
            unsafe {
                MFTEnumEx(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                    None,
                    Some(&out_info),
                    &mut activates,
                    &mut count,
                )
            }
            .map_err(|e| format!("MFTEnumEx H264: {e}"))?;

            if count == 0 || activates.is_null() {
                if !activates.is_null() {
                    // SAFETY: Free empty COM array returned by `MFTEnumEx`.
                    unsafe { CoTaskMemFree(Some(activates as *const c_void)) };
                }
                return Err("No synchronous Media Foundation H264 encoder available".to_owned());
            }

            let mut transform_opt: Option<IMFTransform> = None;
            let mut last_err = "Failed to activate H264 MFT".to_owned();
            log::debug!("Windows offers {count} H.264 encoders for the processor");
            for idx in 0..count as usize {
                // SAFETY: `MFTEnumEx` allocated `count` `Option<IMFActivate>` entries in `activates`.
                let act_slot = unsafe { activates.add(idx) };
                // SAFETY: Taking ownership of each `Option<IMFActivate>` ensures COM Release runs.
                let act_opt = unsafe { ptr::read(act_slot) };
                if transform_opt.is_none()
                    && let Some(act) = act_opt
                {
                    let name = encoder_name(&act);
                    // SAFETY: Activating enumerated `IMFActivate`.
                    match unsafe { act.ActivateObject::<IMFTransform>() } {
                        Ok(mft) => {
                            work_on_at_once(&mft, at_once);
                            match configure_mft_types(&mft, width, height, fps, bitrate_kbps) {
                                Ok(()) => {
                                    log::info!("Windows' encoder: {name}, {at_once} pictures at once");
                                    transform_opt = Some(mft);
                                }
                                Err(err) => last_err = format!("{name}: {err}"),
                            }
                        }
                        Err(err) => last_err = format!("ActivateObject {name}: {err}"),
                    }
                }
            }
            // SAFETY: Every `IMFActivate` element was moved out and dropped; now free the COM array.
            unsafe { CoTaskMemFree(Some(activates as *const c_void)) };

            let transform = transform_opt.ok_or(last_err)?;

            // SAFETY: Querying required output sample buffer allocation size.
            let out_stream = unsafe { transform.GetOutputStreamInfo(0) }
                .map_err(|e| format!("GetOutputStreamInfo: {e}"))?;
            let provides_samples =
                (out_stream.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
            let out_buf_size = out_stream.cbSize.max(512 * 1024);

            // SAFETY: Notifying MFT that streaming is starting.
            unsafe { transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0) }
                .map_err(|e| format!("MFT_MESSAGE_NOTIFY_START_OF_STREAM: {e}"))?;

            Ok(Self {
                transform,
                last_pts: i64::MIN,
                width,
                height,
                sps: Vec::new(),
                pps: Vec::new(),
                at_once,
                out_buf_size,
                provides_samples,
                _com_mf: com_mf,
            })
        }

        fn drain_output(&mut self, duration_ticks: u32) -> Vec<EncodedVideoPacket> {
            let mut packets = Vec::new();
            loop {
                let mut sample_opt = if self.provides_samples {
                    None
                } else {
                    // SAFETY: Creating output sample + memory buffer when MFT does not provide them.
                    let Ok(s) = (unsafe { MFCreateSample() }) else {
                        break;
                    };
                    // SAFETY: Allocating memory buffer for MFT output packet.
                    let Ok(buf) = (unsafe { MFCreateMemoryBuffer(self.out_buf_size) }) else {
                        break;
                    };
                    // SAFETY: Attaching allocated buffer to valid `IMFSample`.
                    if unsafe { s.AddBuffer(&buf) }.is_err() {
                        break;
                    }
                    Some(s)
                };

                let mut out_data = MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(sample_opt.take()),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                };
                let mut status = 0u32;
                // SAFETY: `out_data` points to valid single-element output buffer array.
                let res = unsafe {
                    self.transform
                        .ProcessOutput(0, std::slice::from_mut(&mut out_data), &mut status)
                };
                // SAFETY: Taking ownership back out of `MFT_OUTPUT_DATA_BUFFER` once `ProcessOutput` finishes.
                let produced_sample = unsafe { ManuallyDrop::take(&mut out_data.pSample) };
                // SAFETY: Taking ownership of optional event collection returned by `ProcessOutput`.
                let _events = unsafe { ManuallyDrop::take(&mut out_data.pEvents) };

                if let Err(err) = res {
                    let _ = err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT;
                    break;
                }

                if let Some(sample) = produced_sample
                    && let Some(pkt) = self.extract_packet(&sample, duration_ticks)
                {
                    packets.push(pkt);
                }
            }
            packets
        }

        fn extract_packet(&mut self, sample: &IMFSample, duration_ticks: u32) -> Option<EncodedVideoPacket> {
            // SAFETY: Valid output `IMFSample` from `ProcessOutput`.
            let buf: IMFMediaBuffer = unsafe { sample.ConvertToContiguousBuffer() }.ok()?;
            let mut ptr: *mut u8 = ptr::null_mut();
            let mut cur_len = 0u32;
            // SAFETY: Locking contiguous buffer bytes; paired with `Unlock`.
            unsafe { buf.Lock(&mut ptr, None, Some(&mut cur_len)) }.ok()?;
            if ptr.is_null() || cur_len == 0 {
                // SAFETY: Unlock on empty buffer.
                let _ = unsafe { buf.Unlock() };
                return None;
            }
            // SAFETY: `Lock` guarantees `cur_len` readable bytes at `ptr`.
            let annexb = unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) }.to_vec();
            // SAFETY: Unlock after copying packet bytes.
            let _ = unsafe { buf.Unlock() };

            // SAFETY: Reading optional presentation timestamp in 100ns units.
            let pts_100ns = unsafe { sample.GetSampleTime() }.unwrap_or(0);
            let pts_ticks = (pts_100ns * 9 + 500) / 1000;
            let keyframe = contains_idr_nal(&annexb);
            let (avcc_data, sps_list, pps_list) = annexb_to_avcc(&annexb);
            if let Some(s) = sps_list.into_iter().next() {
                self.sps = s;
            }
            if let Some(p) = pps_list.into_iter().next() {
                self.pps = p;
            }
            if avcc_data.is_empty() {
                return None;
            }
            Some(EncodedVideoPacket {
                avcc_data,
                keyframe,
                duration_ticks,
                pts_ticks,
            })
        }
    }

    impl VideoEncoder for MfH264Encoder {
        fn encode_yuv(
            &mut self,
            yuv: &YuvPlanes,
            pts_ticks: i64,
            duration_ticks: u32,
        ) -> Result<Vec<EncodedVideoPacket>, String> {
            let y_len = (self.width as usize) * (self.height as usize);
            let len = y_len + y_len / 2;
            if yuv.y.len() < y_len || yuv.u.len() < y_len / 4 || yuv.v.len() < y_len / 4 {
                return Err("the picture is smaller than the encoder's size".to_owned());
            }

            // SAFETY: Creating Media Foundation input sample and buffer.
            let sample = unsafe { MFCreateSample() }.map_err(|e| format!("MFCreateSample: {e}"))?;
            // SAFETY: Allocating NV12 input buffer.
            let buf = unsafe { MFCreateMemoryBuffer(len as u32) }
                .map_err(|e| format!("MFCreateMemoryBuffer: {e}"))?;

            let mut dst_ptr: *mut u8 = ptr::null_mut();
            // SAFETY: Locking newly created buffer; paired with `Unlock`.
            unsafe { buf.Lock(&mut dst_ptr, None, None) }.map_err(|e| format!("Lock: {e}"))?;
            if dst_ptr.is_null() {
                return Err("Lock: no memory".to_owned());
            }
            // SAFETY: The locked buffer was allocated with `len` bytes, which are only used here.
            let nv12 = unsafe { std::slice::from_raw_parts_mut(dst_ptr, len) };
            let (luma, chroma) = nv12.split_at_mut(y_len);
            luma.copy_from_slice(&yuv.y[..y_len]);
            for ((uv, &u), &v) in chroma.as_chunks_mut::<2>().0.iter_mut().zip(&yuv.u).zip(&yuv.v) {
                *uv = [u, v];
            }
            // SAFETY: Paired with `Lock`, after which `nv12` is not used any more. The rest are
            // calls on interfaces made above.
            unsafe {
                buf.Unlock().map_err(|e| format!("Unlock: {e}"))?;
                buf.SetCurrentLength(len as u32)
                    .map_err(|e| format!("SetCurrentLength: {e}"))?;
                sample.AddBuffer(&buf).map_err(|e| format!("AddBuffer: {e}"))?;
                let pts_100ns = (pts_ticks * 1000) / 9;
                let dur_100ns = (i64::from(duration_ticks) * 1000) / 9;
                sample.SetSampleTime(pts_100ns).map_err(|e| format!("SetSampleTime: {e}"))?;
                sample.SetSampleDuration(dur_100ns).map_err(|e| format!("SetSampleDuration: {e}"))?;
            }

            let mut packets = Vec::new();
            // SAFETY: Submitting input sample to configured MFT.
            if let Err(err) = unsafe { self.transform.ProcessInput(0, &sample, 0) } {
                if err.code() != MF_E_NOTACCEPTING {
                    return Err(format!("MFT ProcessInput: {err}"));
                }
                // Full: take out what is finished, then hand the picture in again.
                packets = self.drain_output(duration_ticks);
                // SAFETY: As above.
                unsafe { self.transform.ProcessInput(0, &sample, 0) }
                    .map_err(|e| format!("MFT ProcessInput: {e}"))?;
            }
            packets.extend(self.drain_output(duration_ticks));

            // The clip's file lists pictures in the order they are shown.
            for p in &packets {
                if p.pts_ticks < self.last_pts {
                    MF_REORDERS.store(true, Ordering::Relaxed);
                    return Err("the encoder reordered pictures".to_owned());
                }
                self.last_pts = p.pts_ticks;
            }
            Ok(packets)
        }

        fn flush(&mut self, duration_ticks: u32) -> Vec<EncodedVideoPacket> {
            // SAFETY: Sending end-of-stream and drain commands to valid MFT.
            unsafe {
                let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
                let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
            }
            self.drain_output(duration_ticks)
        }

        fn sps_pps(&self) -> (Vec<u8>, Vec<u8>) {
            (self.sps.clone(), self.pps.clone())
        }

        fn backend_name(&self) -> &'static str {
            "mf-h264"
        }

        fn pictures_at_once(&self) -> Option<u32> {
            Some(self.at_once)
        }
    }

    /// By itself, the encoder works on a picture for each thread of the processor. At 4K each takes
    /// 80 MB, 1.3 GB in all with 16 threads. On one picture at a time it uses all threads too, with
    /// slightly better quality, but is up to a third slower.
    fn work_on_at_once(transform: &IMFTransform, pictures: u32) {
        let Ok(codec) = transform.cast::<ICodecAPI>() else {
            return;
        };
        // SAFETY: `codec` is a valid interface and the arguments outlive the calls.
        let result = unsafe {
            if pictures > 1 {
                codec.SetValue(&CODECAPI_AVEncNumWorkerThreads, &VARIANT::from(pictures))
            } else {
                codec.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true))
            }
        };
        if let Err(err) = result {
            log::warn!("H264 encoder did not accept working on {pictures} pictures at once: {err}");
        }
    }

    fn configure_mft_types(
        transform: &IMFTransform,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
    ) -> Result<(), String> {
        let frame_size = (u64::from(width) << 32) | u64::from(height);
        let frame_rate = (u64::from(fps.max(1)) << 32) | 1u64;

        // One keyframe a second. The replay buffer can only drop whole keyframe groups, so an encoder
        // left to choose its own (possibly very long) group would keep old video in memory.
        // No B-pictures either: they arrive out of order, and showing them as they arrive makes motion
        // jump back and forth.
        if let Ok(codec) = transform.cast::<ICodecAPI>() {
            // SAFETY: `codec` is a valid interface and both arguments outlive the call.
            if let Err(err) = unsafe {
                codec.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(fps.max(1)))
            } {
                log::warn!("H264 encoder did not accept a keyframe interval: {err}");
            }
            // SAFETY: As above.
            if let Err(err) = unsafe {
                codec.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32))
            } {
                log::warn!("H264 encoder did not accept a B-picture count: {err}");
            }
        }

        // SAFETY: Creating Media Foundation output media type.
        let out_type = unsafe { MFCreateMediaType() }.map_err(|e| format!("MFCreateMediaType: {e}"))?;
        // SAFETY: Setting standard video attributes on output `IMFMediaType`.
        unsafe {
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
            out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(|e| e.to_string())?;
            out_type
                .SetUINT32(&MF_MT_AVG_BITRATE, bitrate_kbps.saturating_mul(1000))
                .map_err(|e| e.to_string())?;
            out_type
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(|e| e.to_string())?;
            out_type.SetUINT64(&MF_MT_FRAME_SIZE, frame_size).map_err(|e| e.to_string())?;
            out_type.SetUINT64(&MF_MT_FRAME_RATE, frame_rate).map_err(|e| e.to_string())?;
            let _ = out_type.SetUINT32(&MF_MT_MAX_KEYFRAME_SPACING, fps.max(1));
            // The Baseline profile has no B-pictures at all.
            let profile = if MF_REORDERS.load(Ordering::Relaxed) {
                eAVEncH264VProfile_Base
            } else {
                eAVEncH264VProfile_High
            };
            let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, profile.0 as u32);
            transform.SetOutputType(0, &out_type, 0).map_err(|e| format!("SetOutputType: {e}"))?;
        }

        // SAFETY: Creating Media Foundation input media type (NV12).
        let in_type = unsafe { MFCreateMediaType() }.map_err(|e| format!("MFCreateMediaType: {e}"))?;
        // SAFETY: Setting NV12 attributes on input `IMFMediaType`.
        unsafe {
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(|e| e.to_string())?;
            in_type
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(|e| e.to_string())?;
            in_type.SetUINT64(&MF_MT_FRAME_SIZE, frame_size).map_err(|e| e.to_string())?;
            in_type.SetUINT64(&MF_MT_FRAME_RATE, frame_rate).map_err(|e| e.to_string())?;
            transform.SetInputType(0, &in_type, 0).map_err(|e| format!("SetInputType: {e}"))?;
        }
        Ok(())
    }

    fn contains_idr_nal(annexb: &[u8]) -> bool {
        let mut i = 0usize;
        while i + 4 < annexb.len() {
            if annexb[i] == 0 && annexb[i + 1] == 0 {
                let start = if annexb[i + 2] == 1 {
                    Some(i + 3)
                } else if annexb[i + 2] == 0 && annexb[i + 3] == 1 && i + 4 < annexb.len() {
                    Some(i + 4)
                } else {
                    None
                };
                if let Some(nal_pos) = start && (annexb[nal_pos] & 0x1F) == 5 {
                    return true;
                }
            }
            i += 1;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::{BgraScaler, BgraView, CraftH264Encoder, VideoEncoder, YuvPlanes};

    #[cfg(windows)]
    #[test]
    fn media_foundation_encoder_emits_a_keyframe_every_second() {
        let (w, h, fps) = (640u32, 360u32, 30u32);
        for at_once in [1, 4] {
            let Ok(mut enc) = super::win::MfH264Encoder::new(w, h, fps, 4_000, at_once) else {
                eprintln!("Media Foundation H264 is not available here; nothing to check");
                return;
            };
            let mut packets = Vec::new();
            for i in 0..fps * 5 {
                let mut yuv = super::blank_yuv(w, h);
                yuv.y.fill((i % 200) as u8 + 20);
                packets.extend(enc.encode_yuv(&yuv, i64::from(i) * 3_000, 3_000).expect("encode"));
                let held_back = i as usize + 1 - packets.len();
                assert!(held_back <= at_once as usize, "{held_back} pictures with {at_once} at once");
            }
            packets.extend(enc.flush(3_000));
            let keyframes = packets.iter().filter(|p| p.keyframe).count();
            assert!(keyframes >= 4, "{keyframes} keyframes in {} packets", packets.len());
            assert_eq!(packets.len(), (fps * 5) as usize);
            assert!(packets.is_sorted_by_key(|p| p.pts_ticks), "pictures come out in the order shown");
        }
    }

    fn view(data: &[u8], width: u32, height: u32) -> BgraView<'_> {
        BgraView { width, height, pitch: data.len() / height as usize, data }
    }

    fn converted(data: &[u8], (width, height): (u32, u32), to: (u32, u32)) -> YuvPlanes {
        let mut out = YuvPlanes::default();
        BgraScaler::default().convert(view(data, width, height), to, &mut out);
        out
    }

    #[test]
    fn colors_convert_to_bt709_video_range() {
        let yuv = |b: u8, g: u8, r: u8| {
            let p = converted(&[b, g, r, 255].repeat(16), (4, 4), (4, 4));
            [p.y[5], p.u[1], p.v[1]]
        };
        assert_eq!(yuv(0, 0, 0), [16, 128, 128]);
        assert_eq!(yuv(255, 255, 255), [235, 128, 128]);
        assert_eq!(yuv(0, 0, 255), [63, 103, 240]);
        assert_eq!(yuv(255, 0, 0), [32, 240, 118]);
    }

    /// Every size takes its pixels from the same places, whichever way it is computed.
    #[test]
    fn scaling_takes_the_nearest_pixel_and_skips_the_end_of_rows() {
        let (sw, sh) = (90u32, 60u32);
        let pitch = sw as usize * 4 + 24;
        let mut data = vec![255u8; pitch * sh as usize];
        for y in 0..sh as usize {
            for x in 0..sw as usize {
                let pixel = [(x * 2) as u8, (y * 4) as u8, (x + y) as u8, 0];
                data[y * pitch + x * 4..][..4].copy_from_slice(&pixel);
            }
        }
        let mut scaler = BgraScaler::default();
        let mut out = YuvPlanes::default();
        for (w, h) in [(90, 60), (44, 30), (134, 90), (180, 60), (90, 120), (60, 80), (90, 60)] {
            scaler.convert(view(&data, sw, sh), (w, h), &mut out);
            assert_eq!((out.width, out.height), (w, h));
            for y in 0..h {
                for x in 0..w {
                    let at = (y * sh / h) as usize * pitch + (x * sw / w) as usize * 4;
                    let one = converted(&data[at..at + 4].repeat(4), (2, 2), (2, 2));
                    assert_eq!(out.y[(y * w + x) as usize], one.y[0], "luma at {x},{y} of {w}x{h}");
                    if x % 2 == 0 && y % 2 == 0 {
                        let c = (y / 2 * (w / 2) + x / 2) as usize;
                        assert_eq!((out.u[c], out.v[c]), (one.u[0], one.v[0]), "color at {x},{y} of {w}x{h}");
                    }
                }
            }
        }
        // A picture with rows missing becomes black.
        scaler.convert(view(&data[..pitch * 30], sw, 30), (90, 60), &mut out);
        assert!(out.y.iter().any(|&y| y != 16));
        scaler.convert(BgraView { height: 60, ..view(&data[..pitch * 30], sw, 30) }, (90, 60), &mut out);
        assert!(out.y.iter().all(|&y| y == 16));
    }

    #[test]
    fn a_still_has_the_colors_and_shape_of_the_screen() {
        // The left half red, the right half light blue, on an ultrawide screen.
        let row: Vec<u8> = [0, 0, 255, 255].repeat(172).into_iter().chain([240, 200, 40, 255].repeat(172)).collect();
        let planes = converted(&row.repeat(144), (344, 144), (3440, 1440));
        let (w, h, rgb) = planes.still(640, 360);
        assert_eq!((w, h, rgb.len()), (640, 268, 640 * 268 * 3));
        let close = |at: usize, color: [u8; 3]| {
            rgb[at * 3..][..3].iter().zip(color).all(|(&a, b)| a.abs_diff(b) <= 3)
        };
        assert!(close(640 * 100 + 50, [255, 0, 0]), "{:?}", &rgb[(640 * 100 + 50) * 3..][..3]);
        assert!(close(640 * 200 + 600, [40, 200, 240]));

        let small = planes.resized(1280, 720);
        assert_eq!((small.y.len(), small.u.len()), (1280 * 720, 640 * 360));
        assert_eq!((small.y[0], small.u[0], small.v[0]), (planes.y[0], planes.u[0], planes.v[0]));
        assert_eq!(small.y.last(), planes.y.last());
    }

    #[test]
    fn scaler_and_craft_h264_encoder_produce_keyframe_and_avcc() {
        let src_w = 160u32;
        let src_h = 90u32;
        let mut bgra = vec![0u8; (src_w * src_h * 4) as usize];
        for y in 0..src_h as usize {
            for x in 0..src_w as usize {
                let i = (y * src_w as usize + x) * 4;
                bgra[i] = ((x * 2) % 255) as u8;
                bgra[i + 1] = ((y * 2) % 255) as u8;
                bgra[i + 2] = 200;
                bgra[i + 3] = 255;
            }
        }

        let yuv = converted(&bgra, (src_w, src_h), (128, 72));
        assert_eq!(yuv.y.len(), 128 * 72);

        let mut enc = CraftH264Encoder::new(128, 72, 30, 4_000).expect("init craft h264");
        let mut pkts = enc.encode_yuv(&yuv, 0, 3_000).expect("encode frame 0");
        pkts.extend(enc.encode_yuv(&yuv, 3_000, 3_000).expect("encode frame 1"));
        pkts.extend(enc.flush(3_000));

        assert!(!pkts.is_empty());
        assert!(pkts.iter().any(|p| p.keyframe));
        let (sps, pps) = enc.sps_pps();
        assert!(!sps.is_empty());
        assert!(!pps.is_empty());
    }
}
