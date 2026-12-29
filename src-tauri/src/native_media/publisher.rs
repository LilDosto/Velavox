//! Companion `screen:<userId>` LiveKit publisher powered by WGC GPU BT.709
//! capture, Media Foundation Hardware MFT (`PreEncoded`), WASAPI Process
//! Loopback (`48 kHz` stereo Opus), and `HKDF` SFrame E2EE.

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use livekit::e2ee::key_provider::{KeyDerivationAlgorithm, KeyProvider, KeyProviderOptions};
use livekit::e2ee::{E2eeOptions, EncryptionType};
use livekit::options::{
    AudioEncoding, FecProtection, TrackPublishOptions, VideoCodec, VideoEncoderBackend,
    VideoEncoding,
};
use livekit::prelude::*;
use livekit::webrtc::audio_frame::AudioFrame;
use livekit::webrtc::audio_source::native::NativeAudioSource;
use livekit::webrtc::audio_source::AudioSourceOptions;
use livekit::webrtc::video_frame::{EncodedFrameType, EncodedVideoCodec, EncodedVideoFrame};
use livekit::webrtc::video_source::native::NativeVideoSource;
use livekit::webrtc::video_source::{RtcVideoSource, VideoResolution};
use serde::{Deserialize, Serialize};
use tauri::Emitter;
use tokio::sync::Mutex as AsyncMutex;

use crate::native_media::audio_capture::{
    AudioCaptureBackendUsed, AudioCaptureMode, WasapiLoopbackSession, AUDIO_CHANNELS,
    AUDIO_FRAME_SAMPLES_PER_CH, AUDIO_SAMPLE_RATE,
};
use crate::native_media::encoder::{
    compute_native_encode_plan, ContentMode, EncoderConfig, HardwareCodec, LayerStrategy,
    MfHardwareEncoder,
};
use crate::native_media::video_capture::{
    align_even_dimensions, CapturedNv12Frame, FrameRecv, GpuNv12Downscaler, VideoCaptureConfig,
    WgcVideoCaptureSession,
};

pub const PRIMARY_SCREEN_TRACK_NAME: &str = "screen";
pub const LOW_SCREEN_TRACK_NAME: &str = "screen-low";
pub const KEY_RING_SIZE: u64 = 16;

const STARTUP_IDR_DELAYS_MS: [u64; 3] = [500, 1500, 3000];
const PERIODIC_IDR_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeShareRequest {
    pub channel_id: String,
    pub source_id: String,
    pub source_kind: String, // "window" | "monitor"
    pub source_pid: Option<u32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: u32,
    pub content_mode: String, // "motion" | "detail"
    pub codec_pref: Option<String>,
    pub audio_mode: String, // "app" | "system" | "none"
    pub estimated_uplink_kbps: Option<u32>,
    #[serde(default)]
    pub e2ee_key_index: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeShareSettingsUpdate {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: u32,
    pub audio_enabled: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecondaryLayerRequest {
    pub enabled: bool,
    pub max_height: Option<u32>,
    pub fps: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SecondaryLayerPlan {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub max_bitrate_bps: u32,
    pub min_bitrate_bps: u32,
}

/// Compute the on-demand secondary spatial layer (`720p30` / `480p30`) for strong
/// senders. Returns `None` when the primary sender is on a weak uplink or when the
/// primary resolution is already at/below the requested ceiling (never upscale).
pub(crate) fn resolve_secondary_layer_plan(
    primary_strategy: LayerStrategy,
    primary_w: u32,
    primary_h: u32,
    req: &SecondaryLayerRequest,
) -> Option<SecondaryLayerPlan> {
    if !req.enabled {
        return None;
    }
    if primary_strategy == LayerStrategy::SingleStreamWeakUplink {
        return None;
    }
    let target_h = req.max_height.unwrap_or(720).clamp(360, 720);
    if primary_h <= target_h {
        return None;
    }
    let target_w = if target_h <= 480 { 854 } else { 1280 };
    let (width, height) = align_even_dimensions(primary_w, primary_h, Some(target_w), Some(target_h));
    if width >= primary_w && height >= primary_h {
        return None;
    }
    let fps = req.fps.unwrap_or(30).clamp(15, 30);
    let (max_bitrate_bps, min_bitrate_bps) = if height <= 480 {
        (800_000, 250_000)
    } else {
        (1_400_000, 350_000)
    };
    Some(SecondaryLayerPlan {
        width,
        height,
        fps,
        max_bitrate_bps,
        min_bitrate_bps,
    })
}

#[derive(Clone)]
struct SecondaryTrackSlot {
    source: NativeVideoSource,
    codec: HardwareCodec,
    plan: SecondaryLayerPlan,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeShareStatus {
    pub active: bool,
    pub channel_id: Option<String>,
    pub source_id: Option<String>,
    pub codec: Option<String>,
    pub encoder_name: Option<String>,
    pub zero_copy_d3d11: bool,
    pub audio_backend: Option<String>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub frames_encoded: u64,
    pub keyframes_sent: u64,
    pub e2ee_epoch: u64,
    pub secondary_active: bool,
    pub secondary_width: u32,
    pub secondary_height: u32,
    pub secondary_fps: u32,
}

struct ShareTelemetry {
    frames_encoded: AtomicU64,
    keyframes_sent: AtomicU64,
    bitrate_bps: AtomicU64,
    width: AtomicU64,
    height: AtomicU64,
    e2ee_epoch: AtomicU64,
    secondary_active: AtomicBool,
    secondary_width: AtomicU64,
    secondary_height: AtomicU64,
    secondary_fps: AtomicU64,
}

struct ActiveAudioHandle {
    stop_flag: Arc<AtomicBool>,
    task: tauri::async_runtime::JoinHandle<()>,
    track_sid: TrackSid,
    backend_name: String,
}

struct ActiveNativeShare {
    gen: u64,
    app_handle: Option<tauri::AppHandle>,
    channel_id: String,
    source_id: String,
    source_kind: String,
    source_pid: Option<u32>,
    requested_width: Option<u32>,
    requested_height: Option<u32>,
    content_mode: ContentMode,
    estimated_uplink_kbps: Option<u32>,
    codec: HardwareCodec,
    encoder_name: String,
    zero_copy_d3d11: bool,
    primary_strategy: LayerStrategy,
    primary_width: u32,
    primary_height: u32,
    min_bitrate_bps: u32,
    max_bitrate_bps: u32,
    fps: u32,
    e2ee_key_index: AtomicI32,
    session_stop_flag: Arc<AtomicBool>,
    video_stop_flag: Arc<AtomicBool>,
    manual_keyframe_flag: Arc<AtomicBool>,
    key_provider: KeyProvider,
    telemetry: Arc<ShareTelemetry>,
    room: Arc<Room>,
    primary_video_source: NativeVideoSource,
    secondary_slot: Arc<std::sync::Mutex<Option<SecondaryTrackSlot>>>,
    secondary_track_sid: Option<TrackSid>,
    video_thread: Option<std::thread::JoinHandle<()>>,
    audio_handle: Option<ActiveAudioHandle>,
}

static MANAGER: OnceLock<AsyncMutex<Option<ActiveNativeShare>>> = OnceLock::new();
static LIFECYCLE_LOCK: OnceLock<AsyncMutex<()>> = OnceLock::new();
static ACTIVE_STOP_FLAG: OnceLock<std::sync::Mutex<Option<Arc<AtomicBool>>>> = OnceLock::new();
static SHARE_GEN: AtomicU64 = AtomicU64::new(0);

fn manager() -> &'static AsyncMutex<Option<ActiveNativeShare>> {
    MANAGER.get_or_init(|| AsyncMutex::new(None))
}

fn lifecycle_lock() -> &'static AsyncMutex<()> {
    LIFECYCLE_LOCK.get_or_init(|| AsyncMutex::new(()))
}

fn active_stop_flag() -> &'static std::sync::Mutex<Option<Arc<AtomicBool>>> {
    ACTIVE_STOP_FLAG.get_or_init(|| std::sync::Mutex::new(None))
}

fn signal_active_stop_immediately() {
    if let Ok(guard) = active_stop_flag().lock() {
        if let Some(ref flag) = *guard {
            flag.store(true, Ordering::Release);
        }
    }
}

/// Match WebView2 `ParticipantKeyHandler.ts:171` (`keyIndex % keyringSize`).
pub(crate) fn e2ee_key_index_for_epoch(epoch: u64) -> i32 {
    (epoch % KEY_RING_SIZE) as i32
}

/// Set the active SFrame `key_index` on every registered `FrameCryptor` in `room`.
/// `livekit-0.15.0`'s `E2eeManager::setup_rtp_sender` creates cryptors at `key_index = 0`
/// and never propagates `KeyProvider::latest_key_index`.
fn apply_e2ee_key_index(room: &Room, idx: i32) {
    for (_, fc) in room.e2ee_manager().frame_cryptors() {
        fc.set_key_index(idx);
    }
}

fn hw_to_lk_codec(c: HardwareCodec) -> VideoCodec {
    match c {
        HardwareCodec::Av1 => VideoCodec::AV1,
        HardwareCodec::Vp9 => VideoCodec::VP9,
        HardwareCodec::H264 => VideoCodec::H264,
    }
}

fn hw_to_encoded_codec(c: HardwareCodec) -> EncodedVideoCodec {
    match c {
        HardwareCodec::Av1 => EncodedVideoCodec::AV1,
        HardwareCodec::Vp9 => EncodedVideoCodec::VP9,
        HardwareCodec::H264 => EncodedVideoCodec::H264,
    }
}

fn audio_backend_label(b: AudioCaptureBackendUsed) -> &'static str {
    match b {
        AudioCaptureBackendUsed::ProcessLoopbackIncludeTree => "process_loopback_app",
        AudioCaptureBackendUsed::ProcessLoopbackExcludeSelf => "process_loopback_system_no_self",
        AudioCaptureBackendUsed::StandardSystemLoopback => "system_loopback",
    }
}

fn build_hkdf_key_provider(e2ee_key_b64: &str, mls_epoch: u64) -> Result<(KeyProvider, i32), String> {
    let raw_key = STANDARD
        .decode(e2ee_key_b64.trim())
        .map_err(|_| "Invalid base64 E2EE media key".to_string())?;
    if raw_key.is_empty() {
        return Err("Empty E2EE media key".to_string());
    }
    let idx = e2ee_key_index_for_epoch(mls_epoch);
    let opts = KeyProviderOptions {
        ratchet_salt: b"LKFrameEncryptionKey".to_vec(),
        ratchet_window_size: 4,
        key_ring_size: KEY_RING_SIZE as i32,
        key_derivation_algorithm: KeyDerivationAlgorithm::HKDF,
        ..Default::default()
    };
    let kp = KeyProvider::with_shared_key(opts, raw_key.clone());
    if idx != 0 {
        kp.set_shared_key(raw_key, idx);
    }
    Ok((kp, idx))
}

async fn start_audio_capture_and_publish(
    room: &Room,
    source_kind: &str,
    source_pid: Option<u32>,
    audio_mode: &str,
    key_idx: i32,
) -> Option<ActiveAudioHandle> {
    if audio_mode == "none" {
        return None;
    }
    let mode = if source_kind == "window" && audio_mode == "app" {
        source_pid.map(|pid| AudioCaptureMode::AppProcessTree { target_pid: pid })
    } else {
        Some(AudioCaptureMode::SystemExcludingSelf {
            exclude_pid: std::process::id(),
        })
    }?;
    let mut wasapi = WasapiLoopbackSession::start(mode).ok()?;
    let backend_name = audio_backend_label(wasapi.stats().backend).to_string();
    let audio_source = NativeAudioSource::new(
        AudioSourceOptions {
            echo_cancellation: false,
            noise_suppression: false,
            auto_gain_control: false,
        },
        AUDIO_SAMPLE_RATE,
        AUDIO_CHANNELS as u32,
        100,
    );
    let audio_track = LocalAudioTrack::create_audio_track(
        "screen-audio",
        RtcAudioSource::Native(audio_source.clone()),
    );
    let audio_pub_opts = TrackPublishOptions {
        source: TrackSource::ScreenshareAudio,
        dtx: false,
        red: true,
        audio_encoding: Some(AudioEncoding {
            max_bitrate: 128_000,
        }),
        ..Default::default()
    };
    let pub_res = match room
        .local_participant()
        .publish_track(LocalTrack::Audio(audio_track), audio_pub_opts)
        .await
    {
        Ok(p) => p,
        Err(_) => {
            wasapi.stop();
            return None;
        }
    };
    apply_e2ee_key_index(room, key_idx);

    let a_stop = Arc::new(AtomicBool::new(false));
    let (pcm_tx, mut pcm_rx) = tokio::sync::mpsc::channel(16);
    let a_stop_thread = Arc::clone(&a_stop);
    let _audio_bridge = std::thread::Builder::new()
        .name("velavox-native-audio-bridge".to_string())
        .spawn(move || {
            while !a_stop_thread.load(Ordering::Acquire) {
                if let Some(f) = wasapi.recv_frame_timeout(Duration::from_millis(20)) {
                    if pcm_tx.blocking_send(f).is_err() {
                        break;
                    }
                }
            }
            wasapi.stop();
        });
    let a_stop_task = Arc::clone(&a_stop);
    let task = tauri::async_runtime::spawn(async move {
        while !a_stop_task.load(Ordering::Acquire) {
            match tokio::time::timeout(Duration::from_millis(40), pcm_rx.recv()).await {
                Ok(Some(f)) => {
                    let af = AudioFrame {
                        data: Cow::Borrowed(&f.samples),
                        sample_rate: AUDIO_SAMPLE_RATE,
                        num_channels: AUDIO_CHANNELS as u32,
                        samples_per_channel: AUDIO_FRAME_SAMPLES_PER_CH as u32,
                    };
                    let _ = audio_source.capture_frame(&af).await;
                }
                Ok(None) => break,
                Err(_) => continue,
            }
        }
    });

    Some(ActiveAudioHandle {
        stop_flag: a_stop,
        task,
        track_sid: pub_res.sid(),
        backend_name,
    })
}

async fn stop_audio_handle(room: &Room, handle: ActiveAudioHandle) {
    handle.stop_flag.store(true, Ordering::Release);
    let _ = handle.task.await;
    let _ = room.local_participant().unpublish_track(&handle.track_sid).await;
}

fn spawn_video_publisher_thread(
    my_gen: u64,
    app_handle: Option<tauri::AppHandle>,
    mut video_cap: WgcVideoCaptureSession,
    mut encoder: MfHardwareEncoder,
    first_frame: CapturedNv12Frame,
    v_stop: Arc<AtomicBool>,
    manual_kf: Arc<AtomicBool>,
    v_tel: Arc<ShareTelemetry>,
    v_source: NativeVideoSource,
    v_sec_slot: Arc<std::sync::Mutex<Option<SecondaryTrackSlot>>>,
    v_min_bps: u32,
    v_max_bps: u32,
    v_fps: u32,
    v_bitrate_bps: u32,
    v_temporal_layers: u32,
) -> Result<std::thread::JoinHandle<()>, String> {
    let mut cur_w = first_frame.width;
    let mut cur_h = first_frame.height;

    std::thread::Builder::new()
        .name("velavox-native-video-pub".to_string())
        .spawn(move || {
            fn encode_and_push(
                encoder: &mut MfHardwareEncoder,
                v_source: &NativeVideoSource,
                v_tel: Option<&ShareTelemetry>,
                v_min_bps: u32,
                v_max_bps: u32,
                frame: &CapturedNv12Frame,
            ) -> Result<bool, String> {
                if let Some(rc) = v_source.take_rate_control_request() {
                    let target = (rc.target_bitrate_bps as u32).clamp(v_min_bps, v_max_bps);
                    encoder.update_bitrate(target);
                    if let Some(t) = v_tel {
                        t.bitrate_bps.store(target as u64, Ordering::Relaxed);
                    }
                }
                let pkts = encoder.encode_d3d11_frame(frame)?;
                let mut sent_keyframe = false;
                for pkt in pkts {
                    let evf = EncodedVideoFrame {
                        codec: hw_to_encoded_codec(pkt.codec),
                        payload: &pkt.data,
                        timestamp_us: pkt.pts_us,
                        frame_type: if pkt.is_keyframe {
                            EncodedFrameType::Key
                        } else {
                            EncodedFrameType::Delta
                        },
                        resolution: VideoResolution {
                            width: pkt.width,
                            height: pkt.height,
                        },
                        frame_metadata: None,
                    };
                    if v_source.capture_encoded_frame(&evf) {
                        if let Some(t) = v_tel {
                            t.frames_encoded.fetch_add(1, Ordering::Relaxed);
                            if pkt.is_keyframe {
                                t.keyframes_sent.fetch_add(1, Ordering::Relaxed);
                                sent_keyframe = true;
                            }
                            t.width.store(pkt.width as u64, Ordering::Relaxed);
                            t.height.store(pkt.height as u64, Ordering::Relaxed);
                        } else if pkt.is_keyframe {
                            sent_keyframe = true;
                        }
                    }
                }
                Ok(sent_keyframe)
            }

            let mut sec_state: Option<(
                GpuNv12Downscaler,
                MfHardwareEncoder,
                SecondaryLayerPlan,
                i64,
            )> = None;

            let started_at = Instant::now();
            let mut startup_idr_idx = 0usize;
            let mut last_idr_at = Instant::now();
            let mut last_pushed_pts_us = first_frame.pts_us;

            let maybe_force_idr = |enc: &mut MfHardwareEncoder,
                                       last_idr: &Instant,
                                       s_idx: &mut usize|
             -> bool {
                let mut force = false;
                if v_source.take_keyframe_request() {
                    force = true;
                }
                if manual_kf.swap(false, Ordering::AcqRel) {
                    force = true;
                }
                if *s_idx < STARTUP_IDR_DELAYS_MS.len()
                    && (started_at.elapsed().as_millis() as u64) >= STARTUP_IDR_DELAYS_MS[*s_idx]
                {
                    *s_idx += 1;
                    force = true;
                }
                if last_idr.elapsed() >= PERIODIC_IDR_INTERVAL {
                    force = true;
                }
                if force {
                    enc.request_keyframe();
                }
                force
            };

            let mut fatal_err: Option<String> = None;
            let mut closed_organically = false;

            encoder.request_keyframe();
            match encode_and_push(
                &mut encoder,
                &v_source,
                Some(&v_tel),
                v_min_bps,
                v_max_bps,
                &first_frame,
            ) {
                Ok(sent_kf) => {
                    if sent_kf {
                        last_idr_at = Instant::now();
                    }
                }
                Err(e) => {
                    fatal_err = Some(e);
                }
            }
            let mut last_frame = first_frame;

            while fatal_err.is_none() && !v_stop.load(Ordering::Acquire) {
                match video_cap.recv_frame_timeout(Duration::from_millis(25)) {
                    FrameRecv::Frame(mut frame) => {
                        if frame.width != cur_w || frame.height != cur_h {
                            // Rebuild MFT cleanly on live window resize so stream never freezes.
                            encoder.shutdown();
                            match MfHardwareEncoder::new(
                                EncoderConfig {
                                    codec_preference: None,
                                    width: frame.width,
                                    height: frame.height,
                                    fps: v_fps,
                                    bitrate_bps: v_tel
                                        .bitrate_bps
                                        .load(Ordering::Relaxed)
                                        .max(v_bitrate_bps as u64) as u32,
                                    temporal_layers: v_temporal_layers,
                                    e2ee_mode: true,
                                },
                                Some(&frame),
                            ) {
                                Ok(new_enc) => {
                                    encoder = new_enc;
                                    encoder.request_keyframe();
                                    cur_w = frame.width;
                                    cur_h = frame.height;
                                    v_tel.width.store(cur_w as u64, Ordering::Relaxed);
                                    v_tel.height.store(cur_h as u64, Ordering::Relaxed);
                                }
                                Err(e) => {
                                    fatal_err = Some(format!(
                                        "Pencere boyutu değişimi sonrası kodlayıcı yeniden başlatılamadı: {e}"
                                    ));
                                    break;
                                }
                            }
                        }

                        if frame.pts_us <= last_pushed_pts_us {
                            frame.pts_us = last_pushed_pts_us + 1_000;
                        }
                        last_pushed_pts_us = frame.pts_us;

                        maybe_force_idr(&mut encoder, &last_idr_at, &mut startup_idr_idx);
                        match encode_and_push(
                            &mut encoder,
                            &v_source,
                            Some(&v_tel),
                            v_min_bps,
                            v_max_bps,
                            &frame,
                        ) {
                            Ok(sent_kf) => {
                                if sent_kf {
                                    last_idr_at = Instant::now();
                                }
                            }
                            Err(e) => {
                                fatal_err = Some(e);
                                break;
                            }
                        }

                        let active_sec = v_sec_slot.lock().ok().and_then(|g| g.clone());
                        match active_sec {
                            None => {
                                if let Some((_, mut se, _, _)) = sec_state.take() {
                                    se.shutdown();
                                }
                            }
                            Some(slot) => {
                                let needs_rebuild = match sec_state.as_ref() {
                                    Some((ds, _, p, _)) => {
                                        *p != slot.plan
                                            || ds.input_dims() != (frame.width, frame.height)
                                    }
                                    None => true,
                                };
                                if needs_rebuild {
                                    if let Some((_, mut old_enc, _, _)) = sec_state.take() {
                                        old_enc.shutdown();
                                    }
                                    if let Ok(mut ds) = GpuNv12Downscaler::new(
                                        &frame,
                                        slot.plan.width,
                                        slot.plan.height,
                                        slot.plan.fps,
                                    ) {
                                        if let Ok(sample_low) = ds.downscale(&frame) {
                                            if let Ok(sec_enc) = MfHardwareEncoder::new(
                                                EncoderConfig {
                                                    codec_preference: Some(slot.codec),
                                                    width: sample_low.width,
                                                    height: sample_low.height,
                                                    fps: slot.plan.fps,
                                                    bitrate_bps: slot.plan.max_bitrate_bps,
                                                    temporal_layers: 1,
                                                    e2ee_mode: true,
                                                },
                                                Some(&sample_low),
                                            ) {
                                                sec_state =
                                                    Some((ds, sec_enc, slot.plan.clone(), -1));
                                            }
                                        }
                                    }
                                }
                                if let Some((ref mut ds, ref mut sec_enc, ref p, ref mut last_pts)) =
                                    sec_state
                                {
                                    let min_delta_us =
                                        (1_000_000i64 / (p.fps.max(1) as i64)) - 2_000;
                                    if *last_pts < 0 || frame.pts_us - *last_pts >= min_delta_us {
                                        if let Ok(low_frame) = ds.downscale(&frame) {
                                            *last_pts = frame.pts_us;
                                            if slot.source.take_keyframe_request() {
                                                sec_enc.request_keyframe();
                                            }
                                            let _ = encode_and_push(
                                                sec_enc,
                                                &slot.source,
                                                None,
                                                p.min_bitrate_bps,
                                                p.max_bitrate_bps,
                                                &low_frame,
                                            );
                                        }
                                    }
                                }
                            }
                        }

                        last_frame = frame;
                    }
                    FrameRecv::Closed => {
                        closed_organically = !v_stop.load(Ordering::Acquire);
                        break;
                    }
                    FrameRecv::Timeout => {
                        // On static desktops, still emit startup/periodic/PLI IDR keyframes.
                        let need_kf =
                            maybe_force_idr(&mut encoder, &last_idr_at, &mut startup_idr_idx);
                        if need_kf {
                            last_pushed_pts_us += 33_333;
                            last_frame.pts_us = last_pushed_pts_us;
                            match encode_and_push(
                                &mut encoder,
                                &v_source,
                                Some(&v_tel),
                                v_min_bps,
                                v_max_bps,
                                &last_frame,
                            ) {
                                Ok(sent_kf) => {
                                    if sent_kf {
                                        last_idr_at = Instant::now();
                                    }
                                }
                                Err(e) => {
                                    fatal_err = Some(e);
                                    break;
                                }
                            }
                        }
                        if let Some(slot) = v_sec_slot.lock().ok().and_then(|g| g.clone()) {
                            if let Some((_, ref mut sec_enc, _, _)) = sec_state {
                                if slot.source.take_keyframe_request() {
                                    sec_enc.request_keyframe();
                                }
                            }
                        }
                    }
                }
            }

            if let Some((_, mut se, _, _)) = sec_state.take() {
                se.shutdown();
            }
            encoder.shutdown();
            video_cap.stop();

            if !v_stop.load(Ordering::Acquire) {
                if let Some(err) = fatal_err {
                    v_stop.store(true, Ordering::Release);
                    if let Some(ref app) = app_handle {
                        let _ = app.emit(
                            "native-media:error",
                            serde_json::json!({ "message": err }),
                        );
                    }
                    tauri::async_runtime::spawn(async move {
                        stop_native_share_if_gen(my_gen).await;
                    });
                } else if closed_organically {
                    v_stop.store(true, Ordering::Release);
                    if let Some(ref app) = app_handle {
                        let _ = app.emit(
                            "native-media:stopped",
                            serde_json::json!({ "reason": "source_closed" }),
                        );
                    }
                    tauri::async_runtime::spawn(async move {
                        stop_native_share_if_gen(my_gen).await;
                    });
                }
            }
        })
        .map_err(|e| format!("Video publisher thread spawn failed: {e}"))
}

async fn open_capture_and_plan(
    source_id: &str,
    req_width: Option<u32>,
    req_height: Option<u32>,
    req_fps: u32,
    content_mode: ContentMode,
    estimated_uplink_kbps: Option<u32>,
) -> Result<
    (
        WgcVideoCaptureSession,
        CapturedNv12Frame,
        crate::native_media::encoder::NativeEncodePlan,
    ),
    String,
> {
    let source_native = req_width.is_none() && req_height.is_none();
    let max_w = if source_native {
        None
    } else {
        req_width.map(|w| (w.max(2)) & !1)
    };
    let max_h = if source_native {
        None
    } else {
        req_height.map(|h| (h.max(2)) & !1)
    };
    let clamped_fps = req_fps.clamp(12, 60);

    let mut video_cap = WgcVideoCaptureSession::start(VideoCaptureConfig {
        source_id: source_id.to_string(),
        max_width: max_w,
        max_height: max_h,
        max_fps: clamped_fps,
        capture_cursor: true,
    })?;

    let mut first_frame = match video_cap.recv_frame_timeout(Duration::from_millis(1200)) {
        FrameRecv::Frame(f) => f,
        FrameRecv::Closed => {
            video_cap.stop();
            return Err("Seçilen pencere veya ekran kapandı.".to_string());
        }
        FrameRecv::Timeout => {
            video_cap.stop();
            return Err("İlk video karesi alınamadı (zaman aşımı).".to_string());
        }
    };

    let raw_w = first_frame.width;
    let raw_h = first_frame.height;
    let plan = compute_native_encode_plan(
        raw_w,
        raw_h,
        clamped_fps,
        content_mode,
        estimated_uplink_kbps,
        false,
    );

    // Only re-open WGC downscaled when a weak uplink forces a ceiling below native dims.
    if plan.max_width < raw_w || plan.max_height < raw_h {
        video_cap.stop();
        video_cap = WgcVideoCaptureSession::start(VideoCaptureConfig {
            source_id: source_id.to_string(),
            max_width: Some(plan.max_width),
            max_height: Some(plan.max_height),
            max_fps: plan.fps,
            capture_cursor: true,
        })?;
        first_frame = match video_cap.recv_frame_timeout(Duration::from_millis(1200)) {
            FrameRecv::Frame(f) => f,
            FrameRecv::Closed => {
                video_cap.stop();
                return Err("Seçilen pencere veya ekran kapandı.".to_string());
            }
            FrameRecv::Timeout => {
                video_cap.stop();
                return Err("İlk video karesi alınamadı (zaman aşımı).".to_string());
            }
        };
    }

    Ok((video_cap, first_frame, plan))
}

async fn stop_active_share_inner(mut s: ActiveNativeShare) {
    s.session_stop_flag.store(true, Ordering::Release);
    s.video_stop_flag.store(true, Ordering::Release);
    if let Ok(mut g) = s.secondary_slot.lock() {
        g.take();
    }
    s.telemetry.secondary_active.store(false, Ordering::Release);
    if let Some(handle) = s.video_thread.take() {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = handle.join();
        })
        .await;
    }
    if let Some(audio) = s.audio_handle.take() {
        audio.stop_flag.store(true, Ordering::Release);
        let _ = audio.task.await;
    }
    let _ = s.room.close().await;
}

/// Start companion `screen:<userId>` publishing session.
pub async fn start_native_share(
    livekit_url: String,
    token: String,
    e2ee_key_b64: String,
    mls_epoch: u64,
    req: NativeShareRequest,
    app_handle: Option<tauri::AppHandle>,
) -> Result<NativeShareStatus, String> {
    let my_gen = SHARE_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    signal_active_stop_immediately();
    let _lifecycle = lifecycle_lock().lock().await;
    if SHARE_GEN.load(Ordering::Acquire) != my_gen {
        return Err("Ekran paylaşımı iptal edildi.".to_string());
    }

    // Drain and fully close any previous session before starting a new one.
    let prev = {
        let mut guard = manager().lock().await;
        guard.take()
    };
    if let Ok(mut g) = active_stop_flag().lock() {
        g.take();
    }
    if let Some(old) = prev {
        stop_active_share_inner(old).await;
    }
    if SHARE_GEN.load(Ordering::Acquire) != my_gen {
        return Err("Ekran paylaşımı iptal edildi.".to_string());
    }

    let effective_epoch = req.e2ee_key_index.unwrap_or(mls_epoch);
    let (key_provider, key_idx) = build_hkdf_key_provider(&e2ee_key_b64, effective_epoch)?;
    let content_mode = ContentMode::from_str_lossy(&req.content_mode);

    // 1. Start WGC capture at true native size when `req.width/height` are None ("source").
    let (mut video_cap, first_frame, plan) = open_capture_and_plan(
        &req.source_id,
        req.width,
        req.height,
        req.fps,
        content_mode,
        req.estimated_uplink_kbps,
    )
    .await?;

    if SHARE_GEN.load(Ordering::Acquire) != my_gen {
        video_cap.stop();
        return Err("Ekran paylaşımı iptal edildi.".to_string());
    }

    let actual_w = first_frame.width;
    let actual_h = first_frame.height;
    let encoder = match MfHardwareEncoder::new(
        EncoderConfig {
            // Auto E2EE-safe hardware selection (`H.264 HW -> VP9 HW`).
            codec_preference: HardwareCodec::from_pref(req.codec_pref.as_deref()),
            width: actual_w,
            height: actual_h,
            fps: plan.fps,
            bitrate_bps: plan.start_bitrate_bps,
            temporal_layers: plan.temporal_layers,
            e2ee_mode: true,
        },
        Some(&first_frame),
    ) {
        Ok(e) => e,
        Err(err) => {
            video_cap.stop();
            return Err(err);
        }
    };
    let chosen_codec = encoder.codec();
    let encoder_name = encoder.encoder_name().to_string();
    let zero_copy_d3d11 = encoder.is_zero_copy_d3d11();

    // 2. Connect companion LiveKit room (publish-only, dynacast, HKDF SFrame E2EE).
    let mut room_opts = RoomOptions::default();
    room_opts.auto_subscribe = false;
    room_opts.adaptive_stream = false;
    room_opts.dynacast = true;
    room_opts.encryption = Some(E2eeOptions {
        encryption_type: EncryptionType::Gcm,
        key_provider: key_provider.clone(),
    });

    let (room, _events) = match Room::connect(&livekit_url, &token, room_opts).await {
        Ok(pair) => pair,
        Err(e) => {
            let mut enc = encoder;
            enc.shutdown();
            video_cap.stop();
            return Err(format!("Native LiveKit bağlantısı kurulamadı: {e}"));
        }
    };
    room.e2ee_manager().set_enabled(true);
    let room = Arc::new(room);

    if SHARE_GEN.load(Ordering::Acquire) != my_gen {
        let mut enc = encoder;
        enc.shutdown();
        video_cap.stop();
        let _ = room.close().await;
        return Err("Ekran paylaşımı iptal edildi.".to_string());
    }

    // 3. Publish PreEncoded video track (`TrackSource::Screenshare`).
    let video_source = NativeVideoSource::new_encoded(VideoResolution {
        width: actual_w,
        height: actual_h,
    });
    let video_track = LocalVideoTrack::create_video_track(
        PRIMARY_SCREEN_TRACK_NAME,
        RtcVideoSource::Native(video_source.clone()),
    );
    let video_pub_opts = TrackPublishOptions {
        source: TrackSource::Screenshare,
        video_codec: hw_to_lk_codec(chosen_codec),
        video_encoder: VideoEncoderBackend::PreEncoded,
        simulcast: false,
        video_encoding: Some(VideoEncoding {
            max_bitrate: plan.max_bitrate_bps as u64,
            max_framerate: plan.fps as f64,
        }),
        fec: FecProtection::adaptive(),
        ..Default::default()
    };
    if let Err(e) = room
        .local_participant()
        .publish_track(LocalTrack::Video(video_track), video_pub_opts)
        .await
    {
        let mut enc = encoder;
        enc.shutdown();
        video_cap.stop();
        let _ = room.close().await;
        return Err(format!("Ekran video track yayınlanamadı: {e}"));
    }
    apply_e2ee_key_index(&room, key_idx);

    if SHARE_GEN.load(Ordering::Acquire) != my_gen {
        let mut enc = encoder;
        enc.shutdown();
        video_cap.stop();
        let _ = room.close().await;
        return Err("Ekran paylaşımı iptal edildi.".to_string());
    }

    let session_stop_flag = Arc::new(AtomicBool::new(false));
    let video_stop_flag = Arc::new(AtomicBool::new(false));
    let manual_keyframe_flag = Arc::new(AtomicBool::new(false));
    if let Ok(mut g) = active_stop_flag().lock() {
        *g = Some(Arc::clone(&session_stop_flag));
    }

    let secondary_slot: Arc<std::sync::Mutex<Option<SecondaryTrackSlot>>> =
        Arc::new(std::sync::Mutex::new(None));
    let telemetry = Arc::new(ShareTelemetry {
        frames_encoded: AtomicU64::new(0),
        keyframes_sent: AtomicU64::new(0),
        bitrate_bps: AtomicU64::new(plan.start_bitrate_bps as u64),
        width: AtomicU64::new(actual_w as u64),
        height: AtomicU64::new(actual_h as u64),
        e2ee_epoch: AtomicU64::new(effective_epoch),
        secondary_active: AtomicBool::new(false),
        secondary_width: AtomicU64::new(0),
        secondary_height: AtomicU64::new(0),
        secondary_fps: AtomicU64::new(0),
    });

    // 4. Optional WASAPI Process Loopback audio track (`TrackSource::ScreenshareAudio`).
    let audio_handle = start_audio_capture_and_publish(
        &room,
        &req.source_kind,
        req.source_pid,
        &req.audio_mode,
        key_idx,
    )
    .await;
    let audio_backend_name = audio_handle.as_ref().map(|h| h.backend_name.clone());

    if SHARE_GEN.load(Ordering::Acquire) != my_gen {
        if let Some(ah) = audio_handle {
            stop_audio_handle(&room, ah).await;
        }
        let mut enc = encoder;
        enc.shutdown();
        video_cap.stop();
        if let Ok(mut g) = active_stop_flag().lock() {
            g.take();
        }
        let _ = room.close().await;
        return Err("Ekran paylaşımı iptal edildi.".to_string());
    }

    // 5. Spawn dedicated video encode & pump thread.
    let video_thread = match spawn_video_publisher_thread(
        my_gen,
        app_handle.clone(),
        video_cap,
        encoder,
        first_frame,
        Arc::clone(&video_stop_flag),
        Arc::clone(&manual_keyframe_flag),
        Arc::clone(&telemetry),
        video_source.clone(),
        Arc::clone(&secondary_slot),
        plan.min_bitrate_bps,
        plan.max_bitrate_bps,
        plan.fps,
        plan.start_bitrate_bps,
        plan.temporal_layers,
    ) {
        Ok(h) => h,
        Err(e) => {
            if let Some(ah) = audio_handle {
                stop_audio_handle(&room, ah).await;
            }
            if let Ok(mut g) = active_stop_flag().lock() {
                g.take();
            }
            let _ = room.close().await;
            return Err(e);
        }
    };

    let status = NativeShareStatus {
        active: true,
        channel_id: Some(req.channel_id.clone()),
        source_id: Some(req.source_id.clone()),
        codec: Some(chosen_codec.as_str().to_string()),
        encoder_name: Some(encoder_name.clone()),
        zero_copy_d3d11,
        audio_backend: audio_backend_name,
        width: actual_w,
        height: actual_h,
        fps: plan.fps,
        bitrate_kbps: plan.start_bitrate_bps / 1000,
        frames_encoded: 0,
        keyframes_sent: 0,
        e2ee_epoch: effective_epoch,
        secondary_active: false,
        secondary_width: 0,
        secondary_height: 0,
        secondary_fps: 0,
    };

    let mut guard = manager().lock().await;
    *guard = Some(ActiveNativeShare {
        gen: my_gen,
        app_handle,
        channel_id: req.channel_id,
        source_id: req.source_id,
        source_kind: req.source_kind,
        source_pid: req.source_pid,
        requested_width: req.width,
        requested_height: req.height,
        content_mode,
        estimated_uplink_kbps: req.estimated_uplink_kbps,
        codec: chosen_codec,
        encoder_name,
        zero_copy_d3d11,
        primary_strategy: plan.layer_strategy,
        primary_width: actual_w,
        primary_height: actual_h,
        min_bitrate_bps: plan.min_bitrate_bps,
        max_bitrate_bps: plan.max_bitrate_bps,
        fps: plan.fps,
        e2ee_key_index: AtomicI32::new(key_idx),
        session_stop_flag,
        video_stop_flag,
        manual_keyframe_flag,
        key_provider,
        telemetry,
        room,
        primary_video_source: video_source,
        secondary_slot,
        secondary_track_sid: None,
        video_thread: Some(video_thread),
        audio_handle,
    });

    Ok(status)
}

/// Live-update resolution, FPS, or audio toggle on the active native share.
/// Audio-only changes start/stop WASAPI without dropping video frames;
/// video changes cleanly rebuild WGC + MFT on the existing room & track.
pub async fn update_native_share_settings(
    update: NativeShareSettingsUpdate,
) -> Result<NativeShareStatus, String> {
    let _lifecycle = lifecycle_lock().lock().await;
    let new_fps = update.fps.clamp(12, 60);

    // Inspect current state and detach handles only if we need to update them.
    let (
        my_gen,
        app_handle,
        room,
        source_id,
        source_kind,
        source_pid,
        content_mode,
        estimated_uplink_kbps,
        primary_video_source,
        secondary_slot,
        telemetry,
        manual_kf,
        key_idx,
        video_changed,
        audio_changed,
        old_video,
        old_audio,
    ) = {
        let mut guard = manager().lock().await;
        let Some(ref mut active) = *guard else {
            return Ok(NativeShareStatus::default());
        };
        let v_changed = update.width != active.requested_width
            || update.height != active.requested_height
            || new_fps != active.fps;
        let a_changed = update.audio_enabled != active.audio_handle.is_some();
        let old_v = if v_changed {
            active.video_stop_flag.store(true, Ordering::Release);
            active.video_thread.take()
        } else {
            None
        };
        let old_a = if a_changed && !update.audio_enabled {
            active.audio_handle.take()
        } else {
            None
        };
        (
            active.gen,
            active.app_handle.clone(),
            Arc::clone(&active.room),
            active.source_id.clone(),
            active.source_kind.clone(),
            active.source_pid,
            active.content_mode,
            active.estimated_uplink_kbps,
            active.primary_video_source.clone(),
            Arc::clone(&active.secondary_slot),
            Arc::clone(&active.telemetry),
            Arc::clone(&active.manual_keyframe_flag),
            active.e2ee_key_index.load(Ordering::Acquire),
            v_changed,
            a_changed,
            old_v,
            old_a,
        )
    };

    if audio_changed {
        if let Some(ah) = old_audio {
            stop_audio_handle(&room, ah).await;
        } else if update.audio_enabled {
            let mode = if source_kind == "window" {
                "app"
            } else {
                "system"
            };
            let new_ah =
                start_audio_capture_and_publish(&room, &source_kind, source_pid, mode, key_idx)
                    .await;
            let mut guard = manager().lock().await;
            if let Some(ref mut active) = *guard {
                if active.gen == my_gen {
                    active.audio_handle = new_ah;
                } else if let Some(ah) = new_ah {
                    stop_audio_handle(&room, ah).await;
                }
            } else if let Some(ah) = new_ah {
                stop_audio_handle(&room, ah).await;
            }
        }
    }

    if video_changed {
        if let Some(handle) = old_video {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = handle.join();
            })
            .await;
        }

        let (video_cap, first_frame, plan) = open_capture_and_plan(
            &source_id,
            update.width,
            update.height,
            new_fps,
            content_mode,
            estimated_uplink_kbps,
        )
        .await?;
        let actual_w = first_frame.width;
        let actual_h = first_frame.height;
        let encoder = MfHardwareEncoder::new(
            EncoderConfig {
                codec_preference: None,
                width: actual_w,
                height: actual_h,
                fps: plan.fps,
                bitrate_bps: plan.start_bitrate_bps,
                temporal_layers: plan.temporal_layers,
                e2ee_mode: true,
            },
            Some(&first_frame),
        )?;
        let chosen_codec = encoder.codec();
        let encoder_name = encoder.encoder_name().to_string();
        let zero_copy_d3d11 = encoder.is_zero_copy_d3d11();
        let new_v_stop = Arc::new(AtomicBool::new(false));
        let new_thread = spawn_video_publisher_thread(
            my_gen,
            app_handle,
            video_cap,
            encoder,
            first_frame,
            Arc::clone(&new_v_stop),
            manual_kf,
            Arc::clone(&telemetry),
            primary_video_source,
            secondary_slot,
            plan.min_bitrate_bps,
            plan.max_bitrate_bps,
            plan.fps,
            plan.start_bitrate_bps,
            plan.temporal_layers,
        )?;
        telemetry.width.store(actual_w as u64, Ordering::Relaxed);
        telemetry.height.store(actual_h as u64, Ordering::Relaxed);
        telemetry
            .bitrate_bps
            .store(plan.start_bitrate_bps as u64, Ordering::Relaxed);

        let mut guard = manager().lock().await;
        if let Some(ref mut active) = *guard {
            if active.gen == my_gen {
                active.requested_width = update.width;
                active.requested_height = update.height;
                active.codec = chosen_codec;
                active.encoder_name = encoder_name;
                active.zero_copy_d3d11 = zero_copy_d3d11;
                active.primary_strategy = plan.layer_strategy;
                active.primary_width = actual_w;
                active.primary_height = actual_h;
                active.min_bitrate_bps = plan.min_bitrate_bps;
                active.max_bitrate_bps = plan.max_bitrate_bps;
                active.fps = plan.fps;
                active.video_stop_flag = new_v_stop;
                active.video_thread = Some(new_thread);
            } else {
                new_v_stop.store(true, Ordering::Release);
            }
        } else {
            new_v_stop.store(true, Ordering::Release);
        }
    }

    Ok(get_native_share_status().await)
}

/// Request an immediate forced IDR keyframe on the active native share.
pub async fn request_native_share_keyframe() {
    let guard = manager().lock().await;
    if let Some(ref active) = *guard {
        active.manual_keyframe_flag.store(true, Ordering::Release);
    }
}

/// Enable or disable the on-demand secondary GPU-scaled spatial layer (`"screen-low"`).
/// Triggered only when at least one new-version viewer requests a lower resolution
/// over the main WebView2 data channel; torn down immediately when count drops to 0.
pub async fn set_native_share_secondary_layer(
    req: SecondaryLayerRequest,
) -> Result<NativeShareStatus, String> {
    let (room, codec, primary_strategy, primary_w, primary_h, slot_arc, tel, prev_sid) = {
        let guard = manager().lock().await;
        let Some(ref active) = *guard else {
            return Ok(NativeShareStatus::default());
        };
        (
            Arc::clone(&active.room),
            active.codec,
            active.primary_strategy,
            active.primary_width,
            active.primary_height,
            Arc::clone(&active.secondary_slot),
            Arc::clone(&active.telemetry),
            active.secondary_track_sid.clone(),
        )
    };

    let desired_plan = resolve_secondary_layer_plan(primary_strategy, primary_w, primary_h, &req);
    let Some(plan) = desired_plan else {
        // Tear down secondary encoder & unpublish `"screen-low"`.
        if let Ok(mut g) = slot_arc.lock() {
            g.take();
        }
        tel.secondary_active.store(false, Ordering::Release);
        tel.secondary_width.store(0, Ordering::Relaxed);
        tel.secondary_height.store(0, Ordering::Relaxed);
        tel.secondary_fps.store(0, Ordering::Relaxed);
        if let Some(sid) = prev_sid {
            let _ = room.local_participant().unpublish_track(&sid).await;
            let mut guard = manager().lock().await;
            if let Some(ref mut active) = *guard {
                if active.secondary_track_sid.as_ref() == Some(&sid) {
                    active.secondary_track_sid = None;
                }
            }
        }
        return Ok(get_native_share_status().await);
    };

    // If already publishing the exact same secondary plan, keep it running seamlessly.
    let already_same = prev_sid.is_some()
        && slot_arc
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|existing| existing.plan == plan))
            .unwrap_or(false);
    if already_same {
        return Ok(get_native_share_status().await);
    }

    // Replace existing secondary publication cleanly if plan changed (e.g. 720p30 -> 480p30).
    if let Some(sid) = prev_sid {
        if let Ok(mut g) = slot_arc.lock() {
            g.take();
        }
        let _ = room.local_participant().unpublish_track(&sid).await;
    }

    let sec_source = NativeVideoSource::new_encoded(VideoResolution {
        width: plan.width,
        height: plan.height,
    });
    let sec_track = LocalVideoTrack::create_video_track(
        LOW_SCREEN_TRACK_NAME,
        RtcVideoSource::Native(sec_source.clone()),
    );
    let sec_pub_opts = TrackPublishOptions {
        source: TrackSource::Screenshare,
        video_codec: hw_to_lk_codec(codec),
        video_encoder: VideoEncoderBackend::PreEncoded,
        simulcast: false,
        video_encoding: Some(VideoEncoding {
            max_bitrate: plan.max_bitrate_bps as u64,
            max_framerate: plan.fps as f64,
        }),
        fec: FecProtection::adaptive(),
        ..Default::default()
    };
    let pub_result = room
        .local_participant()
        .publish_track(LocalTrack::Video(sec_track), sec_pub_opts)
        .await
        .map_err(|e| format!("Secondary screen-low track publish failed: {e}"))?;

    let new_sid = pub_result.sid();
    if let Ok(mut g) = slot_arc.lock() {
        *g = Some(SecondaryTrackSlot {
            source: sec_source,
            codec,
            plan: plan.clone(),
        });
    }
    tel.secondary_active.store(true, Ordering::Release);
    tel.secondary_width.store(plan.width as u64, Ordering::Relaxed);
    tel.secondary_height.store(plan.height as u64, Ordering::Relaxed);
    tel.secondary_fps.store(plan.fps as u64, Ordering::Relaxed);

    let mut guard = manager().lock().await;
    if let Some(ref mut active) = *guard {
        apply_e2ee_key_index(&room, active.e2ee_key_index.load(Ordering::Acquire));
        active.secondary_track_sid = Some(new_sid);
    }

    Ok(get_native_share_status().await)
}

/// Rotate the companion publisher's SFrame HKDF key live without dropping the share.
pub async fn update_native_share_e2ee_key(
    e2ee_key_b64: &str,
    mls_epoch: u64,
) -> Result<(), String> {
    let raw_key = STANDARD
        .decode(e2ee_key_b64.trim())
        .map_err(|_| "Invalid base64 E2EE media key".to_string())?;
    let guard = manager().lock().await;
    if let Some(ref active) = *guard {
        let idx = e2ee_key_index_for_epoch(mls_epoch);
        if !active.key_provider.set_shared_key(raw_key, idx) {
            return Err("KeyProvider rejected updated MLS epoch key".to_string());
        }
        active.e2ee_key_index.store(idx, Ordering::Release);
        apply_e2ee_key_index(&active.room, idx);
        active.telemetry.e2ee_epoch.store(mls_epoch, Ordering::Relaxed);
    }
    Ok(())
}

pub async fn get_native_share_status() -> NativeShareStatus {
    let guard = manager().lock().await;
    if let Some(ref active) = *guard {
        return NativeShareStatus {
            active: !active.session_stop_flag.load(Ordering::Acquire)
                && !active.video_stop_flag.load(Ordering::Acquire),
            channel_id: Some(active.channel_id.clone()),
            source_id: Some(active.source_id.clone()),
            codec: Some(active.codec.as_str().to_string()),
            encoder_name: Some(active.encoder_name.clone()),
            zero_copy_d3d11: active.zero_copy_d3d11,
            audio_backend: active.audio_handle.as_ref().map(|h| h.backend_name.clone()),
            width: active.telemetry.width.load(Ordering::Relaxed) as u32,
            height: active.telemetry.height.load(Ordering::Relaxed) as u32,
            fps: active.fps,
            bitrate_kbps: (active.telemetry.bitrate_bps.load(Ordering::Relaxed) / 1000) as u32,
            frames_encoded: active.telemetry.frames_encoded.load(Ordering::Relaxed),
            keyframes_sent: active.telemetry.keyframes_sent.load(Ordering::Relaxed),
            e2ee_epoch: active.telemetry.e2ee_epoch.load(Ordering::Relaxed),
            secondary_active: active.telemetry.secondary_active.load(Ordering::Acquire),
            secondary_width: active.telemetry.secondary_width.load(Ordering::Relaxed) as u32,
            secondary_height: active.telemetry.secondary_height.load(Ordering::Relaxed) as u32,
            secondary_fps: active.telemetry.secondary_fps.load(Ordering::Relaxed) as u32,
        };
    }
    NativeShareStatus::default()
}

pub async fn stop_native_share() {
    SHARE_GEN.fetch_add(1, Ordering::AcqRel);
    signal_active_stop_immediately();
    let _lifecycle = lifecycle_lock().lock().await;
    let active = {
        let mut guard = manager().lock().await;
        guard.take()
    };
    if let Ok(mut g) = active_stop_flag().lock() {
        g.take();
    }
    if let Some(s) = active {
        stop_active_share_inner(s).await;
    }
}

async fn stop_native_share_if_gen(expected_gen: u64) {
    if SHARE_GEN.load(Ordering::Acquire) != expected_gen {
        return;
    }
    let _lifecycle = lifecycle_lock().lock().await;
    if SHARE_GEN.load(Ordering::Acquire) != expected_gen {
        return;
    }
    let active = {
        let mut guard = manager().lock().await;
        if guard.as_ref().map(|a| a.gen) == Some(expected_gen) {
            guard.take()
        } else {
            None
        }
    };
    if let Some(s) = active {
        if let Ok(mut g) = active_stop_flag().lock() {
            g.take();
        }
        stop_active_share_inner(s).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secondary_layer_policy_rejects_weak_uplink_and_upscale() {
        let req_720 = SecondaryLayerRequest {
            enabled: true,
            max_height: Some(720),
            fps: Some(30),
        };
        assert!(resolve_secondary_layer_plan(
            LayerStrategy::SingleStreamWeakUplink,
            1920,
            1080,
            &req_720
        )
        .is_none());
        assert!(resolve_secondary_layer_plan(
            LayerStrategy::TemporalLayeredHw,
            1280,
            720,
            &req_720
        )
        .is_none());
        assert!(resolve_secondary_layer_plan(
            LayerStrategy::TemporalLayeredHw,
            1920,
            1080,
            &SecondaryLayerRequest {
                enabled: false,
                max_height: Some(720),
                fps: Some(30),
            }
        )
        .is_none());

        let plan_720 = resolve_secondary_layer_plan(
            LayerStrategy::TemporalLayeredHw,
            1920,
            1080,
            &req_720,
        )
        .expect("1080p strong sender should allow 720p30 secondary");
        assert_eq!((plan_720.width, plan_720.height, plan_720.fps), (1280, 720, 30));
        assert_eq!(plan_720.max_bitrate_bps, 1_400_000);

        let plan_480 = resolve_secondary_layer_plan(
            LayerStrategy::SingleStreamAdaptiveGcc,
            1920,
            1080,
            &SecondaryLayerRequest {
                enabled: true,
                max_height: Some(480),
                fps: Some(30),
            },
        )
        .expect("1080p strong sender should allow 480p30 secondary");
        assert_eq!(plan_480.width % 2, 0);
        assert_eq!(plan_480.height % 2, 0);
        assert!(plan_480.height <= 480);
        assert_eq!(plan_480.max_bitrate_bps, 800_000);
    }

    #[test]
    fn e2ee_key_index_wraps_mod_16() {
        assert_eq!(e2ee_key_index_for_epoch(0), 0);
        assert_eq!(e2ee_key_index_for_epoch(3), 3);
        assert_eq!(e2ee_key_index_for_epoch(16), 0);
        assert_eq!(e2ee_key_index_for_epoch(19), 3);
    }

    #[test]
    fn e2ee_codec_priority_excludes_av1() {
        assert_eq!(
            HardwareCodec::priority_order_e2ee(None),
            vec![HardwareCodec::H264, HardwareCodec::Vp9]
        );
        assert_eq!(
            HardwareCodec::priority_order_e2ee(Some(HardwareCodec::Av1)),
            vec![HardwareCodec::H264, HardwareCodec::Vp9]
        );
        assert_eq!(
            HardwareCodec::priority_order_e2ee(Some(HardwareCodec::Vp9)),
            vec![HardwareCodec::Vp9, HardwareCodec::H264]
        );
    }

    #[test]
    fn source_native_resolution_plans_keep_1440p_and_4k_with_high_bitrate() {
        let p1440 = compute_native_encode_plan(2560, 1440, 60, ContentMode::Motion, None, false);
        assert_eq!((p1440.max_width, p1440.max_height), (2560, 1440));
        assert!(p1440.max_bitrate_bps >= 14_000_000);

        let p4k = compute_native_encode_plan(3840, 2160, 60, ContentMode::Motion, None, false);
        assert_eq!((p4k.max_width, p4k.max_height), (3840, 2160));
        assert!(p4k.max_bitrate_bps >= 18_000_000);
    }

    /// Cross-verify `libwebrtc` C++ `KeyDerivationAlgorithm::HKDF` against
    /// `node_modules/livekit-client/src/e2ee/utils.ts:75-110` (`salt =
    /// "LKFrameEncryptionKey"`, `info = 128 zero bytes`, AES-128-GCM).
    #[test]
    fn hkdf_libwebrtc_matches_livekit_js_utils_byte_for_byte() {
        use livekit::webrtc::native::frame_cryptor::{
            DataPacketCryptor, EncryptionAlgorithm, KeyDerivationAlgorithm as NativeKda,
            KeyProvider as NativeKeyProvider, KeyProviderOptions as NativeKeyProviderOptions,
        };
        use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_128_GCM};
        use ring::hkdf;

        struct RawKeyLen(usize);
        impl hkdf::KeyType for RawKeyLen {
            fn len(&self) -> usize {
                self.0
            }
        }

        let raw_key = [0x42u8; 32];
        let key_idx = e2ee_key_index_for_epoch(19) as u32;
        assert_eq!(key_idx, 3);

        let kp = NativeKeyProvider::new(NativeKeyProviderOptions {
            shared_key: true,
            ratchet_window_size: 4,
            ratchet_salt: b"LKFrameEncryptionKey".to_vec(),
            failure_tolerance: -1,
            key_ring_size: KEY_RING_SIZE as i32,
            key_derivation_algorithm: NativeKda::HKDF,
        });
        assert!(kp.set_shared_key(key_idx as i32, raw_key.to_vec()));

        let cryptor = DataPacketCryptor::new(EncryptionAlgorithm::AesGcm, kp);
        let plaintext = b"velavox-hkdf-verify";
        let encrypted = cryptor
            .encrypt("screen:u1", key_idx, plaintext)
            .expect("libwebrtc DataPacketCryptor encrypt failed");
        assert_eq!(encrypted.key_index, key_idx);

        // Derive the exact same 128-bit key using JS `utils.ts` parameters:
        // HKDF-SHA256(salt="LKFrameEncryptionKey", ikm=raw_key, info=[0u8; 128], len=16).
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, b"LKFrameEncryptionKey").extract(&raw_key);
        let zero_info = [0u8; 128];
        let info_slices: [&[u8]; 1] = [&zero_info];
        let okm = prk
            .expand(&info_slices, RawKeyLen(16))
            .expect("HKDF expand failed");
        let mut aes_key = [0u8; 16];
        okm.fill(&mut aes_key).expect("HKDF fill failed");

        let unbound = UnboundKey::new(&AES_128_GCM, &aes_key).expect("UnboundKey failed");
        let aead = LessSafeKey::new(unbound);
        let nonce = Nonce::try_assume_unique_for_key(&encrypted.iv).expect("invalid GCM IV");
        let mut buf = encrypted.data.clone();
        let decrypted = aead
            .open_in_place(nonce, Aad::empty(), &mut buf)
            .expect("libwebrtc HKDF ciphertext must decrypt with JS utils.ts key derivation");
        assert_eq!(decrypted, plaintext);
    }
}
