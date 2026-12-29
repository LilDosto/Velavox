//! IPC commands for the native Rust media engine (`feature/native-media`).

use tauri::State;

use crate::commands::media::fetch_screen_publisher_token_and_key;
use crate::native_media::publisher::{
    get_native_share_status, set_native_share_secondary_layer, start_native_share,
    stop_native_share, update_native_share_e2ee_key, NativeShareRequest, NativeShareStatus,
    SecondaryLayerRequest,
};
use crate::native_media::sources::{
    list_capture_sources, release_preview_resources, NativeCaptureSourceList,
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
) -> Result<NativeCaptureSourceList, String> {
    let with_thumbs = include_thumbnails.unwrap_or(true);
    tokio::task::spawn_blocking(move || list_capture_sources(with_thumbs))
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
    state: State<'_, AppState>,
) -> Result<NativeShareStatus, String> {
    let (livekit_url, token, e2ee_key, mls_epoch) =
        fetch_screen_publisher_token_and_key(&state, &input.channel_id).await?;
    start_native_share(livekit_url, token, e2ee_key, mls_epoch, input).await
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
