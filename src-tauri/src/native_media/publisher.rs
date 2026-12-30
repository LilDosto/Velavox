//! Companion `screen:<userId>` LiveKit publisher powered by WGC GPU BT.709
//! capture, Media Foundation Hardware MFT (`PreEncoded`), WASAPI Process
//! Loopback (`48 kHz` stereo Opus), and `HKDF` SFrame E2EE.

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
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
    compute_native_encode_plan, is_gpu_device_lost_error, ContentMode, EncoderConfig,
    HardwareCodec, LayerStrategy, MfHardwareEncoder, NativeBitrateController,
};
use crate::native_media::video_capture::{
    align_even_dimensions, parse_source_id, CapturedNv12Frame, FrameRecv, GpuNv12Downscaler,
    LatestFrameSlot, VideoCaptureConfig, WgcVideoCaptureSession,
};

pub const PRIMARY_SCREEN_TRACK_NAME: &str = "screen";
pub const LOW_SCREEN_TRACK_NAME: &str = "screen-low";
pub const KEY_RING_SIZE: u64 = 16;

const STARTUP_IDR_DELAYS_MS: [u64; 4] = [200, 700, 1500, 3000];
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
    pub paused_minimized: bool,
    pub measured_fps: u32,
    pub measured_bitrate_kbps: u32,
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
    paused_minimized: AtomicBool,
    measured_fps: AtomicU64,
    measured_bitrate_kbps: AtomicU64,
}

struct ActiveAudioHandle {
    stop_flag: Arc<AtomicBool>,
    audio_source: NativeAudioSource,
    task: tauri::async_runtime::JoinHandle<()>,
    bridge_thread: Option<std::thread::JoinHandle<()>>,
    track_sid: TrackSid,
    backend_name: String,
}

#[derive(Clone)]
struct ShareRuntimeHooks {
    emit_event: Arc<dyn Fn(&str, serde_json::Value) + Send + Sync>,
    is_voice_active: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl ShareRuntimeHooks {
    fn emit(&self, event: &str, payload: serde_json::Value) {
        (self.emit_event)(event, payload);
    }
    fn voice_active(&self) -> bool {
        (self.is_voice_active)()
    }
    fn from_app_handle(app: tauri::AppHandle) -> Self {
        let app_emit = app.clone();
        let app_voice = app;
        Self {
            emit_event: Arc::new(move |ev, payload| {
                let _ = app_emit.emit(ev, payload);
            }),
            is_voice_active: Arc::new(move || {
                tauri::Manager::try_state::<crate::state::AppState>(&app_voice)
                    .map(|s| s.voice_session_active.load(Ordering::Acquire))
                    .unwrap_or(true)
            }),
        }
    }
}

struct ActiveNativeShare {
    gen: u64,
    video_gen: Arc<AtomicU64>,
    reconfiguring: AtomicBool,
    runtime_hooks: Option<ShareRuntimeHooks>,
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
    primary_track_sid: TrackSid,
    primary_video_source: NativeVideoSource,
    secondary_slot: Arc<std::sync::Mutex<Option<SecondaryTrackSlot>>>,
    secondary_track_sid: Option<TrackSid>,
    slot_closer: Arc<LatestFrameSlot<CapturedNv12Frame>>,
    watchdog_task: Option<tauri::async_runtime::JoinHandle<()>>,
    video_thread: Option<std::thread::JoinHandle<()>>,
    audio_handle: Option<ActiveAudioHandle>,
}

#[derive(Default)]
struct ActiveStopHooks {
    session_stop: Option<Arc<AtomicBool>>,
    video_stop: Option<Arc<AtomicBool>>,
    audio_stop: Option<Arc<AtomicBool>>,
    slot: Option<Arc<LatestFrameSlot<CapturedNv12Frame>>>,
}

static MANAGER: OnceLock<AsyncMutex<Option<ActiveNativeShare>>> = OnceLock::new();
static LIFECYCLE_LOCK: OnceLock<AsyncMutex<()>> = OnceLock::new();
static ACTIVE_STOP_HOOKS: OnceLock<std::sync::Mutex<ActiveStopHooks>> = OnceLock::new();
static SHARE_GEN: AtomicU64 = AtomicU64::new(0);
static NATIVE_SHARE_ACTIVE_FAST: AtomicBool = AtomicBool::new(false);
static NATIVE_SHARE_STARTING_COUNT: AtomicUsize = AtomicUsize::new(0);
static CANCEL_NOTIFY: OnceLock<tokio::sync::Notify> = OnceLock::new();

fn manager() -> &'static AsyncMutex<Option<ActiveNativeShare>> {
    MANAGER.get_or_init(|| AsyncMutex::new(None))
}

fn lifecycle_lock() -> &'static AsyncMutex<()> {
    LIFECYCLE_LOCK.get_or_init(|| AsyncMutex::new(()))
}

fn cancel_notify() -> &'static tokio::sync::Notify {
    CANCEL_NOTIFY.get_or_init(tokio::sync::Notify::new)
}

/// RAII guard marking a native share start attempt as in flight (including HTTP
/// token/E2EE lookup) so preview thumbnail capture never overlaps startup.
pub struct ShareStartGuard;

impl Drop for ShareStartGuard {
    fn drop(&mut self) {
        NATIVE_SHARE_STARTING_COUNT.fetch_sub(1, Ordering::AcqRel);
    }
}

pub fn begin_share_start_guard() -> ShareStartGuard {
    NATIVE_SHARE_STARTING_COUNT.fetch_add(1, Ordering::AcqRel);
    ShareStartGuard
}

/// Lock-free check covering both active sessions and in-flight starts.
pub fn is_native_share_busy_fast() -> bool {
    NATIVE_SHARE_ACTIVE_FAST.load(Ordering::Acquire)
        || NATIVE_SHARE_STARTING_COUNT.load(Ordering::Acquire) > 0
}

/// Race-free await bounded by both `SHARE_GEN` cancellation and `timeout`.
pub(crate) async fn await_or_cancel<F, T>(
    my_gen: u64,
    timeout: Duration,
    fut: F,
) -> Result<T, &'static str>
where
    F: std::future::Future<Output = T>,
{
    let notified = cancel_notify().notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    if SHARE_GEN.load(Ordering::Acquire) != my_gen {
        return Err("cancelled");
    }
    let deadline = tokio::time::Instant::now() + timeout;
    tokio::pin!(fut);
    loop {
        tokio::select! {
            biased;
            _ = &mut notified => {
                if SHARE_GEN.load(Ordering::Acquire) != my_gen {
                    return Err("cancelled");
                }
                notified.set(cancel_notify().notified());
                notified.as_mut().enable();
                if SHARE_GEN.load(Ordering::Acquire) != my_gen {
                    return Err("cancelled");
                }
            }
            res = &mut fut => return Ok(res),
            _ = tokio::time::sleep_until(deadline) => return Err("timeout"),
        }
    }
}

fn active_stop_hooks() -> &'static std::sync::Mutex<ActiveStopHooks> {
    ACTIVE_STOP_HOOKS.get_or_init(|| std::sync::Mutex::new(ActiveStopHooks::default()))
}

fn signal_active_stop_immediately() {
    NATIVE_SHARE_ACTIVE_FAST.store(false, Ordering::Release);
    if let Ok(guard) = active_stop_hooks().lock() {
        if let Some(ref flag) = guard.session_stop {
            flag.store(true, Ordering::Release);
        }
        if let Some(ref flag) = guard.video_stop {
            flag.store(true, Ordering::Release);
        }
        if let Some(ref flag) = guard.audio_stop {
            flag.store(true, Ordering::Release);
        }
        if let Some(ref slot) = guard.slot {
            slot.close();
        }
    }
}

/// Lock-free check used by window close / tray hide handlers.
pub fn is_native_share_active_fast() -> bool {
    NATIVE_SHARE_ACTIVE_FAST.load(Ordering::Acquire)
}

/// Reserve a generation BEFORE awaiting token/E2EE HTTP calls so a stop or
/// leave arriving during HTTP reliably cancels the in-flight start.
pub fn reserve_share_generation() -> u64 {
    let g = SHARE_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    signal_active_stop_immediately();
    cancel_notify().notify_waiters();
    g
}

pub fn is_share_generation_current(expected_gen: u64) -> bool {
    SHARE_GEN.load(Ordering::Acquire) == expected_gen
}

const OWNER_DISCONNECT_GRACE: Duration = Duration::from_millis(2500);
const VOICE_INACTIVE_GRACE: Duration = Duration::from_secs(2);

/// Pure watchdog state machine so owner-disconnect safety complies strictly with
/// `canSubscribe: false` (never fires unless `owner_id` was observed at least once).
#[derive(Debug, Default)]
pub(crate) struct OwnerWatchdogState {
    owner_seen: bool,
    owner_left_at: Option<Instant>,
    voice_inactive_since: Option<Instant>,
}

impl OwnerWatchdogState {
    pub(crate) fn new(owner_initially_present: bool) -> Self {
        Self {
            owner_seen: owner_initially_present,
            owner_left_at: None,
            voice_inactive_since: None,
        }
    }

    pub(crate) fn on_owner_connected(&mut self) {
        self.owner_seen = true;
        self.owner_left_at = None;
    }

    pub(crate) fn on_owner_disconnected(&mut self, now: Instant) {
        if self.owner_seen && self.owner_left_at.is_none() {
            self.owner_left_at = Some(now);
        }
    }

    pub(crate) fn evaluate(
        &mut self,
        now: Instant,
        owner_still_present: bool,
        voice_active: bool,
    ) -> Option<&'static str> {
        if owner_still_present {
            self.owner_seen = true;
            self.owner_left_at = None;
        } else if self.owner_seen {
            if let Some(left_at) = self.owner_left_at {
                if now.duration_since(left_at) >= OWNER_DISCONNECT_GRACE {
                    return Some("owner_disconnected");
                }
            }
        }

        if voice_active {
            self.voice_inactive_since = None;
        } else {
            let since = *self.voice_inactive_since.get_or_insert(now);
            if now.duration_since(since) >= VOICE_INACTIVE_GRACE {
                return Some("voice_ended");
            }
        }

        None
    }
}

fn spawn_room_watchdog(
    my_gen: u64,
    room: Arc<Room>,
    mut events: tokio::sync::mpsc::UnboundedReceiver<RoomEvent>,
    session_stop: Arc<AtomicBool>,
    runtime_hooks: Option<ShareRuntimeHooks>,
) -> tauri::async_runtime::JoinHandle<()> {
    let owner_id = room
        .local_participant()
        .identity()
        .as_str()
        .strip_prefix("screen:")
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let owner_initially_present = owner_id
        .as_deref()
        .map(|oid| {
            room.remote_participants()
                .values()
                .any(|p| p.identity().as_str() == oid)
        })
        .unwrap_or(false);

    tauri::async_runtime::spawn(async move {
        let mut wd = OwnerWatchdogState::new(owner_initially_present);
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let trigger_stop = |reason: &'static str| {
            if !session_stop.swap(true, Ordering::AcqRel) {
                tracing::warn!(
                    "[native-media] watchdog triggering stop gen={} reason={}",
                    my_gen,
                    reason
                );
                if let Some(ref hooks) = runtime_hooks {
                    hooks.emit(
                        "native-media:stopped",
                        serde_json::json!({ "reason": reason }),
                    );
                }
                tauri::async_runtime::spawn(async move {
                    stop_native_share_if_gen(my_gen).await;
                });
            }
        };

        loop {
            if session_stop.load(Ordering::Acquire) {
                break;
            }
            tokio::select! {
                ev = events.recv() => {
                    match ev {
                        None | Some(RoomEvent::Disconnected { .. }) => {
                            trigger_stop("room_disconnected");
                            break;
                        }
                        Some(RoomEvent::ParticipantConnected(p)) => {
                            if owner_id.as_deref() == Some(p.identity().as_str()) {
                                wd.on_owner_connected();
                            }
                        }
                        Some(RoomEvent::ParticipantDisconnected(p)) => {
                            if owner_id.as_deref() == Some(p.identity().as_str()) {
                                wd.on_owner_disconnected(Instant::now());
                            }
                        }
                        Some(_) => {}
                    }
                }
                _ = tick.tick() => {
                    if session_stop.load(Ordering::Acquire) {
                        break;
                    }
                    let owner_present = owner_id
                        .as_deref()
                        .map(|oid| {
                            room.remote_participants()
                                .values()
                                .any(|p| p.identity().as_str() == oid)
                        })
                        .unwrap_or(false);
                    let voice_active = runtime_hooks
                        .as_ref()
                        .map(|h| h.voice_active())
                        .unwrap_or(true);
                    if let Some(reason) = wd.evaluate(Instant::now(), owner_present, voice_active) {
                        trigger_stop(reason);
                        break;
                    }
                }
            }
        }
    })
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
    session_stop: Arc<AtomicBool>,
    my_gen: u64,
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
    // Use queue_size_ms = 0 (verified synchronous fast-path in webrtc-sys audio_track.cpp)
    // so capture_frame() never blocks forever on an uncompleted oneshot callback during teardown.
    let audio_source = NativeAudioSource::new(
        AudioSourceOptions {
            echo_cancellation: false,
            noise_suppression: false,
            auto_gain_control: false,
        },
        AUDIO_SAMPLE_RATE,
        AUDIO_CHANNELS as u32,
        0,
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
    let pub_res = match await_or_cancel(
        my_gen,
        Duration::from_secs(8),
        room.local_participant()
            .publish_track(LocalTrack::Audio(audio_track), audio_pub_opts),
    )
    .await
    {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => {
            tracing::warn!("[native-media] audio publish failed: {e}");
            wasapi.stop();
            return None;
        }
        Err(reason) => {
            tracing::warn!("[native-media] audio publish aborted: {reason}");
            wasapi.stop();
            return None;
        }
    };
    apply_e2ee_key_index(room, key_idx);

    let a_stop = Arc::new(AtomicBool::new(false));
    let (pcm_tx, mut pcm_rx) = tokio::sync::mpsc::channel(16);
    let a_stop_thread = Arc::clone(&a_stop);
    let s_stop_thread = Arc::clone(&session_stop);
    let bridge_thread = std::thread::Builder::new()
        .name("velavox-native-audio-bridge".to_string())
        .spawn(move || {
            while !a_stop_thread.load(Ordering::Acquire) && !s_stop_thread.load(Ordering::Acquire) {
                if let Some(f) = wasapi.recv_frame_timeout(Duration::from_millis(20)) {
                    // Non-blocking send: drop frame if consumer lags rather than deadlocking teardown.
                    match pcm_tx.try_send(f) {
                        Ok(()) | Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {}
                        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => break,
                    }
                }
            }
            wasapi.stop();
        })
        .ok();
    let a_stop_task = Arc::clone(&a_stop);
    let s_stop_task = Arc::clone(&session_stop);
    let task_source = audio_source.clone();
    let task = tauri::async_runtime::spawn(async move {
        while !a_stop_task.load(Ordering::Acquire) && !s_stop_task.load(Ordering::Acquire) {
            match tokio::time::timeout(Duration::from_millis(40), pcm_rx.recv()).await {
                Ok(Some(f)) => {
                    let af = AudioFrame {
                        data: Cow::Borrowed(&f.samples),
                        sample_rate: AUDIO_SAMPLE_RATE,
                        num_channels: AUDIO_CHANNELS as u32,
                        samples_per_channel: AUDIO_FRAME_SAMPLES_PER_CH as u32,
                    };
                    let _ = tokio::time::timeout(
                        Duration::from_millis(250),
                        task_source.capture_frame(&af),
                    )
                    .await;
                }
                Ok(None) => break,
                Err(_) => continue,
            }
        }
    });

    Some(ActiveAudioHandle {
        stop_flag: a_stop,
        audio_source,
        task,
        bridge_thread,
        track_sid: pub_res.sid(),
        backend_name,
    })
}

async fn stop_audio_handle(room: Option<&Room>, mut handle: ActiveAudioHandle) {
    handle.stop_flag.store(true, Ordering::Release);
    handle.audio_source.clear_buffer();
    handle.task.abort();
    let _ = tokio::time::timeout(Duration::from_millis(500), handle.task).await;
    if let Some(bt) = handle.bridge_thread.take() {
        let _ = tokio::time::timeout(
            Duration::from_millis(1000),
            tokio::task::spawn_blocking(move || {
                let _ = bt.join();
            }),
        )
        .await;
    }
    if let Some(r) = room {
        let _ = tokio::time::timeout(
            Duration::from_millis(1000),
            r.local_participant().unpublish_track(&handle.track_sid),
        )
        .await;
    }
}

struct VideoThreadInitMeta {
    codec: HardwareCodec,
    encoder_name: String,
    zero_copy_d3d11: bool,
}

enum VideoSourceBinding {
    Direct(NativeVideoSource),
    Deferred(std::sync::mpsc::Receiver<NativeVideoSource>),
}

/// Spawn the dedicated OS thread that owns `MfHardwareEncoder` (COM + MF init,
/// resize rebuild, and shutdown ALL happen on this single thread — K4).
#[allow(clippy::too_many_arguments)]
fn spawn_video_publisher_thread(
    my_gen: u64,
    my_video_gen: u64,
    video_gen_arc: Arc<AtomicU64>,
    runtime_hooks: Option<ShareRuntimeHooks>,
    source_id: String,
    cap_max_w: Option<u32>,
    cap_max_h: Option<u32>,
    mut video_cap: WgcVideoCaptureSession,
    encoder_config: EncoderConfig,
    content_mode: ContentMode,
    first_frame: CapturedNv12Frame,
    session_stop: Arc<AtomicBool>,
    v_stop: Arc<AtomicBool>,
    manual_kf: Arc<AtomicBool>,
    v_tel: Arc<ShareTelemetry>,
    source_binding: VideoSourceBinding,
    v_sec_slot: Arc<std::sync::Mutex<Option<SecondaryTrackSlot>>>,
    init_min_bps: u32,
    init_max_bps: u32,
    v_fps: u32,
    v_bitrate_bps: u32,
    v_temporal_layers: u32,
    init_tx: std::sync::mpsc::SyncSender<Result<VideoThreadInitMeta, String>>,
) -> Result<std::thread::JoinHandle<()>, String> {
    let mut cur_w = first_frame.width;
    let mut cur_h = first_frame.height;
    let mut cur_min_bps = init_min_bps;
    let mut cur_max_bps = init_max_bps;

    std::thread::Builder::new()
        .name("velavox-native-video-pub".to_string())
        .spawn(move || {
            // 1. Open hardware MFT strictly on THIS thread (same thread that will flush & shut it down).
            let mut encoder = match MfHardwareEncoder::new(encoder_config, Some(&first_frame)) {
                Ok(enc) => enc,
                Err(e) => {
                    video_cap.stop();
                    drop(video_cap);
                    let _ = init_tx.send(Err(e));
                    return;
                }
            };
            let locked_codec = encoder.codec();
            let _ = init_tx.send(Ok(VideoThreadInitMeta {
                codec: locked_codec,
                encoder_name: encoder.encoder_name().to_string(),
                zero_copy_d3d11: encoder.is_zero_copy_d3d11(),
            }));

            // 2. Resolve LiveKit NativeVideoSource (deferred during start_share until Room::connect completes).
            let v_source = match source_binding {
                VideoSourceBinding::Direct(s) => s,
                VideoSourceBinding::Deferred(rx) => loop {
                    if session_stop.load(Ordering::Acquire) || v_stop.load(Ordering::Acquire) {
                        encoder.shutdown();
                        drop(encoder);
                        video_cap.stop();
                        drop(video_cap);
                        return;
                    }
                    match rx.recv_timeout(Duration::from_millis(25)) {
                        Ok(s) => break s,
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                            encoder.shutdown();
                            drop(encoder);
                            video_cap.stop();
                            drop(video_cap);
                            return;
                        }
                    }
                },
            };

            fn encode_and_push(
                encoder: &mut MfHardwareEncoder,
                v_source: &NativeVideoSource,
                v_tel: Option<&ShareTelemetry>,
                v_min_bps: u32,
                v_max_bps: u32,
                mut bitrate_ctrl: Option<&mut NativeBitrateController>,
                mut win_counters: Option<&mut (Instant, u64, u64)>,
                frame: &CapturedNv12Frame,
            ) -> Result<bool, String> {
                if let Some(rc) = v_source.take_rate_control_request() {
                    let raw_target = rc.target_bitrate_bps as u32;
                    if let Some(ctrl) = bitrate_ctrl.as_deref_mut() {
                        if let Some(next_bps) = ctrl.on_rate_control(raw_target, Instant::now()) {
                            encoder.update_bitrate(next_bps);
                            if let Some(t) = v_tel {
                                t.bitrate_bps.store(next_bps as u64, Ordering::Relaxed);
                            }
                        }
                    } else {
                        let target = raw_target.clamp(v_min_bps, v_max_bps);
                        encoder.update_bitrate(target);
                        if let Some(t) = v_tel {
                            t.bitrate_bps.store(target as u64, Ordering::Relaxed);
                        }
                    }
                }
                let pkts = encoder.encode_d3d11_frame(frame)?;
                let mut sent_keyframe = false;
                for pkt in pkts {
                    let pkt_bytes = pkt.data.len() as u64;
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
                            if let Some((ref mut win_at, ref mut win_frames, ref mut win_bytes)) =
                                win_counters.as_deref_mut()
                            {
                                *win_frames += 1;
                                *win_bytes += pkt_bytes;
                                let elapsed = win_at.elapsed();
                                if elapsed >= Duration::from_secs(1) {
                                    let dt = elapsed.as_secs_f64();
                                    let fps = ((*win_frames as f64) / dt).round() as u64;
                                    let kbps = ((*win_bytes as f64 * 8.0) / dt / 1000.0).round() as u64;
                                    t.measured_fps.store(fps, Ordering::Relaxed);
                                    t.measured_bitrate_kbps.store(kbps, Ordering::Relaxed);
                                    *win_at = Instant::now();
                                    *win_frames = 0;
                                    *win_bytes = 0;
                                }
                            }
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
            let pts_origin = first_frame.pts_us;
            let mut bitrate_ctrl =
                NativeBitrateController::new(v_bitrate_bps, cur_min_bps, cur_max_bps, started_at);
            let mut startup_idr_idx = 0usize;
            let mut last_idr_at = Instant::now();
            let mut last_pushed_pts_us = first_frame.pts_us;
            let mut tdr_rebuilds: u32 = 0;
            let mut stats_win: (Instant, u64, u64) = (started_at, 0, 0);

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
                cur_min_bps,
                cur_max_bps,
                Some(&mut bitrate_ctrl),
                Some(&mut stats_win),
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

            let attempt_tdr_rebuild = |sec_state: &mut Option<(
                GpuNv12Downscaler,
                MfHardwareEncoder,
                SecondaryLayerPlan,
                i64,
            )>,
                                       encoder: &mut MfHardwareEncoder,
                                       video_cap: &mut WgcVideoCaptureSession,
                                       tdr_rebuilds: &mut u32|
             -> Result<(CapturedNv12Frame, MfHardwareEncoder, NativeBitrateController), String> {
                *tdr_rebuilds += 1;
                tracing::warn!("[native-media] GPU TDR detected; attempting single-thread 1x rebuild");
                if let Some((_, mut se, _, _)) = sec_state.take() {
                    se.shutdown();
                }
                encoder.shutdown();
                video_cap.stop();

                let sleep_deadline = Instant::now() + Duration::from_millis(150);
                while Instant::now() < sleep_deadline {
                    if session_stop.load(Ordering::Acquire) || v_stop.load(Ordering::Acquire) {
                        return Err("Ekran paylaşımı iptal edildi.".to_string());
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }

                let mut new_cap = WgcVideoCaptureSession::start(VideoCaptureConfig {
                    source_id: source_id.clone(),
                    max_width: cap_max_w,
                    max_height: cap_max_h,
                    max_fps: v_fps,
                    capture_cursor: true,
                })?;
                if SHARE_GEN.load(Ordering::Acquire) == my_gen {
                    if let Ok(mut hk) = active_stop_hooks().lock() {
                        hk.slot = Some(new_cap.slot_close_handle());
                    }
                }
                let frame_deadline = Instant::now() + Duration::from_millis(1200);
                let new_first = loop {
                    if session_stop.load(Ordering::Acquire) || v_stop.load(Ordering::Acquire) {
                        new_cap.stop();
                        return Err("Ekran paylaşımı iptal edildi.".to_string());
                    }
                    match new_cap.recv_frame_timeout(Duration::from_millis(50)) {
                        FrameRecv::Frame(f) => break f,
                        FrameRecv::Closed => {
                            new_cap.stop();
                            return Err("Seçilen pencere veya ekran kapandı.".to_string());
                        }
                        FrameRecv::Timeout => {
                            if Instant::now() >= frame_deadline {
                                new_cap.stop();
                                return Err("İlk kare alınamadı.".to_string());
                            }
                        }
                    }
                };
                let rebuilt_plan = compute_native_encode_plan(
                    new_first.width,
                    new_first.height,
                    v_fps,
                    content_mode,
                    None,
                    v_temporal_layers > 1,
                );
                let mut new_enc = match MfHardwareEncoder::new(
                    EncoderConfig {
                        codec_preference: Some(locked_codec),
                        width: new_first.width,
                        height: new_first.height,
                        fps: v_fps,
                        bitrate_bps: rebuilt_plan.start_bitrate_bps,
                        temporal_layers: v_temporal_layers,
                        e2ee_mode: true,
                    },
                    Some(&new_first),
                ) {
                    Ok(e) => e,
                    Err(e) => {
                        new_cap.stop();
                        return Err(e);
                    }
                };
                new_enc.request_keyframe();
                let new_ctrl = NativeBitrateController::new(
                    rebuilt_plan.start_bitrate_bps,
                    rebuilt_plan.min_bitrate_bps,
                    rebuilt_plan.max_bitrate_bps,
                    Instant::now(),
                );
                *video_cap = new_cap;
                Ok((new_first, new_enc, new_ctrl))
            };

            while fatal_err.is_none()
                && !session_stop.load(Ordering::Acquire)
                && !v_stop.load(Ordering::Acquire)
            {
                match video_cap.recv_frame_timeout(Duration::from_millis(25)) {
                    FrameRecv::Frame(mut frame) => {
                        if v_tel.paused_minimized.swap(false, Ordering::AcqRel) {
                            encoder.request_keyframe();
                        }
                        if frame.width != cur_w || frame.height != cur_h {
                            // Rebuild MFT cleanly on live window resize keeping the published codec
                            // locked and updating bitrate ceilings for the new resolution (Y7).
                            encoder.shutdown();
                            let resized_plan = compute_native_encode_plan(
                                frame.width,
                                frame.height,
                                v_fps,
                                content_mode,
                                None,
                                v_temporal_layers > 1,
                            );
                            let next_bitrate = resized_plan.start_bitrate_bps.max(
                                (v_tel.bitrate_bps.load(Ordering::Relaxed) as u32)
                                    .min(resized_plan.max_bitrate_bps),
                            );
                            match MfHardwareEncoder::new(
                                EncoderConfig {
                                    codec_preference: Some(locked_codec),
                                    width: frame.width,
                                    height: frame.height,
                                    fps: v_fps,
                                    bitrate_bps: next_bitrate.max(v_bitrate_bps.min(resized_plan.max_bitrate_bps)),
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
                                    cur_min_bps = resized_plan.min_bitrate_bps;
                                    cur_max_bps = resized_plan.max_bitrate_bps;
                                    bitrate_ctrl = NativeBitrateController::new(
                                        next_bitrate,
                                        cur_min_bps,
                                        cur_max_bps,
                                        Instant::now(),
                                    );
                                    v_tel.width.store(cur_w as u64, Ordering::Relaxed);
                                    v_tel.height.store(cur_h as u64, Ordering::Relaxed);
                                    v_tel
                                        .bitrate_bps
                                        .store(next_bitrate as u64, Ordering::Relaxed);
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
                            cur_min_bps,
                            cur_max_bps,
                            Some(&mut bitrate_ctrl),
                            Some(&mut stats_win),
                            &frame,
                        ) {
                            Ok(sent_kf) => {
                                if sent_kf {
                                    last_idr_at = Instant::now();
                                }
                            }
                            Err(e) => {
                                if is_gpu_device_lost_error(&e) && tdr_rebuilds == 0 {
                                    match attempt_tdr_rebuild(
                                        &mut sec_state,
                                        &mut encoder,
                                        &mut video_cap,
                                        &mut tdr_rebuilds,
                                    ) {
                                        Ok((new_first, new_enc, new_ctrl)) => {
                                            cur_w = new_first.width;
                                            cur_h = new_first.height;
                                            encoder = new_enc;
                                            bitrate_ctrl = new_ctrl;
                                            v_tel.width.store(cur_w as u64, Ordering::Relaxed);
                                            v_tel.height.store(cur_h as u64, Ordering::Relaxed);
                                            last_frame = new_first;
                                            last_idr_at = Instant::now();
                                            continue;
                                        }
                                        Err(re) if !session_stop.load(Ordering::Acquire) && !v_stop.load(Ordering::Acquire) => {
                                            tracing::warn!("[native-media] TDR rebuild failed: {re}");
                                            fatal_err = Some("Ekran kartı sürücüsü sıfırlandı ve yayın kurtarılamadı. Ekran paylaşımını yeniden başlatın.".to_string());
                                            break;
                                        }
                                        Err(_) => break,
                                    }
                                }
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
                                                None,
                                                None,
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
                        if video_cap.is_device_lost()
                            && tdr_rebuilds == 0
                            && !session_stop.load(Ordering::Acquire)
                            && !v_stop.load(Ordering::Acquire)
                        {
                            match attempt_tdr_rebuild(
                                &mut sec_state,
                                &mut encoder,
                                &mut video_cap,
                                &mut tdr_rebuilds,
                            ) {
                                Ok((new_first, new_enc, new_ctrl)) => {
                                    cur_w = new_first.width;
                                    cur_h = new_first.height;
                                    encoder = new_enc;
                                    bitrate_ctrl = new_ctrl;
                                    v_tel.width.store(cur_w as u64, Ordering::Relaxed);
                                    v_tel.height.store(cur_h as u64, Ordering::Relaxed);
                                    last_frame = new_first;
                                    last_idr_at = Instant::now();
                                    continue;
                                }
                                Err(re) if !session_stop.load(Ordering::Acquire) && !v_stop.load(Ordering::Acquire) => {
                                    tracing::warn!("[native-media] TDR rebuild failed: {re}");
                                    fatal_err = Some("Ekran kartı sürücüsü sıfırlandı ve yayın kurtarılamadı. Ekran paylaşımını yeniden başlatın.".to_string());
                                    break;
                                }
                                Err(_) => break,
                            }
                        }
                        closed_organically = !session_stop.load(Ordering::Acquire)
                            && !v_stop.load(Ordering::Acquire);
                        break;
                    }
                    FrameRecv::Timeout => {
                        // Graceful minimized window pause (Y3/O4): keep room alive without stale IDR spam.
                        #[cfg(windows)]
                        let minimized_now = if let Some((false, raw_hwnd)) = parse_source_id(&source_id) {
                            unsafe {
                                windows::Win32::UI::WindowsAndMessaging::IsIconic(
                                    windows::Win32::Foundation::HWND(raw_hwnd as *mut _),
                                )
                                .as_bool()
                            }
                        } else {
                            video_cap.is_paused_minimized()
                        };
                        #[cfg(not(windows))]
                        let minimized_now = video_cap.is_paused_minimized();

                        v_tel.paused_minimized.store(minimized_now, Ordering::Release);
                        if minimized_now {
                            v_tel.measured_fps.store(0, Ordering::Relaxed);
                            v_tel.measured_bitrate_kbps.store(0, Ordering::Relaxed);
                            continue;
                        }

                        // On static desktops, still emit startup/periodic/PLI IDR keyframes
                        // using real monotonic wall-clock PTS (Y1).
                        let need_kf =
                            maybe_force_idr(&mut encoder, &last_idr_at, &mut startup_idr_idx);
                        if need_kf {
                            let wall_pts =
                                pts_origin.saturating_add(started_at.elapsed().as_micros() as i64);
                            last_pushed_pts_us = wall_pts.max(last_pushed_pts_us + 1_000);
                            last_frame.pts_us = last_pushed_pts_us;
                            match encode_and_push(
                                &mut encoder,
                                &v_source,
                                Some(&v_tel),
                                cur_min_bps,
                                cur_max_bps,
                                Some(&mut bitrate_ctrl),
                                Some(&mut stats_win),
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
            drop(encoder);
            video_cap.stop();
            drop(video_cap);

            // Guard against stale thread from a previous reconfigure killing a newer video_gen (O5).
            if !session_stop.load(Ordering::Acquire)
                && !v_stop.load(Ordering::Acquire)
                && video_gen_arc.load(Ordering::Acquire) == my_video_gen
            {
                if let Some(err) = fatal_err {
                    tracing::warn!(
                        "[native-media] video thread fatal error gen={}: {}",
                        my_gen,
                        err
                    );
                    session_stop.store(true, Ordering::Release);
                    v_stop.store(true, Ordering::Release);
                    if let Some(ref hooks) = runtime_hooks {
                        hooks.emit(
                            "native-media:error",
                            serde_json::json!({ "message": err }),
                        );
                    }
                    tauri::async_runtime::spawn(async move {
                        stop_native_share_if_gen(my_gen).await;
                    });
                } else if closed_organically {
                    tracing::info!(
                        "[native-media] video source closed organically gen={}",
                        my_gen
                    );
                    session_stop.store(true, Ordering::Release);
                    v_stop.store(true, Ordering::Release);
                    if let Some(ref hooks) = runtime_hooks {
                        hooks.emit(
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
    _estimated_uplink_kbps: Option<u32>,
) -> Result<
    (
        WgcVideoCaptureSession,
        CapturedNv12Frame,
        crate::native_media::encoder::NativeEncodePlan,
    ),
    String,
> {
    #[cfg(windows)]
    if let Some((false, raw_hwnd)) = parse_source_id(source_id) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::IsIconic;
        let minimized = unsafe { IsIconic(HWND(raw_hwnd as *mut _)).as_bool() };
        if minimized {
            return Err(
                "Paylaşmak istediğiniz pencere simge durumuna küçültülmüş. Lütfen pencereyi açıp tekrar deneyin."
                    .to_string(),
            );
        }
    }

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

    let elevated_uac_hint = || -> bool {
        #[cfg(windows)]
        {
            if let Some((false, raw_hwnd)) = parse_source_id(source_id) {
                return crate::native_media::sources::is_hwnd_elevated(raw_hwnd);
            }
        }
        false
    };

    let mut video_cap = match WgcVideoCaptureSession::start(VideoCaptureConfig {
        source_id: source_id.to_string(),
        max_width: max_w,
        max_height: max_h,
        max_fps: clamped_fps,
        capture_cursor: true,
    }) {
        Ok(vc) => vc,
        Err(e) => {
            if elevated_uac_hint() {
                return Err(
                    "Bu pencere yönetici haklarıyla çalışıyor ve doğrudan yakalanamıyor. 'Ekranlar' sekmesinden tüm ekranı paylaşabilirsin."
                        .to_string(),
                );
            }
            return Err(e);
        }
    };

    let first_frame = match video_cap.recv_frame_timeout(Duration::from_millis(1200)) {
        FrameRecv::Frame(f) => f,
        FrameRecv::Closed => {
            video_cap.stop();
            return Err("Seçilen pencere veya ekran kapandı.".to_string());
        }
        FrameRecv::Timeout => {
            video_cap.stop();
            if elevated_uac_hint() {
                return Err(
                    "Bu pencere yönetici haklarıyla çalışıyor ve doğrudan yakalanamıyor. 'Ekranlar' sekmesinden tüm ekranı paylaşabilirsin."
                        .to_string(),
                );
            }
            return Err("İlk video karesi alınamadı (zaman aşımı).".to_string());
        }
    };

    let plan = compute_native_encode_plan(
        first_frame.width,
        first_frame.height,
        clamped_fps,
        content_mode,
        None,
        false,
    );

    Ok((video_cap, first_frame, plan))
}

const UNPUBLISH_TRACK_TIMEOUT: Duration = Duration::from_secs(1);
const ROOM_CLOSE_TIMEOUT: Duration = Duration::from_millis(3500);
const WATCHDOG_ABORT_TIMEOUT: Duration = Duration::from_millis(250);

/// Pure, testable teardown orchestrator enforcing the 4-stage stop sequence:
///   1) stop flags + slot close + watchdog abort
///   2) parallel `unpublish_track` for all published SIDs (`<= 1s` each)
///   3) `room.close()` with generous LeaveRequest timeout (`3.5s`)
///   4) audio/video thread joins
pub(crate) async fn run_ordered_share_teardown<U, UFut, C, CFut, J, JFut>(
    track_sids: Vec<String>,
    unpublish_one: U,
    close_room: C,
    join_workers: J,
) where
    U: Fn(String) -> UFut,
    UFut: std::future::Future<Output = Result<(), String>>,
    C: FnOnce() -> CFut,
    CFut: std::future::Future<Output = Result<(), String>>,
    J: FnOnce() -> JFut,
    JFut: std::future::Future<Output = ()>,
{
    if !track_sids.is_empty() {
        let mut futs = Vec::with_capacity(track_sids.len());
        for sid in track_sids {
            futs.push(async {
                let res = tokio::time::timeout(UNPUBLISH_TRACK_TIMEOUT, unpublish_one(sid.clone())).await;
                (sid, res)
            });
        }
        let results = futures_util::future::join_all(futs).await;
        for (sid, res) in results {
            match res {
                Ok(Ok(())) => {
                    tracing::info!("[native-media] unpublish_track ok sid={}", sid);
                }
                Ok(Err(e)) => {
                    tracing::warn!("[native-media] unpublish_track failed sid={} err={}", sid, e);
                }
                Err(_) => {
                    tracing::warn!("[native-media] unpublish_track timed out sid={}", sid);
                }
            }
        }
    }

    match tokio::time::timeout(ROOM_CLOSE_TIMEOUT, close_room()).await {
        Ok(Ok(())) => {
            tracing::info!("[native-media] room.close() complete");
        }
        Ok(Err(e)) => {
            tracing::warn!("[native-media] room.close() error: {}", e);
        }
        Err(_) => {
            tracing::warn!(
                "[native-media] room.close() timed out after {}ms",
                ROOM_CLOSE_TIMEOUT.as_millis()
            );
        }
    }

    join_workers().await;
}

async fn unpublish_tracks_and_close_room(room: Arc<Room>, track_sids: Vec<TrackSid>) {
    let strong_before = Arc::strong_count(&room);
    tracing::info!(
        "[native-media] teardown room strong_count={} tracks_to_unpublish={}",
        strong_before,
        track_sids.len()
    );
    let sid_strings: Vec<String> = track_sids.iter().map(|s| s.to_string()).collect();
    let room_for_unpub = Arc::clone(&room);
    let room_for_close = Arc::clone(&room);
    run_ordered_share_teardown(
        sid_strings,
        move |sid_str| {
            let r = Arc::clone(&room_for_unpub);
            async move {
                let sid: TrackSid = sid_str
                    .try_into()
                    .map_err(|_| "invalid track sid".to_string())?;
                r.local_participant()
                    .unpublish_track(&sid)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            }
        },
        move || async move {
            room_for_close
                .close()
                .await
                .map_err(|e| e.to_string())
        },
        || async {},
    )
    .await;
    let strong_after = Arc::strong_count(&room);
    tracing::info!(
        "[native-media] dropping room handle (strong_count={})",
        strong_after
    );
    drop(room);
}

async fn stop_active_share_inner(mut s: ActiveNativeShare) {
    // Stage 1: lower stop flags, close WGC frame slot, and abort+drain watchdog so
    // no background task keeps an Arc<Room> alive during room.close().
    NATIVE_SHARE_ACTIVE_FAST.store(false, Ordering::Release);
    s.session_stop_flag.store(true, Ordering::Release);
    s.video_stop_flag.store(true, Ordering::Release);
    if let Some(ref audio) = s.audio_handle {
        audio.stop_flag.store(true, Ordering::Release);
        audio.audio_source.clear_buffer();
    }
    s.slot_closer.close();
    if let Ok(mut g) = s.secondary_slot.lock() {
        g.take();
    }
    s.telemetry.secondary_active.store(false, Ordering::Release);
    if let Some(wd) = s.watchdog_task.take() {
        wd.abort();
        let _ = tokio::time::timeout(WATCHDOG_ABORT_TIMEOUT, wd).await;
    }

    // Collect all published track SIDs (primary video, optional secondary video, optional audio).
    let mut track_sids: Vec<TrackSid> = Vec::with_capacity(3);
    track_sids.push(s.primary_track_sid.clone());
    if let Some(sec_sid) = s.secondary_track_sid.take() {
        track_sids.push(sec_sid);
    }
    if let Some(ref audio) = s.audio_handle {
        track_sids.push(audio.track_sid.clone());
    }

    // Stage 2 & 3: explicitly unpublish every track in parallel (<= 1s) so viewers
    // receive TrackUnpublished immediately, then await room.close() (3.5s) for LeaveRequest
    // and drop the Room handle cleanly.
    unpublish_tracks_and_close_room(s.room, track_sids).await;

    // Stage 4: join audio and video worker threads.
    if let Some(audio) = s.audio_handle.take() {
        stop_audio_handle(None, audio).await;
    }
    if let Some(handle) = s.video_thread.take() {
        let _ = tokio::time::timeout(
            Duration::from_millis(2000),
            tokio::task::spawn_blocking(move || {
                let _ = handle.join();
            }),
        )
        .await;
    }
}

/// Start companion `screen:<userId>` publishing session using a generation
/// pre-reserved before token/E2EE HTTP calls (K5).
pub async fn start_native_share(
    livekit_url: String,
    token: String,
    e2ee_key_b64: String,
    mls_epoch: u64,
    req: NativeShareRequest,
    app_handle: Option<tauri::AppHandle>,
    my_gen: u64,
) -> Result<NativeShareStatus, String> {
    start_native_share_with_hooks(
        livekit_url,
        token,
        e2ee_key_b64,
        mls_epoch,
        req,
        app_handle.map(ShareRuntimeHooks::from_app_handle),
        my_gen,
    )
    .await
}

async fn start_native_share_with_hooks(
    livekit_url: String,
    token: String,
    e2ee_key_b64: String,
    mls_epoch: u64,
    req: NativeShareRequest,
    runtime_hooks: Option<ShareRuntimeHooks>,
    my_gen: u64,
) -> Result<NativeShareStatus, String> {
    let _start_guard = begin_share_start_guard();
    tracing::info!(
        "[native-media] start_native_share enter gen={} kind={} req={:?}x{:?}@{} audio={}",
        my_gen,
        req.source_kind,
        req.width,
        req.height,
        req.fps,
        req.audio_mode
    );
    let _lifecycle = lifecycle_lock().lock().await;
    if SHARE_GEN.load(Ordering::Acquire) != my_gen {
        return Err("Ekran paylaşımı iptal edildi.".to_string());
    }

    // Drain and fully close any previous session before starting a new one.
    let prev = {
        let mut guard = manager().lock().await;
        guard.take()
    };
    if let Ok(mut g) = active_stop_hooks().lock() {
        *g = ActiveStopHooks::default();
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
    let (mut video_cap, first_frame, plan) = match await_or_cancel(
        my_gen,
        Duration::from_secs(8),
        open_capture_and_plan(
            &req.source_id,
            req.width,
            req.height,
            req.fps,
            content_mode,
            req.estimated_uplink_kbps,
        ),
    )
    .await
    {
        Ok(res) => res?,
        Err("cancelled") => return Err("Ekran paylaşımı iptal edildi.".to_string()),
        Err(_) => return Err("Ekran yakalama başlatma zaman aşımına uğradı.".to_string()),
    };
    tracing::info!(
        "[native-media] WGC opened gen={} {}x{}@{} hdr={}",
        my_gen,
        first_frame.width,
        first_frame.height,
        plan.fps,
        video_cap.stats().hdr_active
    );

    if SHARE_GEN.load(Ordering::Acquire) != my_gen {
        video_cap.stop();
        return Err("Ekran paylaşımı iptal edildi.".to_string());
    }

    let actual_w = first_frame.width;
    let actual_h = first_frame.height;
    let slot_closer = video_cap.slot_close_handle();
    let session_stop_flag = Arc::new(AtomicBool::new(false));
    let video_stop_flag = Arc::new(AtomicBool::new(false));
    let manual_keyframe_flag = Arc::new(AtomicBool::new(false));
    let video_gen_arc = Arc::new(AtomicU64::new(1));

    if let Ok(mut g) = active_stop_hooks().lock() {
        g.session_stop = Some(Arc::clone(&session_stop_flag));
        g.video_stop = Some(Arc::clone(&video_stop_flag));
        g.audio_stop = None;
        g.slot = Some(Arc::clone(&slot_closer));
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
        paused_minimized: AtomicBool::new(false),
        measured_fps: AtomicU64::new(0),
        measured_bitrate_kbps: AtomicU64::new(0),
    });

    // 2. Spawn video publisher thread FIRST so MfHardwareEncoder init, resize, and
    // shutdown run 100% on the exact same OS thread (K4).
    let (init_tx, init_rx) = std::sync::mpsc::sync_channel::<Result<VideoThreadInitMeta, String>>(1);
    let (source_tx, source_rx) = std::sync::mpsc::channel::<NativeVideoSource>();
    let cap_max_w = if req.width.is_none() && req.height.is_none() {
        None
    } else {
        req.width.map(|w| (w.max(2)) & !1)
    };
    let cap_max_h = if req.width.is_none() && req.height.is_none() {
        None
    } else {
        req.height.map(|h| (h.max(2)) & !1)
    };
    let video_thread = match spawn_video_publisher_thread(
        my_gen,
        1,
        Arc::clone(&video_gen_arc),
        runtime_hooks.clone(),
        req.source_id.clone(),
        cap_max_w,
        cap_max_h,
        video_cap,
        EncoderConfig {
            codec_preference: HardwareCodec::from_pref(req.codec_pref.as_deref()),
            width: actual_w,
            height: actual_h,
            fps: plan.fps,
            bitrate_bps: plan.start_bitrate_bps,
            temporal_layers: plan.temporal_layers,
            e2ee_mode: true,
        },
        content_mode,
        first_frame,
        Arc::clone(&session_stop_flag),
        Arc::clone(&video_stop_flag),
        Arc::clone(&manual_keyframe_flag),
        Arc::clone(&telemetry),
        VideoSourceBinding::Deferred(source_rx),
        Arc::clone(&secondary_slot),
        plan.min_bitrate_bps,
        plan.max_bitrate_bps,
        plan.fps,
        plan.start_bitrate_bps,
        plan.temporal_layers,
        init_tx,
    ) {
        Ok(h) => h,
        Err(e) => {
            if let Ok(mut g) = active_stop_hooks().lock() {
                *g = ActiveStopHooks::default();
            }
            return Err(e);
        }
    };

    let init_meta = match tokio::task::spawn_blocking(move || {
        init_rx.recv_timeout(Duration::from_secs(5))
    })
    .await
    {
        Ok(Ok(Ok(meta))) => meta,
        Ok(Ok(Err(e))) => {
            session_stop_flag.store(true, Ordering::Release);
            video_stop_flag.store(true, Ordering::Release);
            slot_closer.close();
            drop(source_tx);
            let _ = tokio::time::timeout(
                Duration::from_millis(1500),
                tokio::task::spawn_blocking(move || {
                    let _ = video_thread.join();
                }),
            )
            .await;
            if let Ok(mut g) = active_stop_hooks().lock() {
                *g = ActiveStopHooks::default();
            }
            return Err(e);
        }
        _ => {
            session_stop_flag.store(true, Ordering::Release);
            video_stop_flag.store(true, Ordering::Release);
            slot_closer.close();
            drop(source_tx);
            let _ = tokio::time::timeout(
                Duration::from_millis(1500),
                tokio::task::spawn_blocking(move || {
                    let _ = video_thread.join();
                }),
            )
            .await;
            if let Ok(mut g) = active_stop_hooks().lock() {
                *g = ActiveStopHooks::default();
            }
            return Err("Donanım video kodlayıcı başlatılamadı (zaman aşımı).".to_string());
        }
    };
    let chosen_codec = init_meta.codec;
    let encoder_name = init_meta.encoder_name;
    let zero_copy_d3d11 = init_meta.zero_copy_d3d11;
    tracing::info!(
        "[native-media] MFT initialized gen={} codec={} encoder=\"{}\" zero_copy_d3d11={}",
        my_gen,
        chosen_codec.as_str(),
        encoder_name,
        zero_copy_d3d11
    );

    let abort_before_room = |video_thread: std::thread::JoinHandle<()>| async {
        session_stop_flag.store(true, Ordering::Release);
        video_stop_flag.store(true, Ordering::Release);
        slot_closer.close();
        let _ = tokio::time::timeout(
            Duration::from_millis(1500),
            tokio::task::spawn_blocking(move || {
                let _ = video_thread.join();
            }),
        )
        .await;
        if let Ok(mut g) = active_stop_hooks().lock() {
            *g = ActiveStopHooks::default();
        }
    };

    if SHARE_GEN.load(Ordering::Acquire) != my_gen {
        drop(source_tx);
        abort_before_room(video_thread).await;
        return Err("Ekran paylaşımı iptal edildi.".to_string());
    }

    // 3. Connect companion LiveKit room (publish-only, dynacast, HKDF SFrame E2EE).
    let mut room_opts = RoomOptions::default();
    room_opts.auto_subscribe = false;
    room_opts.adaptive_stream = false;
    room_opts.dynacast = true;
    room_opts.encryption = Some(E2eeOptions {
        encryption_type: EncryptionType::Gcm,
        key_provider: key_provider.clone(),
    });

    let (room, events) = match await_or_cancel(
        my_gen,
        Duration::from_secs(12),
        Room::connect(&livekit_url, &token, room_opts),
    )
    .await
    {
        Ok(Ok(pair)) => pair,
        Ok(Err(e)) => {
            drop(source_tx);
            abort_before_room(video_thread).await;
            return Err(format!("Native LiveKit bağlantısı kurulamadı: {e}"));
        }
        Err("cancelled") => {
            drop(source_tx);
            abort_before_room(video_thread).await;
            return Err("Ekran paylaşımı iptal edildi.".to_string());
        }
        Err(_) => {
            drop(source_tx);
            abort_before_room(video_thread).await;
            return Err("Native LiveKit bağlantısı zaman aşımına uğradı.".to_string());
        }
    };
    tracing::info!("[native-media] companion room connected gen={}", my_gen);
    room.e2ee_manager().set_enabled(true);
    let room = Arc::new(room);

    if SHARE_GEN.load(Ordering::Acquire) != my_gen {
        drop(source_tx);
        unpublish_tracks_and_close_room(room, Vec::new()).await;
        abort_before_room(video_thread).await;
        return Err("Ekran paylaşımı iptal edildi.".to_string());
    }

    // 4. Publish PreEncoded video track (`TrackSource::Screenshare`).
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
    let primary_track_sid = match await_or_cancel(
        my_gen,
        Duration::from_secs(10),
        room.local_participant()
            .publish_track(LocalTrack::Video(video_track), video_pub_opts),
    )
    .await
    {
        Ok(Ok(pub_res)) => {
            let sid = pub_res.sid();
            tracing::info!("[native-media] video track published gen={} sid={}", my_gen, sid);
            sid
        }
        Ok(Err(e)) => {
            drop(source_tx);
            unpublish_tracks_and_close_room(room, Vec::new()).await;
            abort_before_room(video_thread).await;
            return Err(format!("Ekran video track yayınlanamadı: {e}"));
        }
        Err("cancelled") => {
            drop(source_tx);
            unpublish_tracks_and_close_room(room, Vec::new()).await;
            abort_before_room(video_thread).await;
            return Err("Ekran paylaşımı iptal edildi.".to_string());
        }
        Err(_) => {
            drop(source_tx);
            unpublish_tracks_and_close_room(room, Vec::new()).await;
            abort_before_room(video_thread).await;
            return Err("Ekran video track yayını zaman aşımına uğradı.".to_string());
        }
    };
    apply_e2ee_key_index(&room, key_idx);

    if SHARE_GEN.load(Ordering::Acquire) != my_gen {
        drop(source_tx);
        unpublish_tracks_and_close_room(room, vec![primary_track_sid]).await;
        abort_before_room(video_thread).await;
        return Err("Ekran paylaşımı iptal edildi.".to_string());
    }

    // 5. Optional WASAPI Process Loopback audio track (`TrackSource::ScreenshareAudio`).
    let audio_handle = start_audio_capture_and_publish(
        &room,
        &req.source_kind,
        req.source_pid,
        &req.audio_mode,
        key_idx,
        Arc::clone(&session_stop_flag),
        my_gen,
    )
    .await;
    tracing::info!(
        "[native-media] audio stage done gen={} active={}",
        my_gen,
        audio_handle.is_some()
    );
    if let Some(ref ah) = audio_handle {
        if let Ok(mut g) = active_stop_hooks().lock() {
            g.audio_stop = Some(Arc::clone(&ah.stop_flag));
        }
    }
    let audio_backend_name = audio_handle.as_ref().map(|h| h.backend_name.clone());

    if SHARE_GEN.load(Ordering::Acquire) != my_gen {
        drop(source_tx);
        let mut sids = vec![primary_track_sid];
        if let Some(ref ah) = audio_handle {
            sids.push(ah.track_sid.clone());
        }
        unpublish_tracks_and_close_room(room, sids).await;
        if let Some(ah) = audio_handle {
            stop_audio_handle(None, ah).await;
        }
        abort_before_room(video_thread).await;
        return Err("Ekran paylaşımı iptal edildi.".to_string());
    }

    // 6. Release the video thread to pump encoded frames into the live track.
    if source_tx.send(video_source.clone()).is_err() {
        let mut sids = vec![primary_track_sid];
        if let Some(ref ah) = audio_handle {
            sids.push(ah.track_sid.clone());
        }
        unpublish_tracks_and_close_room(room, sids).await;
        if let Some(ah) = audio_handle {
            stop_audio_handle(None, ah).await;
        }
        abort_before_room(video_thread).await;
        return Err("Video yayın iş parçacığı beklenmedik şekilde kapandı.".to_string());
    }

    // 7. Spawn fail-safe room & owner watchdog (K6 + Rules 1 & 2).
    let watchdog_task = spawn_room_watchdog(
        my_gen,
        Arc::clone(&room),
        events,
        Arc::clone(&session_stop_flag),
        runtime_hooks.clone(),
    );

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
        paused_minimized: false,
        measured_fps: 0,
        measured_bitrate_kbps: 0,
    };

    NATIVE_SHARE_ACTIVE_FAST.store(true, Ordering::Release);
    let mut guard = manager().lock().await;
    *guard = Some(ActiveNativeShare {
        gen: my_gen,
        video_gen: video_gen_arc,
        reconfiguring: AtomicBool::new(false),
        runtime_hooks,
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
        primary_track_sid,
        primary_video_source: video_source,
        secondary_slot,
        secondary_track_sid: None,
        slot_closer,
        watchdog_task: Some(watchdog_task),
        video_thread: Some(video_thread),
        audio_handle,
    });

    Ok(status)
}

/// Live-update resolution, FPS, or audio toggle on the active native share.
/// Audio-only changes start/stop WASAPI without dropping video frames;
/// video changes cleanly rebuild WGC + MFT on the existing room & track with
/// `reconfiguring = true` (Y1), locked codec (Y2), and full teardown on error.
pub async fn update_native_share_settings(
    update: NativeShareSettingsUpdate,
) -> Result<NativeShareStatus, String> {
    let _lifecycle = lifecycle_lock().lock().await;
    let new_fps = update.fps.clamp(12, 60);

    let (
        my_gen,
        new_video_gen,
        video_gen_arc,
        existing_codec,
        runtime_hooks,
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
        session_stop_flag,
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
        if active.session_stop_flag.load(Ordering::Acquire) {
            return Ok(NativeShareStatus::default());
        }
        let v_changed = update.width != active.requested_width
            || update.height != active.requested_height
            || new_fps != active.fps;
        let a_changed = update.audio_enabled != active.audio_handle.is_some();
        let next_vgen = if v_changed {
            // Set reconfiguring BEFORE video_stop_flag so status poll stays `active: true` (Y1).
            active.reconfiguring.store(true, Ordering::Release);
            let vg = active.video_gen.fetch_add(1, Ordering::AcqRel) + 1;
            active.video_stop_flag.store(true, Ordering::Release);
            active.slot_closer.close();
            vg
        } else {
            active.video_gen.load(Ordering::Acquire)
        };
        let old_v = if v_changed {
            active.video_thread.take()
        } else {
            None
        };
        let old_a = if a_changed && !update.audio_enabled {
            if let Ok(mut hk) = active_stop_hooks().lock() {
                hk.audio_stop = None;
            }
            active.audio_handle.take()
        } else {
            None
        };
        (
            active.gen,
            next_vgen,
            Arc::clone(&active.video_gen),
            active.codec,
            active.runtime_hooks.clone(),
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
            Arc::clone(&active.session_stop_flag),
            active.e2ee_key_index.load(Ordering::Acquire),
            v_changed,
            a_changed,
            old_v,
            old_a,
        )
    };

    if audio_changed {
        if let Some(ah) = old_audio {
            stop_audio_handle(Some(&room), ah).await;
        } else if update.audio_enabled {
            let mode = if source_kind == "window" {
                "app"
            } else {
                "system"
            };
            let new_ah = start_audio_capture_and_publish(
                &room,
                &source_kind,
                source_pid,
                mode,
                key_idx,
                Arc::clone(&session_stop_flag),
                my_gen,
            )
            .await;
            if SHARE_GEN.load(Ordering::Acquire) != my_gen {
                if let Some(ah) = new_ah {
                    stop_audio_handle(Some(&room), ah).await;
                }
                return Ok(NativeShareStatus::default());
            }
            let mut guard = manager().lock().await;
            if let Some(ref mut active) = *guard {
                if active.gen == my_gen {
                    if let Some(ref ah) = new_ah {
                        if let Ok(mut hk) = active_stop_hooks().lock() {
                            hk.audio_stop = Some(Arc::clone(&ah.stop_flag));
                        }
                    }
                    active.audio_handle = new_ah;
                } else if let Some(ah) = new_ah {
                    stop_audio_handle(Some(&room), ah).await;
                }
            } else if let Some(ah) = new_ah {
                stop_audio_handle(Some(&room), ah).await;
            }
        }
    }

    // Release our local Arc<Room> clone before video reconfigure / fail_and_teardown
    // so stop_active_share_inner observes strong_count == 1 when closing the room.
    drop(room);

    if video_changed {
        if let Some(handle) = old_video {
            let _ = tokio::time::timeout(
                Duration::from_millis(2000),
                tokio::task::spawn_blocking(move || {
                    let _ = handle.join();
                }),
            )
            .await;
        }

        if SHARE_GEN.load(Ordering::Acquire) != my_gen {
            return Ok(NativeShareStatus::default());
        }

        let fail_and_teardown = |err_msg: String| async {
            let stale = {
                let mut guard = manager().lock().await;
                if guard.as_ref().map(|a| a.gen) == Some(my_gen) {
                    guard.take()
                } else {
                    None
                }
            };
            if let Some(s) = stale {
                if let Ok(mut hk) = active_stop_hooks().lock() {
                    *hk = ActiveStopHooks::default();
                }
                stop_active_share_inner(s).await;
            }
            if let Some(ref hooks) = runtime_hooks {
                hooks.emit(
                    "native-media:error",
                    serde_json::json!({ "message": err_msg }),
                );
            }
            Err(err_msg)
        };

        let (video_cap, first_frame, plan) = match open_capture_and_plan(
            &source_id,
            update.width,
            update.height,
            new_fps,
            content_mode,
            estimated_uplink_kbps,
        )
        .await
        {
            Ok(v) => v,
            Err(e) => return fail_and_teardown(e).await,
        };

        if SHARE_GEN.load(Ordering::Acquire) != my_gen {
            let mut vc = video_cap;
            vc.stop();
            return Ok(NativeShareStatus::default());
        }

        let actual_w = first_frame.width;
        let actual_h = first_frame.height;
        let new_slot_closer = video_cap.slot_close_handle();
        let new_v_stop = Arc::new(AtomicBool::new(false));
        let (init_tx, init_rx) =
            std::sync::mpsc::sync_channel::<Result<VideoThreadInitMeta, String>>(1);

        let upd_max_w = if update.width.is_none() && update.height.is_none() {
            None
        } else {
            update.width.map(|w| (w.max(2)) & !1)
        };
        let upd_max_h = if update.width.is_none() && update.height.is_none() {
            None
        } else {
            update.height.map(|h| (h.max(2)) & !1)
        };
        let new_thread = match spawn_video_publisher_thread(
            my_gen,
            new_video_gen,
            video_gen_arc,
            runtime_hooks.clone(),
            source_id.clone(),
            upd_max_w,
            upd_max_h,
            video_cap,
            EncoderConfig {
                // Lock codec to the already-published LiveKit track (Y2).
                codec_preference: Some(existing_codec),
                width: actual_w,
                height: actual_h,
                fps: plan.fps,
                bitrate_bps: plan.start_bitrate_bps,
                temporal_layers: plan.temporal_layers,
                e2ee_mode: true,
            },
            content_mode,
            first_frame,
            Arc::clone(&session_stop_flag),
            Arc::clone(&new_v_stop),
            manual_kf,
            Arc::clone(&telemetry),
            VideoSourceBinding::Direct(primary_video_source),
            secondary_slot,
            plan.min_bitrate_bps,
            plan.max_bitrate_bps,
            plan.fps,
            plan.start_bitrate_bps,
            plan.temporal_layers,
            init_tx,
        ) {
            Ok(h) => h,
            Err(e) => return fail_and_teardown(e).await,
        };

        let init_meta = match tokio::task::spawn_blocking(move || {
            init_rx.recv_timeout(Duration::from_secs(5))
        })
        .await
        {
            Ok(Ok(Ok(m))) => m,
            Ok(Ok(Err(e))) => {
                new_v_stop.store(true, Ordering::Release);
                new_slot_closer.close();
                let _ = tokio::time::timeout(
                    Duration::from_millis(1500),
                    tokio::task::spawn_blocking(move || {
                        let _ = new_thread.join();
                    }),
                )
                .await;
                return fail_and_teardown(e).await;
            }
            _ => {
                new_v_stop.store(true, Ordering::Release);
                new_slot_closer.close();
                let _ = tokio::time::timeout(
                    Duration::from_millis(1500),
                    tokio::task::spawn_blocking(move || {
                        let _ = new_thread.join();
                    }),
                )
                .await;
                return fail_and_teardown(
                    "Yayın ayarları güncellenirken kodlayıcı yeniden başlatılamadı.".to_string(),
                )
                .await;
            }
        };

        telemetry.width.store(actual_w as u64, Ordering::Relaxed);
        telemetry.height.store(actual_h as u64, Ordering::Relaxed);
        telemetry
            .bitrate_bps
            .store(plan.start_bitrate_bps as u64, Ordering::Relaxed);

        let mut guard = manager().lock().await;
        if let Some(ref mut active) = *guard {
            if active.gen == my_gen && SHARE_GEN.load(Ordering::Acquire) == my_gen {
                active.requested_width = update.width;
                active.requested_height = update.height;
                active.codec = init_meta.codec;
                active.encoder_name = init_meta.encoder_name;
                active.zero_copy_d3d11 = init_meta.zero_copy_d3d11;
                active.primary_strategy = plan.layer_strategy;
                active.primary_width = actual_w;
                active.primary_height = actual_h;
                active.min_bitrate_bps = plan.min_bitrate_bps;
                active.max_bitrate_bps = plan.max_bitrate_bps;
                active.fps = plan.fps;
                active.video_stop_flag = Arc::clone(&new_v_stop);
                active.slot_closer = Arc::clone(&new_slot_closer);
                active.video_thread = Some(new_thread);
                active.reconfiguring.store(false, Ordering::Release);
                if let Ok(mut hk) = active_stop_hooks().lock() {
                    hk.video_stop = Some(new_v_stop);
                    hk.slot = Some(new_slot_closer);
                }
            } else {
                new_v_stop.store(true, Ordering::Release);
                new_slot_closer.close();
            }
        } else {
            new_v_stop.store(true, Ordering::Release);
            new_slot_closer.close();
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

pub(crate) fn compute_share_active(
    session_stopped: bool,
    video_stopped: bool,
    reconfiguring: bool,
) -> bool {
    !session_stopped && (!video_stopped || reconfiguring)
}

pub async fn get_native_share_status() -> NativeShareStatus {
    let guard = manager().lock().await;
    if let Some(ref active) = *guard {
        let is_active = compute_share_active(
            active.session_stop_flag.load(Ordering::Acquire),
            active.video_stop_flag.load(Ordering::Acquire),
            active.reconfiguring.load(Ordering::Acquire),
        );
        return NativeShareStatus {
            active: is_active,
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
            paused_minimized: active.telemetry.paused_minimized.load(Ordering::Acquire),
            measured_fps: active.telemetry.measured_fps.load(Ordering::Relaxed) as u32,
            measured_bitrate_kbps: active.telemetry.measured_bitrate_kbps.load(Ordering::Relaxed) as u32,
        };
    }
    NativeShareStatus::default()
}

pub async fn stop_native_share() {
    let next_gen = SHARE_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    tracing::info!("[native-media] stop_native_share enter gen={}", next_gen);
    signal_active_stop_immediately();
    cancel_notify().notify_waiters();
    let _lifecycle = lifecycle_lock().lock().await;
    let active = {
        let mut guard = manager().lock().await;
        guard.take()
    };
    if let Ok(mut g) = active_stop_hooks().lock() {
        *g = ActiveStopHooks::default();
    }
    if let Some(s) = active {
        stop_active_share_inner(s).await;
    }
    tracing::info!("[native-media] stop_native_share complete gen={}", next_gen);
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
        if let Ok(mut g) = active_stop_hooks().lock() {
            *g = ActiveStopHooks::default();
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

    #[tokio::test]
    async fn k5_pre_reserved_generation_cancelled_before_start_rejects_immediately() {
        let reserved = reserve_share_generation();
        assert!(is_share_generation_current(reserved));

        // Simulate stop/leave arriving while token HTTP was in flight.
        stop_native_share().await;
        assert!(!is_share_generation_current(reserved));

        let res = start_native_share_with_hooks(
            "wss://invalid.example".to_string(),
            "fake-token".to_string(),
            STANDARD.encode([7u8; 32]),
            0,
            NativeShareRequest {
                channel_id: "ch-cancel".to_string(),
                source_id: "monitor:0x1".to_string(),
                source_kind: "monitor".to_string(),
                source_pid: None,
                width: None,
                height: None,
                fps: 60,
                content_mode: "motion".to_string(),
                codec_pref: Some("auto".to_string()),
                audio_mode: "none".to_string(),
                estimated_uplink_kbps: None,
                e2ee_key_index: Some(0),
            },
            None,
            reserved,
        )
        .await;
        assert!(res.is_err(), "cancelled pre-reserved start_native_share must reject");
    }

    #[test]
    fn k3_signal_active_stop_immediately_sets_all_flags_and_wakes_slot() {
        let s_flag = Arc::new(AtomicBool::new(false));
        let v_flag = Arc::new(AtomicBool::new(false));
        let a_flag = Arc::new(AtomicBool::new(false));
        let slot: Arc<LatestFrameSlot<CapturedNv12Frame>> = Arc::new(LatestFrameSlot::new());

        NATIVE_SHARE_ACTIVE_FAST.store(true, Ordering::Release);
        {
            let mut hk = active_stop_hooks().lock().expect("hooks lock");
            hk.session_stop = Some(Arc::clone(&s_flag));
            hk.video_stop = Some(Arc::clone(&v_flag));
            hk.audio_stop = Some(Arc::clone(&a_flag));
            hk.slot = Some(Arc::clone(&slot));
        }

        let slot_waiter = Arc::clone(&slot);
        let waiter = std::thread::spawn(move || slot_waiter.recv_timeout(Duration::from_secs(2)));
        std::thread::sleep(Duration::from_millis(20));

        signal_active_stop_immediately();

        assert!(s_flag.load(Ordering::Acquire));
        assert!(v_flag.load(Ordering::Acquire));
        assert!(a_flag.load(Ordering::Acquire));
        assert!(slot.is_closed());
        assert!(!is_native_share_active_fast());
        assert!(matches!(waiter.join().expect("waiter"), FrameRecv::Closed));

        if let Ok(mut hk) = active_stop_hooks().lock() {
            *hk = ActiveStopHooks::default();
        }
    }

    #[tokio::test]
    async fn k2_native_audio_source_fast_path_zero_queue_does_not_block() {
        let src = NativeAudioSource::new(
            AudioSourceOptions {
                echo_cancellation: false,
                noise_suppression: false,
                auto_gain_control: false,
            },
            AUDIO_SAMPLE_RATE,
            AUDIO_CHANNELS as u32,
            0,
        );
        let silence = vec![0i16; AUDIO_FRAME_SAMPLES_PER_CH * (AUDIO_CHANNELS as usize)];
        let af = AudioFrame {
            data: Cow::Borrowed(&silence),
            sample_rate: AUDIO_SAMPLE_RATE,
            num_channels: AUDIO_CHANNELS as u32,
            samples_per_channel: AUDIO_FRAME_SAMPLES_PER_CH as u32,
        };
        let res = tokio::time::timeout(Duration::from_millis(200), src.capture_frame(&af)).await;
        assert!(
            matches!(res, Ok(Ok(()))),
            "queue_size_ms=0 fast path must succeed synchronously without blocking, got {res:?}"
        );
        src.clear_buffer();
    }

    #[test]
    fn share_start_guard_tracks_busy_state_and_clears_on_drop() {
        NATIVE_SHARE_ACTIVE_FAST.store(false, Ordering::Release);
        assert!(!is_native_share_busy_fast());
        {
            let _g = begin_share_start_guard();
            assert!(is_native_share_busy_fast());
        }
        assert!(!is_native_share_busy_fast());
    }

    #[tokio::test]
    async fn stop_native_share_preempts_stalled_start_holding_lifecycle_lock() {
        let my_gen = reserve_share_generation();
        let start_entered = Arc::new(tokio::sync::Notify::new());
        let entered_clone = Arc::clone(&start_entered);

        let start_task = tokio::spawn(async move {
            let _lifecycle = lifecycle_lock().lock().await;
            entered_clone.notify_one();
            await_or_cancel(my_gen, Duration::from_secs(30), std::future::pending::<()>()).await
        });

        start_entered.notified().await;
        let stop_res = tokio::time::timeout(Duration::from_millis(500), stop_native_share()).await;
        assert!(
            stop_res.is_ok(),
            "stop_native_share must preempt a stalled await_or_cancel holding LIFECYCLE_LOCK"
        );
        let start_res = tokio::time::timeout(Duration::from_millis(500), start_task)
            .await
            .expect("start_task should exit promptly")
            .expect("start_task join ok");
        assert_eq!(start_res, Err("cancelled"));
    }

    #[test]
    fn y1_compute_share_active_keeps_true_while_reconfiguring() {
        assert!(compute_share_active(false, false, false));
        assert!(!compute_share_active(false, true, false));
        assert!(compute_share_active(false, true, true));
        assert!(!compute_share_active(true, false, true));
        assert!(!compute_share_active(true, true, true));
    }

    #[test]
    fn native_share_status_serializes_measured_fps_and_bitrate() {
        let s = NativeShareStatus {
            active: true,
            measured_fps: 59,
            measured_bitrate_kbps: 6_420,
            ..Default::default()
        };
        let v = serde_json::to_value(&s).expect("serialize NativeShareStatus");
        assert_eq!(v["measuredFps"], 59);
        assert_eq!(v["measuredBitrateKbps"], 6_420);
    }

    #[test]
    fn watchdog_respects_owner_seen_rule1_and_voice_inactive_grace() {
        let t0 = Instant::now();
        // Rule 1: when canSubscribe=false never showed owner, NEVER fire owner_disconnected.
        let mut wd_unseen = OwnerWatchdogState::new(false);
        wd_unseen.on_owner_disconnected(t0);
        assert_eq!(wd_unseen.evaluate(t0 + Duration::from_secs(10), false, true), None);

        // When owner WAS seen, disconnecting starts 2.5s grace and cancels if owner returns.
        let mut wd_seen = OwnerWatchdogState::new(true);
        wd_seen.on_owner_disconnected(t0);
        assert_eq!(wd_seen.evaluate(t0 + Duration::from_millis(1000), false, true), None);
        // Owner reconnects within grace window.
        assert_eq!(wd_seen.evaluate(t0 + Duration::from_millis(1500), true, true), None);
        // Owner disconnects again and stays gone >= 2.5s.
        wd_seen.on_owner_disconnected(t0 + Duration::from_secs(2));
        assert_eq!(wd_seen.evaluate(t0 + Duration::from_secs(5), false, true), Some("owner_disconnected"));

        // Voice session turning inactive triggers after 2s grace.
        let mut wd_voice = OwnerWatchdogState::new(false);
        assert_eq!(wd_voice.evaluate(t0, false, false), None);
        assert_eq!(wd_voice.evaluate(t0 + Duration::from_millis(2100), false, false), Some("voice_ended"));
    }

    #[tokio::test]
    async fn stop_teardown_unpublishes_all_tracks_before_room_close_and_drops_room() {
        let events = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let fake_room = Arc::new(());
        assert_eq!(Arc::strong_count(&fake_room), 1);

        let ev_unpub = Arc::clone(&events);
        let ev_close = Arc::clone(&events);
        let ev_join = Arc::clone(&events);
        let room_for_close = Arc::clone(&fake_room);

        run_ordered_share_teardown(
            vec![
                "TR_video_primary".to_string(),
                "TR_video_low".to_string(),
                "TR_audio".to_string(),
            ],
            move |sid| {
                let ev = Arc::clone(&ev_unpub);
                async move {
                    ev.lock().unwrap().push(format!("unpublish:{sid}"));
                    Ok(())
                }
            },
            move || async move {
                ev_close.lock().unwrap().push("room.close".to_string());
                drop(room_for_close);
                Ok(())
            },
            move || async move {
                ev_join.lock().unwrap().push("join_workers".to_string());
            },
        )
        .await;

        assert_eq!(
            Arc::strong_count(&fake_room),
            1,
            "all cloned room handles must be dropped after teardown"
        );
        let log = events.lock().unwrap().clone();
        assert_eq!(log.len(), 5);
        assert!(log[0..3].iter().all(|e| e.starts_with("unpublish:")));
        assert!(log.contains(&"unpublish:TR_video_primary".to_string()));
        assert!(log.contains(&"unpublish:TR_video_low".to_string()));
        assert!(log.contains(&"unpublish:TR_audio".to_string()));
        assert_eq!(log[3], "room.close");
        assert_eq!(log[4], "join_workers");
    }

    #[tokio::test]
    async fn stop_teardown_still_closes_room_when_unpublish_errors() {
        let closed = Arc::new(AtomicBool::new(false));
        let closed_clone = Arc::clone(&closed);
        run_ordered_share_teardown(
            vec!["TR_broken".to_string()],
            |_sid| async { Err("sfu rejected unpublish".to_string()) },
            move || async move {
                closed_clone.store(true, Ordering::Release);
                Ok(())
            },
            || async {},
        )
        .await;
        assert!(closed.load(Ordering::Acquire), "room.close() must still execute after unpublish error");
    }
}
