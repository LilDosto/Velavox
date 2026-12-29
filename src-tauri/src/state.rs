//! Application state — managed by Tauri, shared across commands
//! 
//! SECURITY: AppState holds handles to subsystems.
//! Raw key material is NOT stored here — it lives in KeyStore only.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::RwLock;
use tauri::{AppHandle, Manager};
use anyhow::Result;
use zeroize::Zeroize;

use crate::db::Database;
use crate::crypto::KeyStore;
use crate::crypto::identity::DeviceIdentity;
use crate::network::NetworkManager;
use crate::models::Identity;

pub struct AppState {
    pub app: AppHandle,
    pub db: Arc<RwLock<Database>>,
    pub keystore: Arc<KeyStore>,
    pub network: Arc<RwLock<NetworkManager>>,
    pub identity: Arc<RwLock<Option<Identity>>>,
    /// Private device keys held in memory while authenticated — enables
    /// signing and Double-Ratchet key agreement without re-unlocking the
    /// keychain. Cleared on sign_out; never serialized or logged.
    pub device_identity: Arc<RwLock<Option<DeviceIdentity>>>,
    pub settings: Arc<RwLock<AppSettings>>,
    /// DB encryption key — set after create_identity/load_identity,
    /// cleared on sign_out. NEVER written to disk or logs.
    pub db_key: Arc<RwLock<Option<[u8; 32]>>>,
    /// Failed passphrase attempts since last success — in-memory only.
    /// Drives escalating lockout for brute-force resistance; resets on
    /// successful unlock, sign_out, or process restart.
    pub failed_attempts: AtomicU32,
    /// Set `true` by `sign_out` / `reset_identity` and cleared only by explicit
    /// login/unlock/create/recover so background loops (`ActivityEngine`, queue
    /// flush, presence heartbeat) cannot silently restore a signed-out session.
    pub signed_out: AtomicBool,
    /// Persisted Supabase anonymous-session refresh token (mirror of the
    /// local_identity column). Lets bind_control_plane reuse the SAME
    /// anonymous user across restarts instead of creating a new one.
    pub supabase_refresh_token: Arc<RwLock<Option<String>>>,
    /// Recently modified role_members: key = "{space_id}:{user_id}", value = Instant of last local write.
    /// Prevents Supabase round-trip from overwriting a just-completed local role update.
    pub role_members_modified: Arc<RwLock<HashMap<String, Instant>>>,
    /// Recently modified spaces: key = space_id, value = Instant of last local write (e.g. ownership transfer).
    /// Prevents Supabase round-trip from overwriting a just-completed local space mutation.
    pub spaces_modified: Arc<RwLock<HashMap<String, Instant>>>,
    /// Last explicit user presence status ("online", "away", "dnd", "invisible", "offline").
    /// Owned by Rust so background heartbeats & realtime reconnects mirror the real status even when WebView2 sleeps.
    pub current_presence: Arc<RwLock<String>>,
    /// True while a voice channel or 1:1 direct call is active (prevents tray LOW memory mode).
    pub voice_session_active: AtomicBool,
    /// True while Watch Together is open (prevents tray LOW memory mode from interrupting playback).
    pub watch_together_active: AtomicBool,
}

pub const CURRENT_SETTINGS_VERSION: u32 = 2;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AppSettings {
    #[serde(default)]
    pub settings_version: u32,
    // Privacy
    pub presence_visibility: PresenceVisibility,
    pub show_read_receipts: bool,
    pub show_typing_indicator: bool,
    pub auto_download_media: bool,
    pub link_previews: bool,
    pub notification_preview: NotificationPreview,
    pub telemetry_enabled: bool,
    /// Kayıt tarihi profilde görünsün mü? Açıkken herkes görür; kapalıyken
    /// yalnızca kullanıcının kendisi görür.
    pub show_join_date: bool,
    /// "Şu An Dinliyor / Oynuyor" aktivitesi (yerel tespit + eşlere yayın).
    pub show_activity: bool,
    /// Ağ & Bağlantı Gizliliği (Tor / Proxy / WireGuard)
    pub network_privacy: NetworkPrivacySettings,

    // Appearance
    pub theme: Theme,
    pub font_size: u8,
    pub reduce_motion: bool,
    pub compact_mode: bool,
    pub accent_color: Option<String>,
    pub amoled_mode: bool,
    pub preset_theme_id: String,
    /// True only when a user explicitly selected the preset, including the old default.
    pub preset_theme_user_selected: bool,
    pub custom_theme_name: String,
    pub custom_css: String,
    pub custom_css_enabled: bool,
    pub custom_bg_image: String,
    pub custom_bg_video: String,
    pub custom_bg_opacity: f32,
    pub saved_themes: String,  // JSON string of saved themes array

    // Notifications
    pub desktop_notifications: bool,
    pub notification_sound: bool,
    pub mention_only: bool,
    pub notification_volume: Option<u8>,
    pub sound_messages: bool,
    pub sound_mentions: bool,
    pub sound_friends: bool,
    pub sound_calls: bool,
    pub dnd_suppress_notifications: bool,

    // Audio/Video
    pub input_device_id: Option<String>,
    pub output_device_id: Option<String>,
    pub video_device_id: Option<String>,
    pub noise_suppression: bool,
    pub noise_suppression_mode: NoiseSuppressionMode,
    pub echo_cancellation: bool,
    pub auto_gain_control: bool,
    pub push_to_talk: bool,
    pub push_to_talk_key: Option<String>,
    pub mirror_camera: bool,

    // System
    pub start_on_login: bool,
    pub minimize_to_tray: bool,
    pub close_to_tray: bool,
    pub hardware_acceleration: bool,
    pub language: String,
    /// Uygulama açılışında GitHub'dan yeni sürüm kontrolü yapılsın mı?
    pub auto_update_check: bool,
    /// Son görülen uzak commit SHA'sı; aynı sürüm numarasına rağmen yeniden
    /// derlenen asset'leri tespit etmek için updater tarafından güncellenir.
    #[serde(default)]
    pub last_seen_commit: Option<String>,
    /// Bu cihazda oturum parolası OS anahtar kasasında saklanıp açılışta
    /// sorulmadan oturum açılsın mı? (remember_passphrase)
    pub auto_unlock: bool,
    /// DM gizliliği: herkes, yalnızca arkadaşlar, aynı sunucudakiler, kimse
    pub dm_privacy: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Default)]
#[serde(rename_all = "snake_case")]
pub enum NetworkProxyMode {
    #[default]
    Direct,
    Tor,
    CustomSocks,
    CustomHttp,
    Wireguard,
    CloudflareWarp,
    Shadowsocks,
}

/// Parsed Shadowsocks (SIP002) settings. The app routes traffic through the
/// local `ss-local` SOCKS5 endpoint; these fields are the profile metadata and
/// the endpoint the local client exposes.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ShadowsocksSettings {
    pub server: String,
    pub port: u16,
    pub method: String,
    pub password: String,
    /// Full `ss://` URI as pasted by the user (kept for re-editing).
    pub uri: Option<String>,
    /// Local SOCKS5 port exposed by `ss-local`.
    pub local_port: u16,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct NetworkPrivacySettings {
    pub mode: NetworkProxyMode,
    pub proxy_host: String,
    pub proxy_port: u16,
    pub strict_mode: bool,
    pub route_app_only: bool,
    pub custom_proxy_url: Option<String>,
    pub wireguard_profile: Option<String>,
    pub shadowsocks: Option<ShadowsocksSettings>,
    pub auto_start_tor: bool,
    pub verify_exit_node: bool,
    pub tor_bridge_type: Option<String>,
    pub active_preset: Option<String>,
    pub wireguard_endpoint: Option<String>,
    pub wireguard_public_key: Option<String>,
    pub wireguard_allowed_ips: Option<String>,
}

impl Default for NetworkPrivacySettings {
    fn default() -> Self {
        Self {
            mode: NetworkProxyMode::Direct,
            proxy_host: "127.0.0.1".to_string(),
            proxy_port: 9050,
            strict_mode: false,
            route_app_only: true,
            custom_proxy_url: None,
            wireguard_profile: None,
            shadowsocks: None,
            auto_start_tor: false,
            verify_exit_node: true,
            tor_bridge_type: None,
            active_preset: None,
            wireguard_endpoint: None,
            wireguard_public_key: None,
            wireguard_allowed_ips: None,
        }
    }
}

impl NetworkPrivacySettings {
    pub fn get_effective_proxy_url(&self) -> Option<String> {
        match self.mode {
            NetworkProxyMode::Direct | NetworkProxyMode::Wireguard => None,
            NetworkProxyMode::Tor => {
                let host = if self.proxy_host.trim().is_empty() { "127.0.0.1" } else { self.proxy_host.trim() };
                let port = if self.proxy_port == 0 { 9050 } else { self.proxy_port };
                Some(format!("socks5h://{}:{}", host, port))
            }
            NetworkProxyMode::CloudflareWarp => {
                // Cloudflare WARP local proxy mode (typically on localhost socks5 port or direct warp tunnel)
                if let Some(custom) = &self.custom_proxy_url {
                    if !custom.trim().is_empty() {
                        let trimmed = custom.trim();
                        if !trimmed.starts_with("socks5://") && !trimmed.starts_with("socks5h://") && !trimmed.starts_with("http://") {
                            return Some(format!("socks5h://{}", trimmed));
                        }
                        return Some(trimmed.to_string());
                    }
                }
                let host = if self.proxy_host.trim().is_empty() { "127.0.0.1" } else { self.proxy_host.trim() };
                let port = if self.proxy_port == 0 { 40000 } else { self.proxy_port };
                Some(format!("socks5h://{}:{}", host, port))
            }
            NetworkProxyMode::Shadowsocks => {
                // `ss-local` exposes a local SOCKS5 listener; route through it.
                let port = match self.shadowsocks.as_ref().map(|s| s.local_port).unwrap_or(0) {
                    0 => {
                        if self.proxy_port == 0 {
                            1080
                        } else {
                            self.proxy_port
                        }
                    }
                    p => p,
                };
                let host = if self.proxy_host.trim().is_empty() { "127.0.0.1" } else { self.proxy_host.trim() };
                Some(format!("socks5h://{}:{}", host, port))
            }
            NetworkProxyMode::CustomSocks => {
                if let Some(custom) = &self.custom_proxy_url {
                    if !custom.trim().is_empty() {
                        let trimmed = custom.trim();
                        if !trimmed.starts_with("socks5://") && !trimmed.starts_with("socks5h://") {
                            return Some(format!("socks5h://{}", trimmed));
                        }
                        return Some(trimmed.to_string());
                    }
                }
                let host = if self.proxy_host.trim().is_empty() { "127.0.0.1" } else { self.proxy_host.trim() };
                let port = if self.proxy_port == 0 { 1080 } else { self.proxy_port };
                Some(format!("socks5h://{}:{}", host, port))
            }
            NetworkProxyMode::CustomHttp => {
                if let Some(custom) = &self.custom_proxy_url {
                    if !custom.trim().is_empty() {
                        let trimmed = custom.trim();
                        if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
                            return Some(format!("http://{}", trimmed));
                        }
                        return Some(trimmed.to_string());
                    }
                }
                let host = if self.proxy_host.trim().is_empty() { "127.0.0.1" } else { self.proxy_host.trim() };
                let port = if self.proxy_port == 0 { 8080 } else { self.proxy_port };
                Some(format!("http://{}:{}", host, port))
            }
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Default)]
#[serde(rename_all = "snake_case")]
pub enum NotificationPreview {
    Full,
    Sender,
    #[default]
    None,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum PresenceVisibility {
    Everyone,
    ContactsOnly,
    Nobody,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    Dark,
    Light,
    System,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Default)]
#[serde(rename_all = "snake_case")]
pub enum NoiseSuppressionMode {
    Off,
    Webrtc,
    #[default]
    Rnnoise,
    Deepfilternet3,
}

impl Default for AppSettings {
    fn default() -> Self {
        // Privacy-first defaults
        Self {
            settings_version: CURRENT_SETTINGS_VERSION,
            presence_visibility: PresenceVisibility::ContactsOnly,
            show_read_receipts: false,
            show_typing_indicator: true,
            auto_download_media: true,
            link_previews: false,
            notification_preview: NotificationPreview::None,
            telemetry_enabled: false,
            show_join_date: false,
            show_activity: true,
            network_privacy: NetworkPrivacySettings::default(),
            theme: Theme::Dark,
            font_size: 14,
            reduce_motion: false,
            compact_mode: false,
            accent_color: None,
            amoled_mode: false,
            preset_theme_id: "royal-indigo".to_string(),
            preset_theme_user_selected: false,
            custom_theme_name: "Kişisel Tema".to_string(),
            custom_css: String::new(),
            custom_css_enabled: false,
            custom_bg_image: String::new(),
            custom_bg_video: String::new(),
            custom_bg_opacity: 0.26,
            saved_themes: String::new(),
            desktop_notifications: true,
            notification_sound: true,
            mention_only: false,
            notification_volume: Some(80),
            sound_messages: true,
            sound_mentions: true,
            sound_friends: true,
            sound_calls: true,
            dnd_suppress_notifications: true,
            input_device_id: None,
            output_device_id: None,
            video_device_id: None,
            noise_suppression: true,
            noise_suppression_mode: NoiseSuppressionMode::Rnnoise,
            echo_cancellation: true,
            auto_gain_control: true,
            push_to_talk: false,
            push_to_talk_key: None,
            mirror_camera: true,
            start_on_login: false,
            minimize_to_tray: true,
            close_to_tray: true,
            hardware_acceleration: true,
            language: "tr".to_string(),
            auto_update_check: true,
            last_seen_commit: None,
            auto_unlock: false,
            dm_privacy: "everyone".to_string(),
        }
    }
}

impl AppState {
    pub fn new(app: AppHandle) -> Result<Self> {
        let data_dir = app.path().app_data_dir()?;
        std::fs::create_dir_all(&data_dir)?;

        let db = Database::open(&data_dir.join("ldchat.db"))?;
        db.run_migrations()?;
        let keystore = KeyStore::new(&data_dir)?;
        let mut network = NetworkManager::new();
        let settings = AppSettings::load(&data_dir).unwrap_or_default();
        if let Some(proxy_url) = settings.network_privacy.get_effective_proxy_url() {
            let _ = network.api.apply_proxy(Some(&proxy_url));
            let _ = crate::network::http_pool::apply_proxy(Some(&proxy_url));
        }

        Ok(Self {
            app,
            db: Arc::new(RwLock::new(db)),
            keystore: Arc::new(keystore),
            network: Arc::new(RwLock::new(network)),
            identity: Arc::new(RwLock::new(None)),
            device_identity: Arc::new(RwLock::new(None)),
            settings: Arc::new(RwLock::new(settings)),
            db_key: Arc::new(RwLock::new(None)),
            failed_attempts: AtomicU32::new(0),
            signed_out: AtomicBool::new(false),
            supabase_refresh_token: Arc::new(RwLock::new(None)),
            role_members_modified: Arc::new(RwLock::new(HashMap::new())),
            spaces_modified: Arc::new(RwLock::new(HashMap::new())),
            current_presence: Arc::new(RwLock::new("online".to_string())),
            voice_session_active: AtomicBool::new(false),
            watch_together_active: AtomicBool::new(false),
        })
    }

    /// Current DB encryption key (authenticated sessions only)
    pub async fn get_db_key(&self) -> Option<[u8; 32]> {
        *self.db_key.read().await
    }

    /// Mark whether the user explicitly signed out (prevents background auto-restore).
    pub fn set_signed_out(&self, signed_out: bool) {
        self.signed_out.store(signed_out, Ordering::SeqCst);
    }

    pub fn is_signed_out(&self) -> bool {
        self.signed_out.load(Ordering::SeqCst)
    }

    /// Get the current authenticated identity, or restore from local SQLite database if available
    pub async fn get_or_restore_identity(&self) -> Option<Identity> {
        if self.is_signed_out() {
            return None;
        }
        let current = self.identity.read().await.clone();
        if current.is_some() {
            return current;
        }

        // Only restore if keystore actually holds identity key material
        if !self.keystore.has_identity() {
            return None;
        }

        // Fallback: restore from local_identity table in SQLite
        let restored = {
            let db = self.db.read().await;
            let base = db.query_row(
                "SELECT id, username, display_name, avatar_hash, banner_hash, profile_gradient, dh_public_key, signing_public_key, device_id FROM local_identity LIMIT 1",
                [],
                |r| {
                    let id_str: String = r.get(0)?;
                    let id = uuid::Uuid::parse_str(&id_str).map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))?;
                    let username: String = r.get(1)?;
                    let display_name: String = r.get(2)?;
                    let avatar_hash: Option<String> = r.get(3)?;
                    let banner_hash: Option<String> = r.get(4)?;
                    let profile_gradient: Option<String> = r.get(5)?;
                    let identity_key_public: String = r.get(6)?;
                    let signing_key_public: String = r.get(7)?;
                    let device_id_str: String = r.get(8)?;
                    let device_id = uuid::Uuid::parse_str(&device_id_str).map_err(|e| rusqlite::Error::FromSqlConversionFailure(8, rusqlite::types::Type::Text, Box::new(e)))?;
                    Ok((id, username, display_name, avatar_hash, banner_hash, profile_gradient, identity_key_public, signing_key_public, device_id))
                },
            ).ok();
            base.map(|(id, username, display_name, avatar_hash, banner_hash, profile_gradient, identity_key_public, signing_key_public, device_id)| {
                let (total_game_seconds, total_music_seconds, show_activity_badges) =
                    db.get_local_activity_badges(&id).unwrap_or((0, 0, true));
                let (unique_games_count, unique_artists_count) =
                    db.get_local_activity_discovery_counts(&id).unwrap_or((0, 0));
                Identity {
                    id,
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
                    identity_key_public,
                    signing_key_public,
                    created_at: chrono::Utc::now(),
                    device_id,
                }
            })
        };

        if let Some(ref identity) = restored {
            *self.identity.write().await = Some(identity.clone());
        }

        if self.db_key.read().await.is_none() {
            if let Some(passphrase) = self.keystore.load_auto_unlock() {
                if let Ok(keys) = self.keystore.load_keys(&passphrase) {
                    *self.db_key.write().await = Some(keys.db_key);
                    *self.device_identity.write().await = Some(DeviceIdentity::from_bytes(keys.dh_private, keys.signing_private));
                }
            }
        }

        restored
    }

    /// Set the DB encryption key in memory
    pub async fn set_db_key(&self, key: [u8; 32]) {
        *self.db_key.write().await = Some(key);
    }

    /// Clear and zeroize the DB encryption key (sign out)
    pub async fn clear_db_key(&self) {
        let mut guard = self.db_key.write().await;
        if let Some(mut key) = guard.take() {
            key.zeroize();
        }
    }
}

impl AppSettings {
    fn load(data_dir: &std::path::Path) -> Option<Self> {
        let path = data_dir.join("settings.json");
        let content = std::fs::read_to_string(path).ok()?;
        let raw: serde_json::Value = serde_json::from_str(&content).ok()?;
        let mut settings: Self = serde_json::from_value(raw.clone()).ok()?;
        // Backward compatibility: preserve explicit `noiseSuppression: false`
        // from legacy settings files that predate `noiseSuppressionMode`.
        if raw.get("noiseSuppressionMode").is_none() && !settings.noise_suppression {
            settings.noise_suppression_mode = NoiseSuppressionMode::Off;
        }
        let stored_version = raw
            .get("settingsVersion")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32;
        if stored_version < 1 {
            if !settings.auto_download_media {
                settings.auto_download_media = true;
            }
            if settings.noise_suppression_mode == NoiseSuppressionMode::Deepfilternet3 {
                settings.noise_suppression_mode = NoiseSuppressionMode::Rnnoise;
            }
        }
        if stored_version < 2 {
            if settings.preset_theme_id == "ld-obsidian" && !settings.preset_theme_user_selected {
                settings.preset_theme_id = "royal-indigo".to_string();
            } else if settings.preset_theme_id != "ld-obsidian" {
                settings.preset_theme_user_selected = true;
            }
        }
        if stored_version < CURRENT_SETTINGS_VERSION {
            settings.settings_version = CURRENT_SETTINGS_VERSION;
            let _ = settings.save(data_dir);
        } else {
            settings.settings_version = stored_version;
        }
        Some(settings)
    }

    pub fn save(&self, data_dir: &std::path::Path) -> Result<()> {
        let path = data_dir.join("settings.json");
        let content = serde_json::to_string_pretty(self)?;
        std::fs::write(path, content)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_preview_serializes_to_snake_case() {
        assert_eq!(
            serde_json::to_string(&NotificationPreview::None).unwrap(),
            "\"none\""
        );
        assert_eq!(
            serde_json::to_string(&NotificationPreview::Full).unwrap(),
            "\"full\""
        );
        assert_eq!(
            serde_json::to_string(&NotificationPreview::Sender).unwrap(),
            "\"sender\""
        );
    }

    #[test]
    fn notification_preview_deserializes_from_snake_case() {
        assert_eq!(
            serde_json::from_str::<NotificationPreview>("\"none\"").unwrap(),
            NotificationPreview::None
        );
        assert_eq!(
            serde_json::from_str::<NotificationPreview>("\"full\"").unwrap(),
            NotificationPreview::Full
        );
        assert_eq!(
            serde_json::from_str::<NotificationPreview>("\"sender\"").unwrap(),
            NotificationPreview::Sender
        );
    }

    #[test]
    fn presence_visibility_serializes_to_snake_case() {
        assert_eq!(
            serde_json::to_string(&PresenceVisibility::ContactsOnly).unwrap(),
            "\"contacts_only\""
        );
    }

    #[test]
    fn app_settings_defaults_are_privacy_first() {
        let settings = AppSettings::default();
        assert_eq!(settings.notification_preview, NotificationPreview::None);
        assert!(settings.accent_color.is_none());
    }

    #[test]
    fn app_settings_json_round_trip() {
        let settings = AppSettings::default();
        let json = serde_json::to_string(&settings).unwrap();
        let decoded: AppSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(settings, decoded);
    }

    #[test]
    fn app_settings_round_trip_with_accent_color() {
        let settings = AppSettings {
            accent_color: Some("#7c3aed".to_string()),
            ..AppSettings::default()
        };
        let json = serde_json::to_string(&settings).unwrap();
        let decoded: AppSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.accent_color.as_deref(), Some("#7c3aed"));
        assert_eq!(settings, decoded);
    }

    #[test]
    fn app_settings_partial_deserialize_uses_defaults() {
        let json = r##"{"notificationPreview":"sender","accentColor":"#7c3aed"}"##;
        let settings: AppSettings = serde_json::from_str(json).unwrap();
        assert_eq!(settings.notification_preview, NotificationPreview::Sender);
        assert_eq!(settings.accent_color.as_deref(), Some("#7c3aed"));
        assert_eq!(settings.presence_visibility, PresenceVisibility::ContactsOnly);
        assert!(!settings.link_previews);
        assert_eq!(settings.network_privacy.mode, NetworkProxyMode::Direct);
    }

    #[test]
    fn network_privacy_effective_proxy_url_computation() {
        let tor_settings = NetworkPrivacySettings {
            mode: NetworkProxyMode::Tor,
            proxy_host: "127.0.0.1".to_string(),
            proxy_port: 9050,
            ..NetworkPrivacySettings::default()
        };
        assert_eq!(
            tor_settings.get_effective_proxy_url(),
            Some("socks5h://127.0.0.1:9050".to_string())
        );

        let custom_socks = NetworkPrivacySettings {
            mode: NetworkProxyMode::CustomSocks,
            custom_proxy_url: Some("socks5h://10.0.0.1:1080".to_string()),
            ..NetworkPrivacySettings::default()
        };
        assert_eq!(
            custom_socks.get_effective_proxy_url(),
            Some("socks5h://10.0.0.1:1080".to_string())
        );

        let direct = NetworkPrivacySettings {
            mode: NetworkProxyMode::Direct,
            ..NetworkPrivacySettings::default()
        };
        assert_eq!(direct.get_effective_proxy_url(), None);
    }

    #[test]
    fn app_settings_theme_fields_default_and_roundtrip() {
        let mut settings = AppSettings::default();
        assert_eq!(settings.preset_theme_id, "royal-indigo");
        assert_eq!(settings.custom_theme_name, "Kişisel Tema");
        assert_eq!(settings.custom_css, "");
        assert!(!settings.custom_css_enabled);
        assert_eq!(settings.custom_bg_opacity, 0.26);

        settings.preset_theme_id = "obsidian-cyan".to_string();
        settings.custom_css = ":root { --veil-brand: #00ffff; }".to_string();
        settings.custom_css_enabled = true;
        settings.custom_bg_image = "https://example.com/bg.jpg".to_string();
        settings.custom_bg_opacity = 0.40;

        let json = serde_json::to_string(&settings).unwrap();
        let decoded: AppSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.preset_theme_id, "obsidian-cyan");
        assert_eq!(decoded.custom_css, ":root { --veil-brand: #00ffff; }");
        assert!(decoded.custom_css_enabled);
        assert_eq!(decoded.custom_bg_image, "https://example.com/bg.jpg");
        assert_eq!(decoded.custom_bg_opacity, 0.40);
        assert_eq!(settings, decoded);
    }

    #[test]
    fn app_settings_legacy_json_without_theme_fields() {
        let legacy_json = r#"{"notificationPreview":"none","fontSize":16}"#;
        let decoded: AppSettings = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(decoded.font_size, 16);
        assert_eq!(decoded.preset_theme_id, "royal-indigo");
        assert_eq!(decoded.custom_theme_name, "Kişisel Tema");
        assert_eq!(decoded.custom_css, "");
        assert!(!decoded.custom_css_enabled);
        assert_eq!(decoded.custom_bg_opacity, 0.26);
    }

    #[test]
    fn app_settings_all_theme_css_fields_default_empty() {
        let settings = AppSettings::default();
        assert!(settings.custom_css.is_empty(), "custom_css should default to empty string");
        assert!(settings.custom_bg_image.is_empty(), "custom_bg_image should default to empty");
        assert!(settings.custom_bg_video.is_empty(), "custom_bg_video should default to empty");
        assert_eq!(settings.custom_bg_opacity, 0.26, "custom_bg_opacity should default to 0.26");
        assert!(!settings.custom_css_enabled, "custom_css_enabled should default to false");
        assert_eq!(settings.preset_theme_id.as_str(), "royal-indigo", "preset should default to Royal Indigo");
    }

    #[test]
    fn noise_suppression_mode_serde_and_defaults() {
        assert_eq!(
            serde_json::to_string(&NoiseSuppressionMode::Deepfilternet3).unwrap(),
            "\"deepfilternet3\""
        );
        assert_eq!(
            serde_json::to_string(&NoiseSuppressionMode::Rnnoise).unwrap(),
            "\"rnnoise\""
        );
        assert_eq!(
            serde_json::to_string(&NoiseSuppressionMode::Webrtc).unwrap(),
            "\"webrtc\""
        );
        assert_eq!(
            serde_json::to_string(&NoiseSuppressionMode::Off).unwrap(),
            "\"off\""
        );

        let settings = AppSettings::default();
        assert_eq!(settings.noise_suppression_mode, NoiseSuppressionMode::Rnnoise);
        assert!(settings.noise_suppression);
        assert!(settings.auto_gain_control);

        let partial = r#"{"noiseSuppressionMode":"rnnoise","autoGainControl":false}"#;
        let decoded: AppSettings = serde_json::from_str(partial).unwrap();
        assert_eq!(decoded.noise_suppression_mode, NoiseSuppressionMode::Rnnoise);
        assert!(!decoded.auto_gain_control);
    }

    #[test]
    fn app_settings_load_migrates_v0_defaults_once_and_preserves_v1_manual_choices() {
        let dir = std::env::temp_dir().join(format!("ldchat_settings_mig_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        // Legacy v0 settings file (no settingsVersion) with old defaults
        let v0_json = serde_json::json!({
            "autoDownloadMedia": false,
            "noiseSuppression": true,
            "noiseSuppressionMode": "deepfilternet3",
            "linkPreviews": false
        });
        std::fs::write(dir.join("settings.json"), v0_json.to_string()).unwrap();

        let migrated = AppSettings::load(&dir).expect("load migrated v0");
        assert_eq!(migrated.settings_version, CURRENT_SETTINGS_VERSION);
        assert!(migrated.auto_download_media, "v0 false -> true on one-time migration");
        assert_eq!(migrated.noise_suppression_mode, NoiseSuppressionMode::Rnnoise);

        // Verify persisted JSON now records settingsVersion: 1
        let disk_val: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(
            disk_val.get("settingsVersion").and_then(|v| v.as_u64()),
            Some(CURRENT_SETTINGS_VERSION as u64)
        );

        // User explicitly toggles them back in v1 -> reload must NOT override manual choices
        let mut manual = migrated;
        manual.auto_download_media = false;
        manual.noise_suppression_mode = NoiseSuppressionMode::Deepfilternet3;
        manual.save(&dir).unwrap();

        let reloaded = AppSettings::load(&dir).expect("reload v1");
        assert_eq!(reloaded.settings_version, CURRENT_SETTINGS_VERSION);
        assert!(!reloaded.auto_download_media, "v1 manual false must be preserved");
        assert_eq!(
            reloaded.noise_suppression_mode,
            NoiseSuppressionMode::Deepfilternet3,
            "v1 manual deepfilternet3 must be preserved"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_settings_v1_migration_changes_only_unselected_legacy_theme_default() {
        let root = std::env::temp_dir().join(format!("ldchat_theme_mig_{}", uuid::Uuid::new_v4()));
        let default_dir = root.join("default");
        let manual_dir = root.join("manual-default");
        let custom_dir = root.join("custom");
        for dir in [&default_dir, &manual_dir, &custom_dir] {
            std::fs::create_dir_all(dir).unwrap();
        }

        let mut old_default = AppSettings::default();
        old_default.settings_version = 1;
        old_default.preset_theme_id = "ld-obsidian".to_string();
        old_default.preset_theme_user_selected = false;
        old_default.auto_download_media = false;
        old_default.noise_suppression_mode = NoiseSuppressionMode::Deepfilternet3;
        old_default.save(&default_dir).unwrap();
        let migrated = AppSettings::load(&default_dir).unwrap();
        assert_eq!(migrated.preset_theme_id, "royal-indigo");
        assert!(!migrated.auto_download_media, "v2 theme migration must not rerun v0 defaults");
        assert_eq!(migrated.noise_suppression_mode, NoiseSuppressionMode::Deepfilternet3);

        let mut selected_default = AppSettings::default();
        selected_default.settings_version = 1;
        selected_default.preset_theme_id = "ld-obsidian".to_string();
        selected_default.preset_theme_user_selected = true;
        selected_default.save(&manual_dir).unwrap();
        let manual = AppSettings::load(&manual_dir).unwrap();
        assert_eq!(manual.preset_theme_id, "ld-obsidian");
        assert!(manual.preset_theme_user_selected);

        let mut selected_custom = AppSettings::default();
        selected_custom.settings_version = 1;
        selected_custom.preset_theme_id = "obsidian-cyan".to_string();
        selected_custom.save(&custom_dir).unwrap();
        let custom = AppSettings::load(&custom_dir).unwrap();
        assert_eq!(custom.preset_theme_id, "obsidian-cyan");
        assert!(custom.preset_theme_user_selected);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn b7_and_b8_sign_out_and_auto_unlock_invariants() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let state_src = std::fs::read_to_string(root.join("src/state.rs")).unwrap();
        let restore_start = state_src.find("pub async fn get_or_restore_identity").unwrap();
        let restore_slice = &state_src[restore_start..restore_start + 260];
        assert!(
            restore_slice.contains("if self.is_signed_out()"),
            "B7: get_or_restore_identity must short-circuit when signed_out is set"
        );

        let auth_src = std::fs::read_to_string(root.join("src/commands/auth.rs")).unwrap();

        // B7: sign_out and reset_identity must set signed_out = true.
        let sign_out_start = auth_src.find("pub async fn sign_out").unwrap();
        let sign_out_slice = &auth_src[sign_out_start..sign_out_start + 500];
        assert!(sign_out_slice.contains("state.set_signed_out(true)"));

        // B8: try_auto_unlock must NEVER call delete_keys() on failure.
        let auto_start = auth_src.find("pub async fn try_auto_unlock").unwrap();
        let auto_end = auth_src.find("pub async fn set_auto_unlock").unwrap();
        let auto_slice = &auth_src[auto_start..auto_end];
        assert!(
            !auto_slice.contains("delete_keys"),
            "B8: try_auto_unlock must never delete local identity_keys on failure"
        );
        assert!(auto_slice.contains("clear_auto_unlock"));

        // B8: recover_identity must clear stale auto_unlock after re-wrapping keys.
        let recover_start = auth_src.find("pub async fn recover_identity").unwrap();
        let recover_end = auth_src[recover_start..]
            .find("\n#[tauri::command]")
            .map(|offset| recover_start + offset)
            .unwrap_or(auth_src.len());
        let recover_slice = &auth_src[recover_start..recover_end];
        assert!(
            recover_slice.contains("clear_auto_unlock"),
            "B8: recover_identity must clear stale auto_unlock token"
        );
    }
}
