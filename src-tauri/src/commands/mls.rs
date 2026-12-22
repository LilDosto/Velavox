//! MLS grup E2EE (RFC 9420) komutları ve otomatik el sıkışma (KeyPackage + Welcome + Commit) motoru.
//!
//! Akış:
//! 1. Her kullanıcı giriş / oturum açılışında OpenMLS KeyPackage havuzu (5 adet) üretip
//!    yalnızca ortak kısmını `mls_key_packages` tablosuna yayınlar; özel anahtarlar cihazda
//!    `db_key` ile AES-256-GCM şifreli tutulur.
//! 2. Kanal sahibi / mevcut MLS üyeleri, grupta olmayan topluluk üyelerini tespit eder,
//!    `claim_mls_key_package` RPC'siyle atomik olarak KeyPackage alır, `add_key_package_with_commit`
//!    çalıştırır; Commit'i `mls_commits` (UNIQUE(channel_id, epoch)) ve Welcome'ı `mls_welcomes`
//!    tablolarına yazar. Eşzamanlı Commit (409) durumunda yerel oturum bozulmadan geri yüklenir,
//!    kazanan Commit uygulanır ve işlem tekrarlanır.
//! 3. Katılan üye ve mevcut üyeler girişte, davet kullanımında, kanal açılışında, mesaj/ses
//!    öncesinde ve Supabase Realtime üzerinden gelen `mls_welcomes` / `mls_commits` olaylarıyla
//!    otomatik olarak aynı MLS epoch'una senkronize olur.
//! 4. Anahtar malzemesi yalnızca cihazlarda — sunucu hiçbir zaman düz metin veya anahtar görmez.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager, State};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use crate::config;
use crate::crypto::group::MlsGroupSession;
use crate::db::Database;
use crate::error::{VeilError, VeilResult};
use crate::models::channel::ChannelType;
use crate::models::message::Message;
use crate::state::AppState;

const MLS_CIPHERSUITE: openmls_traits::types::Ciphersuite =
    openmls_traits::types::Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519;

const KEY_PACKAGE_TARGET_POOL: usize = 5;
const KEY_PACKAGE_MIN_POOL: usize = 3;
const MAX_CONCURRENT_ADD_RETRIES: usize = 3;

pub const MLS_PENDING_HANDSHAKE_MSG: &str =
    "Şifreli anahtar el sıkışması bekleniyor — sunucu sahibi veya mevcut bir üye çevrimiçi olduğunda kanal otomatik olarak açılacak.";

/// Budget for one full MLS sync (Welcome/Commit/KeyPackage network chain) when a
/// message send or a UI command is waiting on it. Without this cap the chain is a
/// sequence of HTTP calls (each allowed its own client timeout), so a stalled
/// endpoint could keep a send spinning for a minute or more.
pub(crate) const MLS_SYNC_TIMEOUT: Duration = Duration::from_secs(8);
pub(crate) const MLS_SYNC_TIMEOUT_MSG: &str =
    "Mesaj gönderilemedi: şifreli kanal el sıkışması zaman aşımına uğradı.";

/// How many consecutive failed handshake attempts before a locked-out member
/// publishes an explicit "please re-add me" Welcome request.
const WELCOME_REQUEST_AFTER_ATTEMPTS: i64 = 3;

/// Minimum seconds between two re-add requests for the same channel (a slow but
/// perfectly valid first Welcome must not trigger a duplicate leaf).
const WELCOME_REQUEST_COOLDOWN_SECS: i64 = 30;

/// Marks a `mls_welcomes` row as "this member has no usable group state, please
/// re-add me" instead of an actual Welcome envelope.
const WELCOME_REQUEST_ENCODING: &str = "welcome_request";

/// Cooperative deadline for one sync.
///
/// This used to be a plain `tokio::time::timeout(..)` around the whole sync,
/// which CANCELLED the future mid-transaction: the `mls_commits` row could be
/// published while the local epoch (`mls_sessions`) or the Welcome row was still
/// pending. That left the sender behind its own commit — every later add lost the
/// epoch slot with 409 forever — and left the added member in the ratchet tree
/// with no Welcome (permanent `waiting_key`).
///
/// Cancellation is now only observed at *safe boundaries* (before starting a new
/// network round-trip / member). The publish transaction itself always runs to
/// completion, is journalled in `mls_pending_publish` before its first remote
/// write, and is finished (or rolled back) by `recover_pending_publish` on the
/// next sync. Local timings still keep the whole sync close to the 8 s budget;
/// the only overshoot is one in-flight request or one publish transaction.
#[derive(Debug, Clone, Copy)]
struct SyncBudget {
    deadline: tokio::time::Instant,
}

impl SyncBudget {
    fn start() -> Self {
        Self { deadline: tokio::time::Instant::now() + MLS_SYNC_TIMEOUT }
    }

    /// `true` while new work may still be started. Never cancels in-flight work.
    fn available(&self, channel_id: &Uuid, stage: &str) -> bool {
        if tokio::time::Instant::now() >= self.deadline {
            warn!(
                "MLS_SYNC_BUDGET_EXHAUSTED channel={} stage={} budget_ms={} action=finish_started_work",
                channel_id,
                stage,
                MLS_SYNC_TIMEOUT.as_millis()
            );
            return false;
        }
        true
    }
}

/// Run one MLS sync within the cooperative time budget. The inner function
/// serializes on a per-channel lock; the lock is only dropped once the current
/// step finished, so a waiting caller never observes a half-written epoch.
pub(crate) async fn sync_channel_with_timeout(
    state: &AppState,
    channel_id: &Uuid,
) -> VeilResult<MlsChannelStatus> {
    sync_channel_inner(state, channel_id, SyncBudget::start()).await
}

static CHANNEL_LOCKS: Lazy<std::sync::Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>> =
    Lazy::new(|| std::sync::Mutex::new(HashMap::new()));

static KEY_PACKAGE_LOCK: Lazy<tokio::sync::Mutex<()>> = Lazy::new(|| tokio::sync::Mutex::new(()));

fn channel_lock(channel_id: Uuid) -> Arc<tokio::sync::Mutex<()>> {
    let mut map = CHANNEL_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    map.entry(channel_id)
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn parse_channel_id(s: &str) -> VeilResult<Uuid> {
    Uuid::parse_str(s).map_err(|_| VeilError::InvalidInput("Invalid channel ID".into()))
}

fn parse_user_id(s: &str) -> VeilResult<Uuid> {
    Uuid::parse_str(s).map_err(|_| VeilError::InvalidInput("Invalid user ID".into()))
}

fn parse_space_id(s: &str) -> VeilResult<Uuid> {
    Uuid::parse_str(s).map_err(|_| VeilError::InvalidInput("Invalid space ID".into()))
}

/// Ensure local helper SQLite tables exist (one-shot per Database instance;
/// already created eagerly by migration `0029_mls_activity_tables_and_perf_indexes`).
fn ensure_local_mls_tables(db: &Database) -> VeilResult<()> {
    if db.is_mls_tables_ready() {
        return Ok(());
    }
    db.execute(
        "CREATE TABLE IF NOT EXISTS mls_local_key_packages (
            id          TEXT PRIMARY KEY,
            user_id     TEXT NOT NULL,
            kp_b64      TEXT NOT NULL,
            secret_blob TEXT NOT NULL,
            created_at  INTEGER NOT NULL DEFAULT (unixepoch())
        )",
        [],
    )?;
    db.execute(
        "CREATE TABLE IF NOT EXISTS mls_decrypted_cache (
            message_id     TEXT PRIMARY KEY,
            content_cipher TEXT NOT NULL,
            content_nonce  TEXT NOT NULL,
            created_at     INTEGER NOT NULL DEFAULT (unixepoch())
        )",
        [],
    )?;
    // Journal for an in-flight commit publish. Written BEFORE the first remote
    // write and cleared only once the commit is durably published (or confirmed
    // lost to a concurrent commit). Payload is AES-256-GCM encrypted with the
    // device `db_key` — it carries the pre-commit session snapshot.
    db.execute(
        "CREATE TABLE IF NOT EXISTS mls_pending_publish (
            channel_id TEXT PRIMARY KEY,
            payload    TEXT NOT NULL,
            created_at INTEGER NOT NULL DEFAULT (unixepoch())
        )",
        [],
    )?;
    // Consecutive failed handshake attempts per channel: decides when a
    // locked-out member (wiped DB / new device) asks to be re-added.
    db.execute(
        "CREATE TABLE IF NOT EXISTS mls_handshake_attempts (
            channel_id      TEXT PRIMARY KEY,
            attempts        INTEGER NOT NULL DEFAULT 0,
            last_attempt_at INTEGER NOT NULL DEFAULT 0,
            last_request_at INTEGER NOT NULL DEFAULT 0
        )",
        [],
    )?;
    // Upgrade a table created by an earlier build of this same change.
    let _ = db.execute(
        "ALTER TABLE mls_handshake_attempts ADD COLUMN last_request_at INTEGER NOT NULL DEFAULT 0",
        [],
    );
    db.mark_mls_tables_ready();
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MlsChannelStatus {
    pub channel_id: String,
    pub ready: bool,
    pub pending_handshake: bool,
    pub epoch: u64,
    pub member_count: usize,
    pub added_members: usize,
    pub applied_commits: usize,
    pub consumed_welcome: bool,
    pub status_message: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredKeyPackageSecret {
    signer_private: String,
    storage: Vec<(String, String)>,
}

#[derive(Debug, Deserialize)]
struct ClaimedKeyPackage {
    id: String,
    #[allow(dead_code)]
    user_id: String,
    key_package: String,
}

#[derive(Debug, Clone)]
struct WelcomeRecord {
    envelope: String,
    sender_id: Option<Uuid>,
    key_package_id: Option<Uuid>,
    encoding: String,
}

// ── Local session persistence ───────────────────────────────────────────────

async fn load_session_optional(state: &AppState, channel_id: &Uuid) -> VeilResult<Option<MlsGroupSession>> {
    let db_key = state.get_db_key().await.ok_or(VeilError::Unauthenticated)?;
    let blob = {
        let db = state.db.read().await;
        db.query_row(
            "SELECT session_blob FROM mls_sessions WHERE channel_id = ?1",
            rusqlite::params![channel_id.to_string()],
            |row| row.get::<_, String>(0),
        )
        .ok()
    };
    let Some(blob) = blob else {
        return Ok(None);
    };
    let session = tokio::task::spawn_blocking(move || -> VeilResult<MlsGroupSession> {
        let payload = B64.decode(blob).map_err(|_| VeilError::SerializationError)?;
        if payload.len() < 12 {
            return Err(VeilError::SerializationError);
        }
        let split = payload.len() - 12;
        let plain = crate::crypto::decrypt_aes_gcm(&db_key, &payload[..split], &payload[split..])?;
        MlsGroupSession::deserialize(&plain)
    })
    .await
    .map_err(|_| VeilError::SerializationError)??;
    Ok(Some(session))
}

/// Oturumu DB'den yükle (çöz) veya yoksa hata döndür.
pub(crate) async fn load_session(state: &AppState, channel_id: &Uuid) -> VeilResult<MlsGroupSession> {
    load_session_optional(state, channel_id)
        .await?
        .ok_or_else(|| VeilError::InvalidInput(MLS_PENDING_HANDSHAKE_MSG.into()))
}

pub(crate) async fn save_session(
    state: &AppState,
    channel_id: &Uuid,
    session: &MlsGroupSession,
) -> VeilResult<()> {
    let db_key = state.get_db_key().await.ok_or(VeilError::Unauthenticated)?;
    let plain = session.serialize()?;
    let encoded_blob = tokio::task::spawn_blocking(move || -> VeilResult<String> {
        let (ct, nonce) = crate::crypto::encrypt_aes_gcm(&db_key, &plain)?;
        let mut payload = ct;
        payload.extend_from_slice(&nonce);
        Ok(B64.encode(&payload))
    })
    .await
    .map_err(|_| VeilError::EncryptionError)??;
    let db = state.db.read().await;
    db.execute(
        "INSERT INTO mls_sessions (channel_id, session_blob, updated_at) VALUES (?1, ?2, unixepoch())
         ON CONFLICT(channel_id) DO UPDATE SET session_blob = ?2, updated_at = unixepoch()",
        rusqlite::params![channel_id.to_string(), encoded_blob],
    )?;
    Ok(())
}

/// Full rollback snapshot of a session (base64 of the same bytes `save_session`
/// encrypts). Taken before a speculative commit so a lost epoch race can be
/// undone without ever persisting a half-committed group.
fn session_snapshot(session: &MlsGroupSession) -> VeilResult<String> {
    Ok(B64.encode(session.serialize()?))
}

fn session_from_snapshot(snapshot_b64: &str) -> VeilResult<MlsGroupSession> {
    let bytes = B64.decode(snapshot_b64).map_err(|_| VeilError::SerializationError)?;
    MlsGroupSession::deserialize(&bytes)
}

async fn delete_local_session(state: &AppState, channel_id: &Uuid) {
    let db = state.db.read().await;
    let _ = db.execute(
        "DELETE FROM mls_sessions WHERE channel_id = ?1",
        rusqlite::params![channel_id.to_string()],
    );
}

// ── Interrupted-publish journal (cancellation / crash safety) ───────────────

/// Intent record for one commit publish. The publish order is:
/// 1. journal (this row, encrypted), 2. local session at the new epoch,
/// 3. Welcome row, 4. `mls_commits` insert, 5. clear journal.
/// Any interruption between 1 and 5 is finished or rolled back by
/// [`recover_pending_publish`] on the next sync.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingPublish {
    epoch: u64,
    commit_b64: String,
    welcome_envelope: String,
    welcome_encoding: String,
    member_id: String,
    key_package_id: Option<String>,
    pre_commit_session_b64: String,
}

async fn store_pending_publish(
    state: &AppState,
    channel_id: &Uuid,
    pending: &PendingPublish,
) -> VeilResult<()> {
    let db_key = state.get_db_key().await.ok_or(VeilError::Unauthenticated)?;
    let plain = serde_json::to_vec(pending).map_err(|_| VeilError::SerializationError)?;
    let (ct, nonce) = crate::crypto::encrypt_aes_gcm(&db_key, &plain)?;
    let mut payload = ct;
    payload.extend_from_slice(&nonce);
    let db = state.db.read().await;
    ensure_local_mls_tables(&db)?;
    db.execute(
        "INSERT INTO mls_pending_publish (channel_id, payload, created_at)
         VALUES (?1, ?2, unixepoch())
         ON CONFLICT(channel_id) DO UPDATE SET payload = ?2, created_at = unixepoch()",
        rusqlite::params![channel_id.to_string(), B64.encode(&payload)],
    )?;
    Ok(())
}

async fn load_pending_publish(state: &AppState, channel_id: &Uuid) -> Option<PendingPublish> {
    let db_key = state.get_db_key().await?;
    let blob = {
        let db = state.db.read().await;
        ensure_local_mls_tables(&db).ok()?;
        db.query_row(
            "SELECT payload FROM mls_pending_publish WHERE channel_id = ?1",
            rusqlite::params![channel_id.to_string()],
            |row| row.get::<_, String>(0),
        )
        .ok()?
    };
    let payload = B64.decode(blob).ok()?;
    if payload.len() < 12 {
        return None;
    }
    let split = payload.len() - 12;
    let plain = crate::crypto::decrypt_aes_gcm(&db_key, &payload[..split], &payload[split..]).ok()?;
    serde_json::from_slice(&plain).ok()
}

async fn clear_pending_publish(state: &AppState, channel_id: &Uuid) {
    let db = state.db.read().await;
    let _ = ensure_local_mls_tables(&db);
    let _ = db.execute(
        "DELETE FROM mls_pending_publish WHERE channel_id = ?1",
        rusqlite::params![channel_id.to_string()],
    );
}

/// Record one failed handshake attempt and decide whether a re-add request is
/// due now. Requests need repeated failures and are rate-limited to one per
/// [`WELCOME_REQUEST_COOLDOWN_SECS`], so a slow (but still valid) first Welcome
/// cannot make existing members add a duplicate leaf.
async fn record_handshake_attempt(state: &AppState, channel_id: &Uuid) -> (i64, bool) {
    let db = state.db.read().await;
    if ensure_local_mls_tables(&db).is_err() {
        return (0, false);
    }
    let previous: Option<(i64, i64)> = db
        .query_row(
            "SELECT attempts, last_request_at FROM mls_handshake_attempts WHERE channel_id = ?1",
            rusqlite::params![channel_id.to_string()],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
        .ok();
    let (previous_attempts, last_request_at) = previous.unwrap_or((0, 0));
    let _ = db.execute(
        "INSERT INTO mls_handshake_attempts (channel_id, attempts, last_attempt_at)
         VALUES (?1, 1, unixepoch())
         ON CONFLICT(channel_id) DO UPDATE SET attempts = attempts + 1, last_attempt_at = unixepoch()",
        rusqlite::params![channel_id.to_string()],
    );
    let attempts = previous_attempts + 1;
    let now = chrono::Utc::now().timestamp();
    let due = attempts >= WELCOME_REQUEST_AFTER_ATTEMPTS
        && now - last_request_at >= WELCOME_REQUEST_COOLDOWN_SECS;
    (attempts, due)
}

/// Stamp the last time this device actually published a re-add request.
async fn mark_welcome_request_sent(state: &AppState, channel_id: &Uuid) {
    let db = state.db.read().await;
    if ensure_local_mls_tables(&db).is_err() {
        return;
    }
    let _ = db.execute(
        "INSERT INTO mls_handshake_attempts (channel_id, attempts, last_attempt_at, last_request_at)
         VALUES (?1, 0, 0, unixepoch())
         ON CONFLICT(channel_id) DO UPDATE SET last_request_at = unixepoch()",
        rusqlite::params![channel_id.to_string()],
    );
}

async fn reset_handshake_attempts(state: &AppState, channel_id: &Uuid) {
    let db = state.db.read().await;
    let _ = ensure_local_mls_tables(&db);
    let _ = db.execute(
        "DELETE FROM mls_handshake_attempts WHERE channel_id = ?1",
        rusqlite::params![channel_id.to_string()],
    );
}

// ── Remote MLS state helpers ────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct RemoteCommit {
    sender_id: Option<Uuid>,
}

/// Which commit owns `epoch`?
/// `Ok(None)` = nothing published there (safe to publish ours), `Err(_)` = state
/// unknown. Callers must never roll back a local epoch on `Err` — only on a
/// *confirmed* foreign commit, because a lost HTTP response may still have been
/// committed server-side.
async fn fetch_remote_commit_epoch(
    state: &AppState,
    channel_id: &Uuid,
    epoch: u64,
) -> VeilResult<Option<RemoteCommit>> {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return Ok(None);
    }
    let filter = format!(
        "channel_id=eq.{}&epoch=eq.{}&select=epoch,sender_id",
        channel_id, epoch
    );
    let rows = {
        let api = state.network.read().await.api_snapshot();
        api.select::<serde_json::Value>("mls_commits", &filter, None, Some(1))
            .await?
    };
    Ok(rows.first().map(|row| RemoteCommit {
        sender_id: row
            .get("sender_id")
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok()),
    }))
}

async fn insert_mls_commit(
    state: &AppState,
    channel_id: &Uuid,
    sender_id: &Uuid,
    epoch: u64,
    commit_b64: &str,
) -> VeilResult<()> {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return Ok(());
    }
    let api = state.network.read().await.api_snapshot();
    api.insert(
        "mls_commits",
        &serde_json::json!({
            "channel_id": channel_id.to_string(),
            "epoch": epoch,
            "sender_id": sender_id.to_string(),
            "commit_data": commit_b64,
        }),
    )
    .await
}

/// Persist a Welcome locally and upsert it remotely (idempotent on
/// `channel_id,user_id`). Deliberately written BEFORE the matching commit is
/// published so a member never sits in the ratchet tree without a Welcome.
#[allow(clippy::too_many_arguments)]
async fn upsert_welcome(
    state: &AppState,
    channel_id: &Uuid,
    sender_id: &Uuid,
    member_id: &Uuid,
    key_package_id: Option<&str>,
    epoch: u64,
    envelope: &str,
    encoding: &str,
) -> VeilResult<()> {
    {
        let db = state.db.read().await;
        let _ = ensure_local_mls_tables(&db);
        let _ = db.execute(
            "INSERT INTO mls_welcomes (channel_id, user_id, envelope, created_at)
             VALUES (?1, ?2, ?3, unixepoch())
             ON CONFLICT(channel_id, user_id) DO UPDATE SET envelope = ?3, created_at = unixepoch()",
            rusqlite::params![channel_id.to_string(), member_id.to_string(), envelope],
        );
    }
    if !config::configured("VEILANON_SUPABASE_URL") {
        return Ok(());
    }
    let mut row = serde_json::json!({
        "channel_id": channel_id.to_string(),
        "user_id": member_id.to_string(),
        "sender_id": sender_id.to_string(),
        "epoch": epoch,
        "encoding": encoding,
        "envelope": envelope,
    });
    if let Some(kp) = key_package_id {
        row["key_package_id"] = serde_json::Value::String(kp.to_string());
    }
    let api = state.network.read().await.api_snapshot();
    api.upsert("mls_welcomes", &row, "channel_id,user_id").await
}

/// Raw `mls_welcomes` row state for one member: `(epoch, sender_id, encoding)`.
async fn fetch_welcome_row_raw(
    state: &AppState,
    channel_id: &Uuid,
    user_id: &Uuid,
) -> Option<(u64, Option<Uuid>, String)> {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return None;
    }
    let filter = format!(
        "channel_id=eq.{}&user_id=eq.{}&select=epoch,sender_id,encoding",
        channel_id, user_id
    );
    let rows = {
        let api = state.network.read().await.api_snapshot();
        api.select::<serde_json::Value>("mls_welcomes", &filter, None, Some(1))
            .await
            .ok()?
    };
    let row = rows.first()?;
    Some((
        row.get("epoch").and_then(|v| v.as_u64()).unwrap_or(0),
        row
            .get("sender_id")
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok()),
        row
            .get("encoding")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
    ))
}

/// Re-write the journalled Welcome unless a *newer* Welcome already exists:
/// another member re-added this user at a later epoch and their tree must win.
async fn upsert_journal_welcome(
    state: &AppState,
    channel_id: &Uuid,
    self_id: &Uuid,
    member_id: &Uuid,
    pending: &PendingPublish,
    journal_epoch: u64,
) -> VeilResult<bool> {
    if let Some((epoch, _sender, _encoding)) =
        fetch_welcome_row_raw(state, channel_id, member_id).await
    {
        if epoch > journal_epoch {
            debug!(
                "MLS_WELCOME_SUPERSEDED channel={} member={} journal_epoch={} existing_epoch={}",
                channel_id, member_id, journal_epoch, epoch
            );
            return Ok(false);
        }
    }
    upsert_welcome(
        state,
        channel_id,
        self_id,
        member_id,
        pending.key_package_id.as_deref(),
        journal_epoch,
        &pending.welcome_envelope,
        &pending.welcome_encoding,
    )
    .await?;
    Ok(true)
}

/// Remove a Welcome this device published for a commit that lost its epoch race
/// (it points at a tree that does not exist), so the member is re-added cleanly
/// instead of joining a phantom epoch.
async fn withdraw_welcome(
    state: &AppState,
    channel_id: &Uuid,
    sender_id: &Uuid,
    member_id: &Uuid,
    epoch: u64,
) {
    {
        let db = state.db.read().await;
        let _ = db.execute(
            "DELETE FROM mls_welcomes WHERE channel_id = ?1 AND user_id = ?2",
            rusqlite::params![channel_id.to_string(), member_id.to_string()],
        );
    }
    if !config::configured("VEILANON_SUPABASE_URL") {
        return;
    }
    let filter = format!(
        "channel_id=eq.{}&user_id=eq.{}&sender_id=eq.{}&epoch=eq.{}",
        channel_id, member_id, sender_id, epoch
    );
    let api = state.network.read().await.api_snapshot();
    let _ = api.delete("mls_welcomes", &filter).await;
}

// ── Decrypted MLS message cache (AES-256-GCM encrypted at rest with db_key) ─

const MLS_CACHE_ENVELOPE_PREFIX: &str = "\x1fmls_ct_v2:";

fn ciphertext_sha256_hex(ciphertext: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, ciphertext.as_bytes());
    hex::encode(digest.as_ref())
}

pub(crate) fn cache_decrypted_mls_message(
    db: &Database,
    db_key: &[u8; 32],
    message_id: &Uuid,
    ciphertext: &str,
    plaintext: &str,
) {
    if ensure_local_mls_tables(db).is_err() {
        return;
    }
    let payload = if ciphertext.is_empty() {
        plaintext.to_string()
    } else {
        format!(
            "{}{}\x1f{}",
            MLS_CACHE_ENVELOPE_PREFIX,
            ciphertext_sha256_hex(ciphertext),
            plaintext
        )
    };
    if let Ok((ct, nonce)) = crate::crypto::encrypt_aes_gcm(db_key, payload.as_bytes()) {
        let _ = db.execute(
            "INSERT INTO mls_decrypted_cache (message_id, content_cipher, content_nonce, created_at)
             VALUES (?1, ?2, ?3, unixepoch())
             ON CONFLICT(message_id) DO UPDATE SET content_cipher = ?2, content_nonce = ?3, created_at = unixepoch()",
            rusqlite::params![message_id.to_string(), B64.encode(&ct), B64.encode(&nonce)],
        );
    }
}

pub(crate) fn load_cached_mls_message(
    db: &Database,
    db_key: &[u8; 32],
    message_id: &Uuid,
    current_ciphertext: &str,
) -> Option<String> {
    let _ = ensure_local_mls_tables(db);
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT content_cipher, content_nonce FROM mls_decrypted_cache WHERE message_id = ?1",
            rusqlite::params![message_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok();
    let (ct_b64, nonce_b64) = row?;
    let ct = B64.decode(ct_b64).ok()?;
    let nonce = B64.decode(nonce_b64).ok()?;
    let plain = crate::crypto::decrypt_aes_gcm(db_key, &ct, &nonce).ok()?;
    let decoded = String::from_utf8(plain).ok()?;
    if let Some(rest) = decoded.strip_prefix(MLS_CACHE_ENVELOPE_PREFIX) {
        let (stored_hash, real_plaintext) = rest.split_once('\x1f')?;
        if !current_ciphertext.is_empty() && stored_hash != ciphertext_sha256_hex(current_ciphertext) {
            // Ciphertext changed (e.g. message was edited): treat as cache miss
            // so the new ciphertext is decrypted instead of serving stale text.
            return None;
        }
        return Some(real_plaintext.to_string());
    }
    Some(decoded)
}

// ── Peer DH key resolution ──────────────────────────────────────────────────

async fn resolve_peer_dh_public(state: &AppState, user_id: &Uuid) -> Option<String> {
    let local = {
        let db = state.db.read().await;
        db.get_profile_dh_public(user_id).ok().flatten()
    };
    if let Some(ref key) = local {
        if !key.trim().is_empty() {
            return local;
        }
    }
    if !config::configured("VEILANON_SUPABASE_URL") {
        return None;
    }
    super::auth::ensure_supabase_session(state).await;
    let dev_filter = format!("user_id=eq.{}&select=public_key,signing_public_key", user_id);
    let dev_rows = {
        let api = state.network.read().await.api_snapshot();
        api.select::<serde_json::Value>("devices", &dev_filter, Some("created_at.desc"), Some(1))
            .await
            .unwrap_or_default()
    };
    let dev = dev_rows.first()?;
    let pk = dev
        .get("public_key")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)?;
    let spk = dev.get("signing_public_key").and_then(|v| v.as_str());

    // Cache into local user_profiles for subsequent handshakes.
    {
        let db = state.db.read().await;
        let profile = db.get_profile_by_id(user_id).ok().flatten();
        let uname = profile.as_ref().map(|p| p.0.as_str()).unwrap_or("");
        let disp = profile.as_ref().map(|p| p.1.as_str()).unwrap_or("");
        let av = profile.as_ref().and_then(|p| p.2.as_deref());
        let _ = db.upsert_profile(user_id, uname, disp, av, Some(&pk), spk, None, None, None);
    }
    Some(pk)
}

// ── Local KeyPackage bundle store ───────────────────────────────────────────

async fn store_local_key_package(
    state: &AppState,
    kp_id: &Uuid,
    user_id: &Uuid,
    kp_b64: &str,
    signer_private_b64: &str,
    storage: Vec<(String, String)>,
) -> VeilResult<()> {
    let db_key = state.get_db_key().await.ok_or(VeilError::Unauthenticated)?;
    let secret = StoredKeyPackageSecret {
        signer_private: signer_private_b64.to_string(),
        storage,
    };
    let secret_json = serde_json::to_vec(&secret).map_err(|_| VeilError::SerializationError)?;
    let (ct, nonce) = crate::crypto::encrypt_aes_gcm(&db_key, &secret_json)?;
    let mut payload = ct;
    payload.extend_from_slice(&nonce);

    let db = state.db.read().await;
    ensure_local_mls_tables(&db)?;
    db.execute(
        "INSERT INTO mls_local_key_packages (id, user_id, kp_b64, secret_blob, created_at)
         VALUES (?1, ?2, ?3, ?4, unixepoch())
         ON CONFLICT(id) DO UPDATE SET kp_b64 = ?3, secret_blob = ?4, created_at = unixepoch()",
        rusqlite::params![
            kp_id.to_string(),
            user_id.to_string(),
            kp_b64,
            B64.encode(&payload),
        ],
    )?;
    Ok(())
}

async fn load_local_key_packages(
    state: &AppState,
    user_id: &Uuid,
    preferred_id: Option<&Uuid>,
) -> VeilResult<Vec<(Uuid, StoredKeyPackageSecret)>> {
    let db_key = state.get_db_key().await.ok_or(VeilError::Unauthenticated)?;
    let rows: Vec<(String, String)> = {
        let db = state.db.read().await;
        ensure_local_mls_tables(&db)?;
        db.query_map(
            "SELECT id, secret_blob FROM mls_local_key_packages WHERE user_id = ?1 ORDER BY created_at DESC",
            rusqlite::params![user_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
    };

    let mut out = Vec::with_capacity(rows.len());
    for (id_str, blob) in rows {
        let Ok(id) = Uuid::parse_str(&id_str) else { continue };
        let Ok(payload) = B64.decode(blob) else { continue };
        if payload.len() < 12 {
            continue;
        }
        let split = payload.len() - 12;
        let Ok(plain) = crate::crypto::decrypt_aes_gcm(&db_key, &payload[..split], &payload[split..]) else {
            continue;
        };
        let Ok(secret) = serde_json::from_slice::<StoredKeyPackageSecret>(&plain) else {
            continue;
        };
        out.push((id, secret));
    }

    if let Some(pref) = preferred_id {
        if let Some(pos) = out.iter().position(|(id, _)| id == pref) {
            let item = out.remove(pos);
            out.insert(0, item);
        }
    }
    Ok(out)
}

async fn delete_local_key_package(state: &AppState, kp_id: &Uuid) {
    let db = state.db.read().await;
    let _ = ensure_local_mls_tables(&db);
    let _ = db.execute(
        "DELETE FROM mls_local_key_packages WHERE id = ?1",
        rusqlite::params![kp_id.to_string()],
    );
}

/// Automatically publish/replenish fresh OpenMLS KeyPackages to Supabase for the current user.
/// Removes orphaned remote unused KeyPackages whose private key no longer exists on this device.
pub(crate) async fn ensure_key_packages_published(state: &AppState) -> VeilResult<usize> {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return Ok(0);
    }
    let Some(identity) = state.get_or_restore_identity().await else {
        return Ok(0);
    };
    if state.get_db_key().await.is_none() {
        return Ok(0);
    }

    let _guard = KEY_PACKAGE_LOCK.lock().await;
    super::auth::ensure_supabase_session(state).await;

    // 1. Read local KeyPackage IDs for current user.
    let local_ids: HashSet<String> = {
        let db = state.db.read().await;
        ensure_local_mls_tables(&db)?;
        let ids: Vec<String> = db.query_map(
            "SELECT id FROM mls_local_key_packages WHERE user_id = ?1",
            rusqlite::params![identity.id.to_string()],
            |r| r.get(0),
        )?;
        ids.into_iter().collect()
    };

    // 2. Fetch remote unused KeyPackages for current user (with 401 refresh retry).
    let filter = format!("user_id=eq.{}&consumed=eq.false&select=id", identity.id);
    let remote_rows = super::auth::select_authenticated::<serde_json::Value>(
        state,
        "mls_key_packages",
        &filter,
        None,
        Some(50),
    )
    .await?;

    let mut valid_remote_count = 0usize;
    let mut orphaned_remote_ids: Vec<String> = Vec::new();
    for row in remote_rows {
        if let Some(id_str) = row.get("id").and_then(|v| v.as_str()) {
            if local_ids.contains(id_str) {
                valid_remote_count += 1;
            } else {
                orphaned_remote_ids.push(id_str.to_string());
            }
        }
    }

    // 3. Clean up orphaned remote unused KPs (e.g., after local DB wipe/reinstall)
    //    so peers never encrypt a Welcome to a KP whose private key is lost.
    if !orphaned_remote_ids.is_empty() {
        let del_filter = format!(
            "user_id=eq.{}&id=in.({})",
            identity.id,
            orphaned_remote_ids.join(",")
        );
        let first_del = {
            let api = state.network.read().await.api_snapshot();
            api.delete("mls_key_packages", &del_filter).await
        };
        if matches!(first_del, Err(VeilError::Unauthenticated | VeilError::PermissionDenied))
            && super::auth::force_refresh_supabase_session(state).await
        {
            let api = state.network.read().await.api_snapshot();
            let _ = api.delete("mls_key_packages", &del_filter).await;
        }
        info!(
            "Cleaned up {} orphaned remote MLS KeyPackage(s)",
            orphaned_remote_ids.len()
        );
    }

    // 4. Prune very old local KeyPackages (> 30 days) to bound local DB growth.
    {
        let db = state.db.read().await;
        let _ = db.execute(
            "DELETE FROM mls_local_key_packages WHERE user_id = ?1 AND created_at < unixepoch() - 2592000",
            rusqlite::params![identity.id.to_string()],
        );
    }

    if valid_remote_count >= KEY_PACKAGE_MIN_POOL {
        return Ok(0);
    }

    let to_generate = KEY_PACKAGE_TARGET_POOL.saturating_sub(valid_remote_count);
    let mut published = 0usize;

    for _ in 0..to_generate {
        let kp_id = Uuid::new_v4();
        let (kp_bytes, signer_bytes, storage) =
            MlsGroupSession::create_key_package(MLS_CIPHERSUITE, &identity.id.to_string())?;
        let kp_b64 = B64.encode(&kp_bytes);
        let signer_b64 = B64.encode(&signer_bytes);

        // Persist encrypted private bundle locally FIRST before publishing public KP.
        store_local_key_package(state, &kp_id, &identity.id, &kp_b64, &signer_b64, storage).await?;

        let kp_payload = serde_json::json!({
            "id": kp_id.to_string(),
            "user_id": identity.id.to_string(),
            "key_package": kp_b64,
            "consumed": false,
        });
        let mut insert_res = {
            let api = state.network.read().await.api_snapshot();
            api.insert("mls_key_packages", &kp_payload).await
        };
        if matches!(insert_res, Err(VeilError::Unauthenticated | VeilError::PermissionDenied))
            && super::auth::force_refresh_supabase_session(state).await
        {
            let api = state.network.read().await.api_snapshot();
            insert_res = api.insert("mls_key_packages", &kp_payload).await;
        }

        match insert_res {
            Ok(()) => {
                published += 1;
            }
            Err(e) => {
                warn!("Failed to publish MLS KeyPackage {}: {}", kp_id, e);
                delete_local_key_package(state, &kp_id).await;
                break;
            }
        }
    }

    if published > 0 {
        info!("Published {} fresh OpenMLS KeyPackage(s)", published);
    }
    Ok(published)
}

// ── Channel metadata / participant helpers ──────────────────────────────────

struct ChannelContext {
    channel_type: String,
    space_id: Option<Uuid>,
    owner_id: Option<Uuid>,
}

async fn resolve_channel_context(state: &AppState, channel_id: &Uuid) -> VeilResult<Option<ChannelContext>> {
    let mut ctype_opt: Option<String> = None;
    let mut space_id_opt: Option<Uuid> = None;
    let mut owner_id_opt: Option<Uuid> = None;

    {
        let db = state.db.read().await;
        if let Ok((ct, sid)) = db.query_row(
            "SELECT channel_type, space_id FROM channels WHERE id = ?1",
            rusqlite::params![channel_id.to_string()],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
        ) {
            ctype_opt = Some(ct);
            space_id_opt = sid.and_then(|s| Uuid::parse_str(&s).ok());
        }
        if let Some(sid) = space_id_opt {
            if let Ok(Some(sp)) = db.get_space(&sid) {
                owner_id_opt = Some(sp.owner_id);
            }
        }
    }

    if (ctype_opt.is_none() || (space_id_opt.is_some() && owner_id_opt.is_none()))
        && config::configured("VEILANON_SUPABASE_URL")
    {
        super::auth::ensure_supabase_session(state).await;
        if ctype_opt.is_none() {
            let filter = format!(
                "id=eq.{}&select=id,space_id,name,channel_type,position,is_nsfw,is_e2ee",
                channel_id
            );
            let rows = {
                let api = state.network.read().await.api_snapshot();
                api.select::<serde_json::Value>("channels", &filter, None, Some(1))
                    .await
                    .unwrap_or_default()
            };
            if let Some(ch) = rows.first() {
                let cname = ch.get("name").and_then(|v| v.as_str()).unwrap_or("kanal");
                let ct_str = ch
                    .get("channel_type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("text")
                    .to_lowercase();
                let sid = ch
                    .get("space_id")
                    .and_then(|v| v.as_str())
                    .and_then(|s| Uuid::parse_str(s).ok());
                let pos = ch.get("position").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let is_nsfw = ch.get("is_nsfw").and_then(|v| v.as_bool()).unwrap_or(false);
                let is_e2ee = ch.get("is_e2ee").and_then(|v| v.as_bool()).unwrap_or(true);
                let ctype_enum = ChannelType::from_db_string(&ct_str);

                let channel = crate::models::channel::Channel {
                    id: *channel_id,
                    space_id: sid,
                    name: cname.to_string(),
                    channel_type: ctype_enum,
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
                let db_key = state.get_db_key().await;
                let db = state.db.read().await;
                let _ = db.upsert_channel(&channel, db_key.as_ref());
                ctype_opt = Some(ct_str);
                space_id_opt = sid;
            }
        }

        if let Some(sid) = space_id_opt {
            if owner_id_opt.is_none() {
                let sp_filter = format!("id=eq.{}&select=id,name,owner_id,icon_hash", sid);
                let sp_rows = {
                    let api = state.network.read().await.api_snapshot();
                    api.select::<serde_json::Value>("spaces", &sp_filter, None, Some(1))
                        .await
                        .unwrap_or_default()
                };
                if let Some(sp) = sp_rows.first() {
                    if let Some(oid) = sp
                        .get("owner_id")
                        .and_then(|v| v.as_str())
                        .and_then(|s| Uuid::parse_str(s).ok())
                    {
                        owner_id_opt = Some(oid);
                        let name = sp.get("name").and_then(|v| v.as_str()).unwrap_or("Topluluk");
                        let icon = sp.get("icon_hash").and_then(|v| v.as_str());
                        let db = state.db.read().await;
                        let _ = db.insert_space(&sid, name, icon, &oid);
                    }
                }
            }
        }
    }

    let Some(channel_type) = ctype_opt else {
        return Ok(None);
    };
    Ok(Some(ChannelContext {
        channel_type: channel_type.to_lowercase(),
        space_id: space_id_opt,
        owner_id: owner_id_opt,
    }))
}

fn is_direct_dm_type(channel_type: &str) -> bool {
    matches!(channel_type, "dm" | "direct_message" | "directmessage")
}

fn is_category_type(channel_type: &str) -> bool {
    channel_type == "category"
}

/// Result of channel-membership resolution.
struct MemberResolution {
    members: Vec<Uuid>,
    /// Number of rows the authoritative remote membership query returned, when
    /// it succeeded. `None` means "not configured" or "query failed", and a
    /// `Some(0)` response cannot be trusted for group creation either: the owner
    /// is always a member, so an empty list means the response is degraded.
    remote_rows: Option<usize>,
}

async fn resolve_channel_members_ex(
    state: &AppState,
    channel_id: &Uuid,
    ctx: &ChannelContext,
) -> MemberResolution {
    let mut members: HashSet<Uuid> = HashSet::new();
    let mut remote_rows: Option<usize> = None;
    if let Some(oid) = ctx.owner_id {
        members.insert(oid);
    }

    if let Some(space_id) = ctx.space_id {
        {
            let db = state.db.read().await;
            if let Ok(local_members) = db.list_space_members(&space_id) {
                for m in local_members {
                    members.insert(m.user_id);
                }
            }
        }
        if config::configured("VEILANON_SUPABASE_URL") {
            let filter = format!("space_id=eq.{}&select=user_id", space_id);
            let remote = {
                let api = state.network.read().await.api_snapshot();
                api.select::<serde_json::Value>("memberships", &filter, None, Some(250))
                    .await
            };
            if let Ok(rows) = remote {
                remote_rows = Some(rows.len());
                let db = state.db.read().await;
                for row in rows {
                    if let Some(uid) = row
                        .get("user_id")
                        .and_then(|v| v.as_str())
                        .and_then(|s| Uuid::parse_str(s).ok())
                    {
                        members.insert(uid);
                        let _ = db.add_space_member(&space_id, &uid);
                    }
                }
            }
        }
    } else {
        {
            let db = state.db.read().await;
            if let Ok(local_cm) = db.list_channel_members(channel_id) {
                for uid in local_cm {
                    members.insert(uid);
                }
            }
        }
        if config::configured("VEILANON_SUPABASE_URL") {
            let filter = format!("channel_id=eq.{}&select=user_id", channel_id);
            let remote = {
                let api = state.network.read().await.api_snapshot();
                api.select::<serde_json::Value>("channel_members", &filter, None, Some(100))
                    .await
            };
            if let Ok(rows) = remote {
                remote_rows = Some(rows.len());
                let db = state.db.read().await;
                for row in rows {
                    if let Some(uid) = row
                        .get("user_id")
                        .and_then(|v| v.as_str())
                        .and_then(|s| Uuid::parse_str(s).ok())
                    {
                        members.insert(uid);
                        let _ = db.add_channel_member(channel_id, &uid);
                    }
                }
            }
        }
    }

    let mut sorted: Vec<Uuid> = members.into_iter().collect();
    sorted.sort();
    MemberResolution { members: sorted, remote_rows }
}

/// Membership list only (best effort) — used by diagnostics and legacy callers.
async fn resolve_channel_members(
    state: &AppState,
    channel_id: &Uuid,
    ctx: &ChannelContext,
) -> Vec<Uuid> {
    resolve_channel_members_ex(state, channel_id, ctx)
        .await
        .members
}

// ── Welcome wrap / unwrap helpers ───────────────────────────────────────────

/// Derive a dedicated AES-256-GCM key for outer MLS Welcome envelopes via
/// HKDF-SHA256, rejecting all-zero low-order X25519 shared secrets.
fn derive_welcome_wrap_key(shared: &[u8; 32], channel_id: &Uuid) -> VeilResult<[u8; 32]> {
    use ring::hkdf;
    if shared.iter().all(|&b| b == 0) {
        return Err(VeilError::KeyDerivationError);
    }
    let salt = hkdf::Salt::new(hkdf::HKDF_SHA256, channel_id.as_bytes());
    let prk = salt.extract(shared);
    let mut key = [0u8; 32];
    prk.expand(&[b"veilanon-mls-welcome-v2"], hkdf::HKDF_SHA256)
        .map_err(|_| VeilError::KeyDerivationError)?
        .fill(&mut key)
        .map_err(|_| VeilError::KeyDerivationError)?;
    Ok(key)
}

fn wrap_welcome_bytes_v2(
    shared: &[u8; 32],
    channel_id: &Uuid,
    welcome_bytes: &[u8],
) -> VeilResult<(String, &'static str)> {
    let wrap_key = derive_welcome_wrap_key(shared, channel_id)?;
    let (ct, nonce) =
        crate::crypto::encrypt_aes_gcm_with_aad(&wrap_key, welcome_bytes, channel_id.as_bytes())?;
    let mut payload = ct;
    payload.extend_from_slice(&nonce);
    Ok((B64.encode(&payload), "dh_v2"))
}

fn unwrap_welcome_bytes(
    shared: &[u8; 32],
    channel_id: &Uuid,
    encoding: &str,
    payload: &[u8],
) -> VeilResult<Vec<u8>> {
    if payload.len() < 12 || shared.iter().all(|&b| b == 0) {
        return Err(VeilError::DecryptionError);
    }
    let split = payload.len() - 12;
    if encoding == "dh_v2" {
        let wrap_key = derive_welcome_wrap_key(shared, channel_id)?;
        crate::crypto::decrypt_aes_gcm_with_aad(
            &wrap_key,
            &payload[..split],
            &payload[split..],
            channel_id.as_bytes(),
        )
    } else {
        // Legacy `dh_v1`: raw X25519 shared secret with empty AAD (read compatibility).
        crate::crypto::decrypt_aes_gcm(shared, &payload[..split], &payload[split..])
    }
}

async fn wrap_welcome_for_member(
    state: &AppState,
    channel_id: &Uuid,
    member_id: &Uuid,
    welcome_bytes: &[u8],
) -> VeilResult<(String, &'static str)> {
    // Try outer X25519(sender_dh, member_dh) + HKDF-SHA256 AES-256-GCM layer for metadata privacy.
    if let Some(member_dh) = resolve_peer_dh_public(state, member_id).await {
        let device_opt = state.device_identity.read().await.clone();
        if let Some(device) = device_opt {
            if let Ok(shared) = device.dh_agree(&member_dh) {
                if let Ok(wrapped) = wrap_welcome_bytes_v2(&shared, channel_id, welcome_bytes) {
                    return Ok(wrapped);
                }
            }
        }
    }
    // Fallback: OpenMLS Welcome itself is already HPKE-encrypted to the member's KeyPackage.
    Ok((B64.encode(welcome_bytes), "mls_raw"))
}

async fn unwrap_welcome_record(
    state: &AppState,
    channel_id: &Uuid,
    record: &WelcomeRecord,
    fallback_owner_id: Option<Uuid>,
) -> VeilResult<Vec<u8>> {
    if record.encoding == "mls_raw" {
        return B64
            .decode(&record.envelope)
            .map_err(|_| VeilError::DecryptionError);
    }

    let payload = B64
        .decode(&record.envelope)
        .map_err(|_| VeilError::DecryptionError)?;
    if payload.len() < 12 {
        return Err(VeilError::DecryptionError);
    }

    let device = state
        .device_identity
        .read()
        .await
        .clone()
        .ok_or(VeilError::Unauthenticated)?;

    let mut candidate_senders: Vec<Uuid> = Vec::new();
    if let Some(sid) = record.sender_id {
        candidate_senders.push(sid);
    }
    if let Some(oid) = fallback_owner_id {
        if !candidate_senders.contains(&oid) {
            candidate_senders.push(oid);
        }
    }

    for sender_id in candidate_senders {
        if let Some(sender_dh) = resolve_peer_dh_public(state, &sender_id).await {
            if let Ok(shared) = device.dh_agree(&sender_dh) {
                if let Ok(plain) =
                    unwrap_welcome_bytes(&shared, channel_id, &record.encoding, &payload)
                {
                    return Ok(plain);
                }
            }
        }
    }

    Err(VeilError::DecryptionError)
}

async fn fetch_welcome_for_user(
    state: &AppState,
    channel_id: &Uuid,
    user_id: &Uuid,
) -> Option<WelcomeRecord> {
    // 1. Prefer Supabase (authoritative latest Welcome with sender_id & key_package_id).
    if config::configured("VEILANON_SUPABASE_URL") {
        let filter = format!(
            "channel_id=eq.{}&user_id=eq.{}&select=envelope,sender_id,key_package_id,encoding",
            channel_id, user_id
        );
        let rows = {
            let api = state.network.read().await.api_snapshot();
            api.select::<serde_json::Value>("mls_welcomes", &filter, None, Some(1))
                .await
                .unwrap_or_default()
        };
        if let Some(row) = rows.first() {
            if let Some(envelope) = row.get("envelope").and_then(|v| v.as_str()) {
                let sender_id = row
                    .get("sender_id")
                    .and_then(|v| v.as_str())
                    .and_then(|s| Uuid::parse_str(s).ok());
                let key_package_id = row
                    .get("key_package_id")
                    .and_then(|v| v.as_str())
                    .and_then(|s| Uuid::parse_str(s).ok());
                let encoding = row
                    .get("encoding")
                    .and_then(|v| v.as_str())
                    .unwrap_or("dh_v1")
                    .to_string();
                // A re-add request is not a Welcome: ignore it here (it is written
                // by the locked-out member and answered by `reissue_requested_welcomes`).
                if encoding == WELCOME_REQUEST_ENCODING {
                    return None;
                }
                return Some(WelcomeRecord {
                    envelope: envelope.to_string(),
                    sender_id,
                    key_package_id,
                    encoding,
                });
            }
        }
    }

    // 2. Local SQLite fallback.
    let local_env = {
        let db = state.db.read().await;
        db.query_row(
            "SELECT envelope FROM mls_welcomes WHERE channel_id = ?1 AND user_id = ?2",
            rusqlite::params![channel_id.to_string(), user_id.to_string()],
            |r| r.get::<_, String>(0),
        )
        .ok()
    };
    local_env.map(|envelope| WelcomeRecord {
        envelope,
        sender_id: None,
        key_package_id: None,
        encoding: "dh_v1".to_string(),
    })
}

async fn delete_consumed_welcome(state: &AppState, channel_id: &Uuid, user_id: &Uuid) {
    {
        let db = state.db.read().await;
        let _ = db.execute(
            "DELETE FROM mls_welcomes WHERE channel_id = ?1 AND user_id = ?2",
            rusqlite::params![channel_id.to_string(), user_id.to_string()],
        );
    }
    if config::configured("VEILANON_SUPABASE_URL") {
        let api = state.network.read().await.api_snapshot();
        let filter = format!("channel_id=eq.{}&user_id=eq.{}", channel_id, user_id);
        let _ = api.delete("mls_welcomes", &filter).await;
    }
}

/// Outcome of one Welcome-consumption attempt.
enum WelcomeConsume {
    Joined(Box<MlsGroupSession>),
    /// Nothing addressed to this device.
    NoWelcome,
    /// A Welcome row exists but this device cannot use it (its KeyPackage private
    /// key is gone after a DB wipe / device change). This is what triggers a
    /// re-add request.
    Unusable,
}

async fn try_consume_welcome_inner(
    state: &AppState,
    channel_id: &Uuid,
    user_id: &Uuid,
    fallback_owner_id: Option<Uuid>,
) -> VeilResult<WelcomeConsume> {
    let Some(welcome_rec) = fetch_welcome_for_user(state, channel_id, user_id).await else {
        return Ok(WelcomeConsume::NoWelcome);
    };

    let welcome_bytes = match unwrap_welcome_record(state, channel_id, &welcome_rec, fallback_owner_id).await {
        Ok(b) => b,
        Err(e) => {
            warn!("Failed to unwrap MLS Welcome for channel {}: {}", channel_id, e);
            return Ok(WelcomeConsume::Unusable);
        }
    };

    let local_kps = load_local_key_packages(state, user_id, welcome_rec.key_package_id.as_ref()).await?;
    for (kp_id, secret) in local_kps {
        let Ok(signer_bytes) = B64.decode(&secret.signer_private) else {
            continue;
        };
        if let Ok(session) = MlsGroupSession::join_from_welcome(
            &welcome_bytes,
            &signer_bytes,
            &secret.storage,
            &user_id.to_string(),
        ) {
            save_session(state, channel_id, &session).await?;
            delete_consumed_welcome(state, channel_id, user_id).await;
            delete_local_key_package(state, &kp_id).await;
            info!(
                "Consumed MLS Welcome for channel {} (epoch {}, kp {})",
                channel_id,
                session.epoch(),
                kp_id
            );
            return Ok(WelcomeConsume::Joined(Box::new(session)));
        }
    }

    warn!(
        "MLS Welcome found for channel {} (kp {:?}), but no matching local KeyPackage could join",
        channel_id, welcome_rec.key_package_id
    );
    Ok(WelcomeConsume::Unusable)
}

// ── Pending Commit application ──────────────────────────────────────────────

#[derive(Debug, Default)]
struct CommitApplyOutcome {
    applied: usize,
    /// A commit above our epoch exists but could not be applied. When the first
    /// such commit is our own, this device is in the state the old
    /// mid-transaction cancellation produced and needs explicit repair.
    blocked: bool,
}

async fn apply_pending_commits_inner(
    state: &AppState,
    channel_id: &Uuid,
    session: &mut MlsGroupSession,
    budget: SyncBudget,
) -> VeilResult<CommitApplyOutcome> {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return Ok(CommitApplyOutcome::default());
    }

    let cur_epoch = session.epoch();
    let filter = format!(
        "channel_id=eq.{}&epoch=gt.{}&select=epoch,sender_id,commit_data",
        channel_id, cur_epoch
    );
    let rows = {
        let api = state.network.read().await.api_snapshot();
        api.select::<serde_json::Value>("mls_commits", &filter, Some("epoch.asc"), Some(200))
            .await
            .unwrap_or_default()
    };

    let mut outcome = CommitApplyOutcome::default();
    for row in rows {
        if !budget.available(channel_id, "apply_commits") {
            break;
        }
        let Some(target_epoch) = row.get("epoch").and_then(|v| v.as_u64()) else {
            continue;
        };
        if target_epoch <= session.epoch() {
            continue;
        }
        let Some(commit_b64) = row.get("commit_data").and_then(|v| v.as_str()) else {
            continue;
        };
        let Ok(commit_bytes) = B64.decode(commit_b64) else {
            continue;
        };

        match session.process_commit(&commit_bytes) {
            Ok(new_epoch) => {
                save_session(state, channel_id, session).await?;
                outcome.applied += 1;
                debug!(
                    "Applied MLS Commit for channel {} -> epoch {}",
                    channel_id, new_epoch
                );
            }
            Err(e) => {
                warn!(
                    "Failed to apply MLS Commit (target epoch {}) for channel {}: {}",
                    target_epoch, channel_id, e
                );
                outcome.blocked = true;
                break;
            }
        }
    }

    Ok(outcome)
}

// ── Missing Member Addition (Welcome + Commit push with 409 conflict retry) ─

fn session_member_uuid_set(session: &MlsGroupSession, self_id: &Uuid) -> HashSet<Uuid> {
    let mut set: HashSet<Uuid> = session
        .member_identities()
        .into_iter()
        .filter_map(|s| Uuid::parse_str(&s).ok())
        .collect();
    // Self is always in our own local MLS session (covers legacy sessions created with "veilanon").
    set.insert(*self_id);
    set
}

/// Result of one commit-publish attempt.
#[derive(Debug)]
enum PublishOutcome {
    /// Commit is durably published at this epoch and the Welcome was written.
    Published { epoch: u64 },
    /// Another member's commit owns the epoch slot. The speculative local state
    /// and the stale Welcome were rolled back; the caller merges the winner and
    /// retries.
    Lost { epoch: u64 },
    /// Outcome unknown (network fault / unreadable epoch state). The journal and
    /// the advanced local epoch are kept so the next sync finishes the publish
    /// instead of leaving this device behind its own commit.
    Deferred { epoch: u64, reason: String },
}

/// Add one member and publish the resulting Commit/Welcome cancellation-safely.
///
/// Ordering (the whole point of this function):
/// 1. journal the intent (pre-commit snapshot + exact bytes to publish),
/// 2. persist the *advanced* local session — so this device can never be behind
///    a commit it authored itself (which caused endless 409s),
/// 3. upsert the Welcome — so the member is never in the tree without one
///    (which caused a permanent `waiting_key`),
/// 4. publish the Commit, 5. clear the journal.
/// A timeout can no longer cancel between 3 and 5: the caller's budget is only
/// checked before the transaction starts.
async fn publish_add(
    state: &AppState,
    channel_id: &Uuid,
    self_id: &Uuid,
    session: &mut MlsGroupSession,
    member_id: &Uuid,
    key_package_bytes: &[u8],
    key_package_id: Option<&str>,
) -> VeilResult<PublishOutcome> {
    let pre_commit_snapshot = session_snapshot(session)?;
    let (commit_bytes, welcome_bytes, new_epoch) =
        match session.add_key_package_for_member_with_commit(key_package_bytes, &member_id.to_string()) {
            Ok(tuple) => tuple,
            Err(e) => {
                *session = session_from_snapshot(&pre_commit_snapshot)?;
                return Err(e);
            }
        };

    // Wrap the Welcome before the journal: this only reads the peer's DH key and
    // a failure here means nothing was written yet.
    let (envelope, encoding) = match wrap_welcome_for_member(state, channel_id, member_id, &welcome_bytes).await {
        Ok(tuple) => tuple,
        Err(e) => {
            *session = session_from_snapshot(&pre_commit_snapshot)?;
            return Err(e);
        }
    };

    let pending = PendingPublish {
        epoch: new_epoch,
        commit_b64: B64.encode(&commit_bytes),
        welcome_envelope: envelope.clone(),
        welcome_encoding: encoding.to_string(),
        member_id: member_id.to_string(),
        key_package_id: key_package_id.map(str::to_string),
        pre_commit_session_b64: pre_commit_snapshot.clone(),
    };

    // 1. Durable intent BEFORE any remote write.
    if let Err(e) = store_pending_publish(state, channel_id, &pending).await {
        // Nothing was written: keep the in-memory session identical to the DB.
        *session = session_from_snapshot(&pre_commit_snapshot)?;
        return Err(e);
    }

    // 2. Local epoch first: never behind our own commit.
    if let Err(e) = save_session(state, channel_id, session).await {
        // The DB still holds the pre-commit epoch, so drop the journal and roll
        // the in-memory session back to match it.
        clear_pending_publish(state, channel_id).await;
        *session = session_from_snapshot(&pre_commit_snapshot)?;
        return Err(e);
    }

    // 3. Welcome before the commit becomes visible to the new member.
    if let Err(e) = upsert_welcome(
        state,
        channel_id,
        self_id,
        member_id,
        key_package_id,
        new_epoch,
        &envelope,
        encoding,
    )
    .await
    {
        // Non-fatal: the journal re-upserts the Welcome on the next sync.
        warn!(
            "MLS_WELCOME_UPLOAD_FAILED channel={} member={} epoch={} err={} action=journal_retry",
            channel_id, member_id, new_epoch, e
        );
    }

    // 4. Publish the commit.
    match insert_mls_commit(state, channel_id, self_id, new_epoch, &pending.commit_b64).await {
        Ok(()) => {
            clear_pending_publish(state, channel_id).await;
            // A concurrent adder may have overwritten the Welcome row with one that
            // belongs to a tree that just lost this epoch. The Welcome must match
            // the winning commit, so re-assert ours when that happened.
            if let Some((row_epoch, sender, row_encoding)) =
                fetch_welcome_row_raw(state, channel_id, member_id).await
            {
                if row_epoch == new_epoch
                    && sender != Some(*self_id)
                    && row_encoding != WELCOME_REQUEST_ENCODING
                {
                    warn!(
                        "MLS_WELCOME_ROW_CONFLICT channel={} member={} epoch={} action=rewrite_winner",
                        channel_id, member_id, new_epoch
                    );
                    if let Err(e) = upsert_welcome(
                        state,
                        channel_id,
                        self_id,
                        member_id,
                        key_package_id,
                        new_epoch,
                        &envelope,
                        encoding,
                    )
                    .await
                    {
                        warn!(
                            "MLS_WELCOME_REWRITE_FAILED channel={} member={} epoch={} err={}",
                            channel_id, member_id, new_epoch, e
                        );
                    }
                }
            }
            info!(
                "Auto-added member {} to MLS channel {} (epoch {})",
                member_id, channel_id, new_epoch
            );
            Ok(PublishOutcome::Published { epoch: new_epoch })
        }
        Err(e) => {
            // A lost response can still mean the row was written, so ask the
            // server who owns this epoch before touching the local state.
            match fetch_remote_commit_epoch(state, channel_id, new_epoch).await {
                Ok(Some(remote)) if remote.sender_id == Some(*self_id) => {
                    clear_pending_publish(state, channel_id).await;
                    info!(
                        "MLS_COMMIT_ALREADY_PUBLISHED channel={} epoch={} (insert reported: {})",
                        channel_id, new_epoch, e
                    );
                    Ok(PublishOutcome::Published { epoch: new_epoch })
                }
                Ok(Some(_)) => {
                    // Confirmed loss: roll the speculative epoch back and drop the
                    // Welcome that points at a tree that never existed.
                    *session = session_from_snapshot(&pre_commit_snapshot)?;
                    save_session(state, channel_id, session).await?;
                    clear_pending_publish(state, channel_id).await;
                    withdraw_welcome(state, channel_id, self_id, member_id, new_epoch).await;
                    warn!(
                        "MLS_COMMIT_CONFLICT channel={} epoch={} member={} err={} action=rollback_and_merge_winner",
                        channel_id, new_epoch, member_id, e
                    );
                    Ok(PublishOutcome::Lost { epoch: new_epoch })
                }
                Ok(None) if matches!(e, VeilError::ServerError { code: 409 } | VeilError::DuplicateConflict) => {
                    // 409 but the winning row is not readable yet: keep everything.
                    Ok(PublishOutcome::Deferred { epoch: new_epoch, reason: e.to_string() })
                }
                Ok(None) => {
                    // Definitively not published: safe to roll back.
                    *session = session_from_snapshot(&pre_commit_snapshot)?;
                    save_session(state, channel_id, session).await?;
                    clear_pending_publish(state, channel_id).await;
                    withdraw_welcome(state, channel_id, self_id, member_id, new_epoch).await;
                    Err(e)
                }
                Err(check_err) => {
                    warn!(
                        "MLS_COMMIT_OUTCOME_UNKNOWN channel={} epoch={} insert_err={} check_err={} action=journal_retry",
                        channel_id, new_epoch, e, check_err
                    );
                    Ok(PublishOutcome::Deferred { epoch: new_epoch, reason: e.to_string() })
                }
            }
        }
    }
}

/// Finish (or roll back) a publish that a timeout/crash interrupted.
///
/// - journal epoch > local epoch: the local session was never advanced, so no
///   commit was published (the journal is written before `save_session`) → drop
///   the journal and let the normal flow retry.
/// - journal epoch < local epoch: stale journal → drop it.
/// - journal epoch == local epoch: ask the server who owns that epoch. Ours →
///   done. Foreign → roll back to the pre-commit snapshot and merge the winner.
///   Nobody → republish the journalled commit idempotently (409-safe).
async fn recover_pending_publish(
    state: &AppState,
    channel_id: &Uuid,
    self_id: &Uuid,
    session: &mut MlsGroupSession,
) -> VeilResult<Option<u64>> {
    let Some(pending) = load_pending_publish(state, channel_id).await else {
        return Ok(None);
    };
    let journal_epoch = pending.epoch;
    let local_epoch = session.epoch();

    if local_epoch != journal_epoch {
        warn!(
            "MLS_PENDING_PUBLISH_STALE channel={} journal_epoch={} local_epoch={} action=discard",
            channel_id, journal_epoch, local_epoch
        );
        clear_pending_publish(state, channel_id).await;
        return Ok(None);
    }

    let Some(member_id) = Uuid::parse_str(&pending.member_id).ok() else {
        clear_pending_publish(state, channel_id).await;
        return Ok(None);
    };

    match fetch_remote_commit_epoch(state, channel_id, journal_epoch).await {
        Ok(Some(remote)) if remote.sender_id == Some(*self_id) => {
            clear_pending_publish(state, channel_id).await;
            info!(
                "MLS_PENDING_PUBLISH_RECOVERED channel={} epoch={} action=commit_already_published",
                channel_id, journal_epoch
            );
            // Make sure the member can actually consume the epoch we just kept.
            if let Err(e) = upsert_journal_welcome(
                state,
                channel_id,
                self_id,
                &member_id,
                &pending,
                journal_epoch,
            )
            .await
            {
                warn!(
                    "MLS_RECOVERED_WELCOME_UPSERT_FAILED channel={} member={} err={}",
                    channel_id, member_id, e
                );
            }
            Ok(Some(journal_epoch))
        }
        Ok(Some(_)) => {
            *session = session_from_snapshot(&pending.pre_commit_session_b64)?;
            save_session(state, channel_id, session).await?;
            clear_pending_publish(state, channel_id).await;
            withdraw_welcome(state, channel_id, self_id, &member_id, journal_epoch).await;
            warn!(
                "MLS_PENDING_PUBLISH_LOST channel={} epoch={} member={} action=rollback_and_merge_winner",
                channel_id, journal_epoch, member_id
            );
            Ok(None)
        }
        Ok(None) => {
            // Re-publish idempotently: the Welcome is already there, the commit is
            // the only missing write.
            if let Err(e) = upsert_journal_welcome(
                state,
                channel_id,
                self_id,
                &member_id,
                &pending,
                journal_epoch,
            )
            .await
            {
                warn!(
                    "MLS_PENDING_WELCOME_RETRY_FAILED channel={} member={} err={}",
                    channel_id, member_id, e
                );
            }
            match insert_mls_commit(state, channel_id, self_id, journal_epoch, &pending.commit_b64).await
            {
                Ok(()) => {
                    clear_pending_publish(state, channel_id).await;
                    info!(
                        "MLS_PENDING_PUBLISH_RECOVERED channel={} epoch={} member={} action=commit_republished",
                        channel_id, journal_epoch, member_id
                    );
                    Ok(Some(journal_epoch))
                }
                Err(e) => {
                    // Re-check the slot: a 409 here means somebody else won while
                    // we were retrying, otherwise keep the journal for later.
                    match fetch_remote_commit_epoch(state, channel_id, journal_epoch).await {
                        Ok(Some(remote)) if remote.sender_id == Some(*self_id) => {
                            clear_pending_publish(state, channel_id).await;
                            Ok(Some(journal_epoch))
                        }
                        Ok(Some(_)) => {
                            *session = session_from_snapshot(&pending.pre_commit_session_b64)?;
                            save_session(state, channel_id, session).await?;
                            clear_pending_publish(state, channel_id).await;
                            withdraw_welcome(state, channel_id, self_id, &member_id, journal_epoch).await;
                            Ok(None)
                        }
                        _ => {
                            warn!(
                                "MLS_PENDING_PUBLISH_RETRY_FAILED channel={} epoch={} err={} action=keep_journal",
                                channel_id, journal_epoch, e
                            );
                            Err(e)
                        }
                    }
                }
            }
        }
        Err(e) => {
            warn!(
                "MLS_PENDING_PUBLISH_UNKNOWN channel={} epoch={} err={} action=keep_journal",
                channel_id, journal_epoch, e
            );
            Ok(None)
        }
    }
}

/// Outcome of one "ensure this member has group state" attempt.
struct MemberAddResult {
    added: bool,
    commits_applied: usize,
    /// A commit publish is journalled but not yet confirmed on the server. Stop
    /// starting new epochs until the next sync finishes it — a later commit would
    /// otherwise reference an epoch the server does not have yet.
    deferred: bool,
}

impl MemberAddResult {
    fn plain(added: bool, commits_applied: usize) -> Self {
        Self { added, commits_applied, deferred: false }
    }
}

/// Make sure `member_id` has usable group state.
///
/// `reissue = true` is used when the member explicitly asked for a new Welcome
/// (wiped DB / new device): they are usually ALREADY in the ratchet tree, so the
/// normal "already a member" short-circuit is skipped and a fresh KeyPackage is
/// added as a new leaf they can actually decrypt with.
async fn ensure_member_in_group(
    state: &AppState,
    channel_id: &Uuid,
    self_id: &Uuid,
    member_id: &Uuid,
    session: &mut MlsGroupSession,
    budget: SyncBudget,
    reissue: bool,
) -> VeilResult<MemberAddResult> {
    let mut applied_commits = 0usize;

    for attempt in 0..MAX_CONCURRENT_ADD_RETRIES {
        // Pull and apply any commits that arrived before we commit.
        applied_commits +=
            apply_pending_commits_inner(state, channel_id, session, budget)
                .await?
                .applied;

        let already_member = session_member_uuid_set(session, self_id).contains(member_id);
        if already_member && !reissue {
            return Ok(MemberAddResult::plain(false, applied_commits));
        }
        if !budget.available(channel_id, "add_member") {
            return Ok(MemberAddResult::plain(false, applied_commits));
        }

        // Atomically claim one unused KeyPackage for `member_id`.
        let claimed: Vec<ClaimedKeyPackage> = {
            let api = state.network.read().await.api_snapshot();
            api
                .rpc(
                    "claim_mls_key_package",
                    &serde_json::json!({ "p_user_id": member_id.to_string() }),
                )
                .await
                .unwrap_or_default()
        };
        let Some(kp) = claimed.into_iter().next() else {
            debug!(
                "No unused MLS KeyPackage available yet for user {} (channel {})",
                member_id, channel_id
            );
            return Ok(MemberAddResult::plain(false, applied_commits));
        };
        let Ok(kp_bytes) = B64.decode(&kp.key_package) else {
            warn!("Invalid base64 KeyPackage {} for user {}", kp.id, member_id);
            return Ok(MemberAddResult::plain(false, applied_commits));
        };

        // Never start the publish transaction without budget left: it must run to
        // completion, so beginning it at the deadline would overrun by a whole
        // transaction. The claimed KeyPackage is replenished on a later sync.
        if !budget.available(channel_id, "publish_commit") {
            return Ok(MemberAddResult::plain(false, applied_commits));
        }

        match publish_add(
            state,
            channel_id,
            self_id,
            session,
            member_id,
            &kp_bytes,
            Some(&kp.id),
        )
        .await
        {
            Ok(PublishOutcome::Published { epoch }) => {
                info!(
                    "MLS_MEMBER_ADDED channel={} member={} epoch={} attempt={} reissue={}",
                    channel_id, member_id, epoch, attempt + 1, reissue
                );
                return Ok(MemberAddResult::plain(true, applied_commits));
            }
            Ok(PublishOutcome::Lost { epoch }) => {
                info!(
                    "Concurrent MLS commit conflict at epoch {} on channel {} (attempt {}), merging winner",
                    epoch,
                    channel_id,
                    attempt + 1
                );
                continue;
            }
            Ok(PublishOutcome::Deferred { epoch, reason }) => {
                warn!(
                    "MLS_ADD_DEFERRED channel={} member={} epoch={} reason={} action=journal_retry",
                    channel_id, member_id, epoch, reason
                );
                return Ok(MemberAddResult {
                    added: false,
                    commits_applied: applied_commits,
                    deferred: true,
                });
            }
            Err(e) => {
                warn!(
                    "OpenMLS add/publish failed for user {} in channel {}: {}",
                    member_id, channel_id, e
                );
                return Ok(MemberAddResult::plain(false, applied_commits));
            }
        }
    }

    warn!(
        "MLS_ADD_GAVE_UP channel={} member={} attempts={}",
        channel_id, member_id, MAX_CONCURRENT_ADD_RETRIES
    );
    Ok(MemberAddResult::plain(false, applied_commits))
}

async fn add_missing_members_inner(
    state: &AppState,
    channel_id: &Uuid,
    self_id: &Uuid,
    all_members: &[Uuid],
    session: &mut MlsGroupSession,
    budget: SyncBudget,
) -> VeilResult<(usize, usize)> {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return Ok((0, 0));
    }

    let mut total_added = 0usize;
    let mut total_commits_applied = 0usize;

    for &member_id in all_members {
        if member_id == *self_id {
            continue;
        }
        if session_member_uuid_set(session, self_id).contains(&member_id) {
            continue;
        }
        if !budget.available(channel_id, "add_missing_members") {
            break;
        }
        let result =
            ensure_member_in_group(state, channel_id, self_id, &member_id, session, budget, false)
                .await?;
        total_commits_applied += result.commits_applied;
        if result.added {
            total_added += 1;
        }
        if result.deferred {
            break;
        }
    }

    Ok((total_added, total_commits_applied))
}

// ── Locked-out member recovery (wiped DB / new device) ──────────────────────

async fn local_key_package_ids(state: &AppState, user_id: &Uuid) -> HashSet<String> {
    let db = state.db.read().await;
    if ensure_local_mls_tables(&db).is_err() {
        return HashSet::new();
    }
    db.query_map(
        "SELECT id FROM mls_local_key_packages WHERE user_id = ?1",
        rusqlite::params![user_id.to_string()],
        |row| row.get::<_, String>(0),
    )
    .unwrap_or_default()
    .into_iter()
    .collect()
}

/// Ask existing members to re-add this device.
///
/// A consumed Welcome is deleted and existing members only check the ratchet
/// tree, so a member whose local DB was wiped (or who moved to a new device)
/// used to stay locked out forever. They now publish an explicit request row
/// (same primary key as a Welcome, `encoding = welcome_request`); existing
/// members answer it by adding a fresh KeyPackage and overwriting the row with a
/// real Welcome.
///
/// A still-usable Welcome is never overwritten: the request is only written when
/// no Welcome exists or its `key_package_id` is no longer in this device's pool.
async fn request_welcome_reissue(
    state: &AppState,
    channel_id: &Uuid,
    self_id: &Uuid,
) -> VeilResult<bool> {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return Ok(false);
    }
    if let Some(existing) = fetch_welcome_for_user(state, channel_id, self_id).await {
        let usable = match existing.key_package_id {
            Some(kp_id) => local_key_package_ids(state, self_id)
                .await
                .contains(&kp_id.to_string()),
            // No key package hint (legacy local row): assume it may still work.
            None => true,
        };
        if usable {
            return Ok(false);
        }
    }
    let api = state.network.read().await.api_snapshot();
    api
        .upsert(
            "mls_welcomes",
            &serde_json::json!({
                "channel_id": channel_id.to_string(),
                "user_id": self_id.to_string(),
                "sender_id": self_id.to_string(),
                "epoch": 0,
                "encoding": WELCOME_REQUEST_ENCODING,
                "envelope": "",
            }),
            "channel_id,user_id",
        )
        .await?;
    mark_welcome_request_sent(state, channel_id).await;
    info!(
        "MLS_WELCOME_REISSUE_REQUESTED channel={} user={}",
        channel_id, self_id
    );
    Ok(true)
}

/// Members of this channel that explicitly asked to be re-added.
async fn fetch_welcome_requests(state: &AppState, channel_id: &Uuid) -> Vec<Uuid> {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return Vec::new();
    }
    let filter = format!(
        "channel_id=eq.{}&encoding=eq.{}&select=user_id",
        channel_id, WELCOME_REQUEST_ENCODING
    );
    let rows = {
        let api = state.network.read().await.api_snapshot();
        api.select::<serde_json::Value>("mls_welcomes", &filter, None, Some(50))
            .await
            .unwrap_or_default()
    };
    rows.iter()
        .filter_map(|row| {
            row.get("user_id")
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok())
        })
        .collect()
}

async fn welcome_request_pending(state: &AppState, channel_id: &Uuid, user_id: &Uuid) -> bool {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return false;
    }
    let filter = format!(
        "channel_id=eq.{}&user_id=eq.{}&encoding=eq.{}&select=user_id",
        channel_id, user_id, WELCOME_REQUEST_ENCODING
    );
    let rows = {
        let api = state.network.read().await.api_snapshot();
        api.select::<serde_json::Value>("mls_welcomes", &filter, None, Some(1))
            .await
            .unwrap_or_default()
    };
    !rows.is_empty()
}

/// Answer outstanding re-add requests (including the "already in the tree but
/// has no usable state" case).
async fn reissue_requested_welcomes(
    state: &AppState,
    channel_id: &Uuid,
    self_id: &Uuid,
    session: &mut MlsGroupSession,
    budget: SyncBudget,
) -> VeilResult<(usize, usize, bool)> {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return Ok((0, 0, false));
    }
    let mut added = 0usize;
    let mut commits = 0usize;
    let mut deferred = false;

    for requester in fetch_welcome_requests(state, channel_id).await {
        if requester == *self_id {
            continue;
        }
        if !budget.available(channel_id, "reissue_welcome") {
            break;
        }
        // Another member may have answered it between the listing and now.
        if !welcome_request_pending(state, channel_id, &requester).await {
            continue;
        }
        let in_tree = session_member_uuid_set(session, self_id).contains(&requester);
        let result = ensure_member_in_group(
            state,
            channel_id,
            self_id,
            &requester,
            session,
            budget,
            in_tree,
        )
        .await?;
        commits += result.commits_applied;
        if result.added {
            added += 1;
        }
        if result.deferred {
            deferred = true;
            break;
        }
    }

    Ok((added, commits, deferred))
}

// ── Remote group existence / inconsistency detection ────────────────────────

/// Does a group already exist remotely (commits or delivered Welcomes)?
///
/// Tri-state on purpose: a transient failure must never be reported as "empty",
/// because the owner uses that answer to decide whether to create an epoch-0
/// group. Reporting a false negative created a split-brain group.
async fn remote_group_exists(state: &AppState, channel_id: &Uuid) -> VeilResult<bool> {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return Ok(false);
    }
    let mut last_err: Option<VeilError> = None;
    for _ in 0..2 {
        match remote_group_exists_once(state, channel_id).await {
            Ok(exists) => return Ok(exists),
            Err(e) => {
                last_err = Some(e);
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        }
    }
    Err(last_err.unwrap_or(VeilError::Network(
        "MLS grup durumu okunamadı".into(),
    )))
}

async fn remote_group_exists_once(state: &AppState, channel_id: &Uuid) -> VeilResult<bool> {
    let commit_filter = format!("channel_id=eq.{}&select=epoch", channel_id);
    let commits = {
        let api = state.network.read().await.api_snapshot();
        api.select::<serde_json::Value>("mls_commits", &commit_filter, None, Some(1))
            .await?
    };
    if !commits.is_empty() {
        return Ok(true);
    }
    // Re-add requests are not group state: a locked-out member's own request row
    // must never make an empty channel look like it already has a group.
    let welcome_filter = format!(
        "channel_id=eq.{}&encoding=neq.{}&select=user_id",
        channel_id, WELCOME_REQUEST_ENCODING
    );
    let welcomes = {
        let api = state.network.read().await.api_snapshot();
        api.select::<serde_json::Value>("mls_welcomes", &welcome_filter, None, Some(1))
            .await?
    };
    Ok(!welcomes.is_empty())
}

/// True when the commit that should advance us by one epoch is *our own* commit
/// but the local session is still behind it — the exact state the old
/// mid-transaction cancellation produced. Such a commit can never be processed
/// by its author, so the only repair is to drop the stale session and ask to be
/// re-added at a newer epoch.
async fn detect_self_commit_gap(
    state: &AppState,
    channel_id: &Uuid,
    self_id: &Uuid,
    local_epoch: u64,
) -> bool {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return false;
    }
    let filter = format!(
        "channel_id=eq.{}&epoch=gt.{}&select=epoch,sender_id",
        channel_id, local_epoch
    );
    let rows = {
        let api = state.network.read().await.api_snapshot();
        api.select::<serde_json::Value>("mls_commits", &filter, Some("epoch.asc"), Some(1))
            .await
            .unwrap_or_default()
    };
    let Some(row) = rows.first() else {
        return false;
    };
    let epoch = row.get("epoch").and_then(|v| v.as_u64());
    let sender = row
        .get("sender_id")
        .and_then(|v| v.as_str())
        .and_then(|s| Uuid::parse_str(s).ok());
    epoch == Some(local_epoch + 1) && sender == Some(*self_id)
}

// ── Core per-channel MLS sync orchestrator ──────────────────────────────────

fn pending_status(channel_id: &Uuid) -> MlsChannelStatus {
    MlsChannelStatus {
        channel_id: channel_id.to_string(),
        ready: false,
        pending_handshake: true,
        epoch: 0,
        member_count: 0,
        added_members: 0,
        applied_commits: 0,
        consumed_welcome: false,
        status_message: Some(MLS_PENDING_HANDSHAKE_MSG.to_string()),
    }
}

async fn sync_channel_inner(
    state: &AppState,
    channel_id: &Uuid,
    budget: SyncBudget,
) -> VeilResult<MlsChannelStatus> {
    let identity = state
        .get_or_restore_identity()
        .await
        .ok_or(VeilError::Unauthenticated)?;
    let _db_key = state.get_db_key().await.ok_or(VeilError::Unauthenticated)?;

    let lock = channel_lock(*channel_id);
    let _guard = lock.lock().await;

    let Some(ctx) = resolve_channel_context(state, channel_id).await? else {
        // Channel metadata not found yet — treat as not ready without crashing.
        return Ok(pending_status(channel_id));
    };

    // 1:1 DMs use Double Ratchet; category headers are structural only.
    if is_direct_dm_type(&ctx.channel_type) || is_category_type(&ctx.channel_type) {
        return Ok(MlsChannelStatus {
            channel_id: channel_id.to_string(),
            ready: true,
            pending_handshake: false,
            epoch: 0,
            member_count: 0,
            added_members: 0,
            applied_commits: 0,
            consumed_welcome: false,
            status_message: None,
        });
    }

    if config::configured("VEILANON_SUPABASE_URL") {
        super::auth::ensure_supabase_session(state).await;
    }

    if !budget.available(channel_id, "sync_start") {
        return Err(VeilError::Network(MLS_SYNC_TIMEOUT_MSG.into()));
    }

    let mut consumed_welcome = false;
    let mut auto_initialized = false;
    let mut applied_commits = 0usize;
    let mut added_members = 0usize;

    let resolution = resolve_channel_members_ex(state, channel_id, &ctx).await;
    let all_members = resolution.members;

    // 1. Load local session, finish an interrupted publish, or consume a Welcome.
    let mut session_opt = load_session_optional(state, channel_id).await?;

    if let Some(session) = session_opt.as_mut() {
        // Finish (or roll back) a publish that a previous timeout/crash cut short,
        // BEFORE applying remote commits: applying our own unpersisted commit can
        // never succeed and used to poison the channel permanently.
        match recover_pending_publish(state, channel_id, &identity.id, session).await {
            Ok(Some(epoch)) => {
                applied_commits += 1;
                info!(
                    "MLS_PENDING_PUBLISH_FINISHED channel={} epoch={}",
                    channel_id, epoch
                );
            }
            Ok(None) => {}
            Err(e) => {
                warn!(
                    "MLS_PENDING_PUBLISH_BLOCKED channel={} err={} action=abort_sync",
                    channel_id, e
                );
                return Err(e);
            }
        }
    }

    if session_opt.is_none() {
        match try_consume_welcome_inner(state, channel_id, &identity.id, ctx.owner_id).await? {
            WelcomeConsume::Joined(joined) => {
                session_opt = Some(*joined);
                consumed_welcome = true;
                reset_handshake_attempts(state, channel_id).await;
                // A journal from an older local epoch can no longer describe this
                // device's state (we just joined a fresh group).
                clear_pending_publish(state, channel_id).await;
            }
            WelcomeConsume::NoWelcome | WelcomeConsume::Unusable => {}
        }
    }

    if session_opt.is_none() {
        // Strict lexicographically smallest UUID across all Group DM members is
        // the single deterministic epoch-0 creator (never fall back to unsorted first()).
        let lowest_group_member = if ctx.space_id.is_none() {
            all_members.iter().min().copied()
        } else {
            None
        };
        let is_owner = ctx.owner_id == Some(identity.id)
            || (ctx.space_id.is_none() && lowest_group_member == Some(identity.id));
        if is_owner {
            // Split-brain guard: only ever create the epoch-0 group when the server
            // positively confirms there is no group yet AND the membership response
            // is trustworthy (a transient empty response must not create a new group).
            let can_bootstrap = resolution.remote_rows.unwrap_or(0) >= 1
                && (ctx.owner_id == Some(identity.id)
                    || (all_members.len() <= 1 && all_members.first() == Some(&identity.id))
                    || (ctx.space_id.is_none() && lowest_group_member == Some(identity.id)));
            match remote_group_exists(state, channel_id).await {
                Ok(false) if can_bootstrap => {
                    let new_session = MlsGroupSession::create_with_group_id(
                        MLS_CIPHERSUITE,
                        &identity.id.to_string(),
                        channel_id.as_bytes(),
                    )?;
                    save_session(state, channel_id, &new_session).await?;
                    session_opt = Some(new_session);
                    auto_initialized = true;
                    info!("Auto-initialized OpenMLS session for channel {}", channel_id);
                }
                Ok(false) => {
                    warn!(
                        "MLS_INIT_SKIPPED channel={} reason=membership_not_confirmed members={} remote_rows={:?} action=wait_for_handshake",
                        channel_id,
                        all_members.len(),
                        resolution.remote_rows
                    );
                }
                Ok(true) => {
                    debug!(
                        "MLS_INIT_SKIPPED channel={} reason=remote_group_exists action=wait_for_welcome",
                        channel_id
                    );
                }
                Err(e) => {
                    warn!(
                        "MLS_INIT_ABORTED channel={} reason=remote_state_unknown err={} action=no_split_brain",
                        channel_id, e
                    );
                }
            }
        }
    }

    let Some(mut session) = session_opt else {
        // Still waiting for a Welcome from the owner or an existing online member.
        // Ensure our KeyPackages are published so they can welcome us immediately.
        let _ = ensure_key_packages_published(state).await;
        // No local session means an interrupted publish journal describes a group
        // this device no longer holds; keeping it would only confuse recovery.
        clear_pending_publish(state, channel_id).await;
        // A member whose device state is gone (DB wipe / new device) is already in
        // the ratchet tree, so no member would ever produce another Welcome for
        // them. Ask explicitly (only after repeated failures + a cooldown, so a
        // transient error cannot overwrite a Welcome that is still valid).
        let (attempts, request_due) = record_handshake_attempt(state, channel_id).await;
        if request_due {
            match request_welcome_reissue(state, channel_id, &identity.id).await {
                Ok(true) => info!(
                    "MLS_HANDSHAKE_WAITING channel={} attempts={} action=reissue_requested",
                    channel_id, attempts
                ),
                Ok(false) => {}
                Err(e) => warn!(
                    "MLS_WELCOME_REISSUE_REQUEST_FAILED channel={} err={}",
                    channel_id, e
                ),
            }
        }
        let _ = state.app.emit(
            "mls:handshake-pending",
            serde_json::json!({
                "channelId": channel_id.to_string(),
                "message": MLS_PENDING_HANDSHAKE_MSG,
            }),
        );
        return Ok(pending_status(channel_id));
    };

    // 2. Apply any pending remote Commits to advance to the latest epoch.
    let apply = apply_pending_commits_inner(state, channel_id, &mut session, budget).await?;
    applied_commits += apply.applied;

    // 2b. Explicit recovery for the state the old cancellation bug produced: the
    // next remote commit is OUR OWN, but we never persisted the local epoch. It
    // can never be processed by its author, so drop the stale session and get
    // re-added at a newer epoch instead of looping on 409 forever. Only probed
    // after a failed apply, so the happy path costs no extra request.
    if apply.blocked
        && detect_self_commit_gap(state, channel_id, &identity.id, session.epoch()).await
    {
        warn!(
            "MLS_SELF_COMMIT_GAP_REPAIR channel={} local_epoch={} action=drop_stale_session_and_request_readd",
            channel_id,
            session.epoch()
        );
        delete_local_session(state, channel_id).await;
        clear_pending_publish(state, channel_id).await;
        let _ = record_handshake_attempt(state, channel_id).await;
        let _ = ensure_key_packages_published(state).await;
        match request_welcome_reissue(state, channel_id, &identity.id).await {
            Ok(true) => info!(
                "MLS_SELF_COMMIT_GAP_REPAIR channel={} action=reissue_requested",
                channel_id
            ),
            Ok(false) => {}
            Err(e) => warn!(
                "MLS_SELF_COMMIT_GAP_REPAIR channel={} reissue_request_failed={}",
                channel_id, e
            ),
        }
        return Ok(pending_status(channel_id));
    }

    // 3. Answer explicit re-add requests (wiped DB / changed KeyPackage).
    let (reissued, reissue_commits, reissue_deferred) =
        reissue_requested_welcomes(state, channel_id, &identity.id, &mut session, budget).await?;
    added_members += reissued;
    applied_commits += reissue_commits;

    // 4. Add any space/channel members not yet present in the MLS ratchet tree.
    // Skipped when a publish is still journalled: another commit on top of an
    // unpublished epoch would be un-appliable for every other member.
    if !reissue_deferred {
        let (added, more_commits) = add_missing_members_inner(
            state,
            channel_id,
            &identity.id,
            &all_members,
            &mut session,
            budget,
        )
        .await?;
        added_members += added;
        applied_commits += more_commits;
    }

    let final_epoch = session.epoch();
    let member_count = session_member_uuid_set(&session, &identity.id).len();

    if consumed_welcome || auto_initialized || applied_commits > 0 || added_members > 0 {
        let _ = state.app.emit(
            "mls:session-updated",
            serde_json::json!({
                "channelId": channel_id.to_string(),
                "epoch": final_epoch,
                "ready": true,
                "memberCount": member_count,
                "consumedWelcome": consumed_welcome,
                "appliedCommits": applied_commits,
                "addedMembers": added_members,
            }),
        );
    }

    // Replenish KeyPackages if one was just consumed.
    if consumed_welcome {
        let _ = ensure_key_packages_published(state).await;
    }

    Ok(MlsChannelStatus {
        channel_id: channel_id.to_string(),
        ready: true,
        pending_handshake: false,
        epoch: final_epoch,
        member_count,
        added_members,
        applied_commits,
        consumed_welcome,
        status_message: None,
    })
}

pub(crate) async fn sync_space_inner(
    state: &AppState,
    space_id: &Uuid,
) -> VeilResult<Vec<MlsChannelStatus>> {
    let _ = ensure_key_packages_published(state).await;

    let channel_ids: Vec<Uuid> = {
        let db = state.db.read().await;
        db.get_channels_for_space(space_id)?
            .into_iter()
            .filter(|c| !is_category_type(&c.channel_type.to_lowercase()))
            .map(|c| c.id)
            .collect()
    };

    let mut statuses = Vec::with_capacity(channel_ids.len());
    for cid in channel_ids {
        match sync_channel_with_timeout(state, &cid).await {
            Ok(st) => statuses.push(st),
            Err(e) => {
                debug!("MLS sync skipped for channel {}: {}", cid, e);
            }
        }
    }
    Ok(statuses)
}

pub(crate) async fn sync_all_inner(state: &AppState) -> VeilResult<Vec<MlsChannelStatus>> {
    let identity = match state.get_or_restore_identity().await {
        Some(id) => id,
        None => return Ok(Vec::new()),
    };
    if state.get_db_key().await.is_none() {
        return Ok(Vec::new());
    }

    let _ = ensure_key_packages_published(state).await;

    // Collect all local non-category, non-1:1-DM channels across spaces and group DMs,
    // plus any channels that currently have an incoming Welcome waiting in Supabase.
    let mut channel_ids: HashSet<Uuid> = HashSet::new();
    {
        let db = state.db.read().await;
        if let Ok(spaces) = db.list_spaces() {
            for sp in spaces {
                if let Ok(channels) = db.get_channels_for_space(&sp.id) {
                    for ch in channels {
                        let ct = ch.channel_type.to_lowercase();
                        if !is_category_type(&ct) && !is_direct_dm_type(&ct) {
                            channel_ids.insert(ch.id);
                        }
                    }
                }
            }
        }
        if let Ok(dms) = db.list_dm_channels() {
            for ch in dms {
                let ct = ch.channel_type.to_lowercase();
                if !is_direct_dm_type(&ct) && !is_category_type(&ct) {
                    channel_ids.insert(ch.id);
                }
            }
        }
    }

    if config::configured("VEILANON_SUPABASE_URL") {
        super::auth::ensure_supabase_session(state).await;
        let filter = format!("user_id=eq.{}&select=channel_id", identity.id);
        let welcome_rows = {
            let api = state.network.read().await.api_snapshot();
            api.select::<serde_json::Value>("mls_welcomes", &filter, None, Some(100))
                .await
                .unwrap_or_default()
        };
        for row in welcome_rows {
            if let Some(cid) = row
                .get("channel_id")
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok())
            {
                channel_ids.insert(cid);
            }
        }
    }

    let mut statuses = Vec::with_capacity(channel_ids.len());
    for cid in channel_ids {
        match sync_channel_with_timeout(state, &cid).await {
            Ok(st) => statuses.push(st),
            Err(e) => {
                debug!("MLS sync_all skipped channel {}: {}", cid, e);
            }
        }
    }
    Ok(statuses)
}

// ── Message encrypt / decrypt helpers (used by commands/messages.rs) ────────

/// Permanent failure log for "this channel has no usable MLS group yet".
/// Names everything an operator needs: whether the group exists locally, its
/// epoch, who is missing from it, and which missing members have no published
/// KeyPackage to add them with.
async fn log_channel_not_ready(state: &AppState, channel_id: &Uuid) {
    let session = load_session_optional(state, channel_id).await.ok().flatten();
    let (has_group, epoch, group_members) = match &session {
        Some(session) => (true, session.epoch(), session.member_identities()),
        None => (false, 0u64, Vec::new()),
    };

    let all_members = match resolve_channel_context(state, channel_id).await {
        Ok(Some(ctx)) => resolve_channel_members(state, channel_id, &ctx).await,
        _ => Vec::new(),
    };
    let missing: Vec<Uuid> = all_members
        .iter()
        .copied()
        .filter(|member| !group_members.iter().any(|m| m == &member.to_string()))
        .collect();

    let mut without_key_package: Vec<Uuid> = Vec::new();
    if config::configured("VEILANON_SUPABASE_URL") {
        for member in &missing {
            let filter = format!(
                "user_id=eq.{}&consumed=eq.false&select=id",
                member
            );
            let rows = {
                let api = state.network.read().await.api_snapshot();
                api.select::<serde_json::Value>("mls_key_packages", &filter, None, Some(1))
                    .await
                    .unwrap_or_default()
            };
            if rows.is_empty() {
                without_key_package.push(*member);
            }
        }
    }

    warn!(
        "MLS_CHANNEL_NOT_READY channel={} has_local_group={} epoch={} group_members={} channel_members={} missing_members={:?} peers_without_key_package={:?} action=waiting_for_handshake",
        channel_id,
        has_group,
        epoch,
        group_members.len(),
        all_members.len(),
        missing,
        without_key_package,
    );
}

/// Encrypt a channel message using OpenMLS, auto-syncing epoch/welcome first and
/// caching the encrypted plaintext locally with `db_key` so reloads and own-message reads work.
pub(crate) async fn encrypt_channel_message(
    state: &AppState,
    channel_id: &Uuid,
    message_id: &Uuid,
    plaintext: &str,
) -> VeilResult<Vec<u8>> {
    let db_key = state.get_db_key().await.ok_or(VeilError::Unauthenticated)?;

    // Ensure session is initialized / welcomes & commits applied before encrypting.
    // Bounded: a stalled MLS network chain must never hang the send for minutes.
    let status = match sync_channel_with_timeout(state, channel_id).await {
        Ok(status) => status,
        Err(e) => {
            error!(
                "MLS_ENCRYPT_FAILED channel={} message={} stage=sync error={}",
                channel_id, message_id, e
            );
            return Err(e);
        }
    };
    if !status.ready {
        log_channel_not_ready(state, channel_id).await;
        return Err(VeilError::InvalidInput(MLS_PENDING_HANDSHAKE_MSG.into()));
    }

    let lock = channel_lock(*channel_id);
    let _guard = lock.lock().await;

    let mut session = load_session(state, channel_id).await?;
    let ct = session.encrypt_message(plaintext.as_bytes())?;
    save_session(state, channel_id, &session).await?;

    {
        let ct_b64 = B64.encode(&ct);
        let db = state.db.read().await;
        cache_decrypted_mls_message(&db, &db_key, message_id, &ct_b64, plaintext);
    }

    Ok(ct)
}

/// Unix timestamp (2026-12-22T00:00:00Z) after which `is_e2ee = true` channels
/// strictly refuse non-MLS fallback decryption (`derive_channel_message_key`)
/// to block silent server/MITM downgrade attacks. Genuine historical pre-cutover
/// rows remain readable for backward compatibility.
const MLS_STRICT_E2EE_CUTOFF_UNIX: i64 = 1_797_897_600;

/// Revoke a kicked or banned user from every local channel MLS group in
/// `space_id` (both `is_e2ee` channels and any voice/non-category channel that
/// has a local MLS session), publishing the Remove Commit with 401 refresh and
/// 409 conflict retry so the epoch advances and the removed user loses both
/// future message keys and voice `export_secret` keys.
pub(crate) async fn revoke_member_from_space_channels(
    state: &AppState,
    space_id: &Uuid,
    target_user_id: &Uuid,
) {
    let Some(self_id) = state.get_or_restore_identity().await.map(|id| id.id) else {
        return;
    };
    if *target_user_id == self_id {
        return;
    }

    if config::configured("VEILANON_SUPABASE_URL") {
        super::auth::ensure_supabase_session(state).await;
    }

    let channel_ids: Vec<Uuid> = {
        let db = state.db.read().await;
        let _ = ensure_local_mls_tables(&db);
        db.get_channels_for_space(space_id)
            .unwrap_or_default()
            .into_iter()
            .filter(|ch| {
                if ch.channel_type == "category" {
                    return false;
                }
                if ch.is_e2ee {
                    return true;
                }
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM mls_sessions WHERE channel_id = ?1)",
                    rusqlite::params![ch.id.to_string()],
                    |r| r.get::<_, i64>(0),
                )
                .map(|n| n > 0)
                .unwrap_or(false)
            })
            .map(|ch| ch.id)
            .collect()
    };

    for channel_id in channel_ids {
        let lock = channel_lock(channel_id);
        let _guard = lock.lock().await;

        let Ok(mut session) = load_session(state, &channel_id).await else {
            continue;
        };

        let mut revoked_epoch: Option<u64> = None;

        for attempt in 0..MAX_CONCURRENT_ADD_RETRIES {
            let budget = SyncBudget::start();
            let _ = recover_pending_publish(state, &channel_id, &self_id, &mut session).await;
            let _ = apply_pending_commits_inner(state, &channel_id, &mut session, budget).await;

            let Ok(pre_commit_snapshot) = session_snapshot(&session) else {
                break;
            };
            let removed = match session.remove_member_by_identity(&target_user_id.to_string()) {
                Ok(Some(res)) => res,
                Ok(None) => break,
                Err(e) => {
                    warn!(
                        "MLS_REVOKE_FAILED channel={} target={} attempt={} err={}",
                        channel_id,
                        target_user_id,
                        attempt + 1,
                        e
                    );
                    break;
                }
            };

            let (commit_bytes, new_epoch) = removed;
            let commit_b64 = B64.encode(&commit_bytes);
            if let Err(e) = save_session(state, &channel_id, &session).await {
                warn!(
                    "MLS_REVOKE_SAVE_FAILED channel={} target={} epoch={} err={}",
                    channel_id, target_user_id, new_epoch, e
                );
                break;
            }

            if config::configured("VEILANON_SUPABASE_URL") {
                let mut publish_res =
                    insert_mls_commit(state, &channel_id, &self_id, new_epoch, &commit_b64).await;
                if let Err(ref e) = publish_res {
                    if matches!(e, VeilError::ServerError { code: 401 } | VeilError::Unauthenticated)
                        && super::auth::force_refresh_supabase_session(state).await
                    {
                        publish_res = insert_mls_commit(
                            state,
                            &channel_id,
                            &self_id,
                            new_epoch,
                            &commit_b64,
                        )
                        .await;
                    }
                }
                match publish_res {
                    Ok(()) => {
                        // Drop any stale Welcome for the evicted user so they cannot rejoin via old row.
                        let welcome_filter = format!(
                            "channel_id=eq.{}&user_id=eq.{}",
                            channel_id, target_user_id
                        );
                        let del_res = {
                            let api = state.network.read().await.api_snapshot();
                            api.delete("mls_welcomes", &welcome_filter).await
                        };
                        if let Err(ref e) = del_res {
                            if matches!(
                                e,
                                VeilError::ServerError { code: 401 } | VeilError::Unauthenticated
                            ) && super::auth::force_refresh_supabase_session(state).await
                            {
                                let api = state.network.read().await.api_snapshot();
                                let _ = api.delete("mls_welcomes", &welcome_filter).await;
                            }
                        }
                        revoked_epoch = Some(new_epoch);
                        break;
                    }
                    Err(e)
                        if matches!(
                            e,
                            VeilError::ServerError { code: 409 } | VeilError::DuplicateConflict
                        ) =>
                    {
                        warn!(
                            "MLS_REVOKE_COMMIT_CONFLICT channel={} target={} epoch={} attempt={} action=rollback_retry",
                            channel_id,
                            target_user_id,
                            new_epoch,
                            attempt + 1
                        );
                        if let Ok(rolled) = session_from_snapshot(&pre_commit_snapshot) {
                            let _ = save_session(state, &channel_id, &rolled).await;
                            session = rolled;
                        } else {
                            break;
                        }
                        continue;
                    }
                    Err(e) => {
                        warn!(
                            "MLS_REVOKE_COMMIT_FAILED channel={} target={} epoch={} err={} action=rollback",
                            channel_id, target_user_id, new_epoch, e
                        );
                        if let Ok(rolled) = session_from_snapshot(&pre_commit_snapshot) {
                            let _ = save_session(state, &channel_id, &rolled).await;
                        }
                        break;
                    }
                }
            } else {
                revoked_epoch = Some(new_epoch);
                break;
            }
        }

        if let Some(new_epoch) = revoked_epoch {
            let _ = state.app.emit(
                "mls:session-updated",
                serde_json::json!({
                    "channelId": channel_id.to_string(),
                    "epoch": new_epoch,
                    "ready": true,
                }),
            );
            info!(
                "MLS_MEMBER_REVOKED channel={} target={} epoch={}",
                channel_id, target_user_id, new_epoch
            );
        }
    }
}

fn decrypt_uncached_with_session(
    db: &Database,
    db_key: &[u8; 32],
    session: &mut MlsGroupSession,
    uncached: &mut Vec<&Message>,
    results: &mut HashMap<Uuid, String>,
) -> bool {
    let mut session_dirty = false;
    let mut remaining: Vec<&Message> = Vec::new();
    for msg in uncached.drain(..) {
        if msg.crypto_meta.as_deref() == Some("mls") || msg.iv.is_empty() {
            if let Ok(ct) = B64.decode(&msg.ciphertext) {
                if let Ok(plain_bytes) = session.decrypt_message(&ct) {
                    session_dirty = true;
                    if let Ok(plain_str) = String::from_utf8(plain_bytes) {
                        cache_decrypted_mls_message(db, db_key, &msg.id, &msg.ciphertext, &plain_str);
                        results.insert(msg.id, plain_str);
                        continue;
                    }
                }
            }
        } else if msg.created_at.timestamp() < MLS_STRICT_E2EE_CUTOFF_UNIX {
            // Bounded backward compatibility strictly for genuine historical pre-cutover
            // messages created before MLS enforcement.
            if let (Ok(ct), Ok(nonce)) = (B64.decode(&msg.ciphertext), B64.decode(&msg.iv)) {
                if let Ok(chan_key) = crate::crypto::derive_channel_message_key(&msg.channel_id, &msg.id) {
                    if let Ok(plain) = crate::crypto::decrypt_aes_gcm(&chan_key, &ct, &nonce) {
                        if let Ok(plain_str) = String::from_utf8(plain) {
                            cache_decrypted_mls_message(db, db_key, &msg.id, &msg.ciphertext, &plain_str);
                            results.insert(msg.id, plain_str);
                            continue;
                        }
                    }
                }
            }
        } else {
            // Fail closed on E2EE channels: never fall back to deterministic public-UUID
            // encryption when `crypto_meta != Some("mls")`.
            warn!(
                "MLS_DOWNGRADE_REJECTED channel={} message={} crypto_meta={:?}",
                msg.channel_id, msg.id, msg.crypto_meta
            );
        }
        remaining.push(msg);
    }
    *uncached = remaining;
    session_dirty
}

/// Decrypt a batch of channel messages using OpenMLS (with local `db_key`-encrypted
/// cache for own messages and previously decrypted messages, plus epoch-ordered
/// commit replay so offline recipients never miss messages from past epochs).
pub(crate) async fn decrypt_channel_messages(
    state: &AppState,
    channel_id: &Uuid,
    messages: &[Message],
) -> VeilResult<HashMap<Uuid, String>> {
    let db_key = state.get_db_key().await.ok_or(VeilError::Unauthenticated)?;
    let mut results: HashMap<Uuid, String> = HashMap::with_capacity(messages.len());

    // 1. Resolve already-cached messages first (fast path, never touches MLS secret tree).
    let mut uncached: Vec<&Message> = Vec::new();
    {
        let db = state.db.read().await;
        for msg in messages {
            if let Some(cached) = load_cached_mls_message(&db, &db_key, &msg.id, &msg.ciphertext) {
                results.insert(msg.id, cached);
            } else {
                uncached.push(msg);
            }
        }
    }

    if uncached.is_empty() {
        // Fast path: every message in this batch is already decrypted in local cache.
        // Never block channel opens on a network MLS sync; kick off a best-effort
        // background handshake only if this channel has no local MLS session yet.
        let has_local_session = {
            let db = state.db.read().await;
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM mls_sessions WHERE channel_id = ?1)",
                rusqlite::params![channel_id.to_string()],
                |row| row.get::<_, i64>(0),
            )
            .unwrap_or(0)
                > 0
        };
        if !has_local_session {
            let bg_app = state.app.clone();
            let bg_cid = *channel_id;
            tauri::async_runtime::spawn(async move {
                if let Some(bg_state) = bg_app.try_state::<AppState>() {
                    let _ = sync_channel_with_timeout(&bg_state, &bg_cid).await;
                }
            });
        }
        return Ok(results);
    }

    // 2. Decrypt any messages belonging to the CURRENT or recent epochs BEFORE
    // fast-forwarding through newer commits, and replay pending commits one
    // epoch at a time so long offline gaps can decrypt every intermediate epoch.
    let mut need_epoch_pull_from: Option<u64> = None;
    {
        let lock = channel_lock(*channel_id);
        let _guard = lock.lock().await;
        if let Some(mut session) = load_session_optional(state, channel_id).await? {
            let dirty = {
                let db = state.db.read().await;
                decrypt_uncached_with_session(&db, &db_key, &mut session, &mut uncached, &mut results)
            };
            if dirty {
                save_session(state, channel_id, &session).await?;
            }
            if !uncached.is_empty() && config::configured("VEILANON_SUPABASE_URL") {
                let cur = session.epoch();
                let has_newer = uncached.iter().any(|m| {
                    (m.crypto_meta.as_deref() == Some("mls") || m.iv.is_empty())
                        && B64
                            .decode(&m.ciphertext)
                            .ok()
                            .and_then(|ct| MlsGroupSession::message_epoch(&ct))
                            .is_some_and(|e| e > cur)
                });
                if has_newer {
                    need_epoch_pull_from = Some(cur);
                }
            }
        }
    }

    if let Some(start_epoch) = need_epoch_pull_from {
        let filter = format!(
            "channel_id=eq.{}&epoch=gt.{}&select=epoch,sender_id,commit_data",
            channel_id, start_epoch
        );
        let rows = {
            let api = state.network.read().await.api_snapshot();
            api.select::<serde_json::Value>("mls_commits", &filter, Some("epoch.asc"), Some(200))
                .await
                .unwrap_or_default()
        };
        if !rows.is_empty() {
            let lock = channel_lock(*channel_id);
            let _guard = lock.lock().await;
            if let Some(mut session) = load_session_optional(state, channel_id).await? {
                let mut dirty = false;
                for row in rows {
                    if uncached.is_empty() {
                        break;
                    }
                    let Some(target_epoch) = row.get("epoch").and_then(|v| v.as_u64()) else {
                        continue;
                    };
                    if target_epoch <= session.epoch() {
                        continue;
                    }
                    let Some(commit_b64) = row.get("commit_data").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let Ok(commit_bytes) = B64.decode(commit_b64) else {
                        continue;
                    };
                    match session.process_commit(&commit_bytes) {
                        Ok(_) => {
                            dirty = true;
                            let db = state.db.read().await;
                            decrypt_uncached_with_session(
                                &db,
                                &db_key,
                                &mut session,
                                &mut uncached,
                                &mut results,
                            );
                        }
                        Err(e) => {
                            warn!(
                                "Epoch-ordered MLS Commit (target epoch {}) failed for channel {}: {}",
                                target_epoch, channel_id, e
                            );
                            break;
                        }
                    }
                }
                if dirty {
                    save_session(state, channel_id, &session).await?;
                }
            }
        }
    }

    if uncached.is_empty() {
        return Ok(results);
    }

    // 3. Sync Welcome/Commits for remaining messages (e.g. brand-new member joining).
    let status = match sync_channel_with_timeout(state, channel_id).await {
        Ok(status) => status,
        Err(e) => {
            warn!(
                "MLS read sync did not finish for channel {}: {} (showing cached/locked)",
                channel_id, e
            );
            return Ok(results);
        }
    };
    if !status.ready {
        return Ok(results);
    }

    let lock = channel_lock(*channel_id);
    let _guard = lock.lock().await;

    let Some(mut session) = load_session_optional(state, channel_id).await? else {
        return Ok(results);
    };

    let session_dirty = {
        let db = state.db.read().await;
        decrypt_uncached_with_session(&db, &db_key, &mut session, &mut uncached, &mut results)
    };

    if session_dirty {
        save_session(state, channel_id, &session).await?;
    }

    Ok(results)
}

/// Derive deterministic 1:1 DM media E2EE call key via X25519 + HKDF so DM calls stay E2EE too.
async fn derive_dm_call_key(state: &AppState, channel_id: &Uuid, self_id: &Uuid) -> Option<String> {
    let mut members = {
        let db = state.db.read().await;
        db.list_channel_members(channel_id).unwrap_or_default()
    };
    let mut peer_id = members.iter().copied().find(|m| m != self_id);
    if peer_id.is_none() && config::configured("VEILANON_SUPABASE_URL") {
        super::auth::ensure_supabase_session(state).await;
        let filter = format!("channel_id=eq.{}&select=user_id", channel_id);
        let remote_rows = {
            let api = state.network.read().await.api_snapshot();
            api.select::<serde_json::Value>("channel_members", &filter, None, Some(10))
                .await
                .unwrap_or_default()
        };
        let mut hydrated = Vec::new();
        for row in remote_rows {
            if let Some(uid) = row
                .get("user_id")
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok())
            {
                hydrated.push(uid);
            }
        }
        if !hydrated.is_empty() {
            let db = state.db.read().await;
            for uid in &hydrated {
                let _ = db.add_channel_member(channel_id, uid);
            }
            members = hydrated;
            peer_id = members.into_iter().find(|m| m != self_id);
        }
    }
    let peer_id = peer_id?;
    let peer_dh = resolve_peer_dh_public(state, &peer_id).await?;
    let device = state.device_identity.read().await.clone()?;
    let shared = device.dh_agree(&peer_dh).ok()?;

    use ring::hkdf;
    let mut salt = Vec::with_capacity(32);
    salt.extend_from_slice(b"veilanon-dm-media-v1");
    salt.extend_from_slice(channel_id.as_bytes());
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &salt).extract(&shared);
    let mut okm = [0u8; 32];
    prk.expand(&[b"veilanon-media-e2ee"], hkdf::HKDF_SHA256)
        .ok()?
        .fill(&mut okm)
        .ok()?;
    Some(B64.encode(okm))
}

// ── Tauri IPC Commands ──────────────────────────────────────────────────────

/// Kanal sahibi/oluşturan tarafından çağrılır (iç Rust çağrısı): grup oturumunu başlatır.
pub(crate) async fn mls_init_channel(channel_id: String, state: State<'_, AppState>) -> Result<(), VeilError> {
    let identity = state
        .get_or_restore_identity()
        .await
        .ok_or(VeilError::Unauthenticated)?;
    let channel_id = parse_channel_id(&channel_id)?;

    let lock = channel_lock(channel_id);
    let _guard = lock.lock().await;

    if load_session_optional(&state, &channel_id).await?.is_some() {
        return Ok(());
    }

    // Never start a second epoch-0 group for a channel that already has remote
    // group state (split-brain guard); wait for the Welcome instead.
    if let Ok(true) = remote_group_exists(&state, &channel_id).await {
        warn!(
            "MLS_INIT_SKIPPED channel={} reason=remote_group_exists action=wait_for_welcome",
            channel_id
        );
        return Err(VeilError::InvalidInput(MLS_PENDING_HANDSHAKE_MSG.into()));
    }

    let session = MlsGroupSession::create_with_group_id(
        MLS_CIPHERSUITE,
        &identity.id.to_string(),
        channel_id.as_bytes(),
    )?;
    save_session(&state, &channel_id, &session).await?;
    clear_pending_publish(&state, &channel_id).await;
    info!("MLS session initialized for channel {}", channel_id);
    Ok(())
}

/// Üye: kendi KeyPackage'ini üretir — (key_package_b64, signer_priv_b64, storage).
#[tauri::command]
pub async fn mls_create_key_package(
    _channel_id: String,
    state: State<'_, AppState>,
) -> Result<serde_json::Value, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let (kp, signer, storage) =
        MlsGroupSession::create_key_package(MLS_CIPHERSUITE, &identity.id.to_string())?;
    let kp_b64 = B64.encode(&kp);
    let signer_b64 = B64.encode(&signer);

    // Security (P0-5): private signing key and HPKE init/leaf storage stay
    // exclusively inside Rust's encrypted local KeyPackage store — never
    // returned across IPC to the WebView.
    let kp_id = Uuid::new_v4();
    store_local_key_package(&state, &kp_id, &identity.id, &kp_b64, &signer_b64, storage).await?;

    Ok(serde_json::json!({
        "id": kp_id.to_string(),
        "keyPackage": kp_b64,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MlsAddMemberInput {
    pub channel_id: String,
    pub user_id: String,
    pub key_package: String,
}

/// Sahip veya mevcut üye: üyenin KeyPackage'ini gruba ekler; Commit ve Welcome'ı yayınlar.
#[tauri::command]
pub async fn mls_add_member(input: MlsAddMemberInput, state: State<'_, AppState>) -> Result<(), VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let channel_id = parse_channel_id(&input.channel_id)?;
    let member_id = parse_user_id(&input.user_id)?;
    if member_id == identity.id {
        return Err(VeilError::InvalidInput("Kendin eklenemezsin".into()));
    }

    let kp_bytes = B64
        .decode(&input.key_package)
        .map_err(|_| VeilError::InvalidInput("Invalid key package encoding".into()))?;

    let lock = channel_lock(channel_id);
    let _guard = lock.lock().await;

    let budget = SyncBudget::start();
    let mut session = load_session(&state, &channel_id).await?;

    // Finish any interrupted publish first: committing on a stale epoch would
    // lose the 409 race forever.
    recover_pending_publish(&state, &channel_id, &identity.id, &mut session).await?;
    let _ = apply_pending_commits_inner(&state, &channel_id, &mut session, budget).await;

    for attempt in 0..MAX_CONCURRENT_ADD_RETRIES {
        if session_member_uuid_set(&session, &identity.id).contains(&member_id) {
            info!(
                "MLS_ADD_MEMBER_SKIPPED channel={} member={} reason=already_in_tree",
                channel_id, member_id
            );
            return Ok(());
        }
        match publish_add(
            &state,
            &channel_id,
            &identity.id,
            &mut session,
            &member_id,
            &kp_bytes,
            None,
        )
        .await?
        {
            PublishOutcome::Published { epoch } => {
                let _ = state.app.emit(
                    "mls:session-updated",
                    serde_json::json!({
                        "channelId": channel_id.to_string(),
                        "epoch": epoch,
                        "ready": true,
                    }),
                );
                info!(
                    "MLS member {} added to channel {} (epoch {})",
                    member_id, channel_id, epoch
                );
                return Ok(());
            }
            PublishOutcome::Lost { epoch } => {
                // Another member's commit won the epoch; merge it and retry.
                info!(
                    "MLS_ADD_MEMBER_CONFLICT channel={} epoch={} attempt={}",
                    channel_id,
                    epoch,
                    attempt + 1
                );
                let _ = apply_pending_commits_inner(&state, &channel_id, &mut session, budget).await;
            }
            PublishOutcome::Deferred { epoch, reason } => {
                // The commit may still be written by the journal retry; the local
                // session is already at `epoch`, so report success without lying
                // about a hard failure.
                warn!(
                    "MLS_ADD_MEMBER_DEFERRED channel={} member={} epoch={} reason={} action=journal_retry",
                    channel_id, member_id, epoch, reason
                );
                let _ = state.app.emit(
                    "mls:session-updated",
                    serde_json::json!({
                        "channelId": channel_id.to_string(),
                        "epoch": epoch,
                        "ready": true,
                    }),
                );
                return Ok(());
            }
        }
    }

    Err(VeilError::Network(
        "MLS üye ekleme çakışması çözülemedi — lütfen tekrar deneyin".into(),
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)] // key_package part of the IPC contract; consumed by the owner
pub struct MlsJoinInput {
    pub channel_id: String,
    #[serde(default)]
    pub key_package: String,
    #[serde(default)]
    pub signer_private: String,
    pub storage: Option<Vec<(String, String)>>,
}

/// Üye: Welcome'ı (yerel veya uzak) alır, çözer, oturuma katılır ve bekleyen Commit'leri uygular.
/// Security (P0-5): always consumes Welcomes via Rust's encrypted local KeyPackage
/// store; raw `signer_private` / `storage` payloads from the WebView are ignored.
#[tauri::command]
pub async fn mls_consume_welcome(input: MlsJoinInput, state: State<'_, AppState>) -> Result<(), VeilError> {
    let identity = state.get_or_restore_identity().await;
    let _identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let channel_id = parse_channel_id(&input.channel_id)?;

    let status = sync_channel_with_timeout(&state, &channel_id).await?;
    if status.ready {
        return Ok(());
    }
    Err(VeilError::InvalidInput(MLS_PENDING_HANDSHAKE_MSG.into()))
}

/// Derives the 32-byte LiveKit media E2EE key and returns `(base64_key, mls_epoch)`
/// (`0` for 1:1 DM calls). Synchronizes Welcome/Commits once before exporting.
pub(crate) async fn mls_call_key_with_epoch(
    channel_id: &str,
    state: &AppState,
) -> Result<Option<(String, u64)>, VeilError> {
    let identity = state
        .get_or_restore_identity()
        .await
        .ok_or(VeilError::Unauthenticated)?;
    let channel_uuid = parse_channel_id(channel_id)?;

    // 1:1 DM calls derive a deterministic X25519+HKDF media key instead of group MLS.
    if let Some(ctx) = resolve_channel_context(state, &channel_uuid).await? {
        if is_direct_dm_type(&ctx.channel_type) {
            return Ok(derive_dm_call_key(state, &channel_uuid, &identity.id)
                .await
                .map(|key| (key, 0)));
        }
    }

    // Auto-sync Welcome / Commits / Member additions BEFORE exporting the voice E2EE key!
    let status = sync_channel_with_timeout(state, &channel_uuid).await?;
    if !status.ready {
        return Err(VeilError::InvalidInput(MLS_PENDING_HANDSHAKE_MSG.into()));
    }

    let lock = channel_lock(channel_uuid);
    let _guard = lock.lock().await;
    let session = load_session(state, &channel_uuid).await?;
    let epoch = session.epoch();
    let secret = session.export_secret("veilanon-media-e2ee")?;
    Ok(Some((B64.encode(&secret), epoch)))
}

/// Sesli kanal E2EE anahtarı: önce MLS oturumunu otomatik senkronize eder (Welcome + Commit),
/// ardından MLS export secret'inden 32 baytlık oda anahtarını türetir.
#[tauri::command]
pub async fn mls_call_key(
    channel_id: String,
    state: State<'_, AppState>,
) -> Result<Option<String>, VeilError> {
    Ok(mls_call_key_with_epoch(&channel_id, state.inner())
        .await?
        .map(|(key, _)| key))
}

/// Otomatik KeyPackage havuzunu kontrol eder ve eksikleri Supabase'e yayınlar.
#[tauri::command]
pub async fn mls_publish_key_packages(state: State<'_, AppState>) -> Result<usize, VeilError> {
    ensure_key_packages_published(&state).await
}

/// Tek bir kanal için tam MLS senkronizasyonu (Welcome tüket, sahipse başlat, Commit uygula, eksik üyeleri ekle).
#[tauri::command]
pub async fn mls_sync_channel(
    channel_id: String,
    state: State<'_, AppState>,
) -> Result<MlsChannelStatus, VeilError> {
    let channel_uuid = parse_channel_id(&channel_id)?;
    sync_channel_with_timeout(&state, &channel_uuid).await
}

/// Bir topluluktaki tüm metin ve ses kanalları için tam MLS senkronizasyonu.
#[tauri::command]
pub async fn mls_sync_space(
    space_id: String,
    state: State<'_, AppState>,
) -> Result<Vec<MlsChannelStatus>, VeilError> {
    let space_uuid = parse_space_id(&space_id)?;
    sync_space_inner(&state, &space_uuid).await
}

/// Giriş/oturum geri yükleme ve yeniden bağlanmada tüm topluluklar ve bekleyen Welcome'lar için MLS senkronizasyonu.
#[tauri::command]
pub async fn mls_sync_all(state: State<'_, AppState>) -> Result<Vec<MlsChannelStatus>, VeilError> {
    sync_all_inner(&state).await
}

/// Hızlı yerel MLS durum kontrolü (kanal el sıkışma bekliyor mu / hazır mı).
#[tauri::command]
pub async fn mls_channel_status(
    channel_id: String,
    state: State<'_, AppState>,
) -> Result<MlsChannelStatus, VeilError> {
    let identity = state
        .get_or_restore_identity()
        .await
        .ok_or(VeilError::Unauthenticated)?;
    let channel_uuid = parse_channel_id(&channel_id)?;

    if let Some(ctx) = resolve_channel_context(&state, &channel_uuid).await? {
        if is_direct_dm_type(&ctx.channel_type) || is_category_type(&ctx.channel_type) {
            return Ok(MlsChannelStatus {
                channel_id,
                ready: true,
                pending_handshake: false,
                epoch: 0,
                member_count: 0,
                added_members: 0,
                applied_commits: 0,
                consumed_welcome: false,
                status_message: None,
            });
        }
    }

    if let Some(session) = load_session_optional(&state, &channel_uuid).await? {
        let member_count = session_member_uuid_set(&session, &identity.id).len();
        return Ok(MlsChannelStatus {
            channel_id,
            ready: true,
            pending_handshake: false,
            epoch: session.epoch(),
            member_count,
            added_members: 0,
            applied_commits: 0,
            consumed_welcome: false,
            status_message: None,
        });
    }

    Ok(MlsChannelStatus {
        channel_id,
        ready: false,
        pending_handshake: true,
        epoch: 0,
        member_count: 0,
        added_members: 0,
        applied_commits: 0,
        consumed_welcome: false,
        status_message: Some(MLS_PENDING_HANDSHAKE_MSG.to_string()),
    })
}

#[cfg(test)]
mod phase2_mls_tests {
    use super::*;
    use crate::models::message::{Message, MessageStatus, MessageType};
    use chrono::TimeZone;

    #[test]
    fn welcome_wrap_v2_roundtrip_and_v1_backward_compat() {
        let channel_id = Uuid::new_v4();
        let other_channel_id = Uuid::new_v4();
        let shared = [0x42u8; 32];
        let payload = b"mls-welcome-binary-payload";

        let (env_v2, enc_v2) = wrap_welcome_bytes_v2(&shared, &channel_id, payload).unwrap();
        assert_eq!(enc_v2, "dh_v2");
        let raw_v2 = B64.decode(&env_v2).unwrap();

        // Correct channel & shared secret unwraps cleanly.
        assert_eq!(
            unwrap_welcome_bytes(&shared, &channel_id, "dh_v2", &raw_v2).unwrap(),
            payload
        );
        // Cross-channel replay fails AAD/HKDF binding.
        assert!(unwrap_welcome_bytes(&shared, &other_channel_id, "dh_v2", &raw_v2).is_err());
        // All-zero X25519 shared secret is rejected.
        assert!(wrap_welcome_bytes_v2(&[0u8; 32], &channel_id, payload).is_err());
        assert!(unwrap_welcome_bytes(&[0u8; 32], &channel_id, "dh_v2", &raw_v2).is_err());

        // Legacy dh_v1 envelopes (raw shared secret, empty AAD) remain readable.
        let (ct_v1, nonce_v1) = crate::crypto::encrypt_aes_gcm(&shared, payload).unwrap();
        let mut raw_v1 = ct_v1;
        raw_v1.extend_from_slice(&nonce_v1);
        assert_eq!(
            unwrap_welcome_bytes(&shared, &channel_id, "dh_v1", &raw_v1).unwrap(),
            payload
        );
    }

    #[test]
    fn e2ee_channel_rejects_post_cutoff_downgrade_but_reads_pre_cutoff_legacy() {
        let dir = std::env::temp_dir().join(format!("velavox_mls_p04_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Database::open(&dir.join("test.db")).unwrap();
        db.run_migrations().unwrap();
        let db_key = [0x77u8; 32];
        let channel_id = Uuid::new_v4();
        let mut session = MlsGroupSession::create(MLS_CIPHERSUITE, "alice").unwrap();

        let make_non_mls = |ts: i64, text: &str| {
            let id = Uuid::new_v4();
            let key = crate::crypto::derive_channel_message_key(&channel_id, &id).unwrap();
            let (ct, nonce) = crate::crypto::encrypt_aes_gcm(&key, text.as_bytes()).unwrap();
            Message {
                id,
                channel_id,
                sender_id: Uuid::new_v4(),
                sender_device_id: Uuid::new_v4(),
                content: None,
                ciphertext: B64.encode(&ct),
                iv: B64.encode(&nonce),
                crypto_meta: None,
                message_type: MessageType::Text,
                status: MessageStatus::Sent,
                reply_to_id: None,
                pinned: false,
                reactions: Vec::new(),
                attachments: Vec::new(),
                edited_at: None,
                created_at: chrono::Utc.timestamp_opt(ts, 0).unwrap(),
                deleted_at: None,
                disappears_at: None,
                schema_version: 1,
            }
        };

        let forged_new = make_non_mls(MLS_STRICT_E2EE_CUTOFF_UNIX + 60, "forged downgrade");
        let legacy_old = make_non_mls(MLS_STRICT_E2EE_CUTOFF_UNIX - 3600, "historical legacy");

        let mut uncached = vec![&forged_new, &legacy_old];
        let mut results = HashMap::new();
        decrypt_uncached_with_session(&db, &db_key, &mut session, &mut uncached, &mut results);

        assert!(!results.contains_key(&forged_new.id), "post-cutoff non-MLS row must be rejected");
        assert_eq!(results.get(&legacy_old.id).map(String::as_str), Some("historical legacy"));
        assert_eq!(uncached.len(), 1);
        assert_eq!(uncached[0].id, forged_new.id);

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn b2_mls_decrypted_cache_invalidates_on_edited_ciphertext_and_upsert_remote() {
        let dir = std::env::temp_dir().join(format!("velavox-b2-mls-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Database::open(&dir.join("ldchat.db")).unwrap();
        db.run_migrations().unwrap();

        let db_key = [0x42u8; 32];
        let ch_id = Uuid::new_v4();
        let msg_id = Uuid::new_v4();
        let sender_id = Uuid::new_v4();

        db.execute(
            "INSERT INTO channels (id, name, channel_type, position, created_at) VALUES (?1, 'genel', 'text', 0, unixepoch())",
            rusqlite::params![ch_id.to_string()],
        )
        .unwrap();

        // 1. Ciphertext-bound cache hits on matching ciphertext and misses on edited ciphertext.
        cache_decrypted_mls_message(&db, &db_key, &msg_id, "ct-original-v1", "hello");
        assert_eq!(
            load_cached_mls_message(&db, &db_key, &msg_id, "ct-original-v1").as_deref(),
            Some("hello")
        );
        assert_eq!(
            load_cached_mls_message(&db, &db_key, &msg_id, "ct-edited-v2"),
            None,
            "edited ciphertext must invalidate cached MLS plaintext"
        );

        // 2. upsert_remote_message with changed ciphertext also scrubs legacy un-hashed cache rows.
        let (legacy_ct, legacy_nonce) = crate::crypto::encrypt_aes_gcm(&db_key, b"legacy cached").unwrap();
        db.execute(
            "INSERT INTO mls_decrypted_cache (message_id, content_cipher, content_nonce, created_at)
             VALUES (?1, ?2, ?3, unixepoch())
             ON CONFLICT(message_id) DO UPDATE SET content_cipher = ?2, content_nonce = ?3",
            rusqlite::params![msg_id.to_string(), B64.encode(&legacy_ct), B64.encode(&legacy_nonce)],
        )
        .unwrap();

        let mut msg = Message {
            id: msg_id,
            channel_id: ch_id,
            sender_id,
            sender_device_id: Uuid::new_v4(),
            content: None,
            ciphertext: "ct-original-v1".to_string(),
            iv: String::new(),
            crypto_meta: Some("mls".to_string()),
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
        db.upsert_remote_message(&msg).unwrap();
        assert_eq!(
            load_cached_mls_message(&db, &db_key, &msg_id, "ct-original-v1").as_deref(),
            Some("legacy cached")
        );

        // Remote edit updates ciphertext -> cache row must be deleted immediately.
        msg.ciphertext = "ct-edited-v2".to_string();
        msg.edited_at = Some(chrono::Utc::now());
        db.upsert_remote_message(&msg).unwrap();
        assert_eq!(
            load_cached_mls_message(&db, &db_key, &msg_id, "ct-edited-v2"),
            None,
            "upsert_remote_message must delete stale mls_decrypted_cache row on ciphertext change"
        );

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
