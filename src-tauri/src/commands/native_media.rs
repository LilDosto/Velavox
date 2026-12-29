//! IPC commands for the native Rust media engine (`feature/native-media`).

use crate::native_media::sources::{
    list_capture_sources, release_preview_resources, NativeCaptureSourceList,
};
use crate::native_media::{probe_capabilities, NativeMediaCapabilities};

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
