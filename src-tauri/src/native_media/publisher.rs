//! Companion `screen:<userId>` LiveKit publisher powered by WGC GPU BT.709
//! capture, Media Foundation Hardware MFT (`PreEncoded`), WASAPI Process
//! Loopback (`48 kHz` stereo Opus), and `HKDF` SFrame E2EE.

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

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
    align_even_dimensions, FrameRecv, GpuNv12Downscaler, VideoCaptureConfig,
    WgcVideoCaptureSession,
};

pub const PRIMARY_SCREEN_TRACK_NAME: &str = "screen";
pub const LOW_SCREEN_TRACK_NAME: &str = "screen-low";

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

struct ActiveNativeShare {
    channel_id: String,
    source_id: String,
    codec: HardwareCodec,
    encoder_name: String,
    zero_copy_d3d11: bool,
    audio_backend: Option<String>,
    primary_strategy: LayerStrategy,
    primary_width: u32,
    primary_height: u32,
    fps: u32,
    stop_flag: Arc<AtomicBool>,
    key_provider: KeyProvider,
    telemetry: Arc<ShareTelemetry>,
    room: Arc<Room>,
    secondary_slot: Arc<std::sync::Mutex<Option<SecondaryTrackSlot>>>,
    secondary_track_sid: Option<TrackSid>,
    video_thread: Option<std::thread::JoinHandle<()>>,
    audio_task: Option<tauri::async_runtime::JoinHandle<()>>,
}

static MANAGER: OnceLock<AsyncMutex<Option<ActiveNativeShare>>> = OnceLock::new();

fn manager() -> &'static AsyncMutex<Option<ActiveNativeShare>> {
    MANAGER.get_or_init(|| AsyncMutex::new(None))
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

fn build_hkdf_key_provider(e2ee_key_b64: &str, mls_epoch: u64) -> Result<KeyProvider, String> {
    let raw_key = STANDARD
        .decode(e2ee_key_b64.trim())
        .map_err(|_| "Invalid base64 E2EE media key".to_string())?;
    if raw_key.is_empty() {
        return Err("Empty E2EE media key".to_string());
    }
    let opts = KeyProviderOptions {
        ratchet_salt: b"LKFrameEncryptionKey".to_vec(),
        ratchet_window_size: 4,
        key_ring_size: 16,
        key_derivation_algorithm: KeyDerivationAlgorithm::HKDF,
        ..Default::default()
    };
    let kp = KeyProvider::with_shared_key(opts, raw_key.clone());
    if mls_epoch > 0 {
        let idx = (mls_epoch as i32).clamp(0, 15);
        kp.set_shared_key(raw_key, idx);
    }
    Ok(kp)
}

/// Start companion `screen:<userId>` publishing session.
pub async fn start_native_share(
    livekit_url: String,
    token: String,
    e2ee_key_b64: String,
    mls_epoch: u64,
    req: NativeShareRequest,
) -> Result<NativeShareStatus, String> {
    // Stop any previous session cleanly before starting a new one.
    stop_native_share().await;

    let key_provider = build_hkdf_key_provider(&e2ee_key_b64, mls_epoch)?;
    let content_mode = ContentMode::from_str_lossy(&req.content_mode);
    let plan = compute_native_encode_plan(
        req.width.unwrap_or(1920),
        req.height.unwrap_or(1080),
        req.fps.clamp(12, 60),
        content_mode,
        req.estimated_uplink_kbps,
        false, // real HW temporal support checked when opening MFT
    );

    // 1. Start WGC capture first and grab one initial GPU NV12 frame so MFT
    //    initializes directly against the live D3D11 device & exact even dims.
    let mut video_cap = WgcVideoCaptureSession::start(VideoCaptureConfig {
        source_id: req.source_id.clone(),
        max_width: Some(plan.max_width),
        max_height: Some(plan.max_height),
        max_fps: plan.fps,
        capture_cursor: true,
    })?;

    let first_frame = match video_cap.recv_frame_timeout(Duration::from_millis(1200)) {
        FrameRecv::Frame(f) => f,
        FrameRecv::Closed => return Err("Seçilen pencere veya ekran kapandı.".to_string()),
        FrameRecv::Timeout => return Err("İlk video karesi alınamadı (zaman aşımı).".to_string()),
    };

    let actual_w = first_frame.width;
    let actual_h = first_frame.height;
    let mut encoder = MfHardwareEncoder::new(
        EncoderConfig {
            codec_preference: HardwareCodec::from_pref(req.codec_pref.as_deref()),
            width: actual_w,
            height: actual_h,
            fps: plan.fps,
            bitrate_bps: plan.start_bitrate_bps,
            temporal_layers: plan.temporal_layers,
        },
        Some(&first_frame),
    )?;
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

    let (room, _events) = Room::connect(&livekit_url, &token, room_opts)
        .await
        .map_err(|e| format!("Native LiveKit bağlantısı kurulamadı: {e}"))?;
    room.e2ee_manager().set_enabled(true);
    let room = Arc::new(room);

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
        let _ = room.close().await;
        return Err(format!("Ekran video track yayınlanamadı: {e}"));
    }

    let stop_flag = Arc::new(AtomicBool::new(false));
    let secondary_slot: Arc<std::sync::Mutex<Option<SecondaryTrackSlot>>> =
        Arc::new(std::sync::Mutex::new(None));
    let telemetry = Arc::new(ShareTelemetry {
        frames_encoded: AtomicU64::new(0),
        keyframes_sent: AtomicU64::new(0),
        bitrate_bps: AtomicU64::new(plan.start_bitrate_bps as u64),
        width: AtomicU64::new(actual_w as u64),
        height: AtomicU64::new(actual_h as u64),
        e2ee_epoch: AtomicU64::new(mls_epoch),
        secondary_active: AtomicBool::new(false),
        secondary_width: AtomicU64::new(0),
        secondary_height: AtomicU64::new(0),
        secondary_fps: AtomicU64::new(0),
    });

    // 4. Optional WASAPI Process Loopback audio track (`TrackSource::ScreenshareAudio`).
    let mut audio_backend_name: Option<String> = None;
    let mut audio_task = None;
    if req.audio_mode != "none" {
        let mode = if req.source_kind == "window" && req.audio_mode == "app" {
            req.source_pid.map(|pid| AudioCaptureMode::AppProcessTree { target_pid: pid })
        } else {
            Some(AudioCaptureMode::SystemExcludingSelf {
                exclude_pid: std::process::id(),
            })
        };
        if let Some(capture_mode) = mode {
            if let Ok(mut wasapi) = WasapiLoopbackSession::start(capture_mode) {
                audio_backend_name = Some(audio_backend_label(wasapi.stats().backend).to_string());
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
                if room
                    .local_participant()
                    .publish_track(LocalTrack::Audio(audio_track), audio_pub_opts)
                    .await
                    .is_ok()
                {
                    let a_stop = Arc::clone(&stop_flag);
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
                    audio_task = Some(tauri::async_runtime::spawn(async move {
                        while !a_stop.load(Ordering::Acquire) {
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
                    }));
                } else {
                    wasapi.stop();
                }
            }
        }
    }

    // 5. Spawn dedicated video encode & pump thread (primary + optional GPU-scaled secondary).
    let v_stop = Arc::clone(&stop_flag);
    let v_tel = Arc::clone(&telemetry);
    let v_source = video_source.clone();
    let v_sec_slot = Arc::clone(&secondary_slot);
    let v_min_bps = plan.min_bitrate_bps;
    let v_max_bps = plan.max_bitrate_bps;
    let v_fps = plan.fps;
    let video_thread = std::thread::Builder::new()
        .name("velavox-native-video-pub".to_string())
        .spawn(move || {
            fn encode_and_push(
                encoder: &mut MfHardwareEncoder,
                v_source: &NativeVideoSource,
                v_tel: Option<&ShareTelemetry>,
                v_min_bps: u32,
                v_max_bps: u32,
                frame: &crate::native_media::video_capture::CapturedNv12Frame,
            ) {
                if v_source.take_keyframe_request() {
                    encoder.request_keyframe();
                }
                if let Some(rc) = v_source.take_rate_control_request() {
                    let target = (rc.target_bitrate_bps as u32).clamp(v_min_bps, v_max_bps);
                    encoder.update_bitrate(target);
                    if let Some(t) = v_tel {
                        t.bitrate_bps.store(target as u64, Ordering::Relaxed);
                    }
                }
                if let Ok(pkts) = encoder.encode_d3d11_frame(frame) {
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
                                }
                                t.width.store(pkt.width as u64, Ordering::Relaxed);
                                t.height.store(pkt.height as u64, Ordering::Relaxed);
                            }
                        }
                    }
                }
            }

            let mut sec_state: Option<(
                GpuNv12Downscaler,
                MfHardwareEncoder,
                SecondaryLayerPlan,
                i64,
            )> = None;

            encode_and_push(&mut encoder, &v_source, Some(&v_tel), v_min_bps, v_max_bps, &first_frame);
            while !v_stop.load(Ordering::Acquire) {
                match video_cap.recv_frame_timeout(Duration::from_millis(25)) {
                    FrameRecv::Frame(frame) => {
                        if frame.width != actual_w || frame.height != actual_h {
                            // Keep encoder dimensions safe on live window resize.
                            continue;
                        }
                        encode_and_push(&mut encoder, &v_source, Some(&v_tel), v_min_bps, v_max_bps, &frame);

                        let active_sec = v_sec_slot
                            .lock()
                            .ok()
                            .and_then(|g| g.clone());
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
                                                },
                                                Some(&sample_low),
                                            ) {
                                                sec_state = Some((ds, sec_enc, slot.plan.clone(), -1));
                                            }
                                        }
                                    }
                                }
                                if let Some((ref mut ds, ref mut sec_enc, ref p, ref mut last_pts)) =
                                    sec_state
                                {
                                    let min_delta_us = (1_000_000i64 / (p.fps.max(1) as i64)) - 2_000;
                                    if *last_pts < 0 || frame.pts_us - *last_pts >= min_delta_us {
                                        if let Ok(low_frame) = ds.downscale(&frame) {
                                            *last_pts = frame.pts_us;
                                            encode_and_push(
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
                    }
                    FrameRecv::Closed => break,
                    FrameRecv::Timeout => {
                        if v_source.take_keyframe_request() {
                            encoder.request_keyframe();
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
            let _ = v_fps;
            if let Some((_, mut se, _, _)) = sec_state.take() {
                se.shutdown();
            }
            encoder.shutdown();
            video_cap.stop();
        })
        .map_err(|e| format!("Video publisher thread spawn failed: {e}"))?;

    let status = NativeShareStatus {
        active: true,
        channel_id: Some(req.channel_id.clone()),
        source_id: Some(req.source_id.clone()),
        codec: Some(chosen_codec.as_str().to_string()),
        encoder_name: Some(encoder_name.clone()),
        zero_copy_d3d11,
        audio_backend: audio_backend_name.clone(),
        width: actual_w,
        height: actual_h,
        fps: plan.fps,
        bitrate_kbps: plan.start_bitrate_bps / 1000,
        frames_encoded: 0,
        keyframes_sent: 0,
        e2ee_epoch: mls_epoch,
        secondary_active: false,
        secondary_width: 0,
        secondary_height: 0,
        secondary_fps: 0,
    };

    let mut guard = manager().lock().await;
    *guard = Some(ActiveNativeShare {
        channel_id: req.channel_id,
        source_id: req.source_id,
        codec: chosen_codec,
        encoder_name,
        zero_copy_d3d11,
        audio_backend: audio_backend_name,
        primary_strategy: plan.layer_strategy,
        primary_width: actual_w,
        primary_height: actual_h,
        fps: plan.fps,
        stop_flag,
        key_provider,
        telemetry,
        room,
        secondary_slot,
        secondary_track_sid: None,
        video_thread: Some(video_thread),
        audio_task,
    });

    Ok(status)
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
        let idx = (mls_epoch as i32).clamp(0, 15);
        if !active.key_provider.set_shared_key(raw_key, idx) {
            return Err("KeyProvider rejected updated MLS epoch key".to_string());
        }
        active.telemetry.e2ee_epoch.store(mls_epoch, Ordering::Relaxed);
    }
    Ok(())
}

pub async fn get_native_share_status() -> NativeShareStatus {
    let guard = manager().lock().await;
    if let Some(ref active) = *guard {
        return NativeShareStatus {
            active: !active.stop_flag.load(Ordering::Acquire),
            channel_id: Some(active.channel_id.clone()),
            source_id: Some(active.source_id.clone()),
            codec: Some(active.codec.as_str().to_string()),
            encoder_name: Some(active.encoder_name.clone()),
            zero_copy_d3d11: active.zero_copy_d3d11,
            audio_backend: active.audio_backend.clone(),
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
    let active = {
        let mut guard = manager().lock().await;
        guard.take()
    };
    if let Some(mut s) = active {
        if let Ok(mut g) = s.secondary_slot.lock() {
            g.take();
        }
        s.telemetry.secondary_active.store(false, Ordering::Release);
        s.stop_flag.store(true, Ordering::Release);
        if let Some(handle) = s.video_thread.take() {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = handle.join();
            })
            .await;
        }
        if let Some(task) = s.audio_task.take() {
            let _ = task.await;
        }
        let _ = s.room.close().await;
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
}
