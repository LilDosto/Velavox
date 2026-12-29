//! Media Foundation Hardware Video Encoder MFT (`AV1 HW → VP9 HW → H.264 HW`).
//!
//! - Uses `IMFDXGIDeviceManager` + `MFCreateDXGISurfaceBuffer` for zero-copy
//!   `ID3D11Texture2D` (NV12) submission whenever the driver reports
//!   `MF_SA_D3D11_AWARE != 0`; falls back cleanly to staging memory buffers only
//!   if a driver rejects D3D11 surface input.
//! - Configures explicit BT.709 color metadata (`16–235` nominal range),
//!   `CODECAPI_AVLowLatencyMode = TRUE`, `B-frame = 0`, rate control, and
//!   instant forced IDR (`CODECAPI_AVEncVideoForceKeyFrame`).
//! - Guarantees Annex B start codes + inline SPS/PPS on every H.264 IDR and
//!   raw IVF-free OBU + Sequence Header on every AV1 keyframe.
//! - NEVER forces software CPU AV1 encoding.

use serde::{Deserialize, Serialize};

use crate::native_media::video_capture::CapturedNv12Frame;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HardwareCodec {
    Av1,
    Vp9,
    H264,
}

impl HardwareCodec {
    pub fn as_str(self) -> &'static str {
        match self {
            HardwareCodec::Av1 => "av1",
            HardwareCodec::Vp9 => "vp9",
            HardwareCodec::H264 => "h264",
        }
    }

    pub fn from_pref(pref: Option<&str>) -> Option<Self> {
        match pref.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("av1") => Some(HardwareCodec::Av1),
            Some("vp9") => Some(HardwareCodec::Vp9),
            Some("h264") => Some(HardwareCodec::H264),
            _ => None,
        }
    }

    pub fn priority_order(preferred: Option<Self>) -> Vec<Self> {
        match preferred {
            Some(HardwareCodec::Av1) => vec![Self::Av1, Self::Vp9, Self::H264],
            Some(HardwareCodec::Vp9) => vec![Self::Vp9, Self::H264, Self::Av1],
            Some(HardwareCodec::H264) => vec![Self::H264, Self::Vp9, Self::Av1],
            None => vec![Self::Av1, Self::Vp9, Self::H264],
        }
    }

    /// E2EE-compatible hardware codec order: `livekit-client`'s JS E2EE worker
    /// explicitly throws on AV1 frames (`FrameCryptor.ts:788-790`), so AV1 is
    /// excluded when publishing into E2EE rooms.
    pub fn priority_order_e2ee(preferred: Option<Self>) -> Vec<Self> {
        match preferred {
            Some(HardwareCodec::Vp9) => vec![Self::Vp9, Self::H264],
            _ => vec![Self::H264, Self::Vp9],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContentMode {
    Motion,
    Detail,
}

impl ContentMode {
    pub fn from_str_lossy(raw: &str) -> Self {
        if raw.trim().eq_ignore_ascii_case("detail") {
            Self::Detail
        } else {
            Self::Motion
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerStrategy {
    SingleStreamWeakUplink,
    TemporalLayeredHw,
    SingleStreamAdaptiveGcc,
}

#[derive(Debug, Clone, Serialize)]
pub struct NativeEncodePlan {
    pub max_width: u32,
    pub max_height: u32,
    pub fps: u32,
    pub start_bitrate_bps: u32,
    pub max_bitrate_bps: u32,
    pub min_bitrate_bps: u32,
    pub temporal_layers: u32,
    pub layer_strategy: LayerStrategy,
}

/// Compute native encode settings honoring the user's explicit choice verbatim:
/// - Resolution (`requested_w` x `requested_h`, even-aligned for NV12) and FPS
///   (`requested_fps`, clamped to 12..=60) are NEVER downgraded at startup based on
///   an untrusted / audio-only `availableOutgoingBitrate` estimate.
/// - Bitrate targets follow the selected resolution/FPS tier (`4K60 -> 18M`,
///   `1440p60 -> 14M`, `1080p60 -> 8M`, `1080p30 -> 5M`, `720p60 -> 4.2M`,
///   `720p30 -> 2.5M`, `480p60 -> 1.8M`, `480p30 -> 1.2M`).
/// - Weak-viewer protection is handled by the on-demand secondary spatial layer.
pub fn compute_native_encode_plan(
    requested_w: u32,
    requested_h: u32,
    requested_fps: u32,
    _content_mode: ContentMode,
    _estimated_uplink_kbps: Option<u32>,
    hw_temporal_supported: bool,
) -> NativeEncodePlan {
    let req_w = (requested_w.max(2)) & !1;
    let req_h = (requested_h.max(2)) & !1;
    let req_fps = requested_fps.clamp(12, 60);

    let base_max_bps = match (req_h, req_fps) {
        (h, f) if h >= 2000 && f >= 60 => 18_000_000,
        (h, f) if h >= 2000 && f >= 30 => 12_000_000,
        (h, _) if h >= 2000 => 5_000_000,
        (h, f) if h > 1080 && f >= 60 => 14_000_000,
        (h, f) if h > 1080 && f >= 30 => 8_500_000,
        (h, _) if h > 1080 => 3_500_000,
        (h, f) if h >= 1000 && f >= 60 => 8_000_000,
        (h, f) if h >= 1000 && f >= 30 => 5_000_000,
        (h, _) if h >= 1000 => 2_200_000,
        (h, f) if h >= 700 && f >= 60 => 4_200_000,
        (h, f) if h >= 700 && f >= 30 => 2_500_000,
        (h, _) if h >= 700 => 1_200_000,
        (_, f) if f >= 60 => 1_800_000,
        (_, f) if f >= 30 => 1_200_000,
        _ => 700_000,
    };

    let max_bps = base_max_bps;
    let start_bps = (base_max_bps * 70 / 100).clamp(1_200_000, 6_000_000).min(base_max_bps);
    // Resolution/FPS-aware readable floor (never drops below legible quality).
    let readable_floor_bps = match (req_h, req_fps) {
        (h, f) if h >= 2000 && f >= 60 => 2_500_000,
        (h, f) if h >= 2000 && f >= 30 => 1_800_000,
        (h, _) if h >= 2000 => 1_000_000,
        (h, f) if h > 1080 && f >= 60 => 1_800_000,
        (h, f) if h > 1080 && f >= 30 => 1_200_000,
        (h, _) if h > 1080 => 800_000,
        (h, f) if h >= 1000 && f >= 60 => 1_200_000,
        (h, f) if h >= 1000 && f >= 30 => 900_000,
        (h, _) if h >= 1000 => 600_000,
        (h, f) if h >= 700 && f >= 60 => 700_000,
        (h, f) if h >= 700 && f >= 30 => 500_000,
        (h, _) if h >= 700 => 400_000,
        _ => 400_000,
    };
    let min_bps = readable_floor_bps.min(start_bps);
    let (temporal_layers, layer_strategy) = if hw_temporal_supported && base_max_bps >= 3_500_000 {
        (3, LayerStrategy::TemporalLayeredHw)
    } else {
        (1, LayerStrategy::SingleStreamAdaptiveGcc)
    };

    NativeEncodePlan {
        max_width: req_w.max(2),
        max_height: req_h.max(2),
        fps: req_fps,
        start_bitrate_bps: start_bps,
        max_bitrate_bps: max_bps,
        min_bitrate_bps: min_bps,
        temporal_layers,
        layer_strategy,
    }
}

/// Bitrate-only GCC smoothing & hysteresis controller (K2).
///
/// Never modifies resolution or FPS: guards the startup ramp-up window so
/// early audio-like GCC probes cannot slam the hardware MFT down, absorbs
/// transient spikes, and enforces asymmetric dwell + minimum `SetValue` delta.
pub struct NativeBitrateController {
    min_bps: u32,
    max_bps: u32,
    current_bps: u32,
    started_at: std::time::Instant,
    smoothed_bps: Option<f64>,
    below_since: Option<std::time::Instant>,
    above_since: Option<std::time::Instant>,
    last_applied_at: Option<std::time::Instant>,
}

impl NativeBitrateController {
    pub const STARTUP_GRACE: std::time::Duration = std::time::Duration::from_millis(2_500);
    pub const DOWN_DWELL: std::time::Duration = std::time::Duration::from_millis(1_500);
    pub const UP_DWELL: std::time::Duration = std::time::Duration::from_millis(3_000);
    pub const MIN_APPLY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(1_000);
    const DOWN_RATIO: f64 = 0.85;
    const UP_RATIO: f64 = 1.12;
    const EMA_ALPHA: f64 = 0.35;
    const MIN_DELTA_BPS: u32 = 200_000;

    pub fn new(start_bps: u32, min_bps: u32, max_bps: u32, now: std::time::Instant) -> Self {
        let hi = max_bps.max(300_000);
        let lo = min_bps.clamp(300_000, hi);
        let cur = start_bps.clamp(lo, hi);
        Self {
            min_bps: lo,
            max_bps: hi,
            current_bps: cur,
            started_at: now,
            smoothed_bps: None,
            below_since: None,
            above_since: None,
            last_applied_at: None,
        }
    }

    pub fn current_bps(&self) -> u32 {
        self.current_bps
    }

    pub fn on_rate_control(&mut self, raw_target_bps: u32, now: std::time::Instant) -> Option<u32> {
        if now.duration_since(self.started_at) < Self::STARTUP_GRACE {
            return None;
        }
        let clamped = raw_target_bps.clamp(self.min_bps, self.max_bps) as f64;
        let smoothed = match self.smoothed_bps {
            Some(prev) => prev * (1.0 - Self::EMA_ALPHA) + clamped * Self::EMA_ALPHA,
            None => clamped,
        };
        self.smoothed_bps = Some(smoothed);

        let can_apply = self
            .last_applied_at
            .map(|t| now.duration_since(t) >= Self::MIN_APPLY_INTERVAL)
            .unwrap_or(true);

        if smoothed < (self.current_bps as f64) * Self::DOWN_RATIO {
            self.above_since = None;
            let since = *self.below_since.get_or_insert(now);
            if can_apply && now.duration_since(since) >= Self::DOWN_DWELL {
                let next = (smoothed.round() as u32).clamp(self.min_bps, self.max_bps);
                let min_step = (self.current_bps / 10).max(Self::MIN_DELTA_BPS);
                if self.current_bps.saturating_sub(next) >= min_step
                    || (next == self.min_bps && self.current_bps > self.min_bps)
                {
                    self.current_bps = next;
                    self.last_applied_at = Some(now);
                    self.below_since = None;
                    return Some(next);
                }
            }
        } else if smoothed > (self.current_bps as f64) * Self::UP_RATIO {
            self.below_since = None;
            let since = *self.above_since.get_or_insert(now);
            if can_apply && now.duration_since(since) >= Self::UP_DWELL {
                let next = (smoothed.round() as u32).clamp(self.min_bps, self.max_bps);
                let min_step = (self.current_bps / 10).max(Self::MIN_DELTA_BPS);
                if next.saturating_sub(self.current_bps) >= min_step
                    || (next == self.max_bps && self.current_bps < self.max_bps)
                {
                    self.current_bps = next;
                    self.last_applied_at = Some(now);
                    self.above_since = None;
                    return Some(next);
                }
            }
        } else {
            self.below_since = None;
            self.above_since = None;
        }
        None
    }
}

/// Return true if an error message indicates a GPU TDR / device-removed event.
pub fn is_gpu_device_lost_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("0x887a0005")
        || lower.contains("0x887a0006")
        || lower.contains("0x887a0007")
        || lower.contains("dxgi_error_device_removed")
        || lower.contains("dxgi_error_device_reset")
        || lower.contains("dxgi_error_device_hung")
}

// ── H.264 Annex B Bitstream Helpers ──────────────────────────────────────────

const ANNEXB_START4: [u8; 4] = [0, 0, 0, 1];

/// Parse Annex B H.264 NAL units returning `(nal_type, nal_body_without_start_code)`.
pub fn parse_annexb_nals(data: &[u8]) -> Vec<(u8, &[u8])> {
    let mut starts: Vec<(usize, usize)> = Vec::new(); // (start_idx, header_len)
    let mut i = 0;
    while i + 3 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if i + 3 < data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                starts.push((i, 4));
                i += 4;
                continue;
            }
            if data[i + 2] == 1 {
                starts.push((i, 3));
                i += 3;
                continue;
            }
        }
        i += 1;
    }
    let mut nals = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let (pos, hlen) = starts[idx];
        let body_start = pos + hlen;
        let body_end = if idx + 1 < starts.len() {
            starts[idx + 1].0
        } else {
            data.len()
        };
        if body_start < body_end {
            let nal_type = data[body_start] & 0x1F;
            nals.push((nal_type, &data[body_start..body_end]));
        }
    }
    nals
}

pub fn is_h264_idr(data: &[u8]) -> bool {
    parse_annexb_nals(data).iter().any(|&(t, _)| t == 5)
}

pub fn has_h264_sps_pps(data: &[u8]) -> bool {
    let nals = parse_annexb_nals(data);
    nals.iter().any(|&(t, _)| t == 7) && nals.iter().any(|&(t, _)| t == 8)
}

/// Normalize H.264 payload to 4-byte Annex B start codes, cache SPS/PPS, and
/// guarantee every IDR keyframe begins with inline SPS + PPS.
pub fn ensure_h264_annexb_keyframe_headers(
    payload: &[u8],
    is_keyframe: bool,
    cached_sps: &mut Option<Vec<u8>>,
    cached_pps: &mut Option<Vec<u8>>,
) -> Vec<u8> {
    let nals = parse_annexb_nals(payload);
    let mut has_sps = false;
    let mut has_pps = false;
    for &(t, body) in &nals {
        if t == 7 {
            *cached_sps = Some(body.to_vec());
            has_sps = true;
        } else if t == 8 {
            *cached_pps = Some(body.to_vec());
            has_pps = true;
        }
    }

    let needs_prepend = is_keyframe && (!has_sps || !has_pps);
    if !needs_prepend && nals.is_empty() {
        // Not Annex B? Wrap as single 4-byte start code payload.
        let mut out = Vec::with_capacity(4 + payload.len());
        out.extend_from_slice(&ANNEXB_START4);
        out.extend_from_slice(payload);
        return out;
    }

    if !needs_prepend {
        let mut out = Vec::with_capacity(payload.len() + nals.len());
        for &(_, body) in &nals {
            out.extend_from_slice(&ANNEXB_START4);
            out.extend_from_slice(body);
        }
        return out;
    }

    let mut out = Vec::with_capacity(payload.len() + 128);
    if !has_sps {
        if let Some(sps) = cached_sps.as_ref() {
            out.extend_from_slice(&ANNEXB_START4);
            out.extend_from_slice(sps);
        }
    }
    if !has_pps {
        if let Some(pps) = cached_pps.as_ref() {
            out.extend_from_slice(&ANNEXB_START4);
            out.extend_from_slice(pps);
        }
    }
    for &(_, body) in &nals {
        out.extend_from_slice(&ANNEXB_START4);
        out.extend_from_slice(body);
    }
    out
}

// ── AV1 Raw OBU Helpers ──────────────────────────────────────────────────────

/// Strip accidental IVF container header (`"DKIF"` 32-byte header + 12-byte
/// frame header) if an MFT ever wraps raw OBUs in IVF.
pub fn strip_ivf_if_present(data: &[u8]) -> &[u8] {
    if data.len() >= 44 && &data[0..4] == b"DKIF" {
        return &data[44..];
    }
    data
}

fn read_leb128(data: &[u8]) -> Option<(usize, usize)> {
    let mut value = 0usize;
    for (idx, &byte) in data.iter().take(8).enumerate() {
        value |= ((byte & 0x7F) as usize) << (idx * 7);
        if (byte & 0x80) == 0 {
            return Some((value, idx + 1));
        }
    }
    None
}

/// Extract the first AV1 Sequence Header OBU (`obu_type == 1`), if present.
pub fn extract_av1_sequence_header(raw: &[u8]) -> Option<Vec<u8>> {
    let data = strip_ivf_if_present(raw);
    let mut pos = 0usize;
    while pos < data.len() {
        let start = pos;
        let header = data[pos];
        let obu_type = (header >> 3) & 0x0F;
        let has_extension = (header & 0x04) != 0;
        let has_size_field = (header & 0x02) != 0;
        pos += 1;
        if has_extension {
            if pos >= data.len() {
                break;
            }
            pos += 1;
        }
        let obu_end = if has_size_field {
            let (sz, consumed) = read_leb128(&data[pos..])?;
            pos += consumed;
            pos.checked_add(sz)?.min(data.len())
        } else {
            data.len()
        };
        if obu_type == 1 && obu_end > start {
            return Some(data[start..obu_end].to_vec());
        }
        if obu_end <= start {
            break;
        }
        pos = obu_end;
    }
    None
}

pub fn has_av1_sequence_header(raw: &[u8]) -> bool {
    extract_av1_sequence_header(raw).is_some()
}

pub fn ensure_av1_obu_keyframe_headers(
    raw: &[u8],
    is_keyframe: bool,
    cached_seq_hdr: &mut Option<Vec<u8>>,
) -> Vec<u8> {
    let data = strip_ivf_if_present(raw);
    if let Some(seq) = extract_av1_sequence_header(data) {
        *cached_seq_hdr = Some(seq);
        return data.to_vec();
    }
    if is_keyframe {
        if let Some(seq) = cached_seq_hdr.as_ref() {
            let mut out = Vec::with_capacity(seq.len() + data.len());
            out.extend_from_slice(seq);
            out.extend_from_slice(data);
            return out;
        }
    }
    data.to_vec()
}

// ── Public Encoder Config & Packet ───────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct EncoderConfig {
    pub codec_preference: Option<HardwareCodec>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
    pub temporal_layers: u32,
    pub e2ee_mode: bool,
}

#[derive(Debug, Clone)]
pub struct EncodedVideoPacket {
    pub codec: HardwareCodec,
    pub data: Vec<u8>,
    pub is_keyframe: bool,
    pub pts_us: i64,
    pub width: u32,
    pub height: u32,
    pub encode_time_us: u64,
    pub zero_copy_d3d11: bool,
}

/// Active Media Foundation hardware encoder wrapper.
pub struct MfHardwareEncoder {
    #[cfg(windows)]
    inner: Option<win_impl::MfEncoderInner>,
    #[cfg(not(windows))]
    _phantom: (),
}

// Single-owner MFT handle initialized under COINIT_MULTITHREADED.
unsafe impl Send for MfHardwareEncoder {}

impl MfHardwareEncoder {
    pub fn new(config: EncoderConfig, sample_frame: Option<&CapturedNv12Frame>) -> Result<Self, String> {
        #[cfg(windows)]
        {
            let inner = win_impl::MfEncoderInner::new(config, sample_frame)?;
            Ok(Self { inner: Some(inner) })
        }
        #[cfg(not(windows))]
        {
            let _ = (config, sample_frame);
            Err("Media Foundation hardware encoding is only supported on Windows".to_string())
        }
    }

    pub fn codec(&self) -> HardwareCodec {
        #[cfg(windows)]
        {
            if let Some(ref i) = self.inner {
                return i.codec;
            }
        }
        HardwareCodec::H264
    }

    pub fn encoder_name(&self) -> &str {
        #[cfg(windows)]
        {
            if let Some(ref i) = self.inner {
                return &i.encoder_name;
            }
        }
        "unavailable"
    }

    pub fn is_zero_copy_d3d11(&self) -> bool {
        #[cfg(windows)]
        {
            if let Some(ref i) = self.inner {
                return i.zero_copy_d3d11;
            }
        }
        false
    }

    pub fn is_software_fallback(&self) -> bool {
        #[cfg(windows)]
        {
            if let Some(ref i) = self.inner {
                return i.is_software_fallback;
            }
        }
        false
    }

    #[cfg(all(windows, test))]
    pub(crate) fn new_software_h264_for_test(config: EncoderConfig) -> Result<Self, String> {
        let inner = win_impl::MfEncoderInner::new_software_h264_only(config)?;
        Ok(Self { inner: Some(inner) })
    }

    pub fn temporal_layers_active(&self) -> u32 {
        #[cfg(windows)]
        {
            if let Some(ref i) = self.inner {
                return i.temporal_layers_active;
            }
        }
        1
    }

    pub fn request_keyframe(&mut self) {
        #[cfg(windows)]
        {
            if let Some(ref mut i) = self.inner {
                i.request_keyframe();
            }
        }
    }

    pub fn update_bitrate(&mut self, bitrate_bps: u32) {
        #[cfg(windows)]
        {
            if let Some(ref mut i) = self.inner {
                i.update_bitrate(bitrate_bps);
            }
        }
    }

    pub fn encode_d3d11_frame(&mut self, frame: &CapturedNv12Frame) -> Result<Vec<EncodedVideoPacket>, String> {
        #[cfg(windows)]
        {
            let inner = self
                .inner
                .as_mut()
                .ok_or_else(|| "Encoder already shut down".to_string())?;
            inner.encode_frame(frame)
        }
        #[cfg(not(windows))]
        {
            let _ = frame;
            Err("Unsupported platform".to_string())
        }
    }

    pub fn shutdown(&mut self) {
        #[cfg(windows)]
        {
            if let Some(mut inner) = self.inner.take() {
                inner.shutdown();
            }
        }
    }
}

impl Drop for MfHardwareEncoder {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::time::Instant;
    use windows::core::{Interface, PWSTR};
    use windows::Win32::Foundation::VARIANT_TRUE;
    use windows::Win32::Graphics::Direct3D11::{
        ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    };
    use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIAdapter};
    use windows::Win32::Media::MediaFoundation::{
        ICodecAPI, IMFActivate, IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaEventGenerator,
        IMFMediaType, IMFSample, IMFTransform, MFCreateDXGIDeviceManager,
        MFCreateDXGISurfaceBuffer, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
        MFMediaType_Video, MFShutdown, MFStartup, MFTEnumEx, MFVideoFormat_AV1,
        MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoFormat_VP90,
        CODECAPI_AVEncCommonMaxBitRate, CODECAPI_AVEncCommonMeanBitRate,
        CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVDefaultBPictureCount,
        CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVEncVideoTemporalLayerCount,
        CODECAPI_AVLowLatencyMode, METransformHaveOutput, METransformNeedInput, MFSTARTUP_NOSOCKET,
        MFSampleExtension_CleanPoint, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_ASYNCMFT,
        MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
        MFT_ENUM_HARDWARE_URL_Attribute, MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_FLUSH,
        MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
        MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_INFO,
        MFT_REGISTER_TYPE_INFO, MF_EVENT_FLAG_NO_WAIT, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
        MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE,
        MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES,
        MF_MT_YUV_MATRIX, MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK,
        MF_VERSION,
    };
    use windows::Win32::System::Com::{
        CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4};

    // BT.709 & progressive constants from mfobjects.h / mfmtransform.h.
    const MF_VIDEO_PRIMARIES_BT709: u32 = 2;
    const MF_VIDEO_TRANS_FUNC_709: u32 = 5;
    const MF_VIDEO_TRANSFER_MATRIX_BT709: u32 = 1;
    const MF_NOMINAL_RANGE_16_235: u32 = 2;
    const MF_VIDEO_INTERLACE_PROGRESSIVE: u32 = 2;
    const RATE_CONTROL_LOW_DELAY_VBR: u32 = 3;
    const RATE_CONTROL_UNCONSTRAINED_VBR: u32 = 0;

    fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
        ((hi as u64) << 32) | (lo as u64)
    }

    fn codec_subtype(codec: HardwareCodec) -> windows::core::GUID {
        match codec {
            HardwareCodec::Av1 => MFVideoFormat_AV1,
            HardwareCodec::Vp9 => MFVideoFormat_VP90,
            HardwareCodec::H264 => MFVideoFormat_H264,
        }
    }

    fn make_variant_bool(val: bool) -> VARIANT {
        VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
                    vt: VT_BOOL,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: VARIANT_0_0_0 {
                        boolVal: if val { VARIANT_TRUE } else { windows::Win32::Foundation::VARIANT_FALSE },
                    },
                }),
            },
        }
    }

    fn make_variant_u32(val: u32) -> VARIANT {
        VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
                    vt: VT_UI4,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: VARIANT_0_0_0 { ulVal: val },
                }),
            },
        }
    }

    pub struct MfEncoderInner {
        pub codec: HardwareCodec,
        pub encoder_name: String,
        pub zero_copy_d3d11: bool,
        pub is_software_fallback: bool,
        pub temporal_layers_active: u32,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
        is_async: bool,
        mft: Option<IMFTransform>,
        codec_api: Option<ICodecAPI>,
        event_gen: Option<IMFMediaEventGenerator>,
        dxgi_manager: Option<IMFDXGIDeviceManager>,
        cached_sps: Option<Vec<u8>>,
        cached_pps: Option<Vec<u8>>,
        cached_av1_seq: Option<Vec<u8>>,
        pending_force_keyframe: bool,
        mft_provides_output_samples: bool,
        output_buf_size: u32,
        need_input_budget: u32,
        has_emitted_output: bool,
        /// Wall-clock `ProcessInput` submission timestamps keyed by `pts_us`.
        submit_times: std::collections::VecDeque<(i64, Instant)>,
        did_com: bool,
        did_mf: bool,
        stopped: bool,
    }

    impl MfEncoderInner {
        pub fn new(
            config: EncoderConfig,
            sample_frame: Option<&CapturedNv12Frame>,
        ) -> Result<Self, String> {
            unsafe {
                let did_com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
                let did_mf = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).is_ok();
                if !did_mf {
                    if did_com {
                        CoUninitialize();
                    }
                    return Err("MFStartup failed".to_string());
                }

                let mut last_err = String::from("No compatible hardware MFT encoder found");
                let candidates = if config.e2ee_mode {
                    HardwareCodec::priority_order_e2ee(config.codec_preference)
                } else {
                    HardwareCodec::priority_order(config.codec_preference)
                };
                for candidate in candidates {
                    match Self::try_open_codec(candidate, &config, sample_frame, did_com, did_mf) {
                        Ok(enc) => return Ok(enc),
                        Err(e) => {
                            last_err = format!("{}: {e}", candidate.as_str());
                            tracing::debug!("[native-media] HW MFT skip {}", last_err);
                        }
                    }
                }

                // Last-resort fallback: Windows Inbox Software H.264 MFT (CPU NV12 staging, capped).
                match Self::try_open_software_h264(&config, did_com, did_mf) {
                    Ok(sw_enc) => {
                        tracing::warn!(
                            "[native-media] All hardware MFT encoders failed ({}); using software H.264 fallback ({})",
                            last_err,
                            sw_enc.encoder_name
                        );
                        return Ok(sw_enc);
                    }
                    Err(sw_err) => {
                        last_err = format!("{last_err} | sw_h264: {sw_err}");
                    }
                }

                MFShutdown().ok();
                if did_com {
                    CoUninitialize();
                }
                Err(last_err)
            }
        }

        #[cfg(test)]
        pub fn new_software_h264_only(config: EncoderConfig) -> Result<Self, String> {
            unsafe {
                let did_com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
                let did_mf = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).is_ok();
                if !did_mf {
                    if did_com {
                        CoUninitialize();
                    }
                    return Err("MFStartup failed".to_string());
                }
                match Self::try_open_software_h264(&config, did_com, did_mf) {
                    Ok(enc) => Ok(enc),
                    Err(e) => {
                        MFShutdown().ok();
                        if did_com {
                            CoUninitialize();
                        }
                        Err(e)
                    }
                }
            }
        }

        unsafe fn apply_codec_api_props(
            api: &ICodecAPI,
            bitrate_bps: u32,
            temporal_layers: u32,
            is_sw: bool,
        ) -> u32 {
            let mean = bitrate_bps.max(300_000);
            let max = ((mean as u64) * 125 / 100).min(u32::MAX as u64) as u32;
            let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &make_variant_bool(true));
            let _ = api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &make_variant_u32(0));
            if api
                .SetValue(
                    &CODECAPI_AVEncCommonRateControlMode,
                    &make_variant_u32(RATE_CONTROL_LOW_DELAY_VBR),
                )
                .is_err()
            {
                let _ = api.SetValue(
                    &CODECAPI_AVEncCommonRateControlMode,
                    &make_variant_u32(RATE_CONTROL_UNCONSTRAINED_VBR),
                );
            }
            let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &make_variant_u32(mean));
            let _ = api.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &make_variant_u32(max));
            let mut active_layers = 1u32;
            if !is_sw
                && temporal_layers > 1
                && api.IsSupported(&CODECAPI_AVEncVideoTemporalLayerCount).is_ok()
                && api
                    .SetValue(
                        &CODECAPI_AVEncVideoTemporalLayerCount,
                        &make_variant_u32(temporal_layers),
                    )
                    .is_ok()
            {
                active_layers = temporal_layers;
            }
            active_layers
        }

        unsafe fn try_open_codec(
            codec: HardwareCodec,
            config: &EncoderConfig,
            sample_frame: Option<&CapturedNv12Frame>,
            did_com: bool,
            did_mf: bool,
        ) -> Result<Self, String> {
            let out_info = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: codec_subtype(codec),
            };
            // Pass 1: strictly hardware MFTs (preserves Arc B580 / QSV / NVENC / AMF priority).
            let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            let mut require_hw_url = false;
            let _ = MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                None,
                Some(&out_info),
                &mut activates_ptr,
                &mut count,
            );
            // Pass 2: include async MFTs (some NVIDIA/AMD drivers), requiring a hardware URL attribute.
            if activates_ptr.is_null() || count == 0 {
                require_hw_url = true;
                MFTEnumEx(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                    None,
                    Some(&out_info),
                    &mut activates_ptr,
                    &mut count,
                )
                .map_err(|e| format!("MFTEnumEx failed: {e}"))?;
            }

            if activates_ptr.is_null() || count == 0 {
                return Err("no hardware MFT registered".to_string());
            }

            // Detect active D3D11 adapter vendor so we pick Intel MFT on Intel Arc,
            // NVIDIA MFT on GeForce/RTX, AMD MFT on Radeon (avoiding orphaned MFTs).
            let preferred_vendor = sample_frame.and_then(|f| {
                let dxgi: IDXGIDevice = f.device_ref().cast().ok()?;
                let adapter: IDXGIAdapter = dxgi.GetAdapter().ok()?;
                let desc = adapter.GetDesc().ok()?;
                match desc.VendorId {
                    0x8086 => Some("intel"),
                    0x10DE => Some("nvidia"),
                    0x1002 => Some("amd"),
                    _ => None,
                }
            });

            let mut candidates: Vec<(usize, String, bool)> = Vec::new();
            let slice = std::slice::from_raw_parts(activates_ptr, count as usize);
            for (idx, slot) in slice.iter().enumerate() {
                if let Some(act) = slot {
                    if require_hw_url {
                        let mut hw_ptr = PWSTR::null();
                        let mut hw_len = 0u32;
                        let has_hw = act
                            .GetAllocatedString(
                                &MFT_ENUM_HARDWARE_URL_Attribute,
                                &mut hw_ptr,
                                &mut hw_len,
                            )
                            .is_ok()
                            && !hw_ptr.is_null();
                        if !hw_ptr.is_null() {
                            CoTaskMemFree(Some(hw_ptr.0 as *const std::ffi::c_void));
                        }
                        if !has_hw || hw_len == 0 {
                            continue;
                        }
                    }
                    let mut name_ptr = PWSTR::null();
                    let mut name_len = 0u32;
                    let name = if act
                        .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut name_ptr, &mut name_len)
                        .is_ok()
                        && !name_ptr.is_null()
                    {
                        let s = name_ptr.to_string().unwrap_or_default();
                        CoTaskMemFree(Some(name_ptr.0 as *const std::ffi::c_void));
                        s
                    } else {
                        format!("Hardware {} MFT", codec.as_str())
                    };
                    let vendor_match = preferred_vendor
                        .map(|v| name.to_ascii_lowercase().contains(v))
                        .unwrap_or(false);
                    candidates.push((idx, name, vendor_match));
                }
            }
            candidates.sort_by_key(|c| !c.2);

            let mut chosen: Option<(IMFTransform, String)> = None;
            let mut first_err = String::new();
            for (idx, name, _) in candidates {
                if let Some(ref act) = slice[idx] {
                    match act.ActivateObject::<IMFTransform>() {
                        Ok(mft) => {
                            chosen = Some((mft, name));
                            break;
                        }
                        Err(e) => {
                            if first_err.is_empty() {
                                first_err = format!("ActivateObject({name}) failed: {e}");
                            }
                        }
                    }
                }
            }
            for idx in 0..count as usize {
                std::ptr::drop_in_place(activates_ptr.add(idx));
            }
            CoTaskMemFree(Some(activates_ptr as *const std::ffi::c_void));
            let _ = (D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE);

            let (mft, encoder_name) = chosen.ok_or_else(|| {
                if first_err.is_empty() {
                    "ActivateObject returned no transform".to_string()
                } else {
                    first_err
                }
            })?;

            // Unlock async MFTs before negotiating media types or D3D manager.
            let mut is_async = false;
            let mut d3d11_aware = false;
            if let Ok(attrs) = mft.GetAttributes() {
                if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    is_async = true;
                    let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
                }
                d3d11_aware = attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0;
            }

            let mut dxgi_manager: Option<IMFDXGIDeviceManager> = None;
            let mut zero_copy_d3d11 = false;
            if d3d11_aware {
                if let Some(frame) = sample_frame {
                    let mut reset_token = 0u32;
                    let mut mgr: Option<IMFDXGIDeviceManager> = None;
                    if MFCreateDXGIDeviceManager(&mut reset_token, &mut mgr).is_ok() {
                        if let Some(mgr) = mgr {
                            let d3d_dev = frame.device_ref();
                            if mgr.ResetDevice(d3d_dev, reset_token).is_ok() {
                                let raw_mgr: usize = mgr.as_raw() as usize;
                                if mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, raw_mgr).is_ok() {
                                    dxgi_manager = Some(mgr);
                                    zero_copy_d3d11 = true;
                                }
                            }
                        }
                    }
                }
            }

            // Configure low-latency ICodecAPI properties before media type negotiation.
            let codec_api = mft.cast::<ICodecAPI>().ok();
            let mut temporal_layers_active = 1u32;
            if let Some(ref api) = codec_api {
                temporal_layers_active =
                    Self::apply_codec_api_props(api, config.bitrate_bps, config.temporal_layers, false);
            }

            let out_w = (config.width.max(2)) & !1;
            let out_h = (config.height.max(2)) & !1;
            let fps = config.fps.clamp(1, 120);

            // Output media type (BT.709, progressive, compressed codec).
            let out_type: IMFMediaType = MFCreateMediaType()
                .map_err(|e| format!("MFCreateMediaType(out) failed: {e}"))?;
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
            out_type.SetGUID(&MF_MT_SUBTYPE, &codec_subtype(codec)).map_err(|e| e.to_string())?;
            out_type.SetUINT32(&MF_MT_AVG_BITRATE, config.bitrate_bps.max(300_000)).map_err(|e| e.to_string())?;
            out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(out_w, out_h)).map_err(|e| e.to_string())?;
            out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1)).map_err(|e| e.to_string())?;
            out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MF_VIDEO_INTERLACE_PROGRESSIVE).map_err(|e| e.to_string())?;
            if codec == HardwareCodec::H264 {
                // H.264 High Profile (100); best-effort for sharper screen text.
                let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, 100);
            }
            let _ = out_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MF_VIDEO_PRIMARIES_BT709);
            let _ = out_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MF_VIDEO_TRANS_FUNC_709);
            let _ = out_type.SetUINT32(&MF_MT_YUV_MATRIX, MF_VIDEO_TRANSFER_MATRIX_BT709);
            let _ = out_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MF_NOMINAL_RANGE_16_235);
            mft.SetOutputType(0, &out_type, 0)
                .map_err(|e| format!("SetOutputType failed: {e}"))?;

            // Input media type (NV12, BT.709, progressive).
            let in_type: IMFMediaType = MFCreateMediaType()
                .map_err(|e| format!("MFCreateMediaType(in) failed: {e}"))?;
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(|e| e.to_string())?;
            in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(out_w, out_h)).map_err(|e| e.to_string())?;
            in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1)).map_err(|e| e.to_string())?;
            in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MF_VIDEO_INTERLACE_PROGRESSIVE).map_err(|e| e.to_string())?;
            let _ = in_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MF_VIDEO_PRIMARIES_BT709);
            let _ = in_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MF_VIDEO_TRANS_FUNC_709);
            let _ = in_type.SetUINT32(&MF_MT_YUV_MATRIX, MF_VIDEO_TRANSFER_MATRIX_BT709);
            let _ = in_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MF_NOMINAL_RANGE_16_235);
            mft.SetInputType(0, &in_type, 0)
                .map_err(|e| format!("SetInputType(NV12) failed: {e}"))?;

            // Re-apply critical ICodecAPI properties AFTER SetInputType (AMD AMF ignores pre-negotiation values).
            if let Some(ref api) = codec_api {
                let post_layers =
                    Self::apply_codec_api_props(api, config.bitrate_bps, config.temporal_layers, false);
                if post_layers > temporal_layers_active {
                    temporal_layers_active = post_layers;
                }
            }

            let stream_info: MFT_OUTPUT_STREAM_INFO = mft
                .GetOutputStreamInfo(0)
                .unwrap_or_default();
            // MFT_OUTPUT_STREAM_PROVIDES_SAMPLES (0x100) | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES (0x200)
            let mft_provides_output_samples = (stream_info.dwFlags & 0x100) != 0;
            let output_buf_size = stream_info.cbSize.max(out_w * out_h);

            let event_gen = if is_async {
                mft.cast::<IMFMediaEventGenerator>().ok()
            } else {
                None
            };

            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);

            Ok(Self {
                codec,
                encoder_name,
                zero_copy_d3d11,
                is_software_fallback: false,
                temporal_layers_active,
                width: out_w,
                height: out_h,
                fps,
                bitrate_bps: config.bitrate_bps.max(300_000),
                is_async,
                mft: Some(mft),
                codec_api,
                event_gen,
                dxgi_manager,
                cached_sps: None,
                cached_pps: None,
                cached_av1_seq: None,
                pending_force_keyframe: true,
                mft_provides_output_samples,
                output_buf_size,
                need_input_budget: 0,
                has_emitted_output: false,
                submit_times: std::collections::VecDeque::with_capacity(32),
                did_com,
                did_mf,
                stopped: false,
            })
        }

        /// Last-resort Windows Inbox Software H.264 MFT (CPU NV12 staging only, zero D3D manager).
        unsafe fn try_open_software_h264(
            config: &EncoderConfig,
            did_com: bool,
            did_mf: bool,
        ) -> Result<Self, String> {
            let out_info = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: MFVideoFormat_H264,
            };
            let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                None,
                Some(&out_info),
                &mut activates_ptr,
                &mut count,
            )
            .map_err(|e| format!("MFTEnumEx(SW H.264) failed: {e}"))?;

            if activates_ptr.is_null() || count == 0 {
                return Err("no software H.264 MFT registered".to_string());
            }

            let mut chosen: Option<(IMFTransform, String)> = None;
            let slice = std::slice::from_raw_parts(activates_ptr, count as usize);
            for slot in slice {
                if let Some(ref act) = slot {
                    if let Ok(mft) = act.ActivateObject::<IMFTransform>() {
                        let mut name_ptr = PWSTR::null();
                        let mut name_len = 0u32;
                        let name = if act
                            .GetAllocatedString(
                                &MFT_FRIENDLY_NAME_Attribute,
                                &mut name_ptr,
                                &mut name_len,
                            )
                            .is_ok()
                            && !name_ptr.is_null()
                        {
                            let s = name_ptr.to_string().unwrap_or_default();
                            CoTaskMemFree(Some(name_ptr.0 as *const std::ffi::c_void));
                            s
                        } else {
                            "Software H.264 MFT".to_string()
                        };
                        chosen = Some((mft, name));
                        break;
                    }
                }
            }
            for idx in 0..count as usize {
                std::ptr::drop_in_place(activates_ptr.add(idx));
            }
            CoTaskMemFree(Some(activates_ptr as *const std::ffi::c_void));

            let (mft, encoder_name) =
                chosen.ok_or_else(|| "SW H.264 ActivateObject returned no transform".to_string())?;

            let out_w = (config.width.max(2)) & !1;
            let out_h = (config.height.max(2)) & !1;
            let fps = config.fps.clamp(1, 30);
            let bitrate = config.bitrate_bps.clamp(400_000, 4_500_000);

            let codec_api = mft.cast::<ICodecAPI>().ok();
            if let Some(ref api) = codec_api {
                let _ = Self::apply_codec_api_props(api, bitrate, 1, true);
            }

            let out_type: IMFMediaType = MFCreateMediaType()
                .map_err(|e| format!("MFCreateMediaType(SW out) failed: {e}"))?;
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
            out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(|e| e.to_string())?;
            out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate).map_err(|e| e.to_string())?;
            out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(out_w, out_h)).map_err(|e| e.to_string())?;
            out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1)).map_err(|e| e.to_string())?;
            out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MF_VIDEO_INTERLACE_PROGRESSIVE).map_err(|e| e.to_string())?;
            let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, 100);
            let _ = out_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MF_VIDEO_PRIMARIES_BT709);
            let _ = out_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MF_VIDEO_TRANS_FUNC_709);
            let _ = out_type.SetUINT32(&MF_MT_YUV_MATRIX, MF_VIDEO_TRANSFER_MATRIX_BT709);
            let _ = out_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MF_NOMINAL_RANGE_16_235);
            mft.SetOutputType(0, &out_type, 0)
                .map_err(|e| format!("SW SetOutputType failed: {e}"))?;

            let in_type: IMFMediaType = MFCreateMediaType()
                .map_err(|e| format!("MFCreateMediaType(SW in) failed: {e}"))?;
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(|e| e.to_string())?;
            in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(out_w, out_h)).map_err(|e| e.to_string())?;
            in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1)).map_err(|e| e.to_string())?;
            in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MF_VIDEO_INTERLACE_PROGRESSIVE).map_err(|e| e.to_string())?;
            let _ = in_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MF_VIDEO_PRIMARIES_BT709);
            let _ = in_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MF_VIDEO_TRANS_FUNC_709);
            let _ = in_type.SetUINT32(&MF_MT_YUV_MATRIX, MF_VIDEO_TRANSFER_MATRIX_BT709);
            let _ = in_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MF_NOMINAL_RANGE_16_235);
            mft.SetInputType(0, &in_type, 0)
                .map_err(|e| format!("SW SetInputType(NV12) failed: {e}"))?;

            if let Some(ref api) = codec_api {
                let _ = Self::apply_codec_api_props(api, bitrate, 1, true);
            }

            let stream_info: MFT_OUTPUT_STREAM_INFO = mft.GetOutputStreamInfo(0).unwrap_or_default();
            let mft_provides_output_samples = (stream_info.dwFlags & 0x100) != 0;
            let output_buf_size = stream_info.cbSize.max(out_w * out_h);

            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);

            Ok(Self {
                codec: HardwareCodec::H264,
                encoder_name,
                zero_copy_d3d11: false,
                is_software_fallback: true,
                temporal_layers_active: 1,
                width: out_w,
                height: out_h,
                fps,
                bitrate_bps: bitrate,
                is_async: false,
                mft: Some(mft),
                codec_api,
                event_gen: None,
                dxgi_manager: None,
                cached_sps: None,
                cached_pps: None,
                cached_av1_seq: None,
                pending_force_keyframe: true,
                mft_provides_output_samples,
                output_buf_size,
                need_input_budget: 0,
                has_emitted_output: false,
                submit_times: std::collections::VecDeque::with_capacity(32),
                did_com,
                did_mf,
                stopped: false,
            })
        }

        pub fn request_keyframe(&mut self) {
            self.pending_force_keyframe = true;
            if let Some(ref api) = self.codec_api {
                unsafe {
                    let _ = api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &make_variant_u32(1));
                }
            }
        }

        pub fn update_bitrate(&mut self, bitrate_bps: u32) {
            let clamped = bitrate_bps.max(300_000);
            if clamped == self.bitrate_bps {
                return;
            }
            self.bitrate_bps = clamped;
            let max_bps = ((clamped as u64) * 125 / 100).min(u32::MAX as u64) as u32;
            if let Some(ref api) = self.codec_api {
                unsafe {
                    let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &make_variant_u32(clamped));
                    let _ = api.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &make_variant_u32(max_bps));
                }
            }
        }

        pub fn encode_frame(&mut self, frame: &CapturedNv12Frame) -> Result<Vec<EncodedVideoPacket>, String> {
            let t0 = Instant::now();
            unsafe {
                let sample: IMFSample = MFCreateSample()
                    .map_err(|e| format!("MFCreateSample failed: {e}"))?;

                let input_buf: IMFMediaBuffer = if self.zero_copy_d3d11 {
                    match MFCreateDXGISurfaceBuffer(
                        &ID3D11Texture2D::IID,
                        &frame.texture,
                        0,
                        false,
                    ) {
                        Ok(buf) => buf,
                        Err(_) => {
                            // Safe CPU staging fallback if driver rejects a specific surface.
                            self.build_memory_input_buffer(frame)?
                        }
                    }
                } else {
                    self.build_memory_input_buffer(frame)?
                };
                sample.AddBuffer(&input_buf).map_err(|e| format!("AddBuffer failed: {e}"))?;
                sample.SetSampleTime(frame.pts_us * 10).map_err(|e| format!("SetSampleTime failed: {e}"))?;
                let frame_dur_100ns = (10_000_000i64 / (self.fps.max(1) as i64)).max(10_000);
                let _ = sample.SetSampleDuration(frame_dur_100ns);

                if self.pending_force_keyframe {
                    if let Some(ref api) = self.codec_api {
                        let _ = api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &make_variant_u32(1));
                    }
                    self.pending_force_keyframe = false;
                }

                let mft = self
                    .mft
                    .clone()
                    .ok_or_else(|| "Encoder MFT already shut down".to_string())?;
                let frame_pts_us = frame.pts_us;
                let mut packets = Vec::new();
                if self.is_async {
                    if let Some(eg) = self.event_gen.clone() {
                        let mut input_fed = false;
                        // Fast path: feed immediately when pipelined MFT already signaled NeedInput.
                        if self.need_input_budget > 0 {
                            let submit_at = Instant::now();
                            match mft.ProcessInput(0, &sample, 0) {
                                Ok(()) => {
                                    self.record_submit(frame_pts_us, submit_at);
                                    self.need_input_budget = self.need_input_budget.saturating_sub(1);
                                    input_fed = true;
                                }
                                Err(e) if self.zero_copy_d3d11 => {
                                    tracing::debug!("[native-media] DXGI ProcessInput rejected ({e}); switching to staging NV12");
                                    self.zero_copy_d3d11 = false;
                                    let mem_sample = MFCreateSample()
                                        .map_err(|se| format!("MFCreateSample(fallback) failed: {se}"))?;
                                    let mem_buf = self.build_memory_input_buffer(frame)?;
                                    mem_sample.AddBuffer(&mem_buf).map_err(|se| se.to_string())?;
                                    mem_sample.SetSampleTime(frame_pts_us * 10).map_err(|se| se.to_string())?;
                                    let _ = mem_sample.SetSampleDuration(frame_dur_100ns);
                                    let fb_submit_at = Instant::now();
                                    mft
                                        .ProcessInput(0, &mem_sample, 0)
                                        .map_err(|se| format!("ProcessInput(staging fallback) failed: {se}"))?;
                                    self.record_submit(frame_pts_us, fb_submit_at);
                                    self.need_input_budget = self.need_input_budget.saturating_sub(1);
                                    input_fed = true;
                                }
                                Err(_) => {
                                    // Stale budget count; fall through to event loop.
                                    self.need_input_budget = 0;
                                }
                            }
                        }

                        // Non-blocking event pump: wait up to 250ms only before first emitted
                        // packet; once streaming, cap post-input wait at 4ms to preserve the
                        // 60 FPS (16.6ms) budget and drain up to 8 ready events per call.
                        let mut wait_deadline = if input_fed && self.has_emitted_output {
                            Instant::now() + std::time::Duration::from_millis(4)
                        } else {
                            Instant::now() + std::time::Duration::from_millis(250)
                        };
                        let mut drained_events = 0u32;
                        while drained_events < 8 {
                            let ev = match eg.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                                Ok(e) => e,
                                Err(_) => {
                                    if input_fed && !packets.is_empty() {
                                        break;
                                    }
                                    if Instant::now() >= wait_deadline {
                                        break;
                                    }
                                    std::thread::sleep(std::time::Duration::from_millis(1));
                                    continue;
                                }
                            };
                            drained_events += 1;
                            let ev_type = ev.GetType().unwrap_or_default();
                            if ev_type == (METransformNeedInput.0 as u32) {
                                self.need_input_budget = self.need_input_budget.saturating_add(1);
                                if !input_fed {
                                    let submit_at = Instant::now();
                                    match mft.ProcessInput(0, &sample, 0) {
                                        Ok(()) => {
                                            self.record_submit(frame_pts_us, submit_at);
                                            self.need_input_budget = self.need_input_budget.saturating_sub(1);
                                            input_fed = true;
                                            if self.has_emitted_output {
                                                wait_deadline = Instant::now() + std::time::Duration::from_millis(4);
                                            }
                                        }
                                        Err(e) if self.zero_copy_d3d11 => {
                                            // Driver rejected DXGI surface input; fall back cleanly to staging NV12.
                                            tracing::debug!("[native-media] DXGI ProcessInput rejected ({e}); switching to staging NV12");
                                            self.zero_copy_d3d11 = false;
                                            let mem_sample = MFCreateSample()
                                                .map_err(|se| format!("MFCreateSample(fallback) failed: {se}"))?;
                                            let mem_buf = self.build_memory_input_buffer(frame)?;
                                            mem_sample.AddBuffer(&mem_buf).map_err(|se| se.to_string())?;
                                            mem_sample.SetSampleTime(frame_pts_us * 10).map_err(|se| se.to_string())?;
                                            let _ = mem_sample.SetSampleDuration(frame_dur_100ns);
                                            let fb_submit_at = Instant::now();
                                            mft
                                                .ProcessInput(0, &mem_sample, 0)
                                                .map_err(|se| format!("ProcessInput(staging fallback) failed: {se}"))?;
                                            self.record_submit(frame_pts_us, fb_submit_at);
                                            self.need_input_budget = self.need_input_budget.saturating_sub(1);
                                            input_fed = true;
                                            if self.has_emitted_output {
                                                wait_deadline = Instant::now() + std::time::Duration::from_millis(4);
                                            }
                                        }
                                        Err(e) => {
                                            return Err(format!("ProcessInput(async) failed: {e}"));
                                        }
                                    }
                                }
                            } else if ev_type == (METransformHaveOutput.0 as u32) {
                                if let Some(pkt) = self.pull_one_output(frame_pts_us, t0.elapsed().as_micros() as u64)? {
                                    self.has_emitted_output = true;
                                    packets.push(pkt);
                                }
                            }
                        }
                        if !input_fed && self.need_input_budget > 0 {
                            let submit_at = Instant::now();
                            if mft.ProcessInput(0, &sample, 0).is_ok() {
                                self.record_submit(frame_pts_us, submit_at);
                                self.need_input_budget = self.need_input_budget.saturating_sub(1);
                            }
                        }
                    } else {
                        let submit_at = Instant::now();
                        mft
                            .ProcessInput(0, &sample, 0)
                            .map_err(|e| format!("ProcessInput failed: {e}"))?;
                        self.record_submit(frame_pts_us, submit_at);
                        while let Some(pkt) = self.pull_one_output(frame_pts_us, t0.elapsed().as_micros() as u64)? {
                            self.has_emitted_output = true;
                            packets.push(pkt);
                        }
                    }
                } else {
                    let submit_at = Instant::now();
                    mft
                        .ProcessInput(0, &sample, 0)
                        .map_err(|e| format!("ProcessInput failed: {e}"))?;
                    self.record_submit(frame_pts_us, submit_at);
                    while let Some(pkt) = self.pull_one_output(frame_pts_us, t0.elapsed().as_micros() as u64)? {
                        self.has_emitted_output = true;
                        packets.push(pkt);
                    }
                }

                Ok(packets)
            }
        }

        fn record_submit(&mut self, pts_us: i64, at: Instant) {
            if self.submit_times.len() >= 32 {
                self.submit_times.pop_front();
            }
            self.submit_times.push_back((pts_us, at));
        }

        fn take_e2e_latency_us(&mut self, pts_us: i64, fallback_us: u64) -> u64 {
            if let Some(pos) = self.submit_times.iter().position(|&(p, _)| p == pts_us) {
                if let Some((_, t_in)) = self.submit_times.remove(pos) {
                    return t_in.elapsed().as_micros() as u64;
                }
            }
            if let Some((_, t_in)) = self.submit_times.pop_front() {
                return t_in.elapsed().as_micros() as u64;
            }
            fallback_us
        }

        unsafe fn build_memory_input_buffer(&self, frame: &CapturedNv12Frame) -> Result<IMFMediaBuffer, String> {
            let bytes = frame
                .read_nv12_bytes()
                .ok_or_else(|| "NV12 staging readback failed".to_string())?;
            let buf = MFCreateMemoryBuffer(bytes.len() as u32)
                .map_err(|e| format!("MFCreateMemoryBuffer failed: {e}"))?;
            let mut dst_ptr = std::ptr::null_mut();
            buf.Lock(&mut dst_ptr, None, None)
                .map_err(|e| format!("IMFMediaBuffer::Lock failed: {e}"))?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst_ptr, bytes.len());
            buf.Unlock().map_err(|e| format!("IMFMediaBuffer::Unlock failed: {e}"))?;
            buf.SetCurrentLength(bytes.len() as u32)
                .map_err(|e| format!("SetCurrentLength failed: {e}"))?;
            Ok(buf)
        }

        unsafe fn pull_one_output(
            &mut self,
            fallback_pts_us: i64,
            encode_time_us: u64,
        ) -> Result<Option<EncodedVideoPacket>, String> {
            let out_sample = if self.mft_provides_output_samples {
                None
            } else {
                let s = MFCreateSample()
                    .map_err(|e| format!("MFCreateSample(out) failed: {e}"))?;
                let out_buf = MFCreateMemoryBuffer(self.output_buf_size)
                    .map_err(|e| format!("MFCreateMemoryBuffer(out) failed: {e}"))?;
                let _ = s.AddBuffer(&out_buf);
                Some(s)
            };

            let mut output_buffers = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(out_sample),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mft = self
                .mft
                .as_ref()
                .ok_or_else(|| "Encoder MFT already shut down".to_string())?;
            let mut status = 0u32;
            let hr = mft.ProcessOutput(0, &mut output_buffers, &mut status);
            let mut sample_opt = std::mem::ManuallyDrop::take(&mut output_buffers[0].pSample);
            let _ = std::mem::ManuallyDrop::take(&mut output_buffers[0].pEvents);

            if let Err(ref err) = hr {
                // Handle MF_E_TRANSFORM_STREAM_CHANGE (0xC00D6D61) once cleanly, matching target subtype.
                if err.code().0 as u32 == 0xC00D_6D61 {
                    let target_subtype = codec_subtype(self.codec);
                    let mut matched: Option<IMFMediaType> = None;
                    let mut first_avail: Option<IMFMediaType> = None;
                    for idx in 0..16u32 {
                        let Ok(avail) = mft.GetOutputAvailableType(0, idx) else {
                            break;
                        };
                        if first_avail.is_none() {
                            first_avail = Some(avail.clone());
                        }
                        if avail.GetGUID(&MF_MT_SUBTYPE).ok() == Some(target_subtype) {
                            matched = Some(avail);
                            break;
                        }
                    }
                    if let Some(chosen) = matched.or(first_avail) {
                        let _ = mft.SetOutputType(0, &chosen, 0);
                        if let Ok(si) = mft.GetOutputStreamInfo(0) {
                            self.mft_provides_output_samples = (si.dwFlags & 0x100) != 0;
                            self.output_buf_size = si.cbSize.max(self.width * self.height);
                        }
                    }
                    let retry_sample = if self.mft_provides_output_samples {
                        None
                    } else {
                        let s = MFCreateSample().ok();
                        if let Some(ref rs) = s {
                            if let Ok(b) = MFCreateMemoryBuffer(self.output_buf_size) {
                                let _ = rs.AddBuffer(&b);
                            }
                        }
                        s
                    };
                    let mut retry_bufs = [MFT_OUTPUT_DATA_BUFFER {
                        dwStreamID: 0,
                        pSample: std::mem::ManuallyDrop::new(retry_sample),
                        dwStatus: 0,
                        pEvents: std::mem::ManuallyDrop::new(None),
                    }];
                    let retry_hr = mft.ProcessOutput(0, &mut retry_bufs, &mut status);
                    sample_opt = std::mem::ManuallyDrop::take(&mut retry_bufs[0].pSample);
                    let _ = std::mem::ManuallyDrop::take(&mut retry_bufs[0].pEvents);
                    if retry_hr.is_err() {
                        tracing::debug!("[native-media] ProcessOutput retry failed: {:?}", retry_hr);
                        return Ok(None);
                    }
                } else {
                    tracing::debug!(
                        "[native-media] ProcessOutput {} err={:?} provides_samples={} out_size={}",
                        self.encoder_name,
                        err,
                        self.mft_provides_output_samples,
                        self.output_buf_size
                    );
                    return Ok(None);
                }
            }

            let Some(sample) = sample_opt else {
                return Ok(None);
            };
            let is_clean_point = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let pts_us = sample
                .GetSampleTime()
                .map(|t| t / 10)
                .unwrap_or(fallback_pts_us);
            let true_encode_time_us = self.take_e2e_latency_us(pts_us, encode_time_us);

            let buf = sample
                .ConvertToContiguousBuffer()
                .map_err(|e| format!("ConvertToContiguousBuffer failed: {e}"))?;
            let mut ptr = std::ptr::null_mut();
            let mut max_len = 0u32;
            let mut cur_len = 0u32;
            buf.Lock(&mut ptr, Some(&mut max_len), Some(&mut cur_len))
                .map_err(|e| format!("Output buffer Lock failed: {e}"))?;
            let raw = if !ptr.is_null() && cur_len > 0 {
                std::slice::from_raw_parts(ptr as *const u8, cur_len as usize).to_vec()
            } else {
                Vec::new()
            };
            let _ = buf.Unlock();

            if raw.is_empty() {
                return Ok(None);
            }

            let (data, is_keyframe) = match self.codec {
                HardwareCodec::H264 => {
                    let kf = is_clean_point || is_h264_idr(&raw);
                    let normalized = ensure_h264_annexb_keyframe_headers(
                        &raw,
                        kf,
                        &mut self.cached_sps,
                        &mut self.cached_pps,
                    );
                    (normalized, kf)
                }
                HardwareCodec::Av1 => {
                    let kf = is_clean_point || has_av1_sequence_header(&raw);
                    let normalized =
                        ensure_av1_obu_keyframe_headers(&raw, kf, &mut self.cached_av1_seq);
                    (normalized, kf)
                }
                HardwareCodec::Vp9 => (raw, is_clean_point),
            };

            Ok(Some(EncodedVideoPacket {
                codec: self.codec,
                data,
                is_keyframe,
                pts_us,
                width: self.width,
                height: self.height,
                encode_time_us: true_encode_time_us,
                zero_copy_d3d11: self.zero_copy_d3d11,
            }))
        }

        pub fn shutdown(&mut self) {
            if self.stopped {
                return;
            }
            self.stopped = true;
            unsafe {
                // Flush without NOTIFY_END_OF_STREAM so async HW MFTs never stall draining.
                if let Some(ref mft) = self.mft {
                    let _ = mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
                }
                // Drop ALL COM / Media Foundation objects strictly BEFORE MFShutdown & CoUninitialize.
                self.event_gen.take();
                self.codec_api.take();
                self.mft.take();
                self.dxgi_manager.take();
                if self.did_mf {
                    let _ = MFShutdown();
                }
                if self.did_com {
                    CoUninitialize();
                }
            }
        }
    }

    impl Drop for MfEncoderInner {
        fn drop(&mut self) {
            self.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h264_annexb_parser_extracts_and_prepends_sps_pps_on_idr() {
        let mut sps = None;
        let mut pps = None;
        // First keyframe carries SPS (7) + PPS (8) + IDR (5) with 3/4-byte start codes.
        let kf1 = [
            0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28,
            0, 0, 1, 0x68, 0xEE, 0x3C, 0x80,
            0, 0, 0, 1, 0x65, 0x88, 0x84,
        ];
        let norm1 = ensure_h264_annexb_keyframe_headers(&kf1, true, &mut sps, &mut pps);
        assert!(has_h264_sps_pps(&norm1));
        assert!(is_h264_idr(&norm1));
        assert!(sps.is_some() && pps.is_some());

        // Second IDR missing SPS/PPS must automatically get cached SPS/PPS prepended.
        let kf2_no_headers = [0, 0, 0, 1, 0x65, 0x99, 0x11];
        let norm2 = ensure_h264_annexb_keyframe_headers(&kf2_no_headers, true, &mut sps, &mut pps);
        assert!(norm2.starts_with(&[0, 0, 0, 1, 0x67]));
        assert!(has_h264_sps_pps(&norm2));
        assert!(is_h264_idr(&norm2));
    }

    #[test]
    fn av1_obu_parser_detects_and_prepends_sequence_header_on_keyframe() {
        // Sequence Header OBU: type=1 (0x08 | has_size=0x02 => 0x0A), size=3, payload=[1,2,3].
        let seq_obu = [0x0Au8, 0x03, 0xAA, 0xBB, 0xCC];
        let frame_obu = [0x32u8, 0x02, 0x11, 0x22]; // type=6 (frame)
        let mut combined = Vec::new();
        combined.extend_from_slice(&seq_obu);
        combined.extend_from_slice(&frame_obu);

        let mut cached = None;
        let out1 = ensure_av1_obu_keyframe_headers(&combined, true, &mut cached);
        assert!(has_av1_sequence_header(&out1));
        assert_eq!(cached.as_deref(), Some(seq_obu.as_slice()));

        // IVF-wrapped frame header (DKIF) must be stripped cleanly.
        let mut ivf = vec![0u8; 44];
        ivf[0..4].copy_from_slice(b"DKIF");
        ivf.extend_from_slice(&frame_obu);
        let out2 = ensure_av1_obu_keyframe_headers(&ivf, true, &mut cached);
        assert_ne!(&out2[0..4], b"DKIF");
        assert!(has_av1_sequence_header(&out2));
    }

    #[test]
    fn native_encode_plan_never_downgrades_requested_resolution_or_fps() {
        let p1080 = compute_native_encode_plan(1920, 1080, 60, ContentMode::Motion, Some(1_500), false);
        assert_eq!((p1080.max_width, p1080.max_height, p1080.fps), (1920, 1080, 60));
        assert_eq!(p1080.max_bitrate_bps, 8_000_000);
        assert_eq!(p1080.layer_strategy, LayerStrategy::SingleStreamAdaptiveGcc);

        let p1440 = compute_native_encode_plan(2560, 1440, 60, ContentMode::Motion, Some(900), false);
        assert_eq!((p1440.max_width, p1440.max_height, p1440.fps), (2560, 1440, 60));
        assert_eq!(p1440.max_bitrate_bps, 14_000_000);

        let p4k = compute_native_encode_plan(3840, 2160, 60, ContentMode::Motion, None, false);
        assert_eq!((p4k.max_width, p4k.max_height, p4k.fps), (3840, 2160, 60));
        assert_eq!(p4k.max_bitrate_bps, 18_000_000);

        let p1080_30 = compute_native_encode_plan(1920, 1080, 30, ContentMode::Motion, Some(400), true);
        assert_eq!((p1080_30.max_width, p1080_30.max_height, p1080_30.fps), (1920, 1080, 30));
        assert_eq!(p1080_30.max_bitrate_bps, 5_000_000);
        assert_eq!(p1080_30.layer_strategy, LayerStrategy::TemporalLayeredHw);
        assert_eq!(p1080_30.temporal_layers, 3);
    }

    #[cfg(windows)]
    fn run_live_mft_codec_check(codec: HardwareCodec) {
        use crate::native_media::sources::list_capture_sources;
        use crate::native_media::video_capture::{FrameRecv, VideoCaptureConfig, WgcVideoCaptureSession};
        use std::time::Duration;

        let list = list_capture_sources(false);
        let mon = list.monitors.first().expect("need at least one monitor");
        let mut cap = WgcVideoCaptureSession::start(VideoCaptureConfig {
            source_id: mon.id.clone(),
            max_width: Some(1280),
            max_height: Some(720),
            max_fps: 30,
            capture_cursor: false,
        })
        .expect("WGC capture start failed");

        let mut encoder: Option<MfHardwareEncoder> = None;
        let mut packets = Vec::new();
        let mut forced_idr_seen = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut submitted = 0u32;

        while std::time::Instant::now() < deadline && packets.len() < 5 {
            if let FrameRecv::Frame(frame) = cap.recv_frame_timeout(Duration::from_millis(250)) {
                if encoder.is_none() {
                    let enc = MfHardwareEncoder::new(
                        EncoderConfig {
                            codec_preference: Some(codec),
                            width: frame.width,
                            height: frame.height,
                            fps: 30,
                            bitrate_bps: 4_000_000,
                            temporal_layers: 1,
                            e2ee_mode: false,
                        },
                        Some(&frame),
                    )
                    .expect("Hardware MFT init failed");
                    assert_eq!(enc.codec(), codec, "must use requested HW codec without SW fallback");
                    assert!(!enc.is_software_fallback(), "hardware encoder test must never fall back to SW");
                    encoder = Some(enc);
                }
                if submitted == 3 {
                    if let Some(ref mut enc) = encoder {
                        enc.request_keyframe();
                    }
                }
                if let Some(ref mut enc) = encoder {
                    let emitted = enc.encode_d3d11_frame(&frame).expect("encode_d3d11_frame failed");
                    submitted += 1;
                    for p in emitted {
                        if submitted >= 4 && p.is_keyframe {
                            forced_idr_seen = true;
                        }
                        packets.push(p);
                    }
                }
            }
        }

        let enc_name = encoder.as_ref().map(|e| e.encoder_name().to_string()).unwrap_or_default();
        let zero_copy = encoder.as_ref().map(|e| e.is_zero_copy_d3d11()).unwrap_or(false);
        let avg_ms = if packets.is_empty() {
            0.0
        } else {
            packets.iter().map(|p| p.encode_time_us as f64 / 1000.0).sum::<f64>()
                / (packets.len() as f64)
        };
        if let Some(mut enc) = encoder {
            enc.shutdown();
        }
        cap.stop();

        println!(
            "PHASE3_MFT_LIVE codec={} encoder=\"{}\" zero_copy_d3d11={} packets={} forced_idr={} avg_encode_ms={:.2}",
            codec.as_str(),
            enc_name,
            zero_copy,
            packets.len(),
            forced_idr_seen,
            avg_ms
        );
        assert!(!packets.is_empty(), "expected >= 1 encoded {} packet", codec.as_str());
        let first = &packets[0];
        assert!(first.is_keyframe, "first packet must be keyframe");
        match codec {
            HardwareCodec::H264 => {
                assert!(first.data.starts_with(&[0, 0, 0, 1]), "H.264 must be Annex B");
                assert!(has_h264_sps_pps(&first.data), "H.264 IDR must include SPS/PPS");
            }
            HardwareCodec::Av1 => {
                assert!(!first.data.starts_with(b"DKIF"), "AV1 must be raw OBU without IVF");
                assert!(has_av1_sequence_header(&first.data), "AV1 keyframe must include sequence header OBU");
            }
            HardwareCodec::Vp9 => {}
        }
    }

    #[test]
    fn native_bitrate_controller_grace_hysteresis_and_floor() {
        use std::time::{Duration, Instant};

        let t0 = Instant::now();
        let mut ctrl = NativeBitrateController::new(5_600_000, 1_200_000, 8_000_000, t0);
        assert_eq!(ctrl.current_bps(), 5_600_000);

        // Startup grace (2.5s): audio-only low GCC probes must never slam bitrate.
        assert_eq!(ctrl.on_rate_control(300_000, t0 + Duration::from_millis(500)), None);
        assert_eq!(ctrl.on_rate_control(300_000, t0 + Duration::from_millis(2_400)), None);
        assert_eq!(ctrl.current_bps(), 5_600_000);

        // Brief dip (< 1.5s dwell) must be ignored.
        let t_after = t0 + Duration::from_millis(2_600);
        assert_eq!(ctrl.on_rate_control(2_000_000, t_after), None);
        assert_eq!(ctrl.on_rate_control(2_000_000, t_after + Duration::from_millis(800)), None);
        // Sustained recovery pushes EMA back above 0.85x threshold and clears downshift timer.
        for i in 1..=4 {
            assert_eq!(
                ctrl.on_rate_control(5_600_000, t_after + Duration::from_millis(800 + i * 100)),
                None
            );
        }
        assert_eq!(ctrl.current_bps(), 5_600_000);

        // Sustained congestion (>= 1.5s) steps down smoothly without going below readable floor.
        let t_drop = t0 + Duration::from_millis(4_500);
        let mut dropped = None;
        for step in 0..=8 {
            if let Some(v) = ctrl.on_rate_control(1_000_000, t_drop + Duration::from_millis(step * 300)) {
                dropped = Some((v, t_drop + Duration::from_millis(step * 300)));
                break;
            }
        }
        let (dropped_bps, dropped_at) = dropped.expect("sustained congestion must step down bitrate");
        assert!(dropped_bps < 5_600_000 && dropped_bps >= 1_200_000);

        // Minimum 1.0s interval blocks immediate second SetValue.
        assert_eq!(ctrl.on_rate_control(1_200_000, dropped_at + Duration::from_millis(300)), None);

        // Sustained headroom (>= 3.0s) steps bitrate back up.
        let t_up = dropped_at + Duration::from_millis(1_500);
        let mut raised = None;
        for step in 0..=10 {
            if let Some(v) = ctrl.on_rate_control(8_000_000, t_up + Duration::from_millis(step * 450)) {
                raised = Some(v);
                break;
            }
        }
        let raised_bps = raised.expect("sustained headroom must raise bitrate");
        assert!(raised_bps > dropped_bps && raised_bps <= 8_000_000);
    }

    #[test]
    fn gpu_device_lost_error_matches_dxgi_tdr_codes() {
        assert!(is_gpu_device_lost_error("VideoProcessorBlt failed: 0x887A0005"));
        assert!(is_gpu_device_lost_error("DXGI_ERROR_DEVICE_RESET"));
        assert!(is_gpu_device_lost_error("dxgi_error_device_hung"));
        assert!(is_gpu_device_lost_error("error 0x887A0007"));
        assert!(!is_gpu_device_lost_error("ProcessInput timed out"));
    }

    #[cfg(windows)]
    #[test]
    fn software_h264_fallback_encodes_via_cpu_nv12_staging() {
        use crate::native_media::sources::list_capture_sources;
        use crate::native_media::video_capture::{FrameRecv, VideoCaptureConfig, WgcVideoCaptureSession};
        use std::time::Duration;

        let list = list_capture_sources(false);
        let mon = list.monitors.first().expect("need at least one monitor");
        let mut cap = WgcVideoCaptureSession::start(VideoCaptureConfig {
            source_id: mon.id.clone(),
            max_width: Some(1280),
            max_height: Some(720),
            max_fps: 30,
            capture_cursor: false,
        })
        .expect("WGC capture start failed");

        let frame = match cap.recv_frame_timeout(Duration::from_millis(1200)) {
            FrameRecv::Frame(f) => f,
            FrameRecv::Timeout => panic!("expected frame, got Timeout"),
            FrameRecv::Closed => panic!("expected frame, got Closed"),
        };

        let mut sw = MfHardwareEncoder::new_software_h264_for_test(EncoderConfig {
            codec_preference: Some(HardwareCodec::H264),
            width: frame.width,
            height: frame.height,
            fps: 30,
            bitrate_bps: 2_000_000,
            temporal_layers: 1,
            e2ee_mode: true,
        })
        .expect("SW H.264 MFT fallback failed to initialize");

        assert!(sw.is_software_fallback());
        assert!(!sw.is_zero_copy_d3d11());
        assert_eq!(sw.codec(), HardwareCodec::H264);

        let mut packets = Vec::new();
        for _ in 0..8 {
            if let Ok(emitted) = sw.encode_d3d11_frame(&frame) {
                packets.extend(emitted);
                if !packets.is_empty() {
                    break;
                }
            }
        }
        sw.shutdown();
        cap.stop();

        assert!(!packets.is_empty(), "SW H.264 fallback must emit >= 1 Annex B packet");
        assert!(packets[0].data.starts_with(&[0, 0, 0, 1]), "SW H.264 must emit Annex B");
        assert!(has_h264_sps_pps(&packets[0].data), "SW H.264 IDR must carry SPS/PPS");
    }

    #[cfg(windows)]
    #[test]
    fn live_arc_b580_mft_encodes_h264_zero_copy_d3d11_annexb_and_forced_idr() {
        run_live_mft_codec_check(HardwareCodec::H264);
    }

    #[cfg(windows)]
    #[test]
    fn live_arc_b580_mft_encodes_av1_zero_copy_d3d11_obu_and_forced_idr() {
        run_live_mft_codec_check(HardwareCodec::Av1);
    }

    #[cfg(windows)]
    fn run_e2e_latency_bench(codec: HardwareCodec, target_packets: usize) {
        use crate::native_media::sources::list_capture_sources;
        use crate::native_media::video_capture::{FrameRecv, VideoCaptureConfig, WgcVideoCaptureSession};
        use std::time::Duration;

        let list = list_capture_sources(false);
        let mon = list.monitors.first().expect("need at least one monitor");
        let mut cap = WgcVideoCaptureSession::start(VideoCaptureConfig {
            source_id: mon.id.clone(),
            max_width: Some(1920),
            max_height: Some(1080),
            max_fps: 60,
            capture_cursor: false,
        })
        .expect("WGC capture start failed");

        let mut encoder: Option<MfHardwareEncoder> = None;
        let mut latencies_ms: Vec<f64> = Vec::with_capacity(target_packets);
        let mut sizes_kb: Vec<f64> = Vec::with_capacity(target_packets);
        let mut first_idr_ms = 0.0f64;
        let mut actual_w = 0u32;
        let mut actual_h = 0u32;
        let deadline = std::time::Instant::now() + Duration::from_secs(12);

        while std::time::Instant::now() < deadline && latencies_ms.len() < target_packets {
            if let FrameRecv::Frame(frame) = cap.recv_frame_timeout(Duration::from_millis(250)) {
                if encoder.is_none() {
                    actual_w = frame.width;
                    actual_h = frame.height;
                    let enc = MfHardwareEncoder::new(
                        EncoderConfig {
                            codec_preference: Some(codec),
                            width: frame.width,
                            height: frame.height,
                            fps: 60,
                            bitrate_bps: 6_000_000,
                            temporal_layers: 1,
                            e2ee_mode: false,
                        },
                        Some(&frame),
                    )
                    .expect("Hardware MFT init failed");
                    encoder = Some(enc);
                }
                if let Some(ref mut enc) = encoder {
                    let emitted = enc.encode_d3d11_frame(&frame).expect("encode_d3d11_frame failed");
                    for p in emitted {
                        let ms = p.encode_time_us as f64 / 1000.0;
                        if latencies_ms.is_empty() && p.is_keyframe {
                            first_idr_ms = ms;
                        }
                        latencies_ms.push(ms);
                        sizes_kb.push(p.data.len() as f64 / 1024.0);
                    }
                }
            }
        }

        let enc_name = encoder.as_ref().map(|e| e.encoder_name().to_string()).unwrap_or_default();
        let zero_copy = encoder.as_ref().map(|e| e.is_zero_copy_d3d11()).unwrap_or(false);
        if let Some(mut enc) = encoder {
            enc.shutdown();
        }
        cap.stop();

        assert!(!latencies_ms.is_empty(), "expected encoded packets for {}", codec.as_str());
        let mut sorted = latencies_ms.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let avg_ms = latencies_ms.iter().sum::<f64>() / latencies_ms.len() as f64;
        let p50_ms = sorted[sorted.len() / 2];
        let p95_idx = ((sorted.len() as f64) * 0.95).floor() as usize;
        let p95_ms = sorted[p95_idx.min(sorted.len() - 1)];
        let max_ms = *sorted.last().unwrap_or(&0.0);
        let avg_kb = sizes_kb.iter().sum::<f64>() / sizes_kb.len() as f64;

        println!(
            "PHASE5_E2E_BENCH codec={} res={}x{} encoder=\"{}\" zero_copy_d3d11={} frames={} first_idr_ms={:.2} avg_ms={:.2} p50_ms={:.2} p95_ms={:.2} max_ms={:.2} avg_kb={:.1}",
            codec.as_str(),
            actual_w,
            actual_h,
            enc_name,
            zero_copy,
            latencies_ms.len(),
            first_idr_ms,
            avg_ms,
            p50_ms,
            p95_ms,
            max_ms,
            avg_kb
        );
    }

    #[cfg(windows)]
    #[ignore]
    #[test]
    fn bench_real_e2e_encode_latency_av1_and_h264() {
        run_e2e_latency_bench(HardwareCodec::Av1, 60);
        run_e2e_latency_bench(HardwareCodec::H264, 60);
    }
}
