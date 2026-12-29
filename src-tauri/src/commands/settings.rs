//! Settings IPC commands

use tauri::Manager;
use tauri::State;
use serde::Serialize;
use tracing::info;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;

use crate::state::{AppState, AppSettings};
use crate::error::VeilError;
use crate::crypto::{decrypt_aes_gcm, encrypt_aes_gcm};

const EXPORT_PREFIX: &str = "VEILANON_EXPORT_1.";
const EXPORT_VERSION: u64 = 1;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AboutInfo {
    pub app_name: String,
    pub version: String,
    pub description: String,
    pub developer: String,
    pub developer_url: String,
    pub developer_github: String,
    pub project_github: String,
    pub support_url: String,
    pub license: String,
    pub build_date: String,
    pub rust_version: String,
    pub platform: String,
}

/// Get all application settings
#[tauri::command]
pub async fn get_settings(state: State<'_, AppState>) -> Result<AppSettings, VeilError> {
    let settings = state.settings.read().await;
    Ok(settings.clone())
}

/// Update application settings (supports partial updates cleanly)
#[tauri::command]
pub async fn update_settings(
    new_settings: serde_json::Value,
    state: State<'_, AppState>,
) -> Result<AppSettings, VeilError> {
    let data_dir = state.app.path().app_data_dir()
        .map_err(|_| VeilError::FileError(std::io::Error::new(std::io::ErrorKind::NotFound, "app data dir")))?;

    let (old_show_activity, saved) = {
        let mut settings = state.settings.write().await;
        let prev_show = settings.show_activity;
        let mut current_val = serde_json::to_value(&*settings)
            .map_err(|_| VeilError::SerializationError)?;

        if let (serde_json::Value::Object(ref mut cur_map), serde_json::Value::Object(new_map)) = (&mut current_val, new_settings) {
            let preset_theme_changed = new_map
                .get("presetThemeId")
                .and_then(serde_json::Value::as_str)
                .map(|requested| cur_map.get("presetThemeId").and_then(serde_json::Value::as_str) != Some(requested))
                .unwrap_or(false);
            for (k, v) in new_map {
                if !v.is_null() {
                    cur_map.insert(k, v);
                }
            }
            if preset_theme_changed {
                cur_map.insert("presetThemeUserSelected".to_string(), serde_json::Value::Bool(true));
            }
        }

        let mut merged: AppSettings = serde_json::from_value(current_val)
            .map_err(|_| VeilError::SerializationError)?;
        merged.settings_version = merged
            .settings_version
            .max(crate::state::CURRENT_SETTINGS_VERSION);
        *settings = merged;
        settings.save(&data_dir)?;
        (prev_show, settings.clone())
    };

    let proxy_url = saved.network_privacy.get_effective_proxy_url();
    {
        let mut network = state.network.write().await;
        if let Err(e) = network.api.apply_proxy(proxy_url.as_deref()) {
            tracing::warn!("Failed to apply network proxy dynamically: {}", e);
        }
    }
    if let Err(e) = crate::network::http_pool::apply_proxy(proxy_url.as_deref()) {
        tracing::warn!("Failed to apply shared HTTP pool proxy dynamically: {}", e);
    }

    if old_show_activity != saved.show_activity {
        super::activity::handle_show_activity_changed(state.inner(), saved.show_activity).await;
    }
    super::notifications::refresh_tray_badge_inner(state.inner()).await;

    info!("Settings updated");
    Ok(saved)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartupBehaviorInfo {
    pub start_on_login: bool,
    pub minimize_to_tray: bool,
}

/// Get about information for the About screen
#[tauri::command]
pub async fn get_about_info() -> Result<AboutInfo, VeilError> {
    Ok(AboutInfo {
        app_name: "Velavox".into(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        description: "Velavox, gizlilik ve hız odaklı uçtan uca şifreli masaüstü iletişim platformudur. Based on veilanon © 2026 aegisSoft; modified by LilDosto, 2026 (AGPL-3.0-or-later).".into(),
        developer: "LD Apps".into(),
        developer_url: "https://ttmadethat.shop".into(),
        developer_github: String::new(),
        project_github: "https://github.com/LilDosto/Velavox".into(),
        support_url: String::new(),
        license: "AGPL-3.0-or-later".into(),
        build_date: option_env!("VEILANON_BUILD_DATE").unwrap_or("—").to_string(),
        rust_version: option_env!("RUSTC_VERSION").unwrap_or("stable").to_string(),
        platform: format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH),
    })
}

#[cfg(target_os = "windows")]
const WINDOWS_RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(target_os = "windows")]
const WINDOWS_RUN_VALUE: &str = "LD Chat";

#[cfg(target_os = "windows")]
fn windows_autostart_set(enabled: bool) -> Result<(), VeilError> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    if enabled {
        let exe = std::env::current_exe().map_err(VeilError::FileError)?;
        let quoted_exe = format!("\"{}\"", exe.to_string_lossy());
        let output = std::process::Command::new("reg")
            .args([
                "add",
                WINDOWS_RUN_KEY,
                "/v",
                WINDOWS_RUN_VALUE,
                "/t",
                "REG_SZ",
                "/d",
                &quoted_exe,
                "/f",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(VeilError::FileError)?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(VeilError::InvalidInput(if err.is_empty() {
                "Windows otomatik başlatma kaydı oluşturulamadı.".into()
            } else {
                err
            }));
        }
    } else {
        let _ = std::process::Command::new("reg")
            .args(["delete", WINDOWS_RUN_KEY, "/v", WINDOWS_RUN_VALUE, "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn windows_autostart_read_path() -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

    let subkey: Vec<u16> = r"Software\Microsoft\Windows\CurrentVersion\Run"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let value_name: Vec<u16> = WINDOWS_RUN_VALUE
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut size: u32 = 0;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value_name.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
    };
    if status.0 != 0 || size < 2 {
        return None;
    }
    let mut buf = vec![0u16; (size as usize + 1) / 2];
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value_name.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            Some(&mut size),
        )
    };
    if status.0 != 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let text = String::from_utf16_lossy(&buf[..len]).trim().to_string();
    (!text.is_empty()).then_some(text)
}

pub(crate) fn autostart_path_matches(registered_raw: &str, current_exe: &str) -> bool {
    fn norm(s: &str) -> String {
        let trimmed = s.trim().trim_matches('"').trim().replace('/', "\\");
        trimmed
            .strip_prefix("\\\\?\\")
            .unwrap_or(&trimmed)
            .to_ascii_lowercase()
    }
    let a = norm(registered_raw);
    let b = norm(current_exe);
    !a.is_empty() && a == b
}

/// If Windows autostart is registered to a stale install path (e.g. legacy
/// Program Files MSI copy after moving to LocalAppData NSIS), retarget it
/// silently to the active executable path.
#[cfg(all(target_os = "windows", not(debug_assertions)))]
pub(crate) fn sync_windows_autostart_path() {
    let Some(registered) = windows_autostart_read_path() else {
        return;
    };
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let cur = exe.to_string_lossy();
    if !autostart_path_matches(&registered, &cur) && windows_autostart_set(true).is_ok() {
        info!("Synchronized Windows autostart path to active executable");
    }
}

#[cfg(not(all(target_os = "windows", not(debug_assertions))))]
pub(crate) fn sync_windows_autostart_path() {}

pub(crate) fn detect_legacy_msi_conflict(
    current_exe: &str,
    program_files_exe: Option<&str>,
    program_files_x86_exe: Option<&str>,
    local_appdata_exe_exists: bool,
) -> Option<String> {
    let cur = current_exe.replace('/', "\\").to_ascii_lowercase();
    let running_from_program_files = cur.contains("\\program files\\") || cur.contains("\\program files (x86)\\");
    if running_from_program_files {
        if local_appdata_exe_exists {
            return Some(current_exe.to_string());
        }
        return None;
    }
    program_files_exe
        .or(program_files_x86_exe)
        .map(str::to_string)
}

#[tauri::command]
pub async fn check_legacy_msi_conflict() -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        let exe = std::env::current_exe().ok()?.to_string_lossy().to_string();
        let pf64 = std::env::var_os("ProgramFiles")
            .map(|p| std::path::PathBuf::from(p).join("LD Chat").join("ld-chat.exe"))
            .filter(|p| p.exists())
            .map(|p| p.to_string_lossy().to_string());
        let pf86 = std::env::var_os("ProgramFiles(x86)")
            .map(|p| std::path::PathBuf::from(p).join("LD Chat").join("ld-chat.exe"))
            .filter(|p| p.exists())
            .map(|p| p.to_string_lossy().to_string());
        let local_exists = std::env::var_os("LOCALAPPDATA")
            .map(|p| std::path::PathBuf::from(p).join("LD Chat").join("ld-chat.exe").exists())
            .unwrap_or(false);
        detect_legacy_msi_conflict(&exe, pf64.as_deref(), pf86.as_deref(), local_exists)
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

#[cfg(target_os = "windows")]
fn windows_autostart_is_enabled() -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    std::process::Command::new("reg")
        .args(["query", WINDOWS_RUN_KEY, "/v", WINDOWS_RUN_VALUE])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Read live OS autostart status and tray preference
#[tauri::command]
pub async fn get_startup_behavior(state: State<'_, AppState>) -> Result<StartupBehaviorInfo, VeilError> {
    #[cfg(target_os = "windows")]
    let os_enabled = windows_autostart_is_enabled();
    #[cfg(not(target_os = "windows"))]
    let os_enabled = {
        use tauri_plugin_autostart::ManagerExt;
        state.app.autolaunch().is_enabled().unwrap_or(false)
    };

    let data_dir = state.app.path().app_data_dir()
        .map_err(|_| VeilError::FileError(std::io::Error::new(std::io::ErrorKind::NotFound, "app data dir")))?;

    let mut settings = state.settings.write().await;
    if settings.start_on_login != os_enabled {
        settings.start_on_login = os_enabled;
        let _ = settings.save(&data_dir);
    }

    Ok(StartupBehaviorInfo {
        start_on_login: os_enabled,
        minimize_to_tray: settings.minimize_to_tray,
    })
}

/// Configure startup behavior
#[tauri::command]
pub async fn set_startup_behavior(
    start_on_login: bool,
    minimize_to_tray: bool,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    #[cfg(target_os = "windows")]
    {
        windows_autostart_set(start_on_login)?;
    }
    #[cfg(not(target_os = "windows"))]
    {
        use tauri_plugin_autostart::ManagerExt;
        if start_on_login {
            state
                .app
                .autolaunch()
                .enable()
                .map_err(|e| VeilError::InvalidInput(e.to_string()))?;
        } else {
            let _ = state.app.autolaunch().disable();
        }
    }

    let data_dir = state.app.path().app_data_dir()
        .map_err(|_| VeilError::FileError(std::io::Error::new(std::io::ErrorKind::NotFound, "app data dir")))?;
    let mut settings = state.settings.write().await;
    settings.start_on_login = start_on_login;
    settings.minimize_to_tray = minimize_to_tray;
    settings.save(&data_dir)?;
    Ok(())
}

const MAX_IMPORT_ARCHIVE_BYTES: u64 = 50 * 1024 * 1024;

/// Export user data (GDPR-compliant, encrypted archive)
#[tauri::command]
pub async fn export_data(
    output_path: String,
    state: State<'_, AppState>,
) -> Result<String, VeilError> {
    let db_key = state.get_db_key().await.ok_or(VeilError::Unauthenticated)?;
    let data_dir = state.app.path().app_data_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let safe_output = super::files::validate_user_output_path(&output_path, &data_dir)?;
    let ext = safe_output
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(ext.as_str(), "ldchat" | "veil" | "zip" | "json" | "bak") {
        return Err(VeilError::InvalidInput(
            "Geçersiz dışa aktarma dosya uzantısı.".into(),
        ));
    }

    let (tables, identity) = {
        let db = state.db.read().await;
        let tables = db.export_all_rows()?;
        let identity = tables
            .get("local_identity")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        (tables, identity)
    };

    let settings_val = {
        let settings = state.settings.read().await;
        serde_json::to_value(&*settings).map_err(|_| VeilError::SerializationError)?
    };

    let envelope = serde_json::json!({
        "version": EXPORT_VERSION,
        "exported_at": chrono::Utc::now().timestamp(),
        "identity": identity,
        "settings": settings_val,
        "tables": tables,
    });

    let plaintext = serde_json::to_vec(&envelope).map_err(|_| VeilError::SerializationError)?;
    let (ciphertext, nonce) = encrypt_aes_gcm(&db_key, &plaintext)?;

    let mut payload = ciphertext;
    payload.extend_from_slice(&nonce);
    let file_content = format!("{EXPORT_PREFIX}{}", B64.encode(&payload));

    if let Some(parent) = safe_output.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(&safe_output, file_content).await?;

    let out_str = safe_output.to_string_lossy().to_string();
    info!("Data exported to {}", out_str);
    Ok(out_str)
}

/// Import user data from export archive
#[tauri::command]
pub async fn import_data(
    archive_path: String,
    passphrase: String,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let data_dir = state.app.path().app_data_dir().ok();
    let safe_archive = super::files::validate_readable_user_file(&archive_path, data_dir.as_deref())?;
    let archive_meta = std::fs::metadata(&safe_archive)?;
    if archive_meta.len() == 0 || archive_meta.len() > MAX_IMPORT_ARCHIVE_BYTES {
        return Err(VeilError::FileTooLarge);
    }

    let keys = state
        .keystore
        .load_keys(&passphrase)
        .map_err(|_| VeilError::InvalidPassphrase)?;

    let db_key = match state.get_db_key().await {
        Some(key) => key,
        None => {
            state.set_db_key(keys.db_key).await;
            keys.db_key
        }
    };

    let file_content = std::fs::read_to_string(&safe_archive)?;
    let encoded = file_content
        .strip_prefix(EXPORT_PREFIX)
        .ok_or_else(|| VeilError::InvalidInput("invalid export archive".into()))?;
    let payload = B64
        .decode(encoded)
        .map_err(|_| VeilError::InvalidInput("invalid export archive".into()))?;
    if payload.len() < 12 {
        return Err(VeilError::InvalidInput("invalid export archive".into()));
    }
    let split = payload.len() - 12;
    let plaintext = decrypt_aes_gcm(&db_key, &payload[..split], &payload[split..])?;

    let envelope: serde_json::Value =
        serde_json::from_slice(&plaintext).map_err(|_| VeilError::SerializationError)?;

    let version = envelope
        .get("version")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| VeilError::InvalidInput("missing archive version".into()))?;
    if version != EXPORT_VERSION {
        return Err(VeilError::InvalidInput(format!(
            "unsupported archive version: {version}"
        )));
    }

    let tables = envelope
        .get("tables")
        .ok_or_else(|| VeilError::InvalidInput("missing tables".into()))?;
    {
        let db = state.db.read().await;
        db.import_rows(tables)?;
    }

    if let Some(new_settings) = envelope
        .get("settings")
        .and_then(|s| serde_json::from_value::<AppSettings>(s.clone()).ok())
    {
        let data_dir = state.app.path().app_data_dir().map_err(|_| {
            VeilError::FileError(std::io::Error::new(std::io::ErrorKind::NotFound, "app data dir"))
        })?;
        let mut settings = state.settings.write().await;
        *settings = new_settings;
        settings.save(&data_dir)?;
    }

    info!("Data imported from {}", archive_path);
    Ok(())
}

/// Clear all local data (with confirmation)
#[tauri::command]
pub async fn clear_local_data(
    passphrase: String,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    // Require passphrase verification before wiping
    state.keystore.load_keys(&passphrase)
        .map_err(|_| VeilError::InvalidPassphrase)?;

    let data_dir = state.app.path().app_data_dir()
        .map_err(|_| VeilError::FileError(std::io::Error::new(std::io::ErrorKind::NotFound, "app data dir")))?;

    // In-memory state first — identity, DB key, network token, keystore cache
    *state.identity.write().await = None;
    state.clear_db_key().await;
    state.network.write().await.api.clear_token();
    state.keystore.clear_cached_secrets();

    // Close the SQLite connection so the files can be removed, then delete DB files
    {
        let mut db = state.db.write().await;
        db.force_close()?;
    }
    let db_path = data_dir.join("ldchat.db");
    if db_path.exists() { std::fs::remove_file(&db_path)?; }
    let wal_path = data_dir.join("ldchat.db-wal");
    if wal_path.exists() { std::fs::remove_file(&wal_path)?; }
    let shm_path = data_dir.join("ldchat.db-shm");
    if shm_path.exists() { std::fs::remove_file(&shm_path)?; }

    // Delete settings.json
    let settings_path = data_dir.join("settings.json");
    if settings_path.exists() { std::fs::remove_file(&settings_path)?; }

    // Delete logs & cached media directories recursively
    let logs_dir = data_dir.join("logs");
    if logs_dir.exists() { std::fs::remove_dir_all(&logs_dir)?; }
    for sub in ["avatars", "banners", "blobs"] {
        let dir = data_dir.join(sub);
        if dir.exists() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
    *state.supabase_refresh_token.write().await = None;

    // Keychain entries + salt — last: the point of no return
    state.keystore.delete_keys()?;

    // Reset in-memory settings to defaults (do not save — the file is gone)
    *state.settings.write().await = AppSettings::default();

    info!("Local data cleared");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{autostart_path_matches, detect_legacy_msi_conflict};

    #[test]
    fn autostart_path_matches_normalizes_quotes_case_and_detects_msi_vs_nsis() {
        assert!(autostart_path_matches(
            r#""C:\Users\Alice\AppData\Local\LD Chat\ld-chat.exe""#,
            r"c:\users\alice\appdata\local\ld chat\ld-chat.exe"
        ));
        assert!(autostart_path_matches(
            r"\\?\C:/Users/Alice/AppData/Local/LD Chat/ld-chat.exe",
            r"C:\Users\Alice\AppData\Local\LD Chat\ld-chat.exe"
        ));
        assert!(!autostart_path_matches(
            r#""C:\Program Files\LD Chat\ld-chat.exe""#,
            r"C:\Users\Alice\AppData\Local\LD Chat\ld-chat.exe"
        ));
        assert!(!autostart_path_matches("", r"C:\LD Chat\ld-chat.exe"));
    }

    #[test]
    fn detects_legacy_program_files_msi_conflict() {
        assert_eq!(
            detect_legacy_msi_conflict(
                r"C:\Users\Alice\AppData\Local\LD Chat\ld-chat.exe",
                Some(r"C:\Program Files\LD Chat\ld-chat.exe"),
                None,
                true,
            ),
            Some(r"C:\Program Files\LD Chat\ld-chat.exe".to_string())
        );
        assert_eq!(
            detect_legacy_msi_conflict(
                r"C:\Program Files\LD Chat\ld-chat.exe",
                Some(r"C:\Program Files\LD Chat\ld-chat.exe"),
                None,
                true,
            ),
            Some(r"C:\Program Files\LD Chat\ld-chat.exe".to_string())
        );
        assert_eq!(
            detect_legacy_msi_conflict(
                r"C:\Users\Alice\AppData\Local\LD Chat\ld-chat.exe",
                None,
                None,
                true,
            ),
            None
        );
    }
}
