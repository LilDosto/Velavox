//! Channel, space, role, invite, member and friend database operations

use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension};
use uuid::Uuid;

use crate::db::{cipher, Database};
use crate::error::{VeilError, VeilResult};
use crate::models::channel::{Channel, ChannelType};
use crate::models::space::Permissions;

type ProfileRow = (Uuid, String, String, Option<String>);

/// Column list shared by every `ChannelRow` query (order matters: `row_to_channel_row`).
const CHANNEL_ROW_COLS: &str =
    "c.id, c.space_id, c.name, c.channel_type, c.position, c.is_nsfw, c.is_e2ee, c.unread_count, c.mentioned, c.last_message_id, c.topic_ciphertext, c.slow_mode_seconds, c.permission_overrides, c.mention_count, c.last_read_message_id, c.last_read_at";

/// A locally stored 1:1 DM: outside any space, strictly `dm` (never `group_dm`).
const DM_CHANNEL_FILTER: &str = "c.space_id IS NULL AND c.channel_type IN ('dm', 'direct_message')";

/// Deterministic, order-independent identity of a 1:1 DM pair:
/// `"<min(uuid)>:<max(uuid)>"`. Both participants derive the same key, so the
/// same two users can never own two conversations.
pub fn dm_pair_key(a: &Uuid, b: &Uuid) -> String {
    let (lo, hi) = if a.as_u128() <= b.as_u128() { (a, b) } else { (b, a) };
    format!("{lo}:{hi}")
}

// ── Lightweight row views (IPC-shaped, built by the command layer) ──────────

/// One remote member profile row for batched `apply_members_sync_batch` writes.
pub struct MemberProfileSyncItem {
    pub user_id: Uuid,
    pub username: String,
    pub display_name: String,
    pub avatar_hash: Option<String>,
    pub banner_hash: Option<String>,
    pub bio: Option<String>,
    pub custom_status: Option<String>,
    pub has_gradient: bool,
    pub profile_gradient: Option<String>,
    pub game_seconds: Option<i64>,
    pub music_seconds: Option<i64>,
    pub show_badges: Option<bool>,
    pub unique_games: Option<i64>,
    pub unique_artists: Option<i64>,
}

pub struct SpaceRow {
    pub id: Uuid,
    pub name: String,
    pub icon_hash: Option<String>,
    pub owner_id: Uuid,
    pub member_count: u32,
    pub is_owner: bool,
    pub my_roles: Vec<Uuid>,
    pub banner_hash: Option<String>,
    pub description: Option<String>,
    pub custom_link: Option<String>,
    pub is_public: bool,
}

pub struct ChannelRow {
    pub id: Uuid,
    pub space_id: Option<Uuid>,
    pub name: String,
    pub channel_type: String,
    pub position: i32,
    pub is_nsfw: bool,
    pub is_e2ee: bool,
    pub unread_count: u32,
    pub mentioned: bool,
    pub last_message_id: Option<Uuid>,
    pub topic_ciphertext: Option<String>,
    pub slow_mode_seconds: u32,
    pub permission_overrides: Vec<crate::models::channel::PermissionOverride>,
    pub mention_count: u32,
    pub last_read_message_id: Option<Uuid>,
    pub last_read_at: i64,
}

pub struct RoleRow {
    pub id: Uuid,
    pub space_id: Uuid,
    pub name: String,
    pub color: Option<String>,
    pub permissions: Permissions,
    pub position: i32,
    pub is_default: bool,
}

pub struct InviteRow {
    pub id: Uuid,
    pub code: String,
    pub space_id: Uuid,
    pub creator_id: Uuid,
    pub creator_name: Option<String>,
    pub max_uses: Option<u32>,
    pub used_count: u32,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

pub struct MemberRow {
    pub user_id: Uuid,
    pub username: String,
    pub display_name: String,
    pub avatar_hash: Option<String>,
    pub profile_gradient: Option<String>,
    pub role_ids: Vec<Uuid>,
    pub online_status: String,
    /// Bot platform account (`users.is_bot`): the member list renders a BOT
    /// badge and always reports these as online.
    pub is_bot: bool,
    pub timeout_until: Option<i64>,
    pub total_game_seconds: i64,
    pub total_music_seconds: i64,
    pub show_activity_badges: bool,
    pub unique_games_count: i64,
    pub unique_artists_count: i64,
}

pub struct BanRow {
    pub user_id: Uuid,
    pub username: String,
    pub display_name: String,
    pub banned_by: Uuid,
    pub reason: Option<String>,
    pub created_at: DateTime<Utc>,
}

pub struct FriendRow {
    pub user_id: Uuid,
    pub username: String,
    pub display_name: String,
    pub avatar_hash: Option<String>,
    pub profile_gradient: Option<String>,
    pub status: String,
    pub online_status: String,
    pub total_game_seconds: i64,
    pub total_music_seconds: i64,
    pub show_activity_badges: bool,
    pub unique_games_count: i64,
    pub unique_artists_count: i64,
}

// ── Join bundle (one atomic local write per join) ──────────────────────────

/// Space columns fetched from the control plane (or the local row) for a join.
pub struct JoinSpace {
    pub id: Uuid,
    pub name: String,
    pub icon_hash: Option<String>,
    pub owner_id: Uuid,
    pub banner_hash: Option<String>,
    pub description: Option<String>,
    pub custom_link: Option<String>,
    pub is_public: bool,
}

/// Remote channel row; `channel_type` is already the DB string form.
pub struct JoinChannel {
    pub id: Uuid,
    pub name: String,
    pub channel_type: String,
    pub position: i32,
    pub is_nsfw: bool,
    pub is_e2ee: bool,
}

/// Remote role row.
pub struct JoinRole {
    pub id: Uuid,
    pub name: String,
    pub color: Option<String>,
    pub permissions: Permissions,
    pub position: i32,
}

/// Everything a join writes locally. Upserted in dependency order inside a
/// single transaction: space -> roles -> channels -> membership -> member roles.
pub struct JoinBundle {
    pub space: JoinSpace,
    pub channels: Vec<JoinChannel>,
    pub roles: Vec<JoinRole>,
    pub member_id: Uuid,
    pub member_role_ids: Vec<Uuid>,
}

/// A channel row as returned by the control plane. Every field except `id` is
/// optional: an omitted column must never overwrite local state with a
/// fabricated default during reconciliation.
#[derive(Debug, Clone)]
pub struct RemoteChannel {
    pub id: Uuid,
    pub name: Option<String>,
    pub channel_type: Option<String>,
    pub position: Option<i32>,
    pub is_nsfw: Option<bool>,
    pub is_e2ee: Option<bool>,
    pub topic: Option<String>,
    pub slow_mode_seconds: Option<i32>,
    pub permission_overrides: Option<String>,
}

/// Canonical role-permission format: the `Permissions` struct serialized as a
/// JSON object (camelCase keys). Older clients wrote a bare array of enabled
/// ids (`["administrator", …]`); both shapes are accepted here so existing
/// data keeps working. `Database::{get_role, list_roles}` rewrites legacy
/// array-shaped rows to the canonical object on read.
pub fn permissions_from_value(value: &serde_json::Value) -> Permissions {
    if let Some(ids) = value.as_array() {
        let mut permissions = Permissions::default();
        let ids: Vec<String> = ids
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        permissions.apply_ids(&ids);
        return permissions;
    }
    // Defensive: a double-encoded JSON string still yields the right struct.
    if let Some(raw) = value.as_str() {
        return permissions_from_json_str(raw);
    }
    // Full object (the canonical shape).
    if let Ok(permissions) = serde_json::from_value::<Permissions>(value.clone()) {
        return permissions;
    }
    // Partial object: merge over defaults so missing booleans stay false.
    let mut merged = serde_json::to_value(Permissions::default())
        .unwrap_or_else(|_| serde_json::Value::Object(serde_json::Map::new()));
    if let (Some(base), Some(incoming)) = (merged.as_object_mut(), value.as_object()) {
        for (key, val) in incoming {
            base.insert(key.clone(), val.clone());
        }
    }
    serde_json::from_value(merged).unwrap_or_default()
}

/// Tolerant parse of the stored permission JSON (object or legacy array).
pub fn permissions_from_json_str(raw: &str) -> Permissions {
    serde_json::from_str::<serde_json::Value>(raw)
        .map(|v| permissions_from_value(&v))
        .unwrap_or_default()
}

/// Serialize permissions in the one canonical format (JSON object).
pub fn permissions_to_value(permissions: &Permissions) -> serde_json::Value {
    serde_json::to_value(permissions)
        .unwrap_or_else(|_| serde_json::Value::Object(serde_json::Map::new()))
}

fn parse_uuids(json: &str) -> Vec<Uuid> {
    serde_json::from_str::<Vec<String>>(json)
        .unwrap_or_default()
        .iter()
        .filter_map(|s| Uuid::parse_str(s).ok())
        .collect()
}

impl Database {
    // ── Channels ────────────────────────────────────────────────────────────

    fn upsert_channel_on_conn(
        conn: &rusqlite::Connection,
        channel: &Channel,
        db_key: Option<&[u8; 32]>,
    ) -> VeilResult<()> {
        let overrides_json = serde_json::to_string(&channel.permission_overrides)
            .map_err(|_| VeilError::SerializationError)?;

        let topic_ciphertext = match (&channel.topic, db_key) {
            (Some(topic), Some(key)) => {
                let (ct, nonce) = cipher::encrypt(key, topic.as_bytes())?;
                Some(format!("{nonce}.{ct}"))
            }
            _ => None,
        };

        conn.execute(
            r#"INSERT INTO channels
               (id, space_id, name, channel_type, position, is_nsfw, is_e2ee,
                slow_mode_seconds, permission_overrides, last_message_id,
                unread_count, mentioned, topic_ciphertext, created_at, updated_at)
               VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,unixepoch())
               ON CONFLICT (id) DO UPDATE SET
                   space_id = excluded.space_id,
                   name = excluded.name,
                   channel_type = CASE
                       WHEN excluded.channel_type = 'text'
                            AND channels.channel_type <> 'text'
                       THEN channels.channel_type
                       ELSE excluded.channel_type
                   END,
                   position = excluded.position,
                   is_nsfw = excluded.is_nsfw,
                   is_e2ee = excluded.is_e2ee,
                   slow_mode_seconds = CASE
                       WHEN excluded.slow_mode_seconds > 0 THEN excluded.slow_mode_seconds
                       ELSE channels.slow_mode_seconds
                   END,
                   permission_overrides = channels.permission_overrides,
                   last_message_id = COALESCE(excluded.last_message_id, channels.last_message_id),
                   unread_count = channels.unread_count,
                   mentioned = channels.mentioned,
                   topic_ciphertext = COALESCE(excluded.topic_ciphertext, channels.topic_ciphertext),
                   updated_at = unixepoch()"#,
            params![
                channel.id.to_string(),
                channel.space_id.map(|id| id.to_string()),
                channel.name,
                channel.channel_type.to_db_string(),
                channel.position,
                channel.is_nsfw as i32,
                channel.is_e2ee as i32,
                channel.slow_mode_seconds as i64,
                overrides_json,
                channel.last_message_id.map(|id| id.to_string()),
                channel.unread_count as i64,
                channel.mentioned as i32,
                topic_ciphertext,
                channel.created_at.timestamp(),
            ],
        )?;
        Ok(())
    }

    pub fn upsert_channel(&self, channel: &Channel, db_key: Option<&[u8; 32]>) -> VeilResult<()> {
        let conn = self.lock()?;
        Self::upsert_channel_on_conn(&conn, channel, db_key)
    }

    /// Persist a batch of synced DM channels and their member lists in ONE SQLite transaction.
    pub fn upsert_dm_channels_batch(
        &self,
        items: &[(Channel, Vec<Uuid>)],
        self_id: &Uuid,
        db_key: Option<&[u8; 32]>,
    ) -> VeilResult<()> {
        if items.is_empty() {
            return Ok(());
        }
        let self_id_str = self_id.to_string();
        self.transaction(|tx| {
            for (channel, members) in items {
                Self::upsert_channel_on_conn(tx, channel, db_key)?;
                let cid_str = channel.id.to_string();
                tx.execute(
                    "INSERT OR IGNORE INTO channel_members (channel_id, user_id) VALUES (?1, ?2)",
                    params![cid_str, self_id_str],
                )?;
                for uid in members {
                    tx.execute(
                        "INSERT OR IGNORE INTO channel_members (channel_id, user_id) VALUES (?1, ?2)",
                        params![cid_str, uid.to_string()],
                    )?;
                }
            }
            Ok(())
        })
    }

    pub fn update_channel_details(
        &self,
        id: &Uuid,
        name: &str,
        position: i32,
        is_nsfw: bool,
        slow_mode_seconds: u32,
        topic: Option<&str>,
        db_key: Option<&[u8; 32]>,
    ) -> VeilResult<()> {
        let topic_ciphertext = match (topic, db_key) {
            (Some(t), Some(key)) if !t.trim().is_empty() => {
                let (ct, nonce) = cipher::encrypt(key, t.trim().as_bytes())?;
                Some(format!("{nonce}.{ct}"))
            }
            (Some(_), Some(_)) => None,
            _ => None,
        };
        let update_topic = topic.is_some() && db_key.is_some();
        if update_topic {
            self.execute(
                r#"UPDATE channels
                   SET name = ?1, position = ?2, is_nsfw = ?3, is_e2ee = 1,
                       slow_mode_seconds = ?4, topic_ciphertext = ?5, updated_at = unixepoch()
                   WHERE id = ?6"#,
                params![
                    name,
                    position,
                    is_nsfw as i32,
                    slow_mode_seconds as i64,
                    topic_ciphertext,
                    id.to_string(),
                ],
            )?;
        } else {
            self.execute(
                r#"UPDATE channels
                   SET name = ?1, position = ?2, is_nsfw = ?3, is_e2ee = 1,
                       slow_mode_seconds = ?4, updated_at = unixepoch()
                   WHERE id = ?5"#,
                params![
                    name,
                    position,
                    is_nsfw as i32,
                    slow_mode_seconds as i64,
                    id.to_string(),
                ],
            )?;
        }
        Ok(())
    }

    pub fn set_channel_topic_plain(
        &self,
        id: &Uuid,
        topic: Option<&str>,
        db_key: Option<&[u8; 32]>,
    ) -> VeilResult<()> {
        let Some(key) = db_key else { return Ok(()); };
        let topic_ciphertext = match topic.map(str::trim).filter(|s| !s.is_empty()) {
            Some(t) => {
                let (ct, nonce) = cipher::encrypt(key, t.as_bytes())?;
                Some(format!("{nonce}.{ct}"))
            }
            None => None,
        };
        self.execute(
            "UPDATE channels SET topic_ciphertext = ?1, updated_at = unixepoch() WHERE id = ?2",
            params![topic_ciphertext, id.to_string()],
        )?;
        Ok(())
    }

    /// Upsert one remote-owned channel without touching any local-only column
    /// (unread state, mentions, permission overrides, topic, slow mode).
    /// `channel_type`/`position`/flags are only written when the remote row
    /// actually supplied them, so a partial payload cannot rewrite the local
    /// category or sidebar order.
    #[allow(dead_code)] // single-row helper; bulk sync uses reconcile_space_channels
    pub fn upsert_remote_channel(&self, space_id: &Uuid, channel: &RemoteChannel) -> VeilResult<()> {
        self.transaction(|tx| write_remote_channel(tx, space_id, channel).map(|_| ()))
    }

    /// Reconcile the local channel list of one space with a complete remote
    /// page: remote channels are upserted (add/reorder/rename propagate), and
    /// only when `remote_complete` is true are local channels missing from the
    /// page removed (deleted remotely). An error or partial page never deletes.
    /// Returns the number of locally removed channels.
    pub fn reconcile_space_channels(
        &self,
        space_id: &Uuid,
        remote: &[RemoteChannel],
        remote_complete: bool,
    ) -> VeilResult<usize> {
        let sid = space_id.to_string();
        self.transaction(|tx| {
            for channel in remote {
                write_remote_channel(tx, space_id, channel)?;
            }
            if !remote_complete {
                return Ok(0);
            }

            let remote_ids: std::collections::HashSet<String> =
                remote.iter().map(|c| c.id.to_string()).collect();
            let local_ids: Vec<String> = {
                let mut stmt = tx.prepare("SELECT id FROM channels WHERE space_id = ?1")?;
                let rows = stmt.query_map(params![&sid], |row| row.get::<_, String>(0))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };

            let mut removed = 0usize;
            for id in local_ids {
                if !remote_ids.contains(&id) {
                    // Messages and channel_members cascade with the channel row.
                    removed += tx.execute(
                        "DELETE FROM channels WHERE id = ?1 AND space_id = ?2",
                        params![id, &sid],
                    )?;
                }
            }
            Ok(removed)
        })
    }

    pub fn get_channel(&self, id: &Uuid, db_key: Option<&[u8; 32]>) -> VeilResult<Option<Channel>> {
        let rows = self.query_map(
            r#"SELECT id, space_id, name, channel_type, position, topic_ciphertext,
                      is_nsfw, is_e2ee, slow_mode_seconds, permission_overrides,
                      created_at, last_message_id, unread_count, mentioned
               FROM channels WHERE id = ?1"#,
            params![id.to_string()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i32>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<i32>>(6)?,
                    row.get::<_, Option<i32>>(7)?,
                    row.get::<_, i64>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, i64>(10)?,
                    row.get::<_, Option<String>>(11)?,
                    row.get::<_, i64>(12)?,
                    row.get::<_, i32>(13)?,
                ))
            },
        )?;

        let Some(row) = rows.into_iter().next() else {
            return Ok(None);
        };

        let topic = match (&row.5, db_key) {
            (Some(stored), Some(key)) => {
                let (nonce, ct) = stored.split_once('.').ok_or(VeilError::DecryptionError)?;
                let plain = cipher::decrypt(key, ct, nonce)?;
                Some(String::from_utf8(plain).map_err(|_| VeilError::DecryptionError)?)
            }
            _ => None,
        };

        Ok(Some(Channel {
            id: Uuid::parse_str(&row.0).unwrap_or_else(|_| Uuid::nil()),
            space_id: row.1.as_deref().and_then(|s| Uuid::parse_str(s).ok()),
            name: row.2,
            channel_type: ChannelType::from_db_string(&row.3),
            position: row.4,
            topic,
            is_nsfw: row.6.unwrap_or(0) != 0,
            is_e2ee: row.7.unwrap_or(1) != 0,
            slow_mode_seconds: row.8.max(0) as u32,
            permission_overrides: serde_json::from_str(&row.9).unwrap_or_default(),
            created_at: DateTime::from_timestamp(row.10, 0).unwrap_or_else(Utc::now),
            last_message_id: row.11.as_deref().and_then(|s| Uuid::parse_str(s).ok()),
            unread_count: row.12.max(0) as u32,
            mentioned: row.13 != 0,
        }))
    }

    pub fn get_channels_for_space(&self, space_id: &Uuid) -> VeilResult<Vec<ChannelRow>> {
        self.query_map(
            r#"SELECT id, space_id, name, channel_type, position, is_nsfw, is_e2ee,
                      unread_count, mentioned, last_message_id, topic_ciphertext, slow_mode_seconds, permission_overrides,
                      mention_count, last_read_message_id, last_read_at
               FROM channels WHERE space_id = ?1 ORDER BY position ASC"#,
            params![space_id.to_string()],
            row_to_channel_row,
        )
    }

    pub fn list_dm_channels(&self) -> VeilResult<Vec<ChannelRow>> {
        self.query_map(
            r#"SELECT id, space_id, name, channel_type, position, is_nsfw, is_e2ee,
                      unread_count, mentioned, last_message_id, topic_ciphertext, slow_mode_seconds, permission_overrides,
                      mention_count, last_read_message_id, last_read_at
               FROM channels WHERE space_id IS NULL ORDER BY position ASC"#,
            [],
            row_to_channel_row,
        )
    }

    pub fn list_all_channels(&self) -> VeilResult<Vec<ChannelRow>> {
        self.query_map(
            &format!("SELECT {CHANNEL_ROW_COLS} FROM channels c ORDER BY c.position ASC"),
            [],
            row_to_channel_row,
        )
    }

    pub fn get_channel_row(&self, channel_id: &Uuid) -> VeilResult<Option<ChannelRow>> {
        self.query_map(
            &format!("SELECT {CHANNEL_ROW_COLS} FROM channels c WHERE c.id = ?1 LIMIT 1"),
            params![channel_id.to_string()],
            row_to_channel_row,
        )
        .map(|mut rows| rows.pop())
    }

    pub fn delete_channel(&self, id: &Uuid) -> VeilResult<()> {
        self.execute("DELETE FROM channels WHERE id = ?1", params![id.to_string()])?;
        Ok(())
    }

    pub fn next_channel_position(&self, space_id: Option<&Uuid>) -> VeilResult<i32> {
        let (sql, param) = match space_id {
            Some(id) => (
                "SELECT COALESCE(MAX(position), -1) + 1 FROM channels WHERE space_id = ?1",
                id.to_string(),
            ),
            None => (
                "SELECT COALESCE(MAX(position), -1) + 1 FROM channels WHERE space_id IS NULL",
                String::new(),
            ),
        };
        let pos: i64 = if space_id.is_some() {
            self.query_row(sql, params![param], |row| row.get(0))?
        } else {
            self.query_row(sql, [], |row| row.get(0))?
        };
        Ok(pos as i32)
    }

    #[allow(dead_code)] // Legacy helper delegating to mark_channel_read_at
    pub fn mark_channel_read(&self, channel_id: &Uuid) -> VeilResult<()> {
        self.mark_channel_read_at(channel_id, None, Utc::now().timestamp())
    }

    pub fn mark_channel_read_at(
        &self,
        channel_id: &Uuid,
        last_read_message_id: Option<&Uuid>,
        read_at: i64,
    ) -> VeilResult<()> {
        self.execute(
            "UPDATE channels
             SET unread_count = 0,
                 mention_count = 0,
                 mentioned = 0,
                 last_read_message_id = COALESCE(?1, last_message_id, last_read_message_id),
                 last_read_at = MAX(last_read_at, ?2)
             WHERE id = ?3",
            params![
                last_read_message_id.map(|id| id.to_string()),
                read_at.max(0),
                channel_id.to_string(),
            ],
        )?;
        Ok(())
    }

    /// Increment unread counters atomically and return `(unread_count, mention_count)`.
    pub fn increment_unread(&self, channel_id: &Uuid, mentioned: bool) -> VeilResult<(u32, u32)> {
        let mention_inc: i64 = if mentioned { 1 } else { 0 };
        self.execute(
            "UPDATE channels
             SET unread_count = unread_count + 1,
                 mention_count = mention_count + ?1,
                 mentioned = MAX(mentioned, ?2)
             WHERE id = ?3",
            params![mention_inc, mentioned as i32, channel_id.to_string()],
        )?;
        let counts: Option<(i64, i64)> = self
            .query_map(
                "SELECT unread_count, mention_count FROM channels WHERE id = ?1",
                params![channel_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map(|mut rows| rows.pop())?;
        let (unread, mentions) = counts.unwrap_or((0, 0));
        Ok((unread.max(0) as u32, mentions.max(0) as u32))
    }

    /// Apply a newer remote `channel_read_states` watermark locally (monotonic by `read_at`).
    pub fn reconcile_channel_read_state(
        &self,
        channel_id: &Uuid,
        remote_last_read_msg: Option<&Uuid>,
        remote_read_at: i64,
    ) -> VeilResult<bool> {
        let current: Option<i64> = self
            .query_map(
                "SELECT last_read_at FROM channels WHERE id = ?1",
                params![channel_id.to_string()],
                |row| row.get(0),
            )
            .map(|mut rows| rows.pop())?;
        let Some(local_read_at) = current else {
            return Ok(false);
        };
        if remote_read_at <= local_read_at {
            return Ok(false);
        }
        let changed = self.execute(
            "UPDATE channels
             SET unread_count = 0,
                 mention_count = 0,
                 mentioned = 0,
                 last_read_message_id = COALESCE(?1, last_read_message_id),
                 last_read_at = ?2
             WHERE id = ?3 AND last_read_at < ?2",
            params![
                remote_last_read_msg.map(|id| id.to_string()),
                remote_read_at,
                channel_id.to_string(),
            ],
        )?;
        Ok(changed > 0)
    }

    pub fn total_unread_summary(
        &self,
        muted_channels: &std::collections::HashSet<String>,
        muted_spaces: &std::collections::HashSet<String>,
    ) -> VeilResult<(u32, u32)> {
        let rows: Vec<(String, Option<String>, i64, i64)> = self.query_map(
            "SELECT id, space_id, unread_count, mention_count FROM channels WHERE unread_count > 0 OR mention_count > 0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        let mut total_unread: u32 = 0;
        let mut total_mentions: u32 = 0;
        for (cid, sid, unread, mentions) in rows {
            total_mentions = total_mentions.saturating_add(mentions.max(0) as u32);
            let is_muted = muted_channels.contains(&cid)
                || sid.as_deref().map(|s| muted_spaces.contains(s)).unwrap_or(false);
            if !is_muted {
                total_unread = total_unread.saturating_add(unread.max(0) as u32);
            }
        }
        Ok((total_unread, total_mentions))
    }

    // ── Spaces ──────────────────────────────────────────────────────────────

    pub fn insert_space(
        &self,
        id: &Uuid,
        name: &str,
        icon_hash: Option<&str>,
        owner_id: &Uuid,
    ) -> VeilResult<()> {
        self.insert_space_full(id, name, icon_hash, owner_id, None, None, None, true)
    }

    pub fn insert_space_full(
        &self,
        id: &Uuid,
        name: &str,
        icon_hash: Option<&str>,
        owner_id: &Uuid,
        banner_hash: Option<&str>,
        description: Option<&str>,
        custom_link: Option<&str>,
        is_public: bool,
    ) -> VeilResult<()> {
        let icon_val: Option<&str> = icon_hash.filter(|s| !s.is_empty());
        let banner_val: Option<&str> = banner_hash.filter(|s| !s.is_empty());
        let desc_val: Option<&str> = description.filter(|s| !s.is_empty());
        let link_val: Option<&str> = custom_link.filter(|s| !s.is_empty());
        self.execute(
            r#"INSERT INTO spaces (id, name, icon_hash, owner_id, member_count, is_owner, banner_hash, description, custom_link, is_public)
               VALUES (?1, ?2, ?3, ?4, 1, 0, ?5, ?6, ?7, ?8)
               ON CONFLICT(id) DO UPDATE SET
                 name = excluded.name,
                 icon_hash = coalesce(nullif(excluded.icon_hash, ''), spaces.icon_hash),
                 owner_id = excluded.owner_id,
                 banner_hash = coalesce(nullif(excluded.banner_hash, ''), spaces.banner_hash),
                 description = coalesce(nullif(excluded.description, ''), spaces.description),
                 custom_link = coalesce(nullif(excluded.custom_link, ''), spaces.custom_link),
                 is_public = excluded.is_public,
                 updated_at = unixepoch()"#,
            params![
                id.to_string(),
                name,
                icon_val,
                owner_id.to_string(),
                banner_val,
                desc_val,
                link_val,
                is_public as i32,
            ],
        )?;
        self.add_space_member(id, owner_id)?;
        Ok(())
    }

    pub fn set_space_public(&self, id: &Uuid, is_public: bool) -> VeilResult<()> {
        self.execute(
            "UPDATE spaces SET is_public = ?1, updated_at = unixepoch() WHERE id = ?2",
            params![is_public as i32, id.to_string()],
        )?;
        Ok(())
    }

    pub fn set_space_owner(&self, id: &Uuid, user_id: &Uuid, _is_owner: bool) -> VeilResult<()> {
        let space = self.get_space(id)?;
        let actual_owner = space.as_ref().map(|s| s.owner_id == *user_id).unwrap_or(false);
        self.execute(
            "UPDATE spaces SET is_owner = ?1 WHERE id = ?2",
            params![actual_owner as i32, id.to_string()],
        )?;
        Ok(())
    }

    pub fn update_space(
        &self,
        id: &Uuid,
        name: Option<&str>,
        icon_hash: Option<Option<&str>>,
        banner_hash: Option<Option<&str>>,
        description: Option<Option<&str>>,
    ) -> VeilResult<()> {
        if let Some(n) = name {
            self.execute(
                "UPDATE spaces SET name = ?1, updated_at = unixepoch() WHERE id = ?2",
                params![n, id.to_string()],
            )?;
        }
        if let Some(i) = icon_hash {
            self.execute(
                "UPDATE spaces SET icon_hash = ?1, updated_at = unixepoch() WHERE id = ?2",
                params![i, id.to_string()],
            )?;
        }
        if let Some(b) = banner_hash {
            self.execute(
                "UPDATE spaces SET banner_hash = ?1, updated_at = unixepoch() WHERE id = ?2",
                params![b, id.to_string()],
            )?;
        }
        if let Some(d) = description {
            self.execute(
                "UPDATE spaces SET description = ?1, updated_at = unixepoch() WHERE id = ?2",
                params![d, id.to_string()],
            )?;
        }
        Ok(())
    }

    pub fn transfer_space_ownership(&self, space_id: &Uuid, new_owner_id: &Uuid) -> VeilResult<()> {
        self.execute(
            "UPDATE spaces SET owner_id = ?1, is_owner = 0, updated_at = unixepoch() WHERE id = ?2",
            params![new_owner_id.to_string(), space_id.to_string()],
        )?;
        Ok(())
    }

    pub fn get_space(&self, id: &Uuid) -> VeilResult<Option<SpaceRow>> {
        let rows = self.query_map(
            r#"SELECT id, name, icon_hash, owner_id, member_count, is_owner, my_roles, banner_hash, description, custom_link, coalesce(is_public, 1)
               FROM spaces WHERE id = ?1"#,
            params![id.to_string()],
            row_to_space_row,
        )?;
        Ok(rows.into_iter().next())
    }

    /// Topluluk kısa bağlantısı (custom_link) ile topluluk bul.
    pub fn get_space_by_custom_link(&self, link: &str) -> VeilResult<Option<SpaceRow>> {
        let rows = self.query_map(
            r#"SELECT id, name, icon_hash, owner_id, member_count, is_owner, my_roles, banner_hash, description, custom_link, coalesce(is_public, 1)
               FROM spaces WHERE custom_link = ?1"#,
            params![link],
            row_to_space_row,
        )?;
        Ok(rows.into_iter().next())
    }

    /// Özel bağlantıyı ayarla. Zaten doluysa değiştirilemez (bir kez alınır).
    /// Boş değer bağlantıyı hiç oluşturulmamış gibi bırakır — iptal yoktur.
    pub fn set_custom_link(&self, id: &Uuid, link: &str) -> VeilResult<bool> {
        let current: Option<String> = self
            .query_row(
                "SELECT custom_link FROM spaces WHERE id = ?1",
                params![id.to_string()],
                |row| row.get(0),
            )
            .unwrap_or(None);
        if current.as_deref().map(|c| !c.is_empty()).unwrap_or(false) {
            return Ok(false);
        }
        self.execute(
            "UPDATE spaces SET custom_link = ?1, updated_at = unixepoch() WHERE id = ?2",
            params![link, id.to_string()],
        )?;
        Ok(true)
    }

    pub fn list_spaces(&self) -> VeilResult<Vec<SpaceRow>> {
        self.query_map(
            r#"SELECT id, name, icon_hash, owner_id, member_count, is_owner, my_roles, banner_hash, description, custom_link, coalesce(is_public, 1)
               FROM spaces ORDER BY name ASC"#,
            [],
            row_to_space_row,
        )
    }

    pub fn delete_space(&self, id: &Uuid) -> VeilResult<()> {
        let sid = id.to_string();
        let _ = self.execute(
            "DELETE FROM messages WHERE channel_id IN (SELECT id FROM channels WHERE space_id = ?1)",
            params![sid],
        );
        let _ = self.execute(
            "DELETE FROM channel_members WHERE channel_id IN (SELECT id FROM channels WHERE space_id = ?1)",
            params![sid],
        );
        let _ = self.execute("DELETE FROM channels WHERE space_id = ?1", params![sid]);
        let _ = self.execute(
            "DELETE FROM role_members WHERE role_id IN (SELECT id FROM roles WHERE space_id = ?1)",
            params![sid],
        );
        let _ = self.execute("DELETE FROM roles WHERE space_id = ?1", params![sid]);
        let _ = self.execute("DELETE FROM space_members WHERE space_id = ?1", params![sid]);
        let _ = self.execute("DELETE FROM banned_members WHERE space_id = ?1", params![sid]);
        let _ = self.execute("DELETE FROM invites WHERE space_id = ?1", params![sid]);
        let _ = self.execute("DELETE FROM spaces WHERE id = ?1", params![sid]);
        Ok(())
    }

    // ── Members ─────────────────────────────────────────────────────────────

    /// Batch-write space member profiles, memberships, role assignments, and
    /// presence updates inside a SINGLE SQLite immediate transaction (1 WAL commit).
    pub fn apply_members_sync_batch(
        &self,
        space_id: &Uuid,
        profiles: &[MemberProfileSyncItem],
        role_assignments: &[(Uuid, Vec<Uuid>)],
        presences: &[(Uuid, String)],
    ) -> VeilResult<()> {
        let _ = self.ensure_profile_activity_badge_columns();
        let space_id_str = space_id.to_string();
        self.transaction(|tx| {
            for p in profiles {
                let uid_str = p.user_id.to_string();
                tx.execute(
                    r#"INSERT INTO user_profiles (id, username, display_name, avatar_hash, dh_public_key, signing_public_key, banner_hash, bio_ciphertext, custom_status, updated_at)
                       VALUES (?1, ?2, ?3, ?4, '', '', ?5, ?6, ?7, unixepoch())
                       ON CONFLICT(id) DO UPDATE SET
                         username = CASE WHEN ?2 != '' THEN ?2 ELSE user_profiles.username END,
                         display_name = CASE WHEN ?3 != '' THEN ?3 ELSE user_profiles.display_name END,
                         avatar_hash = COALESCE(?4, user_profiles.avatar_hash),
                         banner_hash = COALESCE(?5, user_profiles.banner_hash),
                         bio_ciphertext = COALESCE(?6, user_profiles.bio_ciphertext),
                         custom_status = COALESCE(?7, user_profiles.custom_status),
                         updated_at = unixepoch()"#,
                    params![
                        uid_str,
                        p.username,
                        p.display_name,
                        p.avatar_hash,
                        p.banner_hash,
                        p.bio,
                        p.custom_status,
                    ],
                )?;
                if p.has_gradient {
                    tx.execute(
                        "UPDATE user_profiles SET profile_gradient = ?1, updated_at = unixepoch() WHERE id = ?2",
                        params![p.profile_gradient, uid_str],
                    )?;
                }
                if p.game_seconds.is_some() || p.music_seconds.is_some() || p.show_badges.is_some() {
                    let g = p.game_seconds.map(|v| v.max(0));
                    let m = p.music_seconds.map(|v| v.max(0));
                    let show = p.show_badges.map(|v| if v { 1i64 } else { 0i64 });
                    let _ = tx.execute(
                        "UPDATE user_profiles
                         SET total_game_seconds = CASE WHEN ?1 IS NOT NULL THEN MAX(COALESCE(total_game_seconds, 0), ?1) ELSE total_game_seconds END,
                             total_music_seconds = CASE WHEN ?2 IS NOT NULL THEN MAX(COALESCE(total_music_seconds, 0), ?2) ELSE total_music_seconds END,
                             show_activity_badges = COALESCE(?3, show_activity_badges),
                             updated_at = unixepoch()
                         WHERE id = ?4",
                        params![g, m, show, uid_str],
                    );
                }
                if p.unique_games.is_some() || p.unique_artists.is_some() {
                    let ug = p.unique_games.map(|v| v.max(0));
                    let ua = p.unique_artists.map(|v| v.max(0));
                    let _ = tx.execute(
                        "UPDATE user_profiles
                         SET unique_games_count = CASE WHEN ?1 IS NOT NULL THEN MAX(COALESCE(unique_games_count, 0), ?1) ELSE unique_games_count END,
                             unique_artists_count = CASE WHEN ?2 IS NOT NULL THEN MAX(COALESCE(unique_artists_count, 0), ?2) ELSE unique_artists_count END,
                             updated_at = unixepoch()
                         WHERE id = ?3",
                        params![ug, ua, uid_str],
                    );
                }
                tx.execute(
                    "INSERT OR IGNORE INTO space_members (space_id, user_id) VALUES (?1, ?2)",
                    params![space_id_str, uid_str],
                )?;
            }

            for (uid, rids) in role_assignments {
                let uid_str = uid.to_string();
                let ids: Vec<String> = rids.iter().map(|id| id.to_string()).collect();
                let json = serde_json::to_string(&ids).map_err(|_| VeilError::SerializationError)?;
                tx.execute(
                    "INSERT OR IGNORE INTO space_members (space_id, user_id) VALUES (?1, ?2)",
                    params![space_id_str, uid_str],
                )?;
                tx.execute(
                    "UPDATE space_members SET role_ids = ?1 WHERE space_id = ?2 AND user_id = ?3",
                    params![json, space_id_str, uid_str],
                )?;
            }

            for (uid, status) in presences {
                let _ = tx.execute(
                    "UPDATE user_profiles SET online_status = ?1, updated_at = unixepoch() WHERE id = ?2",
                    params![status, uid.to_string()],
                );
            }

            if !profiles.is_empty() || !role_assignments.is_empty() {
                let _ = tx.execute(
                    r#"UPDATE spaces SET member_count = (
                           SELECT COUNT(*) FROM space_members WHERE space_id = ?1
                       ), updated_at = unixepoch() WHERE id = ?1"#,
                    params![space_id_str],
                );
            }
            Ok(())
        })
    }

    /// Batch-write presence status updates in a single SQLite transaction.
    pub fn update_presences_batch(&self, updates: &[(Uuid, String)]) -> VeilResult<()> {
        if updates.is_empty() {
            return Ok(());
        }
        self.transaction(|tx| {
            for (uid, status) in updates {
                let _ = tx.execute(
                    "UPDATE user_profiles SET online_status = ?1, updated_at = unixepoch() WHERE id = ?2",
                    params![status, uid.to_string()],
                );
            }
            Ok(())
        })
    }

    pub fn add_space_member(&self, space_id: &Uuid, user_id: &Uuid) -> VeilResult<()> {
        self.execute(
            "INSERT OR IGNORE INTO space_members (space_id, user_id) VALUES (?1, ?2)",
            params![space_id.to_string(), user_id.to_string()],
        )?;
        self.execute(
            r#"UPDATE spaces SET member_count = (
                   SELECT COUNT(*) FROM space_members WHERE space_id = ?1
               ), updated_at = unixepoch() WHERE id = ?1"#,
            params![space_id.to_string()],
        )?;
        Ok(())
    }

    /// Idempotent join write: space, roles, channels, membership and the
    /// member's role ids land in ONE transaction, in foreign-key order.
    /// Safe to call twice (duplicate join / retry): every statement upserts,
    /// so a failed join leaves nothing behind and a repeated join changes nothing.
    pub fn upsert_join_bundle(&self, bundle: &JoinBundle) -> VeilResult<()> {
        let space = &bundle.space;
        let space_id = space.id.to_string();
        let is_owner = space.owner_id == bundle.member_id;

        self.transaction(|tx| {
            // A custom link already owned by another local space is left alone:
            // the unique index would otherwise abort the whole join.
            let link: Option<&str> = space.custom_link.as_deref().filter(|l| !l.is_empty());
            let link_taken = match link {
                Some(l) => {
                    tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM spaces WHERE custom_link = ?1 AND id != ?2)",
                        params![l, space_id],
                        |row| row.get::<_, i64>(0),
                    )? > 0
                }
                None => false,
            };
            let link = if link_taken { None } else { link };

            tx.execute(
                r#"INSERT INTO spaces
                     (id, name, icon_hash, owner_id, member_count, is_owner, banner_hash, description, custom_link, is_public)
                   VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6, ?7, ?8, ?9)
                   ON CONFLICT(id) DO UPDATE SET
                     name = excluded.name,
                     icon_hash = coalesce(nullif(excluded.icon_hash, ''), spaces.icon_hash),
                     owner_id = excluded.owner_id,
                     is_owner = excluded.is_owner,
                     banner_hash = coalesce(nullif(excluded.banner_hash, ''), spaces.banner_hash),
                     description = coalesce(nullif(excluded.description, ''), spaces.description),
                     custom_link = coalesce(nullif(excluded.custom_link, ''), spaces.custom_link),
                     is_public = excluded.is_public,
                     updated_at = unixepoch()"#,
                params![
                    space_id,
                    space.name,
                    space.icon_hash.as_deref().filter(|s| !s.is_empty()),
                    space.owner_id.to_string(),
                    is_owner as i32,
                    space.banner_hash.as_deref().filter(|s| !s.is_empty()),
                    space.description.as_deref().filter(|s| !s.is_empty()),
                    link,
                    space.is_public as i32,
                ],
            )?;

            // The remote owner usually has no local profile row; space_members.user_id has no FK.
            tx.execute(
                "INSERT OR IGNORE INTO space_members (space_id, user_id) VALUES (?1, ?2)",
                params![space_id, space.owner_id.to_string()],
            )?;

            for role in &bundle.roles {
                let perms_json = serde_json::to_string(&role.permissions)
                    .map_err(|_| VeilError::SerializationError)?;
                tx.execute(
                    r#"INSERT INTO roles (id, space_id, name, color, permissions, position, is_default)
                       VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)
                       ON CONFLICT(id) DO UPDATE SET
                         name = excluded.name,
                         color = excluded.color,
                         permissions = excluded.permissions,
                         position = excluded.position"#,
                    params![
                        role.id.to_string(),
                        space_id,
                        role.name,
                        role.color,
                        perms_json,
                        role.position,
                    ],
                )?;
            }

            for ch in &bundle.channels {
                // ON CONFLICT (not INSERT OR REPLACE): a re-join must not delete
                // local messages, unread state or the channel topic.
                tx.execute(
                    r#"INSERT INTO channels (id, space_id, name, channel_type, position, is_nsfw, is_e2ee)
                       VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                       ON CONFLICT(id) DO UPDATE SET
                         space_id = excluded.space_id,
                         name = excluded.name,
                         channel_type = excluded.channel_type,
                         position = excluded.position,
                         is_nsfw = excluded.is_nsfw,
                         is_e2ee = excluded.is_e2ee,
                         updated_at = unixepoch()"#,
                    params![
                        ch.id.to_string(),
                        space_id,
                        ch.name,
                        ch.channel_type,
                        ch.position,
                        ch.is_nsfw as i32,
                        ch.is_e2ee as i32,
                    ],
                )?;
            }

            tx.execute(
                "INSERT OR IGNORE INTO space_members (space_id, user_id) VALUES (?1, ?2)",
                params![space_id, bundle.member_id.to_string()],
            )?;

            if !bundle.member_role_ids.is_empty() {
                let ids: Vec<String> =
                    bundle.member_role_ids.iter().map(|id| id.to_string()).collect();
                let json = serde_json::to_string(&ids).map_err(|_| VeilError::SerializationError)?;
                tx.execute(
                    "UPDATE space_members SET role_ids = ?1 WHERE space_id = ?2 AND user_id = ?3",
                    params![json, space_id, bundle.member_id.to_string()],
                )?;
            }

            tx.execute(
                r#"UPDATE spaces SET member_count = (
                       SELECT COUNT(*) FROM space_members WHERE space_id = ?1
                   ), updated_at = unixepoch() WHERE id = ?1"#,
                params![space_id],
            )?;
            Ok(())
        })
    }

    pub fn remove_space_member(&self, space_id: &Uuid, user_id: &Uuid) -> VeilResult<()> {
        self.execute(
            "DELETE FROM space_members WHERE space_id = ?1 AND user_id = ?2",
            params![space_id.to_string(), user_id.to_string()],
        )?;
        self.execute(
            r#"UPDATE spaces SET member_count = (
                   SELECT COUNT(*) FROM space_members WHERE space_id = ?1
               ), updated_at = unixepoch() WHERE id = ?1"#,
            params![space_id.to_string()],
        )?;
        Ok(())
    }

    pub fn list_space_members(&self, space_id: &Uuid) -> VeilResult<Vec<MemberRow>> {
        // Bots are ordinary `space_members` rows here (mirrored from
        // `server_bots` on every sync), so the same query returns them.
        let _ = self.ensure_profile_bot_column();
        let _ = self.ensure_profile_activity_badge_columns();
        let bot_aware = self.query_map(
            r#"SELECT m.user_id,
                      COALESCE(p.username, i.username, 'kullanici-' || substr(m.user_id, 1, 8)) AS username,
                      COALESCE(p.display_name, i.display_name, p.username, i.username, 'Kullanıcı') AS display_name,
                      COALESCE(p.avatar_hash, i.avatar_hash) AS avatar_hash,
                      m.role_ids,
                      CASE WHEN COALESCE(p.is_bot, 0) = 1 THEN 'online'
                           ELSE COALESCE(p.online_status, 'offline') END AS online_status,
                      COALESCE(p.is_bot, 0) AS is_bot,
                      m.timeout_until,
                      COALESCE(p.profile_gradient, i.profile_gradient) AS profile_gradient,
                      CASE WHEN COALESCE(p.is_bot, 0) = 1 THEN 0
                           ELSE MAX(COALESCE(p.total_game_seconds, 0), COALESCE(i.total_game_seconds, 0)) END AS total_game_seconds,
                      CASE WHEN COALESCE(p.is_bot, 0) = 1 THEN 0
                           ELSE MAX(COALESCE(p.total_music_seconds, 0), COALESCE(i.total_music_seconds, 0)) END AS total_music_seconds,
                      CASE WHEN COALESCE(p.is_bot, 0) = 1 THEN 0
                           ELSE COALESCE(i.show_activity_badges, p.show_activity_badges, 1) END AS show_activity_badges,
                      CASE WHEN COALESCE(p.is_bot, 0) = 1 THEN 0
                           ELSE MAX(COALESCE(p.unique_games_count, 0), COALESCE(i.unique_games_count, 0)) END AS unique_games_count,
                      CASE WHEN COALESCE(p.is_bot, 0) = 1 THEN 0
                           ELSE MAX(COALESCE(p.unique_artists_count, 0), COALESCE(i.unique_artists_count, 0)) END AS unique_artists_count
               FROM space_members m
               LEFT JOIN user_profiles p ON p.id = m.user_id
               LEFT JOIN local_identity i ON i.id = m.user_id
               WHERE m.space_id = ?1 ORDER BY display_name ASC"#,
            params![space_id.to_string()],
            row_to_member_row,
        );
        match bot_aware {
            Ok(rows) => Ok(rows),
            // A database whose `user_profiles` predates the bot/badge columns
            // must still list its members.
            Err(_) => self.query_map(
                r#"SELECT m.user_id,
                          COALESCE(p.username, i.username, 'kullanici-' || substr(m.user_id, 1, 8)) AS username,
                          COALESCE(p.display_name, i.display_name, p.username, i.username, 'Kullanıcı') AS display_name,
                          COALESCE(p.avatar_hash, i.avatar_hash) AS avatar_hash,
                          m.role_ids,
                          COALESCE(p.online_status, 'offline') AS online_status,
                          0 AS is_bot,
                          m.timeout_until,
                          COALESCE(p.profile_gradient, i.profile_gradient) AS profile_gradient
                   FROM space_members m
                   LEFT JOIN user_profiles p ON p.id = m.user_id
                   LEFT JOIN local_identity i ON i.id = m.user_id
                   WHERE m.space_id = ?1 ORDER BY display_name ASC"#,
                params![space_id.to_string()],
                row_to_member_row,
            ),
        }
    }

    fn ensure_profile_activity_badge_columns(&self) -> VeilResult<()> {
        static ENSURED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        use std::sync::atomic::Ordering;
        if ENSURED.load(Ordering::Relaxed) {
            return Ok(());
        }
        for table in ["user_profiles", "local_identity"] {
            for (col, decl) in [
                ("total_game_seconds", "INTEGER NOT NULL DEFAULT 0"),
                ("total_music_seconds", "INTEGER NOT NULL DEFAULT 0"),
                ("show_activity_badges", "INTEGER NOT NULL DEFAULT 1"),
                ("unique_games_count", "INTEGER NOT NULL DEFAULT 0"),
                ("unique_artists_count", "INTEGER NOT NULL DEFAULT 0"),
            ] {
                let has_col: i64 = self.query_row(
                    &format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = ?1"),
                    params![col],
                    |row| row.get(0),
                )?;
                if has_col == 0
                    && self
                        .execute(&format!("ALTER TABLE {table} ADD COLUMN {col} {decl}"), [])
                        .is_err()
                {
                    return Ok(());
                }
            }
        }
        ENSURED.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// `user_profiles` predates the bot platform, so `is_bot` is added lazily
    /// instead of through a new migration file (migrations are append-only and
    /// shared with other release branches). Idempotent: the column check runs
    /// once per process and the ALTER is guarded by it. Returns Ok even when the
    /// ALTER is refused — callers fall back to the bot-unaware query.
    fn ensure_profile_bot_column(&self) -> VeilResult<()> {
        static ENSURED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        use std::sync::atomic::Ordering;
        if ENSURED.load(Ordering::Relaxed) {
            return Ok(());
        }
        let has_column: i64 = self.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('user_profiles') WHERE name = 'is_bot'",
            [],
            |row| row.get(0),
        )?;
        if has_column == 0
            && self
                .execute(
                    "ALTER TABLE user_profiles ADD COLUMN is_bot INTEGER NOT NULL DEFAULT 0",
                    [],
                )
                .is_err()
        {
            // Not fatal and not cached: a later call may succeed (or the
            // fallback query keeps working without the column).
            return Ok(());
        }
        ENSURED.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Caches a bot's public profile, marks it as a bot and uses its
    /// `bot_description` (fallback: `bio`) as the profile description. Bots have
    /// no device keys, so the key columns deliberately stay empty.
    pub fn upsert_bot_profile(
        &self,
        id: &Uuid,
        username: &str,
        display_name: &str,
        avatar_hash: Option<&str>,
        description: Option<&str>,
    ) -> VeilResult<()> {
        let description = description.filter(|d| !d.is_empty());
        self.upsert_profile(
            id,
            username,
            display_name,
            avatar_hash,
            None,
            None,
            None,
            description,
            None,
        )?;
        self.set_profile_bot(id, true)
    }

    /// Flags (or clears) the cached `users.is_bot` state of a profile.
    pub fn set_profile_bot(&self, user_id: &Uuid, is_bot: bool) -> VeilResult<()> {
        self.ensure_profile_bot_column()?;
        self.execute(
            "UPDATE user_profiles SET is_bot = ?1, updated_at = unixepoch() WHERE id = ?2",
            params![is_bot as i32, user_id.to_string()],
        )?;
        Ok(())
    }

    /// Bot members already persisted for a space. Used to retire installs that
    /// were removed on the control plane.
    pub fn list_space_bot_member_ids(&self, space_id: &Uuid) -> VeilResult<Vec<Uuid>> {
        self.ensure_profile_bot_column()?;
        let rows: Vec<String> = self.query_map(
            r#"SELECT m.user_id FROM space_members m
               JOIN user_profiles p ON p.id = m.user_id
               WHERE m.space_id = ?1 AND COALESCE(p.is_bot, 0) = 1"#,
            params![space_id.to_string()],
            |row| row.get(0),
        )?;
        Ok(rows
            .iter()
            .filter_map(|s| Uuid::parse_str(s).ok())
            .collect())
    }

    pub fn update_space_member_roles(
        &self,
        space_id: &Uuid,
        user_id: &Uuid,
        role_ids: &[Uuid],
    ) -> VeilResult<()> {
        let _ = self.add_space_member(space_id, user_id);
        let ids: Vec<String> = role_ids.iter().map(|id| id.to_string()).collect();
        let json = serde_json::to_string(&ids).map_err(|_| VeilError::SerializationError)?;
        self.execute(
            "UPDATE space_members SET role_ids = ?1 WHERE space_id = ?2 AND user_id = ?3",
            params![json, space_id.to_string(), user_id.to_string()],
        )?;
        Ok(())
    }

    #[allow(dead_code)] // permission checks land next
    pub fn is_space_member(&self, space_id: &Uuid, user_id: &Uuid) -> VeilResult<bool> {
        let exists: i64 = self.query_row(
            "SELECT EXISTS(SELECT 1 FROM space_members WHERE space_id = ?1 AND user_id = ?2)",
            params![space_id.to_string(), user_id.to_string()],
            |row| row.get(0),
        )?;
        Ok(exists > 0)
    }

    // ── Moderation (kick / ban / timeout) ────────────────────────────────────

    pub fn set_member_timeout(&self, space_id: &Uuid, user_id: &Uuid, until: Option<i64>) -> VeilResult<()> {
        self.execute(
            "UPDATE space_members SET timeout_until = ?1 WHERE space_id = ?2 AND user_id = ?3",
            params![until, space_id.to_string(), user_id.to_string()],
        )?;
        Ok(())
    }

    pub fn get_member_timeout(&self, space_id: &Uuid, user_id: &Uuid) -> VeilResult<Option<i64>> {
        let row = self.query_row(
            "SELECT timeout_until FROM space_members WHERE space_id = ?1 AND user_id = ?2",
            params![space_id.to_string(), user_id.to_string()],
            |row| row.get::<_, Option<i64>>(0),
        );
        Ok(row.unwrap_or(None))
    }

    pub fn ban_member(&self, space_id: &Uuid, user_id: &Uuid, banned_by: &Uuid, reason: Option<&str>) -> VeilResult<()> {
        self.execute(
            "INSERT OR REPLACE INTO banned_members (space_id, user_id, banned_by, reason, created_at)
             VALUES (?1, ?2, ?3, ?4, unixepoch())",
            params![space_id.to_string(), user_id.to_string(), banned_by.to_string(), reason],
        )?;
        Ok(())
    }

    pub fn unban_member(&self, space_id: &Uuid, user_id: &Uuid) -> VeilResult<()> {
        self.execute(
            "DELETE FROM banned_members WHERE space_id = ?1 AND user_id = ?2",
            params![space_id.to_string(), user_id.to_string()],
        )?;
        Ok(())
    }

    pub fn is_banned(&self, space_id: &Uuid, user_id: &Uuid) -> VeilResult<bool> {
        let exists: i64 = self.query_row(
            "SELECT EXISTS(SELECT 1 FROM banned_members WHERE space_id = ?1 AND user_id = ?2)",
            params![space_id.to_string(), user_id.to_string()],
            |row| row.get(0),
        )?;
        Ok(exists > 0)
    }

    pub fn list_bans(&self, space_id: &Uuid) -> VeilResult<Vec<BanRow>> {
        self.query_map(
            r#"SELECT b.user_id, p.username, p.display_name, b.banned_by, b.reason, b.created_at
               FROM banned_members b
               LEFT JOIN user_profiles p ON p.id = b.user_id
               WHERE b.space_id = ?1 ORDER BY b.created_at DESC"#,
            params![space_id.to_string()],
            |row| {
                let banned_by: String = row.get(3)?;
                let created_raw: i64 = row.get(5)?;
                Ok(BanRow {
                    user_id: Uuid::parse_str(&row.get::<_, String>(0)?)
                        .unwrap_or_else(|_| Uuid::nil()),
                    username: row.get(1)?,
                    display_name: row.get(2)?,
                    banned_by: Uuid::parse_str(&banned_by).unwrap_or_else(|_| Uuid::nil()),
                    reason: row.get(4)?,
                    created_at: DateTime::from_timestamp(created_raw, 0).unwrap_or_else(Utc::now),
                })
            },
        )
    }

    // ── Roles ───────────────────────────────────────────────────────────────

    pub fn insert_role(
        &self,
        id: &Uuid,
        space_id: &Uuid,
        name: &str,
        color: Option<&str>,
        permissions: &Permissions,
        position: i32,
    ) -> VeilResult<()> {
        let perms_json = serde_json::to_string(permissions).map_err(|_| VeilError::SerializationError)?;
        self.execute(
            r#"INSERT INTO roles (id, space_id, name, color, permissions, position, is_default)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)"#,
            params![id.to_string(), space_id.to_string(), name, color, perms_json, position],
        )?;
        Ok(())
    }

    pub fn upsert_role(
        &self,
        id: &Uuid,
        space_id: &Uuid,
        name: &str,
        color: Option<&str>,
        permissions: &Permissions,
        position: i32,
    ) -> VeilResult<()> {
        let perms_json = serde_json::to_string(permissions).map_err(|_| VeilError::SerializationError)?;
        self.execute(
            r#"INSERT INTO roles (id, space_id, name, color, permissions, position, is_default)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)
               ON CONFLICT(id) DO UPDATE SET
                 name = excluded.name,
                 color = excluded.color,
                 permissions = excluded.permissions,
                 position = excluded.position"#,
            params![id.to_string(), space_id.to_string(), name, color, perms_json, position],
        )?;
        Ok(())
    }

    pub fn update_role(
        &self,
        id: &Uuid,
        name: Option<&str>,
        color: Option<Option<&str>>,
        permissions: Option<&Permissions>,
        position: Option<i32>,
    ) -> VeilResult<()> {
        if let Some(n) = name {
            self.execute(
                "UPDATE roles SET name = ?1 WHERE id = ?2",
                params![n, id.to_string()],
            )?;
        }
        if let Some(c) = color {
            self.execute(
                "UPDATE roles SET color = ?1 WHERE id = ?2",
                params![c, id.to_string()],
            )?;
        }
        if let Some(p) = permissions {
            let perms_json = serde_json::to_string(p).map_err(|_| VeilError::SerializationError)?;
            self.execute(
                "UPDATE roles SET permissions = ?1 WHERE id = ?2",
                params![perms_json, id.to_string()],
            )?;
        }
        if let Some(pos) = position {
            self.execute(
                "UPDATE roles SET position = ?1 WHERE id = ?2",
                params![pos, id.to_string()],
            )?;
        }
        Ok(())
    }

    pub fn reorder_roles(&self, space_id: &Uuid, ordered_role_ids: &[Uuid]) -> VeilResult<()> {
        let total = ordered_role_ids.len() as i32;
        for (idx, role_id) in ordered_role_ids.iter().enumerate() {
            let pos = total - (idx as i32);
            self.execute(
                "UPDATE roles SET position = ?1 WHERE id = ?2 AND space_id = ?3",
                params![pos, role_id.to_string(), space_id.to_string()],
            )?;
        }
        Ok(())
    }

    pub fn reorder_channels(&self, space_id: &Uuid, ordered_channel_ids: &[Uuid]) -> VeilResult<()> {
        // Positions are ascending in the sidebar, so index order maps 1:1.
        for (idx, channel_id) in ordered_channel_ids.iter().enumerate() {
            self.execute(
                "UPDATE channels SET position = ?1 WHERE id = ?2 AND space_id = ?3",
                params![idx as i32, channel_id.to_string(), space_id.to_string()],
            )?;
        }
        Ok(())
    }

    pub fn next_role_position(&self, space_id: &Uuid) -> VeilResult<i32> {
        let pos: Option<i32> = self.query_row(
            "SELECT MAX(position) FROM roles WHERE space_id = ?1",
            params![space_id.to_string()],
            |row| row.get(0),
        )?;
        Ok(pos.unwrap_or(0) + 1)
    }

    pub fn get_role(&self, id: &Uuid) -> VeilResult<Option<RoleRow>> {
        let _ = self.normalize_legacy_role_permissions();
        let rows = self.query_map(
            "SELECT id, space_id, name, color, permissions, position, is_default FROM roles WHERE id = ?1",
            params![id.to_string()],
            row_to_role_row,
        )?;
        Ok(rows.into_iter().next())
    }

    pub fn list_roles(&self, space_id: &Uuid) -> VeilResult<Vec<RoleRow>> {
        let _ = self.normalize_legacy_role_permissions();
        self.query_map(
            "SELECT id, space_id, name, color, permissions, position, is_default FROM roles WHERE space_id = ?1 ORDER BY position DESC, name ASC",
            params![space_id.to_string()],
            row_to_role_row,
        )
    }

    /// Rewrite roles whose `permissions` column is still the legacy JSON array
    /// (`["administrator", …]`) into the canonical `Permissions` object. Read
    /// paths parse both shapes anyway; this persists the migration so every
    /// future reader (and export) sees one format.
    fn normalize_legacy_role_permissions(&self) -> VeilResult<()> {
        if self.is_roles_normalized() {
            return Ok(());
        }
        let rows = self.query_map(
            "SELECT id, permissions FROM roles",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?;
        for (id, raw) in rows {
            let legacy = match serde_json::from_str::<serde_json::Value>(&raw) {
                Ok(serde_json::Value::Array(_)) => true,
                Ok(serde_json::Value::Object(_)) => false,
                // Corrupt row: normalize to a valid canonical object.
                _ => true,
            };
            if !legacy {
                continue;
            }
            let permissions = permissions_from_json_str(&raw);
            let canonical = serde_json::to_string(&permissions)
                .map_err(|_| VeilError::SerializationError)?;
            let _ = self.execute(
                "UPDATE roles SET permissions = ?1 WHERE id = ?2",
                params![canonical, id],
            );
        }
        self.mark_roles_normalized();
        Ok(())
    }

    pub fn delete_role(&self, id: &Uuid) -> VeilResult<()> {
        self.execute("DELETE FROM roles WHERE id = ?1", params![id.to_string()])?;
        Ok(())
    }

    pub fn update_channel_overrides(
        &self,
        channel_id: &Uuid,
        overrides: &[crate::models::channel::PermissionOverride],
    ) -> VeilResult<()> {
        let json = serde_json::to_string(overrides).map_err(|_| VeilError::SerializationError)?;
        self.execute(
            "UPDATE channels SET permission_overrides = ?1, updated_at = unixepoch() WHERE id = ?2",
            params![json, channel_id.to_string()],
        )?;
        Ok(())
    }

    // ── Invites ─────────────────────────────────────────────────────────────

    pub fn insert_invite(
        &self,
        id: &Uuid,
        code: &str,
        space_id: &Uuid,
        creator_id: &Uuid,
        max_uses: Option<u32>,
        expires_at: Option<DateTime<Utc>>,
    ) -> VeilResult<()> {
        let now_ts = Utc::now().timestamp();
        self.execute(
            r#"INSERT INTO invites (id, code, space_id, creator_id, max_uses, used_count, expires_at, created_at)
               VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?7)"#,
            params![
                id.to_string(),
                code,
                space_id.to_string(),
                creator_id.to_string(),
                max_uses.filter(|&m| m > 0).map(|m| m as i64),
                expires_at.map(|dt| dt.timestamp()),
                now_ts,
            ],
        )?;
        Ok(())
    }

    pub fn upsert_invite(
        &self,
        id: &Uuid,
        code: &str,
        space_id: &Uuid,
        creator_id: &Uuid,
        max_uses: Option<u32>,
        used_count: u32,
        expires_at: Option<DateTime<Utc>>,
        created_at: DateTime<Utc>,
    ) -> VeilResult<()> {
        self.execute(
            r#"INSERT OR REPLACE INTO invites
               (id, code, space_id, creator_id, max_uses, used_count, expires_at, created_at)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"#,
            params![
                id.to_string(),
                code,
                space_id.to_string(),
                creator_id.to_string(),
                max_uses.filter(|&m| m > 0).map(|m| m as i64),
                used_count as i64,
                expires_at.map(|dt| dt.timestamp()),
                created_at.timestamp(),
            ],
        )?;
        Ok(())
    }

    pub fn get_invite_by_code(&self, code: &str) -> VeilResult<Option<InviteRow>> {
        let rows = self.query_map(
            r#"SELECT i.id, i.code, i.space_id, i.creator_id,
                      COALESCE(p.display_name, p.username, li.display_name, li.username) AS creator_name,
                      i.max_uses, i.used_count, i.expires_at, i.created_at
               FROM invites i
               LEFT JOIN user_profiles p ON p.id = i.creator_id
               LEFT JOIN local_identity li ON li.id = i.creator_id
               WHERE UPPER(i.code) = UPPER(?1)"#,
            params![code],
            row_to_invite_row,
        )?;
        Ok(rows.into_iter().next())
    }

    pub fn list_invites_for_space(&self, space_id: &Uuid) -> VeilResult<Vec<InviteRow>> {
        self.query_map(
            r#"SELECT i.id, i.code, i.space_id, i.creator_id,
                      COALESCE(p.display_name, p.username, li.display_name, li.username) AS creator_name,
                      i.max_uses, i.used_count, i.expires_at, i.created_at
               FROM invites i
               LEFT JOIN user_profiles p ON p.id = i.creator_id
               LEFT JOIN local_identity li ON li.id = i.creator_id
               WHERE i.space_id = ?1
               ORDER BY i.created_at DESC"#,
            params![space_id.to_string()],
            row_to_invite_row,
        )
    }

    pub fn delete_invite_by_code(&self, space_id: &Uuid, code: &str) -> VeilResult<usize> {
        let affected = self.execute(
            "DELETE FROM invites WHERE space_id = ?1 AND UPPER(code) = UPPER(?2)",
            params![space_id.to_string(), code],
        )?;
        Ok(affected)
    }

    pub fn reconcile_space_invites(&self, space_id: &Uuid, keep_codes: &[String]) -> VeilResult<()> {
        let local = self.list_invites_for_space(space_id)?;
        let keep_set: std::collections::HashSet<String> = keep_codes
            .iter()
            .map(|c| c.to_uppercase())
            .collect();
        for inv in local {
            if !keep_set.contains(&inv.code.to_uppercase()) {
                let _ = self.delete_invite_by_code(space_id, &inv.code);
            }
        }
        Ok(())
    }

    pub fn increment_invite_uses(&self, code: &str) -> VeilResult<()> {
        self.execute(
            "UPDATE invites SET used_count = used_count + 1 WHERE UPPER(code) = UPPER(?1)",
            params![code],
        )?;
        Ok(())
    }

    // ── Friends ─────────────────────────────────────────────────────────────

    pub fn upsert_friend(&self, user_id: &Uuid, friend_id: &Uuid, status: &str) -> VeilResult<()> {
        self.execute(
            r#"INSERT INTO friends (user_id, friend_id, status) VALUES (?1, ?2, ?3)
               ON CONFLICT(user_id, friend_id) DO UPDATE SET status = ?3"#,
            params![user_id.to_string(), friend_id.to_string(), status],
        )?;
        Ok(())
    }

    pub fn list_friends(&self, user_id: &Uuid) -> VeilResult<Vec<FriendRow>> {
        let _ = self.ensure_profile_activity_badge_columns();
        match self.query_map(
            r#"SELECT f.friend_id, COALESCE(p.username, 'kullanici'), COALESCE(p.display_name, 'Kullanıcı'), p.avatar_hash, f.status, COALESCE(p.online_status, 'offline'), p.profile_gradient,
                      CASE WHEN COALESCE(p.is_bot, 0) = 1 THEN 0 ELSE COALESCE(p.total_game_seconds, 0) END AS total_game_seconds,
                      CASE WHEN COALESCE(p.is_bot, 0) = 1 THEN 0 ELSE COALESCE(p.total_music_seconds, 0) END AS total_music_seconds,
                      CASE WHEN COALESCE(p.is_bot, 0) = 1 THEN 0 ELSE COALESCE(p.show_activity_badges, 1) END AS show_activity_badges,
                      CASE WHEN COALESCE(p.is_bot, 0) = 1 THEN 0 ELSE COALESCE(p.unique_games_count, 0) END AS unique_games_count,
                      CASE WHEN COALESCE(p.is_bot, 0) = 1 THEN 0 ELSE COALESCE(p.unique_artists_count, 0) END AS unique_artists_count
               FROM friends f
               LEFT JOIN user_profiles p ON p.id = f.friend_id
               WHERE f.user_id = ?1 ORDER BY p.display_name ASC"#,
            params![user_id.to_string()],
            row_to_friend_row,
        ) {
            Ok(rows) => Ok(rows),
            Err(_) => self.query_map(
                r#"SELECT f.friend_id, COALESCE(p.username, 'kullanici'), COALESCE(p.display_name, 'Kullanıcı'), p.avatar_hash, f.status, COALESCE(p.online_status, 'offline'), p.profile_gradient
                   FROM friends f
                   LEFT JOIN user_profiles p ON p.id = f.friend_id
                   WHERE f.user_id = ?1 ORDER BY p.display_name ASC"#,
                params![user_id.to_string()],
                row_to_friend_row,
            ),
        }
    }

    #[allow(dead_code)] // unfriend flow lands next
    pub fn remove_friend(&self, user_id: &Uuid, friend_id: &Uuid) -> VeilResult<()> {
        self.execute(
            "DELETE FROM friends WHERE user_id = ?1 AND friend_id = ?2",
            params![user_id.to_string(), friend_id.to_string()],
        )?;
        Ok(())
    }

    #[allow(dead_code)] // DM gating lands next
    pub fn get_friend_status(&self, user_id: &Uuid, friend_id: &Uuid) -> VeilResult<Option<String>> {
        let rows = self.query_map(
            "SELECT status FROM friends WHERE user_id = ?1 AND friend_id = ?2",
            params![user_id.to_string(), friend_id.to_string()],
            |row| row.get::<_, String>(0),
        )?;
        Ok(rows.into_iter().next())
    }

    // ── Channel members (DM / group-DM membership) ──────────────────────────

    pub fn add_channel_member(&self, channel_id: &Uuid, user_id: &Uuid) -> VeilResult<()> {
        self.execute(
            "INSERT OR IGNORE INTO channel_members (channel_id, user_id) VALUES (?1, ?2)",
            params![channel_id.to_string(), user_id.to_string()],
        )?;
        Ok(())
    }

    pub fn list_channel_members(&self, channel_id: &Uuid) -> VeilResult<Vec<Uuid>> {
        self.query_map(
            "SELECT user_id FROM channel_members WHERE channel_id = ?1",
            params![channel_id.to_string()],
            |row| {
                let s: String = row.get(0)?;
                Ok(Uuid::parse_str(&s).unwrap_or_else(|_| Uuid::nil()))
            },
        )
    }

    /// Canonical local lookup for the single 1:1 DM between `me` and `peer`.
    ///
    /// Trust order (first hit wins, each hit also repairs incomplete membership):
    /// 1. the deterministic `dm_pairs` key (written on every create/adopt),
    /// 2. a DM channel whose member rows contain both users (cheapest set match;
    ///    stale extra rows in a `dm` channel never cause a duplicate),
    /// 3. a DM channel already bound to `peer` by its ratchet session row.
    ///
    /// This is the ONLY lookup DM callers should use: it makes repeated "open
    /// DM" idempotent even when member rows were lost.
    pub fn find_direct_dm(&self, me: &Uuid, peer: &Uuid) -> VeilResult<Option<ChannelRow>> {
        let key = dm_pair_key(me, peer);
        let row = self
            .query_map(
                &format!(
                    "SELECT {CHANNEL_ROW_COLS} FROM dm_pairs p JOIN channels c ON c.id = p.channel_id
                     WHERE p.pair_key = ?1 AND {DM_CHANNEL_FILTER} LIMIT 1"
                ),
                params![key],
                row_to_channel_row,
            )?
            .into_iter()
            .next()
            .or_else(|| {
                // Both users in the member rows; a `dm` channel cannot be a real
                // group, so extra/stale rows are tolerated (fewest rows wins).
                self.query_map(
                    &format!(
                        "SELECT {CHANNEL_ROW_COLS} FROM channels c
                         WHERE {DM_CHANNEL_FILTER}
                           AND c.id IN (SELECT channel_id FROM channel_members WHERE user_id = ?1)
                           AND c.id IN (SELECT channel_id FROM channel_members WHERE user_id = ?2)
                         ORDER BY (SELECT COUNT(*) FROM channel_members n WHERE n.channel_id = c.id), c.created_at ASC
                         LIMIT 1"
                    ),
                    params![me.to_string(), peer.to_string()],
                    row_to_channel_row,
                )
                .ok()?
                .into_iter()
                .next()
            })
            .or_else(|| {
                // Member rows fully lost: the ratchet session still names the peer.
                self.query_map(
                    &format!(
                        "SELECT {CHANNEL_ROW_COLS} FROM dm_sessions s JOIN channels c ON c.id = s.id
                         WHERE s.peer_id = ?1 AND {DM_CHANNEL_FILTER} LIMIT 1"
                    ),
                    params![peer.to_string()],
                    row_to_channel_row,
                )
                .ok()?
                .into_iter()
                .next()
            });

        if let Some(found) = &row {
            let _ = self.bind_dm_pair(&found.id, me, peer);
        }
        Ok(row)
    }

    /// Record `(me, peer) -> channel_id` and guarantee both member rows exist.
    /// Self-healing: safe to call on every lookup.
    pub fn bind_dm_pair(&self, channel_id: &Uuid, me: &Uuid, peer: &Uuid) -> VeilResult<()> {
        let key = dm_pair_key(me, peer);
        self.execute(
            "INSERT INTO dm_pairs (pair_key, channel_id) VALUES (?1, ?2)
             ON CONFLICT (pair_key) DO NOTHING",
            params![key, channel_id.to_string()],
        )?;
        self.add_channel_member(channel_id, me)?;
        self.add_channel_member(channel_id, peer)?;
        Ok(())
    }

    /// Create the canonical 1:1 DM for `(me, peer)` and its pair key in ONE
    /// transaction. If the pair already has a channel (concurrent open), that
    /// channel is returned instead — a second row can never be created.
    pub fn create_direct_dm(
        &self,
        me: &Uuid,
        peer: &Uuid,
        name: &str,
        _db_key: Option<&[u8; 32]>,
    ) -> VeilResult<ChannelRow> {
        let key = dm_pair_key(me, peer);
        let new_id = Uuid::new_v4();
        let position = self.next_channel_position(None)?;
        self.transaction(|tx| {
            if let Some(existing) = tx
                .query_row(
                    &format!(
                        "SELECT {CHANNEL_ROW_COLS} FROM dm_pairs p JOIN channels c ON c.id = p.channel_id
                         WHERE p.pair_key = ?1 AND {DM_CHANNEL_FILTER} LIMIT 1"
                    ),
                    params![key],
                    row_to_channel_row,
                )
                .optional()?
            {
                return Ok(existing);
            }
            tx.execute(
                r#"INSERT INTO channels
                   (id, space_id, name, channel_type, position, is_nsfw, is_e2ee,
                    slow_mode_seconds, permission_overrides, last_message_id,
                    unread_count, mentioned, created_at, updated_at)
                   VALUES (?1, NULL, ?2, 'dm', ?3, 0, 1, 0, '[]', NULL, 0, 0, unixepoch(), unixepoch())"#,
                params![new_id.to_string(), name, position],
            )?;
            for uid in [me, peer] {
                tx.execute(
                    "INSERT OR IGNORE INTO channel_members (channel_id, user_id) VALUES (?1, ?2)",
                    params![new_id.to_string(), uid.to_string()],
                )?;
            }
            tx.execute(
                "INSERT OR IGNORE INTO dm_pairs (pair_key, channel_id) VALUES (?1, ?2)",
                params![key, new_id.to_string()],
            )?;
            Ok(ChannelRow {
                id: new_id,
                space_id: None,
                name: name.to_string(),
                channel_type: "dm".to_string(),
                position,
                is_nsfw: false,
                is_e2ee: true,
                unread_count: 0,
                mentioned: false,
                last_message_id: None,
                topic_ciphertext: None,
                slow_mode_seconds: 0,
                permission_overrides: Vec::new(),
                mention_count: 0,
                last_read_message_id: None,
                last_read_at: 0,
            })
        })
    }

    /// Adopt a DM channel that already exists on the control plane: mirror the
    /// row locally under its REAL id (never a fresh UUID) and bind the pair.
    pub fn adopt_remote_direct_dm(
        &self,
        channel_id: &Uuid,
        me: &Uuid,
        peer: &Uuid,
        name: &str,
    ) -> VeilResult<ChannelRow> {
        let key = dm_pair_key(me, peer);
        let position = self.next_channel_position(None)?;
        let row = ChannelRow {
            id: *channel_id,
            space_id: None,
            name: name.to_string(),
            channel_type: "dm".to_string(),
            position,
            is_nsfw: false,
            is_e2ee: true,
            unread_count: 0,
            mentioned: false,
            last_message_id: None,
            topic_ciphertext: None,
            slow_mode_seconds: 0,
            permission_overrides: Vec::new(),
            mention_count: 0,
            last_read_message_id: None,
            last_read_at: 0,
        };
        self.transaction(|tx| {
            tx.execute(
                r#"INSERT INTO channels
                   (id, space_id, name, channel_type, position, is_nsfw, is_e2ee,
                    slow_mode_seconds, permission_overrides, last_message_id,
                    unread_count, mentioned, created_at, updated_at)
                   VALUES (?1, NULL, ?2, 'dm', ?3, 0, 1, 0, '[]', NULL, 0, 0, unixepoch(), unixepoch())
                   ON CONFLICT (id) DO UPDATE SET
                       space_id = NULL,
                       channel_type = 'dm',
                       is_e2ee = 1,
                       name = excluded.name,
                       updated_at = unixepoch()"#,
                params![channel_id.to_string(), name, position],
            )?;
            for uid in [me, peer] {
                tx.execute(
                    "INSERT OR IGNORE INTO channel_members (channel_id, user_id) VALUES (?1, ?2)",
                    params![channel_id.to_string(), uid.to_string()],
                )?;
            }
            // A different local channel may already own this pair: re-point it so
            // exactly one local channel answers for the pair from now on. Any
            // other pair row naming this channel is stale and is dropped first
            // (channel_id is UNIQUE, so it would collide otherwise).
            tx.execute(
                "DELETE FROM dm_pairs WHERE channel_id = ?1 AND pair_key <> ?2",
                params![channel_id.to_string(), &key],
            )?;
            tx.execute(
                "INSERT INTO dm_pairs (pair_key, channel_id) VALUES (?1, ?2)
                 ON CONFLICT (pair_key) DO UPDATE SET channel_id = excluded.channel_id",
                params![&key, channel_id.to_string()],
            )?;
            Ok(row)
        })
    }

    pub fn channel_type_of(&self, channel_id: &Uuid) -> VeilResult<Option<String>> {
        let rows = self.query_map(
            "SELECT channel_type FROM channels WHERE id = ?1",
            params![channel_id.to_string()],
            |row| row.get::<_, String>(0),
        )?;
        Ok(rows.into_iter().next())
    }

    // ── User profiles (local cache of remote users) ─────────────────────────

    pub fn get_profile_by_username(&self, username: &str) -> VeilResult<Option<ProfileRow>> {
        let clean = username.trim().trim_start_matches('@');
        let rows = self.query_map(
            r#"SELECT id, username, display_name, avatar_hash FROM user_profiles
               WHERE lower(username) = lower(?1)
                  OR lower(display_name) = lower(?1)
                  OR id = ?1
               ORDER BY (lower(username) = lower(?1)) DESC, (id = ?1) DESC
               LIMIT 1"#,
            params![clean],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            },
        )?;
        let Some(row) = rows.into_iter().next() else {
            return Ok(None);
        };
        Ok(Some((
            Uuid::parse_str(&row.0).unwrap_or_else(|_| Uuid::nil()),
            row.1,
            row.2,
            row.3,
        )))
    }

    /// X25519 public key of a cached remote profile (DM ratchet key agreement).
    pub fn get_profile_dh_public(&self, user_id: &Uuid) -> VeilResult<Option<String>> {
        let rows = self.query_map(
            "SELECT dh_public_key FROM user_profiles WHERE id = ?1",
            params![user_id.to_string()],
            |row| row.get::<_, String>(0),
        )?;
        Ok(rows.into_iter().next().filter(|k| !k.is_empty()))
    }

    pub fn upsert_profile(
        &self,
        id: &Uuid,
        username: &str,
        display_name: &str,
        avatar_hash: Option<&str>,
        dh_public_key: Option<&str>,
        signing_public_key: Option<&str>,
        banner_hash: Option<&str>,
        bio_ciphertext: Option<&str>,
        custom_status: Option<&str>,
    ) -> VeilResult<()> {
        self.execute(
            r#"INSERT INTO user_profiles (id, username, display_name, avatar_hash, dh_public_key, signing_public_key, banner_hash, bio_ciphertext, custom_status, updated_at)
               VALUES (?1, ?2, ?3, ?4, COALESCE(?5, ''), COALESCE(?6, ''), ?7, ?8, ?9, unixepoch())
               ON CONFLICT(id) DO UPDATE SET
                 username = CASE WHEN ?2 != '' THEN ?2 ELSE user_profiles.username END,
                 display_name = CASE WHEN ?3 != '' THEN ?3 ELSE user_profiles.display_name END,
                 avatar_hash = COALESCE(?4, user_profiles.avatar_hash),
                 dh_public_key = COALESCE(?5, user_profiles.dh_public_key),
                 signing_public_key = COALESCE(?6, user_profiles.signing_public_key),
                 banner_hash = COALESCE(?7, user_profiles.banner_hash),
                 bio_ciphertext = COALESCE(?8, user_profiles.bio_ciphertext),
                 custom_status = COALESCE(?9, user_profiles.custom_status),
                 updated_at = unixepoch()"#,
            params![
                id.to_string(),
                username,
                display_name,
                avatar_hash,
                dh_public_key,
                signing_public_key,
                banner_hash,
                bio_ciphertext,
                custom_status,
            ],
        )?;
        Ok(())
    }

    pub fn set_user_profile_banner(&self, user_id: &Uuid, banner_hash: Option<&str>) -> VeilResult<()> {
        self.execute(
            "UPDATE user_profiles SET banner_hash = ?1, updated_at = unixepoch() WHERE id = ?2",
            params![banner_hash, user_id.to_string()],
        )?;
        Ok(())
    }

    pub fn set_user_profile_gradient(&self, user_id: &Uuid, profile_gradient: Option<&str>) -> VeilResult<()> {
        self.execute(
            "UPDATE user_profiles SET profile_gradient = ?1, updated_at = unixepoch() WHERE id = ?2",
            params![profile_gradient, user_id.to_string()],
        )?;
        Ok(())
    }

    pub fn set_user_profile_activity_badges(
        &self,
        user_id: &Uuid,
        game_seconds: Option<i64>,
        music_seconds: Option<i64>,
        show_badges: Option<bool>,
    ) -> VeilResult<()> {
        let _ = self.ensure_profile_activity_badge_columns();
        let g = game_seconds.map(|v| v.max(0));
        let m = music_seconds.map(|v| v.max(0));
        let show = show_badges.map(|v| if v { 1i64 } else { 0i64 });
        let _ = self.execute(
            "UPDATE user_profiles
             SET total_game_seconds = CASE WHEN ?1 IS NOT NULL THEN MAX(COALESCE(total_game_seconds, 0), ?1) ELSE total_game_seconds END,
                 total_music_seconds = CASE WHEN ?2 IS NOT NULL THEN MAX(COALESCE(total_music_seconds, 0), ?2) ELSE total_music_seconds END,
                 show_activity_badges = COALESCE(?3, show_activity_badges),
                 updated_at = unixepoch()
             WHERE id = ?4",
            params![g, m, show, user_id.to_string()],
        );
        Ok(())
    }

    pub fn get_profile_activity_badges(&self, user_id: &Uuid) -> (i64, i64, bool) {
        let _ = self.ensure_profile_activity_badge_columns();
        self.query_row(
            "SELECT COALESCE(p.is_bot, 0),
                    MAX(COALESCE(p.total_game_seconds, 0), COALESCE(i.total_game_seconds, 0)),
                    MAX(COALESCE(p.total_music_seconds, 0), COALESCE(i.total_music_seconds, 0)),
                    COALESCE(i.show_activity_badges, p.show_activity_badges, 1)
             FROM user_profiles p
             LEFT JOIN local_identity i ON i.id = p.id
             WHERE p.id = ?1",
            params![user_id.to_string()],
            |r| {
                let is_bot = r.get::<_, i64>(0)? != 0;
                if is_bot {
                    Ok((0, 0, false))
                } else {
                    Ok((r.get::<_, i64>(1)?.max(0), r.get::<_, i64>(2)?.max(0), r.get::<_, i64>(3)? != 0))
                }
            },
        )
        .unwrap_or((0, 0, true))
    }

    pub fn set_user_profile_discovery_counts(
        &self,
        user_id: &Uuid,
        unique_games: Option<i64>,
        unique_artists: Option<i64>,
    ) -> VeilResult<()> {
        let _ = self.ensure_profile_activity_badge_columns();
        let ug = unique_games.map(|v| v.max(0));
        let ua = unique_artists.map(|v| v.max(0));
        let _ = self.execute(
            "UPDATE user_profiles
             SET unique_games_count = CASE WHEN ?1 IS NOT NULL THEN MAX(COALESCE(unique_games_count, 0), ?1) ELSE unique_games_count END,
                 unique_artists_count = CASE WHEN ?2 IS NOT NULL THEN MAX(COALESCE(unique_artists_count, 0), ?2) ELSE unique_artists_count END,
                 updated_at = unixepoch()
             WHERE id = ?3",
            params![ug, ua, user_id.to_string()],
        );
        Ok(())
    }

    pub fn get_profile_discovery_counts(&self, user_id: &Uuid) -> (i64, i64) {
        let _ = self.ensure_profile_activity_badge_columns();
        self.query_row(
            "SELECT COALESCE(p.is_bot, 0),
                    MAX(COALESCE(p.unique_games_count, 0), COALESCE(i.unique_games_count, 0)),
                    MAX(COALESCE(p.unique_artists_count, 0), COALESCE(i.unique_artists_count, 0))
             FROM user_profiles p
             LEFT JOIN local_identity i ON i.id = p.id
             WHERE p.id = ?1",
            params![user_id.to_string()],
            |r| {
                let is_bot = r.get::<_, i64>(0)? != 0;
                if is_bot {
                    Ok((0, 0))
                } else {
                    Ok((r.get::<_, i64>(1)?.max(0), r.get::<_, i64>(2)?.max(0)))
                }
            },
        )
        .unwrap_or((0, 0))
    }

    pub fn update_presence(&self, user_id: &Uuid, status: &str) -> VeilResult<()> {
        self.execute(
            "UPDATE user_profiles SET online_status = ?1, updated_at = unixepoch() WHERE id = ?2",
            params![status, user_id.to_string()],
        )?;
        Ok(())
    }

    /// "Hakkımda" metnini (şifreli, base64) yerel profile yazar.
    pub fn update_profile_bio(&self, user_id: &Uuid, bio_ciphertext: Option<&str>) -> VeilResult<()> {
        self.execute(
            "UPDATE user_profiles SET bio_ciphertext = ?1, updated_at = unixepoch() WHERE id = ?2",
            params![bio_ciphertext, user_id.to_string()],
        )?;
        Ok(())
    }

    /// Profil satırı: görünen ad, kullanıcı adı, avatar, şifreli bio, durum.
    pub fn get_profile_by_id(
        &self,
        user_id: &Uuid,
    ) -> VeilResult<Option<(String, String, Option<String>, Option<String>, String)>> {
        let rows = self.query_map(
            "SELECT username, display_name, avatar_hash, bio_ciphertext, online_status
             FROM user_profiles WHERE id = ?1",
            params![user_id.to_string()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )?;
        Ok(rows.into_iter().next())
    }

    pub fn update_custom_status(&self, user_id: &Uuid, status: Option<&str>) -> VeilResult<()> {
        self.execute(
            "UPDATE user_profiles SET custom_status = ?1, updated_at = unixepoch() WHERE id = ?2",
            params![status, user_id.to_string()],
        )?;
        self.execute(
            "UPDATE local_identity SET custom_status = ?1 WHERE id = ?2",
            params![status, user_id.to_string()],
        )?;
        Ok(())
    }

    pub fn update_local_bio(&self, user_id: &Uuid, bio: Option<&str>) -> VeilResult<()> {
        self.execute(
            "UPDATE local_identity SET bio = ?1 WHERE id = ?2",
            params![bio, user_id.to_string()],
        )?;
        Ok(())
    }

    /// Tam profil satırı: banner_hash, custom_status ve profile_gradient dahil.
    pub fn get_profile_full_by_id(
        &self,
        user_id: &Uuid,
    ) -> VeilResult<Option<(String, String, Option<String>, Option<String>, Option<String>, String, Option<String>, Option<String>)>> {
        let rows = self.query_map(
            "SELECT p.username, p.display_name, p.avatar_hash, COALESCE(p.banner_hash, i.banner_hash) AS banner_hash, COALESCE(p.bio_ciphertext, i.bio) AS bio, p.online_status, COALESCE(p.custom_status, i.custom_status) AS custom_status, COALESCE(p.profile_gradient, i.profile_gradient) AS profile_gradient
             FROM user_profiles p
             LEFT JOIN local_identity i ON i.id = p.id
             WHERE p.id = ?1",
            params![user_id.to_string()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7).ok().flatten(),
                ))
            },
        )?;
        Ok(rows.into_iter().next())
    }

    /// Kayıt/hesap açma tarihi (unix saniye). Satır yoksa None.
    pub fn get_profile_created_at(&self, user_id: &Uuid) -> VeilResult<Option<i64>> {
        let rows = self.query_map(
            "SELECT created_at FROM user_profiles WHERE id = ?1",
            params![user_id.to_string()],
            |row| row.get::<_, i64>(0),
        )?;
        Ok(rows.into_iter().next())
    }
}

// ── Row mapping helpers ─────────────────────────────────────────────────────

/// Write a remote channel row inside an existing transaction. Local-only
/// columns keep their current values on conflict; remote fields only change
/// when present.
fn write_remote_channel(
    tx: &rusqlite::Transaction<'_>,
    space_id: &Uuid,
    channel: &RemoteChannel,
) -> VeilResult<usize> {
    let changed = tx.execute(
        r#"INSERT INTO channels
             (id, space_id, name, channel_type, position, is_nsfw, is_e2ee, slow_mode_seconds, permission_overrides)
           VALUES (?1, ?2, COALESCE(?3, 'kanal'), COALESCE(?4, 'text'),
                   COALESCE(?5, 0), COALESCE(?6, 0), COALESCE(?7, 0),
                   COALESCE(?8, 0), COALESCE(?9, '[]'))
           ON CONFLICT (id) DO UPDATE SET
             space_id = excluded.space_id,
             name = COALESCE(?3, channels.name),
             channel_type = COALESCE(?4, channels.channel_type),
             position = COALESCE(?5, channels.position),
             is_nsfw = COALESCE(?6, channels.is_nsfw),
             is_e2ee = COALESCE(?7, channels.is_e2ee),
             slow_mode_seconds = COALESCE(?8, channels.slow_mode_seconds),
             permission_overrides = COALESCE(?9, channels.permission_overrides),
             updated_at = unixepoch()"#,
        params![
            channel.id.to_string(),
            space_id.to_string(),
            channel.name.as_deref(),
            channel.channel_type.as_deref(),
            channel.position,
            channel.is_nsfw.map(|b| b as i32),
            channel.is_e2ee.map(|b| b as i32),
            channel.slow_mode_seconds.map(|s| s.max(0) as i64),
            channel.permission_overrides.as_deref(),
        ],
    )?;
    Ok(changed)
}

fn row_to_channel_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ChannelRow> {
    Ok(ChannelRow {
        id: Uuid::parse_str(&row.get::<_, String>(0)?).unwrap_or_else(|_| Uuid::nil()),
        space_id: row
            .get::<_, Option<String>>(1)?
            .as_deref()
            .and_then(|s| Uuid::parse_str(s).ok()),
        name: row.get(2)?,
        channel_type: row.get(3)?,
        position: row.get(4)?,
        is_nsfw: row.get::<_, Option<i32>>(5)?.unwrap_or(0) != 0,
        is_e2ee: row.get::<_, Option<i32>>(6)?.unwrap_or(1) != 0,
        unread_count: row.get::<_, i64>(7)?.max(0) as u32,
        mentioned: row.get::<_, i32>(8)? != 0,
        last_message_id: row
            .get::<_, Option<String>>(9)?
            .as_deref()
            .and_then(|s| Uuid::parse_str(s).ok()),
        topic_ciphertext: row.get::<_, Option<String>>(10).ok().flatten(),
        slow_mode_seconds: row.get::<_, Option<i64>>(11).ok().flatten().unwrap_or(0).max(0) as u32,
        permission_overrides: row
            .get::<_, Option<String>>(12)
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default(),
        mention_count: row.get::<_, Option<i64>>(13).ok().flatten().unwrap_or(0).max(0) as u32,
        last_read_message_id: row
            .get::<_, Option<String>>(14)
            .ok()
            .flatten()
            .as_deref()
            .and_then(|s| Uuid::parse_str(s).ok()),
        last_read_at: row.get::<_, Option<i64>>(15).ok().flatten().unwrap_or(0).max(0),
    })
}

fn row_to_space_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SpaceRow> {
    let my_roles_json: String = row.get(6)?;
    Ok(SpaceRow {
        id: Uuid::parse_str(&row.get::<_, String>(0)?).unwrap_or_else(|_| Uuid::nil()),
        name: row.get(1)?,
        icon_hash: row.get(2)?,
        owner_id: Uuid::parse_str(&row.get::<_, String>(3)?).unwrap_or_else(|_| Uuid::nil()),
        member_count: row.get::<_, i64>(4)?.max(0) as u32,
        is_owner: row.get::<_, i32>(5)? != 0,
        my_roles: parse_uuids(&my_roles_json),
        banner_hash: row.get(7)?,
        description: row.get(8)?,
        custom_link: row.get(9)?,
        is_public: row.get::<_, Option<i32>>(10)?.unwrap_or(1) != 0,
    })
}

fn row_to_role_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RoleRow> {
    let perms_json: String = row.get(4)?;
    Ok(RoleRow {
        id: Uuid::parse_str(&row.get::<_, String>(0)?).unwrap_or_else(|_| Uuid::nil()),
        space_id: Uuid::parse_str(&row.get::<_, String>(1)?).unwrap_or_else(|_| Uuid::nil()),
        name: row.get(2)?,
        color: row.get(3)?,
        permissions: permissions_from_json_str(&perms_json),
        position: row.get::<_, Option<i32>>(5)?.unwrap_or(0),
        is_default: row.get::<_, Option<i32>>(6)?.unwrap_or(0) != 0,
    })
}

fn row_to_invite_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<InviteRow> {
    let creator_id_str: Option<String> = row.get(3)?;
    let created_raw: Option<i64> = row.get(8)?;
    Ok(InviteRow {
        id: Uuid::parse_str(&row.get::<_, String>(0)?).unwrap_or_else(|_| Uuid::nil()),
        code: row.get(1)?,
        space_id: Uuid::parse_str(&row.get::<_, String>(2)?).unwrap_or_else(|_| Uuid::nil()),
        creator_id: creator_id_str
            .as_deref()
            .and_then(|s| Uuid::parse_str(s).ok())
            .unwrap_or_else(Uuid::nil),
        creator_name: row.get(4)?,
        max_uses: row.get::<_, Option<i64>>(5)?.filter(|&m| m > 0).map(|m| m as u32),
        used_count: row.get::<_, Option<i64>>(6)?.unwrap_or(0).max(0) as u32,
        expires_at: row
            .get::<_, Option<i64>>(7)?
            .and_then(|t| DateTime::from_timestamp(t, 0)),
        created_at: created_raw
            .and_then(|t| DateTime::from_timestamp(t, 0))
            .unwrap_or_else(Utc::now),
    })
}

fn row_to_member_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemberRow> {
    let role_ids_json: Option<String> = row.get(4)?;
    let role_ids_str = role_ids_json.unwrap_or_else(|| "[]".to_string());
    let user_id_str: String = row.get(0)?;
    let username: Option<String> = row.get(1)?;
    let display_name: Option<String> = row.get(2)?;
    let avatar_hash: Option<String> = row.get(3)?;
    let online_status: Option<String> = row.get(5)?;
    let is_bot = row.get::<_, Option<i64>>(6)?.unwrap_or(0) != 0;
    let timeout_until: Option<i64> = row.get::<_, Option<i64>>(7).ok().flatten();
    let profile_gradient: Option<String> = row.get::<_, Option<String>>(8).ok().flatten();
    let total_game_seconds = if is_bot {
        0
    } else {
        row.get::<_, Option<i64>>(9).ok().flatten().unwrap_or(0).max(0)
    };
    let total_music_seconds = if is_bot {
        0
    } else {
        row.get::<_, Option<i64>>(10).ok().flatten().unwrap_or(0).max(0)
    };
    let show_activity_badges = if is_bot {
        false
    } else {
        row.get::<_, Option<i64>>(11).ok().flatten().unwrap_or(1) != 0
    };
    let unique_games_count = if is_bot {
        0
    } else {
        row.get::<_, Option<i64>>(12).ok().flatten().unwrap_or(0).max(0)
    };
    let unique_artists_count = if is_bot {
        0
    } else {
        row.get::<_, Option<i64>>(13).ok().flatten().unwrap_or(0).max(0)
    };

    Ok(MemberRow {
        user_id: Uuid::parse_str(&user_id_str).unwrap_or_else(|_| Uuid::nil()),
        username: username.unwrap_or_else(|| "Kullanıcı".to_string()),
        display_name: display_name.unwrap_or_else(|| "Kullanıcı".to_string()),
        avatar_hash,
        profile_gradient,
        role_ids: parse_uuids(&role_ids_str),
        online_status: online_status.unwrap_or_else(|| "offline".to_string()),
        is_bot,
        timeout_until,
        total_game_seconds,
        total_music_seconds,
        show_activity_badges,
        unique_games_count,
        unique_artists_count,
    })
}

fn row_to_friend_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<FriendRow> {
    Ok(FriendRow {
        user_id: Uuid::parse_str(&row.get::<_, String>(0)?).unwrap_or_else(|_| Uuid::nil()),
        username: row.get(1)?,
        display_name: row.get(2)?,
        avatar_hash: row.get(3)?,
        profile_gradient: row.get::<_, Option<String>>(6).ok().flatten(),
        status: row.get(4)?,
        online_status: row.get(5)?,
        total_game_seconds: row.get::<_, Option<i64>>(7).ok().flatten().unwrap_or(0).max(0),
        total_music_seconds: row.get::<_, Option<i64>>(8).ok().flatten().unwrap_or(0).max(0),
        show_activity_badges: row.get::<_, Option<i64>>(9).ok().flatten().unwrap_or(1) != 0,
        unique_games_count: row.get::<_, Option<i64>>(10).ok().flatten().unwrap_or(0).max(0),
        unique_artists_count: row.get::<_, Option<i64>>(11).ok().flatten().unwrap_or(0).max(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn test_db() -> Database {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        let db = Database {
            conn: Mutex::new(conn),
            link_cache_ready: std::sync::atomic::AtomicBool::new(false),
            mls_tables_ready: std::sync::atomic::AtomicBool::new(false),
            activity_tables_ready: std::sync::atomic::AtomicBool::new(false),
            roles_normalized: std::sync::atomic::AtomicBool::new(false),
        };
        db.run_migrations().unwrap();
        db
    }

    fn me() -> Uuid {
        Uuid::parse_str("11111111-1111-4111-8111-111111111111").unwrap()
    }

    fn peer() -> Uuid {
        Uuid::parse_str("22222222-2222-4222-8222-222222222222").unwrap()
    }

    fn insert_message(db: &Database, channel_id: &Uuid) {
        db.execute(
            r#"INSERT INTO messages (id, channel_id, sender_id, sender_device_id, ciphertext, iv, created_at)
               VALUES (?1, ?2, ?3, ?4, 'ct', 'iv', unixepoch())"#,
            params![
                Uuid::new_v4().to_string(),
                channel_id.to_string(),
                me().to_string(),
                Uuid::new_v4().to_string()
            ],
        )
        .unwrap();
    }

    #[test]
    fn dm_pair_key_is_order_independent() {
        assert_eq!(dm_pair_key(&me(), &peer()), dm_pair_key(&peer(), &me()));
        assert_eq!(dm_pair_key(&me(), &peer()), format!("{}:{}", me(), peer()));
    }

    #[test]
    fn double_open_reuses_the_same_channel() {
        let db = test_db();
        let first = db.create_direct_dm(&me(), &peer(), "Peer", None).unwrap();
        let second = db.create_direct_dm(&me(), &peer(), "Peer", None).unwrap();
        assert_eq!(first.id, second.id, "second open must reuse the first channel");
        assert_eq!(db.list_dm_channels().unwrap().len(), 1);
        assert_eq!(db.list_channel_members(&first.id).unwrap().len(), 2);
        let pairs: i64 = db
            .query_row("SELECT COUNT(*) FROM dm_pairs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(pairs, 1);
    }

    #[test]
    fn missing_member_row_does_not_create_a_duplicate() {
        let db = test_db();
        let created = db.create_direct_dm(&me(), &peer(), "Peer", None).unwrap();
        // Simulate the stale-membership case: the peer's row vanished.
        db.execute(
            "DELETE FROM channel_members WHERE channel_id = ?1 AND user_id = ?2",
            params![created.id.to_string(), peer().to_string()],
        )
        .unwrap();

        let found = db
            .find_direct_dm(&me(), &peer())
            .unwrap()
            .expect("pair key must recover the channel");
        assert_eq!(found.id, created.id);
        assert_eq!(
            db.list_channel_members(&found.id).unwrap().len(),
            2,
            "lookup repairs the missing member row"
        );

        let again = db.create_direct_dm(&me(), &peer(), "Peer", None).unwrap();
        assert_eq!(again.id, created.id);
        assert_eq!(db.list_dm_channels().unwrap().len(), 1);
    }

    #[test]
    fn missing_pair_row_falls_back_to_the_member_set() {
        let db = test_db();
        let created = db.create_direct_dm(&me(), &peer(), "Peer", None).unwrap();
        db.execute("DELETE FROM dm_pairs", []).unwrap();

        let found = db.find_direct_dm(&me(), &peer()).unwrap().unwrap();
        assert_eq!(found.id, created.id);
        // …and the key is written back.
        let pairs: i64 = db
            .query_row("SELECT COUNT(*) FROM dm_pairs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(pairs, 1);
    }

    #[test]
    fn extra_stale_member_row_is_tolerated() {
        let db = test_db();
        let created = db.create_direct_dm(&me(), &peer(), "Peer", None).unwrap();
        db.add_channel_member(&created.id, &Uuid::new_v4()).unwrap();
        let found = db.find_direct_dm(&me(), &peer()).unwrap().unwrap();
        assert_eq!(found.id, created.id);
        assert_eq!(db.create_direct_dm(&me(), &peer(), "Peer", None).unwrap().id, created.id);
    }

    #[test]
    fn adopted_remote_id_wins_over_a_local_row() {
        let db = test_db();
        let local = db.create_direct_dm(&me(), &peer(), "Peer", None).unwrap();
        let remote = Uuid::new_v4();
        let adopted = db
            .adopt_remote_direct_dm(&remote, &me(), &peer(), "Peer")
            .unwrap();
        assert_eq!(adopted.id, remote);
        // The pair now resolves to the real remote channel, not the local stub.
        assert_eq!(db.find_direct_dm(&me(), &peer()).unwrap().unwrap().id, remote);
        let key: String = db
            .query_row(
                "SELECT channel_id FROM dm_pairs WHERE pair_key = ?1",
                params![dm_pair_key(&me(), &peer())],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(key, remote.to_string());
        assert_ne!(local.id, remote);
    }

    #[test]
    fn upsert_channel_keeps_members_and_messages() {
        let db = test_db();
        let created = db.create_direct_dm(&me(), &peer(), "Peer", None).unwrap();
        insert_message(&db, &created.id);

        let updated = Channel {
            id: created.id,
            space_id: None,
            name: "Renamed".into(),
            channel_type: ChannelType::DirectMessage,
            position: created.position,
            topic: None,
            is_nsfw: false,
            is_e2ee: true,
            slow_mode_seconds: 0,
            permission_overrides: Vec::new(),
            created_at: Utc::now(),
            last_message_id: None,
            unread_count: 0,
            mentioned: false,
        };
        // Regression: INSERT OR REPLACE used to cascade-delete both children.
        db.upsert_channel(&updated, None).unwrap();

        assert_eq!(db.list_channel_members(&created.id).unwrap().len(), 2);
        let messages: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE channel_id = ?1",
                params![created.id.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(messages, 1);
    }

    #[test]
    fn upsert_channel_does_not_downgrade_a_category_to_text() {
        let db = test_db();
        let space_id = Uuid::new_v4();
        db.insert_space_full(&space_id, "Space", None, &me(), None, None, None, true)
            .unwrap();
        let channel_id = Uuid::new_v4();
        db.execute(
            "INSERT INTO channels (id, space_id, name, channel_type, position)
             VALUES (?1, ?2, 'kategori', 'category', 0)",
            params![channel_id.to_string(), space_id.to_string()],
        )
        .unwrap();

        // A legacy sync payload that mapped every unknown type to `text`.
        let downgraded = Channel {
            id: channel_id,
            space_id: Some(space_id),
            name: "kategori".into(),
            channel_type: ChannelType::Text,
            position: 0,
            topic: None,
            is_nsfw: false,
            is_e2ee: true,
            slow_mode_seconds: 0,
            permission_overrides: Vec::new(),
            created_at: Utc::now(),
            last_message_id: None,
            unread_count: 0,
            mentioned: false,
        };
        db.upsert_channel(&downgraded, None).unwrap();
        assert_eq!(raw_channel_state(&db, &channel_id).5, "category");
    }

    fn create_banner_space(db: &Database, banner: &str) -> Uuid {
        let id = Uuid::new_v4();
        db.insert_space_full(&id, "Space", None, &me(), Some(banner), None, None, true)
            .unwrap();
        id
    }

    #[test]
    fn update_space_keeps_banner_when_none() {
        let db = test_db();
        let id = create_banner_space(&db, "local-banner.png");

        // Renaming must not touch the banner (None = "keep", not "set NULL").
        db.update_space(&id, Some("Renamed"), None, None, None).unwrap();
        let row = db.get_space(&id).unwrap().unwrap();
        assert_eq!(row.name, "Renamed");
        assert_eq!(row.banner_hash.as_deref(), Some("local-banner.png"));

        // An explicit clear is the only way to drop it.
        db.update_space(&id, None, None, Some(None), None).unwrap();
        assert_eq!(db.get_space(&id).unwrap().unwrap().banner_hash, None);
    }

    #[test]
    fn sync_without_banner_does_not_clear_the_local_banner() {
        let db = test_db();
        let id = create_banner_space(&db, "local-banner.png");

        // A remote sync payload that omits banner_hash must keep the local one.
        db.insert_space_full(&id, "Space", None, &me(), None, None, None, true)
            .unwrap();
        assert_eq!(
            db.get_space(&id).unwrap().unwrap().banner_hash.as_deref(),
            Some("local-banner.png"),
        );

        // The legacy insert path (mls context repair) is equally non-destructive.
        db.insert_space(&id, "Space", None, &me()).unwrap();
        assert_eq!(
            db.get_space(&id).unwrap().unwrap().banner_hash.as_deref(),
            Some("local-banner.png"),
        );
    }

    fn raw_channel_state(db: &Database, id: &Uuid) -> (i64, i64, String, Option<String>, i32, String) {
        db.query_row(
            "SELECT unread_count, mentioned, permission_overrides, topic_ciphertext, position, channel_type
             FROM channels WHERE id = ?1",
            params![id.to_string()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .unwrap()
    }

    #[test]
    fn upsert_channel_preserves_local_only_state() {
        let db = test_db();
        let created = db.create_direct_dm(&me(), &peer(), "Peer", None).unwrap();
        db.execute(
            "UPDATE channels SET unread_count = 7, mentioned = 1,
                    permission_overrides = '[{\"local\":true}]',
                    topic_ciphertext = 'nonce.ciphertext'
             WHERE id = ?1",
            params![created.id.to_string()],
        )
        .unwrap();

        // A sync payload carries fabricated defaults for local-only fields.
        let sync = Channel {
            id: created.id,
            space_id: None,
            name: "Renamed".into(),
            channel_type: ChannelType::DirectMessage,
            position: 42,
            topic: None,
            is_nsfw: false,
            is_e2ee: true,
            slow_mode_seconds: 0,
            permission_overrides: Vec::new(),
            created_at: Utc::now(),
            last_message_id: None,
            unread_count: 0,
            mentioned: false,
        };
        db.upsert_channel(&sync, None).unwrap();

        let (unread, mentioned, overrides, topic, position, _) = raw_channel_state(&db, &created.id);
        assert_eq!(unread, 7, "unread state must survive a resync");
        assert_eq!(mentioned, 1, "mention flag must survive a resync");
        assert_eq!(overrides, "[{\"local\":true}]", "overrides are local-only");
        assert_eq!(topic.as_deref(), Some("nonce.ciphertext"), "topic is local-only");
        assert_eq!(position, 42, "explicit remote position still updates");
    }

    #[test]
    fn reconcile_space_channels_updates_adds_and_deletes_only_on_complete_page() {
        let db = test_db();
        let space_id = Uuid::new_v4();
        db.insert_space_full(&space_id, "Space", None, &me(), None, None, None, true)
            .unwrap();

        let kept = Uuid::new_v4();
        let stale = Uuid::new_v4();
        let remote = |id, name: &str, ctype: &str, position: i32| RemoteChannel {
            id,
            name: Some(name.into()),
            channel_type: Some(ctype.into()),
            position: Some(position),
            is_nsfw: Some(false),
            is_e2ee: Some(true),
            topic: None,
            slow_mode_seconds: None,
            permission_overrides: None,
        };
        db.upsert_remote_channel(&space_id, &remote(kept, "genel", "text", 5))
            .unwrap();
        // Category channels must not be downgraded to text.
        db.upsert_remote_channel(&space_id, &remote(stale, "kategori", "category", 0))
            .unwrap();
        db.execute(
            "UPDATE channels SET unread_count = 3, mentioned = 1 WHERE id = ?1",
            params![kept.to_string()],
        )
        .unwrap();

        // Partial page: update + insert, but never delete.
        let added = Uuid::new_v4();
        let partial = vec![
            remote(kept, "duyurular", "announcement", 2),
            remote(added, "yeni", "text", 9),
        ];
        assert_eq!(db.reconcile_space_channels(&space_id, &partial, false).unwrap(), 0);
        assert_eq!(db.get_channels_for_space(&space_id).unwrap().len(), 3);

        let rows = db.get_channels_for_space(&space_id).unwrap();
        let kept_row = rows.iter().find(|r| r.id == kept).unwrap();
        assert_eq!(kept_row.name, "duyurular");
        assert_eq!(kept_row.channel_type, "announcement");
        assert_eq!(kept_row.position, 2);
        assert_eq!(kept_row.unread_count, 3, "reconcile keeps local unread state");
        assert!(kept_row.mentioned);
        let category = rows.iter().find(|r| r.id == stale).unwrap();
        assert_eq!(category.channel_type, "category");

        // Complete page without `stale`/`added`: they are gone remotely.
        // Deletion is only allowed on a provably complete page.
        let complete = vec![remote(kept, "duyurular", "announcement", 2)];
        assert_eq!(db.reconcile_space_channels(&space_id, &complete, true).unwrap(), 2);
        let rows = db.get_channels_for_space(&space_id).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, kept);
    }

    #[test]
    fn legacy_role_permission_array_is_read_and_migrated() {
        let db = test_db();
        let space_id = Uuid::new_v4();
        db.insert_space_full(&space_id, "Space", None, &me(), None, None, None, true)
            .unwrap();
        let role_id = Uuid::new_v4();
        db.execute(
            "INSERT INTO roles (id, space_id, name, permissions, position)
             VALUES (?1, ?2, 'Admin', '[\"administrator\",\"manage_roles\"]', 1)",
            params![role_id.to_string(), space_id.to_string()],
        )
        .unwrap();

        let role = db.get_role(&role_id).unwrap().expect("legacy role must load");
        assert!(role.permissions.administrator, "administrator parses from the legacy array");
        assert!(role.permissions.manage_roles);
        assert!(!role.permissions.send_messages);

        // Reading it migrates the stored form to the canonical JSON object.
        let raw: String = db
            .query_row(
                "SELECT permissions FROM roles WHERE id = ?1",
                params![role_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(raw.trim_start().starts_with('{'), "legacy array rewritten as object: {raw}");

        // Canonical objects keep working.
        let mut canonical = Permissions::default();
        canonical.ban_members = true;
        db.upsert_role(
            &role_id,
            &space_id,
            "Admin",
            None,
            &canonical,
            1,
        )
        .unwrap();
        let role = db.get_role(&role_id).unwrap().unwrap();
        assert!(role.permissions.ban_members);
        assert!(!role.permissions.administrator);
    }

    #[test]
    fn bot_members_are_listed_flagged_and_always_online() {
        let db = test_db();
        let space_id = Uuid::new_v4();
        db.insert_space_full(&space_id, "Space", None, &me(), None, None, None, true)
            .unwrap();
        let bot = Uuid::parse_str("33333333-3333-4333-8333-333333333333").unwrap();

        // `upsert_bot_profile` creates the `is_bot` column lazily (no migration).
        db.upsert_bot_profile(&bot, "helper", "Helper", None, Some("Yardım botu"))
            .unwrap();
        db.add_space_member(&space_id, &bot).unwrap();
        // A presence sweep marks it offline; the member list must still say online.
        db.update_presence(&bot, "offline").unwrap();

        let members = db.list_space_members(&space_id).unwrap();
        let row = members
            .iter()
            .find(|m| m.user_id == bot)
            .expect("an installed bot is a local space member");
        assert!(row.is_bot, "bot flag is carried to the member row");
        assert_eq!(row.online_status, "online", "bots never go offline");
        assert_eq!(row.display_name, "Helper");
        assert_eq!(db.list_space_bot_member_ids(&space_id).unwrap(), vec![bot]);

        // The description survives as the profile bio (used by the profile modal).
        let (_, _, _, bio, _) = db.get_profile_by_id(&bot).unwrap().unwrap();
        assert_eq!(bio.as_deref(), Some("Yardım botu"));

        // Human members are not misflagged.
        let human = db
            .list_space_members(&space_id)
            .unwrap()
            .into_iter()
            .find(|m| m.user_id == me())
            .expect("owner is a member");
        assert!(!human.is_bot);
    }
    #[test]
    fn profile_gradient_update_overwrites_and_clears() {
        let db = test_db();
        let u = me();
        db.upsert_profile(&u, "alice", "Alice", None, None, None, None, None, None).unwrap();
        db.set_user_profile_gradient(&u, Some("aurora")).unwrap();
        assert_eq!(db.get_profile_full_by_id(&u).unwrap().unwrap().7.as_deref(), Some("aurora"));
        db.set_user_profile_gradient(&u, Some("midnight-ocean")).unwrap();
        assert_eq!(db.get_profile_full_by_id(&u).unwrap().unwrap().7.as_deref(), Some("midnight-ocean"));
        db.set_user_profile_gradient(&u, None).unwrap();
        assert_eq!(db.get_profile_full_by_id(&u).unwrap().unwrap().7, None);
    }

    #[test]
    fn read_state_increment_mark_reconcile_and_mutes() {
        let db = test_db();
        let space_id = Uuid::new_v4();
        let muted_space_id = Uuid::new_v4();
        db.insert_space_full(&space_id, "Main", None, &me(), None, None, None, true).unwrap();
        db.insert_space_full(&muted_space_id, "Muted", None, &me(), None, None, None, true).unwrap();

        let ch_normal = Uuid::new_v4();
        let ch_muted = Uuid::new_v4();
        let ch_muted_space = Uuid::new_v4();
        let make_ch = |id: Uuid, sp: Uuid, name: &str| Channel {
            id,
            space_id: Some(sp),
            name: name.to_string(),
            channel_type: ChannelType::Text,
            position: 0,
            topic: None,
            is_nsfw: false,
            is_e2ee: true,
            slow_mode_seconds: 0,
            permission_overrides: Vec::new(),
            created_at: Utc::now(),
            last_message_id: None,
            unread_count: 0,
            mentioned: false,
        };
        db.upsert_channel(&make_ch(ch_normal, space_id, "general"), None).unwrap();
        db.upsert_channel(&make_ch(ch_muted, space_id, "spam"), None).unwrap();
        db.upsert_channel(&make_ch(ch_muted_space, muted_space_id, "offtopic"), None).unwrap();

        assert_eq!(db.increment_unread(&ch_normal, true).unwrap(), (1, 1));
        assert_eq!(db.increment_unread(&ch_normal, false).unwrap(), (2, 1));
        assert_eq!(db.increment_unread(&ch_muted, true).unwrap(), (1, 1));
        assert_eq!(db.increment_unread(&ch_muted_space, false).unwrap(), (1, 0));

        let muted_ch = std::collections::HashSet::from([ch_muted.to_string()]);
        let muted_sp = std::collections::HashSet::from([muted_space_id.to_string()]);
        let (total_unread, total_mentions) = db.total_unread_summary(&muted_ch, &muted_sp).unwrap();
        assert_eq!(total_unread, 2, "muted channel and muted space excluded from unread total");
        assert_eq!(total_mentions, 2, "mentions still counted across muted channels");

        let msg_id = Uuid::new_v4();
        db.mark_channel_read_at(&ch_normal, Some(&msg_id), 200).unwrap();
        let row = db.get_channel_row(&ch_normal).unwrap().unwrap();
        assert_eq!(row.unread_count, 0);
        assert_eq!(row.mention_count, 0);
        assert_eq!(row.last_read_message_id, Some(msg_id));
        assert_eq!(row.last_read_at, 200);

        assert!(!db.reconcile_channel_read_state(&ch_normal, Some(&Uuid::new_v4()), 150).unwrap());
        let msg2 = Uuid::new_v4();
        assert!(db.reconcile_channel_read_state(&ch_muted, Some(&msg2), 300).unwrap());
        let muted_row = db.get_channel_row(&ch_muted).unwrap().unwrap();
        assert_eq!(muted_row.unread_count, 0);
        assert_eq!(muted_row.mention_count, 0);
        assert_eq!(muted_row.last_read_message_id, Some(msg2));
    }

    #[test]
    fn migration_0026_backfills_game_seconds_and_merges_monotonically() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        let db = Database {
            conn: Mutex::new(conn),
            link_cache_ready: std::sync::atomic::AtomicBool::new(false),
            mls_tables_ready: std::sync::atomic::AtomicBool::new(false),
            activity_tables_ready: std::sync::atomic::AtomicBool::new(false),
            roles_normalized: std::sync::atomic::AtomicBool::new(false),
        };
        db.run_migrations().unwrap();

        let uid = me();
        {
            let guard = db.lock().unwrap();
            guard.execute(
                "INSERT INTO local_identity (id, username, display_name, dh_public_key, signing_public_key, device_id)
                 VALUES (?1, 'me', 'Me', 'pk', 'sk', ?2)",
                rusqlite::params![uid.to_string(), Uuid::new_v4().to_string()],
            ).unwrap();
            guard.execute(
                "CREATE TABLE IF NOT EXISTS activity_games (game_key TEXT PRIMARY KEY, name TEXT NOT NULL, total_seconds INTEGER NOT NULL DEFAULT 0, last_played_at INTEGER NOT NULL DEFAULT 0, cover_url TEXT, app_id TEXT)",
                [],
            ).unwrap();
            guard.execute(
                "INSERT INTO activity_games (game_key, name, total_seconds, last_played_at) VALUES ('app:730', 'CS2', 18000, 100)",
                [],
            ).unwrap();
            // Simulate re-running migration 0026 backfill (idempotent)
            guard.execute("DELETE FROM _schema_migrations WHERE name = '0026_user_activity_badges'", []).unwrap();
        }
        {
            let mut conn = db.conn.lock().unwrap();
            crate::db::migrations::run(&mut conn).unwrap();
        }

        let (g, m, show) = db.get_local_activity_badges(&uid).unwrap();
        assert_eq!(g, 18000);
        assert_eq!(m, 0);
        assert!(show);

        // Smaller remote must never clobber local; larger remote wins monotonically.
        let (mg, mm) = db.merge_local_activity_totals(&uid, 120, 36000).unwrap();
        assert_eq!(mg, 18000);
        assert_eq!(mm, 36000);

        let (ag, am) = db.add_local_activity_seconds(&uid, 60, 120).unwrap();
        assert_eq!(ag, 18060);
        assert_eq!(am, 36120);

        db.set_local_show_activity_badges(&uid, false).unwrap();
        assert!(!db.get_local_activity_badges(&uid).unwrap().2);

        // Migration 0027 discovery backfill & monotonic merge
        {
            let guard = db.lock().unwrap();
            guard.execute("DELETE FROM _schema_migrations WHERE name = '0027_activity_discovery_counts'", []).unwrap();
            guard.execute(
                "CREATE TABLE IF NOT EXISTS activity_tracks (track_key TEXT PRIMARY KEY, title TEXT NOT NULL, artist TEXT NOT NULL, art_url TEXT, played_at INTEGER NOT NULL DEFAULT 0, play_count INTEGER NOT NULL DEFAULT 1)",
                [],
            ).unwrap();
            guard.execute(
                "INSERT OR IGNORE INTO activity_tracks (track_key, title, artist, played_at, play_count) VALUES ('t1|a', 'Song', 'Tyler, The Creator', 200, 1)",
                [],
            ).unwrap();
            guard.execute(
                "INSERT OR IGNORE INTO activity_tracks (track_key, title, artist, played_at, play_count) VALUES ('t2|b', 'Track2', 'Unknown', 201, 1)",
                [],
            ).unwrap();
        }
        {
            let mut conn = db.conn.lock().unwrap();
            crate::db::migrations::run(&mut conn).unwrap();
        }
        let (ug, ua) = db.get_local_activity_discovery_counts(&uid).unwrap();
        assert_eq!(ug, 1);
        assert_eq!(ua, 1);
        let (mg_cnt, ma_cnt) = db.merge_local_activity_discovery_counts(&uid, 0, 7).unwrap();
        assert_eq!(mg_cnt, 1);
        assert_eq!(ma_cnt, 7);
    }
}
