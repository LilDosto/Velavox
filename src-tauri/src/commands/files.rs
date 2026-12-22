//! File IPC commands — client-side encryption before upload
//!
//! Flow: read → encrypt (ChaCha20-Poly1305, per-file random key) → wrap the
//! content key with the DB key (AES-256-GCM) → store metadata locally →
//! upload ciphertext to Supabase Storage as `files/{channel}/{id}`.
//! The server only ever sees an opaque blob; plaintext filenames never leave
//! the device.

use tauri::{Manager, State};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex as StdMutex;
use uuid::Uuid;
use tracing::{info, warn};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;

use crate::state::AppState;
use crate::error::VeilError;
use crate::crypto::{decrypt_aes_gcm, encrypt_aes_gcm};
use crate::crypto::file_enc;

/// E2EE payload-provided file keys, populated while messages are decrypted.
static ATTACHMENT_KEY_CACHE: std::sync::LazyLock<StdMutex<HashMap<String, (Vec<u8>, Vec<u8>)>>> =
    std::sync::LazyLock::new(|| StdMutex::new(HashMap::new()));

static ATTACHMENT_NAME_CACHE: std::sync::LazyLock<StdMutex<HashMap<String, String>>> =
    std::sync::LazyLock::new(|| StdMutex::new(HashMap::new()));

pub(crate) fn cache_attachment_key(file_id: &str, key: Vec<u8>, nonce: Vec<u8>) {
    if let Ok(mut map) = ATTACHMENT_KEY_CACHE.lock() {
        if map.len() >= 512 && !map.contains_key(file_id) {
            if let Some(oldest) = map.keys().next().cloned() { map.remove(&oldest); }
        }
        map.insert(file_id.to_string(), (key, nonce));
    }
}

pub(crate) fn cache_attachment_name(file_id: &str, file_name: &str) {
    if let Ok(mut map) = ATTACHMENT_NAME_CACHE.lock() {
        if map.len() >= 512 && !map.contains_key(file_id) {
            if let Some(oldest) = map.keys().next().cloned() { map.remove(&oldest); }
        }
        map.insert(file_id.to_string(), file_name.to_string());
    }
}

fn encrypt_optional_name(db_key: &[u8; 32], file_name: Option<&str>) -> (Option<String>, Option<String>) {
    let Some(clean) = file_name.map(str::trim).filter(|s| !s.is_empty()) else {
        return (None, None);
    };
    match encrypt_aes_gcm(db_key, clean.as_bytes()) {
        Ok((ct, iv)) => (Some(B64.encode(ct)), Some(B64.encode(iv))),
        Err(_) => (None, None),
    }
}

fn decrypt_optional_name(db_key: &[u8; 32], cipher_b64: Option<&str>, iv_b64: Option<&str>) -> Option<String> {
    let (Some(c), Some(i)) = (cipher_b64, iv_b64) else { return None };
    let ct = B64.decode(c).ok()?;
    let iv = B64.decode(i).ok()?;
    let plain = decrypt_aes_gcm(db_key, &ct, &iv).ok()?;
    String::from_utf8(plain).ok().filter(|s| !s.trim().is_empty())
}

#[allow(clippy::too_many_arguments)]
fn persist_attachment_metadata_sql(
    conn: &rusqlite::Connection,
    db_key: &[u8; 32],
    file_id: &str,
    channel_id: &str,
    r2_key: &str,
    size_bytes: i64,
    key: &[u8],
    nonce: &[u8],
    file_name: Option<&str>,
    mime_type_hint: Option<&str>,
) -> rusqlite::Result<usize> {
    let (key_cipher, key_iv) = encrypt_aes_gcm(db_key, key)
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    let (name_cipher, name_iv) = encrypt_optional_name(db_key, file_name);
    let clean_mime = mime_type_hint.map(str::trim).filter(|s| !s.is_empty());
    conn.execute(
        r#"INSERT INTO file_metadata
           (id, channel_id, storage_path, size_bytes, content_key_cipher, content_key_iv, nonce,
            file_name_cipher, file_name_iv, mime_type_hint)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
           ON CONFLICT(id) DO UPDATE SET
             channel_id = CASE WHEN excluded.channel_id <> '' THEN excluded.channel_id ELSE file_metadata.channel_id END,
             storage_path = excluded.storage_path,
             size_bytes = excluded.size_bytes,
             content_key_cipher = excluded.content_key_cipher,
             content_key_iv = excluded.content_key_iv,
             nonce = excluded.nonce,
             file_name_cipher = COALESCE(excluded.file_name_cipher, file_metadata.file_name_cipher),
             file_name_iv = COALESCE(excluded.file_name_iv, file_metadata.file_name_iv),
             mime_type_hint = COALESCE(excluded.mime_type_hint, file_metadata.mime_type_hint)"#,
        rusqlite::params![
            file_id,
            channel_id,
            r2_key,
            size_bytes,
            B64.encode(&key_cipher),
            B64.encode(&key_iv),
            B64.encode(nonce),
            name_cipher,
            name_iv,
            clean_mime,
        ],
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn persist_attachment_metadata(
    state: &AppState,
    file_id: &str,
    channel_id: &str,
    r2_key: &str,
    size_bytes: i64,
    key: &[u8],
    nonce: &[u8],
    file_name: Option<&str>,
    mime_type_hint: Option<&str>,
) {
    let Some(db_key) = state.get_db_key().await else { return; };
    let db = state.db.read().await;
    match db.conn() {
        Ok(conn) => {
            if let Err(e) = persist_attachment_metadata_sql(
                &conn,
                &db_key,
                file_id,
                channel_id,
                r2_key,
                size_bytes,
                key,
                nonce,
                file_name,
                mime_type_hint,
            ) {
                warn!("Could not persist attachment metadata for {}: {}", file_id, e);
            }
        }
        Err(e) => warn!("Could not lock DB for attachment metadata {}: {}", file_id, e),
    };
}

pub(crate) fn load_attachment_secret(
    db: &crate::db::Database,
    db_key: &[u8; 32],
    file_id: &str,
) -> Option<(Vec<u8>, Vec<u8>, Option<String>, Option<String>)> {
    let row = db.query_row(
        r#"SELECT content_key_cipher, content_key_iv, nonce, file_name_cipher, file_name_iv, mime_type_hint
           FROM file_metadata WHERE id = ?1 AND deleted_at IS NULL"#,
        rusqlite::params![file_id],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
            ))
        },
    ).ok();

    if let Some((kc, ki, n, fn_c, fn_i, mime)) = row {
        if let (Ok(kc_bytes), Ok(ki_bytes), Ok(nonce)) = (B64.decode(&kc), B64.decode(&ki), B64.decode(&n)) {
            if let Ok(key) = decrypt_aes_gcm(db_key, &kc_bytes, &ki_bytes) {
                let name = decrypt_optional_name(db_key, fn_c.as_deref(), fn_i.as_deref())
                    .or_else(|| cached_attachment_name(file_id));
                if let Some(ref found_name) = name {
                    cache_attachment_name(file_id, found_name);
                }
                cache_attachment_key(file_id, key.clone(), nonce.clone());
                return Some((key, nonce, name, mime));
            }
        }
    }

    cached_attachment_key(file_id).map(|(k, n)| (k, n, cached_attachment_name(file_id), None))
}

pub(crate) fn stored_attachment_name(
    db: &crate::db::Database,
    db_key: Option<&[u8; 32]>,
    file_id: &str,
) -> Option<String> {
    if let Some(cached) = cached_attachment_name(file_id) {
        return Some(cached);
    }
    let key = db_key?;
    let row: Option<(Option<String>, Option<String>)> = db.query_row(
        "SELECT file_name_cipher, file_name_iv FROM file_metadata WHERE id = ?1 AND deleted_at IS NULL",
        rusqlite::params![file_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ).ok();
    let (fn_c, fn_i) = row?;
    let name = decrypt_optional_name(key, fn_c.as_deref(), fn_i.as_deref())?;
    cache_attachment_name(file_id, &name);
    Some(name)
}

pub(crate) fn update_attachment_display_meta(
    db: &crate::db::Database,
    db_key: Option<&[u8; 32]>,
    file_id: &str,
    file_name: Option<&str>,
    mime_type_hint: Option<&str>,
) {
    let clean_name = file_name.map(str::trim).filter(|s| !s.is_empty());
    let clean_mime = mime_type_hint.map(str::trim).filter(|s| !s.is_empty());
    if clean_name.is_none() && clean_mime.is_none() {
        return;
    }
    if let Some(name) = clean_name {
        cache_attachment_name(file_id, name);
    }
    let (fn_c, fn_i) = match (db_key, clean_name) {
        (Some(k), Some(name)) => encrypt_optional_name(k, Some(name)),
        _ => (None, None),
    };
    if let Err(e) = db.execute(
        r#"UPDATE file_metadata
           SET file_name_cipher = COALESCE(?1, file_name_cipher),
               file_name_iv = COALESCE(?2, file_name_iv),
               mime_type_hint = COALESCE(?3, mime_type_hint)
           WHERE id = ?4"#,
        rusqlite::params![fn_c, fn_i, clean_mime, file_id],
    ) {
        warn!("Could not update attachment display metadata for {}: {}", file_id, e);
    }
}

pub(crate) fn clear_attachment_caches() {
    if let Ok(mut map) = ATTACHMENT_KEY_CACHE.lock() {
        map.clear();
    }
    if let Ok(mut map) = ATTACHMENT_NAME_CACHE.lock() {
        map.clear();
    }
}

pub(crate) fn cached_attachment_name(file_id: &str) -> Option<String> {
    ATTACHMENT_NAME_CACHE.lock().ok().and_then(|map| map.get(file_id).cloned())
}

fn cached_attachment_key(file_id: &str) -> Option<(Vec<u8>, Vec<u8>)> {
    ATTACHMENT_KEY_CACHE
        .lock()
        .ok()
        .and_then(|map| map.get(file_id).cloned())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileInfo {
    pub file_id: String,
    pub size_bytes: u64,
    pub upload_url: Option<String>,
    pub is_encrypted: bool,
    /// Opaque storage path — the attachment reference stored in messages.
    pub r2_key: Option<String>,
    /// Base64-encoded content key + nonce for recipient decryption (channel/message E2EE protected)
    pub content_key_ciphertext: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadFileInput {
    pub path: String,
    pub channel_id: String,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub mime_type_hint: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadFileInput {
    pub file_id: String,
    pub destination_path: String,
    #[allow(dead_code)] // legacy fields kept for IPC contract compatibility
    pub content_key_b64: Option<String>,
    #[allow(dead_code)]
    pub nonce_b64: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadBytesInput {
    pub bytes: Vec<u8>,
    pub channel_id: String,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub mime_type_hint: Option<String>,
}

const MAX_FILE_SIZE: u64 = 25 * 1024 * 1024; // 25 MB

/// Resolve an untrusted remote/local `storage_path` safely inside `<data_dir>/blobs`.
/// Rejects absolute paths (`C:\...`, `/...`), Windows backslashes, null bytes, and `..` segments
/// so peer-supplied attachment metadata can never escape the local blob directory.
pub(crate) fn safe_blob_path(
    data_dir: &std::path::Path,
    storage_path: &str,
) -> Result<std::path::PathBuf, VeilError> {
    use std::path::Component;

    let clean = storage_path.trim();
    if clean.is_empty() || clean.contains('\0') || clean.contains('\\') || clean.starts_with('/') {
        return Err(VeilError::InvalidInput("Geçersiz dosya yolu".into()));
    }
    let rel = std::path::Path::new(clean);
    if rel.is_absolute() {
        return Err(VeilError::InvalidInput("Geçersiz dosya yolu".into()));
    }
    let blobs_root = data_dir.join("blobs");
    let mut candidate = blobs_root.clone();
    let mut segment_count = 0usize;
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) if !seg.is_empty() => {
                candidate.push(seg);
                segment_count += 1;
            }
            _ => return Err(VeilError::InvalidInput("Geçersiz dosya yolu".into())),
        }
    }
    if segment_count == 0 || !candidate.starts_with(&blobs_root) {
        return Err(VeilError::InvalidInput("Geçersiz dosya yolu".into()));
    }
    Ok(candidate)
}

/// Helper function to encrypt and persist file bytes client-side
pub async fn encrypt_and_store_bytes(
    content: Vec<u8>,
    channel_id: &str,
    file_name: Option<&str>,
    mime_type_hint: Option<&str>,
    state: &AppState,
) -> Result<FileInfo, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let _identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let db_key = state.get_db_key().await.ok_or(VeilError::Unauthenticated)?;

    let channel_uuid = Uuid::parse_str(channel_id)
        .map_err(|_| VeilError::InvalidInput("Geçersiz kanal kimliği.".into()))?;

    let size = content.len() as u64;
    if size > MAX_FILE_SIZE {
        return Err(VeilError::FileTooLarge);
    }

    // Client-side encryption on blocking pool so 25 MB ChaCha20-Poly1305 never stalls Tokio workers.
    let mut encrypted = tokio::task::spawn_blocking(move || file_enc::encrypt_file(&content))
        .await
        .map_err(|_| VeilError::EncryptionError)??;
    // Ref-counted zero-copy buffer shared across disk cache, upload, and 401 retry.
    let ciphertext_bytes = bytes::Bytes::from(std::mem::take(&mut encrypted.ciphertext));

    let file_id = Uuid::new_v4();
    let file_id_str = file_id.to_string();
    let storage_path = format!("files/{}/{}.bin", channel_uuid, file_id);

    // Persist metadata locally first (ciphertext-only, DB key wrapped).
    {
        let db = state.db.read().await;
        let conn = db.conn()?;
        persist_attachment_metadata_sql(
            &conn,
            &db_key,
            &file_id_str,
            channel_id,
            &storage_path,
            size as i64,
            &encrypted.content_key,
            &encrypted.nonce,
            file_name,
            mime_type_hint,
        )?;
    }

    // Persist ciphertext locally in blob cache on disk for instant preview (async fs).
    if let Ok(data_dir) = state.app.path().app_data_dir() {
        if let Ok(blob_path) = safe_blob_path(&data_dir, &storage_path) {
            if let Some(parent) = blob_path.parent() {
                let _ = tokio::fs::create_dir_all(parent).await;
            }
            let _ = tokio::fs::write(&blob_path, &ciphertext_bytes).await;
        }
    }

    // A message must never reference a blob that was not accepted by storage.
    super::auth::ensure_supabase_session(state).await;
    let mut upload_result = {
        let api = state.network.read().await.api_snapshot();
        api.upload_blob(&storage_path, ciphertext_bytes.clone()).await
    };
    if matches!(upload_result, Err(VeilError::Unauthenticated) | Err(VeilError::PermissionDenied))
        && super::auth::force_refresh_supabase_session(state).await
    {
        let api = state.network.read().await.api_snapshot();
        upload_result = api.upload_blob(&storage_path, ciphertext_bytes).await;
    }
    if let Err(err) = upload_result {
        // Roll back the local metadata/blob so a failed upload cannot leave an
        // orphaned attachment that other clients can never resolve.
        {
            let db = state.db.read().await;
            let _ = db.execute(
                "DELETE FROM file_metadata WHERE id = ?1",
                rusqlite::params![file_id_str],
            );
        }
        if let Ok(data_dir) = state.app.path().app_data_dir() {
            if let Ok(blob_path) = safe_blob_path(&data_dir, &storage_path) {
                let _ = tokio::fs::remove_file(blob_path).await;
            }
        }
        return Err(err);
    }

    cache_attachment_key(&file_id_str, encrypted.content_key.to_vec(), encrypted.nonce.to_vec());
    if let Some(name) = file_name.map(str::trim).filter(|s| !s.is_empty()) {
        cache_attachment_name(&file_id_str, name);
    }

    info!("File encrypted and stored (id={})", file_id);
    // Security invariant: raw file content keys must NEVER cross IPC to the WebView.
    Ok(FileInfo {
        file_id: file_id_str,
        size_bytes: size,
        upload_url: None,
        is_encrypted: true,
        r2_key: Some(storage_path),
        content_key_ciphertext: None,
    })
}

pub(crate) async fn read_local_cached_blob(
    local_path: &std::path::Path,
    expected_min_bytes: i64,
) -> Option<Vec<u8>> {
    let meta = tokio::fs::metadata(local_path).await.ok()?;
    if (meta.len() as i64) < expected_min_bytes.max(0) {
        return None;
    }
    let bytes = tokio::fs::read(local_path).await.ok()?;
    if (bytes.len() as i64) < expected_min_bytes.max(0) {
        return None;
    }
    Some(bytes)
}

/// Helper function to resolve file ciphertext, content key, nonce, and mime type
/// whether uploaded locally or received as an attachment in a message.
async fn resolve_file_metadata_and_ciphertext(
    file_id: &str,
    state: &AppState,
) -> Result<(Vec<u8>, Vec<u8>, Vec<u8>, Option<String>), VeilError> {
    let db_key = state.get_db_key().await.ok_or(VeilError::Unauthenticated)?;

    // 1. Check local file_metadata table
    let local_res: Option<(String, i64, String, String, String, Option<String>)> = {
        let db = state.db.read().await;
        db.query_row(
            r#"SELECT storage_path, size_bytes, content_key_cipher, content_key_iv, nonce, mime_type_hint
               FROM file_metadata WHERE id = ?1 AND deleted_at IS NULL"#,
            rusqlite::params![file_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
        ).ok()
    };

    let (storage_path, size_bytes, content_key, nonce_bytes, mime_hint) = if let Some((sp, sb, kc, ki, n, stored_mime)) = local_res {
        let key = decrypt_aes_gcm(
            &db_key,
            &B64.decode(&kc).map_err(|_| VeilError::DecryptionError)?,
            &B64.decode(&ki).map_err(|_| VeilError::DecryptionError)?,
        )?;
        let nonce = B64.decode(&n).map_err(|_| VeilError::DecryptionError)?;

        let mh = if stored_mime.is_some() {
            stored_mime
        } else {
            let db = state.db.read().await;
            let mut found_mime = None;
            if let Ok(conn) = db.conn() {
                if let Ok(mut stmt) = conn.prepare("SELECT attachments FROM messages WHERE attachments LIKE ?1 LIMIT 1") {
                    if let Ok(mut rows) = stmt.query(rusqlite::params![format!("%{}%", file_id)]) {
                        if let Ok(Some(row)) = rows.next() {
                            if let Ok(json_str) = row.get::<_, String>(0) {
                                if let Ok(atts) = serde_json::from_str::<Vec<crate::models::message::AttachmentRef>>(&json_str) {
                                    if let Some(att) = atts.into_iter().find(|a| a.file_id.to_string() == file_id) {
                                        found_mime = att.mime_type_hint;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            found_mime
        };
        (sp, sb, key, nonce, mh)
    } else {
        // 2. Search local messages table (or RAM cache) for attachment matching file_id
        let db = state.db.read().await;
        let mut found: Option<(String, String, i64, Vec<u8>, Vec<u8>, Option<String>, Option<String>)> = None;

        if let Ok(conn) = db.conn() {
            if let Ok(mut stmt) = conn.prepare("SELECT channel_id, attachments FROM messages WHERE attachments LIKE ?1") {
                if let Ok(rows) = stmt.query_map(rusqlite::params![format!("%{}%", file_id)], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                }) {
                    for row_res in rows {
                        if let Ok((ch_id, json_str)) = row_res {
                            if let Ok(atts) = serde_json::from_str::<Vec<crate::models::message::AttachmentRef>>(&json_str) {
                                if let Some(att) = atts.into_iter().find(|a| a.file_id.to_string() == file_id) {
                                    if let Some((k, n)) = cached_attachment_key(file_id) {
                                        found = Some((ch_id, att.r2_key, att.size_bytes as i64, k, n, att.file_name, att.mime_type_hint));
                                        break;
                                    }
                                    let parts: Vec<&str> = att.content_key_ciphertext.as_deref().unwrap_or("").split(':').collect();
                                    if parts.len() == 2 {
                                        if let (Ok(k), Ok(n)) = (B64.decode(parts[0]), B64.decode(parts[1])) {
                                            found = Some((ch_id, att.r2_key, att.size_bytes as i64, k, n, att.file_name, att.mime_type_hint));
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        drop(db);

        if let Some((ch_id, sp, sb, k, n, fn_opt, mh)) = found {
            persist_attachment_metadata(
                state,
                file_id,
                &ch_id,
                &sp,
                sb,
                &k,
                &n,
                fn_opt.as_deref(),
                mh.as_deref(),
            )
            .await;
            (sp, sb, k, n, mh)
        } else {
            return Err(VeilError::InvalidInput("file not found".into()));
        }
    };

    // 3. Validate peer-supplied storage_path strictly BEFORE any filesystem or network access
    let data_dir = state.app.path().app_data_dir().ok();
    let local_blob_path = match data_dir.as_ref() {
        Some(dir) => Some(safe_blob_path(dir, &storage_path)?),
        None => {
            safe_blob_path(std::path::Path::new("."), &storage_path)?;
            None
        }
    };

    let cached_ciphertext = match local_blob_path.as_ref() {
        Some(local_path) => read_local_cached_blob(local_path, size_bytes).await,
        None => None,
    };

    let ciphertext = if let Some(local_bytes) = cached_ciphertext {
        local_bytes
    } else {
        super::auth::ensure_supabase_session(state).await;
        let mut download_res = {
            let api = state.network.read().await.api_snapshot();
            api.download_blob(&storage_path).await
        };
        if matches!(download_res, Err(VeilError::Unauthenticated) | Err(VeilError::PermissionDenied))
            && super::auth::force_refresh_supabase_session(state).await
        {
            let api = state.network.read().await.api_snapshot();
            download_res = api.download_blob(&storage_path).await;
        }
        let downloaded = download_res?;
        if let Some(local_path) = local_blob_path.as_ref() {
            if let Some(parent) = local_path.parent() {
                let _ = tokio::fs::create_dir_all(parent).await;
            }
            let _ = tokio::fs::write(local_path, &downloaded).await;
        }
        downloaded
    };

    if (ciphertext.len() as i64) < size_bytes {
        return Err(VeilError::InvalidInput("incomplete file on server".into()));
    }

    Ok((ciphertext, content_key, nonce_bytes, mime_hint))
}

/// Security (P0-3): validates that a local path supplied over IPC refers to a
/// regular user file outside application secrets, OS key stores, and system
/// directories. Resolves symlinks/junctions via `canonicalize()`.
pub(crate) fn validate_readable_user_file(
    input_path: &str,
    data_dir: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, VeilError> {
    if input_path.is_empty() || input_path.contains('\0') {
        return Err(VeilError::InvalidInput("Geçersiz dosya yolu.".into()));
    }
    let raw = std::path::Path::new(input_path);
    if !raw.is_absolute()
        || raw
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(VeilError::InvalidInput("Geçersiz dosya yolu.".into()));
    }

    let canon = std::fs::canonicalize(raw)
        .map_err(|_| VeilError::InvalidInput("Dosya bulunamadı veya erişilemiyor.".into()))?;
    let meta = std::fs::metadata(&canon)?;
    if !meta.is_file() {
        return Err(VeilError::InvalidInput("Yalnızca normal dosyalar okunabilir.".into()));
    }

    // Block reading inside Velavox's own AppData directory (ldchat.db, secrets.enc, autounlock.bin, logs).
    if let Some(dd) = data_dir {
        if let Ok(canon_dd) = std::fs::canonicalize(dd) {
            if canon.starts_with(&canon_dd) {
                return Err(VeilError::PermissionDenied);
            }
        }
    }

    let lower_path = canon.to_string_lossy().to_ascii_lowercase().replace('\\', "/");
    let blocked_dir_fragments = [
        "/.ssh/",
        "/.gnupg/",
        "/.aws/",
        "/.keys/",
        "/appdata/roaming/com.ldchat.desktop/",
        "/appdata/local/com.ldchat.desktop/",
        "/windows/system32/",
        "/windows/syswow64/",
        "/etc/shadow",
        "/etc/passwd",
    ];
    if blocked_dir_fragments.iter().any(|frag| lower_path.contains(frag)) {
        return Err(VeilError::PermissionDenied);
    }

    if let Some(file_name) = canon.file_name().and_then(|n| n.to_str()) {
        let lower_name = file_name.to_ascii_lowercase();
        if lower_name == ".env"
            || lower_name.starts_with(".env.")
            || lower_name == "secrets.enc"
            || lower_name == "secrets.key"
            || lower_name == "autounlock.bin"
            || lower_name == "kdf_salt.bin"
            || lower_name.starts_with("ldchat.db")
            || lower_name.starts_with("id_rsa")
            || lower_name.starts_with("id_ed25519")
            || lower_name.ends_with(".key")
            || lower_name.ends_with(".pem")
            || lower_name.ends_with(".pfx")
            || lower_name.ends_with(".p12")
            || lower_name.ends_with(".kdbx")
        {
            return Err(VeilError::PermissionDenied);
        }
    }

    Ok(canon)
}

/// Upload a file from a disk path — encrypted client-side.
#[tauri::command]
pub async fn upload_file(
    input: UploadFileInput,
    state: State<'_, AppState>,
) -> Result<FileInfo, VeilError> {
    let data_dir = state.app.path().app_data_dir().ok();
    let safe_path = validate_readable_user_file(&input.path, data_dir.as_deref())?;
    let meta = tokio::fs::metadata(&safe_path).await?;
    if meta.len() > MAX_FILE_SIZE {
        return Err(VeilError::FileTooLarge);
    }
    let content = tokio::fs::read(&safe_path).await?;
    let inferred_name = input.file_name.or_else(|| {
        safe_path
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_string)
    });
    encrypt_and_store_bytes(
        content,
        &input.channel_id,
        inferred_name.as_deref(),
        input.mime_type_hint.as_deref(),
        &state,
    )
    .await
}

/// Upload in-memory bytes (e.g. pasted clipboard image) — encrypted client-side.
#[tauri::command]
pub async fn upload_bytes(
    input: UploadBytesInput,
    state: State<'_, AppState>,
) -> Result<FileInfo, VeilError> {
    encrypt_and_store_bytes(
        input.bytes,
        &input.channel_id,
        input.file_name.as_deref(),
        input.mime_type_hint.as_deref(),
        &state,
    )
    .await
}

pub(crate) fn validate_user_output_path(
    input_path: &str,
    data_dir: &std::path::Path,
) -> Result<std::path::PathBuf, VeilError> {
    if input_path.is_empty() || input_path.contains('\0') {
        return Err(VeilError::InvalidInput("Geçersiz dosya yolu".into()));
    }
    let p = std::path::Path::new(input_path);
    if !p.is_absolute()
        || p.components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(VeilError::InvalidInput("Dosya yolu mutlak ve güvenli olmalıdır".into()));
    }
    let file_name = p
        .file_name()
        .ok_or_else(|| VeilError::InvalidInput("Geçersiz dosya adı".into()))?;
    let parent = p
        .parent()
        .ok_or_else(|| VeilError::InvalidInput("Geçersiz hedef klasör".into()))?;

    // Never allow writing inside the application's own AppData directory.
    if p.starts_with(data_dir) {
        return Err(VeilError::PermissionDenied);
    }
    if let (Ok(canon_parent), Ok(canon_dd)) = (std::fs::canonicalize(parent), std::fs::canonicalize(data_dir)) {
        if canon_parent.starts_with(&canon_dd) {
            return Err(VeilError::PermissionDenied);
        }
    }

    // Walk up to the deepest existing ancestor and canonicalize it to defeat
    // symlink/junction escapes outside safe user folders.
    let mut existing = parent.to_path_buf();
    let mut suffix = std::path::PathBuf::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            return Err(VeilError::InvalidInput("Hedef klasör bulunamadı".into()));
        };
        suffix = std::path::PathBuf::from(name).join(suffix);
        let Some(up) = existing.parent() else {
            return Err(VeilError::InvalidInput("Hedef klasör bulunamadı".into()));
        };
        existing = up.to_path_buf();
    }
    let canon_existing = std::fs::canonicalize(&existing)
        .map_err(|_| VeilError::InvalidInput("Hedef klasör doğrulanamadı".into()))?;
    if let Ok(canon_dd) = std::fs::canonicalize(data_dir) {
        if canon_existing.starts_with(&canon_dd) {
            return Err(VeilError::PermissionDenied);
        }
    }

    let final_path = canon_existing.join(suffix).join(file_name);
    let normalized = final_path
        .to_string_lossy()
        .to_ascii_lowercase()
        .replace('\\', "/");
    let lower_path = normalized.strip_prefix("//?/").unwrap_or(&normalized);

    // Denylist mirroring `validate_readable_user_file` plus OS/system & Startup
    // locations: allows D:\, E:\, OneDrive\Desktop, Pictures, Masaüstü, etc.
    // while preventing writes into app secrets, system dirs, or startup folders.
    let blocked_dir_fragments = [
        "/.ssh/",
        "/.gnupg/",
        "/.aws/",
        "/.keys/",
        "/appdata/roaming/com.ldchat.desktop/",
        "/appdata/local/com.ldchat.desktop/",
        "/windows/",
        "/program files/",
        "/program files (x86)/",
        "/programdata/",
        "/start menu/programs/startup/",
        "/etc/",
        "/usr/",
        "/bin/",
        "/sbin/",
        "/system/",
        "/library/",
    ];
    if blocked_dir_fragments.iter().any(|frag| lower_path.contains(frag)) {
        return Err(VeilError::PermissionDenied);
    }

    if let Some(name_str) = file_name.to_str() {
        let lower_name = name_str.to_ascii_lowercase();
        if lower_name == ".env"
            || lower_name.starts_with(".env.")
            || lower_name == "secrets.enc"
            || lower_name == "secrets.key"
            || lower_name == "autounlock.bin"
            || lower_name == "kdf_salt.bin"
            || lower_name.starts_with("ldchat.db")
        {
            return Err(VeilError::PermissionDenied);
        }
    }

    Ok(final_path)
}

fn validate_download_path(input_path: &str, data_dir: &std::path::Path) -> Result<std::path::PathBuf, VeilError> {
    validate_user_output_path(input_path, data_dir)
}

/// Download and decrypt a file to the destination path.
#[tauri::command]
pub async fn download_file(
    input: DownloadFileInput,
    state: State<'_, AppState>,
) -> Result<String, VeilError> {
    let data_dir = state.app.path().app_data_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let dest = validate_download_path(&input.destination_path, &data_dir)?;
    if dest.to_string_lossy().contains("..") { return Err(VeilError::InvalidInput("Geçersiz dosya yolu".into())); }
    let (ciphertext, content_key, nonce_bytes, _) =
        resolve_file_metadata_and_ciphertext(&input.file_id, &state).await?;

    let plaintext = tokio::task::spawn_blocking(move || {
        file_enc::decrypt_file(&ciphertext, &content_key, &nonce_bytes)
    })
    .await
    .map_err(|_| VeilError::DecryptionError)??;
    if plaintext.len() as u64 > MAX_FILE_SIZE { return Err(VeilError::FileTooLarge); }
    if let Some(parent) = dest.parent() { let _ = tokio::fs::create_dir_all(parent).await; }
    tokio::fs::write(&dest, plaintext).await?;

    info!("File downloaded and decrypted (id={})", input.file_id);
    Ok(dest.to_string_lossy().to_string())
}

/// Fetch decrypted file content as a data URL for inline chat preview (images, videos, audio).
#[tauri::command]
pub async fn get_file_data_url(
    file_id: String,
    state: State<'_, AppState>,
) -> Result<String, VeilError> {
    let (ciphertext, content_key, nonce_bytes, mime_hint) =
        resolve_file_metadata_and_ciphertext(&file_id, &state).await?;

    // Offload multi-MB ChaCha20-Poly1305 decryption, magic-byte sniffing, and
    // Base64 encoding to Tokio's blocking thread pool.
    tokio::task::spawn_blocking(move || -> Result<String, VeilError> {
        let plaintext = file_enc::decrypt_file(&ciphertext, &content_key, &nonce_bytes)?;

        let mime = if plaintext.starts_with(b"\x89PNG\r\n\x1a\n") {
            "image/png"
        } else if plaintext.starts_with(b"\xFF\xD8\xFF") {
            "image/jpeg"
        } else if plaintext.starts_with(b"GIF87a") || plaintext.starts_with(b"GIF89a") {
            "image/gif"
        } else if plaintext.len() > 12 && &plaintext[0..4] == b"RIFF" && &plaintext[8..12] == b"WEBP" {
            "image/webp"
        } else if plaintext.starts_with(b"BM") {
            "image/bmp"
        } else if plaintext.starts_with(b"<svg") || (plaintext.starts_with(b"<?xml") && plaintext.windows(4).any(|w| w == b"<svg")) {
            "image/svg+xml"
        } else if plaintext.len() > 12 && &plaintext[4..8] == b"ftyp" && &plaintext[8..12] == b"avif" {
            "image/avif"
        } else if plaintext.len() > 8 && (&plaintext[4..8] == b"ftyp" || &plaintext[4..8] == b"moov") {
            "video/mp4"
        } else if plaintext.starts_with(b"\x1A\x45\xDF\xA3") {
            if let Some(ref hint) = mime_hint {
                if hint.starts_with("video/") {
                    "video/webm"
                } else if hint.starts_with("audio/") || hint.contains("opus") || hint.contains("audio") || hint.contains("ses") {
                    "audio/webm"
                } else if plaintext.windows(5).any(|w| w == b"V_VP8" || w == b"V_VP9" || w == b"V_AV1") {
                    "video/webm"
                } else {
                    "audio/webm"
                }
            } else if plaintext.windows(5).any(|w| w == b"V_VP8" || w == b"V_VP9" || w == b"V_AV1") {
                "video/webm"
            } else {
                "audio/webm"
            }
        } else if plaintext.starts_with(b"fLaC") {
            "audio/flac"
        } else if plaintext.starts_with(b"ID3") || (plaintext.len() > 2 && plaintext[0] == 0xFF && (plaintext[1] & 0xE0) == 0xE0) {
            "audio/mpeg"
        } else if plaintext.starts_with(b"OggS") {
            if let Some(ref hint) = mime_hint {
                if hint.starts_with("audio/") {
                    hint.as_str()
                } else {
                    "audio/ogg"
                }
            } else {
                "audio/ogg"
            }
        } else if plaintext.len() > 12 && &plaintext[0..4] == b"RIFF" && &plaintext[8..12] == b"WAVE" {
            "audio/wav"
        } else if plaintext.starts_with(b"%PDF") {
            "application/pdf"
        } else if let Some(ref hint) = mime_hint {
            hint.as_str()
        } else {
            "application/octet-stream"
        };

        Ok(format!("data:{mime};base64,{}", B64.encode(&plaintext)))
    })
    .await
    .map_err(|_| VeilError::DecryptionError)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_key_cache_round_trips_and_evicts() {
        let key = vec![7u8; 32];
        let nonce = vec![9u8; 12];
        cache_attachment_key("f1", key.clone(), nonce.clone());
        assert_eq!(cached_attachment_key("f1"), Some((key.clone(), nonce.clone())));

        for i in 0..513 {
            cache_attachment_key(&format!("bulk-{i}"), vec![1u8; 32], vec![2u8; 12]);
        }
        let len = ATTACHMENT_KEY_CACHE.lock().unwrap().len();
        assert!(len <= 512, "cache grew past bound: {len}");
    }

    #[test]
    fn legacy_null_key_is_not_treated_as_valid_bundle() {
        assert!(cached_attachment_key("missing").is_none());
    }

    #[test]
    fn persistent_key_round_trips_through_sqlite() {
        let db = crate::db::Database::open(&std::path::PathBuf::from(":memory:")).unwrap();
        db.run_migrations().unwrap();
        let db_key = [3u8; 32];
        let key = vec![7u8; 32];
        let nonce = vec![9u8; 12];
        {
            let conn = db.conn().unwrap();
            persist_attachment_metadata_sql(
                &conn,
                &db_key,
                "f1",
                "chan-1",
                "files/x/1.bin",
                123,
                &key,
                &nonce,
                Some("tatil.png"),
                Some("image/png"),
            )
            .unwrap();
            // Duplicate storage_path with another id must not fail (no UNIQUE lock on storage_path).
            persist_attachment_metadata_sql(
                &conn,
                &db_key,
                "f2",
                "chan-1",
                "files/x/1.bin",
                123,
                &key,
                &nonce,
                None,
                None,
            )
            .unwrap();
        }

        let (got_key, got_nonce, got_name, got_mime) =
            load_attachment_secret(&db, &db_key, "f1").expect("loaded metadata");
        assert_eq!(got_key, key);
        assert_eq!(got_nonce, nonce);
        assert_eq!(got_name.as_deref(), Some("tatil.png"));
        assert_eq!(got_mime.as_deref(), Some("image/png"));

        assert_eq!(
            stored_attachment_name(&db, Some(&db_key), "f1").as_deref(),
            Some("tatil.png")
        );
    }

    #[test]
    fn clear_attachment_caches_drops_in_memory_entries() {
        cache_attachment_key("clear-me", vec![5u8; 32], vec![6u8; 12]);
        cache_attachment_name("clear-me", "secret.png");
        assert!(cached_attachment_key("clear-me").is_some());
        assert!(cached_attachment_name("clear-me").is_some());

        clear_attachment_caches();
        assert!(cached_attachment_key("clear-me").is_none());
        assert!(cached_attachment_name("clear-me").is_none());
    }

    #[test]
    fn safe_blob_path_rejects_traversal_and_accepts_legacy_files_paths() {
        let data_dir = std::path::Path::new("C:\\Users\\test\\AppData\\Roaming\\com.ldchat.desktop");
        let blobs_root = data_dir.join("blobs");

        for bad in [
            "",
            "../secret.bin",
            "files/../../evil.bin",
            r"C:\Windows\win.ini",
            "/etc/passwd",
            r"files\ch1\evil.bin",
            "files/ch1/bad\0.bin",
            "./evil.bin",
        ] {
            assert!(
                safe_blob_path(data_dir, bad).is_err(),
                "expected traversal/bad storage_path `{bad}` to be rejected"
            );
        }

        let valid = "files/11111111-1111-1111-1111-111111111111/22222222-2222-2222-2222-222222222222.bin";
        let resolved = safe_blob_path(data_dir, valid).expect("valid storage path");
        assert!(resolved.starts_with(&blobs_root));
        assert!(resolved.ends_with("22222222-2222-2222-2222-222222222222.bin"));
    }

    #[tokio::test]
    async fn local_cached_blob_reads_without_network_and_rejects_truncated() {
        let dir = std::env::temp_dir().join(format!("ldchat-blob-test-{}", Uuid::new_v4()));
        let blob_path = safe_blob_path(&dir, "files/ch1/test-file.bin").unwrap();
        std::fs::create_dir_all(blob_path.parent().unwrap()).unwrap();
        std::fs::write(&blob_path, b"encrypted-ciphertext-payload").unwrap();

        let hit = read_local_cached_blob(&blob_path, 16).await;
        assert_eq!(hit.as_deref(), Some(b"encrypted-ciphertext-payload".as_slice()));

        // Truncated local blob must return None so caller re-fetches from Supabase instead of failing permanently.
        assert!(read_local_cached_blob(&blob_path, 1024).await.is_none());

        let missing = safe_blob_path(&dir, "files/ch1/missing.bin").unwrap();
        assert!(read_local_cached_blob(&missing, 1).await.is_none());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn p0_3_validate_readable_user_file_and_output_path_block_app_data_and_secrets() {
        let base = std::env::temp_dir().join(format!("velavox-p03-test-{}", Uuid::new_v4()));
        let data_dir = base.join("com.ldchat.desktop");
        let user_dir = base.join("user-files");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&user_dir).unwrap();

        let db_file = data_dir.join("ldchat.db");
        let secret_key = user_dir.join("private.key");
        let env_file = user_dir.join(".env");
        let safe_photo = user_dir.join("photo.png");
        std::fs::write(&db_file, b"sqlite").unwrap();
        std::fs::write(&secret_key, b"secret").unwrap();
        std::fs::write(&env_file, b"KEY=1").unwrap();
        std::fs::write(&safe_photo, b"pngdata").unwrap();

        // Reading inside AppData or sensitive filenames must be denied.
        assert!(validate_readable_user_file(db_file.to_str().unwrap(), Some(&data_dir)).is_err());
        assert!(validate_readable_user_file(secret_key.to_str().unwrap(), Some(&data_dir)).is_err());
        assert!(validate_readable_user_file(env_file.to_str().unwrap(), Some(&data_dir)).is_err());
        assert!(validate_readable_user_file("relative/photo.png", Some(&data_dir)).is_err());
        assert!(validate_readable_user_file("C:\\Users\\x\\..\\photo.png", Some(&data_dir)).is_err());

        // Normal user file outside AppData is permitted.
        let ok = validate_readable_user_file(safe_photo.to_str().unwrap(), Some(&data_dir));
        assert!(ok.is_ok(), "normal user file should be readable: {ok:?}");

        // Writing downloads/exports into AppData must be rejected.
        let evil_out = data_dir.join("payload.exe");
        assert!(validate_user_output_path(evil_out.to_str().unwrap(), &data_dir).is_err());

        // B3: Writing downloads/exports to custom user folders (e.g. non-C: drives,
        // OneDrive/Desktop, Masaüstü, Pictures) must be allowed.
        let custom_dir = base.join("OneDrive").join("Masaüstü");
        std::fs::create_dir_all(&custom_dir).unwrap();
        let ok_out = validate_user_output_path(
            custom_dir.join("backup.ldchat").to_str().unwrap(),
            &data_dir,
        );
        assert!(ok_out.is_ok(), "custom user output folder should be allowed: {ok_out:?}");

        // B3: System dirs, Startup, credential dirs, and secret filenames remain blocked.
        let ssh_dir = base.join(".ssh");
        std::fs::create_dir_all(&ssh_dir).unwrap();
        assert!(validate_user_output_path(ssh_dir.join("authorized_keys").to_str().unwrap(), &data_dir).is_err());
        assert!(validate_user_output_path(user_dir.join(".env").to_str().unwrap(), &data_dir).is_err());
        assert!(validate_user_output_path(user_dir.join("ldchat.db").to_str().unwrap(), &data_dir).is_err());
        let startup_dir = base.join("Start Menu").join("Programs").join("Startup");
        std::fs::create_dir_all(&startup_dir).unwrap();
        assert!(validate_user_output_path(startup_dir.join("evil.bat").to_str().unwrap(), &data_dir).is_err());
        #[cfg(target_os = "windows")]
        {
            assert!(validate_user_output_path(r"C:\Windows\System32\evil.dll", &data_dir).is_err());
            assert!(validate_user_output_path(r"C:\Program Files\evil.exe", &data_dir).is_err());
        }

        let _ = std::fs::remove_dir_all(&base);
    }
}
