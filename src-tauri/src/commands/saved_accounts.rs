//! Saved accounts: OS keyring password + non-sensitive SQLite metadata.
//!
//! The password never leaves the Rust process: the frontend only ever sees
//! `SavedAccountInfo` (no password field) and one-click login runs entirely in
//! `login_with_saved_account`.

use serde::Serialize;
use tauri::State;

use crate::commands::auth::{IdentityResponse, LoginCredentialsInput};
use crate::db::Database;
use crate::error::{VeilError, VeilResult};
use crate::models::Identity;
use crate::state::AppState;

const KEYRING_SERVICE: &str = "com.lildosto.ldchat.saved_accounts";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedAccountInfo {
    pub account_key: String,
    pub user_id: String,
    pub username: String,
    pub display_name: String,
    pub avatar_hash: Option<String>,
    pub profile_gradient: Option<String>,
    pub last_used_at: i64,
    pub has_saved_password: bool,
}

fn normalize(username: &str) -> String {
    username.trim().to_lowercase()
}

fn ensure_table(db: &Database) -> VeilResult<()> {
    db.execute(
        "CREATE TABLE IF NOT EXISTS saved_accounts (
            account_key      TEXT PRIMARY KEY,
            user_id          TEXT NOT NULL,
            username         TEXT NOT NULL,
            display_name     TEXT NOT NULL,
            avatar_hash      TEXT,
            profile_gradient TEXT,
            last_used_at     INTEGER NOT NULL DEFAULT 0
        )",
        [],
    )?;
    Ok(())
}

fn read_rows(db: &Database) -> VeilResult<Vec<SavedAccountInfo>> {
    ensure_table(db)?;
    db.query_map(
        "SELECT account_key, user_id, username, display_name, avatar_hash, profile_gradient, last_used_at
         FROM saved_accounts ORDER BY last_used_at DESC, username ASC",
        [],
        |row| {
            Ok(SavedAccountInfo {
                account_key: row.get(0)?,
                user_id: row.get(1)?,
                username: row.get(2)?,
                display_name: row.get(3)?,
                avatar_hash: row.get(4)?,
                profile_gradient: row.get(5)?,
                last_used_at: row.get(6)?,
                has_saved_password: false,
            })
        },
    )
}

fn write_row(
    db: &Database,
    account_key: &str,
    user_id: &str,
    username: &str,
    display_name: &str,
    avatar_hash: Option<&str>,
    profile_gradient: Option<&str>,
) -> VeilResult<()> {
    ensure_table(db)?;
    db.execute(
        "INSERT INTO saved_accounts
            (account_key, user_id, username, display_name, avatar_hash, profile_gradient, last_used_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER))
         ON CONFLICT(account_key) DO UPDATE SET
            user_id = excluded.user_id,
            username = excluded.username,
            display_name = excluded.display_name,
            avatar_hash = excluded.avatar_hash,
            profile_gradient = excluded.profile_gradient,
            last_used_at = unixepoch()",
        rusqlite::params![account_key, user_id, username, display_name, avatar_hash, profile_gradient],
    )?;
    Ok(())
}

fn delete_row(db: &Database, account_key: &str) -> VeilResult<()> {
    ensure_table(db)?;
    db.execute(
        "DELETE FROM saved_accounts WHERE account_key = ?1",
        rusqlite::params![account_key],
    )?;
    Ok(())
}

fn keyring_entry(account_key: &str) -> Result<keyring::Entry, VeilError> {
    keyring::Entry::new(KEYRING_SERVICE, account_key)
        .map_err(|e| VeilError::Network(format!("OS keyring unavailable: {e}")))
}

fn save_password(account_key: &str, password: &str) -> VeilResult<()> {
    keyring_entry(account_key)?
        .set_password(password)
        .map_err(|e| VeilError::Network(format!("Could not save password to OS keyring: {e}")))
}

fn read_password(account_key: &str) -> VeilResult<String> {
    keyring_entry(account_key)?
        .get_password()
        .map_err(|_| VeilError::InvalidInput("INVALID_SAVED_CREDENTIALS".into()))
}

fn delete_password(account_key: &str) {
    if let Ok(entry) = keyring_entry(account_key) {
        let _ = entry.delete_credential();
    }
}

/// Persist an already-unlocked identity (local vault unlock path) without
/// asking the user to type the username again.
pub(crate) async fn remember_identity(
    state: &AppState,
    identity: &Identity,
    password: &str,
) -> VeilResult<()> {
    let key = normalize(&identity.username);
    save_password(&key, password)?;
    let db = state.db.read().await;
    write_row(
        &db,
        &key,
        &identity.id.to_string(),
        &identity.username,
        &identity.display_name,
        identity.avatar_hash.as_deref(),
        identity.profile_gradient.as_deref(),
    )
}

/// Persist the password in the OS keyring and refresh the metadata row after a
/// successful credential login.
pub(crate) async fn remember(
    state: &AppState,
    identity: &IdentityResponse,
    password: &str,
) -> VeilResult<()> {
    let key = normalize(&identity.username);
    save_password(&key, password)?;
    let db = state.db.read().await;
    write_row(
        &db,
        &key,
        &identity.id,
        &identity.username,
        &identity.display_name,
        identity.avatar_hash.as_deref(),
        identity.profile_gradient.as_deref(),
    )
}

/// Keep an existing saved-account card in sync after `update_profile`.
pub(crate) async fn sync_profile(
    state: &AppState,
    user_id: &str,
    old_username: &str,
    new_username: &str,
    display_name: &str,
    avatar_hash: Option<&str>,
    profile_gradient: Option<&str>,
) {
    let old_key = normalize(old_username);
    let new_key = normalize(new_username);
    let db = state.db.read().await;
    let exists = db
        .query_row(
            "SELECT 1 FROM saved_accounts WHERE account_key = ?1",
            rusqlite::params![old_key],
            |r| r.get::<_, i64>(0),
        )
        .ok()
        .is_some();
    if !exists {
        return;
    }

    if old_key != new_key {
        if let Ok(password) = read_password(&old_key) {
            let _ = save_password(&new_key, &password);
            delete_password(&old_key);
        }
        let _ = delete_row(&db, &old_key);
    }
    let _ = write_row(
        &db,
        &new_key,
        user_id,
        new_username,
        display_name,
        avatar_hash,
        profile_gradient,
    );
}

/// Remove every saved account and its OS-keyring password (factory reset).
pub(crate) async fn wipe_all(state: &AppState) {
    let keys: Vec<String> = {
        let db = state.db.read().await;
        read_rows(&db)
            .unwrap_or_default()
            .into_iter()
            .map(|row| row.account_key)
            .collect()
    };
    for key in &keys {
        delete_password(key);
    }
    let db = state.db.read().await;
    let _ = delete_all_rows(&db);
}

fn delete_all_rows(db: &Database) -> VeilResult<()> {
    ensure_table(db)?;
    db.execute("DELETE FROM saved_accounts", [])?;
    Ok(())
}

#[tauri::command]
pub async fn list_saved_accounts(
    state: State<'_, AppState>,
) -> Result<Vec<SavedAccountInfo>, VeilError> {
    let mut rows = {
        let db = state.db.read().await;
        read_rows(&db)?
    };
    for row in &mut rows {
        row.has_saved_password = read_password(&row.account_key).is_ok();
    }
    Ok(rows)
}

#[tauri::command]
pub async fn login_with_saved_account(
    username: String,
    remember_session: bool,
    state: State<'_, AppState>,
) -> Result<IdentityResponse, VeilError> {
    let key = normalize(&username);
    let password = read_password(&key)?;
    let password_for_auto_unlock = password.clone();
    let state_for_login = state.clone();
    match super::auth::login_with_credentials(
        LoginCredentialsInput {
            username: key.clone(),
            passphrase: password,
            save_credentials_on_device: Some(true),
        },
        state_for_login,
    )
    .await
    {
        Ok(identity) => {
            // One-click login must also honor "beni hatırla"; otherwise the
            // next app start falls back to the lock screen even though the
            // checkbox was checked.
            if remember_session {
                if let Err(err) = state.keystore.save_auto_unlock(&password_for_auto_unlock) {
                    tracing::warn!("Could not enable auto-unlock after saved-account login: {err}");
                }
            }
            Ok(identity)
        }
        Err(VeilError::InvalidInput(message))
            if message.to_lowercase().contains("parola")
                || message.to_lowercase().contains("credential")
                || message.to_lowercase().contains("şifre") =>
        {
            Err(VeilError::InvalidInput("INVALID_SAVED_CREDENTIALS".into()))
        }
        Err(err) => Err(err),
    }
}

#[tauri::command]
pub async fn remember_current_account(
    passphrase: String,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let identity = state
        .identity
        .read()
        .await
        .clone()
        .ok_or_else(|| VeilError::InvalidInput("No unlocked identity".into()))?;
    remember_identity(state.inner(), &identity, &passphrase).await
}

#[tauri::command]
pub async fn forget_saved_account(
    username: String,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let key = normalize(&username);
    delete_password(&key);
    let db = state.db.read().await;
    delete_row(&db, &key)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn test_db() -> (Database, PathBuf) {
        let mut path = std::env::temp_dir();
        path.push(format!("ldchat-saved-{}.db", uuid::Uuid::new_v4()));
        let db = Database::open(&path).expect("open test db");
        (db, path)
    }

    #[test]
    fn keyring_roundtrip_and_normalization() {
        assert_eq!(normalize("  TestUser "), "testuser");
        let key = format!("ldchat-test-{}", uuid::Uuid::new_v4());
        save_password(&key, "test-password").expect("save test password to OS keyring");
        assert_eq!(read_password(&key).expect("read test password"), "test-password");
        delete_password(&key);
        assert!(read_password(&key).is_err(), "credential must be removed");
    }

    #[test]
    fn saved_metadata_is_ordered_and_deleted() {
        let (db, path) = test_db();
        ensure_table(&db).unwrap();
        write_row(&db, "a", "id-a", "alice", "Alice", None, None).unwrap();
        write_row(&db, "b", "id-b", "bob", "Bob", Some("avatar.png"), Some("aurora")).unwrap();
        let rows = read_rows(&db).unwrap();
        assert_eq!(rows.len(), 2);
        db.execute("UPDATE saved_accounts SET last_used_at = 200 WHERE account_key = 'b'", []).unwrap();
        db.execute("UPDATE saved_accounts SET last_used_at = 100 WHERE account_key = 'a'", []).unwrap();
        let rows = read_rows(&db).unwrap();
        // Newest last_used_at (bob) sorts first.
        assert_eq!(rows[0].username, "bob");
        assert_eq!(rows[0].profile_gradient.as_deref(), Some("aurora"));
        write_row(&db, "a", "id-a", "alice", "Alice Updated", None, None).unwrap();
        let rows = read_rows(&db).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].username, "alice");
        assert_eq!(rows[0].display_name, "Alice Updated");
        delete_row(&db, "a").unwrap();
        assert_eq!(read_rows(&db).unwrap().len(), 1);
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn normalize_is_case_and_space_insensitive() {
        assert_eq!(normalize("  Alice "), "alice");
    }
}
