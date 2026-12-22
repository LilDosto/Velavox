//! Message IPC commands
//! Encryption happens here in Rust before network transmission.
//! Decryption happens here after receiving — UI only sees plaintext via IPC.

use tauri::{Emitter, State};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use chrono::Utc;
use tracing::{info, debug, warn, error};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use crate::state::AppState;
use crate::config;
use crate::error::{VeilError, VeilResult};
use crate::models::message::{Message, MessageType, MessageStatus, Reaction, AttachmentRef, QueuedMessage};
use crate::models::channel::ChannelType;
use crate::db::messages::{is_plaintext_message, is_plaintext_wire_row, BOT_PLAINTEXT_SENTINEL};
use crate::crypto::{decrypt_aes_gcm, derive_channel_message_key, derive_message_key, encrypt_aes_gcm};
use crate::crypto::ratchet::{MessageHeader, RatchetState};

/// `messages.iv` is `NOT NULL CHECK (iv <> '')` on Supabase. MLS keeps its
/// nonce inside the ciphertext, so a fixed non-empty placeholder is stored
/// instead of an empty string (which the server rejects with a 400).
pub(crate) const MLS_IV_PLACEHOLDER: &str = "mls";

/// Local-only marker: the row holds plaintext encrypted with the deterministic
/// channel key and is waiting for its MLS group before the real send.
const MLS_PENDING_META: &str = "mls_pending";
const ATTACH_ENVELOPE_V1: &str = "ldchat-attach-v1";

/// Hard cap for the remote delivery stage (including channel/membership repair
/// requests). The HTTP client itself is already capped at 10 s per request; this
/// bounds the whole multi-request insert so a send cannot sit for a minute.
const SEND_HTTP_TIMEOUT: Duration = Duration::from_secs(12);

/// Typed, user-facing timeout reason. The local row is always kept.
pub(crate) const SEND_TIMEOUT_MSG: &str =
    "Mesaj gönderilemedi: sunucu yanıt vermedi (zaman aşımı).";

/// How a failed delivery is persisted locally.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SendFailureKind {
    /// Transport outage: keep it in the offline queue and retry automatically.
    Queued,
    /// Server verdict or timeout: keep the local row, show the real reason.
    Failed,
}

/// True when a typed error came from one of our hard stage timeouts.
fn is_timeout_error(e: &VeilError) -> bool {
    match e {
        VeilError::Network(message) => {
            message == SEND_TIMEOUT_MSG
                || message == super::mls::MLS_SYNC_TIMEOUT_MSG
                || message.contains("zaman aşımı")
        }
        // A per-request reqwest timeout (10 s) is a timeout, not a generic
        // offline condition: it must reach the UI as a visible failure.
        VeilError::NetworkError(err) => err.is_timeout(),
        _ => false,
    }
}

/// A timeout must surface as a visible failure, not be downgraded to a silent
/// "queued" (the user would then wait forever for a retry that cannot land).
/// Everything else that is a transport outage keeps the existing queue path.
fn classify_send_failure(e: &VeilError) -> SendFailureKind {
    if is_timeout_error(e) {
        SendFailureKind::Failed
    } else if is_offline_error(e) {
        SendFailureKind::Queued
    } else {
        SendFailureKind::Failed
    }
}

/// Run one blocking stage behind a hard timeout, returning a typed error.
async fn await_stage<T, F>(stage: &'static str, budget: Duration, future: F) -> VeilResult<T>
where
    F: std::future::Future<Output = VeilResult<T>>,
{
    match tokio::time::timeout(budget, future).await {
        Ok(result) => result,
        Err(_) => {
            warn!(
                "SEND_MESSAGE_TIMEOUT stage={} timeout_ms={}",
                stage,
                budget.as_millis()
            );
            Err(VeilError::Network(SEND_TIMEOUT_MSG.into()))
        }
    }
}

/// Mark the already-persisted local row as failed and tell the UI why.
/// The row is never deleted: a failed message must stay visible and retryable.
async fn mark_local_send_failed(
    state: &AppState,
    channel_id: &Uuid,
    message_id: &Uuid,
    error: &VeilError,
) {
    {
        let db = state.db.read().await;
        if let Err(update_err) = db.update_message_status(message_id, &MessageStatus::Failed) {
            warn!(
                "Could not mark message {} failed locally: {}",
                message_id, update_err
            );
        }
    }
    let _ = state.app.emit(
        "veilanon:message-failed",
        serde_json::json!({
            "channelId": channel_id.to_string(),
            "messageId": message_id.to_string(),
            "error": error.to_string(),
        }),
    );
}

// ── DM ratchet helpers ──────────────────────────────────────────────────────

/// Deterministic root key for a 1:1 DM: HKDF over the identity-level X25519
/// shared secret, salted with the canonically-ordered user ids so both sides
/// derive identical material without any pre-key exchange round trip.
fn derive_dm_root_key(dh_shared: &[u8; 32], a: &uuid::Uuid, b: &uuid::Uuid) -> VeilResult<[u8; 32]> {
    use ring::hkdf;
    let (lo, hi) = if a < b { (a, b) } else { (b, a) };
    let mut salt = Vec::with_capacity(16 + 16 + 16);
    salt.extend_from_slice(b"veilanon-dm-v1");
    salt.extend_from_slice(lo.as_bytes());
    salt.extend_from_slice(hi.as_bytes());
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &salt).extract(dh_shared);
    let mut okm = [0u8; 32];
    prk.expand(&[b"veilanon-root"], hkdf::HKDF_SHA256)
        .map_err(|_| VeilError::KeyDerivationError)?
        .fill(&mut okm)
        .map_err(|_| VeilError::KeyDerivationError)?;
    Ok(okm)
}

fn channel_is_dm(db: &crate::db::Database, channel_id: &uuid::Uuid) -> VeilResult<bool> {
    let ct = db.channel_type_of(channel_id)?;
    Ok(matches!(ct.as_deref(), Some("dm" | "direct_message" | "directmessage")))
}

fn channel_is_e2ee(db: &crate::db::Database, channel_id: &uuid::Uuid) -> VeilResult<bool> {
    let rows = db.query_row(
        "SELECT is_e2ee FROM channels WHERE id = ?1",
        rusqlite::params![channel_id.to_string()],
        |r| r.get::<_, i64>(0),
    );
    Ok(rows.unwrap_or(0) != 0)
}

/// Serialize every read-modify-write of a DM ratchet session per channel.
///
/// Without this, `decrypt_batch` and the send path both load the same
/// `RatchetState`, each advance their own copy, and the last writer clobbers the
/// other's `send_count`/`recv_count` — the lost update that made conversations
/// stuck or replay chain indexes. MLS channels never take this lock (they use
/// `mls::channel_lock`), so there is no lock-order interaction between the two
/// subsystems: a DM channel is never also driven through the MLS path.
fn dm_session_lock(channel_id: &Uuid) -> Arc<tokio::sync::Mutex<()>> {
    static DM_LOCKS: OnceLock<StdMutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    let locks = DM_LOCKS.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut guard = locks.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    guard
        .entry(*channel_id)
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// True when `crypto_meta` is a persisted Double-Ratchet header (DM message).
fn is_dm_header_meta(meta: &str) -> bool {
    serde_json::from_str::<MessageHeader>(meta).is_ok()
}

/// Context AAD bytes for a DM message (`channel_id || sender_id`), bound into
/// v3 AES-GCM authentication alongside the Double Ratchet header fields.
fn dm_context_aad(channel_id: &Uuid, sender_id: &Uuid) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[..16].copy_from_slice(channel_id.as_bytes());
    out[16..].copy_from_slice(sender_id.as_bytes());
    out
}

/// Short human-readable key fingerprint (`XXXX-XXXX-XXXX-XXXX`) for peer key
/// change security notices. Never contains private key material.
fn short_device_key_fingerprint(public_key_hex: &str) -> String {
    use ring::digest;
    let hash = digest::digest(&digest::SHA256, public_key_hex.as_bytes());
    let hex_str = hex::encode_upper(&hash.as_ref()[..8]);
    format!(
        "{}-{}-{}-{}",
        &hex_str[0..4],
        &hex_str[4..8],
        &hex_str[8..12],
        &hex_str[12..16]
    )
}

/// Emit a visible UI security alert whenever a DM peer's device public key
/// changes so key rotations / potential MITM substitutions are never silent.
fn emit_dm_peer_key_changed(
    state: &AppState,
    channel_id: &Uuid,
    peer_id: &Uuid,
    old_public_hex: &str,
    new_public_hex: &str,
) {
    if old_public_hex.is_empty()
        || new_public_hex.is_empty()
        || old_public_hex.eq_ignore_ascii_case(new_public_hex)
    {
        return;
    }
    let old_fp = short_device_key_fingerprint(old_public_hex);
    let new_fp = short_device_key_fingerprint(new_public_hex);
    warn!(
        "DM_PEER_KEY_CHANGED channel={} peer={} old_fp={} new_fp={}",
        channel_id, peer_id, old_fp, new_fp
    );
    let _ = state.app.emit(
        "veilanon:dm-peer-key-changed",
        serde_json::json!({
            "channelId": channel_id.to_string(),
            "peerId": peer_id.to_string(),
            "oldKeyFingerprint": old_fp,
            "newKeyFingerprint": new_fp,
        }),
    );
}

/// Fetch the peer's registered device DH public key from Supabase and cache it
/// in the local profile. `None` when offline / not registered (best-effort).
async fn refresh_peer_device_key(
    state: &AppState,
    peer: &uuid::Uuid,
) -> VeilResult<Option<String>> {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return Ok(None);
    }
    let filter = format!("user_id=eq.{}&select=public_key,signing_public_key", peer);
    let rows = super::auth::select_authenticated::<serde_json::Value>(
        state,
        "devices",
        &filter,
        Some("created_at.desc"),
        Some(1),
    )
    .await;
    let Ok(rows) = rows else { return Ok(None) };
    let Some(pk) = rows
        .first()
        .and_then(|dev| dev.get("public_key"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let spk = rows
        .first()
        .and_then(|dev| dev.get("signing_public_key"))
        .and_then(|v| v.as_str());
    let db = state.db.read().await;
    let profile = db.get_profile_by_id(peer).ok().flatten();
    let uname = profile.as_ref().map(|p| p.0.as_str()).unwrap_or("");
    let disp = profile.as_ref().map(|p| p.1.as_str()).unwrap_or("");
    let av = profile.as_ref().and_then(|p| p.2.as_deref());
    if let Err(e) = db.upsert_profile(peer, uname, disp, av, Some(pk), spk, None, None, None) {
        warn!("Could not cache device key for peer {}: {}", peer, e);
    }
    Ok(Some(pk.to_string()))
}

fn resolve_peer_dh_key(cached_dh: Option<String>, remote_dh: Option<String>) -> VeilResult<String> {
    remote_dh
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
        .or_else(|| {
            cached_dh
                .map(|k| k.trim().to_string())
                .filter(|k| !k.is_empty())
        })
        .ok_or(VeilError::PeerKeyMissing)
}

/// Drop a DM ratchet session that can no longer work (wrong key pairing, stale
/// format) so the next load rebuilds it from the device keys.
async fn reset_dm_session(
    state: &AppState,
    channel_id: &uuid::Uuid,
    reason: &str,
    drop_cached_keys: bool,
) {
    let db = state.db.read().await;
    match db.delete_dm_session(channel_id) {
        Ok(()) => warn!(
            "DM_SESSION_RESET channel={} reason={} cached_keys_dropped={}",
            channel_id, reason, drop_cached_keys
        ),
        Err(e) => error!(
            "DM_SESSION_RESET_FAILED channel={} reason={} error={}",
            channel_id, reason, e
        ),
    }
    if drop_cached_keys {
        if let Err(e) = db.delete_message_keys_for_channel(channel_id) {
            warn!("Could not drop cached DM message keys for {}: {}", channel_id, e);
        }
    }
}

/// Load the persisted ratchet session for a DM channel, or establish a fresh
/// one from the device-level DH agreement. Returns (state, peer_id).
///
/// Load the persisted ratchet session for a DM channel, or establish a fresh
/// one from the device-level DH agreement. Returns `(state, peer_id,
/// persisted_updated_at)`; the last value is the compare-and-set version the
/// caller must hand back to `save_dm_session_checked` so an older in-memory
/// copy can never overwrite a newer persisted session.
///
/// A persisted session is only reused when it passes the fingerprint check:
/// same session version, established with THIS device's DH key and the peer's
/// current device DH key. Anything else (a session written by an older build,
/// or one whose header key never matched its private key) is deleted and
/// rebuilt — otherwise the broken chains are reloaded and re-saved on every
/// open and the conversation stays locked forever.
async fn load_or_create_ratchet(
    state: &AppState,
    channel_id: &uuid::Uuid,
) -> VeilResult<(RatchetState, uuid::Uuid, Option<i64>)> {
    load_or_create_ratchet_with_version(state, channel_id, false).await
}

async fn load_or_create_ratchet_with_version(
    state: &AppState,
    channel_id: &uuid::Uuid,
    use_legacy_v2: bool,
) -> VeilResult<(RatchetState, uuid::Uuid, Option<i64>)> {
    let db_key = state.get_db_key().await.ok_or(VeilError::Unauthenticated)?;
    let identity = state
        .identity
        .read()
        .await
        .clone()
        .ok_or(VeilError::Unauthenticated)?;
    let device = state
        .device_identity
        .read()
        .await
        .clone()
        .ok_or(VeilError::Unauthenticated)?;
    // Source of truth for the header key: the public half of the key that
    // actually performs DH. `identity.identity_key_public` is a DB column and
    // can be stale (never refreshed on unlock), which is what used to put a
    // non-matching key in the header while the private key stayed the device
    // one — every peer then derived a different chain and failed to decrypt.
    let own_dh_public = device.dh_public_hex();

    let loaded = {
        let db = state.db.read().await;
        db.load_dm_session(channel_id, Some(&db_key))?
    };
    if let Some((peer, json, version, updated_at)) = loaded {
        // Accept both v2 (existing legacy sessions) and v3 (current) seamlessly.
        let version_ok = version == 2 || version == crate::db::Database::DM_SESSION_VERSION;
        match serde_json::from_str::<RatchetState>(&json) {
            Ok(ratchet) if version_ok && ratchet.own_device_public.eq_ignore_ascii_case(&own_dh_public) => {
                let mut peer_pub = {
                    let db = state.db.read().await;
                    db.get_profile_dh_public(&peer)?
                };
                if peer_pub.is_none() {
                    peer_pub = refresh_peer_device_key(state, &peer).await.unwrap_or(None);
                }
                let matches = |r: &RatchetState, p: &str| r.session_matches(&own_dh_public, p);
                match peer_pub {
                    // Peer key unknown: cannot verify the remote half — keep it.
                    None => return Ok((ratchet, peer, Some(updated_at))),
                    Some(peer_pub) if matches(&ratchet, &peer_pub) => {
                        return Ok((ratchet, peer, Some(updated_at)))
                    }
                    Some(changed_pub) => {
                        // The cached peer key may be the stale one: refresh once.
                        let mut final_new_pub = changed_pub;
                        if let Ok(Some(fresh)) = refresh_peer_device_key(state, &peer).await {
                            if matches(&ratchet, &fresh) {
                                return Ok((ratchet, peer, Some(updated_at)));
                            }
                            final_new_pub = fresh;
                        }
                        emit_dm_peer_key_changed(
                            state,
                            channel_id,
                            &peer,
                            &ratchet.peer_device_public,
                            &final_new_pub,
                        );
                        reset_dm_session(state, channel_id, "peer_key_changed", false).await;
                    }
                }
            }
            Ok(_) => {
                // Key pairing changed. An old-format row's cached message keys
                // are not trustworthy either, so they go with the session.
                reset_dm_session(
                    state,
                    channel_id,
                    if version_ok { "own_key_changed" } else { "session_version" },
                    !version_ok,
                )
                .await;
            }
            Err(_) => reset_dm_session(state, channel_id, "unreadable_state", false).await,
        }
    }

    let members = {
        let db = state.db.read().await;
        db.list_channel_members(channel_id)?
    };
    let mut peer_opt = members.iter().find(|m| **m != identity.id).copied();

    if peer_opt.is_none() && config::configured("VEILANON_SUPABASE_URL") {
        let cm_filter = format!("channel_id=eq.{}", channel_id);
        let cm_rows = super::auth::select_authenticated::<serde_json::Value>(
            state,
            "channel_members",
            &cm_filter,
            None,
            Some(10),
        )
        .await
        .unwrap_or_default();
        for r in cm_rows {
            if let Some(uid_str) = r.get("user_id").and_then(|v| v.as_str()) {
                if let Ok(uid) = Uuid::parse_str(uid_str) {
                    let _ = state.db.read().await.add_channel_member(channel_id, &uid);
                    if uid != identity.id {
                        peer_opt = Some(uid);
                    }
                }
            }
        }
    }
    let peer = peer_opt.ok_or_else(|| VeilError::InvalidInput("DM channel has no peer member".into()))?;

    let cached_dh = {
        let db = state.db.read().await;
        db.get_profile_dh_public(&peer)?
    };
    let mut remote_dh = None;
    if cached_dh.as_deref().unwrap_or("").is_empty() {
        if config::configured("VEILANON_SUPABASE_URL") {
            // 1. Fetch user profile from users table (display data only).
            let u_filter = format!("id=eq.{}&select=id,username,display_name,avatar_hash", peer);
            let u_rows = super::auth::select_authenticated::<serde_json::Value>(
                state,
                "users",
                &u_filter,
                None,
                Some(1),
            )
            .await
            .unwrap_or_default();
            if let Some(u) = u_rows.first() {
                let uname = u.get("username").and_then(|v| v.as_str()).unwrap_or("");
                let disp = u.get("display_name").and_then(|v| v.as_str()).unwrap_or("");
                let av = u.get("avatar_hash").and_then(|v| v.as_str());
                let db = state.db.read().await;
                let _ = db.upsert_profile(&peer, uname, disp, av, None, None, None, None, None);
            }

            // 2. The peer's DEVICE DH public key — the only key the peer's
            //    ratchet header can carry (`devices.public_key`, never the
            //    identity/signing key or encrypted bio).
            remote_dh = refresh_peer_device_key(state, &peer).await.unwrap_or(None);
        }
    }
    let peer_dh = match resolve_peer_dh_key(cached_dh, remote_dh) {
        Ok(key) => key,
        Err(VeilError::PeerKeyMissing) => {
            info!("DM peer {} has no public key yet; message will be queued", peer);
            return Err(VeilError::PeerKeyMissing);
        }
        Err(e) => return Err(e),
    };

    let shared = device.dh_agree(&peer_dh)?;
    // Both sides must land on the same root: `derive_dm_root_key` sorts the two
    // user ids, so the argument order cannot change the result.
    debug_assert_eq!(
        derive_dm_root_key(&shared, &identity.id, &peer)?,
        derive_dm_root_key(&shared, &peer, &identity.id)?,
        "DM root key must be order-independent"
    );
    let root = derive_dm_root_key(&shared, &identity.id, &peer)?;
    // Header key and DH private key MUST belong to the same pair — the DEVICE
    // key, never the stored identity row. A peer verifies `header.dh_public`
    // against the device key it fetched for us; a mismatch triggers a bogus DH
    // ratchet and an "invalid tag" on every single message.
    let ratchet = if use_legacy_v2 {
        RatchetState::new_v2(device.dh_private_bytes(), &own_dh_public, &peer_dh, root)?
    } else {
        RatchetState::new(device.dh_private_bytes(), &own_dh_public, &peer_dh, root)?
    };
    // Persist immediately: a concurrent read must load this session instead of
    // creating a second one. The "key ready" UI event is emitted by
    // `decrypt_batch` only when a rebuild actually decrypts something — emitting
    // it here on every creation caused a sync ↔ reload feedback loop.
    let saved_at = {
        let ratchet_json =
            serde_json::to_string(&ratchet).map_err(|_| VeilError::SerializationError)?;
        let db = state.db.read().await;
        if let Err(e) = db.save_dm_session(channel_id, &peer, &ratchet_json, Some(&db_key)) {
            warn!("Could not persist new DM session for {}: {}", channel_id, e);
        }
        db.dm_session_updated_at(channel_id).unwrap_or(None)
    };
    Ok((ratchet, peer, saved_at))
}

/// Persist an advanced DM ratchet state without ever clobbering a newer one.
///
/// The per-channel async mutex already serializes in-process writers; the
/// compare-and-set inside `save_dm_session_checked` additionally protects
/// against a second app instance. A skipped write is not fatal (the ciphertext
/// was already produced and its message key cached) but it is always logged so
/// a lost update is diagnosable instead of silent.
async fn persist_dm_session(
    state: &AppState,
    channel_id: &Uuid,
    peer: &Uuid,
    ratchet: &RatchetState,
    loaded_at: Option<i64>,
    context: &'static str,
) -> VeilResult<()> {
    let db_key = state.get_db_key().await.ok_or(VeilError::Unauthenticated)?;
    let ratchet_json =
        serde_json::to_string(ratchet).map_err(|_| VeilError::SerializationError)?;
    let db = state.db.read().await;
    match db.save_dm_session_checked(channel_id, peer, &ratchet_json, Some(&db_key), loaded_at) {
        Ok(true) => Ok(()),
        Ok(false) => {
            // The row on disk is newer than the copy we advanced: it was
            // written by another writer after our load (second app instance).
            // Keep it — clobbering it would lose that writer's chain progress.
            let persisted_at = db.dm_session_updated_at(channel_id).unwrap_or(None);
            warn!(
                "DM_SESSION_SAVE_SKIPPED channel={} context={} reason=newer_persisted loaded_at={:?} persisted_at={:?} local_send_count={} local_recv_count={}",
                channel_id, context, loaded_at, persisted_at, ratchet.send_count, ratchet.recv_count
            );
            Ok(())
        }
        Err(e) => {
            warn!(
                "DM_SESSION_SAVE_FAILED channel={} context={} error={}",
                channel_id, context, e
            );
            Err(e)
        }
    }
}

/// Encrypt a message with the DM ratchet; returns (ciphertext_b64, iv_b64, header_json).
/// The send-chain message key is cached for `message_id` so this client can
/// re-read its own message without pushing it through the receiving chain.
///
/// The whole load → encrypt → save cycle sits behind the per-channel DM lock so
/// a concurrent `decrypt_batch` can never save a stale `recv_count` over the
/// freshly advanced `send_count` (and vice versa).
async fn ratchet_encrypt(
    state: &AppState,
    channel_id: &uuid::Uuid,
    message_id: &uuid::Uuid,
    plaintext: &[u8],
) -> VeilResult<(String, String, String)> {
    let lock = dm_session_lock(channel_id);
    let _guard = lock.lock().await;

    let sender_id = state
        .get_or_restore_identity()
        .await
        .map(|id| id.id)
        .ok_or(VeilError::Unauthenticated)?;
    let (mut ratchet, peer, loaded_at) = load_or_create_ratchet(state, channel_id).await?;
    let extra_aad = dm_context_aad(channel_id, &sender_id);
    let (header, ciphertext, nonce, msg_key) = ratchet.encrypt_with_aad(plaintext, &extra_aad)?;
    let header_json =
        serde_json::to_string(&header).map_err(|_| VeilError::SerializationError)?;
    let db_key = state.get_db_key().await;
    if let Some(ref key) = db_key {
        let db = state.db.read().await;
        if let Err(e) = db.save_message_key(message_id, &msg_key, Some(key)) {
            // Non-fatal: the message is still sent; only local history re-read
            // of this message degrades to a "locked" placeholder.
            warn!("Could not cache DM message key for {}: {}", message_id, e);
        }
    }
    persist_dm_session(state, channel_id, &peer, &ratchet, loaded_at, "encrypt").await?;
    Ok((B64.encode(&ciphertext), B64.encode(&nonce), header_json))
}

fn decrypt_dm_cached_payload(key: &[u8; 32], msg: &Message, ct: &[u8], nonce: &[u8]) -> VeilResult<Vec<u8>> {
    if let Some(header) = msg
        .crypto_meta
        .as_deref()
        .and_then(|meta| serde_json::from_str::<MessageHeader>(meta).ok())
    {
        if header.proto_version.unwrap_or(2) >= 3 {
            let extra_aad = dm_context_aad(&msg.channel_id, &msg.sender_id);
            let aad = crate::crypto::ratchet::build_header_aad(&header, &extra_aad);
            return crate::crypto::decrypt_aes_gcm_with_aad(key, ct, nonce, &aad);
        }
    }
    decrypt_aes_gcm(key, ct, nonce)
}

/// Decrypt a message from the locally cached per-message key only.
/// Used for our OWN messages: the send chain key was cached at send time, and
/// running them through `RatchetState::decrypt` would advance the RECEIVING
/// chain (`chain_key_recv`/`recv_count`), desyncing every later incoming
/// message from the peer.
fn decrypt_with_cached_key(
    db: &crate::db::Database,
    db_key: &[u8; 32],
    msg: &Message,
) -> Option<String> {
    let key = db.get_message_key(&msg.id, Some(db_key)).ok().flatten()?;
    let ct = B64.decode(&msg.ciphertext).ok()?;
    let nonce = B64.decode(&msg.iv).ok()?;
    let plaintext = decrypt_dm_cached_payload(&key, msg, &ct, &nonce).ok()?;
    String::from_utf8(plaintext).ok()
}

/// Decrypt one message through a loaded ratchet session (may advance chains).
/// Returns `(plaintext, ratchet_mutated)` where `ratchet_mutated` is `true`
/// whenever `ratchet.decrypt_with_aad` ran (consuming a `skipped_key`,
/// opening a DM edit with an advanced header, or advancing the live receive
/// chain) and `false` when the cached per-message key opened it without
/// touching `RatchetState`.
/// `Err(reason)` carries the real failure for `DM_DECRYPT_FAILED` logging.
fn ratchet_decrypt(
    db: &crate::db::Database,
    db_key: &[u8; 32],
    ratchet: &mut RatchetState,
    msg: &Message,
) -> Result<(String, bool), String> {
    let b64 = |s: &str| B64.decode(s).map_err(|e| format!("bad_base64:{e}"));
    if let Ok(Some(key)) = db.get_message_key(&msg.id, Some(db_key)) {
        let ct = b64(&msg.ciphertext)?;
        let nonce = b64(&msg.iv)?;
        match decrypt_dm_cached_payload(&key, msg, &ct, &nonce) {
            Ok(plaintext) => {
                let text = String::from_utf8(plaintext).map_err(|_| "bad_utf8".to_string())?;
                return Ok((text, false));
            }
            // A cached key that no longer opens its message must not shadow the
            // ratchet forever: drop it and fall through to a live attempt.
            Err(e) => {
                let _ = db.delete_message_key(&msg.id);
                debug!("Dropped stale cached DM key for {}: {}", msg.id, e);
            }
        }
    }

    let meta = msg.crypto_meta.as_deref().ok_or("missing_header")?;
    let header: MessageHeader =
        serde_json::from_str(meta).map_err(|e| format!("bad_header:{e}"))?;
    let ct = b64(&msg.ciphertext)?;
    let nonce = b64(&msg.iv)?;
    let extra_aad = dm_context_aad(&msg.channel_id, &msg.sender_id);
    let (plaintext, msg_key) = ratchet
        .decrypt_with_aad(&header, &ct, &nonce, &extra_aad)
        .map_err(|e| e.to_string())?;
    let _ = db.save_message_key(&msg.id, &msg_key, Some(db_key));
    let text = String::from_utf8(plaintext).map_err(|_| "bad_utf8".to_string())?;
    Ok((text, true))
}

/// True when a message's ratchet counter sits behind the live session's receive
/// counter **on the same DH chain**. Returns `(header_count, recv_count)` for
/// logging. A different `dh_public` is a NEW receive chain — the live decrypt
/// must (and can) ratchet into it — so it is never "behind". Being behind alone
/// is not a reason to reset the session either: the message may still decrypt
/// from the cached `message_keys` row or from `skipped_keys` (checked by
/// [`dm_key_available`] before any decision is taken).
fn ratchet_header_behind(
    msg: &Message,
    ratchet: Option<&(RatchetState, uuid::Uuid, Option<i64>)>,
) -> Option<(u32, u32)> {
    let (state, _, _) = ratchet?;
    let header = msg
        .crypto_meta
        .as_deref()
        .and_then(|meta| serde_json::from_str::<MessageHeader>(meta).ok())?;
    if header.dh_public != state.remote_dh_public {
        return None;
    }
    if header.message_count >= state.recv_count {
        return None;
    }
    Some((header.message_count, state.recv_count))
}

/// True when a DM message can be opened without feeding it to the live
/// receiving chain: a per-message key is cached in `message_keys`, or the
/// session already derived its key into `skipped_keys` (out-of-order delivery).
///
/// The skipped-key format mirrors `crypto::ratchet::skipped_key`
/// (`"{dh_public}:{message_count}"`), which is private to that module.
fn dm_key_available(
    db: &crate::db::Database,
    db_key: &[u8; 32],
    msg: &Message,
    ratchet: Option<&(RatchetState, uuid::Uuid, Option<i64>)>,
) -> bool {
    if db.get_message_key(&msg.id, Some(db_key)).ok().flatten().is_some() {
        return true;
    }
    let Some(header) = msg
        .crypto_meta
        .as_deref()
        .and_then(|meta| serde_json::from_str::<MessageHeader>(meta).ok())
    else {
        return false;
    };
    let Some((state, _, _)) = ratchet else { return false };
    state
        .skipped_keys
        .contains_key(&format!("{}:{}", header.dh_public, header.message_count))
}

/// Why one DM message could not be decrypted. Only `Live` failures (a message
/// that the live chain should have been able to decrypt) justify rebuilding the
/// session; `Behind` rows simply predate the session and must never reset it.
#[derive(Debug)]
enum DmFailureKind {
    Behind,
    Live(String),
}

/// Decide whether a failed DM decrypt justifies dropping and rebuilding the
/// ratchet session. Resetting is destructive (it restarts both chains from the
/// device keys), so only a failure the live session was expected to open may
/// trigger it:
/// - `same_chain` and not behind: the next in-chain message failed to open.
/// - `peer_restart`: a device-key first row (count/prev 0), exactly what a
///   rebuild can match.
///
/// Everything else (old/foreign chain history, a counter behind the receive
/// window, a stale cached key) is not fixable by a rebuild.
fn dm_failure_needs_rebuild(
    behind: Option<(u32, u32)>,
    same_chain: bool,
    peer_restart: bool,
) -> bool {
    behind.is_none() && (same_chain || peer_restart)
}

/// True when a foreign DH header looks like the first message from a peer that
/// rotated its device key (e.g. `recover_identity` / new device passphrase).
fn is_foreign_restart_candidate(header: &MessageHeader, state: &RatchetState) -> bool {
    header.message_count == 0
        && header.prev_chain_count == 0
        && !header.dh_public.eq_ignore_ascii_case(&state.peer_device_public)
}

/// True when a behind message sits on the initial peer device DH chain (count/prev 0
/// origin) and may be decrypted non-destructively via a fresh initial-chain probe
/// after a DB wipe or multi-device restart without disturbing the live ratchet.
fn can_attempt_initial_chain_recovery(header: &MessageHeader, state: &RatchetState) -> bool {
    header.prev_chain_count == 0
        && header.message_count <= 32
        && header.message_count < state.recv_count
        && header.dh_public.eq_ignore_ascii_case(&state.peer_device_public)
}

fn try_initial_chain_recovery_decrypt(
    db: &crate::db::Database,
    db_key: &[u8; 32],
    device: &crate::crypto::identity::DeviceIdentity,
    own_id: &uuid::Uuid,
    peer_id: &uuid::Uuid,
    state: &RatchetState,
    msg: &Message,
) -> Option<String> {
    let header = msg
        .crypto_meta
        .as_deref()
        .and_then(|meta| serde_json::from_str::<MessageHeader>(meta).ok())?;
    if !can_attempt_initial_chain_recovery(&header, state) {
        return None;
    }
    let shared = device.dh_agree(&state.peer_device_public).ok()?;
    let root = derive_dm_root_key(&shared, own_id, peer_id).ok()?;
    let mut probe = if header.proto_version.unwrap_or(2) >= 3 {
        RatchetState::new(
            device.dh_private_bytes(),
            &device.dh_public_hex(),
            &state.peer_device_public,
            root,
        )
        .ok()?
    } else {
        RatchetState::new_v2(
            device.dh_private_bytes(),
            &device.dh_public_hex(),
            &state.peer_device_public,
            root,
        )
        .ok()?
    };
    ratchet_decrypt(db, db_key, &mut probe, msg)
        .ok()
        .map(|(plaintext, _)| plaintext)
}

/// Decide whether a failing DM rebuild may fall back to a v2 `RatchetState`
/// for interoperability with a peer still running v2 (or holding a persisted v2
/// session).
///
/// Security invariant: once a v3 session has verified at least one v3 message
/// (`recv_count > 0`), downgrade to v2 is ALWAYS refused. Controlled v2
/// compatibility is allowed ONLY while `recv_count == 0` AND every failing
/// message in the batch carries a legacy v2 header (`proto_version < 3`).
fn should_fallback_rebuild_to_v2(failed_messages: &[&Message], current_state: &RatchetState) -> bool {
    if current_state.version >= 3 && current_state.recv_count > 0 {
        return false;
    }
    if failed_messages.is_empty() {
        return false;
    }
    let mut saw_v2 = false;
    for msg in failed_messages {
        let Some(meta) = msg.crypto_meta.as_deref() else {
            return false;
        };
        let Ok(header) = serde_json::from_str::<MessageHeader>(meta) else {
            return false;
        };
        if header.proto_version.unwrap_or(2) >= 3 {
            return false;
        }
        saw_v2 = true;
    }
    saw_v2
}

fn populate_attachment_names(
    db: &crate::db::Database,
    db_key: Option<&[u8; 32]>,
    attachments: &mut [AttachmentRef],
) {
    for attachment in attachments {
        attachment.content_key_ciphertext = None;
        if attachment.file_name.is_none() {
            attachment.file_name =
                super::files::stored_attachment_name(db, db_key, &attachment.file_id.to_string());
        }
    }
}

fn response_from_message(msg: &Message, content: String, sender: SenderInfo) -> MessageResponse {    MessageResponse {
        id: msg.id.to_string(),
        channel_id: msg.channel_id.to_string(),
        sender_id: msg.sender_id.to_string(),
        sender_name: sender.name,
        sender_avatar_hash: sender.avatar_hash,
        sender_role_color: sender.role_color,
        author_is_bot: sender.is_bot,
        sender_total_game_seconds: sender.total_game_seconds,
        sender_total_music_seconds: sender.total_music_seconds,
        sender_show_activity_badges: sender.show_activity_badges,
        sender_unique_games_count: sender.unique_games_count,
        sender_unique_artists_count: sender.unique_artists_count,
        content: Some(content),
        embed: None,
        components: None,
        message_type: format!("{:?}", msg.message_type).to_lowercase(),
        status: format!("{:?}", msg.status).to_lowercase(),
        reply_to_id: msg.reply_to_id.map(|id| id.to_string()),
        pinned: msg.pinned,
        reactions: msg.reactions.clone(),
        attachments: {
            let mut attachments = sanitize_local_attachments(&msg.attachments);
            for attachment in &mut attachments {
                if attachment.file_name.is_none() {
                    attachment.file_name = super::files::cached_attachment_name(&attachment.file_id.to_string());
                }
            }
            attachments
        },
        edited_at: msg.edited_at.map(|dt| dt.timestamp()),
        created_at: msg.created_at.timestamp(),
        deleted_at: msg.deleted_at.map(|dt| dt.timestamp()),
        disappears_at: msg.disappears_at.map(|dt| dt.timestamp()),
    }
}

/// Sender display metadata attached to every message response — lets the UI
/// render real names/avatars and role colors without extra IPC round-trips.
#[derive(Default, Clone)]
pub struct SenderInfo {
    pub name: Option<String>,
    pub avatar_hash: Option<String>,
    pub role_color: Option<String>,
    /// Cached `users.is_bot` state: the UI renders the BOT badge/embed with it.
    pub is_bot: bool,
    pub total_game_seconds: i64,
    pub total_music_seconds: i64,
    pub show_activity_badges: bool,
    pub unique_games_count: i64,
    pub unique_artists_count: i64,
}

/// Preloaded per-channel member + role-color maps so resolving senders for a
/// 50-message batch runs O(1) lookups instead of re-querying `list_space_members`
/// and `list_roles` for every distinct sender.
struct SenderResolutionContext {
    members: HashMap<Uuid, crate::db::channels::MemberRow>,
    role_colors: HashMap<Uuid, String>,
}

impl SenderResolutionContext {
    fn for_channel(db: &crate::db::Database, channel_id: &Uuid) -> Self {
        let mut members = HashMap::new();
        let mut role_colors = HashMap::new();
        if let Ok(Some(channel)) = db.get_channel(channel_id, None) {
            if let Some(space_id) = channel.space_id {
                if let Ok(space_members) = db.list_space_members(&space_id) {
                    members.reserve(space_members.len());
                    for m in space_members {
                        members.insert(m.user_id, m);
                    }
                }
                if let Ok(roles) = db.list_roles(&space_id) {
                    for r in roles {
                        if let Some(color) = r.color {
                            if !color.is_empty() {
                                role_colors.insert(r.id, color);
                            }
                        }
                    }
                }
            }
        }
        Self { members, role_colors }
    }
}

fn resolve_sender_info_with_ctx(
    db: &crate::db::Database,
    ctx: &SenderResolutionContext,
    sender_id: &Uuid,
    identity: Option<&crate::models::user::Identity>,
) -> SenderInfo {
    let mut info = SenderInfo::default();
    info.is_bot = db.profile_is_bot(sender_id);
    let is_self = identity.map(|i| i.id == *sender_id).unwrap_or(false);
    if !info.is_bot {
        let (bg, bm, bshow) = db.get_profile_activity_badges(sender_id);
        let (ug, ua) = db.get_profile_discovery_counts(sender_id);
        info.show_activity_badges = bshow;
        if is_self || bshow {
            info.total_game_seconds = bg;
            info.total_music_seconds = bm;
            info.unique_games_count = ug;
            info.unique_artists_count = ua;
        }
    }
    if let Some(identity) = identity {
        if identity.id == *sender_id {
            info.name = Some(identity.display_name.clone());
            info.avatar_hash = identity.avatar_hash.clone();
            if !info.is_bot {
                info.total_game_seconds = info.total_game_seconds.max(identity.total_game_seconds.max(0));
                info.total_music_seconds = info.total_music_seconds.max(identity.total_music_seconds.max(0));
                info.show_activity_badges = identity.show_activity_badges;
                info.unique_games_count = info.unique_games_count.max(identity.unique_games_count.max(0));
                info.unique_artists_count = info.unique_artists_count.max(identity.unique_artists_count.max(0));
            }
        }
    }
    if info.name.is_none() {
        if let Ok(Some((_, display_name, avatar_hash, _, _))) = db.get_profile_by_id(sender_id) {
            info.name = Some(display_name);
            info.avatar_hash = avatar_hash;
        }
    }
    if let Some(member) = ctx.members.get(sender_id) {
        if info.name.is_none() && !member.display_name.is_empty() {
            info.name = Some(member.display_name.clone());
        } else if info.name.is_none() && !member.username.is_empty() {
            info.name = Some(member.username.clone());
        }
        if info.avatar_hash.is_none() && member.avatar_hash.is_some() {
            info.avatar_hash = member.avatar_hash.clone();
        }
        for role_id in &member.role_ids {
            if let Some(color) = ctx.role_colors.get(role_id) {
                info.role_color = Some(color.clone());
                break;
            }
        }
    }
    info
}

/// Resolve a sender's display name, avatar and (in space channels) their
/// highest-coloured role for the channel's space. Best-effort: any missing
/// piece falls back to None and the UI renders the sender id.
fn resolve_sender_info(
    db: &crate::db::Database,
    channel_id: &Uuid,
    sender_id: &Uuid,
    identity: Option<&crate::models::user::Identity>,
) -> SenderInfo {
    let ctx = SenderResolutionContext::for_channel(db, channel_id);
    resolve_sender_info_with_ctx(db, &ctx, sender_id, identity)
}

/// Decrypt a message batch, advancing/persisting the DM ratchet when the
/// channel is a 1:1 DM. Messages that cannot be decrypted are NEVER skipped
/// silently: each one is retried once behind a key refresh and, if it still
/// fails, returned as a `locked` placeholder — persisted with `status = locked`
/// so a later sync retries it once the key/session arrives.
///
/// Ordering: the batch is decrypted **oldest-first**. `get_messages` returns
/// DESC (and the sync adds older locked retries after the fresh rows), and
/// feeding the newest header into a sequential receiving chain first is what
/// pushed the whole gap into `skipped_keys` and made the session look "reset"
/// on every channel open.
///
/// Failure handling: a row that predates the live chain (`Behind`) or whose key
/// is already cached in `message_keys`/`skipped_keys` is never a reason to reset
/// the session. Only a live in-chain authentication failure triggers exactly one
/// rebuild (after re-fetching the peer device key). Local-only rows
/// (`failed`/`queued`/`waiting_key`/`sending`) keep their status instead of
/// being rewritten as `locked`, so a failed send stays visible and retryable.
async fn decrypt_batch(
    state: &AppState,
    channel_id: &uuid::Uuid,
    messages: Vec<Message>,
) -> VeilResult<Vec<MessageResponse>> {
    decrypt_batch_tracked(state, channel_id, messages)
        .await
        .map(|(responses, _)| responses)
}

async fn decrypt_batch_tracked(
    state: &AppState,
    channel_id: &uuid::Uuid,
    mut messages: Vec<Message>,
) -> VeilResult<(Vec<MessageResponse>, Vec<String>)> {
    // Sequential ratchet chains must be fed oldest-first. `created_at` only has
    // second granularity locally, so same-second rows of one DH chain are
    // ordered by their ratchet counter instead of by random uuid.
    let header_of = |msg: &Message| {
        msg.crypto_meta
            .as_deref()
            .and_then(|meta| serde_json::from_str::<MessageHeader>(meta).ok())
    };
    messages.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| match (header_of(a), header_of(b)) {
                (Some(ah), Some(bh)) if ah.dh_public == bh.dh_public => {
                    ah.message_count.cmp(&bh.message_count)
                }
                _ => std::cmp::Ordering::Equal,
            })
            .then_with(|| a.id.cmp(&b.id))
    });

    let db_key = state.get_db_key().await.ok_or(VeilError::Unauthenticated)?;
    let identity = state.get_or_restore_identity().await.clone();
    let self_id = identity.as_ref().map(|i| i.id);
    let device_opt = state.device_identity.read().await.clone();

    let (is_dm, is_e2ee) = {
        let db = state.db.read().await;
        let mut is_dm = channel_is_dm(&db, channel_id)?;
        if !is_dm && messages.iter().any(|m| m.crypto_meta.as_deref().map(|s| s.contains("dh_public")).unwrap_or(false)) {
            is_dm = true;
        }
        let is_e2ee = !is_dm && channel_is_e2ee(&db, channel_id)?;
        (is_dm, is_e2ee)
    };

    // Key readiness before decryption: without a live Supabase session the peer
    // device key / MLS welcome lookups 401 and look like "no key yet".
    if (is_dm || is_e2ee) && config::configured("VEILANON_SUPABASE_URL") {
        super::auth::ensure_supabase_session(state).await;
    }

    // One read-modify-write of the DM ratchet at a time, per channel. Without
    // this the send path and this decryptor each loaded, advanced and saved
    // their own copy, so one side's `send_count`/`recv_count` was lost.
    // MLS channels use `mls::channel_lock` instead and never take this one, so
    // the two lock families cannot deadlock against each other.
    let _dm_guard = if is_dm {
        Some(dm_session_lock(channel_id).lock_owned().await)
    } else {
        None
    };

    let mut ratchet: Option<(RatchetState, uuid::Uuid, Option<i64>)> = None;
    let mut mls_decrypted: Option<std::collections::HashMap<Uuid, String>> = None;
    if is_dm {
        match load_or_create_ratchet(state, channel_id).await {
            Ok(pair) => ratchet = Some(pair),
            Err(e) => warn!(
                "DM key unavailable while reading channel {}: {} (messages stay locked)",
                channel_id, e
            ),
        }
    } else if is_e2ee {
        match super::mls::decrypt_channel_messages(state, channel_id, &messages).await {
            Ok(map) => mls_decrypted = Some(map),
            Err(e) => error!("MLS decryption failed for channel {}: {}", channel_id, e),
        }
    }

    // Peer messages that could not be decrypted, with the reason class. Only
    // `Live` failures (the live chain should have opened them) may rebuild.
    let mut dm_failures: Vec<(usize, DmFailureKind)> = Vec::new();
    let mut foreign_restart_candidates: Vec<(usize, String)> = Vec::new();
    let mut ratchet_advanced = false;
    let mut decrypted: Vec<Option<String>> = Vec::with_capacity(messages.len());
    // Parallel to `decrypted`: a bot/plaintext row must never be treated as a
    // decrypt failure (no `locked`/`waiting_key`), even when its text is empty
    // and only an embed will be rendered.
    let mut plaintext_rows: Vec<bool> = Vec::with_capacity(messages.len());
    let mut bot_cache: HashMap<Uuid, bool> = HashMap::new();
    {
        let db_guard = state.db.read().await;
        for (idx, msg) in messages.iter().enumerate() {
            let sender_is_bot = *bot_cache
                .entry(msg.sender_id)
                .or_insert_with(|| db_guard.profile_is_bot(&msg.sender_id));
            let plaintext = is_plaintext_message(msg, sender_is_bot);
            plaintext_rows.push(plaintext);
            if plaintext {
                // A bot row is terminal `sent`: fix a stale locked/waiting row
                // persisted by an older build before it can reach the UI.
                if matches!(
                    msg.status,
                    MessageStatus::Locked
                        | MessageStatus::WaitingKey
                        | MessageStatus::Sending
                        | MessageStatus::Queued
                        | MessageStatus::Failed
                ) {
                    let _ = db_guard.update_message_status(&msg.id, &MessageStatus::Sent);
                }
                decrypted.push(msg.content.clone());
                continue;
            }
            // Own DM messages are read from the cached send key only — pushing
            // them through the ratchet would advance the receiving chain.
            let own = Some(msg.sender_id) == self_id;
            let content = if is_dm {
                if own {
                    decrypt_with_cached_key(&db_guard, &db_key, msg)
                } else {
                    let behind = ratchet_header_behind(msg, ratchet.as_ref());
                    let header = header_of(msg);
                    let same_chain = match (ratchet.as_ref(), &header) {
                        (Some((state, _, _)), Some(h)) => h.dh_public == state.remote_dh_public,
                        _ => false,
                    };
                    // A peer that re-created its session sends its first row
                    // with its device key, count 0 and prev 0 — exactly what a
                    // rebuild from the device keys can match. Any other foreign
                    // chain is history we cannot derive and must not reset.
                    let peer_restart = match (ratchet.as_ref(), &header) {
                        (Some((state, _, _)), Some(h)) => {
                            h.message_count == 0
                                && h.prev_chain_count == 0
                                && h.dh_public.eq_ignore_ascii_case(&state.peer_device_public)
                        }
                        _ => false,
                    };
                    // A cached per-message key or a derived skipped key makes
                    // the row readable even when its counter is behind: check
                    // those BEFORE treating it as un-decryptable.
                    let key_available =
                        dm_key_available(&db_guard, &db_key, msg, ratchet.as_ref());
                    if let (Some((header_count, recv_count)), false) = (behind, key_available) {
                        // Before classifying as permanently `Behind`, test whether
                        // this sits on the initial device-key chain (e.g. peer DB
                        // wipe / second device replay) using a non-destructive probe.
                        let recovered_initial = match (ratchet.as_ref(), device_opt.as_ref(), self_id) {
                            (Some((r, peer_id, _)), Some(dev), Some(own_uid)) => {
                                try_initial_chain_recovery_decrypt(
                                    &db_guard, &db_key, dev, &own_uid, peer_id, r, msg,
                                )
                            }
                            _ => None,
                        };
                        if let Some(plaintext) = recovered_initial {
                            Some(plaintext)
                        } else {
                            // No cached/skipped key and the live chain moved past
                            // this counter: the row predates the session. Keep the
                            // session exactly as it is (no reset, no counter bump).
                            debug!(
                                "DM_DECRYPT_BEHIND channel={} message={} header_count={} recv_count={} action=keep_session",
                                channel_id, msg.id, header_count, recv_count
                            );
                            dm_failures.push((idx, DmFailureKind::Behind));
                            None
                        }
                    } else {
                        match ratchet.as_mut() {
                            Some((r, _, _)) => match ratchet_decrypt(&db_guard, &db_key, r, msg) {
                                Ok((plaintext, mutated)) => {
                                    // Persist whenever the ratchet state actually changed:
                                    // live chain advancement, DM edit re-decryption, OR
                                    // skipped_keys consumption.
                                    if mutated {
                                        ratchet_advanced = true;
                                    }
                                    Some(plaintext)
                                }
                                Err(reason) => {
                                    // Rebuild only when the live session is
                                    // genuinely expected to open this row:
                                    // - same DH chain, counter not behind, or
                                    // - a peer session restart (device-key first
                                    //   row with count/prev 0).
                                    // If a foreign count=0/prev=0 header arrived, it may
                                    // reflect a peer DH key rotation — record it so we
                                    // can verify against Supabase `devices` below.
                                    if !dm_failure_needs_rebuild(behind, same_chain, peer_restart) {
                                        if behind.is_none() {
                                            if let Some(ref h) = header {
                                                if is_foreign_restart_candidate(h, r) {
                                                    foreign_restart_candidates
                                                        .push((idx, h.dh_public.clone()));
                                                }
                                            }
                                        }
                                        debug!(
                                            "DM_DECRYPT_BEHIND channel={} message={} reason={} same_chain={} peer_restart={} action=keep_session",
                                            channel_id, msg.id, reason, same_chain, peer_restart
                                        );
                                        dm_failures.push((idx, DmFailureKind::Behind));
                                    } else {
                                        error!(
                                            "DM_DECRYPT_FAILED channel={} message={} reason={}",
                                            channel_id, msg.id, reason
                                        );
                                        dm_failures.push((idx, DmFailureKind::Live(reason)));
                                    }
                                    None
                                }
                            },
                            None => None,
                        }
                    }
                }
            } else if is_e2ee {
                mls_decrypted.as_mut().and_then(|map| map.remove(&msg.id))
            } else {
                decrypt_message_content(&db_key, msg)
            };
            decrypted.push(content);
        }
    }

    let failed_idx: Vec<usize> = decrypted
        .iter()
        .enumerate()
        .filter(|(_, c)| c.is_none())
        .map(|(i, _)| i)
        .collect();

    // Retry once behind a real key refresh: the DM session is dropped and rebuilt
    // from the device keys after re-fetching the peer's device key (the old code
    // re-loaded the same broken row, so the retry could never succeed); for MLS a
    // fresh handshake sync may consume a Welcome or apply pending Commits that
    // arrived after the first attempt.
    let mut session_rebuilt = false;
    // Set when the persisted session was dropped because it could not decrypt
    // an in-chain message. If the rebuild then fails, the old in-memory state
    // must NOT be written back (that would re-poison the conversation).
    let mut session_reset = false;
    let mut recovered_after_rebuild = 0usize;
    if is_dm {
        let mut live_failed: Vec<usize> = dm_failures
            .iter()
            .filter_map(|(idx, kind)| matches!(kind, DmFailureKind::Live(_)).then_some(*idx))
            .collect();
        // If no same-chain failure occurred yet, check whether a foreign count=0/prev=0
        // row matches the peer's newly rotated Supabase `devices` DH key.
        if !foreign_restart_candidates.is_empty() {
            if let Some((old_peer_pk, peer)) = ratchet
                .as_ref()
                .map(|(r, peer, _)| (r.peer_device_public.clone(), *peer))
            {
                if let Ok(Some(fresh_pk)) = refresh_peer_device_key(state, &peer).await {
                    let mut matched_new_key = false;
                    for (idx, cand_pk) in &foreign_restart_candidates {
                        if cand_pk.eq_ignore_ascii_case(&fresh_pk) && !live_failed.contains(idx) {
                            live_failed.push(*idx);
                            matched_new_key = true;
                        }
                    }
                    if matched_new_key {
                        emit_dm_peer_key_changed(state, channel_id, &peer, &old_peer_pk, &fresh_pk);
                    }
                }
            }
        }
        // Only a live in-chain failure (or confirmed peer key rotation) justifies a rebuild.
        if !live_failed.is_empty() {
            if let Some((current_ratchet, peer)) = ratchet.as_ref().map(|(r, peer, _)| (r, *peer)) {
                let failed_msgs: Vec<&Message> = live_failed.iter().map(|idx| &messages[*idx]).collect();
                let fallback_to_v2 = should_fallback_rebuild_to_v2(&failed_msgs, current_ratchet);
                let reasons: Vec<&str> = dm_failures
                    .iter()
                    .filter_map(|(_, kind)| match kind {
                        DmFailureKind::Live(reason) => Some(reason.as_str()),
                        DmFailureKind::Behind => None,
                    })
                    .collect();
                warn!(
                    "DM_SESSION_REBUILD channel={} peer={} live_failures={} behind_failures={} fallback_v2={} reasons={:?}",
                    channel_id,
                    peer,
                    live_failed.len(),
                    dm_failures.len() - live_failed.len(),
                    fallback_to_v2,
                    reasons
                );
                let _ = refresh_peer_device_key(state, &peer).await;
                reset_dm_session(state, channel_id, "decrypt_auth_failed", false).await;
                session_reset = true;
                if let Ok((mut fresh, _, fresh_at)) =
                    load_or_create_ratchet_with_version(state, channel_id, fallback_to_v2).await
                {
                    session_rebuilt = true;
                    {
                        let db_guard = state.db.read().await;
                        for idx in &live_failed {
                            let msg = &messages[*idx];
                            match ratchet_decrypt(&db_guard, &db_key, &mut fresh, msg) {
                                Ok((content, _)) => {
                                    decrypted[*idx] = Some(content);
                                    recovered_after_rebuild += 1;
                                }
                                Err(reason) => error!(
                                    "DM_DECRYPT_FAILED channel={} message={} reason={} attempt=rebuild",
                                    channel_id, msg.id, reason
                                ),
                            }
                        }
                    }
                    // Persist the rebuilt session so the retried messages and any
                    // later ones stay readable. Messages that still fail keep
                    // their retryable status and are retried on the next sync.
                    if let Err(e) =
                        persist_dm_session(state, channel_id, &peer, &fresh, fresh_at, "decrypt_rebuild")
                            .await
                    {
                        warn!(
                            "Could not persist rebuilt DM session for {}: {}",
                            channel_id, e
                        );
                    }
                    // Only a real recovery means "the peer key just became
                    // usable": pending DMs can flush and locked rows can be
                    // retried by the UI. Emitting on every rebuild (even when
                    // zero messages decrypted) caused an infinite
                    // sync → dm-key-ready → reload loop.
                    if recovered_after_rebuild > 0 {
                        info!(
                            "DM_KEY_READY channel={} peer={} recovered={}",
                            channel_id, peer, recovered_after_rebuild
                        );
                        let _ = state.app.emit(
                            "veilanon:dm-key-ready",
                            serde_json::json!({
                                "channelId": channel_id.to_string(),
                                "peerId": peer.to_string(),
                                "recovered": recovered_after_rebuild,
                            }),
                        );
                    }
                }
            }
        }
    } else if is_e2ee && !failed_idx.is_empty() {
        if let Err(e) = super::mls::sync_channel_with_timeout(state, channel_id).await {
            warn!("MLS retry sync failed for channel {}: {}", channel_id, e);
        }
        if let Ok(map) = super::mls::decrypt_channel_messages(state, channel_id, &messages).await {
            for idx in &failed_idx {
                if let Some(content) = map.get(&messages[*idx].id) {
                    decrypted[*idx] = Some(content.clone());
                }
            }
        }
    }

    let mut responses = Vec::with_capacity(messages.len());
    let mut newly_unlocked_ids: Vec<String> = Vec::new();
    let mut pending_persist: Vec<(
        String,
        String,
        String,
        i64,
        Vec<u8>,
        Vec<u8>,
        Option<String>,
        Option<String>,
    )> = Vec::new();
    let db_guard = state.db.read().await;
    let sender_ctx = SenderResolutionContext::for_channel(&db_guard, channel_id);
    let mut sender_cache: std::collections::HashMap<Uuid, SenderInfo> = std::collections::HashMap::new();
    for (i, msg) in messages.iter().enumerate() {
        let content_str = decrypted[i].take().map(|raw| {
            match unpack_envelope(&raw) {
                Some((text, keys)) => {
                    for (file_id, key, nonce, file_name) in keys {
                        super::files::cache_attachment_key(&file_id.to_string(), key.clone(), nonce.clone());
                        if let Some(ref name) = file_name {
                            super::files::cache_attachment_name(&file_id.to_string(), name);
                        }
                        if let Some(att) = msg.attachments.iter().find(|a| a.file_id == file_id) {
                            pending_persist.push((
                                file_id.to_string(),
                                msg.channel_id.to_string(),
                                att.r2_key.clone(),
                                att.size_bytes as i64,
                                key,
                                nonce,
                                file_name,
                                att.mime_type_hint.clone(),
                            ));
                        }
                    }
                    text
                }
                None => raw,
            }
        });
        let is_plaintext = plaintext_rows.get(i).copied().unwrap_or(false);
        let locked = !is_plaintext && content_str.is_none();
        // Local-only rows must never be rewritten as `locked` placeholders: a
        // failed send stays failed (retryable) and queued/waiting rows keep
        // their state. Only server-confirmed rows may become locked.
        let local_only = matches!(
            msg.status,
            MessageStatus::Failed
                | MessageStatus::Queued
                | MessageStatus::WaitingKey
                | MessageStatus::Sending
        ) && !is_plaintext;
        if is_plaintext {
            debug!(
                "MESSAGE_PLAINTEXT channel={} message={} sender={} action=render_content_without_decrypt",
                channel_id, msg.id, msg.sender_id
            );
        } else if locked {
            if local_only {
                debug!(
                    "Message {} in channel {} could not be decrypted but is local-only (status={:?}); keeping it retryable",
                    msg.id, channel_id, msg.status
                );
            } else {
                error!(
                    "Message {} in channel {} could not be decrypted ({}); showing locked placeholder",
                    msg.id,
                    channel_id,
                    if is_dm { "dm-ratchet" } else if is_e2ee { "mls" } else { "channel-key" }
                );
                // Persist the marker so `sync_messages` retries this row once the
                // key/session becomes available instead of skipping it as "already
                // present".
                let _ = db_guard.update_message_status(&msg.id, &MessageStatus::Locked);
            }
        } else if msg.status == MessageStatus::Locked {
            let _ = db_guard.update_message_status(&msg.id, &MessageStatus::Sent);
            newly_unlocked_ids.push(msg.id.to_string());
        }
        let sender = sender_cache
            .entry(msg.sender_id)
            .or_insert_with(|| {
                resolve_sender_info_with_ctx(&db_guard, &sender_ctx, &msg.sender_id, identity.as_ref())
            })
            .clone();
        let sender_is_bot = sender.is_bot;
        let mut response = response_from_message(msg, content_str.clone().unwrap_or_default(), sender);
        populate_attachment_names(&db_guard, Some(&db_key), &mut response.attachments);
        if is_plaintext {
            // Only verified bot accounts may display the BOT badge or rich bot
            // embeds/interactive components; unverified plaintext rows never get
            // promoted to `author_is_bot = true`.
            let verified_bot = sender_is_bot || db_guard.profile_is_bot(&msg.sender_id);
            response.status = "sent".to_string();
            response.author_is_bot = verified_bot;
            response.content = content_str;
            if verified_bot {
                let (embed, components) = db_guard
                    .get_message_bot_payload(&msg.id)
                    .unwrap_or((None, None));
                response.embed = parse_stored_json(embed);
                response.components = parse_stored_json(components);
            }
        } else if locked {
            response.status = match msg.status {
                MessageStatus::Failed => "failed",
                MessageStatus::Queued => "queued",
                MessageStatus::WaitingKey => "waiting_key",
                MessageStatus::Sending => "sending",
                _ => "locked",
            }
            .into();
            response.content = None;
        }
        responses.push(response);
    }
    drop(db_guard);

    if !pending_persist.is_empty() {
        let mut file_ids: Vec<String> = Vec::with_capacity(pending_persist.len());
        for (file_id, ch_id, r2_key, size, key, nonce, file_name, mime_hint) in pending_persist {
            file_ids.push(file_id.clone());
            super::files::persist_attachment_metadata(
                state,
                &file_id,
                &ch_id,
                &r2_key,
                size,
                &key,
                &nonce,
                file_name.as_deref(),
                mime_hint.as_deref(),
            )
            .await;
        }
        let _ = state.app.emit(
            "veilanon:attachment-keys-updated",
            serde_json::json!({ "fileIds": file_ids }),
        );
    }

    // A rebuilt session is authoritative: saving the pre-reset state over it
    // would re-poison the conversation. A reset whose rebuild failed must not
    // be written back at all. Otherwise only a session that actually consumed
    // the live chain needs a write (no-op reads must not bump the CAS version
    // and starve a concurrent writer).
    if !session_rebuilt && !session_reset && ratchet_advanced {
        if let Some((ratchet, peer, loaded_at)) = ratchet.as_ref() {
            if let Err(e) = persist_dm_session(
                state,
                channel_id,
                peer,
                ratchet,
                *loaded_at,
                "decrypt",
            )
            .await
            {
                warn!("Could not persist DM session for {}: {}", channel_id, e);
            }
        }
    }
    Ok((responses, newly_unlocked_ids))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)] // message_type part of IPC contract; parsed by client
pub struct SendMessageInput {
    pub channel_id: String,
    pub content: String, // Plaintext — encrypted here in Rust
    /// Optional client-generated message id (the optimistic bubble id). Reusing
    /// it keeps the local row, the server row and the UI bubble on one id, so a
    /// retry or a sync can reconcile by id instead of guessing by content.
    #[serde(default)]
    pub message_id: Option<String>,
    pub message_type: Option<String>,
    pub reply_to_id: Option<String>,
    #[serde(default)]
    #[allow(dead_code)] // Legacy ignored IPC field kept for compatibility
    pub disappear_seconds: Option<u64>,
    /// Optional encrypted-file attachments (uploaded via upload_file first).
    #[serde(default)]
    pub attachments: Vec<AttachmentRef>,
}

fn default_true_flag() -> bool {
    true
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageResponse {
    pub id: String,
    pub channel_id: String,
    pub sender_id: String,
    pub sender_name: Option<String>,
    pub sender_avatar_hash: Option<String>,
    pub sender_role_color: Option<String>,
    /// True when the sender is a bot account (BOT badge / plaintext rendering).
    pub author_is_bot: bool,
    #[serde(default)]
    pub sender_total_game_seconds: i64,
    #[serde(default)]
    pub sender_total_music_seconds: i64,
    #[serde(default = "default_true_flag")]
    pub sender_show_activity_badges: bool,
    #[serde(default)]
    pub sender_unique_games_count: i64,
    #[serde(default)]
    pub sender_unique_artists_count: i64,
    pub content: Option<String>,  // Decrypted content — only in IPC response
    /// Bot payloads (opaque JSON) — only present for bot/plaintext rows.
    pub embed: Option<serde_json::Value>,
    pub components: Option<serde_json::Value>,
    pub message_type: String,
    pub status: String,
    pub reply_to_id: Option<String>,
    pub pinned: bool,
    pub reactions: Vec<Reaction>,
    pub attachments: Vec<AttachmentRef>,
    pub edited_at: Option<i64>,
    pub created_at: i64,
    pub deleted_at: Option<i64>,
    pub disappears_at: Option<i64>,
}

/// True when a send failure is a transport outage (retry later from the offline
/// queue) rather than a server verdict (RLS/401/403/validation — never retried
/// silently).
fn is_offline_error(e: &VeilError) -> bool {
    match e {
        VeilError::NetworkError(_)
        | VeilError::Network(_)
        | VeilError::WebSocketError
        | VeilError::RateLimitError => true,
        VeilError::ServerError { code } => *code >= 500,
        // No control plane configured: keep it in the offline queue like a
        // transport outage.
        VeilError::NotConfigured(_) => true,
        _ => false,
    }
}

/// PostgREST answers a duplicate primary key (SQLSTATE `23505`) with 409. For
/// a retry of an already-encrypted message (same bubble id) that means "the
/// first attempt actually landed", so it must be treated as success, never as
/// a permanent rejection — whereas `23503` (missing channel FK) must NOT be
/// swallowed as sent.
fn is_duplicate_insert(e: &VeilError) -> bool {
    matches!(e, VeilError::DuplicateConflict)
}

fn should_fallthrough_to_channel_repair(e: &VeilError) -> bool {
    matches!(e, VeilError::PermissionDenied | VeilError::ForeignKeyViolation)
}

/// True when the MLS group for this channel cannot encrypt yet (no Welcome
/// consumed / channel not initialized). That is a "wait", not a "fail".
fn is_mls_pending(e: &VeilError) -> bool {
    matches!(e, VeilError::InvalidInput(message) if message == super::mls::MLS_PENDING_HANDSHAKE_MSG)
}

/// HTTP status a send failure maps to, for the permanent insert log line.
fn http_status_of(e: &VeilError) -> u16 {
    match e {
        VeilError::InvalidInput(_) => 400,
        VeilError::Unauthenticated => 401,
        VeilError::PermissionDenied => 403,
        VeilError::DuplicateConflict | VeilError::ForeignKeyViolation => 409,
        VeilError::RateLimitError => 429,
        VeilError::ServerError { code } => *code,
        _ => 0,
    }
}

/// Wire payload for the `messages` table. `ciphertext`/`iv`/`crypto_meta` are
/// parameters so the waiting-key flush can send the re-encrypted values without
/// mutating the in-memory row.
/// Attachment keys travel inside the E2EE-encrypted plaintext envelope; the
/// server row only carries non-sensitive references.
pub(crate) fn sanitize_attachments(attachments: &[AttachmentRef]) -> serde_json::Value {
    serde_json::Value::Array(
        attachments
            .iter()
            .map(|a| {
                serde_json::json!({
                    "fileId": a.file_id.to_string(),
                    "r2Key": a.r2_key,
                    "sizeBytes": a.size_bytes,
                    "contentKeyCiphertext": null,
                    "mimeTypeHint": a.mime_type_hint,
                    "fileName": null,
                    "encryptedKeyInPayload": true,
                })
            })
            .collect(),
    )
}

fn sanitize_local_attachments(attachments: &[AttachmentRef]) -> Vec<AttachmentRef> {
    attachments
        .iter()
        .map(|a| AttachmentRef {
            file_id: a.file_id,
            r2_key: a.r2_key.clone(),
            size_bytes: a.size_bytes,
            content_key_ciphertext: None,
            mime_type_hint: a.mime_type_hint.clone(),
            file_name: a.file_name.clone(),
        })
        .collect()
}

fn envelope_plaintext_with_db(
    db: Option<&crate::db::Database>,
    db_key: Option<&[u8; 32]>,
    content: &str,
    attachments: &[AttachmentRef],
) -> Vec<u8> {
    if attachments.is_empty() {
        return content.as_bytes().to_vec();
    }
    let atts: Vec<serde_json::Value> = attachments
        .iter()
        .map(|a| {
            let fid = a.file_id.to_string();
            let (inline_k, inline_n) = a
                .content_key_ciphertext
                .as_deref()
                .and_then(|s| s.split_once(':'))
                .map(|(k, n)| (k.to_string(), n.to_string()))
                .unwrap_or_default();
            let (key_b64, nonce_b64, stored_name) = if !inline_k.is_empty() && !inline_n.is_empty() {
                (inline_k, inline_n, a.file_name.clone())
            } else if let (Some(database), Some(k)) = (db, db_key) {
                match super::files::load_attachment_secret(database, k, &fid) {
                    Some((key, nonce, found_name, _)) => (
                        B64.encode(&key),
                        B64.encode(&nonce),
                        a.file_name.clone().or(found_name),
                    ),
                    None => (String::new(), String::new(), a.file_name.clone()),
                }
            } else {
                (String::new(), String::new(), a.file_name.clone())
            };
            serde_json::json!({
                "fileId": fid,
                "key": key_b64,
                "nonce": nonce_b64,
                "fileName": stored_name,
            })
        })
        .collect();
    serde_json::to_vec(&serde_json::json!({ "v": ATTACH_ENVELOPE_V1, "text": content, "att": atts }))
        .unwrap_or_else(|_| content.as_bytes().to_vec())
}

#[cfg(test)]
fn envelope_plaintext(content: &str, attachments: &[AttachmentRef]) -> Vec<u8> {
    envelope_plaintext_with_db(None, None, content, attachments)
}

#[cfg(test)]
fn outbound_plaintext(input: &SendMessageInput) -> Vec<u8> {
    envelope_plaintext(&input.content, &input.attachments)
}

fn unpack_envelope(content: &str) -> Option<(String, Vec<(Uuid, Vec<u8>, Vec<u8>, Option<String>)>)> {
    let value: serde_json::Value = serde_json::from_str(content).ok()?;
    if value.get("v").and_then(|v| v.as_str()) != Some(ATTACH_ENVELOPE_V1) {
        return None;
    }
    let text = value
        .get("text")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let mut keys = Vec::new();
    if let Some(arr) = value.get("att").and_then(|a| a.as_array()) {
        for item in arr {
            let file_id = item.get("fileId").and_then(|s| s.as_str()).and_then(|s| Uuid::parse_str(s).ok())?;
            let key = item.get("key").and_then(|s| s.as_str()).and_then(|s| B64.decode(s).ok())?;
            let nonce = item.get("nonce").and_then(|s| s.as_str()).and_then(|s| B64.decode(s).ok())?;
            let file_name = item.get("fileName").and_then(|s| s.as_str()).map(str::to_string);
            keys.push((file_id, key, nonce, file_name));
        }
    }
    Some((text, keys))
}

fn message_payload(
    message: &Message,
    ciphertext: &str,
    iv: &str,
    crypto_meta: Option<&str>,
) -> serde_json::Value {
    let payload = serde_json::json!({
        "id": message.id.to_string(),
        "channel_id": message.channel_id.to_string(),
        "sender_id": message.sender_id.to_string(),
        "sender_device_id": message.sender_device_id.to_string(),
        "ciphertext": ciphertext,
        "iv": iv,
        "crypto_meta": crypto_meta,
        "message_type": match &message.message_type {
            MessageType::File => "file",
            MessageType::Image => "image",
            MessageType::Video => "video",
            MessageType::Audio => "audio",
            MessageType::System => "system",
            MessageType::Call => "call",
            MessageType::Text => "text",
        },
        "reply_to_id": message.reply_to_id.map(|r| r.to_string()),
        "pinned": message.pinned,
        "attachments": sanitize_attachments(&message.attachments),
        "schema_version": 1,
        "client_created_at": message.created_at.to_rfc3339(),
        "disappears_at": message.disappears_at.map(|dt| dt.to_rfc3339()),
    });
    // Supabase columns are NOT NULL with defaults; JSON null is rejected with
    // 400, so drop nulls and let the DB default apply.
    match payload {
        serde_json::Value::Object(map) => {
            serde_json::Value::Object(map.into_iter().filter(|(_, v)| !v.is_null()).collect())
        }
        other => other,
    }
}

async fn update_authenticated(
    state: &AppState,
    table: &str,
    filter: &str,
    payload: &serde_json::Value,
) -> VeilResult<()> {
    super::auth::ensure_supabase_session(state).await;
    let first = {
        let api = state.network.read().await.api_snapshot();
        api.update(table, filter, payload).await
    };
    match first {
        Err(VeilError::Unauthenticated | VeilError::PermissionDenied) => {
            if super::auth::force_refresh_supabase_session(state).await {
                let api = state.network.read().await.api_snapshot();
                api.update(table, filter, payload).await
            } else {
                first
            }
        }
        other => other,
    }
}

async fn upsert_authenticated(
    state: &AppState,
    table: &str,
    payload: &serde_json::Value,
    on_conflict: &str,
) -> VeilResult<()> {
    super::auth::ensure_supabase_session(state).await;
    let first = {
        let api = state.network.read().await.api_snapshot();
        api.upsert(table, payload, on_conflict).await
    };
    match first {
        Err(VeilError::Unauthenticated | VeilError::PermissionDenied) => {
            if super::auth::force_refresh_supabase_session(state).await {
                let api = state.network.read().await.api_snapshot();
                api.upsert(table, payload, on_conflict).await
            } else {
                first
            }
        }
        other => other,
    }
}

async fn rpc_authenticated(
    state: &AppState,
    fn_name: &str,
    payload: &serde_json::Value,
) -> VeilResult<serde_json::Value> {
    super::auth::ensure_supabase_session(state).await;
    let first = {
        let api = state.network.read().await.api_snapshot();
        api.rpc::<serde_json::Value>(fn_name, payload).await
    };
    match first {
        Err(VeilError::Unauthenticated | VeilError::PermissionDenied) => {
            if super::auth::force_refresh_supabase_session(state).await {
                let api = state.network.read().await.api_snapshot();
                api.rpc::<serde_json::Value>(fn_name, payload).await
            } else {
                first
            }
        }
        other => other,
    }
}

/// Remember the sender as a channel member so Supabase Realtime keeps delivering
/// this channel's rows to them.
async fn remember_sender_membership(
    state: &AppState,
    channel_id: &uuid::Uuid,
    identity_id: &uuid::Uuid,
) {
    if let Err(e) = upsert_authenticated(
        state,
        "channel_members",
        &serde_json::json!({
            "channel_id": channel_id.to_string(),
            "user_id": identity_id.to_string(),
        }),
        "channel_id,user_id",
    )
    .await
    {
        warn!("Could not ensure sender channel_members row for {}: {}", channel_id, e);
    }
}

/// Insert one already-encrypted message row and prove it landed.
///
/// Returns `Ok(())` only when the server wrote a row. A transport failure comes
/// back as an offline error (caller keeps the offline queue); everything else is
/// a real rejection (expired session, RLS, missing channel → FK) and must reach
/// the UI instead of being downgraded to a silent "queued".
async fn insert_message_remote(
    state: &AppState,
    channel_id: &uuid::Uuid,
    identity_id: &uuid::Uuid,
    payload: &serde_json::Value,
) -> VeilResult<()> {
    let message_id = payload
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let started = Instant::now();
    let result = await_stage(
        "http_insert",
        SEND_HTTP_TIMEOUT,
        insert_message_remote_inner(state, channel_id, identity_id, payload),
    )
    .await;
    // A request-level reqwest timeout happens before the outer 12 s cap; turn it
    // into the same typed, user-facing timeout reason.
    let result = match result {
        Err(VeilError::NetworkError(err)) if err.is_timeout() => {
            warn!(
                "SEND_MESSAGE_TIMEOUT channel={} message={} stage=http_insert cause=request_timeout",
                channel_id, message_id
            );
            Err(VeilError::Network(SEND_TIMEOUT_MSG.into()))
        }
        other => other,
    };
    match &result {
        Ok(()) => info!(
            "SEND_MESSAGE_TIMING channel={} message={} stage=http_insert elapsed_ms={} status=ok",
            channel_id,
            message_id,
            started.elapsed().as_millis()
        ),
        Err(e) if is_timeout_error(e) => warn!(
            "SEND_MESSAGE_TIMEOUT channel={} message={} stage=http_insert timeout_ms={} elapsed_ms={}",
            channel_id,
            message_id,
            SEND_HTTP_TIMEOUT.as_millis(),
            started.elapsed().as_millis()
        ),
        Err(e) => warn!(
            "SEND_MESSAGE_TIMING channel={} message={} stage=http_insert elapsed_ms={} status=error error={}",
            channel_id,
            message_id,
            started.elapsed().as_millis(),
            e
        ),
    }
    result
}

async fn insert_message_remote_inner(
    state: &AppState,
    channel_id: &uuid::Uuid,
    identity_id: &uuid::Uuid,
    payload: &serde_json::Value,
) -> VeilResult<()> {
    super::auth::ensure_supabase_session(state).await;

    // 1. Direct insert, checking the status AND the returned row count.
    let direct = {
        let api = state.network.read().await.api_snapshot();
        api.insert_checked("messages", payload).await
    };
    match direct {
        Ok(n) if n > 0 => {
            remember_sender_membership(state, channel_id, identity_id).await;
            return Ok(());
        }
        Ok(_) => {} // 0 rows: PostgREST accepted the request but wrote nothing
        Err(e) if is_offline_error(&e) || is_duplicate_insert(&e) => return Err(e),
        Err(VeilError::ForeignKeyViolation) => {
            // Missing channel/membership remotely: fall through to Step 2 repair.
        }
        Err(VeilError::Unauthenticated) => {
            // Token expired mid-session: refresh once, then retry.
            if !super::auth::force_refresh_supabase_session(state).await {
                return Err(VeilError::Unauthenticated);
            }
            let retry = {
                let api = state.network.read().await.api_snapshot();
                api.insert_checked("messages", payload).await
            };
            match retry {
                Ok(n) if n > 0 => {
                    remember_sender_membership(state, channel_id, identity_id).await;
                    return Ok(());
                }
                Ok(_) => {}
                Err(e) if should_fallthrough_to_channel_repair(&e) => {}
                Err(e) => return Err(e),
            }
        }
        Err(VeilError::PermissionDenied) => {
            // 403 can mean either an expired JWT or missing remote channel/membership.
            // Refresh if possible, retry, and still allow Step-2 repair on 403 / 23503.
            if super::auth::force_refresh_supabase_session(state).await {
                let retry = {
                    let api = state.network.read().await.api_snapshot();
                    api.insert_checked("messages", payload).await
                };
                match retry {
                    Ok(n) if n > 0 => {
                        remember_sender_membership(state, channel_id, identity_id).await;
                        return Ok(());
                    }
                    Ok(_) => {}
                    Err(e) if should_fallthrough_to_channel_repair(&e) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        Err(e) => return Err(e),
    }

    // 2. The row was refused or filtered: the channel / membership rows may not
    //    exist remotely yet (new DM, first message in a fresh channel). Repair
    //    them, then retry once.
    let (channel, members) = {
        let db_key = state.get_db_key().await;
        let db = state.db.read().await;
        (
            db.get_channel(channel_id, db_key.as_ref()).ok().flatten(),
            db.list_channel_members(channel_id).unwrap_or_default(),
        )
    };

    {
        let api = state.network.read().await.api_snapshot();
        if let Some(ch) = &channel {
            if let Err(e) = api
                .upsert(
                    "channels",
                    &serde_json::json!({
                        "id": channel_id.to_string(),
                        "space_id": ch.space_id.map(|s| s.to_string()),
                        "name": ch.name,
                        "channel_type": match ch.channel_type {
                            ChannelType::Voice => "voice",
                            ChannelType::DirectMessage => "dm",
                            ChannelType::GroupDirectMessage => "group_dm",
                            ChannelType::Announcement => "announcement",
                            ChannelType::Forum => "forum",
                            _ => "text",
                        },
                        "position": ch.position,
                        "is_e2ee": ch.is_e2ee,
                    }),
                    "id",
                )
                .await
            {
                warn!("Channel upsert before message retry failed for {}: {}", channel_id, e);
            }

            if matches!(ch.channel_type, ChannelType::DirectMessage) {
                if let Some(peer) = members.iter().find(|m| **m != *identity_id) {
                    // create_dm_channel also inserts both channel_members rows,
                    // which the realtime RLS read path depends on.
                    if let Err(e) = api
                        .rpc_void(
                            "create_dm_channel",
                            &serde_json::json!({
                                "p_channel_id": channel_id.to_string(),
                                "p_peer_user_id": peer.to_string(),
                            }),
                        )
                        .await
                    {
                        warn!("create_dm_channel failed for {}: {}", channel_id, e);
                    }
                }
            }
        }
        for m in &members {
            let _ = api
                .upsert(
                    "channel_members",
                    &serde_json::json!({
                        "channel_id": channel_id.to_string(),
                        "user_id": m.to_string(),
                    }),
                    "channel_id,user_id",
                )
                .await;
        }
    }

    let retry = {
        let api = state.network.read().await.api_snapshot();
        api.insert_checked("messages", payload).await
    };
    match retry {
        Ok(n) if n > 0 => Ok(()),
        Ok(_) => {
            error!(
                "Message insert for channel {} wrote 0 rows even after channel repair",
                channel_id
            );
            Err(VeilError::PermissionDenied)
        }
        Err(e) => Err(e),
    }
}


/// Outcome of the encryption stage. `MlsWaiting`/`DmWaiting` still produce a
/// locally persisted, retryable row (shown as `waiting_key`) — never an error.
enum OutboundEncryption {
    Ready {
        ciphertext: String,
        iv: String,
        crypto_meta: Option<String>,
    },
    MlsWaiting {
        ciphertext: String,
        iv: String,
        crypto_meta: Option<String>,
    },
    DmWaiting {
        peer_id: Uuid,
    },
}

enum WaitingReason {
    MlsGroupNotReady,
    DmPeerKey(Uuid),
}

/// Encrypt one outbound message for its channel type. All network stages inside
/// this helper are bounded: the MLS sync in `encrypt_channel_message` uses the
/// 8 s wrapper, and the DM ratchet path only performs cached-key lookups plus a
/// bounded Supabase refresh.
fn encrypt_mls_pending_local(
    db_key: &[u8; 32],
    message_id: &Uuid,
    payload: &[u8],
) -> VeilResult<(String, String)> {
    let msg_key = derive_message_key(db_key, message_id)?;
    let (ct, nonce) = encrypt_aes_gcm(&msg_key, payload)?;
    Ok((B64.encode(&ct), B64.encode(&nonce)))
}

async fn encrypt_outbound(
    state: &AppState,
    channel_id: &Uuid,
    message_id: &Uuid,
    input: &SendMessageInput,
    is_dm: bool,
    is_e2ee: bool,
) -> VeilResult<OutboundEncryption> {
    let db_key = state.get_db_key().await;
    let payload_bytes = {
        let db = state.db.read().await;
        envelope_plaintext_with_db(Some(&db), db_key.as_ref(), &input.content, &input.attachments)
    };
    if is_dm {
        match ratchet_encrypt(state, channel_id, message_id, &payload_bytes).await {
            Ok((ct, nonce, meta)) => Ok(OutboundEncryption::Ready {
                ciphertext: ct,
                iv: nonce,
                crypto_meta: Some(meta),
            }),
            Err(VeilError::PeerKeyMissing) => {
                let peer_id = peer_id_from_dm_channel(state, channel_id)
                    .await
                    .map_err(|e| {
                        error!(
                            "DM send failed: cannot resolve peer for channel {}: {}",
                            channel_id, e
                        );
                        e
                    })?;
                Ok(OutboundEncryption::DmWaiting { peer_id })
            }
            Err(e) => Err(e),
        }
    } else if is_e2ee {
        match super::mls::encrypt_channel_message(state, channel_id, message_id, &String::from_utf8_lossy(&payload_bytes)).await
        {
            Ok(ct) => Ok(OutboundEncryption::Ready {
                ciphertext: B64.encode(&ct),
                iv: MLS_IV_PLACEHOLDER.to_string(),
                crypto_meta: Some("mls".to_string()),
            }),
            // No MLS group yet: keep the message locally encrypted with user's private
            // `db_key` (flushable once handshake completes) and report `waiting_key`.
            Err(e) if is_mls_pending(&e) => {
                warn!(
                    "MLS_PENDING_SEND channel={} message={} action=queued_local",
                    channel_id, message_id
                );
                let dk = db_key.ok_or(VeilError::Unauthenticated)?;
                let (ciphertext, iv) = encrypt_mls_pending_local(&dk, message_id, &payload_bytes)?;
                Ok(OutboundEncryption::MlsWaiting {
                    ciphertext,
                    iv,
                    crypto_meta: Some(MLS_PENDING_META.to_string()),
                })
            }
            Err(e) => {
                error!(
                    "MLS_ENCRYPT_FAILED channel={} message={} stage=encrypt error={}",
                    channel_id, message_id, e
                );
                Err(e)
            }
        }
    } else {
        let msg_key = derive_channel_message_key(channel_id, message_id)?;
        let (ct, nonce) = encrypt_aes_gcm(&msg_key, &payload_bytes)?;
        Ok(OutboundEncryption::Ready {
            ciphertext: B64.encode(&ct),
            iv: B64.encode(&nonce),
            crypto_meta: None,
        })
    }
}

fn msg_type_wire_str(t: &MessageType) -> &'static str {
    match t {
        MessageType::File => "file",
        MessageType::Image => "image",
        MessageType::Video => "video",
        MessageType::Audio => "audio",
        MessageType::System => "system",
        MessageType::Call => "call",
        MessageType::Text => "text",
    }
}

/// IPC response for a send that has already been persisted locally.
async fn build_send_response(
    state: &AppState,
    identity: &crate::models::user::Identity,
    input: &SendMessageInput,
    message_id: &Uuid,
    msg_type: &MessageType,
    status: &str,
    created_at: i64,
    disappears_at: Option<i64>,
) -> MessageResponse {
    let channel_uuid = Uuid::parse_str(&input.channel_id).unwrap_or_default();
    let db_key = state.get_db_key().await;
    let (sender, attachments) = {
        let db = state.db.read().await;
        let sender = resolve_sender_info(&db, &channel_uuid, &identity.id, Some(identity));
        let mut atts = sanitize_local_attachments(&input.attachments);
        populate_attachment_names(&db, db_key.as_ref(), &mut atts);
        (sender, atts)
    };
    MessageResponse {
        id: message_id.to_string(),
        channel_id: input.channel_id.clone(),
        sender_id: identity.id.to_string(),
        sender_name: sender.name,
        sender_avatar_hash: sender.avatar_hash,
        sender_role_color: sender.role_color,
        author_is_bot: false,
        sender_total_game_seconds: sender.total_game_seconds,
        sender_total_music_seconds: sender.total_music_seconds,
        sender_show_activity_badges: sender.show_activity_badges,
        sender_unique_games_count: sender.unique_games_count,
        sender_unique_artists_count: sender.unique_artists_count,
        content: Some(input.content.clone()),
        embed: None,
        components: None,
        message_type: msg_type_wire_str(msg_type).into(),
        status: status.into(),
        reply_to_id: input.reply_to_id.clone(),
        pinned: false,
        reactions: Vec::new(),
        attachments,
        edited_at: None,
        created_at,
        deleted_at: None,
        disappears_at,
    }
}

/// Send an encrypted message
/// Content is encrypted in Rust before leaving this command
#[tauri::command]
pub async fn send_message(
    input: SendMessageInput,
    state: State<'_, AppState>,
) -> Result<MessageResponse, VeilError> {
    let started = Instant::now();
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?.clone();
    
    if input.content.trim().is_empty() && input.attachments.is_empty() {
        return Err(VeilError::InvalidInput("Mesaj içeriği veya dosya eklenmelidir".into()));
    }
    if input.content.len() > 4000 {
        return Err(VeilError::InvalidInput("Mesaj çok uzun (en fazla 4000 karakter)".into()));
    }
    
    let channel_id = Uuid::parse_str(&input.channel_id)
        .map_err(|_| VeilError::InvalidInput("Invalid channel ID".into()))?;
    
    // Message ID binds the deterministic per-message key. Prefer the id the UI
    // already put on its optimistic bubble so local row, server row and bubble
    // stay on one id (retry/sync can reconcile by id).
    let message_id = input
        .message_id
        .as_deref()
        .and_then(|id| Uuid::parse_str(id).ok())
        .unwrap_or_else(Uuid::new_v4);
    info!(
        "SEND_MESSAGE_TIMING channel={} message={} stage=start elapsed_ms=0",
        channel_id, message_id
    );

    // 1:1 DMs use the Double-Ratchet session (forward secrecy); E2EE group
    // channels use MLS; other space channels use the deterministic per-message key.
    let db = state.db.read().await;
    let is_dm = channel_is_dm(&db, &channel_id)?;
    let is_e2ee = !is_dm && channel_is_e2ee(&db, &channel_id)?;

    // Alan moderasyonu: susturma (timeout) ve Discord kanal izin kontrolü.
    if !is_dm {
        let space_id = db
            .get_channel(&channel_id, None)
            .ok()
            .flatten()
            .and_then(|c| c.space_id);
        if let Some(space_id) = space_id {
            if let Some(until) = db.get_member_timeout(&space_id, &identity.id)? {
                if until > chrono::Utc::now().timestamp() {
                    return Err(VeilError::PermissionDenied);
                }
            }
            let roles = db.list_roles(&space_id).unwrap_or_default();
            let members = db.list_space_members(&space_id).unwrap_or_default();
            if !roles.is_empty() && members.iter().any(|m| m.user_id == identity.id) {
                let perms = super::spaces::effective_channel_permissions(
                    &db,
                    &space_id,
                    Some(&channel_id),
                    &identity.id,
                    None,
                )?;
                if !perms.has("view_channel") || !perms.has("send_messages") {
                    return Err(VeilError::PermissionDenied);
                }
                if !input.attachments.is_empty() && !perms.has("attach_files") {
                    return Err(VeilError::PermissionDenied);
                }
            }
        }
    }
    drop(db);

    // A retry reuses the bubble id (and therefore the local row). Keep the
    // original `created_at` so retrying a failed message does not move it to the
    // bottom of the transcript — the same id must stay in place.
    let now = Utc::now();
    let existing_row = {
        let db = state.db.read().await;
        db.get_message(&message_id).ok().flatten()
    };
    let created_at = existing_row
        .as_ref()
        .map(|m| m.created_at)
        .unwrap_or(now);

    // Persist the outbound row BEFORE any network / MLS wait. This is the local
    // truth the UI can retry from even if every remote stage below times out.
    // Ciphertext/iv are filled in right after encryption (same row, same id).
    // Disappearing messages feature removed; outgoing messages never auto-expire.
    let disappears_at: Option<chrono::DateTime<chrono::Utc>> = None;
    let msg_type = if let Some(first_att) = input.attachments.first() {
        if let Some(ref mime) = first_att.mime_type_hint {
            if mime.starts_with("image/") {
                MessageType::Image
            } else if mime.starts_with("video/") {
                MessageType::Video
            } else if mime.starts_with("audio/") {
                MessageType::Audio
            } else {
                MessageType::File
            }
        } else {
            MessageType::File
        }
    } else {
        MessageType::Text
    };
    let reply_to_id = input.reply_to_id.as_ref().and_then(|id| Uuid::parse_str(id).ok());

    let mut reuse_existing_dm_cipher: Option<(String, String, Option<String>)> = None;
    if is_dm {
        if let Some(ref prev) = existing_row {
            if !prev.ciphertext.is_empty()
                && !prev.iv.is_empty()
                && prev.crypto_meta.as_deref().map_or(false, is_dm_header_meta)
            {
                reuse_existing_dm_cipher = Some((
                    prev.ciphertext.clone(),
                    prev.iv.clone(),
                    prev.crypto_meta.clone(),
                ));
            }
        }
    }

    let sanitized_attachments = sanitize_local_attachments(&input.attachments);
    if !sanitized_attachments.is_empty() {
        let db_key = state.get_db_key().await;
        let db = state.db.read().await;
        for att in &sanitized_attachments {
            super::files::update_attachment_display_meta(
                &db,
                db_key.as_ref(),
                &att.file_id.to_string(),
                att.file_name.as_deref(),
                att.mime_type_hint.as_deref(),
            );
        }
    }

    let mut message = Message {
        id: message_id,
        channel_id,
        sender_id: identity.id,
        sender_device_id: identity.device_id,
        content: Some(input.content.clone()), // Only in memory, not stored
        ciphertext: reuse_existing_dm_cipher.as_ref().map(|c| c.0.clone()).unwrap_or_default(),
        iv: reuse_existing_dm_cipher.as_ref().map(|c| c.1.clone()).unwrap_or_default(),
        crypto_meta: reuse_existing_dm_cipher.as_ref().and_then(|c| c.2.clone()),
        message_type: msg_type.clone(),
        status: MessageStatus::Sending,
        reply_to_id,
        pinned: false,
        reactions: Vec::new(),
        attachments: sanitized_attachments.clone(),
        edited_at: None,
        created_at,
        deleted_at: None,
        disappears_at,
        schema_version: 1,
    };
    {
        let db = state.db.read().await;
        if let Some((ref ct, ref iv, ref meta)) = reuse_existing_dm_cipher {
            let _ = db.update_message_crypto(&message_id, ct, iv, meta.as_deref());
            let _ = db.update_message_status(&message_id, &MessageStatus::Sending);
        } else {
            db.insert_message(&message)?;
        }
    }
    info!(
        "SEND_MESSAGE_TIMING channel={} message={} stage=local_insert elapsed_ms={} status=ok",
        channel_id,
        message_id,
        started.elapsed().as_millis()
    );

    // Key readiness: without an authenticated Supabase session the peer-device /
    // MLS key lookups below return 401 and get misread as "no key yet". Refresh
    // the session first so a real exchange can happen before encrypting.
    let session_started = Instant::now();
    if config::configured("VEILANON_SUPABASE_URL") {
        super::auth::ensure_supabase_session(&state).await;
    }
    info!(
        "SEND_MESSAGE_TIMING channel={} message={} stage=ensure_supabase_session elapsed_ms={} status=ok",
        channel_id,
        message_id,
        session_started.elapsed().as_millis()
    );

    // Encryption (DM ratchet / MLS sync+encrypt / channel key). On retry of an
    // already-encrypted DM row, reuse its ciphertext without re-advancing send_count.
    let encrypt_started = Instant::now();
    let encrypted = if let Some((ct, iv, meta)) = reuse_existing_dm_cipher {
        OutboundEncryption::Ready {
            ciphertext: ct,
            iv,
            crypto_meta: meta,
        }
    } else {
        match encrypt_outbound(&state, &channel_id, &message_id, &input, is_dm, is_e2ee).await {
            Ok(encrypted) => encrypted,
            Err(e) => {
                error!(
                    "SEND_MESSAGE_FAILED channel={} message={} stage=encrypt elapsed_ms={} error={}",
                    channel_id,
                    message_id,
                    encrypt_started.elapsed().as_millis(),
                    e
                );
                mark_local_send_failed(&state, &channel_id, &message_id, &e).await;
                info!(
                    "SEND_MESSAGE_TIMING channel={} message={} stage=total elapsed_ms={} status=failed",
                    channel_id,
                    message_id,
                    started.elapsed().as_millis()
                );
                return Err(e);
            }
        }
    };

    let (ciphertext_b64, iv_b64, crypto_meta, waiting_reason) = match encrypted {
        OutboundEncryption::Ready {
            ciphertext,
            iv,
            crypto_meta,
        } => (ciphertext, iv, crypto_meta, None),
        OutboundEncryption::MlsWaiting {
            ciphertext,
            iv,
            crypto_meta,
        } => (
            ciphertext,
            iv,
            crypto_meta,
            Some(WaitingReason::MlsGroupNotReady),
        ),
        OutboundEncryption::DmWaiting { peer_id } => {
            let reply_uuid = input.reply_to_id.as_ref().and_then(|id| Uuid::parse_str(id).ok());
            let disappears_ts = disappears_at.map(|dt| dt.timestamp());
            let db_key = state.get_db_key().await;
            let pending_res = {
                let db = state.db.read().await;
                (*db).insert_pending_dm_encrypted(
                    &message_id,
                    &channel_id,
                    &peer_id,
                    &input.content,
                    msg_type_wire_str(&msg_type),
                    reply_uuid.as_ref(),
                    &sanitized_attachments,
                    disappears_ts,
                    db_key.as_ref(),
                )
            };
            if let Err(e) = pending_res {
                error!(
                    "Could not store pending DM plaintext for {}: {}",
                    message_id, e
                );
                mark_local_send_failed(&state, &channel_id, &message_id, &e).await;
                return Err(e);
            }
            (String::new(), String::new(), None, Some(WaitingReason::DmPeerKey(peer_id)))
        }
    };

    message.ciphertext = ciphertext_b64.clone();
    message.iv = iv_b64.clone();
    message.crypto_meta = crypto_meta.clone();

    if let Some(reason) = waiting_reason {
        // The group/peer key is not ready yet: keep the row as `waiting_key` and
        // let the background flush send it as soon as the handshake completes.
        {
            let db = state.db.read().await;
            if let Err(e) = db.update_message_crypto(
                &message_id,
                &message.ciphertext,
                &message.iv,
                message.crypto_meta.as_deref(),
            ) {
                warn!("Could not store queued message {} locally: {}", message_id, e);
            }
            if let Err(e) = db.update_message_status(&message_id, &MessageStatus::WaitingKey) {
                warn!(
                    "Could not mark message {} as waiting_key locally: {}",
                    message_id, e
                );
            }
        }
        match reason {
            WaitingReason::MlsGroupNotReady => {
                let _ = state.app.emit(
                    "veilanon:message-key-waiting",
                    serde_json::json!({
                        "channelId": channel_id.to_string(),
                        "messageId": message_id.to_string(),
                        "reason": "mls_group_not_ready",
                    }),
                );
                warn!(
                    "SERVER_MESSAGE_QUEUED channel={} message={} reason=mls_group_not_ready (auto-flush on group ready)",
                    channel_id, message_id
                );
            }
            WaitingReason::DmPeerKey(peer_id) => {
                let _ = state.app.emit(
                    "veilanon:message-key-waiting",
                    serde_json::json!({
                        "channelId": channel_id.to_string(),
                        "messageId": message_id.to_string(),
                        "peerId": peer_id.to_string(),
                    }),
                );
                warn!(
                    "DM message {} for channel {} queued: peer {} key not registered yet",
                    message_id, channel_id, peer_id
                );
            }
        }
        info!(
            "SEND_MESSAGE_TIMING channel={} message={} stage=encrypt elapsed_ms={} status=waiting_key",
            channel_id,
            message_id,
            encrypt_started.elapsed().as_millis()
        );
        info!(
            "SEND_MESSAGE_TIMING channel={} message={} stage=total elapsed_ms={} status=waiting_key",
            channel_id,
            message_id,
            started.elapsed().as_millis()
        );
        return Ok(build_send_response(
            &state,
            &identity,
            &input,
            &message_id,
            &msg_type,
            "waiting_key",
            created_at.timestamp(),
            disappears_at.map(|dt| dt.timestamp()),
        )
        .await);
    }

    // Persist the real ciphertext on the already-inserted row before the network
    // stage: even if the insert times out, the plaintext is recoverable locally
    // for a manual/automatic retry.
    {
        let db = state.db.read().await;
        db.update_message_crypto(
            &message_id,
            &message.ciphertext,
            &message.iv,
            message.crypto_meta.as_deref(),
        )?;
    }
    info!(
        "SEND_MESSAGE_TIMING channel={} message={} stage=encrypt elapsed_ms={} status=ok crypto_meta={}",
        channel_id,
        message_id,
        encrypt_started.elapsed().as_millis(),
        message.crypto_meta.as_deref().unwrap_or("none")
    );

    let payload = message_payload(
        &message,
        &message.ciphertext,
        &message.iv,
        message.crypto_meta.as_deref(),
    );

    // Only a transport outage is queued for retry. A server rejection (auth,
    // RLS, FK, validation, 0 rows written) or a stage timeout fails the message
    // loudly: local status, an event for MessageItem, and a typed error for the
    // UI. The local row is kept in every case.
    let insert_started = Instant::now();
    let delivery = if config::configured("VEILANON_SUPABASE_URL") {
        insert_message_remote(&state, &channel_id, &identity.id, &payload).await
    } else {
        Err(VeilError::NotConfigured("Sunucu bağlantısı yapılandırılmamış.".into()))
    };
    let http_status = match &delivery {
        Ok(()) => "ok",
        Err(e) if is_timeout_error(e) => "timeout",
        Err(e) if is_offline_error(e) => "offline",
        Err(_) => "error",
    };
    info!(
        "SEND_MESSAGE_TIMING channel={} message={} stage=http_insert elapsed_ms={} status={}",
        channel_id,
        message_id,
        insert_started.elapsed().as_millis(),
        http_status
    );

    // Permanent proof line: confirms the real row-count/verdict of the insert.
    match &delivery {
        Ok(()) => info!(
            "SERVER_MESSAGE_INSERT channel={} message={} status=201 rows=1 crypto_meta={}",
            channel_id,
            message_id,
            message.crypto_meta.as_deref().unwrap_or("none")
        ),
        Err(e) => warn!(
            "SERVER_MESSAGE_INSERT channel={} message={} status={} error={}",
            channel_id,
            message_id,
            http_status_of(e),
            e
        ),
    }

    let (status, send_error) = match delivery {
        Ok(()) => {
            let db = state.db.read().await;
            db.update_message_status(&message_id, &MessageStatus::Sent)?;
            ("sent", None)
        }
        // The row already exists server-side (the first attempt landed but its
        // response was lost). A retry with the same id is a success.
        Err(e) if is_duplicate_insert(&e) => {
            info!(
                "SERVER_MESSAGE_INSERT channel={} message={} status=409 already_landed action=sent",
                channel_id, message_id
            );
            let db = state.db.read().await;
            db.update_message_status(&message_id, &MessageStatus::Sent)?;
            ("sent", None)
        }
        Err(e) if classify_send_failure(&e) == SendFailureKind::Queued => {
            let db = state.db.read().await;
            let queued = QueuedMessage {
                id: message_id,
                message: message.clone(),
                retry_count: 0,
                queued_at: now,
                next_retry_at: None,
            };
            db.enqueue_message(&queued)?;
            db.update_message_status(&message_id, &MessageStatus::Queued)?;
            ("queued", None)
        }
        Err(e) => {
            error!(
                "Message {} rejected for channel {}: {}",
                message_id, channel_id, e
            );
            mark_local_send_failed(&state, &channel_id, &message_id, &e).await;
            ("failed", Some(e))
        }
    };

    debug!("Message delivery status: {}", status); // No content or IDs in log
    // Late backend success (e.g. the UI watchdog already marked the bubble
    // failed): let the store reconcile by id without waiting for a reload.
    if status == "sent" || status == "queued" {
        let _ = state.app.emit(
            "veilanon:message-status",
            serde_json::json!({
                "channelId": channel_id.to_string(),
                "messageId": message_id.to_string(),
                "status": status,
            }),
        );
    }
    info!(
        "SEND_MESSAGE_TIMING channel={} message={} stage=total elapsed_ms={} status={}",
        channel_id,
        message_id,
        started.elapsed().as_millis(),
        status
    );

    if let Some(e) = send_error {
        return Err(e);
    }

    Ok(build_send_response(
        &state,
        &identity,
        &input,
        &message_id,
        &msg_type,
        status,
        created_at.timestamp(),
        disappears_at.map(|dt| dt.timestamp()),
    )
    .await)
}

/// Backfill `messages.content` for bot rows that were cached before migration
/// 0020 (their local ciphertext is the `bot-plaintext` sentinel, but the text
/// column did not exist yet). Bot rows are plaintext by design, so this is the
/// only remote plaintext read the client performs for messages.
async fn backfill_plaintext_content(state: &AppState, messages: &mut [Message]) {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return;
    }
    let stale: Vec<(usize, Uuid)> = {
        let db = state.db.read().await;
        messages
            .iter()
            .enumerate()
            .filter(|(_, msg)| msg.content.is_none())
            .filter(|(_, msg)| {
                msg.ciphertext == BOT_PLAINTEXT_SENTINEL
                    || msg.iv == BOT_PLAINTEXT_SENTINEL
                    || db.profile_is_bot(&msg.sender_id)
            })
            .filter(|(_, msg)| {
                // The payload columns are the only local copy of an embed-only
                // bot row; only re-fetch when both text and payload are absent.
                let (embed, components) = db
                    .get_message_bot_payload(&msg.id)
                    .unwrap_or((None, None));
                embed.is_none() && components.is_none()
            })
            .map(|(idx, msg)| (idx, msg.id))
            .take(100)
            .collect()
    };
    if stale.is_empty() {
        return;
    }
    let id_list = stale
        .iter()
        .map(|(_, id)| id.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let filter = format!("id=in.({id_list})&select=id,content,embed,components");
    let rows = super::auth::select_authenticated::<serde_json::Value>(
        state,
        "messages",
        &filter,
        None,
        Some(stale.len() as u32),
    )
    .await
    .unwrap_or_default();
    for row in rows {
        let Some(id) = row
            .get("id")
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok())
        else {
            continue;
        };
        let content = row.get("content").and_then(|v| v.as_str());
        let embed = row_json_text(&row, "embed");
        let components = row_json_text(&row, "components");
        {
            let db = state.db.read().await;
            if let Err(e) = db.update_message_plaintext_content(&id, content) {
                warn!("Could not backfill plaintext for bot message {}: {}", id, e);
            }
            if let Err(e) = db.update_bot_message_payload(
                &id,
                content,
                embed.as_deref(),
                components.as_deref(),
            ) {
                warn!("Could not backfill bot payload for message {}: {}", id, e);
            }
        }
        if let Some((idx, _)) = stale.iter().find(|(_, mid)| *mid == id) {
            if let Some(msg) = messages.get_mut(*idx) {
                msg.content = content.map(str::to_string);
                msg.status = MessageStatus::Sent;
            }
        }
    }
}

/// Load messages for a channel (decrypted)
#[tauri::command]
pub async fn load_messages(
    channel_id: String,
    before_id: Option<String>,
    limit: Option<u32>,
    state: State<'_, AppState>,
) -> Result<Vec<MessageResponse>, VeilError> {
    let channel_uuid = Uuid::parse_str(&channel_id)
        .map_err(|_| VeilError::InvalidInput("Invalid channel ID".into()))?;
    
    let before_uuid = before_id.as_ref()
        .and_then(|id| Uuid::parse_str(id).ok());

    let db = state.db.read().await;
    let mut messages = db.get_messages(&channel_uuid, before_uuid.as_ref(), limit.unwrap_or(50))?;
    drop(db);
    // Skip rows whose send is still encrypting (persisted before the network
    // stage with empty ciphertext). They belong to an optimistic bubble the UI
    // already renders; returning them would clobber it with an empty body.
    messages.retain(|m| !(m.status == MessageStatus::Sending && m.ciphertext.is_empty()));

    info!(
        "Loaded {} message(s) for channel (limit {})",
        messages.len(),
        limit.unwrap_or(50)
    );

    // If local SQLite has no messages on initial channel load (e.g. after reinstall/update/first view),
    // automatically sync with remote backend and return the decrypted messages.
    if messages.is_empty() && before_uuid.is_none() && config::configured("VEILANON_SUPABASE_URL") {
        if let Ok(synced) = sync_messages(channel_id.clone(), state.clone()).await {
            if !synced.is_empty() {
                return Ok(synced);
            }
        }
    }

    // Rows cached before migration 0020 have no text locally; bot rows are
    // plaintext on the server, so fetch just those contents before decrypting.
    backfill_plaintext_content(&state, &mut messages).await;

    let responses = decrypt_batch(&state, &channel_uuid, messages).await?;
    // `decrypt_batch` sorts oldest-first and returns the same order, which is
    // what the chat transcript needs. (It used to be reversed here, after the
    // newest-first page had already been fed to the DM ratchet.)
    Ok(responses)
}

fn decrypt_message_content(db_key: &[u8; 32], msg: &Message) -> Option<String> {
    let ciphertext = B64.decode(&msg.ciphertext).ok()?;
    let nonce = B64.decode(&msg.iv).ok()?;
    if msg.crypto_meta.as_deref() == Some(MLS_PENDING_META) {
        // 1. Primary path: local pending MLS queue rows are protected with user's `db_key`.
        if let Ok(key) = derive_message_key(db_key, &msg.id) {
            if let Ok(plaintext) = decrypt_aes_gcm(&key, &ciphertext, &nonce) {
                if let Ok(str_val) = String::from_utf8(plaintext) {
                    return Some(str_val);
                }
            }
        }
        // 2. Legacy fallback for pre-upgrade `mls_pending` rows encrypted with channel UUID key.
        if let Ok(chan_key) = derive_channel_message_key(&msg.channel_id, &msg.id) {
            if let Ok(plaintext) = decrypt_aes_gcm(&chan_key, &ciphertext, &nonce) {
                if let Ok(str_val) = String::from_utf8(plaintext) {
                    return Some(str_val);
                }
            }
        }
        return None;
    }
    // Non-E2EE channel rows: try shared channel key first, then local db_key.
    if let Ok(chan_key) = derive_channel_message_key(&msg.channel_id, &msg.id) {
        if let Ok(plaintext) = decrypt_aes_gcm(&chan_key, &ciphertext, &nonce) {
            if let Ok(str_val) = String::from_utf8(plaintext) {
                return Some(str_val);
            }
        }
    }
    if let Ok(key) = derive_message_key(db_key, &msg.id) {
        if let Ok(plaintext) = decrypt_aes_gcm(&key, &ciphertext, &nonce) {
            if let Ok(str_val) = String::from_utf8(plaintext) {
                return Some(str_val);
            }
        }
    }
    None
}

/// Edit a message
#[tauri::command]
pub async fn edit_message(
    message_id: String,
    new_content: String,
    state: State<'_, AppState>,
) -> Result<MessageResponse, VeilError> {
    let msg_uuid = Uuid::parse_str(&message_id)
        .map_err(|_| VeilError::InvalidInput("Invalid message ID".into()))?;

    let identity = state
        .get_or_restore_identity()
        .await
        .clone()
        .ok_or(VeilError::Unauthenticated)?;
    let db_key = state.get_db_key().await.ok_or(VeilError::Unauthenticated)?;

    let msg = {
        let db = state.db.read().await;
        db.get_message(&msg_uuid)?
    };
    let msg = msg.ok_or(VeilError::InvalidInput("Message not found".into()))?;
    if msg.sender_id != identity.id {
        return Err(VeilError::PermissionDenied);
    }

    // Boş içerik yalnızca mesajda ek (dosya/görsel/video/ses) varsa kabul edilir —
    // böylece yalnızca ek içeren mesajların başlık/altyazı kısmı düzenlenebilir.
    if new_content.is_empty() && msg.attachments.is_empty() {
        return Err(VeilError::InvalidInput("Message content cannot be empty".into()));
    }
    if new_content.len() > 4000 {
        return Err(VeilError::InvalidInput("Message too long (max 4000 chars)".into()));
    }

    // DM channels re-encrypt through the ratchet (chain advances); E2EE group
    // channels re-encrypt through MLS; others use channel message key.
    let (is_dm, is_e2ee, payload_bytes, prev_msg_key, prev_dm_session, prev_mls_plain) = {
        let db = state.db.read().await;
        let is_dm = channel_is_dm(&db, &msg.channel_id)?;
        let is_e2ee = !is_dm && channel_is_e2ee(&db, &msg.channel_id)?;
        let prev_msg_key = db.get_message_key(&msg_uuid, Some(&db_key)).ok().flatten();
        let prev_dm_session = if is_dm {
            db.load_dm_session(&msg.channel_id, Some(&db_key)).ok().flatten()
        } else {
            None
        };
        let prev_mls_plain = if is_e2ee {
            super::mls::load_cached_mls_message(&db, &db_key, &msg_uuid, &msg.ciphertext)
        } else {
            None
        };
        // Preserve the E2EE attachment-key envelope when editing an attachment caption.
        let payload_bytes =
            envelope_plaintext_with_db(Some(&db), Some(&db_key), &new_content, &msg.attachments);
        // Drop the stale cached message key BEFORE re-encrypting: ratchet_encrypt
        // caches the new send-chain key under this id, and deleting afterwards would
        // throw that fresh key away.
        let _ = db.delete_message_key(&msg_uuid);
        (is_dm, is_e2ee, payload_bytes, prev_msg_key, prev_dm_session, prev_mls_plain)
    };
    let (ciphertext_b64, iv_b64, crypto_meta, post_encrypt_dm_ts) = if is_dm {
        let (ct, nonce, meta) = ratchet_encrypt(&state, &msg.channel_id, &msg_uuid, &payload_bytes).await?;
        let post_ts = {
            let db = state.db.read().await;
            db.load_dm_session(&msg.channel_id, Some(&db_key))
                .ok()
                .flatten()
                .map(|(_, _, _, ts)| ts)
        };
        (ct, nonce, Some(meta), post_ts)
    } else if is_e2ee {
        let payload_str = String::from_utf8_lossy(&payload_bytes);
        let ct = super::mls::encrypt_channel_message(&state, &msg.channel_id, &msg_uuid, &payload_str).await?;
        (B64.encode(&ct), MLS_IV_PLACEHOLDER.to_string(), Some("mls".to_string()), None)
    } else {
        let msg_key = derive_channel_message_key(&msg.channel_id, &msg_uuid)?;
        let (ct, nonce) = encrypt_aes_gcm(&msg_key, &payload_bytes)?;
        (B64.encode(&ct), B64.encode(&nonce), None, None)
    };
    let now = Utc::now();

    if config::configured("VEILANON_SUPABASE_URL") {
        let mut payload = serde_json::json!({
            "ciphertext": ciphertext_b64,
            "iv": iv_b64,
            "edited_at": now.to_rfc3339(),
        });
        if let Some(ref meta) = crypto_meta {
            payload["crypto_meta"] = serde_json::json!(meta);
        }
        if let Err(err) = update_authenticated(
            &state,
            "messages",
            &format!("id=eq.{}", message_id),
            &payload,
        )
        .await
        {
            // Roll back local crypto/ratchet/MLS cache state so local DB matches server on failure.
            // Guard DM session rollback with per-channel lock + CAS timestamp so a concurrent
            // send/receive that ran while the HTTP edit was in flight is never clobbered.
            let _dm_guard = if is_dm {
                Some(dm_session_lock(&msg.channel_id).lock_owned().await)
            } else {
                None
            };
            let db = state.db.read().await;
            if let Some(ref key) = prev_msg_key {
                let _ = db.save_message_key(&msg_uuid, key, Some(&db_key));
            } else {
                let _ = db.delete_message_key(&msg_uuid);
            }
            if is_dm {
                if let Some((peer_id, prev_json, _, _)) = prev_dm_session {
                    let _ = db.save_dm_session_checked(
                        &msg.channel_id,
                        &peer_id,
                        &prev_json,
                        Some(&db_key),
                        post_encrypt_dm_ts,
                    );
                }
            } else if is_e2ee {
                if let Some(ref prev_plain) = prev_mls_plain {
                    super::mls::cache_decrypted_mls_message(
                        &db,
                        &db_key,
                        &msg_uuid,
                        &msg.ciphertext,
                        prev_plain,
                    );
                } else {
                    let _ = db.execute(
                        "DELETE FROM mls_decrypted_cache WHERE message_id = ?1",
                        rusqlite::params![msg_uuid.to_string()],
                    );
                }
            }
            return Err(err);
        }
    }

    {
        let db = state.db.read().await;
        db.update_message_ciphertext(&msg_uuid, &ciphertext_b64, &iv_b64, now.timestamp())?;
        if let Some(ref meta) = crypto_meta {
            db.execute(
                "UPDATE messages SET crypto_meta = ?1 WHERE id = ?2",
                rusqlite::params![meta, msg_uuid.to_string()],
            )?;
        }
    }

    let (sender, attachments) = {
        let db = state.db.read().await;
        let sender = resolve_sender_info(&db, &msg.channel_id, &msg.sender_id, None);
        let mut attachments = sanitize_local_attachments(&msg.attachments);
        populate_attachment_names(&db, Some(&db_key), &mut attachments);
        (sender, attachments)
    };

    Ok(MessageResponse {
        id: msg_uuid.to_string(),
        channel_id: msg.channel_id.to_string(),
        sender_id: msg.sender_id.to_string(),
        sender_name: sender.name,
        sender_avatar_hash: sender.avatar_hash,
        sender_role_color: sender.role_color,
        author_is_bot: sender.is_bot,
        sender_total_game_seconds: sender.total_game_seconds,
        sender_total_music_seconds: sender.total_music_seconds,
        sender_show_activity_badges: sender.show_activity_badges,
        sender_unique_games_count: sender.unique_games_count,
        sender_unique_artists_count: sender.unique_artists_count,
        content: Some(new_content),
        embed: None,
        components: None,
        message_type: format!("{:?}", msg.message_type).to_lowercase(),
        status: format!("{:?}", msg.status).to_lowercase(),
        reply_to_id: msg.reply_to_id.map(|id| id.to_string()),
        pinned: msg.pinned,
        reactions: msg.reactions.clone(),
        attachments,
        edited_at: Some(now.timestamp()),
        created_at: msg.created_at.timestamp(),
        deleted_at: None,
        disappears_at: msg.disappears_at.map(|dt| dt.timestamp()),
    })
}

/// Delete a message
#[tauri::command]
pub async fn delete_message(
    message_id: String,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let msg_uuid = Uuid::parse_str(&message_id)
        .map_err(|_| VeilError::InvalidInput("Invalid message ID".into()))?;
    let identity = state
        .get_or_restore_identity()
        .await
        .clone()
        .ok_or(VeilError::Unauthenticated)?;
    {
        let db = state.db.read().await;

        // Permission gate: own messages always, otherwise a server space requires
        // owner / administrator / manage_messages. DM messages stay author-only.
        let msg = db
            .get_message(&msg_uuid)?
            .ok_or_else(|| VeilError::InvalidInput("Mesaj bulunamadı.".into()))?;
        if msg.sender_id != identity.id {
            let channel = db.get_channel(&msg.channel_id, None).ok().flatten();
            let space_id = channel.and_then(|c| c.space_id);
            let Some(space_id) = space_id else {
                return Err(VeilError::PermissionDenied);
            };
            if !super::spaces::can_moderate(&db, &space_id, &identity.id, "manage_messages")? {
                return Err(VeilError::PermissionDenied);
            }
        }
    }

    // Remote first: never tombstone locally if the server write is rejected.
    if config::configured("VEILANON_SUPABASE_URL") {
        update_authenticated(
            &state,
            "messages",
            &format!("id=eq.{}", message_id),
            &serde_json::json!({
                "deleted_at": Utc::now().to_rfc3339(),
                "content": null,
                "embed": null,
                "components": null,
            }),
        )
        .await?;
    }

    {
        let db = state.db.read().await;
        db.soft_delete_message(&msg_uuid)?;
    }

    info!("Message deleted");
    Ok(())
}

/// Shared remote-first purge. Returns the deleted message ids.
async fn purge_channel_impl(
    state: &AppState,
    ch_uuid: &Uuid,
    limit: u32,
) -> VeilResult<Vec<String>> {
    let mut ids: Vec<String> = Vec::new();

    if config::configured("VEILANON_SUPABASE_URL") {
        super::auth::ensure_supabase_session(state).await;
        let batch: u32 = 500;
        let mut remaining = if limit == 0 { u32::MAX } else { limit };
        loop {
            let take = remaining.min(batch);
            if take == 0 {
                break;
            }
            let rows = super::auth::select_authenticated::<serde_json::Value>(
                state,
                "messages",
                &format!(
                    "channel_id=eq.{}&deleted_at=is.null&select=id&order=server_received_at.desc",
                    ch_uuid
                ),
                None,
                Some(take),
            )
            .await?;
            let batch_ids: Vec<String> = rows
                .into_iter()
                .filter_map(|r| r.get("id").and_then(|v| v.as_str()).map(str::to_string))
                .collect();
            if batch_ids.is_empty() {
                break;
            }
            let deleted_iso = chrono::Utc::now().to_rfc3339();
            for chunk in batch_ids.chunks(50) {
                let filter = format!(
                    "channel_id=eq.{}&id=in.({})&deleted_at=is.null",
                    ch_uuid,
                    chunk.join(",")
                );
                update_authenticated(
                    state,
                    "messages",
                    &filter,
                    &serde_json::json!({
                        "deleted_at": deleted_iso,
                        "content": null,
                        "embed": null,
                        "components": null,
                    }),
                )
                .await?;
            }
            ids.extend(batch_ids.iter().cloned());
            if limit != 0 {
                remaining = remaining.saturating_sub(batch_ids.len() as u32);
            }
        }
    }

    // Remote succeeded (or is not configured): tombstone ALL cleared remote IDs
    // PLUS any local-only unsent rows within the clear scope.
    let mut to_tombstone: Vec<Uuid> = ids
        .iter()
        .filter_map(|s| Uuid::parse_str(s).ok())
        .collect();
    let db = state.db.read().await;
    let local_ids = db.live_message_ids(ch_uuid, limit)?;
    let mut local_only: Vec<Uuid> = Vec::new();
    for lid in local_ids {
        if !to_tombstone.contains(&lid) {
            to_tombstone.push(lid);
            local_only.push(lid);
        }
    }
    let _ = db.tombstone_messages_by_ids(ch_uuid, &to_tombstone)?;
    drop(db);
    for id in local_only {
        ids.push(id.to_string());
    }
    Ok(ids)
}

/// Admin purge for `/clear`: permission-gated, bot-independent bulk tombstone.
/// `count = 0` means "everything"; positive values are batched remotely so
/// `/clear 5000` actually completes instead of hitting a single-request cap.
#[tauri::command]
pub async fn purge_channel_messages(
    channel_id: String,
    count: Option<u32>,
    state: State<'_, AppState>,
) -> Result<Vec<String>, VeilError> {
    let ch_uuid = Uuid::parse_str(&channel_id)
        .map_err(|_| VeilError::InvalidInput("Invalid channel ID".into()))?;
    let identity = state
        .get_or_restore_identity()
        .await
        .clone()
        .ok_or(VeilError::Unauthenticated)?;

    {
        let db = state.db.read().await;
        let channel = db
            .get_channel(&ch_uuid, None)?
            .ok_or_else(|| VeilError::InvalidInput("Kanal bulunamadı.".into()))?;
        let space_id = channel
            .space_id
            .ok_or_else(|| VeilError::PermissionDenied)?;
        if !super::spaces::can_moderate(&db, &space_id, &identity.id, "manage_messages")? {
            return Err(VeilError::PermissionDenied);
        }
    }

    let ids = purge_channel_impl(&state, &ch_uuid, count.unwrap_or(100)).await?;
    let _ = state.app.emit(
        "veilanon:realtime-resync",
        serde_json::json!({ "reason": "purge", "channelId": channel_id }),
    );
    let _ = state.app.emit(
        "messages:purged",
        serde_json::json!({ "channelId": channel_id, "deleted": ids.len() }),
    );
    info!("Channel purged: {} deleted={}", channel_id, ids.len());
    Ok(ids)
}

/// Clear all messages in a channel (permission-gated, remote-first, same purge
/// path as `/clear all`).
#[tauri::command]
pub async fn clear_channel_messages(
    channel_id: String,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let ch_uuid = Uuid::parse_str(&channel_id)
        .map_err(|_| VeilError::InvalidInput("Invalid channel ID".into()))?;
    let identity = state
        .get_or_restore_identity()
        .await
        .clone()
        .ok_or(VeilError::Unauthenticated)?;
    {
        let db = state.db.read().await;
        let channel = db
            .get_channel(&ch_uuid, None)?
            .ok_or_else(|| VeilError::InvalidInput("Kanal bulunamadı.".into()))?;
        let space_id = channel
            .space_id
            .ok_or_else(|| VeilError::PermissionDenied)?;
        if !super::spaces::can_moderate(&db, &space_id, &identity.id, "manage_messages")? {
            return Err(VeilError::PermissionDenied);
        }
    }
    let _ = purge_channel_impl(&state, &ch_uuid, 0).await?;
    let _ = state.app.emit(
        "veilanon:realtime-resync",
        serde_json::json!({ "reason": "purge", "channelId": channel_id }),
    );
    Ok(())
}

/// Idempotent reaction setter RPC (`set_message_reaction`).
/// Falls back to `toggle_message_reaction` only if the server lacks the newer function.
async fn set_reaction_remote(
    state: &AppState,
    msg_uuid: &Uuid,
    emoji: &str,
    add: bool,
) -> VeilResult<Option<Vec<Reaction>>> {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return Ok(None);
    }
    let res = rpc_authenticated(
        state,
        "set_message_reaction",
        &serde_json::json!({
            "p_message_id": msg_uuid.to_string(),
            "p_emoji": emoji,
            "p_add": add,
        }),
    )
    .await;
    let value = match res {
        Ok(v) => v,
        Err(e) if e.to_string().contains("set_message_reaction") => {
            rpc_authenticated(
                state,
                "toggle_message_reaction",
                &serde_json::json!({
                    "p_message_id": msg_uuid.to_string(),
                    "p_emoji": emoji,
                }),
            )
            .await?
        }
        Err(e) => return Err(e),
    };
    let reactions: Vec<Reaction> =
        serde_json::from_value(value).map_err(|_| VeilError::SerializationError)?;
    Ok(Some(reactions))
}

/// Add a reaction
#[tauri::command]
pub async fn add_reaction(
    message_id: String,
    emoji: String,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let msg_uuid = Uuid::parse_str(&message_id)
        .map_err(|_| VeilError::InvalidInput("Invalid message ID".into()))?;
    if emoji.is_empty() {
        return Err(VeilError::InvalidInput("Emoji cannot be empty".into()));
    }
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let actor_id = identity.id;

    match set_reaction_remote(&state, &msg_uuid, &emoji, true).await? {
        Some(remote) => {
            let db = state.db.read().await;
            if db.get_message(&msg_uuid)?.is_some() {
                db.update_message_reactions(&msg_uuid, &remote)?;
            }
        }
        None => {
            let db = state.db.read().await;
            let msg = db
                .get_message(&msg_uuid)?
                .ok_or(VeilError::InvalidInput("Message not found".into()))?;
            let mut reactions = msg.reactions;
            mutate_reactions(&mut reactions, &emoji, actor_id, true);
            db.update_message_reactions(&msg_uuid, &reactions)?;
        }
    }
    let _ = state.app.emit("messages:reactions-changed", serde_json::json!({ "messageId": message_id }));
    Ok(())
}

/// Remove a reaction
#[tauri::command]
pub async fn remove_reaction(
    message_id: String,
    emoji: String,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let msg_uuid = Uuid::parse_str(&message_id)
        .map_err(|_| VeilError::InvalidInput("Invalid message ID".into()))?;
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let actor_id = identity.id;

    match set_reaction_remote(&state, &msg_uuid, &emoji, false).await? {
        Some(remote) => {
            let db = state.db.read().await;
            if db.get_message(&msg_uuid)?.is_some() {
                db.update_message_reactions(&msg_uuid, &remote)?;
            }
        }
        None => {
            let db = state.db.read().await;
            let msg = db
                .get_message(&msg_uuid)?
                .ok_or(VeilError::InvalidInput("Message not found".into()))?;
            let mut reactions = msg.reactions;
            mutate_reactions(&mut reactions, &emoji, actor_id, false);
            db.update_message_reactions(&msg_uuid, &reactions)?;
        }
    }
    let _ = state.app.emit("messages:reactions-changed", serde_json::json!({ "messageId": message_id }));
    Ok(())
}

/// Apply an actor's reaction to the list, adding (dedup) or removing it.
/// Removed reactions with no remaining users are dropped.
fn mutate_reactions(reactions: &mut Vec<Reaction>, emoji: &str, actor_id: Uuid, add: bool) {
    if add {
        if let Some(r) = reactions.iter_mut().find(|r| r.emoji == emoji) {
            if !r.user_ids.contains(&actor_id) {
                r.user_ids.push(actor_id);
            }
            r.count = r.user_ids.len() as u32;
        } else {
            reactions.push(Reaction {
                emoji: emoji.to_string(),
                user_ids: vec![actor_id],
                count: 1,
            });
        }
    } else {
        if let Some(r) = reactions.iter_mut().find(|r| r.emoji == emoji) {
            r.user_ids.retain(|u| *u != actor_id);
            r.count = r.user_ids.len() as u32;
        }
        reactions.retain(|r| !r.user_ids.is_empty());
    }
}

/// Verify whether `actor_id` is authorized to pin or unpin `msg_uuid`:
/// - Space channels require `pin_messages` or `manage_messages` (or owner/admin via `can_moderate`).
/// - DM channels require `actor_id` to be a member of that DM channel.
pub(crate) fn authorize_pin_message(
    db: &crate::db::Database,
    msg_uuid: &Uuid,
    actor_id: &Uuid,
) -> VeilResult<()> {
    let msg = db
        .get_message(msg_uuid)?
        .ok_or_else(|| VeilError::InvalidInput("Mesaj bulunamadı.".into()))?;
    let channel = db.get_channel(&msg.channel_id, None).ok().flatten();
    if let Some(space_id) = channel.and_then(|c| c.space_id) {
        let allowed = super::spaces::can_moderate(db, &space_id, actor_id, "pin_messages")?
            || super::spaces::can_moderate(db, &space_id, actor_id, "manage_messages")?;
        if !allowed {
            return Err(VeilError::PermissionDenied);
        }
    } else {
        let members = db.list_channel_members(&msg.channel_id)?;
        if !members.contains(actor_id) {
            return Err(VeilError::PermissionDenied);
        }
    }
    Ok(())
}

/// Pin a message
#[tauri::command]
pub async fn pin_message(
    message_id: String,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let msg_uuid = Uuid::parse_str(&message_id)
        .map_err(|_| VeilError::InvalidInput("Invalid message ID".into()))?;
    let identity = state
        .get_or_restore_identity()
        .await
        .clone()
        .ok_or(VeilError::Unauthenticated)?;
    {
        let db = state.db.read().await;
        authorize_pin_message(&db, &msg_uuid, &identity.id)?;
    }

    if config::configured("VEILANON_SUPABASE_URL") {
        update_authenticated(
            &state,
            "messages",
            &format!("id=eq.{}", message_id),
            &serde_json::json!({ "pinned": true }),
        )
        .await?;
    }

    let db = state.db.read().await;
    db.execute(
        "UPDATE messages SET pinned = 1 WHERE id = ?1",
        rusqlite::params![message_id],
    )?;

    Ok(())
}

/// Unpin a message
#[tauri::command]
pub async fn unpin_message(
    message_id: String,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let msg_uuid = Uuid::parse_str(&message_id)
        .map_err(|_| VeilError::InvalidInput("Invalid message ID".into()))?;
    let identity = state
        .get_or_restore_identity()
        .await
        .clone()
        .ok_or(VeilError::Unauthenticated)?;
    {
        let db = state.db.read().await;
        authorize_pin_message(&db, &msg_uuid, &identity.id)?;
    }

    if config::configured("VEILANON_SUPABASE_URL") {
        update_authenticated(
            &state,
            "messages",
            &format!("id=eq.{}", message_id),
            &serde_json::json!({ "pinned": false }),
        )
        .await?;
    }

    let db = state.db.read().await;
    db.execute(
        "UPDATE messages SET pinned = 0 WHERE id = ?1",
        rusqlite::params![message_id],
    )?;

    Ok(())
}

/// Mark channel messages as read (local SQLite + tray badge + Supabase `channel_read_states`)
#[tauri::command]
pub async fn mark_as_read(
    channel_id: String,
    last_read_message_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let channel_uuid = Uuid::parse_str(&channel_id)
        .map_err(|_| VeilError::InvalidInput("Invalid channel ID".into()))?;
    let explicit_msg_uuid = last_read_message_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .and_then(|s| Uuid::parse_str(s).ok());
    let now_ts = Utc::now().timestamp();
    let effective_last_msg = {
        let db = state.db.read().await;
        db.mark_channel_read_at(&channel_uuid, explicit_msg_uuid.as_ref(), now_ts)?;
        db.get_channel_row(&channel_uuid)
            .ok()
            .flatten()
            .and_then(|r| r.last_read_message_id)
    };

    super::notifications::refresh_tray_badge_inner(&state).await;

    let identity = state.get_or_restore_identity().await;
    if let Some(identity) = identity.as_ref() {
        if config::configured("VEILANON_SUPABASE_URL") {
            let api = state.network.read().await.api_snapshot();
            let user_id_str = identity.id.to_string();
            let cid_str = channel_uuid.to_string();
            let msg_str = effective_last_msg.map(|id| id.to_string());
            let now_iso = Utc::now().to_rfc3339();
            tokio::spawn(async move {
                let payload = serde_json::json!({
                    "user_id": user_id_str,
                    "channel_id": cid_str,
                    "last_read_message_id": msg_str,
                    "last_read_at": now_iso,
                    "updated_at": now_iso,
                });
                let _ = api
                    .upsert("channel_read_states", &payload, "user_id,channel_id")
                    .await;
            });
        }

        // Only emit an ephemeral read-receipt signal when the user opted in.
        if state.settings.read().await.show_read_receipts {
            let realtime = state.network.read().await.realtime.clone();
            realtime.broadcast(serde_json::json!({
                "type": "read_receipt",
                "channel_id": channel_uuid.to_string(),
                "user_id": identity.id.to_string(),
                "read_at": now_ts,
            }));
        }
    }
    Ok(())
}

/// Pull cross-device `channel_read_states` from Supabase and reconcile monotonic
/// read watermarks into local SQLite. Falls back gracefully (returns `0`) if the
/// table is absent or offline.
#[tauri::command]
pub async fn sync_read_states(state: State<'_, AppState>) -> Result<u32, VeilError> {
    let Some(identity) = state.get_or_restore_identity().await else {
        return Ok(0);
    };
    if !config::configured("VEILANON_SUPABASE_URL") {
        return Ok(0);
    }
    let filter = format!(
        "user_id=eq.{}&select=channel_id,last_read_message_id,last_read_at",
        identity.id
    );
    let rows = match super::auth::select_authenticated::<serde_json::Value>(
        &state,
        "channel_read_states",
        &filter,
        None,
        Some(500),
    )
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            debug!("Skipping remote read-state sync (graceful fallback): {}", e);
            return Ok(0);
        }
    };

    let mut updated_channels: Vec<(String, Option<String>)> = Vec::new();
    {
        let db = state.db.read().await;
        for row in rows {
            let Some(ch_id) = row
                .get("channel_id")
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok())
            else {
                continue;
            };
            let msg_uuid = row
                .get("last_read_message_id")
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok());
            let read_at = row
                .get("last_read_at")
                .and_then(|v| {
                    v.as_i64()
                        .or_else(|| v.as_str().and_then(parse_rfc3339).map(|dt| dt.timestamp()))
                })
                .unwrap_or(0);
            if read_at <= 0 {
                continue;
            }
            if db
                .reconcile_channel_read_state(&ch_id, msg_uuid.as_ref(), read_at)
                .unwrap_or(false)
            {
                updated_channels.push((ch_id.to_string(), msg_uuid.map(|u| u.to_string())));
            }
        }
    }

    let count = updated_channels.len() as u32;
    for (cid, last_id) in updated_channels {
        let _ = state.app.emit(
            "veilanon:channel-unread-updated",
            super::notifications::ChannelUnreadSnapshotEvent {
                channel_id: cid,
                unread_count: 0,
                mention_count: 0,
                mentioned: false,
                last_message_id: last_id,
            },
        );
    }
    if count > 0 {
        super::notifications::refresh_tray_badge_inner(&state).await;
    }
    Ok(count)
}

/// Get pinned messages for a channel
#[tauri::command]
pub async fn get_pinned_messages(
    channel_id: String,
    state: State<'_, AppState>,
) -> Result<Vec<MessageResponse>, VeilError> {
    let channel_uuid = Uuid::parse_str(&channel_id)
        .map_err(|_| VeilError::InvalidInput("Invalid channel ID".into()))?;

    let messages = {
        let db = state.db.read().await;
        db.get_pinned_messages(&channel_uuid)?
    };

    // Pinned panel renders newest-first (as the DB query returns); decrypt_batch
    // normalizes to oldest-first for the ratchet.
    let mut responses = decrypt_batch(&state, &channel_uuid, messages).await?;
    responses.reverse();
    Ok(responses)
}

/// Search messages locally (never sends content to remote)
#[tauri::command]
pub async fn search_messages(
    channel_id: Option<String>,
    query: String,
    limit: Option<u32>,
    state: State<'_, AppState>,
) -> Result<Vec<MessageResponse>, VeilError> {
    // Local search only — decrypts and searches in memory
    // E2EE content NEVER sent to remote search index by default
    if query.len() < 2 {
        return Err(VeilError::InvalidInput("Search query too short".into()));
    }

    let needle = query.to_lowercase();
    let result_limit = limit.unwrap_or(50).min(100) as usize;

    let messages = {
        let db = state.db.read().await;
        match channel_id.as_deref() {
            Some(cid) => {
                let channel_uuid = Uuid::parse_str(cid)
                    .map_err(|_| VeilError::InvalidInput("Invalid channel ID".into()))?;
                db.get_messages(&channel_uuid, None, 100)?
            }
            None => db.get_all_messages(1000)?,
        }
    };

    // Group by channel so DM batches decrypt through their ratchet session.
    let mut by_channel: std::collections::HashMap<Uuid, Vec<Message>> =
        std::collections::HashMap::new();
    for msg in messages {
        by_channel.entry(msg.channel_id).or_default().push(msg);
    }

    let mut responses = Vec::new();
    for (channel, msgs) in by_channel {
        let mut decrypted = decrypt_batch(&state, &channel, msgs).await?;
        // Newest-first, like the DB query used to deliver before the batch was
        // normalized for oldest-first ratchet decryption.
        decrypted.reverse();
        for resp in decrypted {
            let Some(content) = resp.content.as_deref() else { continue };
            if !content.to_lowercase().contains(&needle) {
                continue;
            }
            responses.push(resp);
            if responses.len() >= result_limit {
                break;
            }
        }
        if responses.len() >= result_limit {
            break;
        }
    }

    Ok(responses)
}

// ── Incremental remote sync ─────────────────────────────────────────────────
//
// The old sync pulled `order=client_created_at.asc&limit=200` once and skipped
// every id it already had. Once a channel held 200 messages the window stopped
// moving, so new messages never arrived. The cursor below is the per-channel
// high-water mark of `server_received_at` (immutable, indexed) plus the last
// full reconcile of the recent window (pins/reactions have no server timestamp
// column, so they can only be refreshed by re-reading the newest page).
//
// One call fetches at most `SYNC_MAX_PAGES * SYNC_PAGE_SIZE` new rows, so a
// long offline gap cannot stall the UI; the next poll continues from the saved
// cursor.

/// Page size for one forward/backfill request (server caps at 500).
const SYNC_PAGE_SIZE: u32 = 200;
/// Hard cap on pages per sync call; the cursor makes the next call resume.
const SYNC_MAX_PAGES: u32 = 5;
/// How often the recent window is re-read for pins/reactions/deletes.
const SYNC_RECONCILE_INTERVAL_SECS: i64 = 60;
/// Size of that recent window.
const SYNC_RECONCILE_WINDOW: u32 = 200;

/// Columns every full-row sync query selects.
const SYNC_SELECT: &str = "id,channel_id,sender_id,sender_device_id,ciphertext,iv,crypto_meta,\
message_type,attachments,reactions,schema_version,client_created_at,server_received_at,\
disappears_at,reply_to_id,pinned,edited_at,deleted_at,author_is_bot,content,embed,components";

/// Canonical timestamp shape for PostgREST `timestamptz` comparisons.
fn rfc3339_utc(dt: chrono::DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

fn parse_rfc3339(s: &str) -> Option<chrono::DateTime<Utc>> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

/// Move the cursor forward to `ts` (never backwards: a backfill page must not
/// lower the high-water mark that drives the next forward fetch).
fn advance_cursor(cursor: &mut Option<String>, ts: &str) {
    let Some(new_at) = parse_rfc3339(ts) else { return };
    let replace = cursor
        .as_deref()
        .and_then(parse_rfc3339)
        .map_or(true, |old_at| new_at > old_at);
    if replace {
        *cursor = Some(ts.to_string());
    }
}

/// Read an optional string column from a PostgREST row.
fn row_string(row: &serde_json::Value, key: &str) -> Option<String> {
    row.get(key)
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

/// Serialize an opaque JSON column (`embed`/`components`) for local storage.
fn row_json_text(row: &serde_json::Value, key: &str) -> Option<String> {
    row.get(key)
        .filter(|value| !value.is_null())
        .map(|value| value.to_string())
}

/// Parse a stored bot payload back into the JSON the UI expects.
fn parse_stored_json(value: Option<String>) -> Option<serde_json::Value> {
    value.and_then(|raw| serde_json::from_str(&raw).ok())
}

/// `messages.author_is_bot` from the wire (the bot-api always sets it on rows it
/// writes, and the column exists on the control plane).
fn row_author_is_bot(row: &serde_json::Value) -> bool {
    row.get("author_is_bot")
        .and_then(|v| v.as_bool())
        .or_else(|| {
            row.get("author_is_bot")
                .and_then(|v| v.as_i64())
                .map(|v| v != 0)
        })
        .unwrap_or(false)
}

/// Parse one remote `messages` row into the local model. Returns the row and its
/// `server_received_at` cursor value.
fn remote_row_to_message(
    row: &serde_json::Value,
    channel_uuid: &Uuid,
) -> Option<(Message, Option<String>)> {
    let id = row
        .get("id")
        .and_then(|v| v.as_str())
        .and_then(|s| Uuid::parse_str(s).ok())?;
    let ciphertext = row.get("ciphertext").and_then(|v| v.as_str())?.to_string();
    let iv = row.get("iv").and_then(|v| v.as_str())?.to_string();
    let schema_version = row.get("schema_version").and_then(|v| v.as_i64()).unwrap_or(1) as u8;
    let crypto_meta = row
        .get("crypto_meta")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    // Bot rows are plaintext: bot-api writes the text here and uses the
    // `bot-plaintext` sentinel for the NOT NULL ciphertext/iv columns.
    // Explicitly ignore forged plaintext/bot fields if author_is_bot == false.
    let explicit_non_bot = row.get("author_is_bot").and_then(|v| v.as_bool()) == Some(false);
    let content = row_string(row, "content");
    let plaintext = !explicit_non_bot
        && (is_plaintext_wire_row(
            &ciphertext,
            &iv,
            crypto_meta.as_deref(),
            content.as_deref(),
        ) || row_author_is_bot(row));
    let sender_device = row
        .get("sender_device_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let sender_id = row
        .get("sender_id")
        .and_then(|v| v.as_str())
        .and_then(|s| Uuid::parse_str(s).ok())
        .unwrap_or_else(Uuid::nil);
    let reply_to_id = row
        .get("reply_to_id")
        .and_then(|v| v.as_str())
        .and_then(|s| Uuid::parse_str(s).ok());
    let pinned = row.get("pinned").and_then(|v| v.as_bool()).unwrap_or(false);
    let created_at = row
        .get("client_created_at")
        .and_then(|v| v.as_str())
        .and_then(parse_rfc3339)
        .unwrap_or_else(Utc::now);
    let disappears_at = row
        .get("disappears_at")
        .and_then(|v| v.as_str())
        .and_then(parse_rfc3339);
    let edited_at = row
        .get("edited_at")
        .and_then(|v| v.as_str())
        .and_then(parse_rfc3339);
    let deleted_at = row
        .get("deleted_at")
        .and_then(|v| v.as_str())
        .and_then(parse_rfc3339);
    let server_received_at = row
        .get("server_received_at")
        .and_then(|v| v.as_str())
        // Canonicalize to a `...Z` timestamp: the raw PostgREST value carries a
        // `+00:00` offset, and a literal `+` in a query string decodes as a
        // space (which would make the next `gte.` cursor invalid).
        .map(|s| {
            parse_rfc3339(s)
                .map(rfc3339_utc)
                .unwrap_or_else(|| s.to_string())
        });

    let msg_type = match row
        .get("message_type")
        .and_then(|v| v.as_str())
        .unwrap_or("text")
    {
        "image" => MessageType::Image,
        "video" => MessageType::Video,
        "audio" => MessageType::Audio,
        "file" => MessageType::File,
        "system" => MessageType::System,
        "call" => MessageType::Call,
        _ => MessageType::Text,
    };

    let attachments: Vec<AttachmentRef> = row
        .get("attachments")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let reactions: Vec<Reaction> = row
        .get("reactions")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();

    Some((
        Message {
            id,
            channel_id: *channel_uuid,
            sender_id,
            sender_device_id: Uuid::parse_str(&sender_device).unwrap_or_default(),
            content: if plaintext { content } else { None },
            ciphertext,
            iv,
            crypto_meta,
            message_type: msg_type,
            // A plaintext bot row is already final on the server.
            status: MessageStatus::Sent,
            reply_to_id,
            pinned,
            reactions,
            attachments,
            edited_at,
            created_at,
            deleted_at,
            disappears_at,
            schema_version,
        },
        server_received_at,
    ))
}

/// Resolve `sender_device_id -> owning user` once, lazily (older rows have no
/// `sender_id`). Only called when a row actually needs it.
async fn load_device_owners(state: &AppState) -> HashMap<String, Uuid> {
    let mut owners = HashMap::new();
    let api = state.network.read().await.api_snapshot();
    let devices: Vec<serde_json::Value> = api
        .select("devices", "select=id,user_id", None, Some(500))
        .await
        .unwrap_or_default();
    for d in devices {
        if let (Some(id), Some(uid)) = (
            d.get("id").and_then(|v| v.as_str()),
            d.get("user_id").and_then(|v| v.as_str()),
        ) {
            if let (Ok(dev), Ok(usr)) = (Uuid::parse_str(id), Uuid::parse_str(uid)) {
                owners.insert(dev.to_string(), usr);
            }
        }
    }
    owners
}

/// Cache a sender profile locally (best effort) so responses can carry a name
/// and avatar without another round trip. Bot accounts also get their local
/// `is_bot` flag set, which is what makes later plaintext classification work
/// even after the wire `author_is_bot` flag is gone.
async fn ensure_sender_profile(state: &AppState, sender_id: &Uuid) {
    let has_profile = {
        let db = state.db.read().await;
        db.get_profile_by_id(sender_id)
            .ok()
            .flatten()
            .map_or(false, |(uname, dname, _, _, _)| {
                !uname.trim().is_empty() && !dname.trim().is_empty()
            })
    };
    if has_profile {
        return;
    }
    let api = state.network.read().await.api_snapshot();
    let filter = format!(
        "id=eq.{}&select=id,username,display_name,avatar_hash,is_bot",
        sender_id
    );
    if let Ok(rows) = api
        .select::<serde_json::Value>("users", &filter, None, Some(1))
        .await
    {
        if let Some(u) = rows.first() {
            let uname = u.get("username").and_then(|v| v.as_str()).unwrap_or("");
            let disp = u
                .get("display_name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let av = u.get("avatar_hash").and_then(|v| v.as_str());
            let is_bot = u.get("is_bot").and_then(|v| v.as_bool()).unwrap_or(false);
            let db = state.db.read().await;
            let _ = db.upsert_profile(sender_id, uname, disp, av, None, None, None, None, None);
            if is_bot {
                let _ = db.set_profile_bot(sender_id, true);
            }
        }
    }
}

/// Mark a sender as a bot when the wire row says so. This runs before the row
/// is merged so the local profile cache and `stores_plaintext_content` agree
/// even on the very first row of a bot.
async fn mark_sender_bot_if_needed(state: &AppState, row: &serde_json::Value, sender_id: &Uuid) {
    if sender_id.is_nil() || !row_author_is_bot(row) {
        return;
    }
    let db = state.db.read().await;
    if !db.profile_is_bot(sender_id) {
        let _ = db.set_profile_bot(sender_id, true);
    }
}

/// One realtime `messages` row change, already applied to the local store.
pub(crate) enum RealtimeMessageChange {
    /// The row was inserted/updated locally. `response` is present when the UI
    /// should patch (or insert) the bubble immediately; `None` means "nothing
    /// the UI would render actually changed".
    Upserted {
        channel_id: String,
        response: Option<MessageResponse>,
    },
    /// The row was tombstoned; the UI must drop the bubble now.
    Deleted {
        channel_id: String,
        message_id: String,
        deleted_at: i64,
    },
}

/// Read an RFC3339 column (`deleted_at`/`edited_at`) as unix seconds.
fn row_timestamp(row: &serde_json::Value, key: &str) -> Option<i64> {
    row.get(key)
        .and_then(|v| v.as_str())
        .and_then(parse_rfc3339)
        .map(|dt| dt.timestamp())
}

/// Apply one Supabase `postgres_changes` row for `public.messages`.
///
/// This is the realtime counterpart of [`sync_messages`]. The poll can only see
/// rows that moved the immutable `server_received_at` cursor, or an `edited_at`/
/// `deleted_at` within the reconcile window — an edit, pin or reaction on an
/// older message (and every hard DELETE) would otherwise stay invisible until a
/// full reload. Applying the row here also fixes the ordering problem: the UI
/// gets the decrypted row immediately instead of waiting for the next poll.
pub(crate) async fn apply_realtime_message_change(
    state: &AppState,
    change_type: &str,
    record: &serde_json::Value,
    old_record: &serde_json::Value,
) -> Option<RealtimeMessageChange> {
    let is_delete = change_type.eq_ignore_ascii_case("delete");
    // A DELETE carries only `old_record`. The app soft-deletes (UPDATE setting
    // `deleted_at`), so both shapes are treated as a tombstone.
    let row = if is_delete { old_record } else { record };
    if !row.is_object() {
        debug!(
            "Realtime message {} without a usable row payload — skipped",
            change_type
        );
        return None;
    }
    let id = row
        .get("id")
        .and_then(|v| v.as_str())
        .and_then(|s| Uuid::parse_str(s).ok())?;
    let existing = {
        let db = state.db.read().await;
        db.get_message(&id).ok().flatten()
    };
    // `channel_id` can be absent when the server has no REPLICA IDENTITY FULL;
    // the local row still knows where the message belongs.
    let channel_id = row
        .get("channel_id")
        .and_then(|v| v.as_str())
        .and_then(|s| Uuid::parse_str(s).ok())
        .or_else(|| existing.as_ref().map(|m| m.channel_id))?;

    let deleted_at = if is_delete {
        // A hard DELETE has no `deleted_at`: tombstone at receipt time so a
        // stale page fetch can never re-materialise the row.
        Some(row_timestamp(row, "deleted_at").unwrap_or_else(|| Utc::now().timestamp()))
    } else {
        row_timestamp(row, "deleted_at")
    };

    if let Some(deleted_at) = deleted_at {
        match {
            let db = state.db.read().await;
            db.apply_remote_tombstone(&id, deleted_at)
        } {
            Ok(newly_deleted) => info!(
                "REALTIME_MESSAGE_DELETE channel={} message={} newly_deleted={}",
                channel_id, id, newly_deleted
            ),
            Err(e) => warn!(
                "Could not apply realtime tombstone {} for channel {}: {}",
                id, channel_id, e
            ),
        }
        return Some(RealtimeMessageChange::Deleted {
            channel_id: channel_id.to_string(),
            message_id: id.to_string(),
            deleted_at,
        });
    }

    let (msg, _server_ts) = remote_row_to_message(row, &channel_id)?;
    mark_sender_bot_if_needed(state, row, &msg.sender_id).await;
    let plaintext = {
        let db = state.db.read().await;
        is_plaintext_message(&msg, db.profile_is_bot(&msg.sender_id))
    };
    // Only a content (ciphertext) edit needs a decrypt pass. A pin/reaction or
    // attachment-only change must not be turned into a "locked" placeholder by
    // a ratchet/MLS retry that has nothing new to decrypt.
    let ciphertext_changed = existing.as_ref().map_or(true, |prev| {
        prev.ciphertext != msg.ciphertext
            || prev.iv != msg.iv
            || prev.crypto_meta != msg.crypto_meta
            || prev.content != msg.content
    });
    let outcome = {
        let db = state.db.read().await;
        db.upsert_remote_message(&msg)
    };
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(e) => {
            warn!(
                "Could not apply realtime message {} for channel {}: {}",
                id, channel_id, e
            );
            return None;
        }
    };
    if plaintext && row_author_is_bot(row) {
        let embed = row_json_text(row, "embed");
        let components = row_json_text(row, "components");
        let db = state.db.read().await;
        if let Err(e) = db.update_bot_message_payload(
            &msg.id,
            msg.content.as_deref(),
            embed.as_deref(),
            components.as_deref(),
        ) {
            warn!("Could not store realtime bot payload for message {}: {}", id, e);
        }
    }
    // A local-only row belongs to the send pipeline: its status must not be
    // finalised from a server echo (the row itself was refreshed above). Bot
    // plaintext is the exception — it is never a local send, and a stale
    // `locked`/`waiting_key` status must be normalised back to `sent`.
    if matches!(
        outcome.local_status,
        Some(
            MessageStatus::Failed
                | MessageStatus::Queued
                | MessageStatus::WaitingKey
                | MessageStatus::Sending
        )
    ) && !plaintext
    {
        debug!(
            "REALTIME_MESSAGE_LOCAL_ONLY channel={} message={} status={:?} action=keep_local_state",
            channel_id, id, outcome.local_status
        );
        return None;
    }
    if !outcome.changed && !plaintext {
        return None;
    }
    if !msg.sender_id.is_nil() {
        ensure_sender_profile(state, &msg.sender_id).await;
    }

    if ciphertext_changed || plaintext {
        match decrypt_batch(state, &channel_id, vec![msg]).await {
            Ok(mut responses) => {
                let response = responses.pop();
                return Some(RealtimeMessageChange::Upserted {
                    channel_id: channel_id.to_string(),
                    response,
                });
            }
            Err(e) => {
                // The row is already persisted; the next sync retries the
                // decrypt. Never block the realtime loop on a key problem.
                warn!(
                    "Could not decrypt realtime message {} for channel {}: {}",
                    id, channel_id, e
                );
                return None;
            }
        }
    }

    // Metadata-only change: the UI already holds the plaintext, so send the row
    // with `content: None` and let the store patch pinned/reactions/editedAt.
    let identity = state.get_or_restore_identity().await;
    let sender = {
        let db = state.db.read().await;
        resolve_sender_info(&db, &channel_id, &msg.sender_id, identity.as_ref())
    };
    let mut response = response_from_message(&msg, String::new(), sender);
    if plaintext {
        response.author_is_bot = true;
        response.status = "sent".to_string();
    }
    response.content = None;
    Some(RealtimeMessageChange::Upserted {
        channel_id: channel_id.to_string(),
        response: Some(response),
    })
}

/// Merge one remote row into the local store. Returns its `server_received_at`
/// so the caller can advance the cursor.
///
/// Locally unconfirmed rows (`failed`/`queued`/`waiting_key`/`sending`) are
/// upserted (ciphertext/pins/reactions refresh) but kept out of `merged` so the
/// decrypt pass never rewrites them as `locked`: a failed send must stay failed
/// and retryable.
#[allow(clippy::too_many_arguments)]
async fn merge_remote_row(
    state: &AppState,
    channel_uuid: &Uuid,
    row: &serde_json::Value,
    owners: &mut HashMap<String, Uuid>,
    owners_loaded: &mut bool,
    seen: &mut std::collections::HashSet<Uuid>,
    merged: &mut Vec<Message>,
    fresh_ids: &mut std::collections::HashSet<String>,
) -> Option<String> {
    let (mut msg, server_ts) = remote_row_to_message(row, channel_uuid)?;
    if msg.sender_id.is_nil() {
        if !*owners_loaded {
            *owners = load_device_owners(state).await;
            *owners_loaded = true;
        }
        if let Some(owner) = owners.get(&msg.sender_device_id.to_string()) {
            msg.sender_id = *owner;
        }
    }
    mark_sender_bot_if_needed(state, row, &msg.sender_id).await;
    let plaintext = {
        let db = state.db.read().await;
        is_plaintext_message(&msg, db.profile_is_bot(&msg.sender_id))
    };
    let outcome = {
        let db = state.db.read().await;
        db.upsert_remote_message(&msg)
    };
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(e) => {
            warn!(
                "Could not merge remote message {} for channel {}: {}",
                msg.id, channel_uuid, e
            );
            return server_ts;
        }
    };
    if plaintext && row_author_is_bot(row) {
        let embed = row_json_text(row, "embed");
        let components = row_json_text(row, "components");
        let db = state.db.read().await;
        if let Err(e) = db.update_bot_message_payload(
            &msg.id,
            msg.content.as_deref(),
            embed.as_deref(),
            components.as_deref(),
        ) {
            warn!("Could not store bot payload for message {}: {}", msg.id, e);
        }
    }
    if !seen.insert(msg.id) {
        return server_ts;
    }
    if matches!(
        outcome.local_status,
        Some(
            MessageStatus::Failed
                | MessageStatus::Queued
                | MessageStatus::WaitingKey
                | MessageStatus::Sending
        )
    ) && !plaintext
    {
        debug!(
            "SYNC_ROW_LOCAL_ONLY channel={} message={} status={:?} action=keep_local_state",
            channel_uuid,
            msg.id,
            outcome.local_status
        );
        return server_ts;
    }
    if outcome.changed || (plaintext && outcome.local_status != Some(MessageStatus::Sent)) {
        if !msg.sender_id.is_nil() {
            // Only rows that will be rendered need a profile lookup; unchanged
            // reconcile rows must not cost one query each.
            ensure_sender_profile(state, &msg.sender_id).await;
        }
        if outcome.local_status.is_none() {
            fresh_ids.insert(msg.id.to_string());
        }
        merged.push(msg);
    }
    server_ts
}

/// Fetch one page of remote rows using a lock-free `ApiClient` snapshot and
/// one automatic Supabase session refresh on 401/403 so expired tokens do not
/// drop realtime sync onto the 30s fallback timer.
async fn fetch_remote_rows(
    state: &AppState,
    filter: &str,
    order: Option<&str>,
    limit: u32,
) -> VeilResult<Vec<serde_json::Value>> {
    let api = state.network.read().await.api_snapshot();
    match api
        .select::<serde_json::Value>("messages", filter, order, Some(limit))
        .await
    {
        Ok(rows) => Ok(rows),
        Err(VeilError::Unauthenticated) | Err(VeilError::PermissionDenied) => {
            if !super::auth::force_refresh_supabase_session(state).await {
                return Err(VeilError::Unauthenticated);
            }
            let refreshed_api = state.network.read().await.api_snapshot();
            refreshed_api
                .select::<serde_json::Value>("messages", filter, order, Some(limit))
                .await
        }
        Err(e) => Err(e),
    }
}

pub(crate) struct SyncMessagesOutcome {
    pub messages: Vec<MessageResponse>,
    pub fresh_ids: std::collections::HashSet<String>,
    pub newly_unlocked_ids: Vec<String>,
}

static SYNC_CHANNEL_LOCKS: OnceLock<StdMutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>> =
    OnceLock::new();

fn sync_channel_lock(channel_id: Uuid) -> Arc<tokio::sync::Mutex<()>> {
    let map = SYNC_CHANNEL_LOCKS.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(channel_id)
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn should_emit_tombstone_to_ui(
    newly_tombstoned_locally: bool,
    deleted_ts: i64,
    recent_cutoff_ts: i64,
) -> bool {
    newly_tombstoned_locally || deleted_ts >= recent_cutoff_ts
}

/// Pull remote ciphertext rows for a channel and merge them into the local
/// store (idempotent by message id). Returns the freshly inserted rows,
/// decrypted, so the UI can render them without a full reload.
#[tauri::command]
pub async fn sync_messages(
    channel_id: String,
    state: State<'_, AppState>,
) -> Result<Vec<MessageResponse>, VeilError> {
    let outcome = sync_messages_inner(&state, &channel_id).await?;
    super::notifications::process_incoming_messages(
        &state,
        &channel_id,
        &outcome.messages,
        &outcome.fresh_ids,
        &outcome.newly_unlocked_ids,
        false,
    )
    .await;
    Ok(outcome.messages)
}

pub(crate) async fn sync_messages_inner(
    state: &AppState,
    channel_id: &str,
) -> Result<SyncMessagesOutcome, VeilError> {
    let channel_uuid = Uuid::parse_str(channel_id)
        .map_err(|_| VeilError::InvalidInput("Invalid channel ID".into()))?;

    let url_set = config::configured("VEILANON_SUPABASE_URL");
    if !url_set {
        return Ok(SyncMessagesOutcome {
            messages: Vec::new(),
            fresh_ids: std::collections::HashSet::new(),
            newly_unlocked_ids: Vec::new(),
        });
    }
    // Serialize per channel so concurrent realtime & poll syncs cannot interleave
    // DM ratchet consumption or miss `fresh_ids`.
    let ch_lock = sync_channel_lock(channel_uuid);
    let _ch_guard = ch_lock.lock().await;

    // `AppState` reference so helpers stay free of Tauri State wrappers.
    let app: &AppState = state;

    // Ensure channel and its members exist locally in SQLite
    let mut hydrated_is_dm = false;
    {
        let db = state.db.read().await;
        let has_channel = db.channel_type_of(&channel_uuid)?.is_some();
        drop(db);

        if !has_channel {
            let mut hydrated_space_id: Option<Uuid> = None;
            let ch_filter = format!("id=eq.{}", channel_uuid);
            if let Ok(ch_rows) = super::auth::select_authenticated::<serde_json::Value>(
                app,
                "channels",
                &ch_filter,
                None,
                Some(1),
            )
            .await
            {
                if let Some(ch) = ch_rows.first() {
                    let cname = ch.get("name").and_then(|v| v.as_str()).unwrap_or("Sohbet");
                    let ctype_str = ch.get("channel_type").and_then(|v| v.as_str()).unwrap_or("dm");
                    let ctype = if ctype_str == "group_dm" || ctype_str == "group_direct_message" {
                        ChannelType::GroupDirectMessage
                    } else if ctype_str == "voice" {
                        ChannelType::Voice
                    } else if ctype_str == "announcement" {
                        ChannelType::Announcement
                    } else if ctype_str == "forum" {
                        ChannelType::Forum
                    } else if ctype_str == "dm" || ctype_str == "direct_message" {
                        ChannelType::DirectMessage
                    } else {
                        ChannelType::Text
                    };
                    let pos = ch.get("position").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                    let is_nsfw = ch.get("is_nsfw").and_then(|v| v.as_bool()).unwrap_or(false);
                    let is_e2ee = ch.get("is_e2ee").and_then(|v| v.as_bool()).unwrap_or(true);
                    let space_id = ch.get("space_id").and_then(|v| v.as_str()).and_then(|s| Uuid::parse_str(s).ok());
                    hydrated_space_id = space_id;
                    hydrated_is_dm = space_id.is_none()
                        && matches!(ctype, ChannelType::DirectMessage | ChannelType::GroupDirectMessage);
                    let channel = crate::models::channel::Channel {
                        id: channel_uuid,
                        space_id,
                        name: cname.to_string(),
                        channel_type: ctype,
                        position: pos,
                        topic: None,
                        is_nsfw,
                        is_e2ee,
                        slow_mode_seconds: 0,
                        permission_overrides: Vec::new(),
                        created_at: chrono::Utc::now(),
                        last_message_id: None,
                        unread_count: 0,
                        mentioned: false,
                    };
                    let db = state.db.read().await;
                    let db_key = state.get_db_key().await;
                    let _ = db.upsert_channel(&channel, db_key.as_ref());
                }
            }

            let mut already_member = false;
            let self_uid = state.get_or_restore_identity().await.map(|i| i.id);
            let cm_filter = format!("channel_id=eq.{}", channel_uuid);
            if let Ok(cm_rows) = super::auth::select_authenticated::<serde_json::Value>(
                app,
                "channel_members",
                &cm_filter,
                None,
                Some(50),
            )
            .await
            {
                let db = state.db.read().await;
                for m in cm_rows {
                    if let Some(uid_str) = m.get("user_id").and_then(|v| v.as_str()) {
                        if let Ok(uid) = Uuid::parse_str(uid_str) {
                            if Some(uid) == self_uid {
                                already_member = true;
                            }
                            let _ = db.add_channel_member(&channel_uuid, &uid);
                        }
                    }
                }
            }

            // Never attempt client-side `channel_members` upsert on server channels
            // (triggers 403 RLS for non-managers); only repair missing DM membership.
            if hydrated_space_id.is_none() && !already_member {
                if let Some(identity) = state.get_or_restore_identity().await.as_ref() {
                    super::auth::ensure_supabase_session(app).await;
                    let member_row = serde_json::json!({
                        "channel_id": channel_uuid.to_string(),
                        "user_id": identity.id.to_string(),
                    });
                    let first = {
                        let api = state.network.read().await.api_snapshot();
                        api.upsert("channel_members", &member_row, "channel_id,user_id").await
                    };
                    if matches!(first, Err(VeilError::Unauthenticated | VeilError::PermissionDenied))
                        && super::auth::force_refresh_supabase_session(app).await
                    {
                        let api = state.network.read().await.api_snapshot();
                        let _ = api.upsert("channel_members", &member_row, "channel_id,user_id").await;
                    }
                }
            }

            if hydrated_is_dm {
                let _ = state.app.emit(
                    "channels:changed",
                    serde_json::json!({ "channelId": channel_uuid.to_string() }),
                );
            }
        }
    }

    // ── Cursor + paging ─────────────────────────────────────────────────────
    let (local_count, cursor, last_reconcile) = {
        let db = state.db.read().await;
        let count: i64 = db.query_row(
            "SELECT COUNT(*) FROM messages WHERE channel_id = ?1 AND deleted_at IS NULL",
            rusqlite::params![channel_uuid.to_string()],
            |r| r.get(0),
        )?;
        // A wiped/reinstalled local store must not inherit an old high-water
        // mark, or the whole history would look "already synced".
        let stored = if count == 0 {
            None
        } else {
            db.load_message_sync_state(&channel_uuid)?
        };
        match stored {
            Some((cursor, reconcile)) => (count, cursor, reconcile),
            None => (count, None, None),
        }
    };
    let initial_sync = cursor.is_none();
    let now_ts = Utc::now().timestamp();
    let reconcile_due = !initial_sync
        && last_reconcile.map_or(true, |last| now_ts - last >= SYNC_RECONCILE_INTERVAL_SECS);

    let mut merged: Vec<Message> = Vec::new();
    let mut fresh_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    // `seen` keeps one decrypt attempt per row even when a page boundary or the
    // reconcile window re-reads the same id.
    let mut seen: std::collections::HashSet<Uuid> = std::collections::HashSet::new();
    let mut new_cursor = cursor.clone();
    let mut owners: HashMap<String, Uuid> = HashMap::new();
    let mut owners_loaded = false;
    let mut tombstones: Vec<(Uuid, i64)> = Vec::new();
    let mut reconcile_at = last_reconcile;
    let mut page_capped = false;
    let mut tombstoned = 0usize;

    if let Some(start) = cursor.clone() {
        // Forward paging: everything the server received after the newest row
        // we know. `gte` (not `gt`) re-reads the boundary row, which the id
        // merge makes harmless and which prevents same-timestamp rows from
        // being skipped when a page ends between them.
        let mut page_cursor = start;
        let mut pages = 0u32;
        while pages < SYNC_MAX_PAGES {
            pages += 1;
            let filter = format!(
                "channel_id=eq.{channel_uuid}&deleted_at=is.null&server_received_at=gte.{}&select={SYNC_SELECT}",
                page_cursor
            );
            let rows = match fetch_remote_rows(
                app,
                &filter,
                Some("server_received_at.asc,id.asc"),
                SYNC_PAGE_SIZE,
            )
            .await
            {
                Ok(rows) => rows,
                Err(e) => {
                    error!("Message sync pull failed for channel {}: {}", channel_uuid, e);
                    return Err(e);
                }
            };
            let page_len = rows.len();
            let mut last_ts: Option<String> = None;
            for row in rows.iter() {
                if let Some(ts) = merge_remote_row(
                    app,
                    &channel_uuid,
                    row,
                    &mut owners,
                    &mut owners_loaded,
                    &mut seen,
                    &mut merged,
                    &mut fresh_ids,
                )
                .await
                {
                    advance_cursor(&mut new_cursor, &ts);
                    last_ts = Some(ts);
                }
            }
            if page_len < SYNC_PAGE_SIZE as usize {
                break;
            }
            match last_ts {
                // Advance to the last row of the page; a full page of identical
                // timestamps would loop, so bail out instead.
                Some(ts) if ts != page_cursor => page_cursor = ts,
                _ => {
                    debug!(
                        "SYNC_PAGE_NO_PROGRESS channel={} cursor={}",
                        channel_uuid, page_cursor
                    );
                    break;
                }
            }
            if pages == SYNC_MAX_PAGES {
                page_capped = true;
            }
        }
    } else {
        // First sync for this store: take the newest page, then walk backwards
        // until the fetched window overlaps history we already have (or the
        // page cap is hit). This repairs a gap left by the old fixed-200 pull
        // without downloading an entire channel.
        let mut older_than: Option<String> = None;
        let mut pages = 0u32;
        while pages < SYNC_MAX_PAGES {
            pages += 1;
            let filter = match &older_than {
                Some(ts) => format!(
                    "channel_id=eq.{channel_uuid}&deleted_at=is.null&server_received_at=lt.{ts}&select={SYNC_SELECT}"
                ),
                None => format!(
                    "channel_id=eq.{channel_uuid}&deleted_at=is.null&select={SYNC_SELECT}"
                ),
            };
            let rows = match fetch_remote_rows(
                app,
                &filter,
                Some("server_received_at.desc"),
                SYNC_PAGE_SIZE,
            )
            .await
            {
                Ok(rows) => rows,
                Err(e) => {
                    error!("Message sync pull failed for channel {}: {}", channel_uuid, e);
                    return Err(e);
                }
            };
            if rows.is_empty() {
                break;
            }
            let page_len = rows.len();
            let mut bridged = false;
            let mut oldest: Option<String> = None;
            for row in rows.iter() {
                // Overlap with an already-known row means the gap is closed.
                if let Some(id) = row
                    .get("id")
                    .and_then(|v| v.as_str())
                    .and_then(|s| Uuid::parse_str(s).ok())
                {
                    let exists = {
                        let db = state.db.read().await;
                        db.get_message(&id).ok().flatten().is_some()
                    };
                    if exists {
                        bridged = true;
                    }
                }
                if let Some(ts) = merge_remote_row(
                    app,
                    &channel_uuid,
                    row,
                    &mut owners,
                    &mut owners_loaded,
                    &mut seen,
                    &mut merged,
                    &mut fresh_ids,
                )
                .await
                {
                    let older_at = oldest.as_deref().and_then(parse_rfc3339);
                    let this_at = parse_rfc3339(&ts);
                    if older_at.map_or(true, |old| this_at.map_or(false, |new| new < old)) {
                        oldest = Some(ts.clone());
                    }
                    advance_cursor(&mut new_cursor, &ts);
                }
            }
            if page_len < SYNC_PAGE_SIZE as usize || bridged {
                break;
            }
            match oldest {
                Some(ts) if older_than.as_deref() != Some(ts.as_str()) => older_than = Some(ts),
                _ => break,
            }
        }
        // The newest window was just read in full; start the reconcile clock.
        reconcile_at = Some(now_ts);
    }

    // ── Updates (pins/reactions/edits/tombstones) ───────────────────────────
    //
    // Pins and reactions have no server-side timestamp column, so ranges cannot
    // find them: re-read the recent window and let the id-keyed upsert apply
    // only real differences. Edits/deletes carry timestamps and are also pulled
    // by range so an old row is still corrected.
    if reconcile_due {
        let mut recent_ok = false;
        let mut edited_ok = false;
        let recent_filter =
            format!("channel_id=eq.{channel_uuid}&deleted_at=is.null&select={SYNC_SELECT}");
        match fetch_remote_rows(
            app,
            &recent_filter,
            Some("server_received_at.desc"),
            SYNC_RECONCILE_WINDOW,
        )
        .await
        {
            Ok(rows) => {
                recent_ok = true;
                for row in rows.iter() {
                    let _ = merge_remote_row(
                        app,
                        &channel_uuid,
                        row,
                        &mut owners,
                        &mut owners_loaded,
                        &mut seen,
                        &mut merged,
                        &mut fresh_ids,
                    )
                    .await;
                }
            }
            Err(e) => debug!(
                "SYNC_RECONCILE_WINDOW_FAILED channel={} error={}",
                channel_uuid, e
            ),
        }

        // Five seconds of overlap so a row that lands between the reconcile
        // clock and the query is not missed.
        let since = last_reconcile.map(|t| t - 5).unwrap_or(now_ts - 3600);
        let since_iso =
            rfc3339_utc(chrono::DateTime::from_timestamp(since, 0).unwrap_or_else(Utc::now));

        let edited_filter = format!(
            "channel_id=eq.{channel_uuid}&deleted_at=is.null&edited_at=not.is.null&edited_at=gte.{since_iso}&select={SYNC_SELECT}"
        );
        if let Ok(rows) =
            fetch_remote_rows(app, &edited_filter, Some("edited_at.asc"), SYNC_PAGE_SIZE).await
        {
            edited_ok = true;
            for row in rows.iter() {
                let _ = merge_remote_row(
                    app,
                    &channel_uuid,
                    row,
                    &mut owners,
                    &mut owners_loaded,
                    &mut seen,
                    &mut merged,
                    &mut fresh_ids,
                )
                .await;
            }
        }

        if recent_ok && edited_ok {
            reconcile_at = Some(now_ts);
        }
    }

    // Scope deleted-row polling to recent deletes after initial sync so we don't
    // re-fetch and replay 200 historical tombstones on every 30 s sync.
    let deleted_since_ts = last_reconcile
        .or_else(|| {
            cursor
                .as_deref()
                .and_then(parse_rfc3339)
                .map(|dt| dt.timestamp())
        })
        .map(|ts| ts.saturating_sub(30));
    let deleted_filter = match deleted_since_ts {
        Some(ts) => {
            let since_iso = rfc3339_utc(
                chrono::DateTime::from_timestamp(ts, 0).unwrap_or_else(Utc::now),
            );
            format!(
                "channel_id=eq.{channel_uuid}&deleted_at=not.is.null&deleted_at=gte.{since_iso}&select=id,deleted_at"
            )
        }
        None => format!(
            "channel_id=eq.{channel_uuid}&deleted_at=not.is.null&select=id,deleted_at"
        ),
    };
    if let Ok(rows) =
        fetch_remote_rows(app, &deleted_filter, Some("deleted_at.desc"), SYNC_PAGE_SIZE).await
    {
        for row in rows {
            let Some(id) = row
                .get("id")
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok())
            else {
                continue;
            };
            let Some(deleted_ts) = row
                .get("deleted_at")
                .and_then(|v| v.as_str())
                .and_then(|s| parse_rfc3339(s).map(|dt| dt.timestamp()))
            else {
                continue;
            };
            tombstones.push((id, deleted_ts));
        }
    }

    // Apply tombstones before decrypting: a deleted row must not be re-decrypted
    // (its ciphertext is gone) nor returned as a fresh bubble. Only forward newly
    // tombstoned or recent deletes to the UI so old tombstones don't flood caches.
    let tombstone_recent_cutoff = now_ts - 120;
    let mut tombstone_ui: Vec<(Uuid, i64)> = Vec::new();
    let mut tombstone_seen: std::collections::HashSet<Uuid> = std::collections::HashSet::new();
    for (id, deleted_ts) in tombstones {
        if !tombstone_seen.insert(id) {
            continue;
        }
        let result = {
            let db = state.db.read().await;
            db.apply_remote_tombstone(&id, deleted_ts)
        };
        let mut newly_tombstoned = false;
        match result {
            Ok(true) => {
                merged.retain(|m| m.id != id);
                tombstoned += 1;
                newly_tombstoned = true;
            }
            Ok(false) => {}
            Err(e) => warn!(
                "Could not apply remote tombstone {} for channel {}: {}",
                id, channel_uuid, e
            ),
        }
        if should_emit_tombstone_to_ui(newly_tombstoned, deleted_ts, tombstone_recent_cutoff) {
            tombstone_ui.push((id, deleted_ts));
        }
    }

    // Retry local rows that arrived before their key/session did: they were
    // written as ciphertext with status `locked` and would otherwise be
    // skipped forever by the idempotent merge above.
    let mut retry_rows: Vec<Message> = {
        let db = state.db.read().await;
        db.get_messages(&channel_uuid, None, 100)?
            .into_iter()
            .filter(|m| m.status == MessageStatus::Locked)
            .filter(|m| !merged.iter().any(|f| f.id == m.id))
            .collect()
    };
    let retried = retry_rows.len();

    let mut to_decrypt = merged;
    to_decrypt.append(&mut retry_rows);

    let (mut responses, newly_unlocked_ids) =
        decrypt_batch_tracked(state, &channel_uuid, to_decrypt).await?;

    // Tombstones travel back to the UI so the bubble disappears without a
    // reload (MessageList drops anything with `deletedAt`), even when the local
    // row was already gone or never existed.
    if !tombstone_ui.is_empty() {
        let identity = state.get_or_restore_identity().await;
        let db = state.db.read().await;
        let sender_ctx = SenderResolutionContext::for_channel(&db, &channel_uuid);
        let mut sender_cache: HashMap<Uuid, SenderInfo> = HashMap::new();
        for (id, deleted_ts) in tombstone_ui {
            if let Ok(Some(msg)) = db.get_message(&id) {
                let sender = sender_cache
                    .entry(msg.sender_id)
                    .or_insert_with(|| {
                        resolve_sender_info_with_ctx(&db, &sender_ctx, &msg.sender_id, identity.as_ref())
                    })
                    .clone();
                let mut response = response_from_message(&msg, String::new(), sender);
                response.content = None;
                response.deleted_at = Some(msg.deleted_at.map(|dt| dt.timestamp()).unwrap_or(deleted_ts));
                responses.push(response);
            } else {
                responses.push(MessageResponse {
                    id: id.to_string(),
                    channel_id: channel_uuid.to_string(),
                    sender_id: Uuid::nil().to_string(),
                    sender_name: None,
                    sender_avatar_hash: None,
                    sender_role_color: None,
                    author_is_bot: false,
                    sender_total_game_seconds: 0,
                    sender_total_music_seconds: 0,
                    sender_show_activity_badges: false,
                    sender_unique_games_count: 0,
                    sender_unique_artists_count: 0,
                    content: None,
                    embed: None,
                    components: None,
                    message_type: "text".into(),
                    status: "sent".into(),
                    reply_to_id: None,
                    pinned: false,
                    reactions: Vec::new(),
                    attachments: Vec::new(),
                    edited_at: None,
                    created_at: deleted_ts,
                    deleted_at: Some(deleted_ts),
                    disappears_at: None,
                });
            }
        }
    }

    // Persist the cursor only after the merge succeeded; a failed page leaves
    // the old mark in place and is simply re-fetched next poll (idempotent).
    {
        let db = state.db.read().await;
        if let Err(e) = db.save_message_sync_state(
            &channel_uuid,
            new_cursor.as_deref(),
            reconcile_at,
        ) {
            warn!(
                "Could not persist message sync cursor for {}: {}",
                channel_uuid, e
            );
        }
    }

    info!(
        "Synced {} message(s) for channel ({} locked retried, {} tombstoned, local={}, cursor_moved={}, page_cap={})",
        responses.len(),
        retried,
        tombstoned,
        local_count,
        new_cursor != cursor,
        page_capped
    );
    Ok(SyncMessagesOutcome {
        messages: responses,
        fresh_ids,
        newly_unlocked_ids,
    })
}

async fn peer_id_from_dm_channel(state: &AppState, channel_id: &Uuid) -> VeilResult<Uuid> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let db = state.db.read().await;
    let members = db.list_channel_members(channel_id)?;
    drop(db);
    members.iter()
        .find(|m| **m != identity.id)
        .copied()
        .ok_or(VeilError::InvalidInput("DM channel has no peer".into()))
}

pub(crate) async fn flush_pending_dm_messages(state: &AppState) {
    let identity = match state.get_or_restore_identity().await {
        Some(id) => id.clone(),
        None => return,
    };

    let peer_ids: Vec<Uuid> = {
        let db = state.db.read().await;
        match db.query_map(
            "SELECT DISTINCT peer_id FROM pending_dm_messages",
            [],
            |row| {
                let s: String = row.get(0)?;
                Ok(Uuid::parse_str(&s).unwrap_or_default())
            },
        ) {
            Ok(ids) => ids.into_iter().filter(|id| !id.is_nil()).collect(),
            Err(_) => return,
        }
    };

    for peer_id in peer_ids {
        let db_key = state.get_db_key().await;
        let pending = {
            let db = state.db.read().await;
            match (*db).get_pending_dms_by_peer_decrypted(&peer_id, db_key.as_ref()) {
                Ok(p) => p,
                Err(_) => continue,
            }
        };

        if pending.is_empty() {
            continue;
        }

        for (msg_id, channel_id, content, msg_type_str, reply_to_id, attachments, _disappears_at) in pending {
            // A previous flush may already have encrypted this exact message;
            // its ciphertext and ratchet header are then on the local row. Reuse
            // them instead of encrypting again — every 20 s retry used to burn a
            // send-chain index, and once `send_count` passed MAX_SKIP the peer
            // could no longer decrypt anything in the conversation.
            let existing = {
                let db = state.db.read().await;
                db.get_message(&msg_id).ok().flatten()
            };
            let reusable = existing.as_ref().and_then(|m| {
                let meta = m.crypto_meta.as_deref()?;
                if !m.ciphertext.is_empty() && is_dm_header_meta(meta) {
                    Some((m.ciphertext.clone(), m.iv.clone(), meta.to_string(), m.created_at))
                } else {
                    None
                }
            });
            let created_at = existing
                .as_ref()
                .map(|m| m.created_at)
                .unwrap_or_else(Utc::now);

            let encrypted = match reusable {
                Some((ciphertext, iv, meta, created_at)) => {
                    debug!(
                        "FLUSH_DM_REUSE_CIPHERTEXT channel={} message={} action=retry_without_ratchet_advance",
                        channel_id, msg_id
                    );
                    Ok((ciphertext, iv, meta, created_at))
                }
                None => {
                    let payload_bytes = {
                        let db = state.db.read().await;
                        envelope_plaintext_with_db(
                            Some(&db),
                            db_key.as_ref(),
                            &content,
                            &attachments,
                        )
                    };
                    ratchet_encrypt(state, &channel_id, &msg_id, &payload_bytes)
                        .await
                        .map(|(ciphertext, iv, meta)| (ciphertext, iv, meta, created_at))
                }
            };

            match encrypted {
                Ok((ciphertext_b64, iv_b64, crypto_meta, created_at)) => {
                    let reply_uuid = reply_to_id.as_ref().and_then(|s| Uuid::parse_str(s).ok());
                    let disappears_dt: Option<chrono::DateTime<chrono::Utc>> = None;
                    let msg_type = match msg_type_str.as_str() {
                        "image" => MessageType::Image,
                        "video" => MessageType::Video,
                        "audio" => MessageType::Audio,
                        "file" => MessageType::File,
                        "system" => MessageType::System,
                        "call" => MessageType::Call,
                        _ => MessageType::Text,
                    };

                    let message = Message {
                        id: msg_id,
                        channel_id,
                        sender_id: identity.id,
                        sender_device_id: identity.device_id,
                        content: Some(content),
                        ciphertext: ciphertext_b64.clone(),
                        iv: iv_b64.clone(),
                        crypto_meta: Some(crypto_meta.clone()),
                        message_type: msg_type.clone(),
                        status: MessageStatus::Sending,
                        reply_to_id: reply_uuid,
                        pinned: false,
                        reactions: Vec::new(),
                        attachments: sanitize_local_attachments(&attachments),
                        edited_at: None,
                        created_at,
                        deleted_at: None,
                        disappears_at: disappears_dt,
                        schema_version: 1,
                    };

                    {
                        let db = state.db.read().await;
                        if let Err(e) = db.insert_message(&message) {
                            warn!("Could not store flushed DM {} locally: {}", msg_id, e);
                        }
                    }

                    if !config::configured("VEILANON_SUPABASE_URL") {
                        // No control plane: keep the row retryable and visible as
                        // "queued" instead of leaving it stuck in `sending`.
                        let db = state.db.read().await;
                        let _ = db.update_message_status(&msg_id, &MessageStatus::Queued);
                        debug!("Pending DM {} kept: no control plane configured", msg_id);
                        continue;
                    }

                    let payload = serde_json::json!({
                        "id": msg_id.to_string(),
                        "channel_id": channel_id.to_string(),
                        "sender_id": identity.id.to_string(),
                        "sender_device_id": identity.device_id.to_string(),
                        "ciphertext": ciphertext_b64,
                        "iv": iv_b64,
                        "crypto_meta": crypto_meta,
                        "message_type": match msg_type {
                            MessageType::File => "file",
                            MessageType::Image => "image",
                            MessageType::Video => "video",
                            MessageType::Audio => "audio",
                            MessageType::System => "system",
                            MessageType::Call => "call",
                            MessageType::Text => "text",
                        },
                        "reply_to_id": reply_uuid.map(|r| r.to_string()),
                        "attachments": sanitize_attachments(&attachments),
                        "schema_version": 1,
                        "client_created_at": created_at.to_rfc3339(),
                        "disappears_at": disappears_dt.map(|dt| dt.to_rfc3339()),
                    });
                    let payload = match payload {
                        serde_json::Value::Object(map) => serde_json::Value::Object(
                            map.into_iter().filter(|(_, v)| !v.is_null()).collect(),
                        ),
                        other => other,
                    };

                    let delivered = match insert_message_remote(state, &channel_id, &identity.id, &payload).await {
                        Ok(()) => Ok(()),
                        // Already on the server from an earlier attempt whose
                        // response was lost: the retry is idempotent.
                        Err(e) if is_duplicate_insert(&e) => {
                            info!(
                                "SERVER_MESSAGE_INSERT channel={} message={} status=409 already_landed flushed=pending_dm",
                                channel_id, msg_id
                            );
                            Ok(())
                        }
                        Err(e) => Err(e),
                    };

                    match delivered {
                        Ok(()) => {
                            {
                                let db = state.db.read().await;
                                let _ = db.update_message_status(&msg_id, &MessageStatus::Sent);
                                let _ = (*db).delete_pending_dm(&msg_id);
                            }
                            // Explicit status + plaintext event: the bubble must leave
                            // `waiting_key`/`queued` (and never render blank) even if no reload happens.
                            let _ = state.app.emit(
                                "veilanon:message-status",
                                serde_json::json!({
                                    "channelId": channel_id.to_string(),
                                    "messageId": msg_id.to_string(),
                                    "status": "sent",
                                    "content": message.content,
                                }),
                            );
                            let _ = state.app.emit("veilanon:realtime-message", serde_json::json!({
                                "channel_id": channel_id.to_string(),
                                "id": msg_id.to_string(),
                            }));
                            info!("Flushed pending DM message for peer {}", peer_id);
                        }
                        Err(e) if is_offline_error(&e) => {
                            // Keep the pending row so the next flush retries it;
                            // the already-encrypted ciphertext is reused, so no
                            // ratchet index is consumed by the retry.
                            let db = state.db.read().await;
                            let _ = db.update_message_status(&msg_id, &MessageStatus::Queued);
                            debug!("Pending DM {} still offline: {}", msg_id, e);
                        }
                        Err(e) => {
                            error!(
                                "Pending DM {} for channel {} rejected by server: {}",
                                msg_id, channel_id, e
                            );
                            {
                                let db = state.db.read().await;
                                let _ = db.update_message_status(&msg_id, &MessageStatus::Failed);
                                let _ = (*db).delete_pending_dm(&msg_id);
                            }
                            let _ = state.app.emit(
                                "veilanon:message-failed",
                                serde_json::json!({
                                    "channelId": channel_id.to_string(),
                                    "messageId": msg_id.to_string(),
                                    "error": e.to_string(),
                                }),
                            );
                        }
                    }
                }
                Err(VeilError::PeerKeyMissing) => {
                    debug!("Still waiting for peer {} key; message {} stays queued", peer_id, msg_id);
                }
                Err(e) => {
                    warn!("Could not encrypt pending DM {} for peer {}: {}", msg_id, peer_id, e);
                }
            }
        }
    }
}

/// Ensure a decrypted `mls_pending` message with attachments always carries
/// an `ldchat-attach-v1` key/filename envelope (retrieving keys from
/// `file_metadata`) without double-wrapping messages already enveloped on send.
fn ensure_mls_pending_envelope(
    db: &crate::db::Database,
    db_key: &[u8; 32],
    plain: &str,
    attachments: &[AttachmentRef],
) -> String {
    if attachments.is_empty() || unpack_envelope(plain).is_some() {
        return plain.to_string();
    }
    let bytes = envelope_plaintext_with_db(Some(db), Some(db_key), plain, attachments);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Send messages that were queued because their MLS group was not ready yet.
/// The local row carries `mls_pending` plus a channel-key ciphertext, so it can
/// be re-encrypted for MLS and delivered as soon as the handshake completes.
pub(crate) async fn flush_pending_mls_messages(state: &AppState) {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return;
    }
    let Some(identity) = state.get_or_restore_identity().await else {
        return;
    };
    let Some(db_key) = state.get_db_key().await else {
        return;
    };

    let channel_ids: Vec<Uuid> = {
        let db = state.db.read().await;
        db.query_map(
            "SELECT DISTINCT channel_id FROM messages WHERE status = 'waiting_key' AND crypto_meta = ?1",
            rusqlite::params![MLS_PENDING_META],
            |row| row.get::<_, String>(0),
        )
        .unwrap_or_default()
        .into_iter()
        .filter_map(|id| Uuid::parse_str(&id).ok())
        .collect()
    };

    for channel_id in channel_ids {
        match super::mls::sync_channel_with_timeout(state, &channel_id).await {
            Ok(status) if status.ready => {}
            Ok(status) => {
                debug!(
                    "MLS flush: channel {} not ready yet (epoch {})",
                    channel_id, status.epoch
                );
                continue;
            }
            Err(e) => {
                warn!("MLS flush sync failed for channel {}: {}", channel_id, e);
                continue;
            }
        }

        let pending: Vec<Message> = {
            let db = state.db.read().await;
            db.get_messages(&channel_id, None, 100)
                .unwrap_or_default()
                .into_iter()
                .filter(|m| {
                    m.status == MessageStatus::WaitingKey
                        && m.crypto_meta.as_deref() == Some(MLS_PENDING_META)
                })
                .collect()
        };

        for msg in pending {
            let Some(raw_plain) = decrypt_message_content(&db_key, &msg) else {
                warn!(
                    "Queued MLS message {} in channel {} cannot be re-read locally; marking failed",
                    msg.id, channel_id
                );
                {
                    let db = state.db.read().await;
                    let _ = db.update_message_status(&msg.id, &MessageStatus::Failed);
                }
                let _ = state.app.emit(
                    "veilanon:message-failed",
                    serde_json::json!({
                        "channelId": channel_id.to_string(),
                        "messageId": msg.id.to_string(),
                        "error": "queued message could not be re-encrypted",
                    }),
                );
                continue;
            };
            let plain = if msg.attachments.is_empty() || unpack_envelope(&raw_plain).is_some() {
                raw_plain
            } else {
                let db = state.db.read().await;
                ensure_mls_pending_envelope(&db, &db_key, &raw_plain, &msg.attachments)
            };

            let ct =
                match super::mls::encrypt_channel_message(state, &channel_id, &msg.id, &plain).await {
                    Ok(ct) => ct,
                    Err(e) if is_mls_pending(&e) => {
                        debug!(
                            "MLS flush: channel {} still pending, message {} stays queued",
                            channel_id, msg.id
                        );
                        continue;
                    }
                    Err(e) => {
                        warn!(
                            "MLS flush encrypt failed for message {} (channel {}): {}",
                            msg.id, channel_id, e
                        );
                        continue;
                    }
                };

            let ciphertext = B64.encode(&ct);
            // Do NOT rewrite the local row before the HTTP insert succeeds.
            // Swapping `crypto_meta` to `mls` here made a failed flush
            // ineligible for the next one (the queue query selects
            // `mls_pending`) and destroyed the channel-key ciphertext used to
            // re-read the plaintext, turning a retryable message into a
            // permanent failure.
            let payload = message_payload(&msg, &ciphertext, MLS_IV_PLACEHOLDER, Some("mls"));

            let delivered = match insert_message_remote(state, &channel_id, &identity.id, &payload).await {
                Ok(()) => Ok(()),
                // It landed on an earlier attempt whose response was lost.
                Err(e) if is_duplicate_insert(&e) => {
                    info!(
                        "SERVER_MESSAGE_INSERT channel={} message={} status=409 already_landed flushed=waiting_key",
                        channel_id, msg.id
                    );
                    Ok(())
                }
                Err(e) => Err(e),
            };

            match delivered {
                Ok(()) => {
                    {
                        let db = state.db.read().await;
                        // Only now is the row really an MLS message.
                        if let Err(e) = db.update_message_crypto(
                            &msg.id,
                            &ciphertext,
                            MLS_IV_PLACEHOLDER,
                            Some("mls"),
                        ) {
                            warn!("Could not store MLS ciphertext for message {}: {}", msg.id, e);
                        }
                        let _ = db.update_message_status(&msg.id, &MessageStatus::Sent);
                    }
                    // Explicit status event: the bubble must leave
                    // `waiting_key` even if no reload happens.
                    let _ = state.app.emit(
                        "veilanon:message-status",
                        serde_json::json!({
                            "channelId": channel_id.to_string(),
                            "messageId": msg.id.to_string(),
                            "status": "sent",
                        }),
                    );
                    // Reuse the realtime bridge event: the UI re-syncs the
                    // channel and replaces the "Anahtar bekleniyor" bubble.
                    let _ = state.app.emit(
                        "veilanon:realtime-message",
                        serde_json::json!({
                            "channel_id": channel_id.to_string(),
                            "id": msg.id.to_string(),
                        }),
                    );
                    info!(
                        "SERVER_MESSAGE_INSERT channel={} message={} status=201 rows=1 flushed=waiting_key",
                        channel_id, msg.id
                    );
                }
                Err(e) if is_offline_error(&e) => {
                    // Row untouched: still `waiting_key` + `mls_pending`, so the
                    // next flush re-encrypts and retries it.
                    debug!("MLS flush message {} still offline: {}", msg.id, e);
                }
                Err(e) => {
                    error!(
                        "SERVER_MESSAGE_INSERT channel={} message={} status={} error={} (queued MLS message rejected)",
                        channel_id, msg.id, http_status_of(&e), e
                    );
                    {
                        let db = state.db.read().await;
                        let _ = db.update_message_status(&msg.id, &MessageStatus::Failed);
                    }
                    let _ = state.app.emit(
                        "veilanon:message-failed",
                        serde_json::json!({
                            "channelId": channel_id.to_string(),
                            "messageId": msg.id.to_string(),
                            "error": e.to_string(),
                        }),
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mls_payload_never_sends_empty_iv() {
        // Regression: `messages.iv` has CHECK (iv <> ''), so an MLS row with an
        // empty iv is rejected by PostgREST with 400 and the message is lost.
        let message = Message {
            id: Uuid::new_v4(),
            channel_id: Uuid::new_v4(),
            sender_id: Uuid::new_v4(),
            sender_device_id: Uuid::new_v4(),
            content: Some("merhaba".into()),
            ciphertext: B64.encode(b"mls-ciphertext"),
            iv: MLS_IV_PLACEHOLDER.to_string(),
            crypto_meta: Some("mls".into()),
            message_type: MessageType::Text,
            status: MessageStatus::Sending,
            reply_to_id: None,
            pinned: false,
            reactions: Vec::new(),
            attachments: Vec::new(),
            edited_at: None,
            created_at: Utc::now(),
            deleted_at: None,
            disappears_at: None,
            schema_version: 1,
        };

        let payload = message_payload(
            &message,
            &message.ciphertext,
            &message.iv,
            message.crypto_meta.as_deref(),
        );

        assert_eq!(payload["crypto_meta"], "mls");
        assert_eq!(payload["iv"], MLS_IV_PLACEHOLDER);
        assert!(!payload["iv"].as_str().unwrap_or_default().is_empty());
        assert!(!payload["ciphertext"].as_str().unwrap_or_default().is_empty());
        assert_eq!(payload["sender_id"], message.sender_id.to_string());
        assert!(payload["sender_device_id"].is_string());
        assert!(payload["client_created_at"].is_string());
        // Nulls are dropped so the DB defaults apply instead of 400ing.
        assert!(payload.get("reply_to_id").is_none());
        assert!(payload.get("disappears_at").is_none());
    }

    #[test]
    fn mls_pending_errors_are_detected() {
        assert!(is_mls_pending(&VeilError::InvalidInput(
            super::super::mls::MLS_PENDING_HANDSHAKE_MSG.into()
        )));
        assert!(!is_mls_pending(&VeilError::PermissionDenied));
    }

    #[tokio::test]
    async fn stage_timeout_is_typed_and_fails_visibly() {
        let err = await_stage::<(), _>("unit_test", Duration::from_millis(10), async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(())
        })
        .await
        .expect_err("must time out");

        assert!(is_timeout_error(&err));
        match &err {
            VeilError::Network(message) => assert_eq!(message, SEND_TIMEOUT_MSG),
            other => panic!("expected typed Network timeout, got {other:?}"),
        }
        // A timeout must never be silently downgraded to the offline queue.
        assert_eq!(classify_send_failure(&err), SendFailureKind::Failed);
    }

    #[test]
    fn send_failure_classification_keeps_timeout_and_server_errors_visible() {
        assert_eq!(
            classify_send_failure(&VeilError::Network(SEND_TIMEOUT_MSG.into())),
            SendFailureKind::Failed
        );
        assert_eq!(
            classify_send_failure(&VeilError::Network(
                super::super::mls::MLS_SYNC_TIMEOUT_MSG.into()
            )),
            SendFailureKind::Failed
        );
        assert_eq!(
            classify_send_failure(&VeilError::Network("network request failed".into())),
            SendFailureKind::Queued
        );
        assert_eq!(
            classify_send_failure(&VeilError::ServerError { code: 503 }),
            SendFailureKind::Queued
        );
        assert_eq!(
            classify_send_failure(&VeilError::ServerError { code: 400 }),
            SendFailureKind::Failed
        );
        assert_eq!(
            classify_send_failure(&VeilError::PermissionDenied),
            SendFailureKind::Failed
        );
    }

    #[test]
    fn local_row_survives_send_failure() {
        use crate::db::Database;

        let path = std::env::temp_dir().join(format!("ldchat-send-test-{}.db", Uuid::new_v4()));
        let message_id = Uuid::new_v4();
        let channel_id = Uuid::new_v4();
        {
            let db = Database::open(&path).expect("open temp db");
            db.run_migrations().expect("run migrations");
            db.execute(
                "INSERT INTO channels (id, name) VALUES (?1, 'test')",
                rusqlite::params![channel_id.to_string()],
            )
            .expect("seed channel");

            // send_message persists this exact row BEFORE any network wait.
            let msg = Message {
                id: message_id,
                channel_id,
                sender_id: Uuid::new_v4(),
                sender_device_id: Uuid::new_v4(),
                content: Some("merhaba".into()),
                ciphertext: String::new(),
                iv: String::new(),
                crypto_meta: None,
                message_type: MessageType::Text,
                status: MessageStatus::Sending,
                reply_to_id: None,
                pinned: false,
                reactions: Vec::new(),
                attachments: Vec::new(),
                edited_at: None,
                created_at: Utc::now(),
                deleted_at: None,
                disappears_at: None,
                schema_version: 1,
            };
            db.insert_message(&msg).expect("early local insert");

            // Encryption fills the same row; a failed/timed-out send only flips
            // its status. It is never deleted.
            db.update_message_crypto(&message_id, "Y2lwaGVy", "aXY=", Some("mls"))
                .expect("store ciphertext");
            db.update_message_status(&message_id, &MessageStatus::Failed)
                .expect("mark failed");

            let row = db.get_message(&message_id).expect("read row").expect("row kept");
            assert_eq!(row.status, MessageStatus::Failed);
            assert_eq!(row.ciphertext, "Y2lwaGVy");
            assert_eq!(row.iv, "aXY=");
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn dm_root_key_is_symmetric() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let shared = [7u8; 32];
        let k1 = derive_dm_root_key(&shared, &a, &b).unwrap();
        let k2 = derive_dm_root_key(&shared, &b, &a).unwrap();
        assert_eq!(k1, k2);
        assert_ne!(k1, [0u8; 32]);
    }

    #[test]
    fn add_reaction_dedupes_same_actor() {
        let actor = Uuid::new_v4();
        let mut reactions: Vec<Reaction> = Vec::new();

        mutate_reactions(&mut reactions, "g", actor, true);
        mutate_reactions(&mut reactions, "g", actor, true);

        assert_eq!(reactions.len(), 1);
        assert_eq!(reactions[0].user_ids, vec![actor]);
        assert_eq!(reactions[0].count, 1);
    }

    #[test]
    fn remove_reaction_drops_empty_entries() {
        let actor = Uuid::new_v4();
        let mut reactions = vec![Reaction {
            emoji: "g".to_string(),
            user_ids: vec![actor],
            count: 1,
        }];

        mutate_reactions(&mut reactions, "g", actor, false);

        assert!(reactions.is_empty());
    }

    #[test]
    fn remove_reaction_keeps_other_actors() {
        let actor_a = Uuid::new_v4();
        let actor_b = Uuid::new_v4();
        let mut reactions = vec![Reaction {
            emoji: "g".to_string(),
            user_ids: vec![actor_a, actor_b],
            count: 2,
        }];

        mutate_reactions(&mut reactions, "g", actor_a, false);

        assert_eq!(reactions.len(), 1);
        assert_eq!(reactions[0].user_ids, vec![actor_b]);
        assert_eq!(reactions[0].count, 1);
    }

    // ── Incremental sync helpers (#1) ──────────────────────────────────────

    #[test]
    fn sync_cursor_only_moves_forward() {
        let mut cursor: Option<String> = None;
        advance_cursor(&mut cursor, "2026-01-02T00:00:00Z");
        assert_eq!(cursor.as_deref(), Some("2026-01-02T00:00:00Z"));

        // A backfill page (older timestamp) must not lower the high-water mark.
        advance_cursor(&mut cursor, "2026-01-01T00:00:00Z");
        assert_eq!(cursor.as_deref(), Some("2026-01-02T00:00:00Z"));

        advance_cursor(&mut cursor, "not-a-timestamp");
        assert_eq!(cursor.as_deref(), Some("2026-01-02T00:00:00Z"));
    }

    #[test]
    fn remote_row_cursor_is_url_safe_and_edit_is_parsed() {
        let channel = Uuid::new_v4();
        let row = serde_json::json!({
            "id": Uuid::new_v4().to_string(),
            "channel_id": channel.to_string(),
            "sender_id": Uuid::new_v4().to_string(),
            "sender_device_id": Uuid::new_v4().to_string(),
            "ciphertext": "Y3Q=",
            "iv": "aXY=",
            "message_type": "text",
            "client_created_at": "2026-02-03T04:05:06+00:00",
            "server_received_at": "2026-02-03T04:05:07.123456+00:00",
            "edited_at": "2026-02-03T05:00:00+00:00",
            "deleted_at": null,
            "pinned": true,
            "reactions": [],
            "attachments": [],
            "schema_version": 1,
        });

        let (msg, server_ts) = remote_row_to_message(&row, &channel).expect("row must parse");
        let server_ts = server_ts.expect("server_received_at must be present");
        // A literal `+` in the query string decodes as a space, so the stored
        // cursor must be normalized to `...Z`.
        assert!(server_ts.ends_with('Z'), "cursor must end in Z: {server_ts}");
        assert!(!server_ts.contains('+'), "cursor must not carry an offset: {server_ts}");
        assert_eq!(msg.channel_id, channel);
        assert!(msg.pinned);
        assert!(msg.edited_at.is_some());
        assert!(msg.deleted_at.is_none());
    }

    #[test]
    fn remote_bot_row_is_plaintext_and_never_enters_a_decryptor() {
        let channel = Uuid::new_v4();
        let bot_id = Uuid::new_v4();
        let row = serde_json::json!({
            "id": Uuid::new_v4().to_string(),
            "channel_id": channel.to_string(),
            "sender_id": bot_id.to_string(),
            "sender_device_id": format!("bot:{bot_id}"),
            "ciphertext": BOT_PLAINTEXT_SENTINEL,
            "iv": BOT_PLAINTEXT_SENTINEL,
            "crypto_meta": null,
            "content": "bot merhaba",
            "author_is_bot": true,
            "message_type": "text",
            "client_created_at": "2026-02-03T04:05:06+00:00",
            "server_received_at": "2026-02-03T04:05:07+00:00",
            "deleted_at": null,
            "pinned": false,
            "reactions": [],
            "attachments": [],
            "schema_version": 1,
        });

        let (msg, _) = remote_row_to_message(&row, &channel).expect("bot row must parse");
        assert_eq!(msg.content.as_deref(), Some("bot merhaba"));
        assert_eq!(msg.status, MessageStatus::Sent);
        assert!(is_plaintext_message(&msg, row_author_is_bot(&row)));

        // A normal user row carries real E2EE ciphertext and no plaintext, even
        // if a rogue `content` value is present on the wire.
        let mut user_row = row.clone();
        user_row["ciphertext"] = serde_json::json!("Y3Q=");
        user_row["iv"] = serde_json::json!("aXY=");
        user_row["crypto_meta"] = serde_json::json!("mls");
        user_row["author_is_bot"] = serde_json::json!(false);
        let (user_msg, _) =
            remote_row_to_message(&user_row, &channel).expect("user row must parse");
        assert_eq!(user_msg.content, None);
        assert!(!is_plaintext_message(&user_msg, false));
    }

    #[test]
    fn dm_header_meta_is_distinguished_from_mls_markers() {
        assert!(is_dm_header_meta(
            r#"{"dh_public":"ab","prev_chain_count":0,"message_count":3}"#
        ));
        assert!(!is_dm_header_meta("mls"));
        assert!(!is_dm_header_meta(MLS_PENDING_META));
    }

    #[test]
    fn rebuild_is_only_justified_for_live_in_chain_failures() {
        // A counter behind the receive window never resets the session.
        assert!(!dm_failure_needs_rebuild(Some((3, 9)), true, false));
        // In-chain, not behind: the real desync case (rebuild).
        assert!(dm_failure_needs_rebuild(None, true, false));
        // Old/foreign chain history is not fixable by a rebuild.
        assert!(!dm_failure_needs_rebuild(None, false, false));
        // A peer session restart (device-key first row) can be matched.
        assert!(dm_failure_needs_rebuild(None, false, true));
    }

    #[test]
    fn behind_requires_the_same_dh_chain_and_a_cached_key_is_not_implied() {
        use crate::crypto::identity::DeviceIdentity;
        let own = DeviceIdentity::from_seeds([11u8; 32], [12u8; 32]);
        let peer = DeviceIdentity::from_seeds([21u8; 32], [22u8; 32]);
        let mut ratchet = RatchetState::new(
            own.dh_private_bytes(),
            &own.dh_public_hex(),
            &peer.dh_public_hex(),
            [7u8; 32],
        )
        .unwrap();
        ratchet.recv_count = 5;
        let same_chain = ratchet.remote_dh_public.clone();
        let tuple = (ratchet.clone(), Uuid::new_v4(), None);

        let msg_with = |count: u32, dh: &str| Message {
            id: Uuid::new_v4(),
            channel_id: Uuid::new_v4(),
            sender_id: Uuid::new_v4(),
            sender_device_id: Uuid::new_v4(),
            content: None,
            ciphertext: "Y3Q=".into(),
            iv: "aXY=".into(),
            crypto_meta: Some(
                serde_json::json!({
                    "dh_public": dh,
                    "prev_chain_count": 0,
                    "message_count": count,
                })
                .to_string(),
            ),
            message_type: MessageType::Text,
            status: MessageStatus::Sent,
            reply_to_id: None,
            pinned: false,
            reactions: Vec::new(),
            attachments: Vec::new(),
            edited_at: None,
            created_at: Utc::now(),
            deleted_at: None,
            disappears_at: None,
            schema_version: 1,
        };

        // Old counter on the live chain: behind (classified, never a reset).
        assert_eq!(
            ratchet_header_behind(&msg_with(3, &same_chain), Some(&tuple)),
            Some((3, 5))
        );
        // A different DH public starts a NEW receive chain, so its low counter
        // is not "behind" — the live decrypt must ratchet into it.
        assert_eq!(ratchet_header_behind(&msg_with(0, "aabb"), Some(&tuple)), None);
        // In-order or ahead messages are not behind.
        assert_eq!(
            ratchet_header_behind(&msg_with(5, &same_chain), Some(&tuple)),
            None
        );
    }
}

/// Real two-client DM crypto simulation: two `DeviceIdentity`s, the same root
/// derivation the app uses, mirrored ratchets, and the persisted-state
/// round trip. No network, no Tauri app handle needed.
#[cfg(test)]
mod dm_crypto_tests {
    use super::*;
    use crate::crypto::identity::DeviceIdentity;

    fn devices() -> (DeviceIdentity, DeviceIdentity) {
        (
            DeviceIdentity::from_seeds([11u8; 32], [12u8; 32]),
            DeviceIdentity::from_seeds([21u8; 32], [22u8; 32]),
        )
    }

    fn ids() -> (Uuid, Uuid) {
        (
            Uuid::parse_str("aaaaaaaa-0000-4000-8000-000000000001").unwrap(),
            Uuid::parse_str("bbbbbbbb-0000-4000-8000-000000000002").unwrap(),
        )
    }

    fn session(device: &DeviceIdentity, peer_pub: &str, root: [u8; 32]) -> RatchetState {
        RatchetState::new(device.dh_private_bytes(), &device.dh_public_hex(), peer_pub, root).unwrap()
    }

    #[test]
    fn dm_root_key_is_order_independent_and_matches_on_both_devices() {
        let (alice, bob) = devices();
        let (alice_id, bob_id) = ids();

        // Both sides compute the same X25519 shared secret from device keys.
        let shared_alice = alice.dh_agree(&bob.dh_public_hex()).unwrap();
        let shared_bob = bob.dh_agree(&alice.dh_public_hex()).unwrap();
        assert_eq!(shared_alice, shared_bob);

        // ...and the same root key, whatever the argument order is.
        let root_ab = derive_dm_root_key(&shared_alice, &alice_id, &bob_id).unwrap();
        let root_ab_rev = derive_dm_root_key(&shared_alice, &bob_id, &alice_id).unwrap();
        let root_ba = derive_dm_root_key(&shared_bob, &bob_id, &alice_id).unwrap();
        assert_eq!(root_ab, root_ab_rev);
        assert_eq!(root_ab, root_ba);

        // The ratchet's header key must be the public half of the DH private key.
        assert_eq!(
            alice.dh_public_hex(),
            alice.public_identity().unwrap().dh_public_key
        );
    }

    #[test]
    fn two_clients_both_directions_race_and_reopen() {
        let (alice, bob) = devices();
        let (alice_id, bob_id) = ids();
        let root = derive_dm_root_key(
            &alice.dh_agree(&bob.dh_public_hex()).unwrap(),
            &alice_id,
            &bob_id,
        )
        .unwrap();

        let mut a = session(&alice, &bob.dh_public_hex(), root);
        let mut b = session(&bob, &alice.dh_public_hex(), root);

        // Alice -> Bob.
        let (h, ct, n, key) = a.encrypt(b"selam bob").unwrap();
        assert_eq!(h.dh_public, alice.dh_public_hex());
        assert_eq!(b.decrypt(&h, &ct, &n).unwrap().0, b"selam bob");
        // Sender re-reads its own message from the cached key using v3 bound header AAD.
        let aad = crate::crypto::ratchet::build_header_aad(&h, b"");
        assert_eq!(
            crate::crypto::decrypt_aes_gcm_with_aad(&key, &ct, &n, &aad).unwrap(),
            b"selam bob"
        );

        // Bob -> Alice.
        let (h, ct, n, _) = b.encrypt(b"selam alice").unwrap();
        assert_eq!(a.decrypt(&h, &ct, &n).unwrap().0, b"selam alice");

        // Both send before receiving (race), then both decrypt.
        let (ha, ca, na, _) = a.encrypt(b"race a").unwrap();
        let (hb, cb, nb, _) = b.encrypt(b"race b").unwrap();
        assert_eq!(b.decrypt(&ha, &ca, &na).unwrap().0, b"race a");
        assert_eq!(a.decrypt(&hb, &cb, &nb).unwrap().0, b"race b");

        // "Close and reopen": serialize both states and keep talking.
        let (aj, bj) = (
            serde_json::to_string(&a).unwrap(),
            serde_json::to_string(&b).unwrap(),
        );
        drop(a);
        drop(b);
        let mut a: RatchetState = serde_json::from_str(&aj).unwrap();
        let mut b: RatchetState = serde_json::from_str(&bj).unwrap();
        let (h, ct, n, _) = a.encrypt(b"after reopen").unwrap();
        assert_eq!(b.decrypt(&h, &ct, &n).unwrap().0, b"after reopen");
        let (h, ct, n, _) = b.encrypt(b"still here").unwrap();
        assert_eq!(a.decrypt(&h, &ct, &n).unwrap().0, b"still here");
    }

    /// Reproduces the reported bug: a peer session whose `remote_dh_public` is a
    /// different key than the sender's header (the old code put the identity key
    /// in the header while the private key stayed the device one) must fail, and
    /// must not mutate the session. Rebuilding from device keys then decrypts the
    /// very same ciphertext.
    #[test]
    fn foreign_header_key_fails_without_mutating_then_rebuild_succeeds() {
        let (alice, bob) = devices();
        let (alice_id, bob_id) = ids();
        let root = derive_dm_root_key(
            &alice.dh_agree(&bob.dh_public_hex()).unwrap(),
            &alice_id,
            &bob_id,
        )
        .unwrap();

        let mut a = session(&alice, &bob.dh_public_hex(), root);

        // Bob's broken session points at some other key (the v0.1.7 shape).
        let wrong_peer = DeviceIdentity::from_seeds([77u8; 32], [78u8; 32]);
        let mut broken = session(&bob, &wrong_peer.dh_public_hex(), root);
        assert!(!broken.session_matches(&bob.dh_public_hex(), &alice.dh_public_hex()));

        let (h, ct, n, _) = a.encrypt(b"merhaba").unwrap();
        let before = broken.dh_public.clone();
        assert!(broken.decrypt(&h, &ct, &n).is_err());
        assert_eq!(
            broken.dh_public, before,
            "failed decrypt must not keep a DH ratchet step"
        );

        // Rebuild the session with the correct device pairing: same ciphertext.
        let mut b = session(&bob, &alice.dh_public_hex(), root);
        assert!(b.session_matches(&bob.dh_public_hex(), &alice.dh_public_hex()));
        assert_eq!(b.decrypt(&h, &ct, &n).unwrap().0, b"merhaba");
    }

    /// A row persisted by an older build (or one whose key pairing changed) must
    /// fail the fingerprint gate, which is what makes the loader rebuild it.
    #[test]
    fn stale_session_rows_fail_the_fingerprint_gate() {
        let (alice, bob) = devices();
        let (alice_id, bob_id) = ids();
        let root = derive_dm_root_key(
            &alice.dh_agree(&bob.dh_public_hex()).unwrap(),
            &alice_id,
            &bob_id,
        )
        .unwrap();
        let mut old_row = session(&alice, &bob.dh_public_hex(), root);

        // v1 rows deserialize with the fingerprint fields empty.
        old_row.own_device_public.clear();
        old_row.peer_device_public.clear();
        assert!(!old_row.session_matches(&alice.dh_public_hex(), &bob.dh_public_hex()));

        // A session established for another device/peer must not match either.
        let other = session(&alice, &bob.dh_public_hex(), root);
        assert!(!other.session_matches(&bob.dh_public_hex(), &alice.dh_public_hex()));

        assert_ne!(
            crate::db::Database::DM_SESSION_VERSION,
            1,
            "rows written before migration 0019 must be reset on load"
        );
    }

    #[test]
    fn attachment_envelope_round_trips_and_sanitizes() {
        let input = SendMessageInput {
            channel_id: "123e4567-e89b-12d3-a456-426614174000".into(),
            content: "foto".into(),
            message_id: None,
            message_type: Some("image".into()),
            reply_to_id: None,
            disappear_seconds: None,
            attachments: vec![AttachmentRef {
                file_id: Uuid::parse_str("123e4567-e89b-12d3-a456-426614174000").unwrap(),
                r2_key: "files/x/1.bin".into(),
                size_bytes: 123,
                content_key_ciphertext: Some("a2V5:bm9uY2U=".into()),
                mime_type_hint: Some("image/png".into()),
                file_name: Some("foto.png".into()),
            }],
        };
        let bytes = outbound_plaintext(&input);
        let raw_env = String::from_utf8(bytes).unwrap();
        let (text, keys) = unpack_envelope(&raw_env).unwrap_or_else(|| panic!("envelope parse failed: {raw_env}"));
        assert_eq!(text, "foto");
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].0.to_string(), "123e4567-e89b-12d3-a456-426614174000");
        assert_eq!(B64.encode(&keys[0].1), "a2V5");
        assert_eq!(B64.encode(&keys[0].2), "bm9uY2U=");

        let sanitized = sanitize_attachments(&input.attachments);
        assert!(sanitized[0]["contentKeyCiphertext"].is_null());
        assert!(sanitized[0]["fileName"].is_null());
        assert_eq!(sanitized[0]["encryptedKeyInPayload"], true);
        assert_eq!(sanitized[0]["fileId"], "123e4567-e89b-12d3-a456-426614174000");

        // Legacy v1 plaintext must never be mistaken for an E2EE envelope.
        assert!(unpack_envelope("a2V5:bm9uY2U=").is_none());
    }

    #[test]
    fn sanitize_attachments_strips_key_and_filename_for_server_and_queue() {
        let att = AttachmentRef {
            file_id: Uuid::parse_str("123e4567-e89b-12d3-a456-426614174000").unwrap(),
            r2_key: "files/x/1.bin".into(),
            size_bytes: 555,
            content_key_ciphertext: Some("secret_key:secret_nonce".into()),
            mime_type_hint: Some("image/webp".into()),
            file_name: Some("gizli-ekran-goruntusu.webp".into()),
        };
        let sanitized = sanitize_attachments(&[att.clone()]);
        assert!(sanitized[0]["contentKeyCiphertext"].is_null());
        assert!(sanitized[0]["fileName"].is_null());
        assert_eq!(sanitized[0]["encryptedKeyInPayload"], true);
        assert_eq!(sanitized[0]["mimeTypeHint"], "image/webp");

        let local = sanitize_local_attachments(&[att]);
        assert!(local[0].content_key_ciphertext.is_none());
        assert_eq!(local[0].file_name.as_deref(), Some("gizli-ekran-goruntusu.webp"));
    }

    #[test]
    fn envelope_resolves_key_from_file_metadata_without_inline_key() {
        let db = crate::db::Database::open(&std::path::PathBuf::from(":memory:")).unwrap();
        db.run_migrations().unwrap();
        let db_key = [0x11u8; 32];
        let file_id = Uuid::new_v4();
        let raw_key = vec![0x22u8; 32];
        let raw_nonce = vec![0x33u8; 12];
        {
            let conn = db.conn().unwrap();
            let (kc, ki) = encrypt_aes_gcm(&db_key, &raw_key).unwrap();
            let (nc, ni) = encrypt_aes_gcm(&db_key, b"edited-photo.png").unwrap();
            conn.execute(
                "INSERT INTO file_metadata (id, channel_id, storage_path, size_bytes, content_key_cipher, content_key_iv, nonce, file_name_cipher, file_name_iv, mime_type_hint)
                 VALUES (?1, 'chan', 'files/chan/1.bin', 999, ?2, ?3, ?4, ?5, ?6, 'image/png')",
                rusqlite::params![
                    file_id.to_string(),
                    B64.encode(&kc),
                    B64.encode(&ki),
                    B64.encode(&raw_nonce),
                    B64.encode(&nc),
                    B64.encode(&ni),
                ],
            )
            .unwrap();
        }

        // Simulate send_message & edit_message where AttachmentRef carries NO inline key.
        let att = AttachmentRef {
            file_id,
            r2_key: "files/chan/1.bin".into(),
            size_bytes: 999,
            content_key_ciphertext: None,
            mime_type_hint: Some("image/png".into()),
            file_name: None,
        };
        let bytes = envelope_plaintext_with_db(Some(&db), Some(&db_key), "yeni başlık", &[att]);
        let env_str = String::from_utf8(bytes).unwrap();
        let (text, keys) = unpack_envelope(&env_str).expect("envelope unpack");
        assert_eq!(text, "yeni başlık");
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].0, file_id);
        assert_eq!(keys[0].1, raw_key);
        assert_eq!(keys[0].2, raw_nonce);
        assert_eq!(keys[0].3.as_deref(), Some("edited-photo.png"));
    }

    #[test]
    fn mls_pending_flush_envelopes_legacy_attachments_without_double_wrapping() {
        let db = crate::db::Database::open(&std::path::PathBuf::from(":memory:")).unwrap();
        db.run_migrations().unwrap();
        let db_key = [0x44u8; 32];
        let file_id = Uuid::new_v4();
        let raw_key = vec![0x55u8; 32];
        let raw_nonce = vec![0x66u8; 12];
        {
            let conn = db.conn().unwrap();
            let (kc, ki) = encrypt_aes_gcm(&db_key, &raw_key).unwrap();
            let (nc, ni) = encrypt_aes_gcm(&db_key, b"mls-pending.png").unwrap();
            conn.execute(
                "INSERT INTO file_metadata (id, channel_id, storage_path, size_bytes, content_key_cipher, content_key_iv, nonce, file_name_cipher, file_name_iv, mime_type_hint)
                 VALUES (?1, 'chan', 'files/chan/2.bin', 456, ?2, ?3, ?4, ?5, ?6, 'image/png')",
                rusqlite::params![
                    file_id.to_string(),
                    B64.encode(&kc),
                    B64.encode(&ki),
                    B64.encode(&raw_nonce),
                    B64.encode(&nc),
                    B64.encode(&ni),
                ],
            )
            .unwrap();
        }
        let att = AttachmentRef {
            file_id,
            r2_key: "files/chan/2.bin".into(),
            size_bytes: 456,
            content_key_ciphertext: None,
            mime_type_hint: Some("image/png".into()),
            file_name: None,
        };
        let legacy = ensure_mls_pending_envelope(&db, &db_key, "bekleyen foto", std::slice::from_ref(&att));
        let (text, keys) = unpack_envelope(&legacy).expect("legacy mls pending should be enveloped");
        assert_eq!(text, "bekleyen foto");
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].0, file_id);
        assert_eq!(keys[0].1, raw_key);
        assert_eq!(keys[0].2, raw_nonce);
        assert_eq!(keys[0].3.as_deref(), Some("mls-pending.png"));

        // Calling again on an already-enveloped message must not double-wrap.
        let untouched = ensure_mls_pending_envelope(&db, &db_key, &legacy, &[att]);
        assert_eq!(untouched, legacy);
    }

    #[test]
    fn mls_pending_uses_db_key_roundtrip_and_supports_legacy_fallback() {
        let db_key = [0x9Au8; 32];
        let wrong_key = [0x11u8; 32];
        let ch_id = Uuid::new_v4();
        let msg_id = Uuid::new_v4();

        let (ct, iv) = encrypt_mls_pending_local(&db_key, &msg_id, b"gizli bekleyen mesaj").unwrap();
        let msg = Message {
            id: msg_id,
            channel_id: ch_id,
            sender_id: Uuid::new_v4(),
            sender_device_id: Uuid::new_v4(),
            ciphertext: ct,
            iv,
            message_type: MessageType::Text,
            status: MessageStatus::WaitingKey,
            reply_to_id: None,
            pinned: false,
            reactions: Vec::new(),
            attachments: Vec::new(),
            edited_at: None,
            created_at: chrono::Utc::now(),
            deleted_at: None,
            disappears_at: None,
            schema_version: 1,
            crypto_meta: Some(MLS_PENDING_META.to_string()),
            content: None,
        };
        assert_eq!(decrypt_message_content(&db_key, &msg).as_deref(), Some("gizli bekleyen mesaj"));
        assert!(decrypt_message_content(&wrong_key, &msg).is_none());

        // Legacy fallback: queued before v1.2.0 using `derive_channel_message_key`
        let chan_key = derive_channel_message_key(&ch_id, &msg_id).unwrap();
        let (leg_ct, leg_iv) = encrypt_aes_gcm(&chan_key, b"eski kuyruk mesaji").unwrap();
        let legacy_msg = Message {
            ciphertext: B64.encode(&leg_ct),
            iv: B64.encode(&leg_iv),
            ..msg
        };
        assert_eq!(
            decrypt_message_content(&db_key, &legacy_msg).as_deref(),
            Some("eski kuyruk mesaji")
        );
    }

    #[test]
    fn resolve_sender_info_masks_hidden_foreign_user_badge_totals() {
        let tmp_path = std::env::temp_dir().join(format!("ldchat_msg_badge_{}.db", Uuid::new_v4()));
        let db = crate::db::Database::open(&tmp_path).expect("open test db");
        db.run_migrations().expect("migrations");

        let viewer_id = Uuid::new_v4();
        let peer_id = Uuid::new_v4();
        let channel_id = Uuid::new_v4();

        db.upsert_profile(&peer_id, "bob", "Bob", None, None, None, None, None, None).unwrap();
        db.set_user_profile_activity_badges(&peer_id, Some(36_000), Some(18_000), Some(false)).unwrap();
        db.set_user_profile_discovery_counts(&peer_id, Some(11), Some(24)).unwrap();

        let viewer_identity = crate::models::user::Identity {
            id: viewer_id,
            username: "alice".into(),
            display_name: "Alice".into(),
            avatar_hash: None,
            banner_hash: None,
            profile_gradient: None,
            total_game_seconds: 72_000,
            total_music_seconds: 9_000,
            show_activity_badges: false,
            unique_games_count: 5,
            unique_artists_count: 17,
            identity_key_public: "pk".into(),
            signing_key_public: "sk".into(),
            created_at: chrono::Utc::now(),
            device_id: Uuid::new_v4(),
        };

        let peer_info = resolve_sender_info(&db, &channel_id, &peer_id, Some(&viewer_identity));
        assert!(!peer_info.show_activity_badges);
        assert_eq!(peer_info.total_game_seconds, 0);
        assert_eq!(peer_info.total_music_seconds, 0);
        assert_eq!(peer_info.unique_games_count, 0);
        assert_eq!(peer_info.unique_artists_count, 0);

        let self_info = resolve_sender_info(&db, &channel_id, &viewer_id, Some(&viewer_identity));
        assert!(!self_info.show_activity_badges);
        assert_eq!(self_info.total_game_seconds, 72_000);
        assert_eq!(self_info.total_music_seconds, 9_000);
        assert_eq!(self_info.unique_games_count, 5);
        assert_eq!(self_info.unique_artists_count, 17);

        drop(db);
        let _ = std::fs::remove_file(&tmp_path);
        let _ = std::fs::remove_file(tmp_path.with_extension("db-wal"));
        let _ = std::fs::remove_file(tmp_path.with_extension("db-shm"));
    }

    #[test]
    fn resolve_peer_dh_key_requires_device_key_never_bio_fallback() {
        assert!(matches!(
            resolve_peer_dh_key(None, None),
            Err(VeilError::PeerKeyMissing)
        ));
        assert!(matches!(
            resolve_peer_dh_key(Some("".into()), Some("   ".into())),
            Err(VeilError::PeerKeyMissing)
        ));
        assert_eq!(
            resolve_peer_dh_key(Some(" cached_key ".into()), None).unwrap(),
            "cached_key"
        );
        assert_eq!(
            resolve_peer_dh_key(None, Some("  remote_key  ".into())).unwrap(),
            "remote_key"
        );
    }

    #[test]
    fn foreign_restart_and_initial_chain_recovery_decrypts_without_corrupting_live_state() {
        use crate::crypto::identity::DeviceIdentity;

        let db = crate::db::Database::open(&std::path::PathBuf::from(":memory:")).unwrap();
        db.run_migrations().unwrap();
        let db_key = [0x5Au8; 32];

        let own_id = Uuid::new_v4();
        let peer_id = Uuid::new_v4();
        let ch_id = Uuid::new_v4();

        let own_dev = DeviceIdentity::from_seeds([31u8; 32], [32u8; 32]);
        let peer_dev = DeviceIdentity::from_seeds([41u8; 32], [42u8; 32]);

        let shared_own = own_dev.dh_agree(&peer_dev.dh_public_hex()).unwrap();
        let shared_peer = peer_dev.dh_agree(&own_dev.dh_public_hex()).unwrap();
        let root_own = derive_dm_root_key(&shared_own, &own_id, &peer_id).unwrap();
        let root_peer = derive_dm_root_key(&shared_peer, &own_id, &peer_id).unwrap();

        let mut peer_ratchet = RatchetState::new(
            peer_dev.dh_private_bytes(),
            &peer_dev.dh_public_hex(),
            &own_dev.dh_public_hex(),
            root_peer,
        )
        .unwrap();
        let mut own_ratchet = RatchetState::new(
            own_dev.dh_private_bytes(),
            &own_dev.dh_public_hex(),
            &peer_dev.dh_public_hex(),
            root_own,
        )
        .unwrap();
        own_ratchet.recv_count = 3;

        let extra_aad = dm_context_aad(&ch_id, &peer_id);
        let (header0, ct0, nonce0, _) = peer_ratchet
            .encrypt_with_aad(b"merhaba ilk mesaj", &extra_aad)
            .unwrap();
        let msg0 = Message {
            id: Uuid::new_v4(),
            channel_id: ch_id,
            sender_id: peer_id,
            sender_device_id: Uuid::new_v4(),
            content: None,
            ciphertext: B64.encode(&ct0),
            iv: B64.encode(&nonce0),
            crypto_meta: Some(serde_json::to_string(&header0).unwrap()),
            message_type: MessageType::Text,
            status: MessageStatus::Sent,
            reply_to_id: None,
            pinned: false,
            reactions: Vec::new(),
            attachments: Vec::new(),
            edited_at: None,
            created_at: Utc::now(),
            deleted_at: None,
            disappears_at: None,
            schema_version: 1,
        };

        assert!(can_attempt_initial_chain_recovery(&header0, &own_ratchet));
        assert!(!is_foreign_restart_candidate(&header0, &own_ratchet));

        let rotated_header = MessageHeader {
            dh_public: "ff".repeat(32),
            prev_chain_count: 0,
            message_count: 0,
            proto_version: Some(3),
        };
        assert!(is_foreign_restart_candidate(&rotated_header, &own_ratchet));

        let recovered = try_initial_chain_recovery_decrypt(
            &db,
            &db_key,
            &own_dev,
            &own_id,
            &peer_id,
            &own_ratchet,
            &msg0,
        );
        assert_eq!(recovered.as_deref(), Some("merhaba ilk mesaj"));
        assert_eq!(own_ratchet.recv_count, 3);
        assert_eq!(own_ratchet.send_count, 0);
    }

    #[test]
    fn http_409_duplicate_vs_fk_and_tombstone_ui_filter() {
        assert!(is_duplicate_insert(&VeilError::DuplicateConflict));
        assert!(!is_duplicate_insert(&VeilError::ForeignKeyViolation));
        assert!(!is_duplicate_insert(&VeilError::ServerError { code: 409 }));

        assert!(should_fallthrough_to_channel_repair(&VeilError::ForeignKeyViolation));
        assert!(should_fallthrough_to_channel_repair(&VeilError::PermissionDenied));
        assert!(!should_fallthrough_to_channel_repair(&VeilError::DuplicateConflict));

        assert_eq!(http_status_of(&VeilError::DuplicateConflict), 409);
        assert_eq!(http_status_of(&VeilError::ForeignKeyViolation), 409);

        // Old already-applied tombstones must not flood UI caches every 30 s.
        let cutoff = 1_700_000_000;
        assert!(!should_emit_tombstone_to_ui(false, cutoff - 300, cutoff));
        // Newly tombstoned locally or very recent deletions are forwarded.
        assert!(should_emit_tombstone_to_ui(true, cutoff - 300, cutoff));
        assert!(should_emit_tombstone_to_ui(false, cutoff + 90, cutoff));
    }

    #[test]
    fn authorize_pin_message_enforces_space_permissions_and_dm_membership() {
        let dir = std::env::temp_dir().join(format!("velavox_pin_authz_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::Database::open(&dir.join("test.db")).unwrap();
        db.run_migrations().unwrap();

        let owner_id = Uuid::new_v4();
        let member_id = Uuid::new_v4();
        let outsider_id = Uuid::new_v4();
        let space_id = Uuid::new_v4();
        let space_ch_id = Uuid::new_v4();
        let dm_ch_id = Uuid::new_v4();

        db.insert_space(&space_id, "SecTest", None, &owner_id).unwrap();
        db.add_space_member(&space_id, &member_id).unwrap();

        db.execute(
            "INSERT INTO channels (id, space_id, name, channel_type, position, created_at)
             VALUES (?1, ?2, 'general', 'text', 0, unixepoch())",
            rusqlite::params![space_ch_id.to_string(), space_id.to_string()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO channels (id, space_id, name, channel_type, position, created_at)
             VALUES (?1, NULL, 'dm', 'dm', 0, unixepoch())",
            rusqlite::params![dm_ch_id.to_string()],
        )
        .unwrap();
        db.add_channel_member(&dm_ch_id, &owner_id).unwrap();
        db.add_channel_member(&dm_ch_id, &member_id).unwrap();

        let make_msg = |ch: Uuid, sender: Uuid| {
            let id = Uuid::new_v4();
            let msg = Message {
                id,
                channel_id: ch,
                sender_id: sender,
                sender_device_id: Uuid::new_v4(),
                content: None,
                ciphertext: "Y3Q=".into(),
                iv: "aXY=".into(),
                crypto_meta: None,
                message_type: MessageType::Text,
                status: MessageStatus::Sent,
                reply_to_id: None,
                pinned: false,
                reactions: Vec::new(),
                attachments: Vec::new(),
                edited_at: None,
                created_at: Utc::now(),
                deleted_at: None,
                disappears_at: None,
                schema_version: 1,
            };
            db.insert_message(&msg).unwrap();
            id
        };

        let space_msg = make_msg(space_ch_id, owner_id);
        let dm_msg = make_msg(dm_ch_id, owner_id);

        // Space channel: owner allowed, plain member without pin_messages/manage_messages denied.
        assert!(authorize_pin_message(&db, &space_msg, &owner_id).is_ok());
        assert!(matches!(
            authorize_pin_message(&db, &space_msg, &member_id),
            Err(VeilError::PermissionDenied)
        ));

        // DM channel: participants allowed, outsider denied.
        assert!(authorize_pin_message(&db, &dm_msg, &owner_id).is_ok());
        assert!(authorize_pin_message(&db, &dm_msg, &member_id).is_ok());
        assert!(matches!(
            authorize_pin_message(&db, &dm_msg, &outsider_id),
            Err(VeilError::PermissionDenied)
        ));

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sender_resolution_context_resolves_batch_senders_and_role_colors() {
        let dir = std::env::temp_dir().join(format!("velavox_sender_ctx_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::Database::open(&dir.join("test.db")).unwrap();
        db.run_migrations().unwrap();

        let owner_id = Uuid::new_v4();
        let alice_id = Uuid::new_v4();
        let bob_id = Uuid::new_v4();
        let space_id = Uuid::new_v4();
        let ch_id = Uuid::new_v4();
        let role_id = Uuid::new_v4();

        db.insert_space(&space_id, "BatchChat", None, &owner_id).unwrap();
        db.insert_role(
            &role_id,
            &space_id,
            "Moderator",
            Some("#10b981"),
            &crate::models::space::Permissions::default(),
            5,
        )
        .unwrap();
        db.upsert_profile(&alice_id, "alice", "Alice", Some("av-a"), None, None, None, None, None)
            .unwrap();
        db.upsert_profile(&bob_id, "bob", "Bob", None, None, None, None, None, None)
            .unwrap();
        db.add_space_member(&space_id, &alice_id).unwrap();
        db.add_space_member(&space_id, &bob_id).unwrap();
        db.update_space_member_roles(&space_id, &alice_id, &[role_id]).unwrap();
        db.execute(
            "INSERT INTO channels (id, space_id, name, channel_type, position, created_at)
             VALUES (?1, ?2, 'genel', 'text', 0, unixepoch())",
            rusqlite::params![ch_id.to_string(), space_id.to_string()],
        )
        .unwrap();

        let ctx = SenderResolutionContext::for_channel(&db, &ch_id);
        // Owner is auto-inserted by `insert_space`, plus `alice` and `bob`.
        assert_eq!(ctx.members.len(), 3);
        assert_eq!(ctx.role_colors.get(&role_id).map(String::as_str), Some("#10b981"));

        let alice_info = resolve_sender_info_with_ctx(&db, &ctx, &alice_id, None);
        assert_eq!(alice_info.name.as_deref(), Some("Alice"));
        assert_eq!(alice_info.avatar_hash.as_deref(), Some("av-a"));
        assert_eq!(alice_info.role_color.as_deref(), Some("#10b981"));

        let bob_info = resolve_sender_info_with_ctx(&db, &ctx, &bob_id, None);
        assert_eq!(bob_info.name.as_deref(), Some("Bob"));
        assert_eq!(bob_info.role_color, None);

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn b1_v2_peer_fallback_allowed_before_v3_verified_but_blocked_after_v3_recv() {
        let alice = DeviceIdentity::generate().unwrap();
        let bob = DeviceIdentity::generate().unwrap();
        let alice_id = Uuid::new_v4();
        let bob_id = Uuid::new_v4();
        let ch_id = Uuid::new_v4();

        let shared_a = alice.dh_agree(&bob.dh_public_hex()).unwrap();
        let shared_b = bob.dh_agree(&alice.dh_public_hex()).unwrap();
        let root_a = derive_dm_root_key(&shared_a, &alice_id, &bob_id).unwrap();
        let root_b = derive_dm_root_key(&shared_b, &bob_id, &alice_id).unwrap();
        assert_eq!(root_a, root_b);

        // Bob is on a legacy v2 session; Alice starts on a fresh v3 session (recv_count == 0).
        let mut bob_v2 = RatchetState::new_v2(
            bob.dh_private_bytes(),
            &bob.dh_public_hex(),
            &alice.dh_public_hex(),
            root_b,
        )
        .unwrap();
        let mut alice_v3 = RatchetState::new(
            alice.dh_private_bytes(),
            &alice.dh_public_hex(),
            &bob.dh_public_hex(),
            root_a,
        )
        .unwrap();

        let (v2_header, v2_ct, v2_nonce, _) = bob_v2.encrypt(b"hello from v2 peer").unwrap();
        assert_eq!(v2_header.proto_version, None);

        let v2_msg = Message {
            id: Uuid::new_v4(),
            channel_id: ch_id,
            sender_id: bob_id,
            sender_device_id: Uuid::new_v4(),
            content: None,
            ciphertext: B64.encode(&v2_ct),
            iv: B64.encode(&v2_nonce),
            crypto_meta: Some(serde_json::to_string(&v2_header).unwrap()),
            message_type: MessageType::Text,
            status: MessageStatus::Sent,
            reply_to_id: None,
            pinned: false,
            reactions: Vec::new(),
            attachments: Vec::new(),
            edited_at: None,
            created_at: chrono::Utc::now(),
            deleted_at: None,
            disappears_at: None,
            schema_version: 1,
        };

        // Fresh v3 session rejects v2 header, so rebuild falls back to v2 because recv_count == 0.
        assert!(alice_v3.decrypt(&v2_header, &v2_ct, &v2_nonce).is_err());
        assert!(should_fallback_rebuild_to_v2(&[&v2_msg], &alice_v3));

        let mut alice_rebuilt_v2 = RatchetState::new_v2(
            alice.dh_private_bytes(),
            &alice.dh_public_hex(),
            &bob.dh_public_hex(),
            root_a,
        )
        .unwrap();
        let (plain, _) = alice_rebuilt_v2.decrypt(&v2_header, &v2_ct, &v2_nonce).unwrap();
        assert_eq!(plain, b"hello from v2 peer");

        // Once a v3 session has verified a real v3 message (recv_count > 0), v2 downgrade is strictly blocked.
        let mut bob_v3 = RatchetState::new(
            bob.dh_private_bytes(),
            &bob.dh_public_hex(),
            &alice.dh_public_hex(),
            root_b,
        )
        .unwrap();
        let extra_aad = dm_context_aad(&ch_id, &bob_id);
        let (v3_header, v3_ct, v3_nonce, _) = bob_v3.encrypt_with_aad(b"hello v3", &extra_aad).unwrap();
        let (v3_plain, _) = alice_v3.decrypt_with_aad(&v3_header, &v3_ct, &v3_nonce, &extra_aad).unwrap();
        assert_eq!(v3_plain, b"hello v3");
        assert_eq!(alice_v3.recv_count, 1);
        assert!(
            !should_fallback_rebuild_to_v2(&[&v2_msg], &alice_v3),
            "verified v3 session must never downgrade back to v2"
        );
    }

    #[test]
    fn m10c_ratchet_decrypt_reports_mutation_on_skipped_keys_and_dm_edit() {
        let dir = std::env::temp_dir().join(format!("velavox_m10c_ratchet_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::Database::open(&dir.join("test.db")).unwrap();
        db.run_migrations().unwrap();
        let db_key = [0x33u8; 32];
        let alice = DeviceIdentity::generate().unwrap();
        let bob = DeviceIdentity::generate().unwrap();
        let alice_id = Uuid::new_v4();
        let ch_id = Uuid::new_v4();
        let bob_id = Uuid::new_v4();
        let extra_aad = dm_context_aad(&ch_id, &bob_id);

        let shared_a = alice.dh_agree(&bob.dh_public_hex()).unwrap();
        let shared_b = bob.dh_agree(&alice.dh_public_hex()).unwrap();
        let root_a = derive_dm_root_key(&shared_a, &alice_id, &bob_id).unwrap();
        let root_b = derive_dm_root_key(&shared_b, &bob_id, &alice_id).unwrap();

        let mut alice_r = RatchetState::new(
            alice.dh_private_bytes(),
            &alice.dh_public_hex(),
            &bob.dh_public_hex(),
            root_a,
        )
        .unwrap();
        let mut bob_r = RatchetState::new(
            bob.dh_private_bytes(),
            &bob.dh_public_hex(),
            &alice.dh_public_hex(),
            root_b,
        )
        .unwrap();

        let mk_msg = |id: Uuid, header: &MessageHeader, ct: &[u8], nonce: &[u8]| Message {
            id,
            channel_id: ch_id,
            sender_id: bob_id,
            sender_device_id: Uuid::new_v4(),
            content: None,
            ciphertext: B64.encode(ct),
            iv: B64.encode(nonce),
            crypto_meta: Some(serde_json::to_string(header).unwrap()),
            message_type: MessageType::Text,
            status: MessageStatus::Sent,
            reply_to_id: None,
            pinned: false,
            reactions: Vec::new(),
            attachments: Vec::new(),
            edited_at: None,
            created_at: chrono::Utc::now(),
            deleted_at: None,
            disappears_at: None,
            schema_version: 1,
        };

        // Bob sends msg 0 and msg 1; Alice receives msg 1 FIRST (populates skipped_keys for msg 0).
        let (h0, ct0, n0, _) = bob_r.encrypt_with_aad(b"first-out-of-order", &extra_aad).unwrap();
        let (h1, ct1, n1, _) = bob_r.encrypt_with_aad(b"second-arrived-first", &extra_aad).unwrap();
        let msg0_id = Uuid::new_v4();
        let msg1 = mk_msg(Uuid::new_v4(), &h1, &ct1, &n1);
        let msg0 = mk_msg(msg0_id, &h0, &ct0, &n0);

        let (pt1, mut1) = ratchet_decrypt(&db, &db_key, &mut alice_r, &msg1).unwrap();
        assert_eq!(pt1, "second-arrived-first");
        assert!(mut1);
        assert_eq!(alice_r.skipped_keys.len(), 1);

        // Decrypting msg 0 consumes skipped_keys -> MUST report mutated = true so caller persists!
        let (pt0, mut0) = ratchet_decrypt(&db, &db_key, &mut alice_r, &msg0).unwrap();
        assert_eq!(pt0, "first-out-of-order");
        assert!(mut0, "consuming skipped_keys must mark ratchet as mutated");
        assert!(alice_r.skipped_keys.is_empty());

        // Re-reading msg 0 from message_keys cache -> mutated = false.
        let (pt0_cached, mut0_cached) = ratchet_decrypt(&db, &db_key, &mut alice_r, &msg0).unwrap();
        assert_eq!(pt0_cached, "first-out-of-order");
        assert!(!mut0_cached, "cached key read must not mark ratchet as mutated");

        // Bob edits msg 0 (same message id, new ciphertext + advanced header) -> stale cached key
        // fails, live ratchet decrypts edit, MUST report mutated = true!
        let (h2, ct2, n2, _) = bob_r.encrypt_with_aad(b"edited-first-msg", &extra_aad).unwrap();
        let msg0_edited = mk_msg(msg0_id, &h2, &ct2, &n2);
        let (pt0_edit, mut0_edit) = ratchet_decrypt(&db, &db_key, &mut alice_r, &msg0_edited).unwrap();
        assert_eq!(pt0_edit, "edited-first-msg");
        assert!(mut0_edit, "DM edit advancing live ratchet must mark ratchet as mutated");

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
