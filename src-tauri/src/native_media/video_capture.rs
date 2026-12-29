//! Continuous Windows Graphics Capture (WGC) with GPU D3D11 `BGRA -> NV12`
//! conversion (BT.709 color space, even-aligned dimensions, zero CPU copy on
//! the hot path).
//!
//! Designed for Phase 3 zero-copy handoff into Media Foundation Hardware MFT
//! (`ID3D11Texture2D` NV12 surface). A single-slot `LatestFrameSlot` drops
//! stale frames when the consumer falls behind so latency never accumulates.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Scale `(src_w, src_h)` down to fit within optional `(max_w, max_h)` without
/// upscaling, preserving aspect ratio, and always aligning both output width
/// and height down to even integers (`>= 2`) required by NV12 & H.264/AV1/VP9.
pub fn align_even_dimensions(
    src_w: u32,
    src_h: u32,
    max_w: Option<u32>,
    max_h: Option<u32>,
) -> (u32, u32) {
    let sw = src_w.max(2) as f64;
    let sh = src_h.max(2) as f64;
    let mut scale = 1.0f64;
    if let Some(mw) = max_w {
        if mw >= 2 {
            scale = scale.min(mw as f64 / sw);
        }
    }
    if let Some(mh) = max_h {
        if mh >= 2 {
            scale = scale.min(mh as f64 / sh);
        }
    }
    let scaled_w = (sw * scale).round().max(2.0) as u32;
    let scaled_h = (sh * scale).round().max(2.0) as u32;
    ((scaled_w & !1).max(2), (scaled_h & !1).max(2))
}

/// Result of waiting for the next captured video frame.
#[derive(Debug)]
pub enum FrameRecv<T> {
    Frame(T),
    Timeout,
    Closed,
}

/// Deadline-accumulating capture frame pacer tolerant of DWM VSync jitter (Y1).
///
/// A rigid `elapsed < 16.666ms` check drops 60 Hz frames arriving at 15.8–16.5 ms
/// and causes stuttering. Accepting frames slightly early (~16% tolerance,
/// capped at 2.5 ms) keeps 60 Hz steady while still pacing 120/144 Hz cleanly.
pub struct FramePacer {
    period: Duration,
    early_tol: Duration,
    next_deadline: Option<std::time::Instant>,
}

impl FramePacer {
    pub fn new(max_fps: u32) -> Self {
        let period = Duration::from_secs_f64(1.0 / (max_fps.clamp(1, 120) as f64));
        let early_tol = (period / 6).min(Duration::from_micros(2_500));
        Self {
            period,
            early_tol,
            next_deadline: None,
        }
    }

    pub fn should_emit(&mut self, now: std::time::Instant) -> bool {
        let Some(mut deadline) = self.next_deadline else {
            self.next_deadline = Some(now + self.period);
            return true;
        };
        if now + self.early_tol < deadline {
            return false;
        }
        deadline += self.period;
        // Snap forward after idle/minimized pauses so resumption never bursts.
        if now > deadline + self.period {
            deadline = now + self.period;
        }
        self.next_deadline = Some(deadline);
        true
    }
}

/// Single-slot low-latency frame handoff. Pushing a new frame overwrites any
/// unread older frame and increments `dropped_frames` so stale frames never
/// queue up behind a slower encoder.
pub struct LatestFrameSlot<T> {
    slot: Mutex<Option<T>>,
    cvar: Condvar,
    closed: AtomicBool,
    dropped_frames: AtomicU64,
}

impl<T> LatestFrameSlot<T> {
    pub fn new() -> Self {
        Self {
            slot: Mutex::new(None),
            cvar: Condvar::new(),
            closed: AtomicBool::new(false),
            dropped_frames: AtomicU64::new(0),
        }
    }

    pub fn push(&self, item: T) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut guard) = self.slot.lock() {
            if guard.replace(item).is_some() {
                self.dropped_frames.fetch_add(1, Ordering::Relaxed);
            }
            self.cvar.notify_one();
        }
    }

    pub fn recv_timeout(&self, timeout: Duration) -> FrameRecv<T> {
        let Ok(mut guard) = self.slot.lock() else {
            return FrameRecv::Closed;
        };
        if let Some(item) = guard.take() {
            return FrameRecv::Frame(item);
        }
        if self.closed.load(Ordering::Acquire) {
            return FrameRecv::Closed;
        }
        match self.cvar.wait_timeout(guard, timeout) {
            Ok((mut g, _)) => {
                if let Some(item) = g.take() {
                    FrameRecv::Frame(item)
                } else if self.closed.load(Ordering::Acquire) {
                    FrameRecv::Closed
                } else {
                    FrameRecv::Timeout
                }
            }
            Err(_) => FrameRecv::Closed,
        }
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        if let Ok(mut guard) = self.slot.lock() {
            guard.take();
            self.cvar.notify_all();
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub fn dropped_frames(&self) -> u64 {
        self.dropped_frames.load(Ordering::Relaxed)
    }
}

impl<T> Default for LatestFrameSlot<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone)]
pub struct VideoCaptureConfig {
    /// `"monitor:0x..."` or `"window:0x..."` produced by `sources::list_capture_sources`.
    pub source_id: String,
    pub max_width: Option<u32>,
    pub max_height: Option<u32>,
    pub max_fps: u32,
    pub capture_cursor: bool,
}

#[derive(Debug, Clone, Default)]
pub struct VideoCaptureStats {
    pub captured_frames: u64,
    pub dropped_frames: u64,
    pub resize_count: u64,
    pub width: u32,
    pub height: u32,
    pub closed_by_source: bool,
    pub device_lost: bool,
    pub paused_minimized: bool,
    pub hdr_active: bool,
}

/// GPU-resident NV12 video frame converted by `ID3D11VideoProcessor` (BT.709).
pub struct CapturedNv12Frame {
    pub width: u32,
    pub height: u32,
    pub pts_us: i64,
    pub sequence: u64,
    #[cfg(windows)]
    pub texture: windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    #[cfg(windows)]
    device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    #[cfg(windows)]
    context: windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
}

// D3D11 device/context has `SetMultithreadProtected(true)` enabled on creation.
#[cfg(windows)]
unsafe impl Send for CapturedNv12Frame {}

impl CapturedNv12Frame {
    #[cfg(windows)]
    pub(crate) fn device_ref(&self) -> &windows::Win32::Graphics::Direct3D11::ID3D11Device {
        &self.device
    }

    #[cfg(windows)]
    pub(crate) fn context_ref(&self) -> &windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext {
        &self.context
    }

    /// Read contiguous NV12 bytes (Y plane `w*h` + interleaved UV plane `w*h/2`)
    /// into CPU memory for verification tests or software fallback encoders.
    #[cfg(windows)]
    pub fn read_nv12_bytes(&self) -> Option<Vec<u8>> {
        use windows::Win32::Graphics::Direct3D11::{
            ID3D11Texture2D, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
            D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12;

        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 || (w & 1) != 0 || (h & 1) != 0 {
            return None;
        }

        unsafe {
            let staging_desc = D3D11_TEXTURE2D_DESC {
                Width: self.width,
                Height: self.height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging: Option<ID3D11Texture2D> = None;
            self.device
                .CreateTexture2D(&staging_desc, None, Some(&mut staging))
                .ok()?;
            let staging = staging?;
            self.context.CopyResource(&staging, &self.texture);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .ok()?;

            let pitch = mapped.RowPitch as usize;
            let result = if !mapped.pData.is_null() && pitch >= w {
                let y_size = w * h;
                let uv_rows = h / 2;
                let uv_size = w * uv_rows;
                let total_src = pitch.checked_mul(h + uv_rows)?;
                let src = std::slice::from_raw_parts(mapped.pData as *const u8, total_src);
                let mut out = Vec::with_capacity(y_size + uv_size);
                for row in 0..h {
                    let off = row * pitch;
                    out.extend_from_slice(&src[off..off + w]);
                }
                for row in 0..uv_rows {
                    let off = (h + row) * pitch;
                    out.extend_from_slice(&src[off..off + w]);
                }
                Some(out)
            } else {
                None
            };
            self.context.Unmap(&staging, 0);
            result
        }
    }
}

/// Parse `"monitor:0x..."` or `"window:0x..."` handle IDs.
pub fn parse_source_id(id: &str) -> Option<(bool, usize)> {
    if let Some(hex) = id.strip_prefix("monitor:0x").or_else(|| id.strip_prefix("monitor:")) {
        let val = usize::from_str_radix(hex.trim_start_matches("0x"), 16).ok()?;
        return (val != 0).then_some((true, val));
    }
    if let Some(hex) = id.strip_prefix("window:0x").or_else(|| id.strip_prefix("window:")) {
        let val = usize::from_str_radix(hex.trim_start_matches("0x"), 16).ok()?;
        return (val != 0).then_some((false, val));
    }
    None
}

/// Active continuous WGC capture session producing GPU BT.709 NV12 frames.
pub struct WgcVideoCaptureSession {
    slot: Arc<LatestFrameSlot<CapturedNv12Frame>>,
    #[cfg(windows)]
    inner: Option<win_impl::WinCaptureInner>,
    #[cfg(not(windows))]
    _phantom: (),
}

impl WgcVideoCaptureSession {
    pub fn start(config: VideoCaptureConfig) -> Result<Self, String> {
        #[cfg(windows)]
        {
            let slot = Arc::new(LatestFrameSlot::new());
            let inner = win_impl::WinCaptureInner::start(config, Arc::clone(&slot))?;
            Ok(Self {
                slot,
                inner: Some(inner),
            })
        }
        #[cfg(not(windows))]
        {
            let _ = config;
            Err("WGC video capture is only supported on Windows".to_string())
        }
    }

    pub fn recv_frame_timeout(&self, timeout: Duration) -> FrameRecv<CapturedNv12Frame> {
        self.slot.recv_timeout(timeout)
    }

    pub fn slot_close_handle(&self) -> Arc<LatestFrameSlot<CapturedNv12Frame>> {
        Arc::clone(&self.slot)
    }

    pub fn is_device_lost(&self) -> bool {
        #[cfg(windows)]
        {
            if let Some(ref inner) = self.inner {
                return inner.is_device_lost();
            }
        }
        false
    }

    pub fn is_paused_minimized(&self) -> bool {
        #[cfg(windows)]
        {
            if let Some(ref inner) = self.inner {
                return inner.is_paused_minimized();
            }
        }
        false
    }

    pub fn stats(&self) -> VideoCaptureStats {
        #[cfg(windows)]
        {
            if let Some(ref inner) = self.inner {
                return inner.stats(&self.slot);
            }
        }
        VideoCaptureStats::default()
    }

    pub fn stop(&mut self) {
        self.slot.close();
        #[cfg(windows)]
        {
            if let Some(mut inner) = self.inner.take() {
                inner.shutdown();
            }
        }
    }
}

impl Drop for WgcVideoCaptureSession {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
pub use win_impl::GpuNv12Downscaler;

#[cfg(not(windows))]
pub struct GpuNv12Downscaler;

#[cfg(not(windows))]
impl GpuNv12Downscaler {
    pub fn new(
        _src_frame: &CapturedNv12Frame,
        _max_width: u32,
        _max_height: u32,
        _fps: u32,
    ) -> Result<Self, String> {
        Err("GPU NV12 downscaler is only supported on Windows".to_string())
    }
    pub fn output_dims(&self) -> (u32, u32) {
        (0, 0)
    }
    pub fn input_dims(&self) -> (u32, u32) {
        (0, 0)
    }
    pub fn downscale(&mut self, _src: &CapturedNv12Frame) -> Result<CapturedNv12Frame, String> {
        Err("GPU NV12 downscaler is only supported on Windows".to_string())
    }
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::time::Instant;
    use windows::core::Interface;
    use windows::Foundation::TypedEventHandler;
    use windows::Graphics::Capture::{
        Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
    };
    use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
    use windows::Graphics::DirectX::DirectXPixelFormat;
    use windows::Graphics::SizeInt32;
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
        ID3D11VideoContext, ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor,
        ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
        ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
        D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
        D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        D3D11_VIDEO_PROCESSOR_COLOR_SPACE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
        D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT, D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT,
        D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
        D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_STREAM,
        D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
        D3D11_VPOV_DIMENSION_TEXTURE2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
        DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709, DXGI_FORMAT_NV12,
        DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIDevice, IDXGIDevice3, IDXGIOutput6};
    use windows::Win32::Graphics::Gdi::{MonitorFromWindow, HMONITOR, MONITOR_DEFAULTTONEAREST};
    use windows::Win32::UI::WindowsAndMessaging::IsIconic;
    use windows::Win32::System::WinRT::Direct3D11::{
        CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
    };
    use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

    // D3D11_VIDEO_PROCESSOR_COLOR_SPACE bitfield constants:
    // bit 0: Usage (0 = playback)
    // bit 1: RGB_Range (0 = full 0..255)
    // bit 2: YCbCr_Matrix (1 = BT.709)
    // bits 4..=5: Nominal_Range (1 = 16..235 studio/video, 2 = 0..255 full)
    const CS_RGB_FULL_BT709: u32 = (1 << 2) | (2 << 4);
    const CS_NV12_VIDEO_BT709: u32 = (1 << 2) | (1 << 4);
    const NV12_POOL_SIZE: usize = 8;

    struct SharedStats {
        captured_frames: AtomicU64,
        resize_count: AtomicU64,
        width: AtomicU64,
        height: AtomicU64,
        closed_by_source: AtomicBool,
        device_lost: AtomicBool,
        paused_minimized: AtomicBool,
        hdr_active: AtomicBool,
    }

    pub(super) fn detect_source_hdr(
        device: &ID3D11Device,
        is_monitor: bool,
        raw_handle: usize,
    ) -> bool {
        unsafe {
            let target_mon = if is_monitor {
                HMONITOR(raw_handle as *mut _)
            } else {
                MonitorFromWindow(HWND(raw_handle as *mut _), MONITOR_DEFAULTTONEAREST)
            };
            if target_mon.is_invalid() {
                return false;
            }
            let Ok(dxgi_dev) = device.cast::<IDXGIDevice>() else {
                return false;
            };
            let Ok(adapter): Result<IDXGIAdapter, _> = dxgi_dev.GetAdapter() else {
                return false;
            };
            let mut idx = 0u32;
            while let Ok(output) = adapter.EnumOutputs(idx) {
                idx += 1;
                if let Ok(desc) = output.GetDesc() {
                    if desc.Monitor == target_mon {
                        if let Ok(out6) = output.cast::<IDXGIOutput6>() {
                            if let Ok(desc1) = out6.GetDesc1() {
                                return desc1.ColorSpace
                                    == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
                            }
                        }
                        return false;
                    }
                }
            }
            false
        }
    }

    pub(super) fn check_hdr_vp_support(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        in_w: u32,
        in_h: u32,
        out_w: u32,
        out_h: u32,
        fps: u32,
    ) -> bool {
        let Ok(video_device) = device.cast::<ID3D11VideoDevice>() else {
            return false;
        };
        if context.cast::<ID3D11VideoContext1>().is_err() {
            return false;
        }
        let fps_num = fps.max(1);
        unsafe {
            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: DXGI_RATIONAL {
                    Numerator: fps_num,
                    Denominator: 1,
                },
                InputWidth: in_w.max(2),
                InputHeight: in_h.max(2),
                OutputFrameRate: DXGI_RATIONAL {
                    Numerator: fps_num,
                    Denominator: 1,
                },
                OutputWidth: out_w.max(2),
                OutputHeight: out_h.max(2),
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let Ok(enumerator) = video_device.CreateVideoProcessorEnumerator(&desc) else {
                return false;
            };
            let in_flags = enumerator
                .CheckVideoProcessorFormat(DXGI_FORMAT_R16G16B16A16_FLOAT)
                .unwrap_or(0);
            let out_flags = enumerator
                .CheckVideoProcessorFormat(DXGI_FORMAT_NV12)
                .unwrap_or(0);
            let in_ok = (in_flags & (D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT.0 as u32)) != 0;
            let out_ok = (out_flags & (D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT.0 as u32)) != 0;
            in_ok && out_ok
        }
    }

    struct BgraToNv12Processor {
        video_device: ID3D11VideoDevice,
        video_context: ID3D11VideoContext,
        enumerator: ID3D11VideoProcessorEnumerator,
        processor: ID3D11VideoProcessor,
        in_w: u32,
        in_h: u32,
        out_w: u32,
        out_h: u32,
        use_hdr_float: bool,
        nv12_ring: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
        ring_idx: usize,
    }

    impl BgraToNv12Processor {
        fn new(
            device: &ID3D11Device,
            context: &ID3D11DeviceContext,
            in_w: u32,
            in_h: u32,
            out_w: u32,
            out_h: u32,
            fps: u32,
            use_hdr_float: bool,
        ) -> Result<Self, String> {
            let video_device: ID3D11VideoDevice = device
                .cast()
                .map_err(|e| format!("ID3D11VideoDevice unavailable: {e}"))?;
            let video_context: ID3D11VideoContext = context
                .cast()
                .map_err(|e| format!("ID3D11VideoContext unavailable: {e}"))?;
            let fps_num = fps.max(1);

            unsafe {
                let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                    InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                    InputFrameRate: DXGI_RATIONAL {
                        Numerator: fps_num,
                        Denominator: 1,
                    },
                    InputWidth: in_w.max(2),
                    InputHeight: in_h.max(2),
                    OutputFrameRate: DXGI_RATIONAL {
                        Numerator: fps_num,
                        Denominator: 1,
                    },
                    OutputWidth: out_w,
                    OutputHeight: out_h,
                    Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
                };
                let enumerator = video_device
                    .CreateVideoProcessorEnumerator(&desc)
                    .map_err(|e| format!("CreateVideoProcessorEnumerator failed: {e}"))?;
                let processor = video_device
                    .CreateVideoProcessor(&enumerator, 0)
                    .map_err(|e| format!("CreateVideoProcessor failed: {e}"))?;

                if use_hdr_float {
                    let vc1: ID3D11VideoContext1 = video_context
                        .cast()
                        .map_err(|e| format!("ID3D11VideoContext1 unavailable: {e}"))?;
                    vc1.VideoProcessorSetStreamColorSpace1(
                        &processor,
                        0,
                        DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709,
                    );
                    vc1.VideoProcessorSetOutputColorSpace1(
                        &processor,
                        DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
                    );
                } else {
                    // Exact untouched SDR BT.709 color space path.
                    let src_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                        _bitfield: CS_RGB_FULL_BT709,
                    };
                    let dst_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                        _bitfield: CS_NV12_VIDEO_BT709,
                    };
                    video_context.VideoProcessorSetStreamColorSpace(&processor, 0, &src_cs);
                    video_context.VideoProcessorSetOutputColorSpace(&processor, &dst_cs);
                }
                video_context.VideoProcessorSetStreamFrameFormat(
                    &processor,
                    0,
                    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                );
                let src_rect = RECT {
                    left: 0,
                    top: 0,
                    right: in_w as i32,
                    bottom: in_h as i32,
                };
                let dst_rect = RECT {
                    left: 0,
                    top: 0,
                    right: out_w as i32,
                    bottom: out_h as i32,
                };
                video_context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&src_rect));
                video_context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dst_rect));
                video_context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&dst_rect));

                let mut nv12_ring = Vec::with_capacity(NV12_POOL_SIZE);
                for _ in 0..NV12_POOL_SIZE {
                    let tex_desc = D3D11_TEXTURE2D_DESC {
                        Width: out_w,
                        Height: out_h,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_NV12,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
                        CPUAccessFlags: 0,
                        MiscFlags: 0,
                    };
                    let mut tex: Option<ID3D11Texture2D> = None;
                    device
                        .CreateTexture2D(&tex_desc, None, Some(&mut tex))
                        .map_err(|e| format!("NV12 output CreateTexture2D failed: {e}"))?;
                    let tex = tex.ok_or("NV12 output texture missing")?;
                    let out_view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                        ..Default::default()
                    };
                    let mut out_view: Option<ID3D11VideoProcessorOutputView> = None;
                    video_device
                        .CreateVideoProcessorOutputView(&tex, &enumerator, &out_view_desc, Some(&mut out_view))
                        .map_err(|e| format!("CreateVideoProcessorOutputView failed: {e}"))?;
                    let out_view = out_view.ok_or("NV12 output view missing")?;
                    nv12_ring.push((tex, out_view));
                }

                Ok(Self {
                    video_device,
                    video_context,
                    enumerator,
                    processor,
                    in_w,
                    in_h,
                    out_w,
                    out_h,
                    use_hdr_float,
                    nv12_ring,
                    ring_idx: 0,
                })
            }
        }

        fn convert(&mut self, input_tex: &ID3D11Texture2D) -> Result<ID3D11Texture2D, String> {
            let (out_tex, out_view) = &self.nv12_ring[self.ring_idx];
            self.ring_idx = (self.ring_idx + 1) % self.nv12_ring.len();

            unsafe {
                let in_view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    FourCC: 0,
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0::default(),
                };
                let mut in_view: Option<ID3D11VideoProcessorInputView> = None;
                self.video_device
                    .CreateVideoProcessorInputView(
                        input_tex,
                        &self.enumerator,
                        &in_view_desc,
                        Some(&mut in_view),
                    )
                    .map_err(|e| format!("CreateVideoProcessorInputView failed: {e}"))?;
                let in_view = in_view.ok_or("BGRA input view missing")?;

                let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                    Enable: true.into(),
                    pInputSurface: std::mem::ManuallyDrop::new(Some(in_view)),
                    ..Default::default()
                }];
                let hr = self.video_context.VideoProcessorBlt(&self.processor, out_view, 0, &streams);
                // Drop input view reference explicitly after Blt.
                std::mem::ManuallyDrop::drop(&mut streams[0].pInputSurface);
                hr.map_err(|e| format!("VideoProcessorBlt failed: {e}"))?;
                Ok(out_tex.clone())
            }
        }
    }

    /// Pure GPU `ID3D11VideoProcessor` downscaler (`NV12 -> NV12`, BT.709) reusing
    /// the primary capture frame's `ID3D11Device` / `ID3D11DeviceContext` so secondary
    /// spatial layers (`720p30` / `480p30`) never touch CPU RAM.
    pub struct GpuNv12Downscaler {
        video_device: ID3D11VideoDevice,
        video_context: ID3D11VideoContext,
        enumerator: ID3D11VideoProcessorEnumerator,
        processor: ID3D11VideoProcessor,
        in_w: u32,
        in_h: u32,
        out_w: u32,
        out_h: u32,
        nv12_ring: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
        ring_idx: usize,
    }

    // Single-owner on the video publisher thread; D3D11 multithread protection is enabled.
    unsafe impl Send for GpuNv12Downscaler {}

    impl GpuNv12Downscaler {
        pub fn new(
            src_frame: &CapturedNv12Frame,
            max_width: u32,
            max_height: u32,
            fps: u32,
        ) -> Result<Self, String> {
            let device = src_frame.device_ref();
            let context = src_frame.context_ref();
            let in_w = src_frame.width.max(2) & !1;
            let in_h = src_frame.height.max(2) & !1;
            let (out_w, out_h) = align_even_dimensions(in_w, in_h, Some(max_width), Some(max_height));

            let video_device: ID3D11VideoDevice = device
                .cast()
                .map_err(|e| format!("ID3D11VideoDevice unavailable: {e}"))?;
            let video_context: ID3D11VideoContext = context
                .cast()
                .map_err(|e| format!("ID3D11VideoContext unavailable: {e}"))?;
            let fps_num = fps.max(1);

            unsafe {
                let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                    InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                    InputFrameRate: DXGI_RATIONAL {
                        Numerator: fps_num,
                        Denominator: 1,
                    },
                    InputWidth: in_w,
                    InputHeight: in_h,
                    OutputFrameRate: DXGI_RATIONAL {
                        Numerator: fps_num,
                        Denominator: 1,
                    },
                    OutputWidth: out_w,
                    OutputHeight: out_h,
                    Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
                };
                let enumerator = video_device
                    .CreateVideoProcessorEnumerator(&desc)
                    .map_err(|e| format!("Downscaler enumerator failed: {e}"))?;
                let processor = video_device
                    .CreateVideoProcessor(&enumerator, 0)
                    .map_err(|e| format!("Downscaler processor failed: {e}"))?;

                let cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                    _bitfield: CS_NV12_VIDEO_BT709,
                };
                video_context.VideoProcessorSetStreamColorSpace(&processor, 0, &cs);
                video_context.VideoProcessorSetOutputColorSpace(&processor, &cs);
                video_context.VideoProcessorSetStreamFrameFormat(
                    &processor,
                    0,
                    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                );
                let src_rect = RECT {
                    left: 0,
                    top: 0,
                    right: in_w as i32,
                    bottom: in_h as i32,
                };
                let dst_rect = RECT {
                    left: 0,
                    top: 0,
                    right: out_w as i32,
                    bottom: out_h as i32,
                };
                video_context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&src_rect));
                video_context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dst_rect));
                video_context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&dst_rect));

                let mut nv12_ring = Vec::with_capacity(NV12_POOL_SIZE);
                for _ in 0..NV12_POOL_SIZE {
                    let tex_desc = D3D11_TEXTURE2D_DESC {
                        Width: out_w,
                        Height: out_h,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_NV12,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
                        CPUAccessFlags: 0,
                        MiscFlags: 0,
                    };
                    let mut tex: Option<ID3D11Texture2D> = None;
                    device
                        .CreateTexture2D(&tex_desc, None, Some(&mut tex))
                        .map_err(|e| format!("Downscaler CreateTexture2D failed: {e}"))?;
                    let tex = tex.ok_or("Downscaler NV12 texture missing")?;
                    let out_view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                        ..Default::default()
                    };
                    let mut out_view: Option<ID3D11VideoProcessorOutputView> = None;
                    video_device
                        .CreateVideoProcessorOutputView(&tex, &enumerator, &out_view_desc, Some(&mut out_view))
                        .map_err(|e| format!("Downscaler output view failed: {e}"))?;
                    let out_view = out_view.ok_or("Downscaler output view missing")?;
                    nv12_ring.push((tex, out_view));
                }

                Ok(Self {
                    video_device,
                    video_context,
                    enumerator,
                    processor,
                    in_w,
                    in_h,
                    out_w,
                    out_h,
                    nv12_ring,
                    ring_idx: 0,
                })
            }
        }

        pub fn output_dims(&self) -> (u32, u32) {
            (self.out_w, self.out_h)
        }

        pub fn input_dims(&self) -> (u32, u32) {
            (self.in_w, self.in_h)
        }

        pub fn downscale(&mut self, src: &CapturedNv12Frame) -> Result<CapturedNv12Frame, String> {
            let (out_tex, out_view) = &self.nv12_ring[self.ring_idx];
            self.ring_idx = (self.ring_idx + 1) % self.nv12_ring.len();

            unsafe {
                let in_view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    FourCC: 0,
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0::default(),
                };
                let mut in_view: Option<ID3D11VideoProcessorInputView> = None;
                self.video_device
                    .CreateVideoProcessorInputView(
                        &src.texture,
                        &self.enumerator,
                        &in_view_desc,
                        Some(&mut in_view),
                    )
                    .map_err(|e| format!("Downscaler input view failed: {e}"))?;
                let in_view = in_view.ok_or("Downscaler input view missing")?;

                let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                    Enable: true.into(),
                    pInputSurface: std::mem::ManuallyDrop::new(Some(in_view)),
                    ..Default::default()
                }];
                let hr = self.video_context.VideoProcessorBlt(&self.processor, out_view, 0, &streams);
                std::mem::ManuallyDrop::drop(&mut streams[0].pInputSurface);
                hr.map_err(|e| format!("Downscaler VideoProcessorBlt failed: {e}"))?;
                Ok(CapturedNv12Frame {
                    width: self.out_w,
                    height: self.out_h,
                    pts_us: src.pts_us,
                    sequence: src.sequence,
                    texture: out_tex.clone(),
                    device: src.device.clone(),
                    context: src.context.clone(),
                })
            }
        }
    }

    pub struct WinCaptureInner {
        item: GraphicsCaptureItem,
        pool: Direct3D11CaptureFramePool,
        session: GraphicsCaptureSession,
        frame_token: Option<i64>,
        closed_token: Option<i64>,
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        winrt_device: IDirect3DDevice,
        processor: Arc<Mutex<Option<BgraToNv12Processor>>>,
        callback_closed: Arc<Mutex<bool>>,
        stats: Arc<SharedStats>,
        is_stopped: bool,
    }

    // COM interfaces held here are agile/multithread-protected.
    unsafe impl Send for WinCaptureInner {}

    impl WinCaptureInner {
        pub fn start(
            config: VideoCaptureConfig,
            slot: Arc<LatestFrameSlot<CapturedNv12Frame>>,
        ) -> Result<Self, String> {
            let (is_monitor, raw_handle) = parse_source_id(&config.source_id)
                .ok_or_else(|| format!("Invalid capture source id: {}", config.source_id))?;

            let (device, context, winrt_device) = create_multithreaded_d3d11()?;
            let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .map_err(|e| format!("IGraphicsCaptureItemInterop unavailable: {e}"))?;

            let item: GraphicsCaptureItem = unsafe {
                if is_monitor {
                    interop.CreateForMonitor(HMONITOR(raw_handle as *mut _))
                } else {
                    interop.CreateForWindow(HWND(raw_handle as *mut _))
                }
            }
            .map_err(|e| format!("Failed to create GraphicsCaptureItem: {e}"))?;

            let initial_size = item
                .Size()
                .map_err(|e| format!("Failed to read GraphicsCaptureItem size: {e}"))?;
            let safe_size = SizeInt32 {
                Width: initial_size.Width.max(2),
                Height: initial_size.Height.max(2),
            };
            let max_fps = config.max_fps.clamp(1, 120);
            let (safe_out_w, safe_out_h) = align_even_dimensions(
                safe_size.Width as u32,
                safe_size.Height as u32,
                config.max_width,
                config.max_height,
            );
            let use_hdr_float = detect_source_hdr(&device, is_monitor, raw_handle)
                && check_hdr_vp_support(
                    &device,
                    &context,
                    safe_size.Width as u32,
                    safe_size.Height as u32,
                    safe_out_w,
                    safe_out_h,
                    max_fps,
                );
            let pool_pixel_format = if use_hdr_float {
                DirectXPixelFormat::R16G16B16A16Float
            } else {
                DirectXPixelFormat::B8G8R8A8UIntNormalized
            };
            if use_hdr_float {
                tracing::info!("[native-media] HDR monitor detected; using R16G16B16A16Float scRGB -> BT.709 NV12");
            }

            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &winrt_device,
                pool_pixel_format,
                2,
                safe_size,
            )
            .map_err(|e| format!("CreateFreeThreaded failed: {e}"))?;

            let session = pool
                .CreateCaptureSession(&item)
                .map_err(|e| format!("CreateCaptureSession failed: {e}"))?;
            let _ = session.SetIsCursorCaptureEnabled(config.capture_cursor);
            // Suppress yellow capture border on Windows 10 20348+ / Windows 11.
            let _ = session.SetIsBorderRequired(false);

            let stats = Arc::new(SharedStats {
                captured_frames: AtomicU64::new(0),
                resize_count: AtomicU64::new(0),
                width: AtomicU64::new(0),
                height: AtomicU64::new(0),
                closed_by_source: AtomicBool::new(false),
                device_lost: AtomicBool::new(false),
                paused_minimized: AtomicBool::new(false),
                hdr_active: AtomicBool::new(use_hdr_float),
            });

            let closed_slot = Arc::clone(&slot);
            let closed_stats = Arc::clone(&stats);
            let closed_token = item
                .Closed(&TypedEventHandler::<GraphicsCaptureItem, windows::core::IInspectable>::new(
                    move |_, _| {
                        closed_stats.closed_by_source.store(true, Ordering::Release);
                        closed_slot.close();
                        Ok(())
                    },
                ))
                .ok();

            let processor: Arc<Mutex<Option<BgraToNv12Processor>>> = Arc::new(Mutex::new(None));
            let callback_closed: Arc<Mutex<bool>> = Arc::new(Mutex::new(false));
            let start_instant = Instant::now();
            let last_size = Arc::new(Mutex::new(safe_size));
            let pacer = Arc::new(Mutex::new(FramePacer::new(max_fps)));

            struct SendCom<T>(T);
            unsafe impl<T> Send for SendCom<T> {}
            unsafe impl<T> Sync for SendCom<T> {}

            let cb_device = SendCom(device.clone());
            let cb_context = SendCom(context.clone());
            let cb_winrt = SendCom(winrt_device.clone());
            let cb_processor = Arc::clone(&processor);
            let cb_closed = Arc::clone(&callback_closed);
            let cb_slot = Arc::clone(&slot);
            let cb_stats = Arc::clone(&stats);
            let max_w = config.max_width;
            let max_h = config.max_height;

            let frame_token = pool
                .FrameArrived(&TypedEventHandler::<
                    Direct3D11CaptureFramePool,
                    windows::core::IInspectable,
                >::new(move |sender, _| {
                    // Serialize against shutdown() so WinRT callbacks never touch torn-down D3D11 objects.
                    let Ok(closed_guard) = cb_closed.lock() else {
                        return Ok(());
                    };
                    if *closed_guard || cb_slot.is_closed() {
                        return Ok(());
                    }
                    let cb_device_ref = &cb_device;
                    let cb_context_ref = &cb_context;
                    let cb_winrt_ref = &cb_winrt;
                    let Some(pool_ref) = sender.as_ref() else {
                        return Ok(());
                    };
                    let Ok(frame) = pool_ref.TryGetNextFrame() else {
                        return Ok(());
                    };
                    let Ok(content_size) = frame.ContentSize() else {
                        return Ok(());
                    };
                    // Minimized or zero-sized window: pause cleanly without tearing down session.
                    let is_min = content_size.Width < 2
                        || content_size.Height < 2
                        || (!is_monitor && unsafe { IsIconic(HWND(raw_handle as *mut _)).as_bool() });
                    if is_min {
                        cb_stats.paused_minimized.store(true, Ordering::Release);
                        return Ok(());
                    }
                    cb_stats.paused_minimized.store(false, Ordering::Release);

                    // Recreate pool seamlessly when window/monitor size changes.
                    // Must drop the active frame BEFORE Recreate, and only commit `last_size` on Ok.
                    let size_changed = last_size
                        .lock()
                        .map(|prev| prev.Width != content_size.Width || prev.Height != content_size.Height)
                        .unwrap_or(false);
                    if size_changed {
                        drop(frame);
                        if pool_ref
                            .Recreate(
                                &cb_winrt_ref.0,
                                pool_pixel_format,
                                2,
                                content_size,
                            )
                            .is_ok()
                        {
                            if let Ok(mut prev) = last_size.lock() {
                                *prev = content_size;
                            }
                            cb_stats.resize_count.fetch_add(1, Ordering::Relaxed);
                        }
                        return Ok(());
                    }

                    // VSync-jitter-tolerant frame pacing (Y1).
                    let now = Instant::now();
                    if let Ok(mut p) = pacer.lock() {
                        if !p.should_emit(now) {
                            return Ok(());
                        }
                    }

                    let Ok(surface) = frame.Surface() else {
                        return Ok(());
                    };
                    let Ok(access) = surface.cast::<IDirect3DDxgiInterfaceAccess>() else {
                        return Ok(());
                    };
                    let Ok(bgra_tex) = (unsafe { access.GetInterface::<ID3D11Texture2D>() }) else {
                        return Ok(());
                    };

                    let in_w = content_size.Width as u32;
                    let in_h = content_size.Height as u32;
                    let (out_w, out_h) = align_even_dimensions(in_w, in_h, max_w, max_h);

                    let converted = if let Ok(mut proc_guard) = cb_processor.lock() {
                        let needs_rebuild = match proc_guard.as_ref() {
                            Some(p) => {
                                p.in_w != in_w
                                    || p.in_h != in_h
                                    || p.out_w != out_w
                                    || p.out_h != out_h
                                    || p.use_hdr_float != use_hdr_float
                            }
                            None => true,
                        };
                        if needs_rebuild {
                            match BgraToNv12Processor::new(
                                &cb_device_ref.0,
                                &cb_context_ref.0,
                                in_w,
                                in_h,
                                out_w,
                                out_h,
                                max_fps,
                                use_hdr_float,
                            ) {
                                Ok(p) => *proc_guard = Some(p),
                                Err(e) => {
                                    *proc_guard = None;
                                    if unsafe { cb_device_ref.0.GetDeviceRemovedReason() }.is_err() {
                                        cb_stats.device_lost.store(true, Ordering::Release);
                                        cb_slot.close();
                                        return Ok(());
                                    }
                                    tracing::debug!("[native-media] VideoProcessor rebuild deferred: {e}");
                                }
                            }
                        }
                        match proc_guard.as_mut() {
                            Some(p) => match p.convert(&bgra_tex) {
                                Ok(tex) => Some(tex),
                                Err(e) => {
                                    if unsafe { cb_device_ref.0.GetDeviceRemovedReason() }.is_err() {
                                        cb_stats.device_lost.store(true, Ordering::Release);
                                        cb_slot.close();
                                        return Ok(());
                                    }
                                    tracing::debug!("[native-media] VideoProcessorBlt transient failure: {e}");
                                    *proc_guard = None;
                                    None
                                }
                            },
                            None => None,
                        }
                    } else {
                        None
                    };

                    if let Some(nv12_tex) = converted {
                        let seq = cb_stats.captured_frames.fetch_add(1, Ordering::Relaxed) + 1;
                        cb_stats.width.store(out_w as u64, Ordering::Relaxed);
                        cb_stats.height.store(out_h as u64, Ordering::Relaxed);
                        let pts_us = start_instant.elapsed().as_micros() as i64;
                        cb_slot.push(CapturedNv12Frame {
                            width: out_w,
                            height: out_h,
                            pts_us,
                            sequence: seq,
                            texture: nv12_tex,
                            device: cb_device_ref.0.clone(),
                            context: cb_context_ref.0.clone(),
                        });
                    }
                    Ok(())
                }))
                .ok();

            session
                .StartCapture()
                .map_err(|e| format!("StartCapture failed: {e}"))?;

            Ok(Self {
                item,
                pool,
                session,
                frame_token,
                closed_token,
                device,
                context,
                winrt_device,
                processor,
                callback_closed,
                stats,
                is_stopped: false,
            })
        }

        pub fn is_device_lost(&self) -> bool {
            self.stats.device_lost.load(Ordering::Acquire)
        }

        pub fn is_paused_minimized(&self) -> bool {
            self.stats.paused_minimized.load(Ordering::Acquire)
        }

        pub fn stats(&self, slot: &LatestFrameSlot<CapturedNv12Frame>) -> VideoCaptureStats {
            VideoCaptureStats {
                captured_frames: self.stats.captured_frames.load(Ordering::Relaxed),
                dropped_frames: slot.dropped_frames(),
                resize_count: self.stats.resize_count.load(Ordering::Relaxed),
                width: self.stats.width.load(Ordering::Relaxed) as u32,
                height: self.stats.height.load(Ordering::Relaxed) as u32,
                closed_by_source: self.stats.closed_by_source.load(Ordering::Acquire),
                device_lost: self.stats.device_lost.load(Ordering::Acquire),
                paused_minimized: self.stats.paused_minimized.load(Ordering::Acquire),
                hdr_active: self.stats.hdr_active.load(Ordering::Acquire),
            }
        }

        pub fn shutdown(&mut self) {
            if self.is_stopped {
                return;
            }
            self.is_stopped = true;
            // Wait for any in-flight FrameArrived callback to exit before tearing down D3D11/WinRT.
            if let Ok(mut closed) = self.callback_closed.lock() {
                *closed = true;
            }
            if let Some(tok) = self.frame_token.take() {
                let _ = self.pool.RemoveFrameArrived(tok);
            }
            if let Some(tok) = self.closed_token.take() {
                let _ = self.item.RemoveClosed(tok);
            }
            let _ = self.session.Close();
            let _ = self.pool.Close();
            if let Ok(mut guard) = self.processor.lock() {
                guard.take();
            }
            unsafe {
                self.context.ClearState();
                self.context.Flush();
                let _ = self.winrt_device.Close();
                if let Ok(dxgi3) = self.device.cast::<IDXGIDevice3>() {
                    dxgi3.Trim();
                }
            }
        }
    }

    impl Drop for WinCaptureInner {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    fn create_multithreaded_d3d11() -> Result<(ID3D11Device, ID3D11DeviceContext, IDirect3DDevice), String> {
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            let levels = [D3D_FEATURE_LEVEL_11_0];
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| format!("D3D11CreateDevice failed: {e}"))?;
            let device = device.ok_or("D3D11 device missing")?;
            let context = context.ok_or("D3D11 context missing")?;
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
            let dxgi: IDXGIDevice = device.cast().map_err(|e| format!("IDXGIDevice cast failed: {e}"))?;
            let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)
                .map_err(|e| format!("CreateDirect3D11DeviceFromDXGIDevice failed: {e}"))?;
            let winrt_device: IDirect3DDevice = inspectable
                .cast()
                .map_err(|e| format!("IDirect3DDevice cast failed: {e}"))?;
            Ok((device, context, winrt_device))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_pacer_absorbs_60hz_vsync_jitter_and_caps_high_refresh() {
        let t0 = std::time::Instant::now();
        // 60 Hz with symmetric DWM VSync jitter (15.800 / 17.534 ms, mean 16.667 ms): must emit 100% of frames.
        let mut p60 = FramePacer::new(60);
        let mut t = t0;
        let mut emitted = 0u32;
        for i in 0..60 {
            if p60.should_emit(t) {
                emitted += 1;
            }
            let jitter_us = if i % 2 == 0 { 15_800 } else { 17_534 };
            t += Duration::from_micros(jitter_us);
        }
        assert_eq!(emitted, 60, "60 Hz VSync jitter must not drop frames");

        // 120 Hz monitor with 60 FPS target: must emit ~60 frames across 1s.
        let mut p120 = FramePacer::new(60);
        let mut t120 = t0;
        let mut emitted_120 = 0u32;
        for _ in 0..120 {
            if p120.should_emit(t120) {
                emitted_120 += 1;
            }
            t120 += Duration::from_micros(8_333);
        }
        assert!((58..=62).contains(&emitted_120), "120 Hz -> 60 FPS emitted {emitted_120}");

        // 30 FPS target on 60 Hz monitor: must emit ~30 frames across 1s.
        let mut p30 = FramePacer::new(30);
        let mut t30 = t0;
        let mut emitted_30 = 0u32;
        for _ in 0..60 {
            if p30.should_emit(t30) {
                emitted_30 += 1;
            }
            t30 += Duration::from_micros(16_667);
        }
        assert!((29..=31).contains(&emitted_30), "60 Hz -> 30 FPS emitted {emitted_30}");
    }

    #[cfg(windows)]
    #[test]
    fn hdr_detection_helper_runs_safely_without_panic() {
        let list = crate::native_media::sources::list_capture_sources(false);
        let monitor = list.monitors.first().expect("expected monitor");
        let (is_mon, raw_h) = parse_source_id(&monitor.id).expect("valid monitor id");
        assert!(is_mon);
        let mut cap = WgcVideoCaptureSession::start(VideoCaptureConfig {
            source_id: monitor.id.clone(),
            max_width: Some(640),
            max_height: Some(360),
            max_fps: 30,
            capture_cursor: false,
        })
        .expect("WGC start failed");
        let stats = cap.stats();
        cap.stop();
        assert!(!stats.device_lost);
        assert!(raw_h != 0);
    }

    #[test]
    fn align_even_dimensions_handles_odd_windows_and_preserves_aspect() {
        assert_eq!(align_even_dimensions(1279, 719, None, None), (1278, 718));
        assert_eq!(align_even_dimensions(1920, 1080, Some(1280), Some(720)), (1280, 720));
        assert_eq!(align_even_dimensions(800, 600, Some(1920), Some(1080)), (800, 600));
        let (w, h) = align_even_dimensions(2561, 1441, Some(1920), Some(1080));
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
        assert!(w <= 1920 && h <= 1080);
        assert_eq!(align_even_dimensions(1, 1, None, None), (2, 2));
    }

    #[test]
    fn latest_frame_slot_drops_stale_frames_and_signals_close() {
        let slot = LatestFrameSlot::new();
        slot.push(1);
        slot.push(2);
        slot.push(3);
        assert_eq!(slot.dropped_frames(), 2);
        match slot.recv_timeout(Duration::from_millis(50)) {
            FrameRecv::Frame(v) => assert_eq!(v, 3),
            other => panic!("expected Frame(3), got {other:?}"),
        }
        slot.close();
        assert!(matches!(
            slot.recv_timeout(Duration::from_millis(50)),
            FrameRecv::Closed
        ));
    }

    #[cfg(windows)]
    #[test]
    fn live_wgc_capture_produces_even_aligned_bt709_nv12_frames_and_cleans_up() {
        let list = crate::native_media::sources::list_capture_sources(false);
        let monitor = list
            .monitors
            .first()
            .expect("expected at least one monitor for live WGC test");

        let mut session = WgcVideoCaptureSession::start(VideoCaptureConfig {
            source_id: monitor.id.clone(),
            max_width: Some(1280),
            max_height: Some(720),
            max_fps: 30,
            capture_cursor: false,
        })
        .expect("WGC capture session failed to start");

        let mut frames_seen = 0u32;
        let mut last_pts = -1i64;
        let mut sample_dims = (0u32, 0u32);
        let mut sample_bytes_len = 0usize;
        let mut had_nonzero_luma = false;

        let deadline = std::time::Instant::now() + Duration::from_millis(900);
        while std::time::Instant::now() < deadline && frames_seen < 3 {
            if let FrameRecv::Frame(frame) = session.recv_frame_timeout(Duration::from_millis(250)) {
                assert_eq!(frame.width % 2, 0);
                assert_eq!(frame.height % 2, 0);
                assert!(frame.pts_us >= last_pts, "PTS must be monotonic");
                last_pts = frame.pts_us;
                sample_dims = (frame.width, frame.height);
                if frames_seen == 0 {
                    let nv12 = frame.read_nv12_bytes().expect("NV12 readback failed");
                    let expected = (frame.width as usize) * (frame.height as usize) * 3 / 2;
                    assert_eq!(nv12.len(), expected);
                    sample_bytes_len = nv12.len();
                    let y_plane = &nv12[..(frame.width as usize) * (frame.height as usize)];
                    had_nonzero_luma = y_plane.iter().any(|&b| b > 0);
                }
                frames_seen += 1;
            }
        }

        let stats = session.stats();
        session.stop();
        println!(
            "PHASE2_WGC_LIVE frames={} dims={}x{} nv12_bytes={} nonzero_luma={} stats={:?}",
            frames_seen, sample_dims.0, sample_dims.1, sample_bytes_len, had_nonzero_luma, stats
        );
        assert!(frames_seen >= 1, "expected >= 1 live WGC NV12 frame");
    }

    #[cfg(windows)]
    #[test]
    fn live_gpu_nv12_downscaler_scales_1080p_to_720p_and_480p_bt709() {
        let list = crate::native_media::sources::list_capture_sources(false);
        let monitor = list
            .monitors
            .first()
            .expect("expected at least one monitor for GPU downscaler test");

        let mut session = WgcVideoCaptureSession::start(VideoCaptureConfig {
            source_id: monitor.id.clone(),
            max_width: Some(1920),
            max_height: Some(1080),
            max_fps: 30,
            capture_cursor: false,
        })
        .expect("WGC capture session failed");

        let src_frame = match session.recv_frame_timeout(Duration::from_millis(1200)) {
            FrameRecv::Frame(f) => f,
            FrameRecv::Timeout => panic!("expected source NV12 frame, got Timeout"),
            FrameRecv::Closed => panic!("expected source NV12 frame, got Closed"),
        };

        for (max_w, max_h) in [(1280u32, 720u32), (854u32, 480u32)] {
            let mut downscaler =
                win_impl::GpuNv12Downscaler::new(&src_frame, max_w, max_h, 30)
                    .expect("GpuNv12Downscaler init failed");
            let scaled = downscaler.downscale(&src_frame).expect("GPU downscale failed");
            assert_eq!(scaled.width % 2, 0);
            assert_eq!(scaled.height % 2, 0);
            assert!(scaled.width <= max_w && scaled.height <= max_h);
            assert_eq!(scaled.pts_us, src_frame.pts_us);
            let bytes = scaled.read_nv12_bytes().expect("scaled NV12 readback failed");
            assert_eq!(
                bytes.len(),
                (scaled.width as usize) * (scaled.height as usize) * 3 / 2
            );
            let y_plane = &bytes[..(scaled.width as usize) * (scaled.height as usize)];
            assert!(y_plane.iter().any(|&b| b > 0), "downscaled luma must be non-zero");
        }
        session.stop();
    }
}
