//! Local encrypted database
//! 
//! Uses bundled SQLite with application-layer AES-256-GCM encryption over
//! sensitive columns (see `db::cipher`). The encryption key is derived from
//! the user's master key stored in the OS keychain.
//! 
//! The connection is guarded by a std Mutex so `Database` is Send + Sync and
//! can be shared across Tauri command handlers. All queries go through the
//! helper methods below — never touch `Connection` directly outside this module.

pub mod channels;
pub use channels::MemberProfileSyncItem;
pub mod cipher;
pub mod messages;
pub mod migrations;
pub mod queue;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

use rusqlite::Connection;
use tracing::{error, info};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;

use crate::error::{VeilError, VeilResult};
use uuid::Uuid;

pub struct Database {
    conn: Mutex<Connection>,
    link_cache_ready: AtomicBool,
    mls_tables_ready: AtomicBool,
    activity_tables_ready: AtomicBool,
    roles_normalized: AtomicBool,
}

impl Database {
    /// Open the (plain SQLite) database and apply pragmas.
    /// At-rest protection of sensitive columns is applied at the data layer.
    pub fn open(path: &Path) -> VeilResult<Self> {
        let conn = Connection::open(path)?;

        // Wait instead of failing with SQLITE_BUSY when another connection
        // (checkpoint, external reader, second app instance) holds the lock.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;

        // Enable WAL mode for better concurrent performance
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "secure_delete", "ON")?;
        conn.pragma_update(None, "cache_size", -4000i32)?; // 4MB cache
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        let _ = conn.pragma_update(None, "mmap_size", 16_777_216i64); // 16MB mmap (best-effort)

        info!("Database opened at {:?}", path);
        Ok(Self {
            conn: Mutex::new(conn),
            link_cache_ready: AtomicBool::new(false),
            mls_tables_ready: AtomicBool::new(false),
            activity_tables_ready: AtomicBool::new(false),
            roles_normalized: AtomicBool::new(false),
        })
    }

    /// Release idle SQLite page-cache memory and passively checkpoint the WAL.
    pub fn trim_memory(&self) {
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE); PRAGMA shrink_memory;");
        }
    }

    /// Drop the on-disk SQLite connection and swap in an in-memory placeholder.
    /// Releases the file handle (required on Windows before deleting DB files).
    /// Existing helpers keep working against the empty in-memory DB afterwards.
    pub fn force_close(&mut self) -> VeilResult<()> {
        self.conn = Mutex::new(Connection::open_in_memory()?);
        self.link_cache_ready.store(false, Ordering::Release);
        self.mls_tables_ready.store(false, Ordering::Release);
        self.activity_tables_ready.store(false, Ordering::Release);
        self.roles_normalized.store(false, Ordering::Release);
        Ok(())
    }

    pub fn is_link_cache_ready(&self) -> bool {
        self.link_cache_ready.load(Ordering::Acquire)
    }

    pub fn mark_link_cache_ready(&self) {
        self.link_cache_ready.store(true, Ordering::Release);
    }

    pub fn is_mls_tables_ready(&self) -> bool {
        self.mls_tables_ready.load(Ordering::Acquire)
    }

    pub fn mark_mls_tables_ready(&self) {
        self.mls_tables_ready.store(true, Ordering::Release);
    }

    pub fn is_activity_tables_ready(&self) -> bool {
        self.activity_tables_ready.load(Ordering::Acquire)
    }

    pub fn mark_activity_tables_ready(&self) {
        self.activity_tables_ready.store(true, Ordering::Release);
    }

    pub fn is_roles_normalized(&self) -> bool {
        self.roles_normalized.load(Ordering::Acquire)
    }

    pub fn mark_roles_normalized(&self) {
        self.roles_normalized.store(true, Ordering::Release);
    }

    /// Legacy hook for SQLCipher-style key setting — kept for API stability.
    /// No-op under plain SQLite; sensitive columns are encrypted per-value.
    #[allow(dead_code)] // SQLCipher legacy hook
    pub fn set_key(&mut self, _key_hex: &str) -> VeilResult<()> {
        Ok(())
    }

    /// Legacy re-key hook — no-op under plain SQLite.
    #[allow(dead_code)] // SQLCipher legacy hook
    pub fn rekey(&mut self, _new_key_hex: &str) -> VeilResult<()> {
        Ok(())
    }

    /// Run all pending migrations
    pub fn run_migrations(&self) -> VeilResult<()> {
        let mut conn = self.lock()?;
        migrations::run(&mut conn)?;
        self.link_cache_ready.store(true, Ordering::Release);
        self.mls_tables_ready.store(true, Ordering::Release);
        self.activity_tables_ready.store(true, Ordering::Release);
        Ok(())
    }

    /// Locked access to the underlying connection for advanced callers.
    /// Prefer the helpers (`execute`, `query_row`, ...) when possible.
    #[allow(dead_code)] // advanced callers
    pub fn conn(&self) -> VeilResult<MutexGuard<'_, Connection>> {
        self.lock()
    }

    /// Execute a statement with no return value; returns affected row count
    pub fn execute(&self, sql: &str, sql_params: impl rusqlite::Params) -> VeilResult<usize> {
        let conn = self.lock()?;
        Ok(conn.execute(sql, sql_params)?)
    }

    /// Update the local identity's profile metadata (display name / avatar hash).
    /// No key material is touched — only non-sensitive profile fields.
    pub fn update_local_identity(
        &self,
        id: &Uuid,
        display_name: &str,
        avatar_hash: Option<&str>,
    ) -> VeilResult<()> {
        if display_name.trim().is_empty() {
            return Err(VeilError::InvalidInput("Display name cannot be empty".into()));
        }
        let updated = self.execute(
            "UPDATE local_identity SET display_name = ?1, avatar_hash = ?2 WHERE id = ?3",
            rusqlite::params![display_name, avatar_hash, id.to_string()],
        )?;
        if updated == 0 {
            let _ = self.execute(
                "UPDATE local_identity SET id = ?1, display_name = ?2, avatar_hash = ?3",
                rusqlite::params![id.to_string(), display_name, avatar_hash],
            );
        }
        Ok(())
    }

    /// Update the local identity's username.
    pub fn set_local_identity_username(&self, id: &Uuid, username: &str) -> VeilResult<()> {
        let trimmed = username.trim();
        if trimmed.is_empty() {
            return Err(VeilError::InvalidInput("Username cannot be empty".into()));
        }
        let updated = self.execute(
            "UPDATE local_identity SET username = ?1 WHERE id = ?2",
            rusqlite::params![trimmed, id.to_string()],
        )?;
        if updated == 0 {
            let _ = self.execute(
                "UPDATE local_identity SET id = ?1, username = ?2",
                rusqlite::params![id.to_string(), trimmed],
            );
        }
        Ok(())
    }

    /// Update only the local identity banner (on-device only, never synced).
    pub fn set_local_identity_banner(&self, id: &Uuid, banner_hash: Option<&str>) -> VeilResult<()> {
        let updated = self.execute(
            "UPDATE local_identity SET banner_hash = ?1 WHERE id = ?2",
            rusqlite::params![banner_hash, id.to_string()],
        )?;
        if updated == 0 {
            let _ = self.execute(
                "UPDATE local_identity SET id = ?1, banner_hash = ?2",
                rusqlite::params![id.to_string(), banner_hash],
            );
        }
        Ok(())
    }

    /// Update only the local identity profile background gradient preset id.
    pub fn set_local_identity_gradient(&self, id: &Uuid, profile_gradient: Option<&str>) -> VeilResult<()> {
        let updated = self.execute(
            "UPDATE local_identity SET profile_gradient = ?1 WHERE id = ?2",
            rusqlite::params![profile_gradient, id.to_string()],
        )?;
        if updated == 0 {
            let _ = self.execute(
                "UPDATE local_identity SET id = ?1, profile_gradient = ?2",
                rusqlite::params![id.to_string(), profile_gradient],
            );
        }
        Ok(())
    }

    pub fn get_local_activity_badges(&self, id: &Uuid) -> VeilResult<(i64, i64, bool)> {
        match self.query_row(
            "SELECT COALESCE(total_game_seconds, 0), COALESCE(total_music_seconds, 0), COALESCE(show_activity_badges, 1)
             FROM local_identity WHERE id = ?1",
            rusqlite::params![id.to_string()],
            |r| Ok((r.get::<_, i64>(0)?.max(0), r.get::<_, i64>(1)?.max(0), r.get::<_, i64>(2)? != 0)),
        ) {
            Ok(vals) => Ok(vals),
            Err(VeilError::DatabaseError(rusqlite::Error::SqliteFailure(_, _))) => Ok((0, 0, true)),
            Err(e) => Err(e),
        }
    }

    pub fn add_local_activity_seconds(
        &self,
        id: &Uuid,
        add_game: i64,
        add_music: i64,
    ) -> VeilResult<(i64, i64)> {
        let g = add_game.max(0);
        let m = add_music.max(0);
        let id_str = id.to_string();
        if g > 0 || m > 0 {
            let updated = self.execute(
                "UPDATE local_identity
                 SET total_game_seconds = COALESCE(total_game_seconds, 0) + ?1,
                     total_music_seconds = COALESCE(total_music_seconds, 0) + ?2
                 WHERE id = ?3",
                rusqlite::params![g, m, id_str],
            )?;
            if updated == 0 {
                let _ = self.execute(
                    "UPDATE local_identity
                     SET total_game_seconds = COALESCE(total_game_seconds, 0) + ?1,
                         total_music_seconds = COALESCE(total_music_seconds, 0) + ?2",
                    rusqlite::params![g, m],
                );
            }
        }
        let (tot_g, tot_m, _) = self.get_local_activity_badges(id).unwrap_or((g, m, true));
        let _ = self.execute(
            "UPDATE user_profiles
             SET total_game_seconds = MAX(COALESCE(total_game_seconds, 0), ?1),
                 total_music_seconds = MAX(COALESCE(total_music_seconds, 0), ?2),
                 updated_at = unixepoch()
             WHERE id = ?3",
            rusqlite::params![tot_g, tot_m, id_str],
        );
        Ok((tot_g, tot_m))
    }

    pub fn merge_local_activity_totals(
        &self,
        id: &Uuid,
        remote_game: i64,
        remote_music: i64,
    ) -> VeilResult<(i64, i64)> {
        let rg = remote_game.max(0);
        let rm = remote_music.max(0);
        let id_str = id.to_string();
        let _ = self.execute(
            "UPDATE local_identity
             SET total_game_seconds = MAX(COALESCE(total_game_seconds, 0), ?1),
                 total_music_seconds = MAX(COALESCE(total_music_seconds, 0), ?2)
             WHERE id = ?3",
            rusqlite::params![rg, rm, id_str],
        );
        let (tot_g, tot_m, _) = self.get_local_activity_badges(id).unwrap_or((rg, rm, true));
        let _ = self.execute(
            "UPDATE user_profiles
             SET total_game_seconds = MAX(COALESCE(total_game_seconds, 0), ?1),
                 total_music_seconds = MAX(COALESCE(total_music_seconds, 0), ?2),
                 updated_at = unixepoch()
             WHERE id = ?3",
            rusqlite::params![tot_g, tot_m, id_str],
        );
        Ok((tot_g, tot_m))
    }

    pub fn set_local_show_activity_badges(&self, id: &Uuid, show: bool) -> VeilResult<()> {
        let flag = if show { 1i64 } else { 0i64 };
        let id_str = id.to_string();
        let updated = self.execute(
            "UPDATE local_identity SET show_activity_badges = ?1 WHERE id = ?2",
            rusqlite::params![flag, id_str],
        )?;
        if updated == 0 {
            let _ = self.execute(
                "UPDATE local_identity SET show_activity_badges = ?1",
                rusqlite::params![flag],
            );
        }
        let _ = self.execute(
            "UPDATE user_profiles SET show_activity_badges = ?1, updated_at = unixepoch() WHERE id = ?2",
            rusqlite::params![flag, id_str],
        );
        Ok(())
    }

    pub fn get_local_activity_discovery_counts(&self, id: &Uuid) -> VeilResult<(i64, i64)> {
        match self.query_row(
            "SELECT COALESCE(unique_games_count, 0), COALESCE(unique_artists_count, 0)
             FROM local_identity WHERE id = ?1",
            rusqlite::params![id.to_string()],
            |r| Ok((r.get::<_, i64>(0)?.max(0), r.get::<_, i64>(1)?.max(0))),
        ) {
            Ok(vals) => Ok(vals),
            Err(VeilError::DatabaseError(rusqlite::Error::SqliteFailure(_, _))) => Ok((0, 0)),
            Err(e) => Err(e),
        }
    }

    pub fn sync_local_discovery_counts(&self, id: &Uuid) -> VeilResult<(i64, i64)> {
        let games_cnt: i64 = self
            .query_row(
                "SELECT CASE WHEN EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'activity_discovered_games')
                             THEN (SELECT COUNT(*) FROM activity_discovered_games)
                             ELSE 0 END",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0)
            .max(0);
        let artists_cnt: i64 = self
            .query_row(
                "SELECT CASE WHEN EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'activity_discovered_artists')
                             THEN (SELECT COUNT(*) FROM activity_discovered_artists)
                             ELSE 0 END",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0)
            .max(0);
        self.merge_local_activity_discovery_counts(id, games_cnt, artists_cnt)
    }

    pub fn merge_local_activity_discovery_counts(
        &self,
        id: &Uuid,
        remote_games: i64,
        remote_artists: i64,
    ) -> VeilResult<(i64, i64)> {
        let rg = remote_games.max(0);
        let ra = remote_artists.max(0);
        let id_str = id.to_string();
        let _ = self.execute(
            "UPDATE local_identity
             SET unique_games_count = MAX(COALESCE(unique_games_count, 0), ?1),
                 unique_artists_count = MAX(COALESCE(unique_artists_count, 0), ?2)
             WHERE id = ?3",
            rusqlite::params![rg, ra, id_str],
        );
        let (tot_g, tot_a) = self
            .get_local_activity_discovery_counts(id)
            .unwrap_or((rg, ra));
        let _ = self.execute(
            "UPDATE user_profiles
             SET unique_games_count = MAX(COALESCE(unique_games_count, 0), ?1),
                 unique_artists_count = MAX(COALESCE(unique_artists_count, 0), ?2),
                 updated_at = unixepoch()
             WHERE id = ?3",
            rusqlite::params![tot_g, tot_a, id_str],
        );
        Ok((tot_g, tot_a))
    }

    const REFRESH_TOKEN_ENC_PREFIX: &'static str = "enc:v1:";

    /// Persist the Supabase refresh token encrypted at rest using `db_key`
    /// (`enc:v1:<ct_b64>:<nonce_b64>`). Refuses to store plaintext when `db_key`
    /// is missing so a locked vault can never downgrade at-rest security.
    pub fn save_supabase_refresh_token(
        &self,
        id: &Uuid,
        refresh_token: &str,
        db_key: Option<&[u8; 32]>,
    ) -> VeilResult<()> {
        let key = db_key.ok_or(VeilError::Unauthenticated)?;
        let (ct, nonce) = cipher::encrypt(key, refresh_token.as_bytes())?;
        let stored = format!("{}{}:{}", Self::REFRESH_TOKEN_ENC_PREFIX, ct, nonce);
        let updated = self.execute(
            "UPDATE local_identity SET supabase_refresh_token = ?1 WHERE id = ?2",
            rusqlite::params![stored, id.to_string()],
        )?;
        if updated == 0 {
            let _ = self.execute(
                "UPDATE local_identity SET id = ?1, supabase_refresh_token = ?2",
                rusqlite::params![id.to_string(), stored],
            );
        }
        Ok(())
    }

    /// Read the persisted Supabase refresh token for this identity.
    /// Transparently decrypts `enc:v1:` rows and automatically migrates legacy
    /// plaintext rows to encrypted storage when `db_key` is available.
    pub fn supabase_refresh_token(
        &self,
        id: &Uuid,
        db_key: Option<&[u8; 32]>,
    ) -> VeilResult<Option<String>> {
        let raw = match self.query_row(
            "SELECT supabase_refresh_token FROM local_identity WHERE id = ?1",
            rusqlite::params![id.to_string()],
            |row| row.get::<_, Option<String>>(0),
        ) {
            Ok(token) => token,
            // Missing column on pre-0007 databases: treat as no token.
            Err(VeilError::DatabaseError(rusqlite::Error::SqliteFailure(_, _))) => return Ok(None),
            Err(e) => return Err(e),
        };
        let Some(raw) = raw.filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        if let Some(rest) = raw.strip_prefix(Self::REFRESH_TOKEN_ENC_PREFIX) {
            let Some(key) = db_key else {
                return Err(VeilError::Unauthenticated);
            };
            let Some((ct, nonce)) = rest.split_once(':') else {
                return Err(VeilError::DecryptionError);
            };
            let plain = cipher::decrypt(key, ct, nonce)?;
            let token = String::from_utf8(plain).map_err(|_| VeilError::DecryptionError)?;
            return Ok(Some(token));
        }
        // Legacy plaintext row from older builds: transparently migrate to encrypted form.
        if let Some(key) = db_key {
            let _ = self.save_supabase_refresh_token(id, &raw, Some(key));
        }
        Ok(Some(raw))
    }

    /// Execute a statement expecting exactly one result row
    pub fn query_row<T, P, F>(&self, sql: &str, sql_params: P, f: F) -> VeilResult<T>
    where
        P: rusqlite::Params,
        F: FnOnce(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    {
        let conn = self.lock()?;
        Ok(conn.query_row(sql, sql_params, f)?)
    }

    /// Execute a statement and map every result row
    pub fn query_map<T, P, F>(&self, sql: &str, sql_params: P, mut f: F) -> VeilResult<Vec<T>>
    where
        P: rusqlite::Params,
        F: FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(sql_params, |row| f(row))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Run a closure inside a single immediate transaction (committed on Ok,
    /// rolled back on Err). Takes `&self` (the connection sits behind its own
    /// Mutex), so callers may hold a `state.db.read()` guard while using it.
    /// Multi-row writes belong here so no caller can observe half a write.
    pub fn transaction<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> VeilResult<T>,
    ) -> VeilResult<T> {
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let result = f(&tx)?;
        tx.commit()?;
        Ok(result)
    }

    /// Check database integrity
    #[allow(dead_code)] // diagnostics UI hook
    pub fn integrity_check(&self) -> VeilResult<bool> {
        let result: String = self.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
        Ok(result == "ok")
    }

    /// Get database page count (for size estimation)
    #[allow(dead_code)] // diagnostics UI hook
    pub fn page_count(&self) -> VeilResult<u64> {
        let count: i64 = self.query_row("PRAGMA page_count", [], |row| row.get(0))?;
        Ok(count as u64)
    }

    /// Does this database schema actually contain `table`? Some user tables
    /// (`mls_local_key_packages`, `mls_decrypted_cache`) are created lazily by
    /// feature code, so a wipe must never assume every `USER_TABLES` entry
    /// exists.
    #[allow(dead_code)] // used by wipe_user_tables and available to reset paths
    pub fn table_exists(&self, table: &str) -> VeilResult<bool> {
        self.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            rusqlite::params![table],
            |row| row.get::<_, bool>(0),
        )
    }

    /// Wipe every user-data table, skipping tables that do not exist in this
    /// schema. This is the safe replacement for iterating `USER_TABLES` and
    /// issuing unconditional `DELETE`s. Returns the deleted row count.
    #[allow(dead_code)] // reset paths should call this; existing loop is being migrated
    pub fn wipe_user_tables(&self) -> VeilResult<usize> {
        let conn = self.lock()?;
        let mut deleted = 0usize;
        for table in USER_TABLES {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                rusqlite::params![table],
                |row| row.get(0),
            )?;
            if exists {
                deleted += conn.execute(
                    &format!("DELETE FROM {}", quote_ident(table)),
                    [],
                )?;
            }
        }
        Ok(deleted)
    }

    /// Dump every user table as `{ "<table>": [ { "<col>": value, ... }, ... ] }`.
    /// Used by the encrypted data-export archive. Raw ciphertext is exported
    /// as-is (it is already AES-256-GCM at the column layer) — never plaintext.
    pub fn export_all_rows(&self) -> VeilResult<serde_json::Value> {
        let conn = self.lock()?;
        let mut out = serde_json::Map::new();

        for table in EXPORT_TABLES {
            let cols = table_columns(&conn, table)?;
            if cols.is_empty() {
                continue;
            }
            let col_list = cols.iter().map(|c| quote_ident(c)).collect::<Vec<_>>().join(", ");
            let sql = format!("SELECT {col_list} FROM {}", quote_ident(table));

            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], |row| {
                let mut obj = serde_json::Map::new();
                for (i, col) in cols.iter().enumerate() {
                    obj.insert(col.clone(), value_ref_to_json(&row.get_ref(i)?)?);
                }
                Ok(serde_json::Value::Object(obj))
            })?;

            let mut arr = Vec::new();
            for row in rows {
                arr.push(row?);
            }
            out.insert((*table).to_string(), serde_json::Value::Array(arr));
        }

        Ok(serde_json::Value::Object(out))
    }

    /// Restore rows from a `{ "<table>": [ {...}, ... ] }` archive object.
    /// Runs inside a single transaction with FK enforcement suspended so tables
    /// can be restored in any order (e.g. self-referential `messages.reply_to_id`).
    /// Unknown tables are ignored; malformed rows are skipped.
    pub fn import_rows(&self, data: &serde_json::Value) -> VeilResult<()> {
        let tables_obj = data
            .as_object()
            .ok_or_else(|| VeilError::InvalidInput("archive tables must be an object".into()))?;

        let mut conn = self.lock()?;
        // Must be toggled outside any transaction.
        conn.execute_batch("PRAGMA foreign_keys = OFF")?;

        let result = (|| -> VeilResult<()> {
            let tx = conn.transaction()?;
            for (table, rows) in tables_obj.iter() {
                if !is_exported_table(table) {
                    continue;
                }
                let Some(rows) = rows.as_array() else { continue; };
                if rows.is_empty() {
                    continue;
                }
                let cols = table_columns(&tx, table)?;
                if cols.is_empty() {
                    continue;
                }
                let col_list = cols.iter().map(|c| quote_ident(c)).collect::<Vec<_>>().join(", ");
                let placeholders = vec!["?"; cols.len()].join(", ");
                let sql = format!(
                    "INSERT OR REPLACE INTO {} ({col_list}) VALUES ({placeholders})",
                    quote_ident(table)
                );
                for row in rows {
                    let Some(obj) = row.as_object() else { continue; };
                    let params: Vec<rusqlite::types::Value> = cols
                        .iter()
                        .map(|c| json_to_sql_value(obj.get(c).unwrap_or(&serde_json::Value::Null)))
                        .collect();
                    tx.execute(&sql, rusqlite::params_from_iter(params.iter()))?;
                }
            }
            tx.commit()?;
            Ok(())
        })();

        // Always re-enable FK enforcement.
        conn.execute_batch("PRAGMA foreign_keys = ON")?;
        result
    }

    fn lock(&self) -> VeilResult<MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|_| {
            error!("database mutex poisoned");
            VeilError::Internal(anyhow::anyhow!("database lock poisoned"))
        })
    }
}

// ── Data-portability archive helpers ─────────────────────────────────────────

/// User tables exported/imported by the data-portability archive and wiped by
/// `reset_identity`. `_schema_migrations` is intentionally excluded. Keep this
/// list complete: anything missing here survives a device reset as stale,
/// unreadable rows (DM ratchet state, MLS caches, bans, membership links …).
/// Lazily-created tables (MLS caches) may not exist yet; readers/wipers must
/// guard with `table_exists` / `wipe_user_tables`.
const EXPORT_TABLES: &[&str] = &[
    "local_identity",
    "user_profiles",
    "spaces",
    "channels",
    "roles",
    "invites",
    "space_members",
    "messages",
    "offline_queue",
    "dm_sessions",
    "dm_pairs",
    "friends",
    "voice_state_cache",
    "app_settings",
    "file_metadata",
    "channel_members",
    "message_keys",
    "pending_dm_messages",
    "banned_members",
    "space_folders",
    "mls_sessions",
    "mls_welcomes",
    "mls_local_key_packages",
    "mls_decrypted_cache",
    "mls_pending_publish",
    "mls_handshake_attempts",
    "message_sync_state",
    "soundboard_stats",
    "soundboard_favorites",
    "discord_webhooks",
    "activity_games",
    "activity_tracks",
    "activity_discovered_games",
    "activity_discovered_artists",
    "link_security_cache",
    "embed_preview_cache",
];

/// Every user-data table — used by the identity reset command to wipe the
/// device before onboarding starts fresh.
pub const USER_TABLES: &[&str] = EXPORT_TABLES;

fn is_exported_table(table: &str) -> bool {
    EXPORT_TABLES.contains(&table)
}

/// Quote a SQLite identifier (defense in depth; names come from the schema).
fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

/// Read column names for a table via `PRAGMA table_info`.
fn table_columns(conn: &Connection, table: &str) -> VeilResult<Vec<String>> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({})", quote_ident(table)))?;
    let cols = stmt.query_map([], |row| row.get::<_, String>(1))?;
    Ok(cols.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Convert a borrowed SQLite value into a JSON value (BLOBs become base64).
fn value_ref_to_json(v: &rusqlite::types::ValueRef<'_>) -> rusqlite::Result<serde_json::Value> {
    use rusqlite::types::ValueRef;
    Ok(match v {
        ValueRef::Null => serde_json::Value::Null,
        ValueRef::Integer(i) => serde_json::Value::from(*i),
        ValueRef::Real(f) => serde_json::Number::from_f64(*f)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null),
        ValueRef::Text(s) => serde_json::Value::String(String::from_utf8_lossy(s).into_owned()),
        ValueRef::Blob(b) => serde_json::Value::String(B64.encode(b)),
    })
}

/// Convert a JSON value into an owned SQLite value.
fn json_to_sql_value(v: &serde_json::Value) -> rusqlite::types::Value {
    match v {
        serde_json::Value::Null => rusqlite::types::Value::Null,
        serde_json::Value::Bool(b) => rusqlite::types::Value::Integer(*b as i64),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                rusqlite::types::Value::Integer(i)
            } else if let Some(f) = n.as_f64() {
                rusqlite::types::Value::Real(f)
            } else {
                rusqlite::types::Value::Text(n.to_string())
            }
        }
        serde_json::Value::String(s) => rusqlite::types::Value::Text(s.clone()),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
            rusqlite::types::Value::Text(serde_json::to_string(v).unwrap_or_default())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_db() -> Database {
        let conn = Connection::open_in_memory().unwrap();
        let db = Database {
            conn: Mutex::new(conn),
            link_cache_ready: AtomicBool::new(false),
            mls_tables_ready: AtomicBool::new(false),
            activity_tables_ready: AtomicBool::new(false),
            roles_normalized: AtomicBool::new(false),
        };
        db.run_migrations().unwrap();
        db
    }

    fn insert_identity(db: &Database, id: &Uuid) {
        db.execute(
            r#"INSERT INTO local_identity
               (id, username, display_name, dh_public_key, signing_public_key, device_id)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6)"#,
            rusqlite::params![
                id.to_string(),
                "testuser",
                "Old Name",
                "dh_pub",
                "sign_pub",
                Uuid::new_v4().to_string(),
            ],
        )
        .unwrap();
    }

    #[test]
    fn update_local_identity_updates_display_name_and_avatar() {
        let db = test_db();
        let id = Uuid::new_v4();
        insert_identity(&db, &id);

        db.update_local_identity(&id, "New Name", Some("hash123")).unwrap();

        let (display_name, avatar_hash): (String, Option<String>) = db
            .query_row(
                "SELECT display_name, avatar_hash FROM local_identity WHERE id = ?1",
                rusqlite::params![id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(display_name, "New Name");
        assert_eq!(avatar_hash.as_deref(), Some("hash123"));
    }

    #[test]
    fn update_local_identity_writes_null_avatar_hash() {
        let db = test_db();
        let id = Uuid::new_v4();
        insert_identity(&db, &id);

        db.update_local_identity(&id, "New Name", None).unwrap();

        let avatar_hash: Option<String> = db
            .query_row(
                "SELECT avatar_hash FROM local_identity WHERE id = ?1",
                rusqlite::params![id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(avatar_hash.is_none());
    }

    #[test]
    fn update_local_identity_rejects_empty_display_name() {
        let db = test_db();
        let id = Uuid::new_v4();
        insert_identity(&db, &id);

        assert!(db.update_local_identity(&id, "   ", None).is_err());
    }

    #[test]
    fn upsert_join_bundle_is_idempotent() {
        use crate::db::channels::{JoinBundle, JoinChannel, JoinRole, JoinSpace};

        let db = test_db();
        // FK enforcement is what makes the write order (space -> role/channel
        // -> membership) matter, so this test turns it on explicitly.
        db.execute("PRAGMA foreign_keys = ON", []).unwrap();

        let space_id = Uuid::new_v4();
        let owner_id = Uuid::new_v4();
        let member_id = Uuid::new_v4();
        let channel_id = Uuid::new_v4();
        let role_id = Uuid::new_v4();

        let bundle = |name: &str, role_ids: Vec<Uuid>| JoinBundle {
            space: JoinSpace {
                id: space_id,
                name: name.to_string(),
                icon_hash: None,
                owner_id,
                banner_hash: None,
                description: None,
                custom_link: Some("join-link".into()),
                is_public: true,
            },
            channels: vec![JoinChannel {
                id: channel_id,
                name: "genel".into(),
                channel_type: "text".into(),
                position: 0,
                is_nsfw: false,
                is_e2ee: true,
            }],
            roles: vec![JoinRole {
                id: role_id,
                name: "Üye".into(),
                color: None,
                permissions: crate::models::space::Permissions::default(),
                position: 1,
            }],
            member_id,
            member_role_ids: role_ids,
        };

        db.upsert_join_bundle(&bundle("Topluluk", Vec::new())).unwrap();
        // A second join (retry / duplicate click) must change nothing and must
        // not fail on the rows the first one already wrote.
        db.upsert_join_bundle(&bundle("Topluluk", vec![role_id])).unwrap();

        let counts: (i64, i64, i64) = db
            .query_row(
                r#"SELECT (SELECT COUNT(*) FROM space_members WHERE space_id = ?1),
                          (SELECT COUNT(*) FROM channels WHERE space_id = ?1),
                          (SELECT COUNT(*) FROM roles WHERE space_id = ?1)"#,
                rusqlite::params![space_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        // owner + joining member, one channel, one role.
        assert_eq!(counts, (2, 1, 1));

        let role_ids: String = db
            .query_row(
                "SELECT role_ids FROM space_members WHERE space_id = ?1 AND user_id = ?2",
                rusqlite::params![space_id.to_string(), member_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(role_ids, format!("[\"{role_id}\"]"));

        let is_owner: i32 = db
            .query_row(
                "SELECT is_owner FROM spaces WHERE id = ?1",
                rusqlite::params![space_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(is_owner, 0);
    }

    fn seed_archive_rows(db: &Database) {
        db.execute(
            r#"INSERT INTO channels (id, name) VALUES ('ch1','general')"#,
            [],
        )
        .unwrap();
        db.execute(
            r#"INSERT INTO messages (id, channel_id, sender_id, sender_device_id, ciphertext, iv, created_at)
               VALUES ('m1','ch1','alice','dev1','Y3Q=','aXY=', 123)"#,
            [],
        )
        .unwrap();
    }

    #[test]
    fn export_import_round_trip() {
        let src = test_db();
        let id = Uuid::new_v4();
        insert_identity(&src, &id);
        seed_archive_rows(&src);

        let dump = src.export_all_rows().unwrap();
        assert_eq!(dump["local_identity"].as_array().unwrap().len(), 1);
        assert_eq!(dump["messages"].as_array().unwrap().len(), 1);

        let dst = test_db();
        dst.import_rows(&dump).unwrap();

        let count: i64 = dst
            .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);

        let name: String = dst
            .query_row("SELECT username FROM local_identity LIMIT 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "testuser");
    }

    #[test]
    fn import_rejects_non_object() {
        let db = test_db();
        let bad = serde_json::json!(42);
        assert!(db.import_rows(&bad).is_err());
    }

    #[test]
    fn import_ignores_unknown_tables() {
        let db = test_db();
        let dump = serde_json::json!({
            "messages": [
                {"id":"m9","channel_id":"ch1","sender_id":"s","sender_device_id":"sd",
                 "ciphertext":"c","iv":"i","created_at":1}
            ],
            "evil_table": [ {"id": 1} ]
        });
        // FK is suspended during import, so a dangling channel_id is allowed;
        // unknown tables are skipped silently.
        db.import_rows(&dump).unwrap();
        let count: i64 = db
            .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn user_tables_covers_every_table_created_by_migrations() {
        let db = test_db();
        let tables: Vec<String> = db
            .query_map(
                "SELECT name FROM sqlite_master
                 WHERE type = 'table'
                   AND name NOT LIKE 'sqlite_%'
                   AND name <> '_schema_migrations'
                 ORDER BY name",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!tables.is_empty());
        for table in tables {
            assert!(
                USER_TABLES.contains(&table.as_str()),
                "USER_TABLES is missing migrated table `{table}`; a device reset would leave stale rows"
            );
        }
    }

    #[test]
    fn wipe_user_tables_covers_previously_missed_tables_and_skips_lazy_ones() {
        let db = test_db();
        let id = Uuid::new_v4();
        insert_identity(&db, &id);
        seed_archive_rows(&db);
        // Rows in tables that used to be missing from USER_TABLES.
        db.execute(
            "INSERT INTO dm_pairs (pair_key, channel_id) VALUES ('a:b', 'ch1')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO pending_dm_messages (id, channel_id, peer_id, content)
             VALUES ('p1', 'ch1', 'peer', 'local-only')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO spaces (id, name, owner_id) VALUES ('s', 'S', 'u')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO banned_members (space_id, user_id, banned_by) VALUES ('s', 'u', 'b')",
            [],
        )
        .unwrap();

        let deleted = db.wipe_user_tables().unwrap();
        // Cascades make the row count smaller than the number of seeded rows;
        // the per-table check below is the real proof that everything is gone.
        assert!(deleted > 0, "wipe must delete the seeded user rows");

        for table in USER_TABLES {
            if !db.table_exists(table).unwrap() {
                continue; // lazily-created tables are allowed to be absent
            }
            let count: i64 = db
                .query_row(&format!("SELECT COUNT(*) FROM \"{}\"", table), [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 0, "table {table} still holds rows after reset");
        }

        // The guard keeps a lazy/absent table absent instead of failing the wipe.
        assert!(!db.table_exists("message_sync_state").unwrap());
        db.execute("DROP TABLE mls_local_key_packages", []).unwrap();
        assert!(!db.table_exists("mls_local_key_packages").unwrap());
        assert_eq!(db.wipe_user_tables().unwrap(), 0);
    }

    #[test]
    fn migration_0023_indexes_avoid_full_table_scans() {
        let dir = std::env::temp_dir().join(format!("ldchat_idx_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.db");
        let db = Database::open(&path).unwrap();
        db.run_migrations().unwrap();

        let queries = [
            "EXPLAIN QUERY PLAN SELECT DISTINCT channel_id FROM messages WHERE status = 'waiting_key' AND crypto_meta = 'mls_pending'",
            "EXPLAIN QUERY PLAN SELECT id FROM channels WHERE space_id = 's1' ORDER BY position ASC",
            "EXPLAIN QUERY PLAN SELECT id FROM roles WHERE space_id = 's1' ORDER BY position DESC",
            "EXPLAIN QUERY PLAN SELECT id FROM user_profiles WHERE username = 'alice'",
            "EXPLAIN QUERY PLAN SELECT name FROM activity_games ORDER BY total_seconds DESC LIMIT 10",
            "EXPLAIN QUERY PLAN SELECT name FROM activity_games ORDER BY last_played_at DESC LIMIT 10",
            "EXPLAIN QUERY PLAN SELECT id FROM offline_queue WHERE next_retry_at IS NULL OR next_retry_at <= 1000 ORDER BY queued_at ASC LIMIT 25",
        ];

        for q in queries {
            let details: Vec<String> = db
                .query_map(q, [], |r| r.get::<_, String>(3))
                .unwrap();
            let joined = details.join(" | ");
            assert!(
                joined.contains("USING INDEX") || joined.contains("USING COVERING INDEX"),
                "Expected index usage for `{q}`, got: {joined}"
            );
            assert!(
                !joined.contains("USE TEMP B-TREE FOR ORDER BY"),
                "Unexpected TEMP B-TREE sort for `{q}`: {joined}"
            );
        }

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migration_0025_adds_is_bot_idempotently() {
        let dir = std::env::temp_dir().join(format!("ldchat_0025_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.db");
        let db = Database::open(&path).unwrap();
        db.run_migrations().unwrap();

        let has_is_bot: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('user_profiles') WHERE name = 'is_bot'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(has_is_bot, 1);

        // Simulate a legacy DB that already gained `is_bot` lazily before 0025 ran.
        db.execute(
            "DELETE FROM _schema_migrations WHERE name = '0025_user_profiles_is_bot'",
            [],
        )
        .unwrap();
        db.run_migrations().unwrap();

        let has_applied: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM _schema_migrations WHERE name = '0025_user_profiles_is_bot'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(has_is_bot, 1);
        assert_eq!(has_applied, 1);

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn database_enables_secure_delete_and_encrypts_refresh_token_with_migration() {
        let dir = std::env::temp_dir().join(format!("velavox_vault_p2_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Database::open(&dir.join("test.db")).unwrap();
        db.run_migrations().unwrap();

        // 1. PRAGMA secure_delete = ON is active.
        let secure_delete: i64 = db
            .query_row("PRAGMA secure_delete", [], |r| r.get(0))
            .unwrap();
        assert_eq!(secure_delete, 1, "PRAGMA secure_delete must be ON");

        // 2. Seed a local_identity row with a legacy plaintext refresh token.
        let uid = Uuid::new_v4();
        let db_key = [0x33u8; 32];
        db.execute(
            "INSERT INTO local_identity (id, username, display_name, dh_public_key, signing_public_key, device_id, created_at, supabase_refresh_token)
             VALUES (?1, 'tester', 'Tester', 'pk', 'sk', ?2, unixepoch(), 'legacy-plain-refresh-tok')",
            rusqlite::params![uid.to_string(), Uuid::new_v4().to_string()],
        )
        .unwrap();

        // Reading with db_key returns the legacy token AND transparently migrates it to enc:v1:.
        let read1 = db.supabase_refresh_token(&uid, Some(&db_key)).unwrap();
        assert_eq!(read1.as_deref(), Some("legacy-plain-refresh-tok"));

        let raw_after_migrate: String = db
            .query_row(
                "SELECT supabase_refresh_token FROM local_identity WHERE id = ?1",
                rusqlite::params![uid.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            raw_after_migrate.starts_with("enc:v1:"),
            "legacy refresh token must be transparently re-encrypted on read"
        );
        assert!(!raw_after_migrate.contains("legacy-plain-refresh-tok"));

        // Reading encrypted token without db_key fails closed.
        assert!(db.supabase_refresh_token(&uid, None).is_err());

        // Saving without db_key fails closed (never writes plaintext).
        assert!(db.save_supabase_refresh_token(&uid, "new-tok", None).is_err());

        // Saving with db_key encrypts and round-trips cleanly.
        db.save_supabase_refresh_token(&uid, "rotated-refresh-tok", Some(&db_key))
            .unwrap();
        assert_eq!(
            db.supabase_refresh_token(&uid, Some(&db_key)).unwrap().as_deref(),
            Some("rotated-refresh-tok")
        );

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migration_0029_creates_tables_and_indexes_used_by_query_planner() {
        let dir = std::env::temp_dir().join(format!("velavox_v29_plan_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Database::open(&dir.join("test.db")).unwrap();
        assert!(!db.is_mls_tables_ready());
        assert!(!db.is_activity_tables_ready());
        assert!(!db.is_link_cache_ready());
        assert!(!db.is_roles_normalized());

        db.run_migrations().unwrap();

        // One-shot AtomicBool guards are flipped immediately by run_migrations().
        assert!(db.is_mls_tables_ready());
        assert!(db.is_activity_tables_ready());
        assert!(db.is_link_cache_ready());

        // Role normalization flips its one-shot guard on first read.
        let dummy_space = Uuid::new_v4();
        let _ = db.list_roles(&dummy_space).unwrap();
        assert!(db.is_roles_normalized());

        // Verify SQLite query planner selects every new v29 index via EXPLAIN QUERY PLAN.
        let checks = [
            (
                "SELECT id FROM messages ORDER BY created_at DESC LIMIT 20",
                "idx_messages_created_at_desc",
            ),
            (
                "SELECT id FROM messages WHERE channel_id = 'c1' AND pinned = 1 AND deleted_at IS NULL ORDER BY created_at DESC",
                "idx_messages_pinned_channel",
            ),
            (
                "SELECT code FROM invites WHERE space_id = 's1' ORDER BY created_at DESC",
                "idx_invites_space_created",
            ),
            (
                "SELECT id FROM dm_sessions WHERE peer_id = 'p1'",
                "idx_dm_sessions_peer",
            ),
            (
                "SELECT id FROM user_profiles WHERE lower(username) = 'alice'",
                "idx_user_profiles_username_lower",
            ),
            (
                "SELECT id FROM user_profiles WHERE lower(display_name) = 'alice'",
                "idx_user_profiles_display_name_lower",
            ),
            (
                "SELECT id FROM mls_local_key_packages WHERE user_id = 'u1' ORDER BY created_at DESC",
                "idx_mls_local_kp_user_created",
            ),
            (
                "SELECT url FROM link_security_cache ORDER BY cached_at ASC LIMIT 10",
                "idx_link_security_cache_cached_at",
            ),
            (
                "SELECT url FROM embed_preview_cache ORDER BY cached_at ASC LIMIT 10",
                "idx_embed_preview_cache_cached_at",
            ),
        ];

        for (sql, expected_idx) in checks {
            let plan_rows: Vec<String> = db
                .query_map(&format!("EXPLAIN QUERY PLAN {sql}"), [], |r| r.get::<_, String>(3))
                .unwrap();
            let joined = plan_rows.join(" | ");
            assert!(
                joined.contains(expected_idx),
                "expected query `{sql}` to use `{expected_idx}`, got plan: {joined}"
            );
        }

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn batch_transaction_helpers_persist_dm_channels_and_members_atomically() {
        let dir = std::env::temp_dir().join(format!("velavox_batch_tx_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Database::open(&dir.join("test.db")).unwrap();
        db.run_migrations().unwrap();

        let me = Uuid::new_v4();
        let peer_a = Uuid::new_v4();
        let peer_b = Uuid::new_v4();
        let ch_a = Uuid::new_v4();
        let ch_b = Uuid::new_v4();
        let make_dm = |id: Uuid, name: &str| crate::models::channel::Channel {
            id,
            space_id: None,
            name: name.to_string(),
            channel_type: crate::models::channel::ChannelType::DirectMessage,
            position: 0,
            topic: None,
            is_nsfw: false,
            is_e2ee: true,
            slow_mode_seconds: 0,
            permission_overrides: Vec::new(),
            created_at: chrono::Utc::now(),
            last_message_id: None,
            unread_count: 0,
            mentioned: false,
        };

        db.upsert_dm_channels_batch(
            &[
                (make_dm(ch_a, "Peer A"), vec![peer_a]),
                (make_dm(ch_b, "Peer B"), vec![peer_b]),
            ],
            &me,
            None,
        )
        .unwrap();
        assert_eq!(db.list_channel_members(&ch_a).unwrap().len(), 2);
        assert_eq!(db.list_channel_members(&ch_b).unwrap().len(), 2);

        let space_id = Uuid::new_v4();
        let role_id = Uuid::new_v4();
        db.insert_space(&space_id, "BatchSpace", None, &me).unwrap();
        db.apply_members_sync_batch(
            &space_id,
            &[
                MemberProfileSyncItem {
                    user_id: peer_a,
                    username: "alice".into(),
                    display_name: "Alice".into(),
                    avatar_hash: None,
                    banner_hash: None,
                    bio: None,
                    custom_status: None,
                    has_gradient: true,
                    profile_gradient: Some("sunset".into()),
                    game_seconds: Some(7200),
                    music_seconds: Some(3600),
                    show_badges: Some(true),
                    unique_games: Some(3),
                    unique_artists: Some(5),
                },
                MemberProfileSyncItem {
                    user_id: peer_b,
                    username: "bob".into(),
                    display_name: "Bob".into(),
                    avatar_hash: None,
                    banner_hash: None,
                    bio: None,
                    custom_status: None,
                    has_gradient: false,
                    profile_gradient: None,
                    game_seconds: None,
                    music_seconds: None,
                    show_badges: None,
                    unique_games: None,
                    unique_artists: None,
                },
            ],
            &[(peer_a, vec![role_id])],
            &[(peer_a, "online".into()), (peer_b, "away".into())],
        )
        .unwrap();

        let members = db.list_space_members(&space_id).unwrap();
        // Owner (`me`) is auto-inserted by `insert_space`, plus `peer_a` and `peer_b`.
        assert_eq!(members.len(), 3);
        let alice = members.iter().find(|m| m.user_id == peer_a).unwrap();
        assert_eq!(alice.role_ids, vec![role_id]);
        assert_eq!(alice.online_status, "online");
        assert_eq!(alice.total_game_seconds, 7200);
        assert_eq!(alice.unique_artists_count, 5);

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
