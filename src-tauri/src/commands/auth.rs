//! Authentication IPC commands
//! 
//! SECURITY: Passphrase never logged. Private keys never returned via IPC.
//! Only public keys and non-sensitive status information cross the IPC boundary.

use std::sync::atomic::{AtomicU64, Ordering};
use tauri::{Emitter, Manager, State};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use tracing::{debug, info, warn};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use once_cell::sync::Lazy;

use crate::state::AppState;
use crate::config;
use crate::error::{VeilError, VeilResult};
use crate::crypto::identity::{fingerprint_for_keys, DeviceIdentity, DevicePublicIdentity};
use crate::crypto::keystore::{format_recovery_code, parse_recovery_code, DecryptedKeyBundle};
use crate::models::user::Identity;
use crate::network::api::AuthResponse;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateIdentityInput {
    pub username: String,
    pub display_name: String,
    /// Passphrase — used for key derivation, NEVER stored
    pub passphrase: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginCredentialsInput {
    pub username: String,
    pub passphrase: String,
    /// Save the password in the OS keyring + a saved-account card.
    pub save_credentials_on_device: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProfileInput {
    pub display_name: String,
    pub username: Option<String>,
    pub avatar_hash: Option<String>,
    pub clear_avatar: Option<bool>,
    /// "Hakkımda" metni - yerel DB'de şifreli saklanır.
    pub bio: Option<String>,
    pub banner_hash: Option<String>,
    pub clear_banner: Option<bool>,
    pub profile_gradient: Option<String>,
    pub clear_profile_gradient: Option<bool>,
    pub custom_status: Option<String>,
    pub show_activity_badges: Option<bool>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityResponse {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub avatar_hash: Option<String>,
    pub banner_hash: Option<String>,
    pub profile_gradient: Option<String>,
    pub total_game_seconds: i64,
    pub total_music_seconds: i64,
    pub show_activity_badges: bool,
    pub unique_games_count: i64,
    pub unique_artists_count: i64,
    pub device_id: String,
    pub public_key: DevicePublicIdentity,
    pub recovery_code: Option<String>,
    pub custom_status: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub id: String,
    /// Host computer name — what the user actually calls this machine.
    pub name: String,
    /// Human-friendly OS label, e.g. "Windows 11".
    pub os: String,
    pub app_version: String,
    pub identity_fingerprint: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub device_id: String,
    pub name: String,
    pub platform: String,
    pub last_active_at: i64,
    pub is_current: bool,
}

/// Real host computer name (COMPUTERNAME on Windows, hostname elsewhere).
pub(crate) fn host_name() -> String {
    if let Ok(name) = std::env::var("COMPUTERNAME") {
        if !name.trim().is_empty() {
            return name;
        }
    }
    sysinfo::System::host_name().unwrap_or_else(|| "Bu cihaz".to_string())
}

/// Human-friendly OS label ("Windows 11", "macOS 15", "Linux").
pub(crate) fn host_os_name() -> String {
    let base = match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        other => other,
    };
    let version = sysinfo::System::os_version().unwrap_or_default();
    let version = version.trim();
    if version.is_empty() || version == base {
        base.to_string()
    } else {
        format!("{base} {version}")
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityHint {
    pub has_identity: bool,
    pub username: Option<String>,
    pub display_name: Option<String>,
    pub avatar_hash: Option<String>,
}

/// Failed passphrase attempts allowed before lockout. Argon2id already imposes
/// a persistent cost per attempt; this adds an in-memory ceiling.
const MAX_FAILED_ATTEMPTS: u32 = 10;

fn check_attempts(state: &AppState) -> Result<(), VeilError> {
    if state.failed_attempts.load(Ordering::Relaxed) >= MAX_FAILED_ATTEMPTS {
        return Err(VeilError::RateLimitError);
    }
    Ok(())
}

fn record_failure(state: &AppState) {
    state.failed_attempts.fetch_add(1, Ordering::Relaxed);
}

fn reset_attempts(state: &AppState) {
    state.failed_attempts.store(0, Ordering::Relaxed);
}

/// Deterministic GoTrue email for a local username.
///
/// Username changes MUST keep this in sync with the Auth account, otherwise the
/// next `load_identity` derives a different email/password pair and GoTrue
/// answers 400 (which used to be mistaken for a deleted account).
fn auth_email_for(username: &str) -> String {
    format!("{}@user.veilanon.internal", username.trim().to_lowercase())
}

/// A destructive "account deleted" wipe is allowed ONLY on a positive deletion
/// signal from the server.
///
/// GoTrue answers `400 invalid_grant` for a wrong password, a rotated
/// one-time credential or a transient mailer/rate-limit fault. None of those
/// prove the account is gone, so they must never erase the keystore/local DB.
/// A real `404` from the auth endpoint is the only confirmation available to
/// the client.
fn account_deletion_confirmed(error: &VeilError) -> bool {
    matches!(error, VeilError::ServerError { code: 404 })
}

/// Strict username validator: 2-32 ASCII `[a-z0-9_-]` characters so usernames
/// can never inject PostgREST query filter metacharacters.
pub(crate) fn validate_new_username(raw: &str) -> VeilResult<String> {
    let clean = raw.trim().to_lowercase();
    if clean.len() < 2 || clean.len() > 32 {
        return Err(VeilError::InvalidInput(
            "Kullanıcı adı 2 ile 32 karakter arasında olmalıdır.".into(),
        ));
    }
    if !clean
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err(VeilError::InvalidInput(
            "Kullanıcı adı yalnızca harf, rakam, '_' ve '-' içerebilir.".into(),
        ));
    }
    Ok(clean)
}

/// Create a new identity (first-time setup or clean reset)
/// Returns the recovery code ONCE — user must store it safely
#[tauri::command]
pub async fn create_identity(
    input: CreateIdentityInput,
    state: State<'_, AppState>,
) -> Result<IdentityResponse, VeilError> {
    let clean_username = validate_new_username(&input.username)?;
    if input.passphrase.len() < 8 {
        return Err(VeilError::InvalidInput("Parola en az 8 karakter olmalıdır.".into()));
    }
    if state.keystore.has_identity() {
        let db_has: bool = {
            let db = state.db.read().await;
            db.query_row("SELECT COUNT(*) FROM local_identity", [], |r| r.get::<_, i64>(0))
                .map(|c| c > 0)
                .unwrap_or(false)
        };
        if db_has {
            return Err(VeilError::InvalidInput(
                "Bu cihazda zaten kayıtlı bir kimlik var. Yeni kimlik oluşturmak için önce Ayarlar > Cihazı Sıfırla ile mevcut kimliği silmelisiniz.".into(),
            ));
        }
    }

    // Kullanıcı adı benzersizliği kontrolü (Supabase public.users)
    if config::configured("VEILANON_SUPABASE_URL") {
        let encoded_username = super::spaces::encode_postgrest_value(&clean_username);
        let api = state.network.read().await.api_snapshot();
        let rows: Vec<serde_json::Value> = api
            .select(
                "users",
                &format!("username=eq.{}", encoded_username),
                None,
                Some(1),
            )
            .await
            .unwrap_or_default();
        if !rows.is_empty() {
            return Err(VeilError::InvalidInput(
                "Bu kullanıcı adı başka bir kullanıcı tarafından alınmış. Lütfen farklı bir kullanıcı adı seçin veya 'Mevcut Kimliğimle Giriş Yap' seçeneğini kullanın.".into(),
            ));
        }
    }

    // Deterministik anahtar ve Supabase kimlik türetimi (Argon2id offloaded to blocking pool)
    let (device_identity, db_key, recovery_entropy, auth_password) = {
        let u = clean_username.clone();
        let p = input.passphrase.clone();
        tokio::task::spawn_blocking(move || crate::crypto::derive_identity_bundle(&u, &p))
            .await
            .map_err(|_| VeilError::KeyDerivationError)??
    };
    let (dh_priv, sign_priv) = device_identity.export_private_bytes();
    let public = device_identity.public_identity()?;
    let recovery_code = format_recovery_code(&recovery_entropy);

    let auth_email = auth_email_for(&clean_username);
    let initial_display_name = if input.display_name.trim().is_empty() {
        clean_username.clone()
    } else {
        input.display_name.trim().to_string()
    };
    let mut auth_user_id: Option<Uuid> = None;

    if config::configured("VEILANON_SUPABASE_URL") {
        let signup_meta = serde_json::json!({
            "username": clean_username,
            "display_name": initial_display_name,
        });
        let auth = {
            let api = state.network.read().await.api_snapshot();
            tokio::time::timeout(
                std::time::Duration::from_secs(10),
                api.sign_up_with_metadata(&auth_email, &auth_password, signup_meta),
            )
            .await
        };

        match auth {
            Ok(Ok(auth)) => {
                if let Ok(uid) = Uuid::parse_str(&auth.user.id) {
                    bump_auth_session_gen();
                    auth_user_id = Some(uid);
                    let mut network = state.network.write().await;
                    network.api.set_access_token(auth.access_token.clone());
                    network.realtime.set_token(Some(auth.access_token));
                    network.realtime.force_reconnect();
                    *state.supabase_refresh_token.write().await = Some(auth.refresh_token);
                }
            }
            Ok(Err(_)) => {
                // Eğer GoTrue auth.users katmanında kullanıcı zaten varsa, aynı deterministik parola ile oturum açmayı dene
                let sign_in_res = {
                    let api = state.network.read().await.api_snapshot();
                    tokio::time::timeout(
                        std::time::Duration::from_secs(8),
                        api.sign_in_with_password(&auth_email, &auth_password),
                    )
                    .await
                };

                match sign_in_res {
                    Ok(Ok(auth)) => {
                        if let Ok(uid) = Uuid::parse_str(&auth.user.id) {
                            bump_auth_session_gen();
                            auth_user_id = Some(uid);
                            let mut network = state.network.write().await;
                            network.api.set_access_token(auth.access_token.clone());
                            network.realtime.set_token(Some(auth.access_token));
                            network.realtime.force_reconnect();
                            *state.supabase_refresh_token.write().await = Some(auth.refresh_token);
                        }
                    }
                    _ => {
                        return Err(VeilError::InvalidInput(
                            "Bu kullanıcı adı başka bir kullanıcı tarafından alınmış. Lütfen farklı bir kullanıcı adı seçin veya 'Mevcut Kimliğimle Giriş Yap' seçeneğini kullanın.".into(),
                        ));
                    }
                }
            }
            Err(_) => {
                return Err(VeilError::InvalidInput(
                    "Kayıt sunucusuna bağlanırken zaman aşımı oluştu. Lütfen internet bağlantınızı kontrol edip tekrar deneyin.".into(),
                ));
            }
        }
    }

    // Yeni kimlik anahtarlarını kaydetmeden önce eski anahtarlık kaydını temizle (offload OS keyring + Argon2)
    let key_bundle = DecryptedKeyBundle {
        dh_private: dh_priv,
        signing_private: sign_priv,
        db_key,
        recovery_entropy,
    };
    {
        let ks = state.keystore.clone();
        let pass = input.passphrase.clone();
        tokio::task::spawn_blocking(move || -> VeilResult<()> {
            let _ = ks.delete_keys();
            let _ = ks.clear_auto_unlock();
            ks.save_keys(&pass, &key_bundle)
        })
        .await
        .map_err(|_| VeilError::KeyDerivationError)??;
    }

    // Keep the DB key in memory for column encryption
    state.set_db_key(db_key).await;
    // Keep private device keys in memory for signing + ratchet key agreement
    *state.device_identity.write().await = Some(device_identity);

    let device_id = Uuid::new_v4();
    let identity_id = auth_user_id.unwrap_or_else(|| stable_identity_id(&public.dh_public_key));
    let display_name = if input.display_name.trim().is_empty() {
        clean_username.clone()
    } else {
        input.display_name.trim().to_string()
    };

    let identity = Identity {
        id: identity_id,
        username: clean_username.clone(),
        display_name: display_name.clone(),
        avatar_hash: None,
        banner_hash: None,
        profile_gradient: None,
        total_game_seconds: 0,
        total_music_seconds: 0,
        show_activity_badges: true,
        unique_games_count: 0,
        unique_artists_count: 0,
        identity_key_public: public.dh_public_key.clone(),
        signing_key_public: public.signing_public_key.clone(),
        created_at: chrono::Utc::now(),
        device_id,
    };

    // Store identity in local DB
    {
        let db = state.db.read().await;
        if let Err(e) = db.execute(
            r#"INSERT INTO local_identity
               (id, username, display_name, dh_public_key, signing_public_key, device_id)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6)
               ON CONFLICT(id) DO UPDATE SET
                 username = excluded.username,
                 display_name = excluded.display_name"#,
            rusqlite::params![
                identity.id.to_string(),
                identity.username,
                identity.display_name,
                identity.identity_key_public,
                identity.signing_key_public,
                identity.device_id.to_string(),
            ],
        ) {
            warn!("Failed to persist local_identity on create: {}", e);
        }
        if let Err(e) = db.execute(
            r#"INSERT INTO user_profiles (id, username, display_name, dh_public_key, signing_public_key, updated_at)
               VALUES (?1, ?2, ?3, ?4, ?5, unixepoch())
               ON CONFLICT(id) DO UPDATE SET
                 username = excluded.username,
                 display_name = excluded.display_name,
                 updated_at = unixepoch()"#,
            rusqlite::params![
                identity.id.to_string(),
                identity.username,
                identity.display_name,
                identity.identity_key_public,
                identity.signing_key_public,
            ],
        ) {
            warn!("Failed to persist user_profiles on create: {}", e);
        }
    }

    // Store identity in app state
    state.set_signed_out(false);
    *state.identity.write().await = Some(identity.clone());

    if let Some(token) = state.supabase_refresh_token.read().await.clone() {
        let db = state.db.read().await;
        if let Err(e) = db.save_supabase_refresh_token(&identity.id, &token, Some(&db_key)) {
            warn!("Failed to persist supabase refresh token on create: {}", e);
        }
    }

    // Immediate Supabase `users` upsert — guarantees new registration is visible
    // instantly to search/friends (uses resilient upsert that tolerates older schemas).
    if config::configured("VEILANON_SUPABASE_URL") {
        let api = state.network.read().await.api_snapshot();
        let _ = upsert_remote_user_resilient(
            &api,
            &identity.id,
            &identity.username,
            &identity.display_name,
            None,
            None,
            None,
            None,
        )
        .await;
        let _ = api
            .upsert(
                "devices",
                &serde_json::json!({
                    "id": identity.device_id.to_string(),
                    "user_id": identity.id.to_string(),
                    "public_key": identity.identity_key_public,
                    "signing_public_key": identity.signing_key_public,
                    "name": host_name(),
                }),
                "id",
            )
            .await;
    }

    info!("Identity created for user: {}", identity.username);

    bind_control_plane(&state).await;

    Ok(IdentityResponse {
        id: identity.id.to_string(),
        username: identity.username,
        display_name: identity.display_name,
        avatar_hash: None,
        banner_hash: None,
        profile_gradient: None,
        total_game_seconds: 0,
        total_music_seconds: 0,
        show_activity_badges: true,
        unique_games_count: 0,
        unique_artists_count: 0,
        device_id: identity.device_id.to_string(),
        public_key: public,
        recovery_code: Some(recovery_code),
        custom_status: None,
    })
}

/// Login with existing username + passphrase on any device
#[tauri::command]
pub async fn login_with_credentials(
    input: LoginCredentialsInput,
    state: State<'_, AppState>,
) -> Result<IdentityResponse, VeilError> {
    check_attempts(&state)?;

    let clean_username = input.username.trim().to_lowercase();
    if clean_username.len() < 2 || clean_username.len() > 32 {
        return Err(VeilError::InvalidInput("Kullanıcı adı 2 ile 32 karakter arasında olmalıdır.".into()));
    }
    if input.passphrase.len() < 8 {
        return Err(VeilError::InvalidInput("Parola en az 8 karakter olmalıdır.".into()));
    }

    // 1. Prefer the on-device keystore bundle when it belongs to this username.
    //    Deterministic derivation is username-bound: after a username change,
    //    only the stored bundle (and its recovery entropy) still describes this
    //    identity. Deriving fresh keys here would silently replace them.
    let local_bundle = {
        let stored_username = state
            .get_or_restore_identity()
            .await
            .map(|identity| identity.username.to_lowercase());
        if stored_username.as_deref() == Some(clean_username.as_str()) {
            let ks = state.keystore.clone();
            let pass = input.passphrase.clone();
            tokio::task::spawn_blocking(move || ks.load_keys(&pass).ok())
                .await
                .ok()
                .flatten()
        } else {
            None
        }
    };

    let (device_identity, db_key, recovery_entropy, auth_password) = if let Some(bundle) = local_bundle {
        let device_identity = DeviceIdentity::from_bytes(bundle.dh_private, bundle.signing_private);
        let u = clean_username.clone();
        let rec_entropy = bundle.recovery_entropy;
        let auth_password = tokio::task::spawn_blocking(move || {
            crate::crypto::derive_identity_bundle_from_recovery(&u, &rec_entropy)
        })
        .await
        .map_err(|_| VeilError::KeyDerivationError)??
        .2;
        (device_identity, bundle.db_key, bundle.recovery_entropy, auth_password)
    } else {
        let u = clean_username.clone();
        let p = input.passphrase.clone();
        tokio::task::spawn_blocking(move || crate::crypto::derive_identity_bundle(&u, &p))
            .await
            .map_err(|_| VeilError::KeyDerivationError)??
    };
    let (dh_priv, sign_priv) = device_identity.export_private_bytes();
    let public = device_identity.public_identity()?;

    let key_bundle = DecryptedKeyBundle {
        dh_private: dh_priv,
        signing_private: sign_priv,
        db_key,
        recovery_entropy,
    };

    // 2. Authenticate to Supabase GoTrue with deterministic credentials
    let auth_email = auth_email_for(&clean_username);
    let mut auth_user_id: Option<Uuid> = None;
    let mut remote_profile: Option<(String, String, Option<String>, Option<String>, Option<String>)> = None;

    if config::configured("VEILANON_SUPABASE_URL") {
        // Authenticate with GoTrue password
        let auth_res = {
            let api = state.network.read().await.api_snapshot();
            tokio::time::timeout(
                std::time::Duration::from_secs(10),
                api.sign_in_with_password(&auth_email, &auth_password),
            )
            .await
        };

        // Legacy accounts whose server password predates the entropy-derived
        // scheme: retry once with the passphrase-derived secret (only computed
        // after a rejection, since Argon2 is expensive).
        let auth_res = match &auth_res {
            Ok(Err(VeilError::InvalidInput(_))) => {
                let u = clean_username.clone();
                let p = input.passphrase.clone();
                let legacy = tokio::task::spawn_blocking(move || {
                    crate::crypto::derive_identity_bundle(&u, &p)
                })
                .await
                .ok()
                .and_then(|r| r.ok());
                if let Some((_, _, _, legacy_password)) = legacy {
                    if legacy_password != auth_password {
                        let api = state.network.read().await.api_snapshot();
                        tokio::time::timeout(
                            std::time::Duration::from_secs(10),
                            api.sign_in_with_password(&auth_email, &legacy_password),
                        )
                        .await
                    } else {
                        auth_res
                    }
                } else {
                    auth_res
                }
            }
            _ => auth_res,
        };

        match auth_res {
            Ok(Ok(auth)) => {
                bump_auth_session_gen();
                if let Ok(uid) = Uuid::parse_str(&auth.user.id) {
                    auth_user_id = Some(uid);
                }
                let mut network = state.network.write().await;
                network.api.set_access_token(auth.access_token.clone());
                network.realtime.set_token(Some(auth.access_token));
                network.realtime.force_reconnect();
                *state.supabase_refresh_token.write().await = Some(auth.refresh_token);
            }
            _ => {
                record_failure(&state);
                return Err(VeilError::InvalidInput(
                    "Kullanıcı adı veya parola hatalı. Lütfen bilgilerinizi kontrol edin veya yeni bir kimlik oluşturun.".into(),
                ));
            }
        }

        // Now with authenticated JWT, fetch user's real profile from Supabase
        if let Some(uid) = &auth_user_id {
            let filter = format!("id=eq.{}", uid);
            let rows: Vec<serde_json::Value> =
                select_authenticated(&state, "users", &filter, None, Some(1))
                    .await
                    .unwrap_or_default();

            if let Some(row) = rows.first() {
                // Never let a stale remote row rename the account out from
                // under the deterministic Auth email/password (see
                // `load_identity` for the same guard).
                let un = row
                    .get("username")
                    .and_then(|v| v.as_str())
                    .filter(|s| s.eq_ignore_ascii_case(&clean_username))
                    .unwrap_or(&clean_username)
                    .to_string();
                let disp = row.get("display_name").and_then(|v| v.as_str()).unwrap_or(&clean_username).to_string();
                let av = row.get("avatar_hash").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
                let ban = row.get("banner_hash").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
                let grad = row
                    .get("profile_gradient")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty() && *s != "none")
                    .map(str::to_string);
                remote_profile = Some((un, disp, av, ban, grad));
            } else {
                // Ensure the public.users row exists immediately so other users can find this account
                let api = state.network.read().await.api_snapshot();
                let _ = upsert_remote_user_resilient(
                    &api,
                    uid,
                    &clean_username,
                    &clean_username,
                    None,
                    None,
                    None,
                    None,
                )
                .await;
            }
        }
    } else {
        // Offline / Supabase yokken: kullanıcı adı + parola birlikte doğrulanmalı.
        // Sadece has_identity yetmez; türetilen public key'in yerel kimlikle eşleşmesi şart.
        let has_local = state.keystore.has_identity() || {
            let db = state.db.read().await;
            db.query_row("SELECT COUNT(*) FROM local_identity", [], |r| r.get::<_, i64>(0))
                .map(|c| c > 0)
                .unwrap_or(false)
        };
        if !has_local {
            record_failure(&state);
            return Err(VeilError::InvalidInput(
                "Bu cihazda kayıtlı kimlik bulunamadı. Lütfen önce kimlik oluşturun.".into(),
            ));
        }
        // Parola doğrulaması: keystore'daki master key'i çözmeyi dene (non-blocking)
        let loaded_offline = {
            let ks = state.keystore.clone();
            let pass = input.passphrase.clone();
            tokio::task::spawn_blocking(move || ks.load_keys(&pass))
                .await
                .map_err(|_| VeilError::KeyDerivationError)?
        };
        if loaded_offline.is_err() {
            // Fallback: deterministik türetim ile yerel public key eşleşiyor mu?
            let db = state.db.read().await;
            let stored: Option<(String, String)> = db
                .query_row(
                    "SELECT username, dh_public_key FROM local_identity LIMIT 1",
                    [],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .ok()
                .or_else(|| {
                    db.query_row(
                        "SELECT username, dh_public_key FROM user_profiles LIMIT 1",
                        [],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                    )
                    .ok()
                });
            drop(db);
            if let Some((stored_un, stored_pub)) = stored {
                if stored_un.to_lowercase() != clean_username {
                    record_failure(&state);
                    return Err(VeilError::InvalidInput(
                        "Kullanıcı adı veya parola hatalı. Lütfen bilgilerinizi kontrol edin veya yeni bir kimlik oluşturun.".into(),
                    ));
                }
                if public.dh_public_key != stored_pub {
                    record_failure(&state);
                    return Err(VeilError::InvalidInput(
                        "Kullanıcı adı veya parola hatalı. Lütfen bilgilerinizi kontrol edin veya yeni bir kimlik oluşturun.".into(),
                    ));
                }
                // Public key eşleşti ama keystore çözülemedi: salt değişmiş olabilir.
                // Bu durumda türetilen bundle'ı keystore'a yeniden kaydetmeyi dene
                // (load_identity'deki fallback mantığı).
            } else {
                record_failure(&state);
                return Err(VeilError::InvalidPassphrase);
            }
            // Keystore doğrudan çözülemedi ama pubkey eşleşti ise, parola doğru kabul edilir.
            // Aşağıda save_keys ile yeni wrapping yapılacak, bu yüzden burada geçiyoruz.
        } else {
            // Keystore çözüldü; yine de kullanıcı adı eşleşmeli (yoksa rastgele kullanıcı adı ile giriş engellensin)
            let db = state.db.read().await;
            let stored_un: Option<String> = db
                .query_row("SELECT username FROM local_identity LIMIT 1", [], |r| r.get(0))
                .ok()
                .or_else(|| {
                    db.query_row("SELECT username FROM user_profiles LIMIT 1", [], |r| r.get(0))
                        .ok()
                });
            drop(db);
            if let Some(sun) = stored_un {
                if sun.to_lowercase() != clean_username {
                    record_failure(&state);
                    return Err(VeilError::InvalidInput(
                        "Kullanıcı adı veya parola hatalı. Lütfen bilgilerinizi kontrol edin veya yeni bir kimlik oluşturun.".into(),
                    ));
                }
            }
        }
    }

    reset_attempts(&state);

    let target_identity_id = auth_user_id.unwrap_or_else(|| stable_identity_id(&public.dh_public_key));
    let switching_account = {
        let db = state.db.read().await;
        db.query_row("SELECT id, username FROM local_identity LIMIT 1", [], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .ok()
        .map(|(old_id, old_un)| {
            old_id != target_identity_id.to_string()
                || !old_un.eq_ignore_ascii_case(&clean_username)
        })
        .unwrap_or(false)
    };
    if switching_account {
        {
            let db = state.db.read().await;
            let _ = db.wipe_user_tables();
        }
        wipe_local_media_dirs(&state.app);
        super::activity::clear_activity_caches();
        super::activity_history::reset_backfill_state();
    }

    // Yeni oturum anahtarlarını kaydetmeden önce eski anahtarlık kaydını temizle (non-blocking)
    {
        let ks = state.keystore.clone();
        let pass = input.passphrase.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = ks.delete_keys();
            let _ = ks.clear_auto_unlock();
            let _ = ks.save_keys(&pass, &key_bundle);
        })
        .await;
    }

    bump_auth_session_gen();

    // 4. Set state keys
    state.set_db_key(db_key).await;
    *state.device_identity.write().await = Some(device_identity.clone());

    let (final_username, final_display, avatar_hash, banner_hash, profile_gradient) = if let Some((u, d, a, b, g)) = remote_profile {
        // The remote row can lack the banner (older schema, cleared elsewhere).
        // Never let that drop a banner whose bytes already exist on this device:
        // local wins unless the remote hash is actually renderable here.
        let (_local_avatar, local_banner) = {
            let db = state.db.read().await;
            db.query_row(
                "SELECT avatar_hash, banner_hash FROM local_identity LIMIT 1",
                [],
                |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)),
            ).unwrap_or((None, None))
        };
        let banner = adopt_remote_banner(&state, local_banner, b).await;
        (u, d, a, banner, g)
    } else {
        // Remote profil alınamadıysa yerel DB'de kayıtlı profil korunur;
        // aksi halde avatar/banner yanlışlıkla temizlenir (sync bozulması).
        let local = {
            let db = state.db.read().await;
            db.query_row(
                "SELECT username, display_name, avatar_hash, banner_hash, profile_gradient FROM local_identity LIMIT 1",
                [],
                |r| Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                )),
            ).ok()
        };
        match local {
            Some((lu, ld, la, lb, lg)) if !lu.trim().is_empty() => (lu, ld, la, lb, lg),
            _ => (clean_username.clone(), clean_username.clone(), None, None, None),
        }
    };

    let identity_id = auth_user_id.unwrap_or_else(|| stable_identity_id(&public.dh_public_key));
    let device_id = Uuid::new_v4();
    let (local_game, local_music, mut local_show_badges) = {
        let db = state.db.read().await;
        db.get_local_activity_badges(&identity_id).unwrap_or((0, 0, true))
    };
    let (local_games_cnt, local_artists_cnt) = {
        let db = state.db.read().await;
        db.get_local_activity_discovery_counts(&identity_id).unwrap_or((0, 0))
    };

    let mut identity = Identity {
        id: identity_id,
        username: final_username.clone(),
        display_name: final_display.clone(),
        avatar_hash: avatar_hash.clone(),
        banner_hash: banner_hash.clone(),
        profile_gradient: profile_gradient.clone(),
        total_game_seconds: local_game,
        total_music_seconds: local_music,
        show_activity_badges: local_show_badges,
        unique_games_count: local_games_cnt,
        unique_artists_count: local_artists_cnt,
        identity_key_public: public.dh_public_key.clone(),
        signing_key_public: public.signing_public_key.clone(),
        created_at: chrono::Utc::now(),
        device_id,
    };

    // Store in local DB
    {
        let db = state.db.read().await;
        let _ = db.execute(
            r#"INSERT INTO local_identity
               (id, username, display_name, dh_public_key, signing_public_key, device_id, avatar_hash, banner_hash, profile_gradient)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
               ON CONFLICT(id) DO UPDATE SET
                 username = excluded.username,
                 display_name = excluded.display_name,
                 avatar_hash = excluded.avatar_hash,
                 banner_hash = excluded.banner_hash,
                 profile_gradient = excluded.profile_gradient"#,
            rusqlite::params![
                identity.id.to_string(),
                identity.username,
                identity.display_name,
                identity.identity_key_public,
                identity.signing_key_public,
                identity.device_id.to_string(),
                identity.avatar_hash,
                identity.banner_hash,
                identity.profile_gradient,
            ],
        );
        let _ = db.execute(
            r#"INSERT INTO user_profiles (id, username, display_name, avatar_hash, banner_hash, profile_gradient, dh_public_key, signing_public_key, updated_at)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, unixepoch())
               ON CONFLICT(id) DO UPDATE SET
                 username = excluded.username,
                 display_name = excluded.display_name,
                 avatar_hash = excluded.avatar_hash,
                 banner_hash = excluded.banner_hash,
                 profile_gradient = excluded.profile_gradient,
                 updated_at = unixepoch()"#,
            rusqlite::params![
                identity.id.to_string(),
                identity.username,
                identity.display_name,
                identity.avatar_hash,
                identity.banner_hash,
                identity.profile_gradient,
                identity.identity_key_public,
                identity.signing_key_public,
            ],
        );
    }

    if let Some(uid) = auth_user_id {
        let filter_full = format!(
            "id=eq.{}&select=total_game_seconds,total_music_seconds,show_activity_badges,unique_games_count,unique_artists_count",
            uid
        );
        let rows = match select_authenticated::<serde_json::Value>(&state, "users", &filter_full, None, Some(1)).await {
            Ok(rows) => rows,
            Err(_) => {
                let filter_fb = format!("id=eq.{}&select=total_game_seconds,total_music_seconds,show_activity_badges", uid);
                select_authenticated::<serde_json::Value>(&state, "users", &filter_fb, None, Some(1))
                    .await
                    .unwrap_or_default()
            }
        };
        if let Some(row) = rows.first() {
            let (rg, rm, rshow) = extract_user_badge_fields(row);
            let (rug, rua) = extract_user_discovery_counts(row);
            let db = state.db.read().await;
            let (mg, mm) = db
                .merge_local_activity_totals(&identity_id, rg.unwrap_or(0), rm.unwrap_or(0))
                .unwrap_or((local_game, local_music));
            let (mg_cnt, ma_cnt) = db
                .merge_local_activity_discovery_counts(&identity_id, rug.unwrap_or(0), rua.unwrap_or(0))
                .unwrap_or((local_games_cnt, local_artists_cnt));
            if let Some(s) = rshow {
                local_show_badges = s;
                let _ = db.set_local_show_activity_badges(&identity_id, s);
            }
            identity.total_game_seconds = mg;
            identity.total_music_seconds = mm;
            identity.show_activity_badges = local_show_badges;
            identity.unique_games_count = mg_cnt;
            identity.unique_artists_count = ma_cnt;
            super::activity::record_badge_remote_baseline(rg.unwrap_or(0), rm.unwrap_or(0));
        }
    }

    state.set_signed_out(false);
    *state.identity.write().await = Some(identity.clone());

    if let Some(token) = state.supabase_refresh_token.read().await.clone() {
        let db = state.db.read().await;
        let _ = db.save_supabase_refresh_token(&identity.id, &token, Some(&db_key));
    }

    let id_arc = state.identity.clone();
    let db_arc = state.db.clone();
    let db_key_arc = state.db_key.clone();
    let net_arc = state.network.clone();
    let tok_arc = state.supabase_refresh_token.clone();
    tokio::spawn(async move {
        bind_control_plane_handles(id_arc, db_arc, db_key_arc, net_arc, tok_arc).await;
    });

    info!("Identity logged in with credentials for user: {}", identity.username);

    let custom_status = {
        let db = state.db.read().await;
        db.query_row(
            "SELECT custom_status FROM local_identity WHERE id = ?1",
            rusqlite::params![identity.id.to_string()],
            |r| r.get::<_, Option<String>>(0),
        ).ok().flatten()
    };

    let response = IdentityResponse {
        id: identity.id.to_string(),
        username: identity.username,
        display_name: identity.display_name,
        avatar_hash,
        banner_hash,
        profile_gradient,
        total_game_seconds: identity.total_game_seconds,
        total_music_seconds: identity.total_music_seconds,
        show_activity_badges: identity.show_activity_badges,
        unique_games_count: identity.unique_games_count,
        unique_artists_count: identity.unique_artists_count,
        device_id: identity.device_id.to_string(),
        public_key: public,
        recovery_code: None,
        custom_status,
    };

    if input.save_credentials_on_device.unwrap_or(false) {
        if let Err(err) = super::saved_accounts::remember(state.inner(), &response, &input.passphrase).await {
            tracing::warn!("Could not save account to OS keyring: {err}");
        }
    }

    Ok(response)
}

/// Update the local identity's display name / avatar hash (profile edit).
/// No key material is touched; only non-sensitive profile metadata.
///
/// A username change also rewrites the deterministic Supabase Auth identity
/// (`<username>@user.veilanon.internal` + password derived from the stored
/// recovery entropy). That update happens BEFORE the local rename, so a
/// rejected/unconfirmed change leaves the device on the old, working identity
/// instead of breaking the next `load_identity` sign-in.
#[tauri::command]
pub async fn update_profile(
    input: UpdateProfileInput,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let display_name = input.display_name.trim();
    if display_name.is_empty() || display_name.chars().count() > 32 {
        return Err(VeilError::InvalidInput(
            "Display name must be 1-32 characters".into(),
        ));
    }
    if let Some(hash) = &input.avatar_hash {
        if hash.len() > 512 {
            return Err(VeilError::InvalidInput("Avatar hash too long".into()));
        }
    }
    // Validate before writing anything: the old code checked the bio limit
    // after the profile rows had already been updated.
    if let Some(bio) = &input.bio {
        if bio.chars().count() > 200 {
            return Err(VeilError::InvalidInput("Bio must be 1-200 characters".into()));
        }
    }
    if let Some(grad) = &input.profile_gradient {
        let g = grad.trim();
        if g.len() > 64 || (!g.is_empty() && !g.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')) {
            return Err(VeilError::InvalidInput("Geçersiz profil gradyanı".into()));
        }
    }

    let (identity_id, old_username, old_display_name, mut old_avatar, mut old_banner, mut old_gradient) = {
        let identity = state.get_or_restore_identity().await.ok_or(VeilError::Unauthenticated)?;
        (
            identity.id,
            identity.username.clone(),
            identity.display_name.clone(),
            identity.avatar_hash.clone(),
            identity.banner_hash.clone(),
            identity.profile_gradient.clone(),
        )
    };

    // This command writes avatar/banner unconditionally, so a stale in-memory
    // identity (or a login that raced a profile edit) must not turn a missing
    // field into a deletion. Fall back to the durable row first.
    if old_avatar.is_none() || old_banner.is_none() || old_gradient.is_none() {
        let db = state.db.read().await;
        if let Ok((db_avatar, db_banner, db_gradient)) = db.query_row(
            "SELECT avatar_hash, banner_hash, profile_gradient FROM local_identity WHERE id = ?1",
            rusqlite::params![identity_id.to_string()],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?)),
        ) {
            old_avatar = old_avatar.or(db_avatar);
            old_banner = old_banner.or(db_banner);
            old_gradient = old_gradient.or(db_gradient);
        }
    }

    let old_avatar_rollback = old_avatar.clone();
    let old_banner_rollback = old_banner.clone();
    let old_gradient_rollback = old_gradient.clone();

    let target_avatar = if input.clear_avatar.unwrap_or(false) {
        None
    } else if input.avatar_hash.is_some() {
        input.avatar_hash.clone()
    } else {
        old_avatar
    };

    let target_banner = if input.clear_banner.unwrap_or(false) {
        None
    } else if input.banner_hash.is_some() {
        input.banner_hash.clone()
    } else {
        old_banner
    };

    let explicit_gradient_change = input.clear_profile_gradient.unwrap_or(false) || input.profile_gradient.is_some();
    let target_profile_gradient = if input.clear_profile_gradient.unwrap_or(false) {
        None
    } else if let Some(grad) = &input.profile_gradient {
        let g = grad.trim();
        if g.is_empty() || g == "none" {
            None
        } else {
            Some(g.to_string())
        }
    } else {
        old_gradient
    };

    let target_username = if let Some(un) = &input.username {
        let u = un.trim().to_lowercase();
        if u.len() < 3 || u.len() > 32 || !u.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return Err(VeilError::InvalidInput("Kullanıcı adı 3-32 karakter olmalı (harf, rakam, _, -)".into()));
        }
        // Unique check if changed
        if u != old_username.to_lowercase() && config::configured("VEILANON_SUPABASE_URL") {
            if let Ok(users) = select_authenticated::<serde_json::Value>(
                &state,
                "users",
                &format!("username=eq.{}", u),
                None,
                Some(10),
            ).await {
                for row in users {
                    if let Some(owner_id) = row.get("id").and_then(|v| v.as_str()) {
                        if owner_id != identity_id.to_string() {
                            return Err(VeilError::InvalidInput("Bu kullanıcı adı başka bir kullanıcı tarafından alınmış".into()));
                        }
                    }
                }
            }
        }
        u
    } else {
        old_username.clone()
    };

    let username_changed = target_username != old_username;

    // The keystore caches the recovery entropy while unlocked; the Auth
    // password is HKDF(username || entropy), so renaming needs it to keep the
    // account credentials derivable on the next launch.
    let mut rename_entropy: Option<[u8; 24]> = None;
    if username_changed && config::configured("VEILANON_SUPABASE_URL") {
        let entropy = state.keystore.recovery_entropy().ok_or_else(|| {
            VeilError::InvalidInput(
                "Kullanıcı adını değiştirmek için oturumu parolanızla yeniden açmanız gerekiyor."
                    .into(),
            )
        })?;
        update_remote_auth_identity(&state, &old_username, &target_username, &entropy).await?;

        // `public.users.username` is the authoritative uniqueness constraint
        // for discovery; a rename that only reached Auth would leave other
        // clients on the old handle. Require this mirror to land too, or roll
        // the Auth email/password back so both sides stay on the old name.
        let mirrored = {
            let api = state.network.read().await.api_snapshot();
            upsert_remote_user_resilient(
                &api,
                &identity_id,
                &target_username,
                display_name,
                target_avatar.as_deref(),
                target_banner.as_deref(),
                input.bio.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                input
                    .custom_status
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            )
            .await
        };
        if let Err(e) = mirrored {
            warn!(
                "Username rename could not be mirrored to public.users ({}); rolling back Auth change",
                e
            );
            let _ = update_remote_auth_identity(&state, &target_username, &old_username, &entropy).await;
            return Err(VeilError::Network(
                "Kullanıcı adı sunucuya yazılamadı; lütfen tekrar deneyin.".into(),
            ));
        }
        rename_entropy = Some(entropy);
    }

    let (total_game_seconds, total_music_seconds, prev_show_badges) = {
        let db = state.db.read().await;
        db.get_local_activity_badges(&identity_id).unwrap_or((0, 0, true))
    };
    let (unique_games_count, unique_artists_count) = {
        let db = state.db.read().await;
        db.get_local_activity_discovery_counts(&identity_id).unwrap_or((0, 0))
    };
    let explicit_badges_change = input.show_activity_badges.is_some();
    let target_show_badges = input.show_activity_badges.unwrap_or(prev_show_badges);

    let db_result: VeilResult<()> = async {
        let db = state.db.read().await;
        db.update_local_identity(&identity_id, display_name, target_avatar.as_deref())?;
        if username_changed {
            db.set_local_identity_username(&identity_id, &target_username)?;
        }
        db.set_local_identity_banner(&identity_id, target_banner.as_deref())?;
        db.set_local_identity_gradient(&identity_id, target_profile_gradient.as_deref())?;
        let _ = db.set_user_profile_gradient(&identity_id, target_profile_gradient.as_deref());
        if explicit_badges_change {
            db.set_local_show_activity_badges(&identity_id, target_show_badges)?;
        }
        if let Some(cs) = &input.custom_status {
            let clean_cs = cs.trim();
            let cs_opt = if clean_cs.is_empty() { None } else { Some(clean_cs) };
            db.update_custom_status(&identity_id, cs_opt)?;
        }
        // "Hakkımda" metni yerel profilde şifreli saklanır (DB anahtarıyla).
        if let Some(bio) = &input.bio {
            db.update_local_bio(&identity_id, Some(bio.trim()))?;
            let db_key = state.get_db_key().await.ok_or(VeilError::Unauthenticated)?;
            let (ct, nonce) = crate::crypto::encrypt_aes_gcm(&db_key, bio.as_bytes())?;
            let mut payload = ct;
            payload.extend_from_slice(&nonce);
            db.update_profile_bio(&identity_id, Some(&B64.encode(&payload)))?;
        }
        Ok(())
    }
    .await;

    if let Err(err) = db_result {
        // Auth email/password were already rotated. Put them back so a failed
        // local write never leaves the account unreachable on the next launch.
        if let Some(entropy) = rename_entropy {
            let _ = update_remote_auth_identity(&state, &target_username, &old_username, &entropy).await;
        }
        return Err(err);
    }

    {
        let mut guard = state.identity.write().await;
        if let Some(identity) = guard.as_mut() {
            identity.display_name = display_name.to_string();
            identity.username = target_username.clone();
            identity.avatar_hash = target_avatar.clone();
            identity.banner_hash = target_banner.clone();
            identity.profile_gradient = target_profile_gradient.clone();
            identity.show_activity_badges = target_show_badges;
        }
    }

    // Mirror the updated profile to the control plane so friends on other
    // devices see the new name. Release `network` lock before `.await` and roll
    // back local mutations if remote persistence fails.
    if config::configured("VEILANON_SUPABASE_URL") {
        let api = state.network.read().await.api_snapshot();
        let mut payload = serde_json::json!({
            "id": identity_id.to_string(),
            "username": target_username,
            "display_name": display_name,
            "avatar_hash": target_avatar.as_deref(),
            "banner_hash": target_banner.as_deref(),
            "profile_gradient": target_profile_gradient.as_deref(),
            "show_activity_badges": target_show_badges,
        });
        if let Some(ref cs) = input.custom_status {
            let clean_cs = cs.trim();
            if clean_cs.is_empty() {
                payload["custom_status"] = serde_json::Value::Null;
            } else {
                payload["custom_status"] = serde_json::json!(clean_cs);
            }
        }
        if let Some(ref b) = input.bio {
            payload["bio"] = serde_json::json!(b.trim());
        }
        let upsert_res = match api.upsert("users", &payload, "id").await {
            Ok(()) => Ok(()),
            Err(err) => {
                if !explicit_gradient_change && !explicit_badges_change {
                    // Pre-migration Supabase deployments without `profile_gradient` /
                    // `show_activity_badges` must still allow core profile edits.
                    if let Some(obj) = payload.as_object_mut() {
                        obj.remove("profile_gradient");
                        obj.remove("show_activity_badges");
                    }
                    api.upsert("users", &payload, "id").await
                } else {
                    Err(err)
                }
            }
        };
        if let Err(err) = upsert_res {
            tracing::warn!("profile remote upsert failed: {err}");
            {
                let db = state.db.read().await;
                let _ = db.update_local_identity(
                    &identity_id,
                    &old_display_name,
                    old_avatar_rollback.as_deref(),
                );
                if username_changed {
                    let _ = db.set_local_identity_username(&identity_id, &old_username);
                }
                let _ = db.set_local_identity_banner(&identity_id, old_banner_rollback.as_deref());
                let _ = db.set_local_identity_gradient(&identity_id, old_gradient_rollback.as_deref());
                let _ = db.set_user_profile_gradient(&identity_id, old_gradient_rollback.as_deref());
                if explicit_badges_change {
                    let _ = db.set_local_show_activity_badges(&identity_id, prev_show_badges);
                }
            }
            if let Some(entropy) = rename_entropy {
                let _ = update_remote_auth_identity(&state, &target_username, &old_username, &entropy).await;
            }
            {
                let mut guard = state.identity.write().await;
                if let Some(identity) = guard.as_mut() {
                    identity.display_name = old_display_name;
                    identity.username = old_username;
                    identity.avatar_hash = old_avatar_rollback;
                    identity.banner_hash = old_banner_rollback;
                    identity.profile_gradient = old_gradient_rollback;
                    identity.show_activity_badges = prev_show_badges;
                }
            }
            return Err(err);
        }

        if let Some(ref cs) = input.custom_status {
            let clean_cs = cs.trim();
            let pres_payload = if clean_cs.is_empty() {
                serde_json::json!({
                    "user_id": identity_id.to_string(),
                    "custom_status": serde_json::Value::Null,
                })
            } else {
                serde_json::json!({
                    "user_id": identity_id.to_string(),
                    "custom_status": clean_cs,
                })
            };
            let _ = api.upsert("presence", &pres_payload, "user_id").await;
        }
    }

    super::saved_accounts::sync_profile(
        state.inner(),
        &identity_id.to_string(),
        &old_username,
        &target_username,
        display_name,
        target_avatar.as_deref(),
        target_profile_gradient.as_deref(),
    )
    .await;

    let _ = state.app.emit(
        "user:updated",
        serde_json::json!({
            "userId": identity_id.to_string(),
            "profile_gradient": target_profile_gradient.as_deref(),
            "show_activity_badges": target_show_badges,
        }),
    );
    let _ = state.app.emit(
        "veilanon:activity-badges-updated",
        serde_json::json!({
            "userId": identity_id.to_string(),
            "totalGameSeconds": total_game_seconds,
            "totalMusicSeconds": total_music_seconds,
            "showActivityBadges": target_show_badges,
            "uniqueGamesCount": unique_games_count,
            "uniqueArtistsCount": unique_artists_count,
        }),
    );
    let _ = state.app.emit("presence:changed", serde_json::json!({ "userId": identity_id.to_string() }));
    info!("Profile updated");
    Ok(())
}

/// Rewrite the deterministic GoTrue identity after a local username change.
///
/// The email (`<username>@user.veilanon.internal`) and the derived password are
/// exactly what the next `load_identity` will use. The request borrows the
/// user's own session (APIs: `PUT /auth/v1/user`), which is refreshed through
/// the single-flight gate first because the in-memory access token is private
/// to `ApiClient`.
///
/// Returns `Err` when GoTrue did not actually apply the new email (e.g. email
/// confirmation is enabled). In that case the old password is restored and the
/// caller must not rename locally.
async fn update_remote_auth_identity(
    state: &AppState,
    old_username: &str,
    new_username: &str,
    recovery_entropy: &[u8; 24],
) -> VeilResult<()> {
    let base_url = config::var("VEILANON_SUPABASE_URL").unwrap_or_default();
    let anon_key = config::var("VEILANON_SUPABASE_ANON_KEY").unwrap_or_default();
    if base_url.trim().is_empty() || anon_key.trim().is_empty() {
        return Err(VeilError::NotConfigured(
            "Sunucu bağlantısı yapılandırılmamış.".into(),
        ));
    }
    let base_url = base_url.trim_end_matches('/').to_string();

    let identity = state
        .get_or_restore_identity()
        .await
        .ok_or(VeilError::Unauthenticated)?;

    // Always rotate under the gate for this call: we need the raw access token
    // and `ApiClient` never exposes it. This is one refresh per rename.
    let auth = match refresh_session_shared(
        Some(identity.id),
        &state.db,
        &state.db_key,
        &state.network,
        &state.supabase_refresh_token,
        true,
    )
    .await
    {
        RefreshOutcome::Refreshed(auth) => auth,
        _ => {
            return Err(VeilError::Network(
                "Oturum yenilenemedi; kullanıcı adı değiştirilemedi.".into(),
            ))
        }
    };

    let proxy = state
        .network
        .read()
        .await
        .api
        .get_active_proxy()
        .map(str::to_string);
    let client = crate::network::ApiClient::build_http_client(proxy.as_deref())?;

    let access_token = auth.access_token;
    let new_email = auth_email_for(new_username);
    let new_password = crate::crypto::derive_identity_bundle_from_recovery(
        new_username,
        recovery_entropy,
    )?
    .2;

    let resp = gotrue_update_user(
        &client,
        &base_url,
        &anon_key,
        &access_token,
        &serde_json::json!({
            "email": new_email,
            "password": new_password,
        }),
    )
    .await?;

    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        // Never log the body (it can echo account data); the status is enough.
        warn!("GoTrue username update rejected with status {}", status);
        return Err(match status.as_u16() {
            400 => VeilError::InvalidInput(
                "Kullanıcı adı sunucuda güncellenemedi; lütfen tekrar deneyin.".into(),
            ),
            401 => VeilError::Unauthenticated,
            403 => VeilError::PermissionDenied,
            429 => VeilError::RateLimitError,
            code => VeilError::ServerError { code },
        });
    }

    let applied = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v.get("email").and_then(|e| e.as_str()).map(|e| e.eq_ignore_ascii_case(&new_email)))
        .unwrap_or(false);
    if !applied {
        // Email confirmation is enabled: GoTrue accepted the request but the
        // address is still pending. The password may have changed, so restore
        // the old one to keep the account usable with the old username.
        warn!("GoTrue did not apply the new email (confirmation required); restoring old password");
        let old_password = crate::crypto::derive_identity_bundle_from_recovery(
            old_username,
            recovery_entropy,
        )?
        .2;
        let _ = gotrue_update_user(
            &client,
            &base_url,
            &anon_key,
            &access_token,
            &serde_json::json!({ "password": old_password }),
        )
        .await;
        return Err(VeilError::InvalidInput(
            "Kullanıcı adı değişikliği e-posta doğrulaması gerektiriyor; bu cihazda uygulanamıyor."
                .into(),
        ));
    }

    debug!("Supabase Auth identity renamed for {}", new_username);
    Ok(())
}

/// `PUT /auth/v1/user` against GoTrue using the user's own Bearer session.
async fn gotrue_update_user(
    client: &reqwest::Client,
    base_url: &str,
    anon_key: &str,
    access_token: &str,
    body: &serde_json::Value,
) -> VeilResult<reqwest::Response> {
    let client = client.clone();
    let url = format!("{}/auth/v1/user", base_url);
    let anon_key = anon_key.to_string();
    let access_token = access_token.to_string();
    let body = body.clone();
    let resp = client
        .put(&url)
        .header("apikey", &anon_key)
        .header("Authorization", format!("Bearer {}", access_token))
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await?;
    Ok(resp)
}

/// Check if a username is available globally (unique check)
#[tauri::command]
pub async fn check_username_available(
    username: String,
    state: State<'_, AppState>,
) -> Result<bool, VeilError> {
    let u = username.trim().to_lowercase();
    if u.len() < 3 || u.len() > 32 || !u.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Ok(false);
    }

    let my_info = {
        let guard = state.get_or_restore_identity().await;
        guard.map(|id| (id.id.to_string(), id.username.to_lowercase()))
    };

    if let Some((_, current_un)) = &my_info {
        if current_un == &u {
            return Ok(true);
        }
    }

    if config::configured("VEILANON_SUPABASE_URL") {
        let api = state.network.read().await.api_snapshot();
        if let Ok(users) = api.select::<serde_json::Value>(
            "users",
            &format!("username=eq.{}", super::spaces::encode_postgrest_value(&u)),
            None,
            Some(10),
        ).await {
            for row in users {
                if let Some(owner_id) = row.get("id").and_then(|v| v.as_str()) {
                    if let Some((my_id, _)) = &my_info {
                        if owner_id == my_id {
                            continue;
                        }
                    }
                    return Ok(false);
                }
            }
        }
    }

    Ok(true)
}

/// Load existing identity from keychain
#[tauri::command]
pub async fn load_identity(
    passphrase: String,
    state: State<'_, AppState>,
) -> Result<IdentityResponse, VeilError> {
    debug!("load_identity: attempts check");
    check_attempts(&state)?;

    debug!("load_identity: loading keys");
    let loaded_keys = {
        let ks = state.keystore.clone();
        let pass = passphrase.clone();
        tokio::task::spawn_blocking(move || ks.load_keys(&pass))
            .await
            .map_err(|_| VeilError::KeyDerivationError)?
    };
    let keys = match loaded_keys {
        Ok(keys) => keys,
        Err(_) => {
            // Deterministik HKDF yedeği: Cihaz tuzu/anahtarlık değişmiş veya hesap başka cihazda oluşturulmuş olsa bile,
            // yerel veritabanındaki kullanıcı adı ve açık anahtarla eşleşiyorsa parolanın doğruluğunu teyit et ve anahtarları yükle.
            let un_opt: Option<(String, String)> = {
                let db = state.db.read().await;
                db.query_row(
                    "SELECT username, dh_public_key FROM local_identity LIMIT 1",
                    [],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                ).ok().or_else(|| {
                    db.query_row(
                        "SELECT username, dh_public_key FROM user_profiles LIMIT 1",
                        [],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                    ).ok()
                })
            };

            let fallback_bundle = if let Some((un, stored_pub_key)) = un_opt {
                let clean_un = un.trim().to_lowercase();
                let pass = passphrase.clone();
                let ks = state.keystore.clone();
                tokio::task::spawn_blocking(move || {
                    if let Ok((dev, db_k, rec_entropy, _)) = crate::crypto::derive_identity_bundle(&clean_un, &pass) {
                        if let Ok(pub_id) = dev.public_identity() {
                            if pub_id.dh_public_key == stored_pub_key {
                                let (dh_p, sign_p) = dev.export_private_bytes();
                                let bundle = DecryptedKeyBundle {
                                    dh_private: dh_p,
                                    signing_private: sign_p,
                                    db_key: db_k,
                                    recovery_entropy: rec_entropy,
                                };
                                let _ = ks.save_keys(&pass, &bundle);
                                return Some(bundle);
                            }
                        }
                    }
                    None
                })
                .await
                .ok()
                .flatten()
            } else {
                None
            };

            if let Some(bundle) = fallback_bundle {
                bundle
            } else {
                record_failure(&state);
                return Err(VeilError::InvalidPassphrase);
            }
        }
    };
    reset_attempts(&state);

    debug!("load_identity: setting db key");
    // Keep the DB key in memory for column encryption; bundle zeroizes on drop
    state.set_db_key(keys.db_key).await;

    debug!("load_identity: rebuilding device identity");
    // Reconstruct identity from stored keys
    let device_identity = DeviceIdentity::from_bytes(keys.dh_private, keys.signing_private);
    let public = device_identity.public_identity()?;
    let device_id = Uuid::new_v4();

    debug!("load_identity: reading identity row");
    // Load identity record from DB (rebuilds a stable row if it went missing).
    let db = state.db.read().await;
    let (id, mut username, mut display_name, mut avatar_hash, mut banner_hash, mut profile_gradient, device_id) =
        load_or_rebuild_identity_row(&db, &public, &device_id)?;
    drop(db);

    // Supabase sunucu doğrulaması: hesap sunucuda hâlâ var mı?
    if config::configured("VEILANON_SUPABASE_URL") {
        let clean_user = username.trim().to_lowercase();
        let auth_email = auth_email_for(&clean_user);

        // The Auth password is HKDF(username || recovery entropy) using the
        // entropy stored in the keystore — never the passphrase directly.
        // Deriving from the passphrase after a username change would produce a
        // different bundle and be rejected on every launch.
        let mut auth_password = crate::crypto::derive_identity_bundle_from_recovery(
            &clean_user,
            &keys.recovery_entropy,
        )?
        .2;

        let mut auth_check = {
            let api = state.network.read().await.api_snapshot();
            tokio::time::timeout(
                std::time::Duration::from_secs(6),
                api.sign_in_with_password(&auth_email, &auth_password),
            )
            .await
        };

        // Legacy accounts whose keystore entropy does not match the password
        // the server knows: retry once with the passphrase-derived secret.
        if matches!(&auth_check, Ok(Err(VeilError::InvalidInput(_)))) {
            if let Ok((_, _, _, legacy_password)) =
                crate::crypto::derive_identity_bundle(&clean_user, &passphrase)
            {
                if legacy_password != auth_password {
                    auth_password = legacy_password;
                    let api = state.network.read().await.api_snapshot();
                    auth_check = tokio::time::timeout(
                        std::time::Duration::from_secs(6),
                        api.sign_in_with_password(&auth_email, &auth_password),
                    )
                    .await;
                }
            }
        }

        match auth_check {
            Ok(Ok(auth)) => {
                bump_auth_session_gen();
                {
                    let mut network = state.network.write().await;
                    network.api.set_access_token(auth.access_token.clone());
                    network.realtime.set_token(Some(auth.access_token));
                    network.realtime.force_reconnect();
                    *state.supabase_refresh_token.write().await = Some(auth.refresh_token.clone());
                }
                let db_key = state.get_db_key().await;
                let db = state.db.read().await;
                let _ = db.save_supabase_refresh_token(&id, &auth.refresh_token, db_key.as_ref());
                drop(db);

                // Başka cihazda güncellenen profil alanlarını (avatar/banner/ad) çek ve yerel DB'ye yansıt.
                let remote = select_authenticated::<serde_json::Value>(
                    &state,
                    "users",
                    &format!("id=eq.{}", id),
                    None,
                    Some(1),
                )
                .await
                .unwrap_or_default();
                if let Some(row) = remote.first() {
                    // Auth email/password are derived from the LOCAL username.
                    // A remote username that differs is either a stale mirror
                    // of this device's rename or a cross-device rename whose
                    // credentials cannot be derived here; adopting it would
                    // break the next sign-in.
                    let ru = row.get("username").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).filter(|s| s.eq_ignore_ascii_case(&username)).map(str::to_string);
                    let rd = row.get("display_name").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
                    let ra = row.get("avatar_hash").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
                    let rb = row.get("banner_hash").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
                    let has_grad = row.get("profile_gradient").is_some();
                    let rg = row
                        .get("profile_gradient")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty() && *s != "none")
                        .map(str::to_string);
                    let (r_game, r_music, r_show_badges) = extract_user_badge_fields(row);
                    let (r_ug, r_ua) = extract_user_discovery_counts(row);
                    if r_game.is_some()
                        || r_music.is_some()
                        || r_show_badges.is_some()
                        || r_ug.is_some()
                        || r_ua.is_some()
                    {
                        let (merged_g, merged_m, merged_ug, merged_ua) = {
                            let db = state.db.read().await;
                            let (mg, mm) = db
                                .merge_local_activity_totals(
                                    &id,
                                    r_game.unwrap_or(0),
                                    r_music.unwrap_or(0),
                                )
                                .unwrap_or((r_game.unwrap_or(0), r_music.unwrap_or(0)));
                            let _ = db.sync_local_discovery_counts(&id);
                            let (mug, mua) = db
                                .merge_local_activity_discovery_counts(
                                    &id,
                                    r_ug.unwrap_or(0),
                                    r_ua.unwrap_or(0),
                                )
                                .unwrap_or((r_ug.unwrap_or(0), r_ua.unwrap_or(0)));
                            if let Some(show) = r_show_badges {
                                let _ = db.set_local_show_activity_badges(&id, show);
                            }
                            (mg, mm, mug, mua)
                        };
                        super::activity::record_badge_remote_baseline(
                            r_game.unwrap_or(0),
                            r_music.unwrap_or(0),
                        );
                        if merged_g > r_game.unwrap_or(0)
                            || merged_m > r_music.unwrap_or(0)
                            || merged_ug > r_ug.unwrap_or(0)
                            || merged_ua > r_ua.unwrap_or(0)
                        {
                            let app_for_sync = state.app.clone();
                            tokio::spawn(async move {
                                if let Some(st) = app_for_sync.try_state::<AppState>() {
                                    let _ = super::activity::sync_user_activity_badges_remote(
                                        st.inner(),
                                        &id,
                                        merged_g,
                                        merged_m,
                                        merged_ug,
                                        merged_ua,
                                    )
                                    .await;
                                }
                            });
                        }
                    }
                    if ru.is_some() || rd.is_some() || ra.is_some() || rb.is_some() || has_grad {
                        let ru = ru.unwrap_or_else(|| username.clone());
                        let rd = rd.unwrap_or_else(|| display_name.clone());
                        let ra = ra.or_else(|| avatar_hash.clone());
                        // A remote banner this device cannot render (bytes missing
                        // locally and in storage) must not replace a working one.
                        let rb = adopt_remote_banner(&state, banner_hash.clone(), rb.clone()).await;
                        let next_grad = if has_grad { rg } else { profile_gradient.clone() };
                        username = ru;
                        display_name = rd;
                        avatar_hash = ra;
                        banner_hash = rb;
                        profile_gradient = next_grad;
                        let db = state.db.read().await;
                        let _ = db.execute(
                            "UPDATE local_identity SET username=?1, display_name=?2, avatar_hash=?3, banner_hash=?4, profile_gradient=?5 WHERE id=?6",
                            rusqlite::params![username, display_name, avatar_hash, banner_hash, profile_gradient, id.to_string()],
                        );
                        let _ = db.upsert_profile(&id, &username, &display_name, avatar_hash.as_deref(), None, None, banner_hash.as_deref(), None, None);
                        if has_grad {
                            let _ = db.set_user_profile_gradient(&id, profile_gradient.as_deref());
                        }
                    }
                } else {
                    // public.users satırı eksikse hemen oluştur (arkadaş aramalarında bulunabilsin)
                    let api = state.network.read().await.api_snapshot();
                    let _ = upsert_remote_user_resilient(
                        &api,
                        &id,
                        &username,
                        &display_name,
                        avatar_hash.as_deref(),
                        banner_hash.as_deref(),
                        None,
                        None,
                    )
                    .await;
                }
            }
            Ok(Err(e)) => {
                // Only a positive deletion signal may destroy local key
                // material. 400 (wrong/rotated credentials, rate limit) and
                // 401/403 (expired token) do NOT prove the account is gone —
                // wiping on them erased the keystore + local DB after a
                // username change.
                if account_deletion_confirmed(&e) {
                    warn!(
                        "load_identity: Supabase Auth reports account {} as deleted (404), wiping stale local data",
                        username
                    );
                    let _ = state.keystore.clear_auto_unlock();
                    let _ = state.keystore.delete_keys();
                    state.set_signed_out(true);
                    state.clear_db_key().await;
                    *state.identity.write().await = None;
                    *state.device_identity.write().await = None;
                    state.network.write().await.api.clear_token();
                    SESSION_REFRESH.forget_access_token();
                    {
                        let db = state.db.read().await;
                        let _ = db.wipe_user_tables();
                    }
                    return Err(VeilError::IdentityNotFound);
                }
                warn!(
                    "load_identity: server sign-in check rejected ({:?}), keeping local verified identity for {}",
                    e, username
                );
            }
            Err(_) => {
                // Zaman aşımı / çevrimdışı: yerel modda devam et
                warn!("load_identity: server check timed out, proceeding in offline mode for {}", username);
            }
        }
    }

    let (total_game_seconds, total_music_seconds, show_activity_badges) = {
        let db = state.db.read().await;
        db.get_local_activity_badges(&id).unwrap_or((0, 0, true))
    };
    let (unique_games_count, unique_artists_count) = {
        let db = state.db.read().await;
        db.get_local_activity_discovery_counts(&id).unwrap_or((0, 0))
    };

    debug!("load_identity: setting identity state");
    let identity = crate::models::user::Identity {
        id,
        username: username.clone(),
        display_name: display_name.clone(),
        avatar_hash: avatar_hash.clone(),
        banner_hash: banner_hash.clone(),
        profile_gradient: profile_gradient.clone(),
        total_game_seconds,
        total_music_seconds,
        show_activity_badges,
        unique_games_count,
        unique_artists_count,
        identity_key_public: public.dh_public_key.clone(),
        signing_key_public: public.signing_public_key.clone(),
        created_at: chrono::Utc::now(),
        device_id,
    };
    state.set_signed_out(false);
    *state.identity.write().await = Some(identity);
    *state.device_identity.write().await = Some(device_identity);

    debug!("load_identity: binding control plane in background");
    let id_arc = state.identity.clone();
    let db_arc = state.db.clone();
    let db_key_arc = state.db_key.clone();
    let net_arc = state.network.clone();
    let tok_arc = state.supabase_refresh_token.clone();
    tokio::spawn(async move {
        bind_control_plane_handles(id_arc, db_arc, db_key_arc, net_arc, tok_arc).await;
    });

    info!("Identity loaded for user: {}", username);

    let custom_status = {
        let db = state.db.read().await;
        db.query_row(
            "SELECT custom_status FROM local_identity WHERE id = ?1",
            rusqlite::params![id.to_string()],
            |r| r.get::<_, Option<String>>(0),
        ).ok().flatten()
    };

    Ok(IdentityResponse {
        id: id.to_string(),
        username,
        display_name,
        avatar_hash,
        banner_hash,
        profile_gradient,
        total_game_seconds,
        total_music_seconds,
        show_activity_badges,
        unique_games_count,
        unique_artists_count,
        device_id: device_id.to_string(),
        public_key: public,
        recovery_code: None,
        custom_status,
    })
}

/// Attempt to auto-unlock the identity using the saved OS keychain token.
#[tauri::command]
pub async fn try_auto_unlock(state: State<'_, AppState>) -> Result<Option<IdentityResponse>, VeilError> {
    let saved_pass = {
        let ks = state.keystore.clone();
        tokio::task::spawn_blocking(move || ks.load_auto_unlock())
            .await
            .ok()
            .flatten()
    };
    if let Some(passphrase) = saved_pass {
        debug!("try_auto_unlock: found saved passphrase in OS keychain, attempting unlock");
        match load_identity(passphrase, state.clone()).await {
            Ok(resp) => Ok(Some(resp)),
            Err(e) => {
                warn!("try_auto_unlock: failed to unlock with saved token: {:?}", e);
                // Only clear the stale auto-unlock token; NEVER delete local
                // `identity_keys` / `kdf_salt.bin` so the user can still unlock
                // manually with their passphrase.
                let ks = state.keystore.clone();
                let _ = tokio::task::spawn_blocking(move || ks.clear_auto_unlock()).await;
                Ok(None)
            }
        }
    } else {
        Ok(None)
    }
}

/// Enable or disable auto-unlock by saving/clearing the session passphrase in the OS keychain.
#[tauri::command]
pub async fn set_auto_unlock(
    enabled: bool,
    passphrase: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    if enabled {
        let pass = passphrase.ok_or_else(|| VeilError::InvalidInput("Passphrase required to enable auto-unlock".into()))?;
        // Verify passphrase and persist auto-unlock off the async executor
        let ks = state.keystore.clone();
        tokio::task::spawn_blocking(move || -> Result<(), VeilError> {
            let _ = ks.load_keys(&pass)?;
            ks.save_auto_unlock(&pass)?;
            Ok(())
        })
        .await
        .map_err(|_| VeilError::KeyDerivationError)??;
        info!("Auto-unlock enabled and saved");
    } else {
        let ks = state.keystore.clone();
        tokio::task::spawn_blocking(move || ks.clear_auto_unlock())
            .await
            .map_err(|_| VeilError::KeyDerivationError)??;
        info!("Auto-unlock disabled and cleared");
    }
    Ok(())
}

/// Check whether auto-unlock is configured on this device.
#[tauri::command]
pub async fn has_auto_unlock(state: State<'_, AppState>) -> Result<bool, VeilError> {
    Ok(state.keystore.has_auto_unlock())
}

/// Recover an identity with the recovery code and set a NEW passphrase.
/// Supports both local keychain recovery and cross-device recovery with username.
#[tauri::command]
pub async fn recover_identity(
    recovery_code: String,
    new_passphrase: String,
    username: Option<String>,
    state: State<'_, AppState>,
) -> Result<IdentityResponse, VeilError> {
    check_attempts(&state)?;

    if new_passphrase.len() < 8 {
        return Err(VeilError::InvalidInput("Yeni parola en az 8 karakter olmalıdır.".into()));
    }

    let supplied = parse_recovery_code(&recovery_code)?;
    if supplied.len() != 24 {
        return Err(VeilError::InvalidRecoveryCode);
    }
    let mut entropy = [0u8; 24];
    entropy.copy_from_slice(&supplied);

    // Supabase Auth user id (auth.uid()) proven by the recovery sign-in. The
    // local identity MUST adopt it: RLS policies compare every row's user_id
    // with auth.uid(), so a locally-minted UUID gets 403/empty results.
    let mut authenticated_user_id: Option<Uuid> = None;

    let (keys, new_recovery_code) = if let Some(un) = &username {
        let clean_un = un.trim().to_lowercase();
        if clean_un.len() < 2 || clean_un.len() > 32 {
            return Err(VeilError::InvalidInput("Kullanıcı adı 2 ile 32 karakter arasında olmalıdır.".into()));
        }

        if config::configured("VEILANON_SUPABASE_URL") {
            let (_dev_id, _db_key, auth_password) = {
                let u = clean_un.clone();
                let ent = entropy;
                tokio::task::spawn_blocking(move || {
                    crate::crypto::derive_identity_bundle_from_recovery(&u, &ent)
                })
                .await
                .map_err(|_| VeilError::KeyDerivationError)??
            };

            let auth_email = auth_email_for(&clean_un);
            let auth_res = {
                let api = state.network.read().await.api_snapshot();
                tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    api.sign_in_with_password(&auth_email, &auth_password),
                )
                .await
            };

            match auth_res {
                Ok(Ok(auth)) => {
                    bump_auth_session_gen();
                    authenticated_user_id = Uuid::parse_str(&auth.user.id).ok();
                    let mut network = state.network.write().await;
                    network.api.set_access_token(auth.access_token.clone());
                    network.realtime.set_token(Some(auth.access_token));
                    network.realtime.force_reconnect();
                    *state.supabase_refresh_token.write().await = Some(auth.refresh_token);
                }
                _ => {
                    record_failure(&state);
                    return Err(VeilError::InvalidInput(
                        "Kurtarma kodu veya kullanıcı adı hatalı. Lütfen bilgilerinizi kontrol edip tekrar deneyin.".into(),
                    ));
                }
            }

            // Derive the NEW identity bundle from the new passphrase off the async executor
            let (new_dev, new_db_k, new_rec_entropy, new_auth_password) = {
                let u = clean_un.clone();
                let p = new_passphrase.clone();
                tokio::task::spawn_blocking(move || crate::crypto::derive_identity_bundle(&u, &p))
                    .await
                    .map_err(|_| VeilError::KeyDerivationError)??
            };

            // Update GoTrue password on Supabase with the new auth password so cross-device login works
            let api = state.network.read().await.api_snapshot();
            let _ = api.update_user_password(&new_auth_password).await;

            let (dh_priv, sign_priv) = new_dev.export_private_bytes();
            let bundle = DecryptedKeyBundle {
                dh_private: dh_priv,
                signing_private: sign_priv,
                db_key: new_db_k,
                recovery_entropy: new_rec_entropy,
            };
            let bundle = {
                let ks = state.keystore.clone();
                let p = new_passphrase.clone();
                tokio::task::spawn_blocking(move || -> Result<DecryptedKeyBundle, VeilError> {
                    ks.save_keys(&p, &bundle)?;
                    Ok(bundle)
                })
                .await
                .map_err(|_| VeilError::KeyDerivationError)??
            };
            (bundle, Some(format_recovery_code(&new_rec_entropy)))
        } else if state.keystore.has_identity() {
            let k = {
                let ks = state.keystore.clone();
                let rc = recovery_code.clone();
                let np = new_passphrase.clone();
                tokio::task::spawn_blocking(move || ks.recover_keys(&rc, &np))
                    .await
                    .map_err(|_| VeilError::KeyDerivationError)??
            };
            let db = state.db.read().await;
            let local_un: Option<String> = db
                .query_row("SELECT username FROM local_identity LIMIT 1", [], |r| r.get(0))
                .ok();
            if let Some(lun) = local_un {
                if lun.to_lowercase() != clean_un {
                    record_failure(&state);
                    return Err(VeilError::InvalidInput(
                        "Girilen kurtarma kodu ve kullanıcı adı bu cihazdaki kayıtlı kimlikle uyuşmuyor.".into(),
                    ));
                }
            }
            (k, None)
        } else {
            record_failure(&state);
            return Err(VeilError::InvalidRecoveryCode);
        }
    } else if state.keystore.has_identity() {
        let recovered = {
            let ks = state.keystore.clone();
            let rc = recovery_code.clone();
            let np = new_passphrase.clone();
            tokio::task::spawn_blocking(move || ks.recover_keys(&rc, &np))
                .await
                .map_err(|_| VeilError::KeyDerivationError)?
        };
        match recovered {
            Ok(k) => (k, None),
            Err(_) => {
                record_failure(&state);
                return Err(VeilError::InvalidRecoveryCode);
            }
        }
    } else {
        record_failure(&state);
        return Err(VeilError::InvalidInput(
            "Farklı bir cihazdaki veya sıfırlanmış hesabı kurtarmak için lütfen kullanıcı adınızı girin.".into(),
        ));
    };

    reset_attempts(&state);
    // Clear any stale auto-unlock entry encrypted under the old passphrase.
    let _ = state.keystore.clear_auto_unlock();

    // Keep the DB key in memory for column encryption; bundle zeroizes on drop
    state.set_db_key(keys.db_key).await;

    // Reconstruct identity from recovered keys
    let device_identity = DeviceIdentity::from_bytes(keys.dh_private, keys.signing_private);
    let public = device_identity.public_identity()?;
    let device_id = Uuid::new_v4();

    // Clear previous user tables if recovery targets a different account on this device.
    let db = state.db.read().await;
    let switching_recovered = db
        .query_row("SELECT id, username FROM local_identity LIMIT 1", [], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .ok()
        .map(|(old_id, old_un)| {
            let id_mismatch = authenticated_user_id
                .map(|aid| aid.to_string() != old_id)
                .unwrap_or(false);
            let un_mismatch = username
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|u| !old_un.eq_ignore_ascii_case(u))
                .unwrap_or(false);
            id_mismatch || un_mismatch
        })
        .unwrap_or(false);
    if switching_recovered {
        let _ = db.wipe_user_tables();
        wipe_local_media_dirs(&state.app);
    }
    super::activity::clear_activity_caches();
    super::activity_history::reset_backfill_state();

    // Load identity record from DB (rebuilds a stable row if it went missing).
    let (mut id, un, display_name, avatar_hash, banner_hash, profile_gradient, device_id) =
        load_or_rebuild_identity_row(&db, &public, &device_id)?;
    // Cross-device recovery used to mint `stable_identity_id(dh_public)` here,
    // which never equals `auth.uid()` — every RLS-protected read/write then
    // failed with 403. Adopt the authenticated session's user id and re-link
    // the rows the rebuilt local identity already owns.
    if let Some(remote_id) = authenticated_user_id {
        if remote_id != id {
            relink_local_identity(&db, id, remote_id)?;
            info!("Recovered identity adopted authenticated user id {}", remote_id);
            id = remote_id;
        }
    }
    drop(db);

    let final_username = username
        .as_deref()
        .map(|u| u.trim().to_lowercase())
        .filter(|u| !u.is_empty())
        .unwrap_or(un);

    // Persist the recovered username: on a fresh device the rebuilt row carries
    // a placeholder (`kullanici-…`), and the next `load_identity` derives the
    // Auth email from this column.
    {
        let db = state.db.read().await;
        let _ = db.set_local_identity_username(&id, &final_username);
        let _ = db.upsert_profile(
            &id,
            &final_username,
            &display_name,
            avatar_hash.as_deref(),
            Some(&public.dh_public_key),
            Some(&public.signing_public_key),
            banner_hash.as_deref(),
            None,
            None,
        );
        // The recovery sign-in obtained a fresh refresh token; persist it under
        // the (possibly adopted) identity id so the next cold start reuses this
        // session instead of signing in again.
        if let Some(token) = state.supabase_refresh_token.read().await.clone() {
            let db_key = state.get_db_key().await;
            let _ = db.save_supabase_refresh_token(&id, &token, db_key.as_ref());
        }
    }

    let (total_game_seconds, total_music_seconds, show_activity_badges) = {
        let db = state.db.read().await;
        db.get_local_activity_badges(&id).unwrap_or((0, 0, true))
    };
    let (unique_games_count, unique_artists_count) = {
        let db = state.db.read().await;
        db.get_local_activity_discovery_counts(&id).unwrap_or((0, 0))
    };

    let identity = crate::models::user::Identity {
        id,
        username: final_username.clone(),
        display_name: display_name.clone(),
        avatar_hash: avatar_hash.clone(),
        banner_hash: banner_hash.clone(),
        profile_gradient: profile_gradient.clone(),
        total_game_seconds,
        total_music_seconds,
        show_activity_badges,
        unique_games_count,
        unique_artists_count,
        identity_key_public: public.dh_public_key.clone(),
        signing_key_public: public.signing_public_key.clone(),
        created_at: chrono::Utc::now(),
        device_id,
    };
    state.set_signed_out(false);
    *state.identity.write().await = Some(identity);
    *state.device_identity.write().await = Some(device_identity);

    let id_arc = state.identity.clone();
    let db_arc = state.db.clone();
    let db_key_arc = state.db_key.clone();
    let net_arc = state.network.clone();
    let tok_arc = state.supabase_refresh_token.clone();
    tokio::spawn(async move {
        bind_control_plane_handles(id_arc, db_arc, db_key_arc, net_arc, tok_arc).await;
    });

    info!("Identity recovered for user: {}", final_username);

    Ok(IdentityResponse {
        id: id.to_string(),
        username: final_username,
        display_name,
        avatar_hash,
        banner_hash,
        profile_gradient,
        total_game_seconds,
        total_music_seconds,
        show_activity_badges,
        unique_games_count,
        unique_artists_count,
        device_id: device_id.to_string(),
        public_key: public,
        recovery_code: new_recovery_code,
        custom_status: None,
    })
}

// ── Control plane binding & resilient session/profile helpers ───────────────

pub(crate) fn extract_user_badge_fields(row: &serde_json::Value) -> (Option<i64>, Option<i64>, Option<bool>) {
    let g = row
        .get("total_game_seconds")
        .or_else(|| row.get("totalGameSeconds"))
        .and_then(|v| v.as_i64())
        .map(|v| v.max(0));
    let m = row
        .get("total_music_seconds")
        .or_else(|| row.get("totalMusicSeconds"))
        .and_then(|v| v.as_i64())
        .map(|v| v.max(0));
    let show = row
        .get("show_activity_badges")
        .or_else(|| row.get("showActivityBadges"))
        .and_then(|v| v.as_bool());
    (g, m, show)
}

pub(crate) fn extract_user_discovery_counts(row: &serde_json::Value) -> (Option<i64>, Option<i64>) {
    let ug = row
        .get("unique_games_count")
        .or_else(|| row.get("uniqueGamesCount"))
        .and_then(|v| v.as_i64())
        .map(|v| v.max(0));
    let ua = row
        .get("unique_artists_count")
        .or_else(|| row.get("uniqueArtistsCount"))
        .and_then(|v| v.as_i64())
        .map(|v| v.max(0));
    (ug, ua)
}

/// Upsert a user's `public.users` row resiliently.
/// Only includes optional columns when non-empty (avoiding NOT NULL violations on
/// older schemas) and falls back to the minimal `{ id, username, display_name }`
/// payload if extended columns (`banner_hash`, `bio`, `custom_status`) fail.
pub(crate) async fn upsert_remote_user_resilient(
    api: &crate::network::ApiClient,
    id: &Uuid,
    username: &str,
    display_name: &str,
    avatar_hash: Option<&str>,
    banner_hash: Option<&str>,
    bio: Option<&str>,
    custom_status: Option<&str>,
) -> VeilResult<()> {
    let clean_un = username.trim().to_lowercase();
    let clean_disp = if display_name.trim().is_empty() {
        clean_un.as_str()
    } else {
        display_name.trim()
    };

    let mut payload = serde_json::json!({
        "id": id.to_string(),
        "username": clean_un,
        "display_name": clean_disp,
    });
    if let Some(v) = avatar_hash.filter(|s| !s.is_empty()) {
        payload["avatar_hash"] = serde_json::json!(v);
    }
    if let Some(v) = banner_hash.filter(|s| !s.is_empty()) {
        payload["banner_hash"] = serde_json::json!(v);
    }
    if let Some(v) = bio.filter(|s| !s.is_empty()) {
        payload["bio"] = serde_json::json!(v);
    }
    if let Some(v) = custom_status.filter(|s| !s.is_empty()) {
        payload["custom_status"] = serde_json::json!(v);
    }

    match api.upsert("users", &payload, "id").await {
        Ok(()) => Ok(()),
        Err(first_err) => {
            warn!("Extended users upsert failed ({}), retrying minimal payload", first_err);
            let minimal = serde_json::json!({
                "id": id.to_string(),
                "username": clean_un,
                "display_name": clean_disp,
            });
            match api.upsert("users", &minimal, "id").await {
                Ok(()) => Ok(()),
                Err(second_err) => {
                    warn!("Minimal users upsert also failed: {}", second_err);
                    Err(second_err)
                }
            }
        }
    }
}

/// Ensures `ApiClient` holds an authenticated Supabase JWT before sensitive
/// control-plane operations (e.g. `friends_add`, `friends_list`). If missing,
/// transparently exchanges the persisted refresh token.
pub(crate) async fn ensure_supabase_session(state: &AppState) -> bool {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return false;
    }
    if state.network.read().await.api.has_access_token() {
        return true;
    }
    force_refresh_supabase_session(state).await
}

/// Process-wide Supabase session refresh state.
struct SessionRefreshGate {
    /// Bumped after every successful refresh. A caller that waited on the gate
    /// can tell a refresh already happened and reuse its rotated token.
    epoch: AtomicU64,
    /// Serializes refresh requests: Supabase refresh tokens are single-use.
    gate: tokio::sync::Mutex<()>,
    /// Access token installed by the last successful refresh. `ApiClient`
    /// never exposes its token, and the media-download fallback needs an
    /// owned copy without holding the network lock.
    last_access_token: std::sync::Mutex<Option<String>>,
}

/// Monotonic auth-session generation counter bumped on sign-out, reset, and
/// account login/recovery so an in-flight 401 refresh can NEVER install stale
/// tokens onto a signed-out or switched session.
static AUTH_SESSION_GEN: AtomicU64 = AtomicU64::new(0);

pub(crate) fn bump_auth_session_gen() -> u64 {
    AUTH_SESSION_GEN.fetch_add(1, Ordering::SeqCst) + 1
}

pub(crate) fn current_auth_session_gen() -> u64 {
    AUTH_SESSION_GEN.load(Ordering::SeqCst)
}

pub(crate) fn should_abort_stale_refresh(captured_gen: u64, current_gen: u64) -> bool {
    captured_gen != current_gen
}

static SESSION_REFRESH: Lazy<SessionRefreshGate> = Lazy::new(|| SessionRefreshGate {
    epoch: AtomicU64::new(0),
    gate: tokio::sync::Mutex::new(()),
    last_access_token: std::sync::Mutex::new(None),
});

impl SessionRefreshGate {
    fn latest_access_token(&self) -> Option<String> {
        self.last_access_token.lock().ok().and_then(|t| t.clone())
    }

    fn remember_access_token(&self, token: &str) {
        if let Ok(mut slot) = self.last_access_token.lock() {
            *slot = Some(token.to_string());
        }
    }

    fn forget_access_token(&self) {
        if let Ok(mut slot) = self.last_access_token.lock() {
            *slot = None;
        }
    }
}

enum RefreshOutcome {
    Refreshed(AuthResponse),
    /// Another task refreshed while this caller waited; its token is installed.
    AlreadyRefreshed,
    Failed,
}

/// Single-flight refresh of the Supabase session.
///
/// Supabase rotates the refresh token on every use, so two parallel 401 paths
/// exchanging the same stored token leave one of them holding a consumed token
/// (permanent 401 until the next successful sign-in). Only one caller performs
/// the exchange; callers queued behind it observe the bumped epoch and reuse
/// the already-installed token instead of rotating again.
async fn refresh_session_shared(
    identity_id: Option<Uuid>,
    db_arc: &std::sync::Arc<tokio::sync::RwLock<crate::db::Database>>,
    db_key_arc: &std::sync::Arc<tokio::sync::RwLock<Option<[u8; 32]>>>,
    network_arc: &std::sync::Arc<tokio::sync::RwLock<crate::network::NetworkManager>>,
    refresh_token_arc: &std::sync::Arc<tokio::sync::RwLock<Option<String>>>,
    bypass_waiter_cache: bool,
) -> RefreshOutcome {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return RefreshOutcome::Failed;
    }

    let db_key = *db_key_arc.read().await;

    // Fail fast (without the gate) when there is no refresh token at all.
    let mut has_candidate = refresh_token_arc.read().await.is_some();
    if !has_candidate {
        if let Some(id) = identity_id {
            let db = db_arc.read().await;
            has_candidate = db
                .supabase_refresh_token(&id, db_key.as_ref())
                .ok()
                .flatten()
                .is_some();
        }
    }
    if !has_candidate {
        return RefreshOutcome::Failed;
    }

    let captured_gen = current_auth_session_gen();
    let seen_epoch = SESSION_REFRESH.epoch.load(Ordering::SeqCst);
    let _gate = SESSION_REFRESH.gate.lock().await;

    if should_abort_stale_refresh(captured_gen, current_auth_session_gen()) {
        debug!("Aborting queued Supabase session refresh after sign-out/account switch");
        return RefreshOutcome::Failed;
    }

    if !bypass_waiter_cache && SESSION_REFRESH.epoch.load(Ordering::SeqCst) != seen_epoch {
        return RefreshOutcome::AlreadyRefreshed;
    }

    // Re-read under the gate: the previous holder may have just rotated the
    // one-time token, so a value captured before waiting can already be dead.
    let mut refresh_token = refresh_token_arc.read().await.clone();
    if refresh_token.is_none() {
        if let Some(id) = identity_id {
            let db = db_arc.read().await;
            refresh_token = db.supabase_refresh_token(&id, db_key.as_ref()).ok().flatten();
        }
    }
    let Some(refresh_token) = refresh_token else {
        return RefreshOutcome::Failed;
    };

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(8),
        async {
            let api = network_arc.read().await.api_snapshot();
            api.refresh_access_token(&refresh_token).await
        },
    )
    .await;

    if should_abort_stale_refresh(captured_gen, current_auth_session_gen()) {
        debug!("Discarding completed Supabase session refresh after sign-out/account switch");
        return RefreshOutcome::Failed;
    }

    match result {
        Ok(Ok(auth)) => {
            SESSION_REFRESH.remember_access_token(&auth.access_token);
            {
                let mut network = network_arc.write().await;
                network.api.set_access_token(auth.access_token.clone());
                network.realtime.set_token(Some(auth.access_token.clone()));
                network.realtime.force_reconnect();
            }
            let fresh_refresh_token = auth.refresh_token.clone();
            *refresh_token_arc.write().await = Some(fresh_refresh_token.clone());
            if let Some(id) = identity_id {
                let latest_db_key = *db_key_arc.read().await;
                let db = db_arc.read().await;
                let _ = db.save_supabase_refresh_token(
                    &id,
                    &fresh_refresh_token,
                    latest_db_key.as_ref(),
                );
            }
            SESSION_REFRESH.epoch.fetch_add(1, Ordering::SeqCst);
            debug!("Supabase session refreshed successfully");
            RefreshOutcome::Refreshed(auth)
        }
        Ok(Err(e)) => {
            warn!("Supabase session refresh failed: {}", e);
            RefreshOutcome::Failed
        }
        Err(_) => {
            warn!("Supabase session refresh timed out");
            RefreshOutcome::Failed
        }
    }
}

/// Forces a refresh of the Supabase JWT using the stored refresh token (used when
/// an API call fails with 401/403 due to token expiry or cold restore).
pub(crate) async fn force_refresh_supabase_session(state: &AppState) -> bool {
    let identity_id = state.get_or_restore_identity().await.map(|identity| identity.id);
    !matches!(
        refresh_session_shared(
            identity_id,
            &state.db,
            &state.db_key,
            &state.network,
            &state.supabase_refresh_token,
            false,
        )
        .await,
        RefreshOutcome::Failed
    )
}

/// PostgREST `select` with a one-shot 401/403 refresh-and-retry.
///
/// Reads that silently degrade to "no rows" on an expired JWT made friends,
/// spaces, members and invites look empty right after the token expired. A
/// single refresh + retry keeps the read authoritative without an anon-key
/// downgrade (the restrictive RLS migration revoked all `anon` grants).
pub(crate) async fn select_authenticated<T>(
    state: &AppState,
    table: &str,
    filter: &str,
    order: Option<&str>,
    limit: Option<u32>,
) -> VeilResult<Vec<T>>
where
    T: for<'de> serde::Deserialize<'de>,
{
    ensure_supabase_session(state).await;
    let first = {
        let api = state.network.read().await.api_snapshot();
        api.select::<T>(table, filter, order, limit).await
    };
    match first {
        Err(VeilError::Unauthenticated | VeilError::PermissionDenied) => {
            if force_refresh_supabase_session(state).await {
                let api = state.network.read().await.api_snapshot();
                api.select::<T>(table, filter, order, limit).await
            } else {
                first
            }
        }
        other => other,
    }
}

/// Connects this device to the Supabase control plane.
/// Reuses an existing access token when already authenticated (avoiding token
/// rotation races right after login/create); otherwise exchanges the stored
/// refresh token, reconnects realtime with the JWT, and ensures `users`,
/// `devices`, and `presence` rows exist on Supabase.
pub async fn bind_control_plane_handles(
    identity_arc: std::sync::Arc<tokio::sync::RwLock<Option<crate::models::Identity>>>,
    db_arc: std::sync::Arc<tokio::sync::RwLock<crate::db::Database>>,
    db_key_arc: std::sync::Arc<tokio::sync::RwLock<Option<[u8; 32]>>>,
    network_arc: std::sync::Arc<tokio::sync::RwLock<crate::network::NetworkManager>>,
    supabase_refresh_token_arc: std::sync::Arc<tokio::sync::RwLock<Option<String>>>,
) {
    use tracing::warn;
    let identity = {
        let guard = identity_arc.read().await;
        guard.clone()
    };
    let Some(identity) = identity else { return };

    let already_has_token = network_arc.read().await.api.has_access_token();
    let mut auth_uid: Option<Uuid> = None;
    let mut session_ready = already_has_token;

    if !already_has_token {
        match refresh_session_shared(
            Some(identity.id),
            &db_arc,
            &db_key_arc,
            &network_arc,
            &supabase_refresh_token_arc,
            false,
        )
        .await
        {
            RefreshOutcome::Refreshed(auth) => {
                auth_uid = Uuid::parse_str(&auth.user.id).ok();
                session_ready = true;
            }
            RefreshOutcome::AlreadyRefreshed => {
                // Another task refreshed while we waited; its JWT is installed.
                session_ready = true;
            }
            RefreshOutcome::Failed => {
                warn!("Refresh token rejected or timed out during bind_control_plane");
            }
        }
    }

    if !session_ready {
        warn!("Failed to bind control plane: no active Supabase session for {}", identity.username);
        return;
    }

    let target_user_id = auth_uid.unwrap_or(identity.id);
    let target_user_id_str = target_user_id.to_string();

    // Read local profile fields BEFORE taking the network read lock across queries.
    let (local_avatar, local_banner, local_bio, local_custom_status) = {
        let db = db_arc.read().await;
        let row: Option<(Option<String>, Option<String>, Option<String>, Option<String>)> = db.query_row(
            "SELECT avatar_hash, banner_hash, bio, custom_status FROM local_identity WHERE id = ?1",
            rusqlite::params![identity.id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        ).ok();
        row.unwrap_or((None, None, None, None))
    };

    // Fetch existing remote profile once so we don't clobber data from another device.
    // Release `network_arc` before touching `db_arc` to preserve global lock order (db → network).
    let (remote_row_exists, remote_disp, remote_avatar, remote_banner, remote_bio, remote_status) = {
        let network = network_arc.read().await;
        let rows = network.api.select::<serde_json::Value>(
            "users",
            &format!("id=eq.{}", target_user_id_str),
            None,
            Some(1),
        ).await.unwrap_or_default();
        if let Some(r) = rows.first() {
            (
                true,
                r.get("display_name").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string),
                r.get("avatar_hash").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string),
                r.get("banner_hash").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string),
                r.get("bio").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string),
                r.get("custom_status").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string),
            )
        } else {
            (false, None, None, None, None, None)
        }
    };

    if let Some(ref disp) = remote_disp {
        if identity.display_name.is_empty() || identity.display_name.starts_with("kullanici-") {
            let db = db_arc.read().await;
            let _ = db.update_local_identity(&identity.id, disp, remote_avatar.as_deref());
            if let Some(ref b) = remote_banner {
                let _ = db.set_local_identity_banner(&identity.id, Some(b));
            }
        }
    }

    let avatar_opt: Option<String> = if remote_row_exists {
        remote_avatar
    } else {
        local_avatar.or_else(|| identity.avatar_hash.clone())
    };
    let banner_opt: Option<String> = if remote_row_exists {
        remote_banner
    } else {
        local_banner
    };
    let bio_opt: Option<String> = remote_bio.or(local_bio);
    let status_opt: Option<String> = remote_status.or(local_custom_status);

    let api_snap = network_arc.read().await.api_snapshot();
    let _ = upsert_remote_user_resilient(
        &api_snap,
        &target_user_id,
        &identity.username,
        &identity.display_name,
        avatar_opt.as_deref(),
        banner_opt.as_deref(),
        bio_opt.as_deref(),
        status_opt.as_deref(),
    )
    .await;

    let device_payload = serde_json::json!({
        "id": identity.device_id.to_string(),
        "user_id": target_user_id_str,
        "public_key": identity.identity_key_public,
        "signing_public_key": identity.signing_key_public,
        "name": host_name(),
    });
    let dev_res = api_snap.upsert("devices", &device_payload, "id").await;
    if matches!(dev_res, Err(VeilError::Unauthenticated | VeilError::PermissionDenied)) {
        let refreshed = matches!(
            refresh_session_shared(
                Some(identity.id),
                &db_arc,
                &db_key_arc,
                &network_arc,
                &supabase_refresh_token_arc,
                true,
            )
            .await,
            RefreshOutcome::Refreshed(_) | RefreshOutcome::AlreadyRefreshed
        );
        if refreshed {
            let api_fresh = network_arc.read().await.api_snapshot();
            let _ = api_fresh.upsert("devices", &device_payload, "id").await;
        }
    }

    let now_iso = chrono::Utc::now().to_rfc3339();
    let pres_payload = serde_json::json!({
        "user_id": target_user_id_str,
        "status": "online",
        "heartbeat_at": now_iso,
        "last_seen": now_iso,
    });
    let pres_api = network_arc.read().await.api_snapshot();
    let pres_res = pres_api.upsert("presence", &pres_payload, "user_id").await;
    if matches!(pres_res, Err(VeilError::Unauthenticated | VeilError::PermissionDenied)) {
        let refreshed = matches!(
            refresh_session_shared(
                Some(identity.id),
                &db_arc,
                &db_key_arc,
                &network_arc,
                &supabase_refresh_token_arc,
                true,
            )
            .await,
            RefreshOutcome::Refreshed(_) | RefreshOutcome::AlreadyRefreshed
        );
        if refreshed {
            let api_fresh = network_arc.read().await.api_snapshot();
            let _ = api_fresh.upsert("presence", &pres_payload, "user_id").await;
        }
    }

    let realtime = network_arc.read().await.realtime.clone();
    realtime.broadcast(serde_json::json!({
        "type": "presence",
        "user_id": target_user_id_str,
        "status": "online",
    }));
    info!("Control plane bound for {}", identity.username);
}

pub async fn bind_control_plane(state: &AppState) {
    bind_control_plane_handles(
        state.identity.clone(),
        state.db.clone(),
        state.db_key.clone(),
        state.network.clone(),
        state.supabase_refresh_token.clone(),
    )
    .await;
}

/// Verify the user's passphrase (for sensitive operations)
#[tauri::command]
pub async fn verify_passphrase(
    passphrase: String,
    state: State<'_, AppState>,
) -> Result<bool, VeilError> {
    check_attempts(&state)?;
    let mut verified = {
        let ks = state.keystore.clone();
        let pass = passphrase.clone();
        tokio::task::spawn_blocking(move || ks.load_keys(&pass).is_ok())
            .await
            .unwrap_or(false)
    };

    // Fallback: deterministic verification via username + passphrase (Argon2id on blocking pool)
    if !verified {
        if let Some(identity) = state.get_or_restore_identity().await {
            let clean_un = identity.username.trim().to_lowercase();
            let expected_pub = identity.identity_key_public.clone();
            let ks = state.keystore.clone();
            let pass = passphrase.clone();
            verified = tokio::task::spawn_blocking(move || {
                if let Ok((dev, db_key, rec_entropy, _)) = crate::crypto::derive_identity_bundle(&clean_un, &pass) {
                    if let Ok(pub_id) = dev.public_identity() {
                        if pub_id.dh_public_key == expected_pub {
                            let (dh_priv, sign_priv) = dev.export_private_bytes();
                            let bundle = DecryptedKeyBundle {
                                dh_private: dh_priv,
                                signing_private: sign_priv,
                                db_key,
                                recovery_entropy: rec_entropy,
                            };
                            let _ = ks.save_keys(&pass, &bundle);
                            return true;
                        }
                    }
                }
                false
            })
            .await
            .unwrap_or(false);
        }
    }

    if verified {
        reset_attempts(&state);
    } else {
        record_failure(&state);
        warn!("Passphrase verification failed");
    }
    Ok(verified)
}

/// Factory-reset the device identity WITHOUT requiring the passphrase.
///
/// Escape hatch for a locked device whose passphrase and recovery code are
/// both lost (e.g. a forgotten QA identity). Irreversible: keychain entries,
/// the local database and settings are wiped so onboarding starts fresh.
/// The UI must confirm twice — the command cannot be called accidentally.
#[tauri::command]
pub async fn reset_identity(state: State<'_, AppState>) -> Result<(), VeilError> {
    reset_attempts(&state);
    bump_auth_session_gen();
    state.set_signed_out(true);
    *state.identity.write().await = None;
    *state.device_identity.write().await = None;
    {
        let mut network = state.network.write().await;
        network.api.clear_token();
        network.realtime.set_token(None);
        network.realtime.force_reconnect();
    }
    *state.supabase_refresh_token.write().await = None;
    SESSION_REFRESH.forget_access_token();
    super::files::clear_attachment_caches();
    state.clear_db_key().await;
    state.keystore.clear_cached_secrets();
    let _ = state.keystore.clear_auto_unlock();
    let _ = state.keystore.delete_keys();

    super::saved_accounts::wipe_all(state.inner()).await;

    {
        let db = state.db.read().await;
        // Existence-guarded: lazily created tables (MLS caches) may be absent.
        let _ = db.wipe_user_tables();
    }
    wipe_local_media_dirs(&state.app);

    info!("Identity reset — device wiped, onboarding will start fresh");
    Ok(())
}

/// Sign out (clear in-memory state, keep local DB)
#[tauri::command]
pub async fn sign_out(state: State<'_, AppState>) -> Result<(), VeilError> {
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        super::activity::flush_and_shutdown(state.inner()),
    )
    .await;
    reset_attempts(&state);
    bump_auth_session_gen();
    state.set_signed_out(true);
    *state.identity.write().await = None;
    *state.device_identity.write().await = None;
    {
        let mut network = state.network.write().await;
        network.api.clear_token();
        network.realtime.set_token(None);
        network.realtime.force_reconnect();
    }
    *state.supabase_refresh_token.write().await = None;
    SESSION_REFRESH.forget_access_token();
    super::files::clear_attachment_caches();
    super::activity::clear_activity_caches();
    super::activity_history::reset_backfill_state();
    super::notifications::clear_notification_runtime(&state.app).await;
    state.keystore.clear_cached_secrets();
    state.clear_db_key().await;
    info!("User signed out");
    Ok(())
}

/// Non-sensitive identity metadata for the pre-auth unlock screen.
/// Returns None fields when no local identity exists — no key material exposed.
#[tauri::command]
pub async fn get_identity_hint(state: State<'_, AppState>) -> Result<IdentityHint, VeilError> {
    if !state.keystore.has_identity() {
        return Ok(IdentityHint {
            has_identity: false,
            username: None,
            display_name: None,
            avatar_hash: None,
        });
    }

    let db = state.db.read().await;
    let row = db
        .query_row(
            "SELECT username, display_name, avatar_hash FROM local_identity LIMIT 1",
            [],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .ok();

    match row {
        Some((username, display_name, avatar_hash)) if !username.trim().is_empty() => {
            Ok(IdentityHint {
                has_identity: true,
                username: Some(username),
                display_name: Some(display_name),
                avatar_hash,
            })
        }
        _ => {
            let _ = state.keystore.delete_keys();
            let _ = state.keystore.clear_auto_unlock();
            Ok(IdentityHint {
                has_identity: false,
                username: None,
                display_name: None,
                avatar_hash: None,
            })
        }
    }
}

/// Stable identity id derived from the DH public key, used to rebuild the
/// local_identity row when it went missing (broken local state recovery).
fn stable_identity_id(dh_public_hex: &str) -> Uuid {
    use ring::digest;
    let digest = digest::digest(&digest::SHA256, dh_public_hex.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest.as_ref()[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50; // version 5
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // variant
    Uuid::from_bytes(bytes)
}

/// Fetch the local identity row, rebuilding it from the recovered keys when
/// it is missing so the unlock flow never dead-ends on a half-written DB.
fn load_or_rebuild_identity_row(
    db: &crate::db::Database,
    public: &DevicePublicIdentity,
    device_id: &Uuid,
) -> VeilResult<(Uuid, String, String, Option<String>, Option<String>, Option<String>, Uuid)> {
    let row = db
        .query_row(
            "SELECT id, username, display_name, avatar_hash, banner_hash, profile_gradient, device_id FROM local_identity LIMIT 1",
            [],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, String>(6)?,
                ))
            },
        )
        .ok();

    if let Some((id, username, display_name, avatar_hash, banner_hash, profile_gradient, stored_device)) = row {
        let parsed_id = Uuid::parse_str(&id).unwrap_or_else(|_| stable_identity_id(&public.dh_public_key));
        let _ = db.execute(
            r#"INSERT INTO user_profiles (id, username, display_name, avatar_hash, banner_hash, profile_gradient, dh_public_key, signing_public_key, updated_at)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, unixepoch())
               ON CONFLICT(id) DO UPDATE SET
                 username = excluded.username,
                 display_name = excluded.display_name,
                 avatar_hash = COALESCE(excluded.avatar_hash, user_profiles.avatar_hash),
                 banner_hash = COALESCE(excluded.banner_hash, user_profiles.banner_hash),
                 profile_gradient = COALESCE(excluded.profile_gradient, user_profiles.profile_gradient),
                 updated_at = unixepoch()"#,
            rusqlite::params![
                parsed_id.to_string(),
                username,
                display_name,
                avatar_hash,
                banner_hash,
                profile_gradient,
                public.dh_public_key,
                public.signing_public_key,
            ],
        );
        // The row's key columns are never updated elsewhere, so a row written
        // before a key change keeps advertising a device key no private key can
        // complete — the DM ratchet then derives a different shared secret than
        // the peer. Refresh them from the keystore keys used right now.
        let _ = db.execute(
            "UPDATE local_identity SET dh_public_key = ?1, signing_public_key = ?2 WHERE id = ?3",
            rusqlite::params![
                &public.dh_public_key,
                &public.signing_public_key,
                parsed_id.to_string()
            ],
        );
        return Ok((
            parsed_id,
            username,
            display_name,
            avatar_hash,
            banner_hash,
            profile_gradient,
            Uuid::parse_str(&stored_device).unwrap_or(*device_id),
        ));
    }

    // Check user_profiles in local DB
    let prof_row = db
        .query_row(
            "SELECT id, username, display_name, avatar_hash, banner_hash, profile_gradient FROM user_profiles WHERE dh_public_key = ?1 LIMIT 1",
            rusqlite::params![public.dh_public_key],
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
        )
        .ok();

    if let Some((id, username, display_name, avatar_hash, banner_hash, profile_gradient)) = prof_row {
        let parsed_id = Uuid::parse_str(&id).unwrap_or_else(|_| stable_identity_id(&public.dh_public_key));
        let _ = db.execute(
            r#"INSERT INTO local_identity
               (id, username, display_name, dh_public_key, signing_public_key, device_id, avatar_hash, banner_hash, profile_gradient)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)"#,
            rusqlite::params![
                parsed_id.to_string(),
                username,
                display_name,
                public.dh_public_key,
                public.signing_public_key,
                device_id.to_string(),
                avatar_hash,
                banner_hash,
                profile_gradient,
            ],
        );
        return Ok((parsed_id, username, display_name, avatar_hash, banner_hash, profile_gradient, *device_id));
    }

    let id = stable_identity_id(&public.dh_public_key);
    let id_str = id.to_string();
    let short = id_str.split('-').next().unwrap_or("kullanici");
    let fallback_name = format!("kullanici-{short}");
    db.execute(
        r#"INSERT INTO local_identity
           (id, username, display_name, dh_public_key, signing_public_key, device_id)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6)"#,
        rusqlite::params![
            id.to_string(),
            fallback_name,
            fallback_name,
            public.dh_public_key,
            public.signing_public_key,
            device_id.to_string(),
        ],
    )?;
    let _ = db.execute(
        r#"INSERT INTO user_profiles (id, username, display_name, avatar_hash, banner_hash, profile_gradient, dh_public_key, signing_public_key, updated_at)
           VALUES (?1, ?2, ?3, NULL, NULL, NULL, ?4, ?5, unixepoch())
           ON CONFLICT(id) DO UPDATE SET
             username = excluded.username,
             display_name = excluded.display_name,
             updated_at = unixepoch()"#,
        rusqlite::params![
            id.to_string(),
            fallback_name,
            fallback_name,
            public.dh_public_key,
            public.signing_public_key,
        ],
    );
    info!("Local identity row rebuilt from keychain");
    Ok((id, fallback_name.clone(), fallback_name, None, None, None, *device_id))
}

/// Move every locally stored reference from `old_id` to `new_id` (the Supabase
/// `auth.uid()`), so RLS-protected rows keep matching the authenticated user
/// after a cross-device recovery. Runs in one transaction; rows that would
/// collide with an existing row for `new_id` are dropped (the duplicate is
/// equivalent data for the same account).
fn relink_local_identity(
    db: &crate::db::Database,
    old_id: Uuid,
    new_id: Uuid,
) -> VeilResult<()> {
    if old_id == new_id {
        return Ok(());
    }
    let old = old_id.to_string();
    let new = new_id.to_string();

    db.transaction(|tx| {
        // Identity/profile primary keys. A profile row already synced for the
        // authenticated id is preferred over the placeholder local one.
        tx.execute(
            "UPDATE OR REPLACE local_identity SET id = ?1 WHERE id = ?2",
            rusqlite::params![new, old],
        )?;
        tx.execute(
            "DELETE FROM user_profiles WHERE id = ?2
             AND EXISTS (SELECT 1 FROM user_profiles WHERE id = ?1)",
            rusqlite::params![new, old],
        )?;
        tx.execute(
            "UPDATE OR REPLACE user_profiles SET id = ?1 WHERE id = ?2",
            rusqlite::params![new, old],
        )?;

        // Single-column ownership references.
        for sql in [
            "UPDATE spaces SET owner_id = ?1 WHERE owner_id = ?2",
            "UPDATE messages SET sender_id = ?1 WHERE sender_id = ?2",
            "UPDATE invites SET creator_id = ?1 WHERE creator_id = ?2",
            "UPDATE banned_members SET banned_by = ?1 WHERE banned_by = ?2",
        ] {
            tx.execute(sql, rusqlite::params![new, old])?;
        }

        // Composite-primary-key tables: move when possible, drop colliding
        // duplicates that already exist for the authenticated id.
        for (table, id_col) in [
            ("space_members", "user_id"),
            ("channel_members", "user_id"),
            ("banned_members", "user_id"),
            ("mls_welcomes", "user_id"),
        ] {
            tx.execute(
                &format!("UPDATE OR IGNORE {table} SET {id_col} = ?1 WHERE {id_col} = ?2"),
                rusqlite::params![new, old],
            )?;
            tx.execute(
                &format!("DELETE FROM {table} WHERE {id_col} = ?1"),
                rusqlite::params![old],
            )?;
        }

        // Friendships reference the identity from both sides.
        tx.execute(
            "UPDATE OR IGNORE friends SET user_id = ?1 WHERE user_id = ?2",
            rusqlite::params![new, old],
        )?;
        tx.execute("DELETE FROM friends WHERE user_id = ?1", rusqlite::params![old])?;
        tx.execute(
            "UPDATE OR IGNORE friends SET friend_id = ?1 WHERE friend_id = ?2",
            rusqlite::params![new, old],
        )?;
        tx.execute("DELETE FROM friends WHERE friend_id = ?1", rusqlite::params![old])?;

        // Deterministic DM pair keys embed both user ids.
        tx.execute(
            "UPDATE OR IGNORE dm_pairs SET pair_key = replace(pair_key, ?2, ?1) WHERE pair_key LIKE '%' || ?2 || '%'",
            rusqlite::params![new, old],
        )?;
        tx.execute(
            "DELETE FROM dm_pairs WHERE pair_key LIKE '%' || ?1 || '%'",
            rusqlite::params![old],
        )?;

        Ok(())
    })
}

/// Get the recovery code (requires passphrase re-verification)
#[tauri::command]
pub async fn get_recovery_code(
    passphrase: String,
    state: State<'_, AppState>,
) -> Result<String, VeilError> {
    let loaded = {
        let ks = state.keystore.clone();
        let pass = passphrase.clone();
        tokio::task::spawn_blocking(move || ks.load_keys(&pass))
            .await
            .map_err(|_| VeilError::KeyDerivationError)?
    };
    if let Ok(keys) = loaded {
        return Ok(format_recovery_code(&keys.recovery_entropy));
    }

    let identity = state.get_or_restore_identity().await.ok_or(VeilError::Unauthenticated)?;
    let clean_un = identity.username.trim().to_lowercase();
    let expected_pub = identity.identity_key_public.clone();
    let ks = state.keystore.clone();
    let rec_code = tokio::task::spawn_blocking(move || -> Result<String, VeilError> {
        let (dev, db_key, rec_entropy, _) =
            crate::crypto::derive_identity_bundle(&clean_un, &passphrase)
                .map_err(|_| VeilError::InvalidPassphrase)?;
        let pub_id = dev.public_identity().map_err(|_| VeilError::InvalidPassphrase)?;
        if pub_id.dh_public_key != expected_pub {
            return Err(VeilError::InvalidPassphrase);
        }
        let (dh_priv, sign_priv) = dev.export_private_bytes();
        let bundle = DecryptedKeyBundle {
            dh_private: dh_priv,
            signing_private: sign_priv,
            db_key,
            recovery_entropy: rec_entropy,
        };
        let _ = ks.save_keys(&passphrase, &bundle);
        Ok(format_recovery_code(&rec_entropy))
    })
    .await
    .map_err(|_| VeilError::KeyDerivationError)??;
    Ok(rec_code)
}

/// Get current device information
#[tauri::command]
pub async fn get_device_info(state: State<'_, AppState>) -> Result<DeviceInfo, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let fingerprint = fingerprint_for_keys(
        &identity.identity_key_public,
        &identity.signing_key_public,
    );

    Ok(DeviceInfo {
        id: identity.device_id.to_string(),
        name: host_name(),
        os: host_os_name(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        identity_fingerprint: fingerprint,
    })
}

/// Pick an image file and register it as the local profile avatar.
/// The image is copied into the app data dir; the returned hash is stored as
/// `avatarHash` via update_profile. Only the local filename is stored — the
const MAX_PROFILE_IMAGE_BYTES: usize = 10 * 1024 * 1024;

pub(crate) fn wipe_local_media_dirs(app: &tauri::AppHandle) {
    if let Ok(data_dir) = app.path().app_data_dir() {
        for sub in ["avatars", "banners", "blobs"] {
            let dir = data_dir.join(sub);
            if dir.exists() {
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }
}

fn sniff_image_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else if bytes.starts_with(b"\xFF\xD8\xFF") {
        Some("jpg")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1A\n") {
        Some("png")
    } else {
        None
    }
}

fn resolve_image_bytes(
    path_or_data: &str,
    data_dir: Option<&std::path::Path>,
) -> Result<(Vec<u8>, String), VeilError> {
    let bytes = if path_or_data.starts_with("data:image/") {
        let (_, b64) = path_or_data
            .split_once(',')
            .ok_or_else(|| VeilError::InvalidInput("Geçersiz data URL".into()))?;
        B64.decode(b64)
            .map_err(|_| VeilError::InvalidInput("Geçersiz base64 görsel verisi".into()))?
    } else {
        let safe_path = super::files::validate_readable_user_file(path_or_data, data_dir)?;
        let ext = safe_path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp") {
            return Err(VeilError::InvalidInput(
                "Desteklenmeyen dosya uzantısı (PNG, JPG, GIF veya WEBP olmalıdır).".into(),
            ));
        }
        let meta = std::fs::metadata(&safe_path).map_err(VeilError::FileError)?;
        if meta.len() == 0 || meta.len() > MAX_PROFILE_IMAGE_BYTES as u64 {
            return Err(VeilError::InvalidInput(
                "Görsel boyutu 1 byte ile 10 MB arasında olmalıdır.".into(),
            ));
        }
        std::fs::read(&safe_path).map_err(VeilError::FileError)?
    };
    if bytes.is_empty() || bytes.len() > MAX_PROFILE_IMAGE_BYTES {
        return Err(VeilError::InvalidInput(
            "Görsel boyutu 1 byte ile 10 MB arasında olmalıdır.".into(),
        ));
    }
    let ext = sniff_image_ext(&bytes)
        .ok_or_else(|| VeilError::InvalidInput("Desteklenmeyen görsel formatı (PNG, JPG, GIF veya WEBP olmalıdır).".into()))?;
    Ok((bytes, ext.to_string()))
}

// ── Media blobs (avatars, banners, space icons) ─────────────────────────────
//
// Bytes live in the durable app-data dir — never the temp dir — so a restart,
// reload or OTA update cannot wipe them. Writes are atomic (temp + rename) so a
// crash never leaves a truncated image that the reader would happily serve.

/// Durable folder for one media kind ("avatars", "banners").
pub(crate) fn media_dir(
    app: &tauri::AppHandle,
    sub: &str,
) -> Result<std::path::PathBuf, VeilError> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|_| VeilError::FileError(std::io::Error::new(std::io::ErrorKind::NotFound, "app data dir")))?
        .join(sub);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Write a blob atomically: sibling temp file, then rename into place.
pub(crate) fn write_blob_atomic(
    dir: &std::path::Path,
    name: &str,
    bytes: &[u8],
) -> Result<(), VeilError> {
    let tmp = dir.join(format!("{name}.tmp-{}", Uuid::new_v4()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, dir.join(name))?;
    Ok(())
}

/// Resolve a blob hash from the durable app-data folders, falling back to
/// Supabase Storage (the shared source of truth for other devices) and caching
/// whatever it downloads. `None` means this hash cannot be rendered here.
///
/// The storage transfer runs on an owned `ApiClient`: cloning the live client
/// is not possible (`ApiClient: !Clone`, token private), and holding
/// `state.network` across a 120 s transfer blocked every other command.
pub(crate) async fn read_media_blob(state: &AppState, safe_hash: &str) -> Option<Vec<u8>> {
    let data_dir = state.app.path().app_data_dir().ok()?;
    for sub in ["banners", "avatars"] {
        if let Ok(bytes) = std::fs::read(data_dir.join(sub).join(safe_hash)) {
            if !bytes.is_empty() {
                return Some(bytes);
            }
            let _ = std::fs::remove_file(data_dir.join(sub).join(safe_hash));
        }
    }
    if !config::configured("VEILANON_SUPABASE_URL") {
        return None;
    }

    let proxy = {
        let network = state.network.read().await;
        network.api.get_active_proxy().map(str::to_string)
    };
    let mut owned = crate::network::ApiClient::new();
    let _ = owned.apply_proxy(proxy.as_deref());

    for candidate in [
        format!("files/banners/{safe_hash}"),
        format!("files/avatars/{safe_hash}"),
        format!("banners/{safe_hash}"),
        format!("avatars/{safe_hash}"),
    ] {
        // Public buckets (banners/avatars) succeed with the anon key. Only an
        // auth denial (private bucket / expired token) pays for a refreshed
        // JWT — a 404 must not rotate the session.
        let mut fetched = owned.download_blob(&candidate).await;
        if matches!(&fetched, Err(VeilError::Unauthenticated | VeilError::PermissionDenied)) {
            if let Some(token) = access_token_for_storage(state).await {
                owned.set_access_token(token);
                fetched = owned.download_blob(&candidate).await;
            }
        }
        if let Ok(bytes) = fetched {
            if bytes.is_empty() {
                continue;
            }
            if let Ok(dir) = media_dir(&state.app, "avatars") {
                let _ = write_blob_atomic(&dir, safe_hash, &bytes);
            }
            return Some(bytes);
        }
    }
    None
}

/// Access token for a private storage object, obtained through the
/// single-flight refresh gate. Public buckets never need this, so the token
/// rotation only happens on the private fallback path.
async fn access_token_for_storage(state: &AppState) -> Option<String> {
    if let Some(token) = SESSION_REFRESH.latest_access_token() {
        return Some(token);
    }
    if !state.network.read().await.api.has_access_token() {
        return None;
    }
    let identity_id = state
        .get_or_restore_identity()
        .await
        .map(|identity| identity.id);
    match refresh_session_shared(
        identity_id,
        &state.db,
        &state.db_key,
        &state.network,
        &state.supabase_refresh_token,
        false,
    )
    .await
    {
        RefreshOutcome::Refreshed(auth) => Some(auth.access_token),
        RefreshOutcome::AlreadyRefreshed => SESSION_REFRESH.latest_access_token(),
        RefreshOutcome::Failed => None,
    }
}

/// Adopt a banner hash synced from another device only when its bytes are
/// actually reachable; otherwise keep the local banner instead of storing a
/// dangling hash that would render as an empty banner.
pub(crate) async fn adopt_remote_banner(
    state: &AppState,
    _local: Option<String>,
    remote: Option<String>,
) -> Option<String> {
    let remote = remote.filter(|s| !s.is_empty())?;
    if remote.starts_with("http://") || remote.starts_with("https://") || remote.starts_with("data:") {
        return Some(remote);
    }
    let safe = std::path::Path::new(&remote)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&remote);
    let _ = read_media_blob(state, safe).await;
    Some(remote)
}

/// Pick an image file (or base64 data URL) and register it as the local user's avatar.
#[tauri::command]
pub async fn set_avatar(path: String, state: State<'_, AppState>) -> Result<String, VeilError> {
    let (identity_id, username, display_name, prev_avatar) = {
        let identity = state.get_or_restore_identity().await.ok_or(VeilError::Unauthenticated)?;
        (identity.id, identity.username.clone(), identity.display_name.clone(), identity.avatar_hash.clone())
    };

    let data_dir = state.app.path().app_data_dir().ok();
    let (bytes, ext) = resolve_image_bytes(&path, data_dir.as_deref())?;

    let avatars_dir = media_dir(&state.app, "avatars")?;
    let hash = format!("local-{}.{}", Uuid::new_v4(), ext);
    write_blob_atomic(&avatars_dir, &hash, &bytes)?;

    {
        let db = state.db.read().await;
        db.update_local_identity(&identity_id, &display_name, Some(&hash))?;
        let _ = db.upsert_profile(&identity_id, &username, &display_name, Some(&hash), None, None, None, None, None);
    }
    {
        let mut guard = state.identity.write().await;
        if let Some(identity) = guard.as_mut() {
            identity.avatar_hash = Some(hash.clone());
        }
    }

    if config::configured("VEILANON_SUPABASE_URL") {
        let remote_res = async {
            let api = state.network.read().await.api_snapshot();
            api.upload_blob(&format!("avatars/{}", hash), bytes.clone()).await?;
            api.upload_blob(&format!("files/avatars/{}", hash), bytes.clone()).await?;
            api.upsert(
                "users",
                &serde_json::json!({
                    "id": identity_id.to_string(),
                    "username": username,
                    "display_name": display_name,
                    "avatar_hash": hash,
                }),
                "id",
            )
            .await
        }
        .await;
        if let Err(err) = remote_res {
            {
                let db = state.db.read().await;
                let _ = db.update_local_identity(&identity_id, &display_name, prev_avatar.as_deref());
                let _ = db.upsert_profile(&identity_id, &username, &display_name, prev_avatar.as_deref(), None, None, None, None, None);
            }
            {
                let mut guard = state.identity.write().await;
                if let Some(identity) = guard.as_mut() {
                    identity.avatar_hash = prev_avatar;
                }
            }
            return Err(err);
        }
    }

    let _ = state.app.emit("user:updated", serde_json::json!({ "userId": identity_id.to_string() }));
    info!("Avatar updated");
    Ok(hash)
}

/// Pick an image file (or base64 data URL) and register it as the local profile banner.
#[tauri::command]
pub async fn set_banner(path: String, state: State<'_, AppState>) -> Result<String, VeilError> {
    let (identity_id, username, display_name, prev_banner) = {
        let identity = state.get_or_restore_identity().await.ok_or(VeilError::Unauthenticated)?;
        (identity.id, identity.username.clone(), identity.display_name.clone(), identity.banner_hash.clone())
    };

    let data_dir = state.app.path().app_data_dir().ok();
    let (bytes, ext) = resolve_image_bytes(&path, data_dir.as_deref())?;

    let banners_dir = media_dir(&state.app, "banners")?;
    let hash = format!("local-{}.{}", Uuid::new_v4(), ext);
    write_blob_atomic(&banners_dir, &hash, &bytes)?;

    {
        let db = state.db.read().await;
        db.set_local_identity_banner(&identity_id, Some(&hash))?;
        let _ = db.set_user_profile_banner(&identity_id, Some(&hash));
    }
    {
        let mut guard = state.identity.write().await;
        if let Some(identity) = guard.as_mut() {
            identity.banner_hash = Some(hash.clone());
        }
    }

    if config::configured("VEILANON_SUPABASE_URL") {
        let remote_res = async {
            let api = state.network.read().await.api_snapshot();
            api.upload_blob(&format!("banners/{}", hash), bytes.clone()).await?;
            api.upload_blob(&format!("files/banners/{}", hash), bytes.clone()).await?;
            api.upsert(
                "users",
                &serde_json::json!({
                    "id": identity_id.to_string(),
                    "username": username,
                    "display_name": display_name,
                    "banner_hash": hash,
                }),
                "id",
            )
            .await
        }
        .await;
        if let Err(err) = remote_res {
            {
                let db = state.db.read().await;
                let _ = db.set_local_identity_banner(&identity_id, prev_banner.as_deref());
                let _ = db.set_user_profile_banner(&identity_id, prev_banner.as_deref());
            }
            {
                let mut guard = state.identity.write().await;
                if let Some(identity) = guard.as_mut() {
                    identity.banner_hash = prev_banner;
                }
            }
            return Err(err);
        }
    }

    let _ = state.app.emit("user:updated", serde_json::json!({ "userId": identity_id.to_string() }));
    info!("Banner updated");
    Ok(hash)
}

/// Read a locally stored avatar as a data URL (works for `local-*` hashes).
/// If not available locally, downloads and caches the blob from Supabase storage.
/// Direct public bucket URL for a banner hash. The frontend uses this as a
/// last-resort fallback when the IPC media resolver cannot read the object.
#[tauri::command]
pub fn banner_public_url(hash: String) -> Result<String, VeilError> {
    let clean = hash.trim().trim_start_matches('/').trim_start_matches('\\');
    if clean.is_empty() || clean.contains("..") {
        return Err(VeilError::InvalidInput("Invalid banner identifier".into()));
    }
    let base = config::var("VEILANON_SUPABASE_URL").unwrap_or_default();
    if base.is_empty() {
        return Err(VeilError::NotConfigured("Supabase URL is not configured".into()));
    }
    Ok(format!("{}/storage/v1/object/public/banners/{}", base.trim_end_matches('/'), clean))
}

#[tauri::command]
pub async fn get_avatar(hash: String, state: State<'_, AppState>) -> Result<String, VeilError> {
    let clean = hash.trim();
    if clean.is_empty() {
        return Err(VeilError::InvalidInput("Invalid avatar identifier".into()));
    }
    if clean.starts_with("data:image/") || clean.starts_with("http://") || clean.starts_with("https://") {
        return Ok(clean.to_string());
    }

    let clean = clean.trim_start_matches('/').trim_start_matches('\\');
    if clean.contains("..") {
        return Err(VeilError::InvalidInput("Invalid avatar identifier".into()));
    }
    let safe_hash = std::path::Path::new(clean)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(clean);
    let bytes = read_media_blob(&state, safe_hash)
        .await
        .ok_or_else(|| VeilError::InvalidInput("Avatar not found".into()))?;

    let mime = if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if bytes.starts_with(b"\xFF\xD8\xFF") {
        "image/jpeg"
    } else if bytes.starts_with(b"\x89PNG") {
        "image/png"
    } else {
        match std::path::Path::new(safe_hash)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("png")
        {
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "webp" => "image/webp",
            _ => "image/png",
        }
    };
    Ok(format!("data:{mime};base64,{}", B64.encode(&bytes)))
}

/// List the user's verified devices (from the control-plane registry).
/// Falls back to the local device when Supabase isn't configured.
#[tauri::command]
pub async fn list_sessions(state: State<'_, AppState>) -> Result<Vec<SessionInfo>, VeilError> {
    let (my_id, my_device) = {
        let identity = state.get_or_restore_identity().await.ok_or(VeilError::Unauthenticated)?;
        (identity.id, identity.device_id)
    };

    let mut sessions = Vec::new();
    if config::configured("VEILANON_SUPABASE_URL") {
        // Control-plane isteğini kısa zaman aşımıyla sar: ağ yavaşsa ya da
        // network kilidi meşgulse komut asla asılı kalmaz, yerel cihaz
        // fallback'i döner. Kilit edinimi de timeout kapsamındadır.
        let rows: Vec<serde_json::Value> = tokio::time::timeout(
            std::time::Duration::from_secs(7),
            async {
                let api = state.network.read().await.api_snapshot();
                let filter = format!("user_id=eq.{}&select=id,name,created_at", my_id);
                api.select("devices", &filter, Some("created_at.asc"), Some(100))
                    .await
            },
        )
        .await
        .unwrap_or_else(|_| Ok(Vec::new()))
        .unwrap_or_default();
        for row in rows {
                let Some(device_id) = row.get("id").and_then(|v| v.as_str()) else {
                    continue;
                };
                let name = row
                    .get("name")
                    .and_then(|v| v.as_str())
                    .filter(|n| !n.is_empty() && *n != "windows" && *n != "macos" && *n != "linux")
                    .map(str::to_string)
                    .unwrap_or_else(host_name);
                let created = row
                    .get("created_at")
                    .and_then(|v| v.as_str())
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| dt.timestamp())
                    .unwrap_or_else(|| chrono::Utc::now().timestamp());
                sessions.push(SessionInfo {
                    device_id: device_id.to_string(),
                    name,
                    platform: host_os_name(),
                    last_active_at: created,
                    is_current: Uuid::parse_str(device_id)
                        .map(|id| id == my_device)
                        .unwrap_or(false),
                });
            }
    }

    if sessions.is_empty() {
        sessions.push(SessionInfo {
            device_id: my_device.to_string(),
            name: host_name(),
            platform: host_os_name(),
            last_active_at: chrono::Utc::now().timestamp(),
            is_current: true,
        });
    }

    Ok(sessions)
}

/// Revoke a device: deletes its row from the control-plane registry so it can
/// no longer sync or receive new message envelopes.
#[tauri::command]
pub async fn revoke_session(device_id: String, state: State<'_, AppState>) -> Result<(), VeilError> {
    let identity = state.get_or_restore_identity().await.ok_or(VeilError::Unauthenticated)?;

    let target = Uuid::parse_str(&device_id)
        .map_err(|_| VeilError::InvalidInput("Invalid device ID".into()))?;
    if target == identity.device_id {
        return Err(VeilError::InvalidInput("Cannot revoke the current device".into()));
    }

    if config::configured("VEILANON_SUPABASE_URL") {
        let api = state.network.read().await.api_snapshot();
        api.delete("devices", &format!("id=eq.{}", device_id)).await?;
    }

    info!("Session revoked"); // device_id intentionally not logged
    Ok(())
}

/// Ensures the realtime WebSocket carries a non-expired JWT and forces a clean
/// reconnect if the socket dropped or became stale across sleep/offline windows.
#[tauri::command]
pub async fn resume_realtime_session(
    state: State<'_, AppState>,
) -> Result<serde_json::Value, VeilError> {
    if state.get_or_restore_identity().await.is_none() {
        return Ok(serde_json::json!({ "connected": false, "refreshed": false }));
    }
    let (token, realtime) = {
        let network = state.network.read().await;
        (network.realtime.current_token(), network.realtime.clone())
    };
    let has_refresh = state.supabase_refresh_token.read().await.is_some();
    let needs_refresh = token
        .as_deref()
        .map(|jwt| crate::network::realtime::jwt_is_expired_or_expiring(jwt, 120))
        .unwrap_or(true);

    let mut refreshed = false;
    if needs_refresh {
        refreshed = if has_refresh {
            tokio::time::timeout(
                std::time::Duration::from_secs(15),
                force_refresh_supabase_session(&state),
            )
            .await
            .unwrap_or(false)
        } else {
            tokio::time::timeout(
                std::time::Duration::from_secs(15),
                ensure_supabase_session(&state),
            )
            .await
            .unwrap_or(false)
        };
    }

    if !realtime.is_connected() {
        realtime.force_reconnect();
    }
    Ok(serde_json::json!({
        "connected": realtime.is_connected(),
        "refreshed": refreshed,
    }))
}



#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    fn test_db() -> crate::db::Database {
        let db = crate::db::Database::open(std::path::Path::new(":memory:")).expect("open in-memory db");
        db.run_migrations().expect("run migrations");
        db
    }

    #[test]
    fn auth_email_is_the_deterministic_gotrue_identity() {
        assert_eq!(auth_email_for("Alice"), "alice@user.veilanon.internal");
        assert_eq!(auth_email_for("  Bob_1 "), "bob_1@user.veilanon.internal");
    }

    #[test]
    fn only_a_confirmed_404_may_wipe_local_data() {
        assert!(account_deletion_confirmed(&VeilError::ServerError { code: 404 }));
        // Wrong/rotated credentials, expired tokens, rate limits and server
        // faults are NOT proof of deletion — wiping on them destroyed the
        // keystore after a username change.
        for error in [
            VeilError::InvalidInput("invalid credentials".into()),
            VeilError::Unauthenticated,
            VeilError::PermissionDenied,
            VeilError::RateLimitError,
            VeilError::ServerError { code: 500 },
        ] {
            assert!(
                !account_deletion_confirmed(&error),
                "{error:?} must keep local key material"
            );
        }
    }

    #[test]
    fn rename_password_matches_what_load_identity_derives() {
        let entropy = [7u8; 24];
        let (_, _, old_password) =
            crate::crypto::derive_identity_bundle_from_recovery("oldname", &entropy).unwrap();
        let (_, _, new_password) =
            crate::crypto::derive_identity_bundle_from_recovery("newname", &entropy).unwrap();

        // The deterministic Auth password is username-bound, which is exactly
        // why a rename must update GoTrue and why load_identity derives from
        // the stored entropy + the CURRENT username.
        assert_ne!(old_password, new_password);
        let (_, _, again) =
            crate::crypto::derive_identity_bundle_from_recovery("newname", &entropy).unwrap();
        assert_eq!(new_password, again);
    }

    #[test]
    fn relink_moves_identity_and_every_user_reference_to_auth_uid() {
        let db = test_db();
        let old = Uuid::new_v4();
        let new = Uuid::new_v4();
        let space = Uuid::new_v4();
        let channel = Uuid::new_v4();
        let old_s = old.to_string();
        let new_s = new.to_string();

        db.execute(
            "INSERT INTO local_identity
               (id, username, display_name, dh_public_key, signing_public_key, device_id)
             VALUES (?1, 'alice', 'Alice', 'dh', 'sg', ?2)",
            params![old_s, Uuid::new_v4().to_string()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO user_profiles (id, username, display_name, dh_public_key, signing_public_key)
             VALUES (?1, 'alice', 'Alice', 'dh', 'sg')",
            params![old_s],
        )
        .unwrap();
        db.execute(
            "INSERT INTO spaces (id, name, owner_id) VALUES (?1, 'Topluluk', ?2)",
            params![space.to_string(), old_s],
        )
        .unwrap();
        db.execute(
            "INSERT INTO channels (id, name) VALUES (?1, 'genel')",
            params![channel.to_string()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO messages
               (id, channel_id, sender_id, sender_device_id, ciphertext, iv, created_at)
             VALUES ('m1', ?1, ?2, 'dev', 'ct', 'iv', 1)",
            params![channel.to_string(), old_s],
        )
        .unwrap();
        db.execute(
            "INSERT INTO space_members (space_id, user_id) VALUES (?1, ?2)",
            params![space.to_string(), old_s],
        )
        .unwrap();
        db.execute(
            "INSERT INTO channel_members (channel_id, user_id) VALUES (?1, ?2)",
            params![channel.to_string(), old_s],
        )
        .unwrap();
        db.execute(
            "INSERT INTO friends (user_id, friend_id) VALUES (?1, 'peer')",
            params![old_s],
        )
        .unwrap();
        db.execute(
            "INSERT INTO friends (user_id, friend_id) VALUES ('peer', ?1)",
            params![old_s],
        )
        .unwrap();
        db.execute(
            "INSERT INTO banned_members (space_id, user_id, banned_by) VALUES (?1, ?2, ?2)",
            params![space.to_string(), old_s],
        )
        .unwrap();
        db.execute(
            "INSERT INTO mls_welcomes (channel_id, user_id, envelope) VALUES (?1, ?2, 'env')",
            params![channel.to_string(), old_s],
        )
        .unwrap();
        db.execute(
            "INSERT INTO dm_pairs (pair_key, channel_id) VALUES (?1, ?2)",
            params![format!("{old_s}:peer"), channel.to_string()],
        )
        .unwrap();

        relink_local_identity(&db, old, new).unwrap();

        let identity_ids: Vec<String> = db
            .query_map("SELECT id FROM local_identity", [], |r| r.get::<_, String>(0))
            .unwrap();
        assert_eq!(identity_ids, vec![new_s.clone()]);

        let profile_ids: Vec<String> = db
            .query_map("SELECT id FROM user_profiles", [], |r| r.get::<_, String>(0))
            .unwrap();
        assert_eq!(profile_ids, vec![new_s.clone()]);

        for (table, column) in [
            ("spaces", "owner_id"),
            ("messages", "sender_id"),
            ("space_members", "user_id"),
            ("channel_members", "user_id"),
            ("banned_members", "user_id"),
            ("banned_members", "banned_by"),
            ("mls_welcomes", "user_id"),
        ] {
            let leftovers: i64 = db
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE {column} = ?1"),
                    params![old_s],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(leftovers, 0, "{table}.{column} still references the old id");
            let moved: i64 = db
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE {column} = ?1"),
                    params![new_s],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(moved, 1, "{table}.{column} was not moved");
        }

        let outgoing: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM friends WHERE user_id = ?1 AND friend_id = 'peer'",
                params![new_s],
                |r| r.get(0),
            )
            .unwrap();
        let incoming: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM friends WHERE user_id = 'peer' AND friend_id = ?1",
                params![new_s],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!((outgoing, incoming), (1, 1));

        let pair_key: String = db
            .query_row("SELECT pair_key FROM dm_pairs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(pair_key, format!("{new_s}:peer"));
    }

    #[test]
    fn username_validator_blocks_postgrest_metacharacters() {
        assert_eq!(validate_new_username("  Lil_Dosto-1 ").unwrap(), "lil_dosto-1");
        for bad in [
            "a",
            "user,or(id.eq.1)",
            "user.name",
            "user&select=*",
            "user=admin",
            "user space",
            "user*wild",
            &"x".repeat(33),
        ] {
            assert!(
                validate_new_username(bad).is_err(),
                "expected invalid/injected username `{bad}` to be rejected"
            );
        }
    }

    #[test]
    fn m10a_auth_session_generation_aborts_stale_refresh_after_sign_out() {
        let gen_before = current_auth_session_gen();
        assert!(!should_abort_stale_refresh(gen_before, current_auth_session_gen()));
        let gen_after = bump_auth_session_gen();
        assert!(gen_after > gen_before);
        assert!(should_abort_stale_refresh(gen_before, current_auth_session_gen()));
        assert!(!should_abort_stale_refresh(gen_after, current_auth_session_gen()));
    }
}
