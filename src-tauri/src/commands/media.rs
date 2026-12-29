//! Media IPC commands — LiveKit voice/video coordination
//!
//! SECURITY: LiveKit tokens are short-lived (2h), room-scoped, and minted
//! exclusively server-side by the Supabase `livekit-token` Edge Function after
//! verifying the caller's Supabase JWT and channel/space membership.
//! The desktop client NEVER embeds or handles any LiveKit signing secret and
//! NEVER logs tokens. E2EE call keys are derived locally from MLS export
//! secrets and never leave the client.

use tauri::{Manager, State};
use serde::{Deserialize, Serialize};
use tracing::info;
use uuid::Uuid;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;

use crate::state::AppState;
use crate::error::{VeilError, VeilResult};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveKitTokenResponse {
    pub token: String,
    pub url: String,
    pub room_name: String,
    pub is_e2ee: bool,
    /// E2EE scope description shown to user
    pub e2ee_scope: String,
    /// MLS export secret'inden türetilmiş oda anahtarı (yalnızca IPC, sunucu görmez).
    pub e2ee_key: Option<String>,
    /// Current MLS epoch of `e2ee_key` (`0` for 1:1 DM calls or non-E2EE rooms).
    pub mls_epoch: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)] // camera/screen hints consumed by the JS LiveKit client
pub struct JoinVoiceInput {
    pub channel_id: String,
    pub with_camera: bool,
    pub with_screen: bool,
    #[serde(default)]
    pub is_direct_call: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetLivekitTokenInput {
    pub channel_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetAudioDeviceInput {
    pub device_id: Option<String>,
    pub device_type: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetVideoDeviceInput {
    pub device_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EdgeLiveKitTokenResponse {
    token: String,
    url: String,
    room_name: String,
}

fn validate_channel_id(channel_id: &str) -> VeilResult<Uuid> {
    Uuid::parse_str(channel_id)
        .map_err(|_| VeilError::InvalidInput("Invalid channel ID".into()))
}

fn should_broadcast_voice_presence(is_direct_call: bool, is_dm_1to1: bool) -> bool {
    !is_direct_call && !is_dm_1to1
}

fn is_valid_call_signal_kind(kind: &str) -> bool {
    matches!(
        kind,
        "call_invite" | "call_accept" | "call_decline" | "call_end"
    )
}

/// Request a short-lived, room-scoped LiveKit token from the server-side
/// `livekit-token` Supabase Edge Function using the caller's Bearer JWT.
/// Ensures an active Supabase session before calling and performs a one-shot
/// refresh retry on `401 Unauthenticated` (cold auto-unlock / 1h JWT expiry).
/// Zero local secret-based token signing fallback exists in the client binary.
async fn fetch_livekit_token_from_edge(
    state: &AppState,
    channel_id: &str,
    accent_color: Option<String>,
) -> VeilResult<EdgeLiveKitTokenResponse> {
    let _ = validate_channel_id(channel_id)?;

    let payload = serde_json::json!({
        "channel_id": channel_id,
        "accentColor": accent_color.unwrap_or_else(|| "var(--veil-brand)".into()),
        "themeColor": "var(--veil-brand)",
    });

    super::auth::ensure_supabase_session(state).await;

    let first = {
        let api = state.network.read().await.api_snapshot();
        api.invoke_function::<EdgeLiveKitTokenResponse>("livekit-token", &payload)
            .await
    };

    let result = match first {
        Err(VeilError::Unauthenticated) => {
            if super::auth::force_refresh_supabase_session(state).await {
                let api = state.network.read().await.api_snapshot();
                api.invoke_function::<EdgeLiveKitTokenResponse>("livekit-token", &payload)
                    .await
            } else {
                Err(VeilError::Unauthenticated)
            }
        }
        other => other,
    };

    let edge_resp = result.map_err(|e| {
        tracing::error!("livekit-token edge function call failed: {:?}", e);
        match e {
            VeilError::Unauthenticated
            | VeilError::PermissionDenied
            | VeilError::NotConfigured(_)
            | VeilError::InvalidInput(_) => e,
            _ => VeilError::VoiceConnectionError,
        }
    })?;

    if edge_resp.token.is_empty() || edge_resp.url.is_empty() || edge_resp.room_name.is_empty() {
        tracing::error!("livekit-token edge function returned incomplete response");
        return Err(VeilError::VoiceConnectionError);
    }

    Ok(edge_resp)
}

/// Request a publish-only `screen:<userId>` companion LiveKit token and the
/// channel's fail-closed E2EE media key + MLS epoch for the native publisher.
pub(crate) async fn fetch_screen_publisher_token_and_key(
    state: &AppState,
    channel_id: &str,
) -> Result<(String, String, String, u64), String> {
    let _ = validate_channel_id(channel_id).map_err(|e| format!("Invalid channel ID: {e:?}"))?;
    let payload = serde_json::json!({
        "channel_id": channel_id,
        "purpose": "screen_publisher",
    });

    super::auth::ensure_supabase_session(state).await;
    let first = {
        let api = state.network.read().await.api_snapshot();
        api.invoke_function::<EdgeLiveKitTokenResponse>("livekit-token", &payload)
            .await
    };
    let token_resp = match first {
        Err(VeilError::Unauthenticated) => {
            if super::auth::force_refresh_supabase_session(state).await {
                let api = state.network.read().await.api_snapshot();
                api.invoke_function::<EdgeLiveKitTokenResponse>("livekit-token", &payload)
                    .await
            } else {
                Err(VeilError::Unauthenticated)
            }
        }
        other => other,
    }
    .map_err(|e| format!("screen_publisher token request failed: {e:?}"))?;

    if token_resp.token.is_empty() || token_resp.url.is_empty() {
        return Err("screen_publisher token response incomplete".to_string());
    }

    let Ok(Some((e2ee_key, mls_epoch))) = super::mls::mls_call_key_with_epoch(channel_id, state).await
    else {
        return Err(
            "Şifreli ekran paylaşımı anahtarı (E2EE) alınamadı — şifresiz yayın reddedildi."
                .to_string(),
        );
    };

    Ok((token_resp.url, token_resp.token, e2ee_key, mls_epoch))
}

async fn ensure_voice_channel_access(
    state: &State<'_, AppState>,
    channel_id: &str,
    user_id: &Uuid,
) -> VeilResult<()> {
    let channel_uuid = validate_channel_id(channel_id)?;
    let db_key = state.get_db_key().await;
    let db = state.db.read().await;
    let Some(channel) = db.get_channel(&channel_uuid, db_key.as_ref())? else {
        return Ok(());
    };
    let Some(space_id) = channel.space_id else {
        return Ok(());
    };
    // Yerel rol/üye önbelleği henüz doldurulmadıysa sunucu Edge Function kontrolüne bırak.
    let roles = db.list_roles(&space_id)?;
    let members = db.list_space_members(&space_id)?;
    if roles.is_empty() || !members.iter().any(|m| m.user_id == *user_id) {
        return Ok(());
    }
    let perms = super::spaces::effective_channel_permissions(
        &db,
        &space_id,
        Some(&channel_uuid),
        user_id,
        db_key.as_ref(),
    )?;
    if !perms.has("view_channel") || !perms.has("connect_voice") {
        return Err(VeilError::PermissionDenied);
    }
    Ok(())
}

/// Join a voice channel — token minted server-side via the `livekit-token` Edge Function.
/// E2EE kanallarında oda anahtarı MLS export secret'inden türetilir ve yalnızca
/// IPC üzerinden istemciye verilir (sunucu anahtarı asla görmez).
#[tauri::command]
pub async fn join_voice_channel(
    input: JoinVoiceInput,
    state: State<'_, AppState>,
) -> Result<LiveKitTokenResponse, VeilError> {
    let identity = state.get_or_restore_identity().await.ok_or_else(|| {
        tracing::error!("join_voice_channel: user not authenticated");
        VeilError::Unauthenticated
    })?;

    ensure_voice_channel_access(&state, &input.channel_id, &identity.id).await?;

    info!("Joining voice channel '{}' for user: {} ({})", input.channel_id, identity.username, identity.id);

    let accent_color = state.settings.read().await.accent_color.clone();
    // Kanala ait MLS/DM E2EE oturumu varsa (veya DM kanalıysa) token ile paralel olarak oda anahtarı türet.
    let (e2ee, is_dm_like, is_dm_1to1): (i64, bool, bool) = {
        let db = state.db.read().await;
        db.query_row(
            "SELECT is_e2ee, CASE WHEN space_id IS NULL OR channel_type IN ('dm','group_dm') THEN 1 ELSE 0 END, CASE WHEN channel_type = 'dm' THEN 1 ELSE 0 END FROM channels WHERE id = ?1",
            rusqlite::params![input.channel_id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? != 0, r.get::<_, i64>(2)? != 0)),
        )
        .unwrap_or((1, true, input.is_direct_call))
    };
    let needs_e2ee_key = e2ee != 0 || is_dm_like;
    let app_state = state.inner();
    let (edge_res, key_res) = tokio::join!(
        fetch_livekit_token_from_edge(app_state, &input.channel_id, accent_color),
        async {
            if needs_e2ee_key {
                super::mls::mls_call_key_with_epoch(&input.channel_id, app_state).await
            } else {
                Ok(None)
            }
        }
    );
    let edge = edge_res?;

    let mut is_e2ee = false;
    let mut e2ee_scope = "transport-encrypted".to_string();
    let mut e2ee_key = None;
    let mut mls_epoch = 0u64;
    if needs_e2ee_key {
        match key_res {
            Ok(Some((key, epoch))) => {
                is_e2ee = true;
                e2ee_scope = if is_dm_like {
                    "X25519 + HKDF DM media E2EE".to_string()
                } else {
                    "MLS media E2EE (odadaki herkes için uçtan uca)".to_string()
                };
                e2ee_key = Some(key);
                mls_epoch = epoch;
            }
            Ok(None) => {}
            Err(VeilError::InvalidInput(msg)) if !is_dm_like && e2ee != 0 => {
                return Err(VeilError::InvalidInput(msg));
            }
            Err(err) => {
                tracing::warn!("Voice E2EE key derivation failed without handshake block: {:?}", err);
            }
        }
    }

    state.voice_session_active.store(true, std::sync::atomic::Ordering::Release);
    if let Some(window) = tauri::Manager::get_webview_window(&state.app, "main") {
        crate::set_webview_memory_level(&window, false);
    }

    // Ephemeral signal over realtime so non-connected users in the space can see who is in the voice channel.
    // Never broadcast global voice_presence for 1:1 DM calls.
    if should_broadcast_voice_presence(input.is_direct_call, is_dm_1to1) {
        let realtime = state.network.read().await.realtime.clone();
        realtime.broadcast(serde_json::json!({
            "type": "voice_presence",
            "action": "join",
            "channel_id": input.channel_id,
            "user_id": identity.id.to_string(),
            "username": identity.username,
            "display_name": identity.display_name,
            "avatar_hash": identity.avatar_hash,
        }));
    }

    Ok(LiveKitTokenResponse {
        token: edge.token,
        url: edge.url,
        room_name: edge.room_name,
        is_e2ee,
        e2ee_scope,
        e2ee_key,
        mls_epoch,
    })
}

/// Broadcast `voice_presence: leave` directly from Rust (used both by the
/// Tauri IPC command and by tray/app shutdown paths where WebView2 may already
/// be suspended or closing).
/// True only when the hidden window may safely enter WebView2 LOW memory mode.
pub(crate) fn should_enter_tray_low_memory(
    voice_active: bool,
    watch_together_active: bool,
    window_visible: bool,
) -> bool {
    !voice_active && !watch_together_active && !window_visible
}

pub(crate) async fn broadcast_voice_leave(state: &AppState) {
    state.voice_session_active.store(false, std::sync::atomic::Ordering::Release);
    if let Some(window) = tauri::Manager::get_webview_window(&state.app, "main") {
        let wt_active = state.watch_together_active.load(std::sync::atomic::Ordering::Acquire);
        let visible = window.is_visible().unwrap_or(true);
        if should_enter_tray_low_memory(false, wt_active, visible) {
            crate::set_webview_memory_level(&window, true);
        }
    }
    if let Some(identity) = state.get_or_restore_identity().await {
        let realtime = state.network.read().await.realtime.clone();
        realtime.broadcast(serde_json::json!({
            "type": "voice_presence",
            "action": "leave",
            "user_id": identity.id.to_string(),
        }));
    }
}

/// Update whether a voice/direct-call session is active so tray hide only
/// enters WebView2 low-memory mode when both voice and Watch Together are idle.
#[tauri::command]
pub async fn set_voice_session_active(
    active: bool,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    state.voice_session_active.store(active, std::sync::atomic::Ordering::Release);
    if !active {
        tauri::async_runtime::spawn(async {
            crate::native_media::publisher::stop_native_share().await;
        });
    }
    if let Some(window) = tauri::Manager::get_webview_window(&state.app, "main") {
        let wt_active = state.watch_together_active.load(std::sync::atomic::Ordering::Acquire);
        let visible = window.is_visible().unwrap_or(true);
        if active || wt_active {
            crate::set_webview_memory_level(&window, false);
        } else if should_enter_tray_low_memory(false, false, visible) {
            crate::set_webview_memory_level(&window, true);
        }
    }
    Ok(())
}

/// Update whether Watch Together is active so tray hide never throttles an
/// active synchronized video session.
#[tauri::command]
pub async fn set_watch_together_active(
    active: bool,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    state.watch_together_active.store(active, std::sync::atomic::Ordering::Release);
    if let Some(window) = tauri::Manager::get_webview_window(&state.app, "main") {
        let voice_active = state.voice_session_active.load(std::sync::atomic::Ordering::Acquire);
        let visible = window.is_visible().unwrap_or(true);
        if active || voice_active {
            crate::set_webview_memory_level(&window, false);
        } else if should_enter_tray_low_memory(false, false, visible) {
            crate::set_webview_memory_level(&window, true);
        }
    }
    Ok(())
}

/// Leave the current voice channel
#[tauri::command]
pub async fn leave_voice_channel(state: State<'_, AppState>) -> Result<(), VeilError> {
    info!("Leaving voice channel");
    crate::native_media::publisher::stop_native_share().await;
    broadcast_voice_leave(&state).await;
    Ok(())
}

/// Get a LiveKit token (used by the JS LiveKit client) — minted server-side via Edge Function.
#[tauri::command]
pub async fn get_livekit_token(
    input: GetLivekitTokenInput,
    state: State<'_, AppState>,
) -> Result<LiveKitTokenResponse, VeilError> {
    let identity = state.get_or_restore_identity().await.ok_or(VeilError::Unauthenticated)?;

    ensure_voice_channel_access(&state, &input.channel_id, &identity.id).await?;

    let accent_color = state.settings.read().await.accent_color.clone();
    let (e2ee, is_dm_1to1): (i64, bool) = {
        let db = state.db.read().await;
        db.query_row(
            "SELECT is_e2ee, CASE WHEN channel_type = 'dm' THEN 1 ELSE 0 END FROM channels WHERE id = ?1",
            rusqlite::params![input.channel_id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? != 0)),
        )
        .unwrap_or((0, false))
    };
    let app_state = state.inner();
    let (edge_res, key_res) = tokio::join!(
        fetch_livekit_token_from_edge(app_state, &input.channel_id, accent_color),
        async {
            if e2ee != 0 {
                super::mls::mls_call_key_with_epoch(&input.channel_id, app_state).await
            } else {
                Ok(None)
            }
        }
    );
    let edge = edge_res?;

    let mut is_e2ee = false;
    let mut e2ee_key = None;
    let mut mls_epoch = 0u64;
    if let Ok(Some((key, epoch))) = key_res {
        is_e2ee = true;
        e2ee_key = Some(key);
        mls_epoch = epoch;
    }

    // Ephemeral signal over realtime so non-connected users in the space can see who is in the voice channel
    if should_broadcast_voice_presence(false, is_dm_1to1) {
        let realtime = state.network.read().await.realtime.clone();
        realtime.broadcast(serde_json::json!({
            "type": "voice_presence",
            "action": "join",
            "channel_id": input.channel_id,
            "user_id": identity.id.to_string(),
            "username": identity.username,
            "display_name": identity.display_name,
            "avatar_hash": identity.avatar_hash,
        }));
    }

    Ok(LiveKitTokenResponse {
        token: edge.token,
        url: edge.url,
        room_name: edge.room_name,
        is_e2ee,
        e2ee_scope: if is_e2ee { "MLS media E2EE".into() } else { "transport-encrypted".into() },
        e2ee_key,
        mls_epoch,
    })
}

/// Set audio input/output device
#[tauri::command]
pub async fn set_audio_device(
    input: SetAudioDeviceInput,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let data_dir = state.app.path().app_data_dir()
        .map_err(|_| VeilError::FileError(std::io::Error::new(std::io::ErrorKind::NotFound, "app data dir")))?;
    let mut settings = state.settings.write().await;
    let SetAudioDeviceInput { device_id, device_type } = input;
    match device_type.as_str() {
        "input" => settings.input_device_id = device_id,
        "output" => settings.output_device_id = device_id,
        _ => return Err(VeilError::InvalidInput("device_type must be 'input' or 'output'".into())),
    }
    settings.save(&data_dir)?;
    Ok(())
}

/// Set video device
#[tauri::command]
pub async fn set_video_device(
    input: SetVideoDeviceInput,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let data_dir = state.app.path().app_data_dir()
        .map_err(|_| VeilError::FileError(std::io::Error::new(std::io::ErrorKind::NotFound, "app data dir")))?;
    let mut settings = state.settings.write().await;
    settings.video_device_id = input.device_id;
    settings.save(&data_dir)?;
    Ok(())
}

/// Broadcast voice state (mute, deafen, camera, screenshare, speaking) to all users in space
#[derive(Debug, Deserialize)]
pub struct BroadcastVoiceStateInput {
    pub channel_id: String,
    pub is_muted: bool,
    pub is_deafened: bool,
    pub is_camera_on: bool,
    pub is_screen_sharing: bool,
    pub is_speaking: bool,
}

#[tauri::command]
pub async fn broadcast_voice_state(
    input: BroadcastVoiceStateInput,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    if !input.channel_id.is_empty() {
        let is_dm_1to1: bool = {
            let db = state.db.read().await;
            db.query_row(
                "SELECT CASE WHEN channel_type = 'dm' THEN 1 ELSE 0 END FROM channels WHERE id = ?1",
                rusqlite::params![input.channel_id],
                |r| Ok(r.get::<_, i64>(0)? != 0),
            )
            .unwrap_or(false)
        };
        if is_dm_1to1 {
            return Ok(());
        }
    }
    if let Some(identity) = state.get_or_restore_identity().await {
        let realtime = state.network.read().await.realtime.clone();
        realtime.broadcast(serde_json::json!({
            "type": "voice_presence",
            "action": "state",
            "channel_id": input.channel_id,
            "user_id": identity.id.to_string(),
            "username": identity.username,
            "display_name": identity.display_name,
            "avatar_hash": identity.avatar_hash,
            "is_muted": input.is_muted,
            "is_deafened": input.is_deafened,
            "is_camera_on": input.is_camera_on,
            "is_screen_sharing": input.is_screen_sharing,
            "is_speaking": input.is_speaking,
        }));
    }
    Ok(())
}

/// 1:1 çağrı sinyali (`call_invite` / `call_accept` / `call_decline` / `call_end`).
/// Ephemeral: realtime broadcast kanalından gider, veritabanına yazılmaz.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallSignalInput {
    pub kind: String,
    pub channel_id: String,
    pub peer_id: String,
    pub video: bool,
    #[serde(default)]
    pub call_id: Option<String>,
}

#[tauri::command]
pub async fn broadcast_call_signal(
    input: CallSignalInput,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    if !is_valid_call_signal_kind(&input.kind) {
        return Err(VeilError::InvalidInput("invalid call signal kind".into()));
    }
    let kind = input.kind.as_str();
    let Some(identity) = state.get_or_restore_identity().await else {
        return Ok(());
    };
    let realtime = state.network.read().await.realtime.clone();
    let mut payload = serde_json::json!({
        "type": kind,
        "channelId": input.channel_id,
        "targetId": input.peer_id,
        "fromUserId": identity.id.to_string(),
        "fromUsername": identity.username,
        "fromDisplayName": identity.display_name,
        "fromAvatarHash": identity.avatar_hash,
        "video": input.video,
        "sentAt": chrono::Utc::now().timestamp_millis(),
    });
    if let Some(ref call_id) = input.call_id {
        if !call_id.is_empty() {
            payload["callId"] = serde_json::Value::String(call_id.clone());
        }
    }
    realtime.broadcast(payload);
    Ok(())
}

const MAX_LOCAL_IMAGE_PREVIEW_BYTES: u64 = 15 * 1024 * 1024;

fn sniff_local_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

fn read_image_as_base64_inner(
    path: &str,
    data_dir: Option<&std::path::Path>,
) -> Result<String, VeilError> {
    let safe_path = super::files::validate_readable_user_file(path, data_dir)?;
    let _ext = safe_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .filter(|e| matches!(e.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif"))
        .ok_or_else(|| VeilError::InvalidInput("Geçersiz görüntü dosyası.".into()))?;
    let meta = std::fs::metadata(&safe_path).map_err(VeilError::FileError)?;
    if meta.len() == 0 || meta.len() > MAX_LOCAL_IMAGE_PREVIEW_BYTES {
        return Err(VeilError::FileTooLarge);
    }
    let bytes = std::fs::read(&safe_path).map_err(VeilError::FileError)?;
    let mime = sniff_local_image_mime(&bytes)
        .ok_or_else(|| VeilError::InvalidInput("Desteklenmeyen görüntü formatı.".into()))?;
    Ok(format!("data:image/{mime};base64,{}", B64.encode(&bytes)))
}

/// Read a local image file and return it as a base64 data URL for inline preview.
#[tauri::command]
pub async fn read_image_as_base64(
    path: String,
    state: State<'_, AppState>,
) -> Result<String, VeilError> {
    let _identity = state
        .get_or_restore_identity()
        .await
        .ok_or(VeilError::Unauthenticated)?;
    let data_dir = state.app.path().app_data_dir().ok();
    read_image_as_base64_inner(&path, data_dir.as_deref())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveVoiceMemberInput {
    pub space_id: String,
    pub target_user_id: String,
    pub from_channel_id: String,
    pub target_channel_id: String,
    pub target_channel_name: Option<String>,
}

/// Bir yönetici veya yetkili üye başka bir kullanıcıyı bir ses kanalından
/// diğerine sürükle-bırak ile taşıdığında hedef istemciye realtime sinyali yayınlar.
#[tauri::command]
pub async fn move_voice_member(
    input: MoveVoiceMemberInput,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let identity = state
        .get_or_restore_identity()
        .await
        .ok_or(VeilError::Unauthenticated)?;

    let space_uuid = Uuid::parse_str(&input.space_id)
        .map_err(|_| VeilError::InvalidInput("Geçersiz sunucu kimliği.".into()))?;
    let target_user_uuid = Uuid::parse_str(&input.target_user_id)
        .map_err(|_| VeilError::InvalidInput("Geçersiz kullanıcı kimliği.".into()))?;
    let from_channel_uuid = Uuid::parse_str(&input.from_channel_id)
        .map_err(|_| VeilError::InvalidInput("Geçersiz kaynak kanal kimliği.".into()))?;
    let target_channel_uuid = Uuid::parse_str(&input.target_channel_id)
        .map_err(|_| VeilError::InvalidInput("Geçersiz hedef kanal kimliği.".into()))?;

    if from_channel_uuid == target_channel_uuid {
        return Err(VeilError::InvalidInput("Üye zaten bu ses kanalında.".into()));
    }

    let target_name = {
        let db = state.db.read().await;
        let can_move = if target_user_uuid == identity.id {
            super::spaces::can_moderate(&db, &space_uuid, &identity.id, "move_members")?
                || super::spaces::can_moderate(&db, &space_uuid, &identity.id, "manage_channels")?
        } else {
            super::spaces::can_moderate_target(&db, &space_uuid, &identity.id, &target_user_uuid, "move_members")?
                || super::spaces::can_moderate_target(&db, &space_uuid, &identity.id, &target_user_uuid, "manage_channels")?
        };
        if !can_move {
            return Err(VeilError::PermissionDenied);
        }

        let db_key = state.get_db_key().await;
        let target_ch = db
            .get_channel(&target_channel_uuid, db_key.as_ref())?
            .ok_or_else(|| VeilError::InvalidInput("Hedef ses kanalı bulunamadı.".into()))?;
        if target_ch.space_id != Some(space_uuid)
            || !matches!(target_ch.channel_type, crate::models::channel::ChannelType::Voice)
        {
            return Err(VeilError::InvalidInput("Hedef kanal geçerli bir ses kanalı değil.".into()));
        }
        input
            .target_channel_name
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(target_ch.name)
    };

    let mover_name = if identity.display_name.trim().is_empty() {
        identity.username.clone()
    } else {
        identity.display_name.clone()
    };

    let realtime = state.network.read().await.realtime.clone();
    realtime.broadcast(serde_json::json!({
        "type": "voice:move_member",
        "spaceId": space_uuid.to_string(),
        "targetUserId": target_user_uuid.to_string(),
        "fromChannelId": from_channel_uuid.to_string(),
        "targetChannelId": target_channel_uuid.to_string(),
        "targetChannelName": target_name,
        "movedById": identity.id.to_string(),
        "movedByName": mover_name,
        "sentAt": chrono::Utc::now().timestamp_millis(),
    }));

    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModerateVoiceMemberInput {
    pub space_id: String,
    pub target_user_id: String,
    pub action: String,
}

/// Ses kanalındaki hedef üyeye yetki ve rol hiyerarşisine uygun şekilde
/// sunucu susturma (`server_mute`/`server_unmute`), sağırlaştırma (`server_deafen`/`server_undeafen`)
/// veya bağlantıyı kesme (`disconnect`) uygular.
#[tauri::command]
pub async fn moderate_voice_member(
    input: ModerateVoiceMemberInput,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let identity = state
        .get_or_restore_identity()
        .await
        .ok_or(VeilError::Unauthenticated)?;

    let space_uuid = Uuid::parse_str(&input.space_id)
        .map_err(|_| VeilError::InvalidInput("Geçersiz sunucu kimliği.".into()))?;
    let target_user_uuid = Uuid::parse_str(&input.target_user_id)
        .map_err(|_| VeilError::InvalidInput("Geçersiz kullanıcı kimliği.".into()))?;

    let req_perm = match input.action.as_str() {
        "server_mute" | "server_unmute" => "mute_members",
        "server_deafen" | "server_undeafen" => "deafen_members",
        "disconnect" => "move_members",
        _ => return Err(VeilError::InvalidInput("Geçersiz ses moderasyon eylemi.".into())),
    };

    {
        let db = state.db.read().await;
        if !super::spaces::can_moderate_target(&db, &space_uuid, &identity.id, &target_user_uuid, req_perm)? {
            return Err(VeilError::PermissionDenied);
        }
    }

    let actor_name = if identity.display_name.trim().is_empty() {
        identity.username.clone()
    } else {
        identity.display_name.clone()
    };

    let realtime = state.network.read().await.realtime.clone();
    realtime.broadcast(serde_json::json!({
        "type": "voice:moderate_member",
        "spaceId": space_uuid.to_string(),
        "targetUserId": target_user_uuid.to_string(),
        "action": input.action,
        "actorId": identity.id.to_string(),
        "actorName": actor_name,
        "sentAt": chrono::Utc::now().timestamp_millis(),
    }));

    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_livekit_token_response_deserializes_camel_case() {
        let raw = r#"{"token":"jwt.part.sig","url":"wss://rtc.example.com","roomName":"channel-123"}"#;
        let parsed: EdgeLiveKitTokenResponse =
            serde_json::from_str(raw).expect("edge response must deserialize");
        assert_eq!(parsed.token, "jwt.part.sig");
        assert_eq!(parsed.url, "wss://rtc.example.com");
        assert_eq!(parsed.room_name, "channel-123");
    }

    #[test]
    fn validate_channel_id_rejects_non_uuid() {
        assert!(validate_channel_id("not-a-uuid").is_err());
        let id = Uuid::new_v4().to_string();
        assert!(validate_channel_id(&id).is_ok());
    }

    fn temp_media_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("veil-media-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir must be creatable");
        dir
    }

    #[tokio::test]
    async fn read_image_as_base64_rejects_non_image_extension() {
        let dir = temp_media_dir();
        let path = dir.join("note.txt");
        std::fs::write(&path, b"not an image").expect("fixture write");

        let err =
            read_image_as_base64_inner(&path.to_string_lossy(), None).unwrap_err();
        assert!(matches!(err, VeilError::InvalidInput(_)));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn read_image_as_base64_round_trips_png_bytes() {
        use base64::Engine as _;

        let source: &[u8] = b"\x89PNG\r\n\x1a\nfake-png-payload";
        let dir = temp_media_dir();
        let path = dir.join("avatar.png");
        std::fs::write(&path, source).expect("fixture write");

        let data_url =
            read_image_as_base64_inner(&path.to_string_lossy(), None).unwrap();
        assert!(data_url.starts_with("data:image/png;base64,"));

        let payload = data_url.split_once(',').expect("data URL must contain a comma").1;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .expect("payload must be valid base64");
        assert_eq!(decoded, source);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn valid_call_signal_kinds_include_call_accept_and_reject_unknown() {
        assert!(is_valid_call_signal_kind("call_invite"));
        assert!(is_valid_call_signal_kind("call_accept"));
        assert!(is_valid_call_signal_kind("call_decline"));
        assert!(is_valid_call_signal_kind("call_end"));
        assert!(!is_valid_call_signal_kind("call_unknown"));
        assert!(!is_valid_call_signal_kind(""));
    }

    #[test]
    fn direct_call_suppresses_global_voice_presence_broadcast() {
        assert!(!should_broadcast_voice_presence(true, false));
        assert!(!should_broadcast_voice_presence(false, true));
        assert!(!should_broadcast_voice_presence(true, true));
        assert!(should_broadcast_voice_presence(false, false));
    }

    #[test]
    fn call_signal_input_deserializes_call_accept_and_optional_call_id() {
        let with_id: CallSignalInput = serde_json::from_str(
            r#"{"kind":"call_accept","channelId":"c1","peerId":"p1","video":true,"callId":"call-42"}"#,
        )
        .expect("must deserialize with callId");
        assert_eq!(with_id.kind, "call_accept");
        assert_eq!(with_id.call_id.as_deref(), Some("call-42"));

        let legacy: CallSignalInput = serde_json::from_str(
            r#"{"kind":"call_invite","channelId":"c1","peerId":"p1","video":false}"#,
        )
        .expect("must deserialize legacy payload without callId");
        assert_eq!(legacy.kind, "call_invite");
        assert!(legacy.call_id.is_none());
    }

    #[test]
    fn tray_low_memory_blocked_during_voice_or_watch_together() {
        assert!(should_enter_tray_low_memory(false, false, false));
        assert!(!should_enter_tray_low_memory(true, false, false));
        assert!(!should_enter_tray_low_memory(false, true, false));
        assert!(!should_enter_tray_low_memory(true, true, false));
        assert!(!should_enter_tray_low_memory(false, false, true));
    }
}
