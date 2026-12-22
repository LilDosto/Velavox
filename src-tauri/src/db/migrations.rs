//! Database migrations
//! 
//! Each migration is a SQL string applied in order.
//! Migrations are tracked in the `schema_version` user_version PRAGMA.
//! 
//! SECURITY INVARIANT: no plaintext message content is stored for user
//! messages. The only exception is `messages.content` (migration 0020), which
//! holds bot-api plaintext rows because bots have no E2EE key.

use rusqlite::Connection;
use tracing::info;

const MIGRATIONS: &[(&str, &str)] = &[
    ("0001_initial", MIGRATION_0001),
    ("0002_offline_queue", MIGRATION_0002),
    ("0003_voice_state", MIGRATION_0003),
    ("0004_space_members", MIGRATION_0004),
    ("0005_file_metadata", MIGRATION_0005),
    ("0006_dm_crypto_meta", MIGRATION_0006),
    ("0007_supabase_refresh_token", MIGRATION_0007),
    ("0008_mls_and_bridge", MIGRATION_0008),
    ("0009_moderation", MIGRATION_0009),
    ("0010_banner_description", MIGRATION_0010),
    ("0011_join_date_links_folders", MIGRATION_0011),
    ("0012_user_profile_banner", MIGRATION_0012),
    ("0013_custom_status_and_bio", MIGRATION_0013),
    ("0014_pending_dm_messages", MIGRATION_0014),
    ("0015_fix_channel_type_strings", MIGRATION_0015),
    ("0016_encrypt_pending_dm", MIGRATION_0016),
    ("0017_spaces_is_public", MIGRATION_0017),
    ("0018_dm_pairs", MIGRATION_0018),
    ("0019_dm_session_version", MIGRATION_0019),
    ("0020_message_plaintext_column", MIGRATION_0020),
    ("0021_user_profile_gradient", MIGRATION_0021),
    ("0022_e2ee_file_metadata_and_tables", MIGRATION_0022),
    ("0023_perf_indexes", MIGRATION_0023),
    ("0024_channel_read_state", MIGRATION_0024),
    ("0025_user_profiles_is_bot", MIGRATION_0025),
    ("0026_user_activity_badges", MIGRATION_0026),
    ("0027_activity_discovery_counts", MIGRATION_0027),
    ("0028_activity_tracks_indexes", MIGRATION_0028),
    ("0029_mls_activity_tables_and_perf_indexes", MIGRATION_0029),
];

pub fn run(conn: &mut Connection) -> crate::error::VeilResult<()> {
    // Create migration tracking table
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS _schema_migrations (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL UNIQUE,
            applied_at INTEGER NOT NULL DEFAULT (unixepoch())
        )"
    )?;

    for (name, sql) in MIGRATIONS {
        let already_applied: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM _schema_migrations WHERE name = ?1)",
            [name],
            |row| row.get(0),
        )?;

        if !already_applied {
            info!("Applying migration: {}", name);
            let tx = conn.transaction()?;
            if *name == "0020_message_plaintext_column" {
                // Idempotent on databases that already gained any of these
                // columns (a partial/rolled-back run or a dev build): ALTER
                // TABLE ADD COLUMN has no IF NOT EXISTS in SQLite.
                for column in ["content", "embed", "components"] {
                    let has_column: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('messages') WHERE name = ?1)",
                        [column],
                        |row| row.get(0),
                    )?;
                    if !has_column {
                        tx.execute(
                            &format!("ALTER TABLE messages ADD COLUMN {column} TEXT"),
                            [],
                        )?;
                    }
                }
            } else if *name == "0021_user_profile_gradient" {
                for table in ["local_identity", "user_profiles"] {
                    let has_column: bool = tx.query_row(
                        &format!("SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name = 'profile_gradient')"),
                        [],
                        |row| row.get(0),
                    )?;
                    if !has_column {
                        tx.execute(
                            &format!("ALTER TABLE {table} ADD COLUMN profile_gradient TEXT"),
                            [],
                        )?;
                    }
                }
            } else if *name == "0022_e2ee_file_metadata_and_tables" {
                let has_file_metadata: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'file_metadata')",
                    [],
                    |row| row.get(0),
                )?;
                if has_file_metadata {
                    tx.execute_batch(
                        r#"CREATE TABLE file_metadata_v2 (
                            id                  TEXT PRIMARY KEY,
                            channel_id          TEXT NOT NULL,
                            storage_path        TEXT NOT NULL,
                            size_bytes          INTEGER NOT NULL DEFAULT 0,
                            content_key_cipher  TEXT NOT NULL,
                            content_key_iv      TEXT NOT NULL,
                            nonce               TEXT NOT NULL,
                            created_at          INTEGER NOT NULL DEFAULT (unixepoch()),
                            deleted_at          INTEGER,
                            file_name_cipher    TEXT,
                            file_name_iv        TEXT,
                            mime_type_hint      TEXT
                        )"#,
                    )?;
                    let col_or_null = |col: &str| -> rusqlite::Result<String> {
                        let exists: bool = tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('file_metadata') WHERE name = ?1)",
                            [col],
                            |row| row.get(0),
                        )?;
                        Ok(if exists { col.to_string() } else { format!("NULL AS {col}") })
                    };
                    let fn_cipher = col_or_null("file_name_cipher")?;
                    let fn_iv = col_or_null("file_name_iv")?;
                    let mime_col = col_or_null("mime_type_hint")?;
                    tx.execute(
                        &format!(
                            "INSERT INTO file_metadata_v2
                             (id, channel_id, storage_path, size_bytes, content_key_cipher, content_key_iv, nonce, created_at, deleted_at, file_name_cipher, file_name_iv, mime_type_hint)
                             SELECT id, channel_id, storage_path, size_bytes, content_key_cipher, content_key_iv, nonce, created_at, deleted_at, {fn_cipher}, {fn_iv}, {mime_col}
                             FROM file_metadata"
                        ),
                        [],
                    )?;
                    tx.execute_batch(
                        "DROP TABLE file_metadata;
                         ALTER TABLE file_metadata_v2 RENAME TO file_metadata;
                         CREATE INDEX IF NOT EXISTS idx_file_metadata_channel ON file_metadata(channel_id);
                         CREATE INDEX IF NOT EXISTS idx_file_metadata_storage_path ON file_metadata(storage_path);",
                    )?;
                } else {
                    tx.execute_batch(
                        r#"CREATE TABLE IF NOT EXISTS file_metadata (
                            id                  TEXT PRIMARY KEY,
                            channel_id          TEXT NOT NULL,
                            storage_path        TEXT NOT NULL,
                            size_bytes          INTEGER NOT NULL DEFAULT 0,
                            content_key_cipher  TEXT NOT NULL,
                            content_key_iv      TEXT NOT NULL,
                            nonce               TEXT NOT NULL,
                            created_at          INTEGER NOT NULL DEFAULT (unixepoch()),
                            deleted_at          INTEGER,
                            file_name_cipher    TEXT,
                            file_name_iv        TEXT,
                            mime_type_hint      TEXT
                        );
                        CREATE INDEX IF NOT EXISTS idx_file_metadata_channel ON file_metadata(channel_id);
                        CREATE INDEX IF NOT EXISTS idx_file_metadata_storage_path ON file_metadata(storage_path);"#,
                    )?;
                }

                for column in ["attachments_cipher", "attachments_nonce"] {
                    let has_column: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('pending_dm_messages') WHERE name = ?1)",
                        [column],
                        |row| row.get(0),
                    )?;
                    if !has_column {
                        tx.execute(
                            &format!("ALTER TABLE pending_dm_messages ADD COLUMN {column} TEXT"),
                            [],
                        )?;
                    }
                }

                tx.execute_batch(sql)?;

                let has_play_count: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('activity_tracks') WHERE name = 'play_count')",
                    [],
                    |row| row.get(0),
                )?;
                if !has_play_count {
                    tx.execute(
                        "ALTER TABLE activity_tracks ADD COLUMN play_count INTEGER NOT NULL DEFAULT 1",
                        [],
                    )?;
                }
                let has_app_id: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('activity_games') WHERE name = 'app_id')",
                    [],
                    |row| row.get(0),
                )?;
                if !has_app_id {
                    tx.execute("ALTER TABLE activity_games ADD COLUMN app_id TEXT", [])?;
                }
                let has_last_req: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('mls_handshake_attempts') WHERE name = 'last_request_at')",
                    [],
                    |row| row.get(0),
                )?;
                if !has_last_req {
                    tx.execute(
                        "ALTER TABLE mls_handshake_attempts ADD COLUMN last_request_at INTEGER NOT NULL DEFAULT 0",
                        [],
                    )?;
                }
            } else if *name == "0024_channel_read_state" {
                let cols: &[(&str, &str)] = &[
                    ("mention_count", "ALTER TABLE channels ADD COLUMN mention_count INTEGER NOT NULL DEFAULT 0"),
                    ("last_read_message_id", "ALTER TABLE channels ADD COLUMN last_read_message_id TEXT"),
                    ("last_read_at", "ALTER TABLE channels ADD COLUMN last_read_at INTEGER NOT NULL DEFAULT 0"),
                ];
                for (col, alter_sql) in cols {
                    let exists: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('channels') WHERE name = ?1)",
                        [*col],
                        |row| row.get(0),
                    )?;
                    if !exists {
                        tx.execute(alter_sql, [])?;
                    }
                }
                tx.execute_batch(sql)?;
            } else if *name == "0025_user_profiles_is_bot" {
                let has_is_bot: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('user_profiles') WHERE name = 'is_bot')",
                    [],
                    |row| row.get(0),
                )?;
                if !has_is_bot {
                    tx.execute_batch(sql)?;
                }
            } else if *name == "0026_user_activity_badges" {
                for table in ["local_identity", "user_profiles"] {
                    for (col, decl) in [
                        ("total_game_seconds", "INTEGER NOT NULL DEFAULT 0"),
                        ("total_music_seconds", "INTEGER NOT NULL DEFAULT 0"),
                        ("show_activity_badges", "INTEGER NOT NULL DEFAULT 1"),
                    ] {
                        let has_col: bool = tx.query_row(
                            &format!(
                                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name = ?1)"
                            ),
                            [col],
                            |row| row.get(0),
                        )?;
                        if !has_col {
                            tx.execute(
                                &format!("ALTER TABLE {table} ADD COLUMN {col} {decl}"),
                                [],
                            )?;
                        }
                    }
                }
                let has_activity_games: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'activity_games')",
                    [],
                    |row| row.get(0),
                )?;
                if has_activity_games {
                    tx.execute(
                        "UPDATE local_identity
                         SET total_game_seconds = MAX(
                             COALESCE(total_game_seconds, 0),
                             COALESCE((SELECT SUM(total_seconds) FROM activity_games), 0)
                         )",
                        [],
                    )?;
                    tx.execute(
                        "UPDATE user_profiles
                         SET total_game_seconds = MAX(
                             COALESCE(total_game_seconds, 0),
                             COALESCE((SELECT total_game_seconds FROM local_identity WHERE local_identity.id = user_profiles.id), 0)
                         )
                         WHERE id IN (SELECT id FROM local_identity)",
                        [],
                    )?;
                }
            } else if *name == "0027_activity_discovery_counts" {
                for table in ["local_identity", "user_profiles"] {
                    for (col, decl) in [
                        ("unique_games_count", "INTEGER NOT NULL DEFAULT 0"),
                        ("unique_artists_count", "INTEGER NOT NULL DEFAULT 0"),
                    ] {
                        let has_col: bool = tx.query_row(
                            &format!(
                                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name = ?1)"
                            ),
                            [col],
                            |row| row.get(0),
                        )?;
                        if !has_col {
                            tx.execute(
                                &format!("ALTER TABLE {table} ADD COLUMN {col} {decl}"),
                                [],
                            )?;
                        }
                    }
                }
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS activity_discovered_games (
                         game_key TEXT PRIMARY KEY,
                         first_seen_at INTEGER NOT NULL
                     );
                     CREATE TABLE IF NOT EXISTS activity_discovered_artists (
                         artist_key TEXT PRIMARY KEY,
                         first_seen_at INTEGER NOT NULL
                     );",
                )?;
                let has_activity_games: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'activity_games')",
                    [],
                    |row| row.get(0),
                )?;
                if has_activity_games {
                    let game_rows: Vec<(String, String, Option<String>, i64)> = {
                        let mut stmt = tx.prepare(
                            "SELECT game_key, name, app_id, COALESCE(last_played_at, unixepoch()) FROM activity_games",
                        )?;
                        let mapped = stmt.query_map([], |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, Option<String>>(2)?,
                                row.get::<_, i64>(3)?,
                            ))
                        })?;
                        let mut list = Vec::new();
                        for r in mapped {
                            if let Ok(item) = r {
                                list.push(item);
                            }
                        }
                        list
                    };
                    for (raw_key, name, app_id, ts) in game_rows {
                        if name.trim().is_empty()
                            || crate::commands::activity::is_blacklisted_activity_game(
                                &name,
                                app_id.as_deref(),
                            )
                        {
                            continue;
                        }
                        let norm_key = format!("name:{}", name.trim().to_lowercase());
                        let key = if norm_key.len() > 5 { norm_key } else { raw_key };
                        tx.execute(
                            "INSERT OR IGNORE INTO activity_discovered_games (game_key, first_seen_at) VALUES (?1, ?2)",
                            rusqlite::params![key, ts.max(0)],
                        )?;
                    }
                }
                let has_activity_tracks: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'activity_tracks')",
                    [],
                    |row| row.get(0),
                )?;
                if has_activity_tracks {
                    let track_rows: Vec<(String, i64)> = {
                        let mut stmt = tx.prepare(
                            "SELECT artist, COALESCE(played_at, unixepoch()) FROM activity_tracks",
                        )?;
                        let mapped = stmt.query_map([], |row| {
                            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                        })?;
                        let mut list = Vec::new();
                        for r in mapped {
                            if let Ok(item) = r {
                                list.push(item);
                            }
                        }
                        list
                    };
                    for (raw_artist, ts) in track_rows {
                        if let Some(artist_key) =
                            crate::commands::activity_history::normalize_discovered_artist_key(
                                &raw_artist,
                            )
                        {
                            tx.execute(
                                "INSERT OR IGNORE INTO activity_discovered_artists (artist_key, first_seen_at) VALUES (?1, ?2)",
                                rusqlite::params![artist_key, ts.max(0)],
                            )?;
                        }
                    }
                }
                tx.execute(
                    "UPDATE local_identity
                     SET unique_games_count = MAX(
                             COALESCE(unique_games_count, 0),
                             (SELECT COUNT(*) FROM activity_discovered_games)
                         ),
                         unique_artists_count = MAX(
                             COALESCE(unique_artists_count, 0),
                             (SELECT COUNT(*) FROM activity_discovered_artists)
                         )",
                    [],
                )?;
                tx.execute(
                    "UPDATE user_profiles
                     SET unique_games_count = MAX(
                             COALESCE(unique_games_count, 0),
                             COALESCE((SELECT unique_games_count FROM local_identity WHERE local_identity.id = user_profiles.id), 0)
                         ),
                         unique_artists_count = MAX(
                             COALESCE(unique_artists_count, 0),
                             COALESCE((SELECT unique_artists_count FROM local_identity WHERE local_identity.id = user_profiles.id), 0)
                         )
                     WHERE id IN (SELECT id FROM local_identity)",
                    [],
                )?;
            } else if *name == "0029_mls_activity_tables_and_perf_indexes" {
                tx.execute_batch(sql)?;
                // Ensure optional columns exist on pre-existing tables without runtime PRAGMA/ALTER churn.
                for (table, col, col_def) in [
                    ("mls_handshake_attempts", "last_request_at", "INTEGER NOT NULL DEFAULT 0"),
                    ("activity_tracks", "play_count", "INTEGER NOT NULL DEFAULT 1"),
                    ("activity_games", "app_id", "TEXT"),
                ] {
                    let has_col: bool = tx.query_row(
                        &format!(
                            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name = ?1)"
                        ),
                        [col],
                        |row| row.get(0),
                    )?;
                    if !has_col {
                        tx.execute(
                            &format!("ALTER TABLE {table} ADD COLUMN {col} {col_def}"),
                            [],
                        )?;
                    }
                }
            } else {
                tx.execute_batch(sql)?;
            }
            tx.execute(
                "INSERT INTO _schema_migrations (name) VALUES (?1)",
                [name],
            )?;
            tx.commit()?;
            info!("Migration {} applied successfully", name);
        }
    }
    Ok(())
}

// ── Migration 0001: Initial schema ──────────────────────────────────────────

const MIGRATION_0001: &str = r#"
-- Local identity (one per device)
CREATE TABLE IF NOT EXISTS local_identity (
    id                  TEXT PRIMARY KEY,   -- UUID
    username            TEXT NOT NULL,
    display_name        TEXT NOT NULL,
    avatar_hash         TEXT,
    -- Public keys (safe to store)
    dh_public_key       TEXT NOT NULL,
    signing_public_key  TEXT NOT NULL,
    device_id           TEXT NOT NULL UNIQUE,
    created_at          INTEGER NOT NULL DEFAULT (unixepoch())
);

-- Remote user profiles (minimal — username + public key only)
CREATE TABLE IF NOT EXISTS user_profiles (
    id                  TEXT PRIMARY KEY,
    username            TEXT NOT NULL,
    display_name        TEXT NOT NULL,
    avatar_hash         TEXT,
    dh_public_key       TEXT NOT NULL,
    signing_public_key  TEXT NOT NULL,
    bio_ciphertext      TEXT,  -- encrypted if set
    online_status       TEXT NOT NULL DEFAULT 'offline',
    last_seen_bucket    INTEGER, -- rounded to hour for privacy
    created_at          INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at          INTEGER NOT NULL DEFAULT (unixepoch())
);

-- Spaces (communities)
CREATE TABLE IF NOT EXISTS spaces (
    id                  TEXT PRIMARY KEY,
    name                TEXT NOT NULL,
    icon_hash           TEXT,
    owner_id            TEXT NOT NULL,
    description_ciphertext TEXT,
    member_count        INTEGER NOT NULL DEFAULT 0,
    my_roles            TEXT NOT NULL DEFAULT '[]',  -- JSON array of role IDs
    is_owner            INTEGER NOT NULL DEFAULT 0,
    created_at          INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at          INTEGER NOT NULL DEFAULT (unixepoch())
);

-- Channels
CREATE TABLE IF NOT EXISTS channels (
    id                  TEXT PRIMARY KEY,
    space_id            TEXT REFERENCES spaces(id) ON DELETE CASCADE,
    name                TEXT NOT NULL,
    channel_type        TEXT NOT NULL DEFAULT 'text',
    position            INTEGER NOT NULL DEFAULT 0,
    topic_ciphertext    TEXT,
    is_nsfw             INTEGER NOT NULL DEFAULT 0,
    is_e2ee             INTEGER NOT NULL DEFAULT 0,
    slow_mode_seconds   INTEGER NOT NULL DEFAULT 0,
    permission_overrides TEXT NOT NULL DEFAULT '[]',  -- JSON
    last_message_id     TEXT,
    unread_count        INTEGER NOT NULL DEFAULT 0,
    mentioned           INTEGER NOT NULL DEFAULT 0,
    created_at          INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at          INTEGER NOT NULL DEFAULT (unixepoch())
);

-- Messages — ONLY ciphertext stored, never plaintext content
CREATE TABLE IF NOT EXISTS messages (
    id                  TEXT PRIMARY KEY,
    channel_id          TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    sender_id           TEXT NOT NULL,
    sender_device_id    TEXT NOT NULL,
    ciphertext          TEXT NOT NULL,  -- AES-256-GCM encrypted content (base64)
    iv                  TEXT NOT NULL,  -- Nonce (base64)
    message_type        TEXT NOT NULL DEFAULT 'text',
    status              TEXT NOT NULL DEFAULT 'sent',
    reply_to_id         TEXT REFERENCES messages(id),
    pinned              INTEGER NOT NULL DEFAULT 0,
    reactions           TEXT NOT NULL DEFAULT '[]',  -- JSON
    attachments         TEXT NOT NULL DEFAULT '[]',  -- JSON (no plaintext filenames!)
    edited_at           INTEGER,
    created_at          INTEGER NOT NULL,
    deleted_at          INTEGER,
    disappears_at       INTEGER,
    schema_version      INTEGER NOT NULL DEFAULT 1
);

CREATE INDEX IF NOT EXISTS idx_messages_channel ON messages(channel_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_messages_sender ON messages(sender_id);

-- Roles
CREATE TABLE IF NOT EXISTS roles (
    id                  TEXT PRIMARY KEY,
    space_id            TEXT NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    name                TEXT NOT NULL,
    color               TEXT,
    permissions         TEXT NOT NULL DEFAULT '{}',  -- JSON Permissions struct
    position            INTEGER NOT NULL DEFAULT 0,
    is_default          INTEGER NOT NULL DEFAULT 0
);

-- Invites
CREATE TABLE IF NOT EXISTS invites (
    id                  TEXT PRIMARY KEY,
    code                TEXT NOT NULL UNIQUE,
    space_id            TEXT NOT NULL,
    creator_id          TEXT NOT NULL,
    role_id             TEXT,
    max_uses            INTEGER,
    used_count          INTEGER NOT NULL DEFAULT 0,
    expires_at          INTEGER,
    channel_scope       TEXT,
    created_at          INTEGER NOT NULL DEFAULT (unixepoch())
);

-- DM sessions (ratchet state — encrypted at rest)
CREATE TABLE IF NOT EXISTS dm_sessions (
    id                  TEXT PRIMARY KEY,  -- channel_id of DM
    peer_id             TEXT NOT NULL,
    ratchet_state       TEXT NOT NULL,     -- JSON RatchetState, encrypted
    created_at          INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at          INTEGER NOT NULL DEFAULT (unixepoch())
);

-- Friends
CREATE TABLE IF NOT EXISTS friends (
    user_id             TEXT NOT NULL,
    friend_id           TEXT NOT NULL,
    status              TEXT NOT NULL DEFAULT 'accepted',  -- pending/accepted/blocked
    created_at          INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY (user_id, friend_id)
);

-- Settings (JSON blob — no sensitive data)
CREATE TABLE IF NOT EXISTS app_settings (
    key                 TEXT PRIMARY KEY,
    value               TEXT NOT NULL
);
"#;

// ── Migration 0002: Offline queue ────────────────────────────────────────────

const MIGRATION_0002: &str = r#"
-- Offline message queue — messages pending transmission
CREATE TABLE IF NOT EXISTS offline_queue (
    id                  TEXT PRIMARY KEY,
    channel_id          TEXT NOT NULL,
    ciphertext          TEXT NOT NULL,
    iv                  TEXT NOT NULL,
    message_type        TEXT NOT NULL DEFAULT 'text',
    reply_to_id         TEXT,
    attachments         TEXT NOT NULL DEFAULT '[]',
    disappears_at       INTEGER,
    retry_count         INTEGER NOT NULL DEFAULT 0,
    queued_at           INTEGER NOT NULL DEFAULT (unixepoch()),
    next_retry_at       INTEGER,
    schema_version      INTEGER NOT NULL DEFAULT 1
);
"#;

// ── Migration 0003: Voice state ───────────────────────────────────────────────

const MIGRATION_0003: &str = r#"
-- Cached voice channel state
CREATE TABLE IF NOT EXISTS voice_state_cache (
    channel_id          TEXT PRIMARY KEY,
    space_id            TEXT,
    participants        TEXT NOT NULL DEFAULT '[]',  -- JSON
    is_e2ee             INTEGER NOT NULL DEFAULT 0,
    e2ee_key_epoch      INTEGER NOT NULL DEFAULT 0,
    updated_at          INTEGER NOT NULL DEFAULT (unixepoch())
);
"#;

// ── Migration 0004: Space membership ───────────────────────────────────────

const MIGRATION_0004: &str = r#"
-- Space membership (roles assigned per member)
CREATE TABLE IF NOT EXISTS space_members (
    space_id            TEXT NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    user_id             TEXT NOT NULL,
    role_ids            TEXT NOT NULL DEFAULT '[]',  -- JSON array of role UUIDs
    joined_at           INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY (space_id, user_id)
);

CREATE INDEX IF NOT EXISTS idx_space_members_user ON space_members(user_id);
"#;

const MIGRATION_0005: &str = r#"
-- Encrypted file metadata (content key wrapped with the DB key; plaintext
-- filenames never stored anywhere — the server sees only opaque blob paths).
CREATE TABLE IF NOT EXISTS file_metadata (
    id                  TEXT PRIMARY KEY,           -- file UUID
    channel_id          TEXT NOT NULL,
    storage_path        TEXT NOT NULL UNIQUE,       -- files/{channel}/{id}
    size_bytes          INTEGER NOT NULL DEFAULT 0,
    content_key_cipher  TEXT NOT NULL,              -- AES-GCM(db_key, file key)
    content_key_iv      TEXT NOT NULL,
    nonce               TEXT NOT NULL,              -- file nonce
    created_at          INTEGER NOT NULL DEFAULT (unixepoch()),
    deleted_at          INTEGER
);

CREATE INDEX IF NOT EXISTS idx_file_metadata_channel ON file_metadata(channel_id);
"#;

// ── Migration 0006: DM crypto metadata + channel membership ──────────────────

const MIGRATION_0006: &str = r#"
-- Per-message crypto metadata: JSON Double-Ratchet header for 1:1 DMs
-- (dh_public, prev_chain_count, message_count). NULL for deterministic-key
-- messages. Never contains plaintext or key material.
ALTER TABLE messages ADD COLUMN crypto_meta TEXT;

-- Members of DM / group-DM channels (the channel row itself has space_id NULL).
CREATE TABLE IF NOT EXISTS channel_members (
    channel_id      TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    user_id         TEXT NOT NULL,
    joined_at       INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY (channel_id, user_id)
);

CREATE INDEX IF NOT EXISTS idx_channel_members_user ON channel_members(user_id);

-- Ratchet headers survive offline queuing too.
ALTER TABLE offline_queue ADD COLUMN crypto_meta TEXT;

-- Decrypted DM message keys, wrapped with the DB key. Lets the client re-read
-- old DM history without advancing (and invalidating) the ratchet chains.
CREATE TABLE IF NOT EXISTS message_keys (
    message_id   TEXT PRIMARY KEY,
    key_cipher   TEXT NOT NULL,
    key_iv       TEXT NOT NULL,
    created_at   INTEGER NOT NULL DEFAULT (unixepoch())
);
"#;

// ── Migration 0007: Supabase refresh token persistence ───────────────────────
//
// Previously every unlock called sign_in_anonymous() again, creating a brand
// new anonymous Supabase user per app start (MAU bloat + orphaned rows in
// users/devices on the control plane). Persisting the refresh token lets
// bind_control_plane reuse the SAME anonymous user across restarts.

const MIGRATION_0007: &str = r#"
ALTER TABLE local_identity ADD COLUMN supabase_refresh_token TEXT;
"#;

const MIGRATION_0008: &str = r#"
-- MLS grup E2EE oturumları (DB anahtarıyla şifreli blob)
CREATE TABLE IF NOT EXISTS mls_sessions (
    channel_id   TEXT PRIMARY KEY,
    session_blob TEXT NOT NULL,
    updated_at   INTEGER NOT NULL DEFAULT (unixepoch())
);

-- Üye katılımı: sahibin ürettiği Welcome + üye imza anahtarı,
-- X25519(üye DH) ile şifrelenmiş halde saklanır.
CREATE TABLE IF NOT EXISTS mls_welcomes (
    channel_id TEXT NOT NULL,
    user_id    TEXT NOT NULL,
    envelope   TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY (channel_id, user_id)
);

-- Harici webhook: kanal başına webhook URL'si (çıkış aynalama; özellik kaldırıldı).
CREATE TABLE IF NOT EXISTS discord_webhooks (
    channel_id  TEXT PRIMARY KEY,
    webhook_url TEXT NOT NULL,
    created_at  INTEGER NOT NULL DEFAULT (unixepoch())
);
"#;

// ── Migration 0009: Moderation (kick / ban / timeout) ────────────────────────

const MIGRATION_0009: &str = r#"
-- Yasaklı üyeler: davetle bile geri dönemez (local-first, kontrol düzlemine yansır).
CREATE TABLE IF NOT EXISTS banned_members (
    space_id   TEXT NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
    user_id    TEXT NOT NULL,
    banned_by  TEXT NOT NULL,
    reason     TEXT,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY (space_id, user_id)
);

-- Geçici susturma: süre dolana kadar mesaj gönderemez (NULL = süre yok).
ALTER TABLE space_members ADD COLUMN timeout_until INTEGER;
"#;

// ── Migration 0010: Banner & description (Discord-style server/profile) ─────

const MIGRATION_0010: &str = r#"
-- Topluluk banner'ı (local-* hash, app data/avatars içinde saklanır).
ALTER TABLE spaces ADD COLUMN banner_hash TEXT;

-- Topluluk açıklaması — yalnızca yerel DB'de tutulur, kontrol düzlemine
-- asla gönderilmez (gizlilik ilkesi: sunucuda düz metin yok).
ALTER TABLE spaces ADD COLUMN description TEXT;

-- Yerel kimlik banner'ı (kendi profil kapak görseli).
ALTER TABLE local_identity ADD COLUMN banner_hash TEXT;
"#;

// ── Migration 0011: join date, custom server link, server folders ────────────

const MIGRATION_0011: &str = r#"
-- Profil kayit tarihi zaten 0001'de mevcut (user_profiles.created_at);
-- bu migration yalnizca topluluk ozel baglantisi ve klasorler icindir.

-- Topluluga ozel, bir kez alinabilen kisa link (sahip belirler; unique).
ALTER TABLE spaces ADD COLUMN custom_link TEXT;
CREATE UNIQUE INDEX IF NOT EXISTS idx_spaces_custom_link ON spaces(custom_link) WHERE custom_link IS NOT NULL AND custom_link != '';

-- Sunucu klasorleri (gruplama): ad + renk + sira.
CREATE TABLE IF NOT EXISTS space_folders (
    id        TEXT PRIMARY KEY,
    name      TEXT NOT NULL,
    color     TEXT,
    position  INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);

-- Topluluk -> klasor atamasi.
ALTER TABLE spaces ADD COLUMN folder_id TEXT REFERENCES space_folders(id) ON DELETE SET NULL;
"#;

// ── Migration 0012: user_profiles banner_hash support ────────────────────────

const MIGRATION_0012: &str = r#"
-- Kullanıcı profili banner görseli (local-* hash veya uzak hash)
ALTER TABLE user_profiles ADD COLUMN banner_hash TEXT;
"#;

// ── Migration 0013: custom_status & bio support ──────────────────────────────

const MIGRATION_0013: &str = r#"
-- Özel durum metni ve biyografi desteği
ALTER TABLE user_profiles ADD COLUMN custom_status TEXT;
ALTER TABLE local_identity ADD COLUMN custom_status TEXT;
ALTER TABLE local_identity ADD COLUMN bio TEXT;
"#;

// ── Migration 0014: Pending DM messages (peer key missing) ─────────────────
// When a DM peer's DH public key is not yet registered, messages are stored
// as plaintext in this table. Once the key arrives, they are encrypted and
// sent via the normal path. SECURITY: This table is local-only, never synced.

const MIGRATION_0014: &str = r#"
CREATE TABLE IF NOT EXISTS pending_dm_messages (
    id              TEXT PRIMARY KEY,
    channel_id      TEXT NOT NULL,
    peer_id         TEXT NOT NULL,
    content         TEXT NOT NULL,       -- plaintext, local-only, never leaves device
    message_type    TEXT NOT NULL DEFAULT 'text',
    reply_to_id     TEXT,
    attachments     TEXT NOT NULL DEFAULT '[]',
    disappears_at   INTEGER,
    created_at      INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE INDEX IF NOT EXISTS idx_pending_dm_channel ON pending_dm_messages(channel_id);
CREATE INDEX IF NOT EXISTS idx_pending_dm_peer ON pending_dm_messages(peer_id);
"#;

const MIGRATION_0015: &str = r#"
UPDATE channels SET channel_type = 'dm' WHERE channel_type = 'directmessage';
UPDATE channels SET channel_type = 'group_dm' WHERE channel_type = 'groupdirectmessage';
UPDATE channels SET channel_type = 'text' WHERE channel_type = 'textmessage';
"#;

// ── Migration 0016: Encrypt pending_dm_messages at rest ─────────────────────
const MIGRATION_0016: &str = r#"
-- content column was plaintext; migrate to encrypted columns.
-- New columns: content_cipher (base64), content_nonce (base64)
ALTER TABLE pending_dm_messages ADD COLUMN content_cipher TEXT;
ALTER TABLE pending_dm_messages ADD COLUMN content_nonce TEXT;
-- Backfill existing rows: wrap plaintext with a placeholder (will be re-encrypted on next insert)
-- Keep old content column for migration week, then drop in 0017.
"#;

// ── Migration 0017: Server public discovery visibility toggle ──────────────
const MIGRATION_0017: &str = r#"
ALTER TABLE spaces ADD COLUMN is_public INTEGER NOT NULL DEFAULT 1;
"#;

// ── Migration 0018: Deterministic 1:1 DM identity ───────────────────────────
// `pair_key` = "<min(userA,userB)>:<max(userA,userB)>" — order independent, so
// both participants derive the SAME key. One channel per pair, enforced by the
// UNIQUE channel_id and the PRIMARY KEY on pair_key. Fixes repeated "open DM"
// creating a second conversation whenever member rows were incomplete.
const MIGRATION_0018: &str = r#"
CREATE TABLE IF NOT EXISTS dm_pairs (
    pair_key   TEXT PRIMARY KEY,
    channel_id TEXT NOT NULL UNIQUE REFERENCES channels(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);

-- Backfill: the OLDEST 1:1 DM channel per pair wins; stale duplicates are left
-- unkeyed (they are merged lazily by `Database::find_direct_dm`).
INSERT OR IGNORE INTO dm_pairs (pair_key, channel_id)
SELECT MIN(m.user_id) || ':' || MAX(m.user_id), c.id
FROM channels c
JOIN channel_members m ON m.channel_id = c.id
WHERE c.space_id IS NULL
  AND c.channel_type IN ('dm', 'direct_message')
  AND (SELECT COUNT(*) FROM channel_members x WHERE x.channel_id = c.id) = 2
  -- no older channel holds exactly the same member set
  AND NOT EXISTS (
      SELECT 1 FROM channels c2
      JOIN channel_members m2 ON m2.channel_id = c2.id
      WHERE c2.space_id IS NULL
        AND c2.channel_type IN ('dm', 'direct_message')
        AND (SELECT COUNT(*) FROM channel_members x2 WHERE x2.channel_id = c2.id) = 2
        AND NOT EXISTS (
            SELECT 1 FROM channel_members a
            WHERE a.channel_id = c.id
              AND NOT EXISTS (
                  SELECT 1 FROM channel_members b
                  WHERE b.channel_id = c2.id AND b.user_id = a.user_id
              )
        )
        AND (c2.created_at < c.created_at OR (c2.created_at = c.created_at AND c2.id < c.id))
  )
GROUP BY c.id;
"#;

// ── Migration 0019: DM session version ──────────────────────────────────────
// A `dm_sessions` row persists a ratchet whose header key may have been taken
// from the stored identity row instead of the device key actually used for DH.
// Such rows can never decrypt and were re-saved forever, locking every DM. The
// version lets the loader tell those rows apart and rebuild a clean session
// (see `commands::messages::load_or_create_ratchet`).
const MIGRATION_0019: &str = r#"
ALTER TABLE dm_sessions ADD COLUMN session_version INTEGER NOT NULL DEFAULT 1;
"#;

// ── Migration 0020: Plaintext + bot payloads for bot messages ───────────────
// Bots have no E2EE key, so bot-api stores their text in `messages.content`
// (server-side) and writes the `bot-plaintext` sentinel into ciphertext/iv. The
// local mirror needs the same columns so those rows can render without ever
// going through a decryptor. User E2EE rows leave them NULL.
//
// Applied column-by-column in `run` (SQLite has no ADD COLUMN IF NOT EXISTS).
const MIGRATION_0020: &str = r#"
ALTER TABLE messages ADD COLUMN content TEXT;
ALTER TABLE messages ADD COLUMN embed TEXT;
ALTER TABLE messages ADD COLUMN components TEXT;
"#;

// ── Migration 0021: User profile background gradient ────────────────────────
const MIGRATION_0021: &str = r#"
ALTER TABLE local_identity ADD COLUMN profile_gradient TEXT;
ALTER TABLE user_profiles ADD COLUMN profile_gradient TEXT;
"#;

// ── Migration 0022: E2EE file metadata & centralized feature tables ───────────
const MIGRATION_0022: &str = r#"
CREATE TABLE IF NOT EXISTS activity_games (
    game_key        TEXT PRIMARY KEY,
    name            TEXT NOT NULL,
    total_seconds   INTEGER NOT NULL DEFAULT 0,
    last_played_at  INTEGER NOT NULL DEFAULT 0,
    cover_url       TEXT,
    app_id          TEXT
);

CREATE TABLE IF NOT EXISTS activity_tracks (
    track_key   TEXT PRIMARY KEY,
    title       TEXT NOT NULL,
    artist      TEXT NOT NULL,
    art_url     TEXT,
    played_at   INTEGER NOT NULL DEFAULT 0,
    play_count  INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS mls_local_key_packages (
    id          TEXT PRIMARY KEY,
    user_id     TEXT NOT NULL,
    kp_b64      TEXT NOT NULL,
    secret_blob TEXT NOT NULL,
    created_at  INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE TABLE IF NOT EXISTS mls_decrypted_cache (
    message_id      TEXT PRIMARY KEY,
    content_cipher  TEXT NOT NULL,
    content_nonce   TEXT NOT NULL,
    created_at      INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE TABLE IF NOT EXISTS mls_pending_publish (
    channel_id  TEXT PRIMARY KEY,
    payload     TEXT NOT NULL,
    created_at  INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE TABLE IF NOT EXISTS mls_handshake_attempts (
    channel_id      TEXT PRIMARY KEY,
    attempts        INTEGER NOT NULL DEFAULT 0,
    last_attempt_at INTEGER NOT NULL DEFAULT 0,
    last_request_at INTEGER NOT NULL DEFAULT 0
);
"#;

// ── Migration 0023: Query-plan performance indexes ────────────────────────────
const MIGRATION_0023: &str = r#"
CREATE INDEX IF NOT EXISTS idx_messages_waiting_mls ON messages(status, crypto_meta) WHERE status = 'waiting_key';
CREATE INDEX IF NOT EXISTS idx_messages_disappears ON messages(disappears_at) WHERE disappears_at IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_channels_space_pos ON channels(space_id, position);
CREATE INDEX IF NOT EXISTS idx_roles_space_pos ON roles(space_id, position DESC);
CREATE INDEX IF NOT EXISTS idx_offline_queue_due ON offline_queue(queued_at ASC, next_retry_at);
CREATE INDEX IF NOT EXISTS idx_user_profiles_username ON user_profiles(username);
CREATE INDEX IF NOT EXISTS idx_activity_games_total ON activity_games(total_seconds DESC);
CREATE INDEX IF NOT EXISTS idx_activity_games_recent ON activity_games(last_played_at DESC);
CREATE INDEX IF NOT EXISTS idx_activity_tracks_recent ON activity_tracks(played_at DESC);
CREATE INDEX IF NOT EXISTS idx_pending_dm_created ON pending_dm_messages(channel_id, created_at ASC);
"#;

// ── Migration 0024: Channel read state & mention counts ──────────────────────
const MIGRATION_0024: &str = r#"
CREATE INDEX IF NOT EXISTS idx_channels_unread ON channels(unread_count, mention_count) WHERE unread_count > 0 OR mention_count > 0;
"#;

// ── Migration 0025: Persistent bot flag on user_profiles ─────────────────────
const MIGRATION_0025: &str = r#"
ALTER TABLE user_profiles ADD COLUMN is_bot INTEGER NOT NULL DEFAULT 0;
"#;

// ── Migration 0026: Persistent game/music activity badges ──────────────────
// Column additions and activity_games backfill execute idempotently in run().
const MIGRATION_0026: &str = "";

// ── Migration 0027: Discovered games & artists counters ─────────────────────
// Column additions, discovery tables, and backfill execute idempotently in run().
const MIGRATION_0027: &str = "";

// ── Migration 0028: Composite top-tracks & recent-tracks indexes ─────────────
const MIGRATION_0028: &str = r#"
CREATE INDEX IF NOT EXISTS idx_activity_tracks_recent ON activity_tracks(played_at DESC);
CREATE INDEX IF NOT EXISTS idx_activity_tracks_top ON activity_tracks(play_count DESC, played_at DESC);
"#;

// ── Migration 0029: Additive MLS/activity/cache tables + P2 performance indexes
const MIGRATION_0029: &str = r#"
CREATE TABLE IF NOT EXISTS mls_local_key_packages (
    id          TEXT PRIMARY KEY,
    user_id     TEXT NOT NULL,
    kp_b64      TEXT NOT NULL,
    secret_blob TEXT NOT NULL,
    created_at  INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE TABLE IF NOT EXISTS mls_decrypted_cache (
    message_id      TEXT PRIMARY KEY,
    content_cipher  TEXT NOT NULL,
    content_nonce   TEXT NOT NULL,
    created_at      INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE TABLE IF NOT EXISTS mls_pending_publish (
    channel_id  TEXT PRIMARY KEY,
    payload     TEXT NOT NULL,
    created_at  INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE TABLE IF NOT EXISTS mls_handshake_attempts (
    channel_id      TEXT PRIMARY KEY,
    attempts        INTEGER NOT NULL DEFAULT 0,
    last_attempt_at INTEGER NOT NULL DEFAULT 0,
    last_request_at INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS activity_games (
    game_key        TEXT PRIMARY KEY,
    name            TEXT NOT NULL,
    total_seconds   INTEGER NOT NULL DEFAULT 0,
    last_played_at  INTEGER NOT NULL DEFAULT 0,
    cover_url       TEXT,
    app_id          TEXT
);

CREATE TABLE IF NOT EXISTS activity_tracks (
    track_key   TEXT PRIMARY KEY,
    title       TEXT NOT NULL,
    artist      TEXT NOT NULL,
    art_url     TEXT,
    played_at   INTEGER NOT NULL DEFAULT 0,
    play_count  INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS activity_discovered_games (
    game_key        TEXT PRIMARY KEY,
    first_seen_at   INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS activity_discovered_artists (
    artist_key      TEXT PRIMARY KEY,
    first_seen_at   INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS link_security_cache (
    url          TEXT PRIMARY KEY,
    verdict      TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    cached_at    INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS embed_preview_cache (
    url          TEXT PRIMARY KEY,
    payload_json TEXT NOT NULL,
    cached_at    INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_messages_created_at_desc ON messages(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_messages_pinned_channel ON messages(channel_id, created_at DESC) WHERE pinned = 1 AND deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_invites_space_created ON invites(space_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_dm_sessions_peer ON dm_sessions(peer_id);
CREATE INDEX IF NOT EXISTS idx_user_profiles_username_lower ON user_profiles(lower(username));
CREATE INDEX IF NOT EXISTS idx_user_profiles_display_name_lower ON user_profiles(lower(display_name));
CREATE INDEX IF NOT EXISTS idx_mls_local_kp_user_created ON mls_local_key_packages(user_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_link_security_cache_cached_at ON link_security_cache(cached_at);
CREATE INDEX IF NOT EXISTS idx_embed_preview_cache_cached_at ON embed_preview_cache(cached_at);
"#;

