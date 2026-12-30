//! IPC commands for the native Rust media engine (`feature/native-media`).

use tauri::State;

use crate::commands::media::fetch_screen_publisher_token_and_key;
use crate::native_media::publisher::{
    begin_share_start_guard, get_native_share_status, is_share_generation_current,
    request_native_share_keyframe, reserve_share_generation, set_native_share_secondary_layer,
    start_native_share, stop_native_share, update_native_share_e2ee_key,
    update_native_share_settings, NativeShareRequest, NativeShareSettingsUpdate,
    NativeShareStatus, SecondaryLayerRequest,
};
use crate::native_media::sources::{
    list_capture_sources_filtered, release_preview_resources, CaptureSourceKind,
    NativeCaptureSourceList,
};
use crate::native_media::{probe_capabilities, NativeMediaCapabilities};
use crate::state::AppState;

#[tauri::command]
pub async fn native_media_probe_capabilities() -> Result<NativeMediaCapabilities, String> {
    tokio::task::spawn_blocking(probe_capabilities)
        .await
        .map_err(|e| format!("native media capability probe failed: {e}"))
}

#[tauri::command]
pub async fn native_media_list_sources(
    include_thumbnails: Option<bool>,
    only_kind: Option<String>,
) -> Result<NativeCaptureSourceList, String> {
    let with_thumbs = include_thumbnails.unwrap_or(true);
    let parsed_kind = match only_kind.as_deref().map(str::trim) {
        Some("window") => Some(CaptureSourceKind::Window),
        Some("monitor") => Some(CaptureSourceKind::Monitor),
        _ => None,
    };
    tokio::task::spawn_blocking(move || list_capture_sources_filtered(with_thumbs, parsed_kind))
        .await
        .map_err(|e| format!("native media source listing failed: {e}"))
}

#[tauri::command]
pub async fn native_media_release_preview_resources() -> Result<(), String> {
    release_preview_resources();
    Ok(())
}

#[tauri::command]
pub async fn native_media_start_share(
    input: NativeShareRequest,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<NativeShareStatus, String> {
    // Mark start busy BEFORE HTTP token/E2EE lookup so picker thumbnails never overlap.
    let _start_guard = begin_share_start_guard();
    // K5: Reserve generation BEFORE awaiting token/E2EE HTTP calls so any stop/leave
    // arriving while HTTP is in flight permanently cancels this start attempt.
    let my_gen = reserve_share_generation();
    let (livekit_url, token, e2ee_key, mls_epoch) =
        fetch_screen_publisher_token_and_key(&state, &input.channel_id).await?;
    if !is_share_generation_current(my_gen) {
        return Err("Ekran paylaşımı iptal edildi.".to_string());
    }
    let status = start_native_share(
        livekit_url,
        token,
        e2ee_key,
        mls_epoch,
        input,
        Some(app),
        my_gen,
    )
    .await?;
    // Only re-assert `voice_session_active` after start succeeds AND this generation
    // was not superseded by a concurrent `leave_voice_channel` / `stop_native_share`.
    if is_share_generation_current(my_gen) {
        state
            .voice_session_active
            .store(true, std::sync::atomic::Ordering::Release);
    }
    Ok(status)
}

#[tauri::command]
pub async fn native_media_update_share_settings(
    input: NativeShareSettingsUpdate,
) -> Result<NativeShareStatus, String> {
    update_native_share_settings(input).await
}

#[tauri::command]
pub async fn native_media_request_keyframe() -> Result<(), String> {
    request_native_share_keyframe().await;
    Ok(())
}

#[tauri::command]
pub async fn native_media_stop_share() -> Result<(), String> {
    stop_native_share().await;
    Ok(())
}

#[tauri::command]
pub async fn native_media_update_e2ee_key(
    e2ee_key: String,
    mls_epoch: u64,
) -> Result<(), String> {
    update_native_share_e2ee_key(&e2ee_key, mls_epoch).await
}

#[tauri::command]
pub async fn native_media_get_share_status() -> Result<NativeShareStatus, String> {
    Ok(get_native_share_status().await)
}

#[tauri::command]
pub async fn native_media_set_secondary_layer(
    input: SecondaryLayerRequest,
) -> Result<NativeShareStatus, String> {
    set_native_share_secondary_layer(input).await
}
