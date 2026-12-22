//! Message database operations
//! User message content stays encrypted at rest; only bot/plaintext rows use
//! the `content` column (see migration 0020). Decryption happens in the command
//! layer.

use rusqlite::params;
use uuid::Uuid;
use crate::error::{VeilError, VeilResult};
use crate::db::{cipher, Database};
use crate::models::message::{Message, MessageStatus, MessageType, Reaction, AttachmentRef};

/// Sentinel `ciphertext`/`iv` value the bot platform writes instead of a real
/// E2EE payload. The plaintext lives in `messages.content`.
pub const BOT_PLAINTEXT_SENTINEL: &str = "bot-plaintext";

/// True when a wire row is plaintext that must never be fed to a decryptor.
///
/// Bots have no E2EE keys, so the bot-api writes `content` and fills the
/// NOT NULL ciphertext/iv columns with [`BOT_PLAINTEXT_SENTINEL`]. Older bot
/// rows (and any plaintext local row) instead show up with an empty
/// `crypto_meta` plus a non-null `content`.
pub fn is_plaintext_wire_row(
    ciphertext: &str,
    iv: &str,
    crypto_meta: Option<&str>,
    content: Option<&str>,
) -> bool {
    ciphertext == BOT_PLAINTEXT_SENTINEL
        || iv == BOT_PLAINTEXT_SENTINEL
        || (content.is_some()
            && crypto_meta.map_or(true, |meta| meta.trim().is_empty()))
}

/// Classify a stored/in-memory message as plaintext. `sender_is_bot` comes from
/// the local `user_profiles.is_bot` cache (or the wire `author_is_bot` flag) and
/// covers bot rows whose text was already persisted without the sentinel.
pub fn is_plaintext_message(msg: &Message, sender_is_bot: bool) -> bool {
    sender_is_bot
        || is_plaintext_wire_row(
            &msg.ciphertext,
            &msg.iv,
            msg.crypto_meta.as_deref(),
            msg.content.as_deref(),
        )
}

/// Outcome of merging one remote row into the local store.
/// `local_status` is the status the row had *before* the merge (`None` when the
/// row did not exist locally yet).
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteMergeOutcome {
    pub changed: bool,
    pub local_status: Option<MessageStatus>,
}

/// Compare two serializable values by their JSON shape. `Reaction` and
/// `AttachmentRef` intentionally do not derive `PartialEq` (they mirror the
/// wire format), so the merge check uses their canonical serialization.
fn same_json<T: serde::Serialize>(a: &T, b: &T) -> bool {
    serde_json::to_string(a).ok() == serde_json::to_string(b).ok()
}

impl Database {
    /// Plaintext `messages.content` is persisted for exactly two shapes:
    /// bot/plaintext rows (sentinel) and senders already flagged as bots. User
    /// E2EE rows keep content in memory only — `content` is never written.
    fn stores_plaintext_content(&self, msg: &Message) -> bool {
        msg.content.is_some()
            && (msg.ciphertext == BOT_PLAINTEXT_SENTINEL
                || msg.iv == BOT_PLAINTEXT_SENTINEL
                || self.profile_is_bot(&msg.sender_id))
    }

    /// `user_profiles.is_bot` cached from the control plane. The column is added
    /// lazily by the member-list sync (`ensure_profile_bot_column`), so a
    /// database that predates it simply reports "not a bot" instead of failing
    /// the message path.
    pub fn profile_is_bot(&self, user_id: &Uuid) -> bool {
        self.query_row(
            "SELECT COALESCE(is_bot, 0) FROM user_profiles WHERE id = ?1",
            params![user_id.to_string()],
            |row| row.get::<_, i64>(0),
        )
        .map(|v| v != 0)
        .unwrap_or(false)
    }

    /// Insert a message (ciphertext only — never plaintext for user messages)
    pub fn insert_message(&self, msg: &Message) -> VeilResult<()> {
        let reactions_json = serde_json::to_string(&msg.reactions)
            .map_err(|_| VeilError::SerializationError)?;
        let attachments_json = serde_json::to_string(&msg.attachments)
            .map_err(|_| VeilError::SerializationError)?;
        let stored_content: Option<&str> = if self.stores_plaintext_content(msg) {
            msg.content.as_deref()
        } else {
            None
        };

        self.execute(
            r#"INSERT OR REPLACE INTO messages
               (id, channel_id, sender_id, sender_device_id, ciphertext, iv,
                message_type, status, reply_to_id, pinned, reactions, attachments,
                edited_at, created_at, deleted_at, disappears_at, schema_version, crypto_meta,
                content)
               VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)"#,
            params![
                msg.id.to_string(),
                msg.channel_id.to_string(),
                msg.sender_id.to_string(),
                msg.sender_device_id.to_string(),
                msg.ciphertext,
                msg.iv,
                format!("{:?}", msg.message_type).to_lowercase(),
                status_db_string(&msg.status),
                msg.reply_to_id.map(|id| id.to_string()),
                msg.pinned as i32,
                reactions_json,
                attachments_json,
                msg.edited_at.map(|dt| dt.timestamp()),
                msg.created_at.timestamp(),
                msg.deleted_at.map(|dt| dt.timestamp()),
                msg.disappears_at.map(|dt| dt.timestamp()),
                msg.schema_version as i32,
                msg.crypto_meta,
                stored_content,
            ],
        )?;
        Ok(())
    }

    /// Merge one already-encrypted remote row into the local store.
    ///
    /// Unlike [`insert_message`], this never resurrects locally deleted rows and
    /// never downgrades a row the user can still act on:
    /// - `sending` / `failed` / `queued` / `waiting_key` keep their local status
    ///   (a failed send must stay failed and retryable, not become `locked`).
    /// - An empty incoming ciphertext (e.g. a tombstone-ish row) never wipes the
    ///   local ciphertext.
    ///
    /// Returns whether the row was new/mutated and the local status *before* the
    /// merge, so callers can hide locally unconfirmed rows from later decrypt
    /// merges (`None` = brand new remote row).
    pub fn upsert_remote_message(&self, msg: &Message) -> VeilResult<RemoteMergeOutcome> {
        let existing = self.get_message(&msg.id)?;
        let ciphertext_changed = existing
            .as_ref()
            .map(|prev| !msg.ciphertext.is_empty() && prev.ciphertext != msg.ciphertext)
            .unwrap_or(false);
        let local_status = existing.as_ref().map(|m| m.status.clone());
        let changed = match &existing {
            None => true,
            Some(prev) => {
                let next_plaintext = is_plaintext_message(msg, self.profile_is_bot(&msg.sender_id));
                prev.ciphertext != msg.ciphertext
                    || prev.iv != msg.iv
                    || prev.crypto_meta != msg.crypto_meta
                    || prev.content != msg.content
                    || prev.message_type != msg.message_type
                    || prev.reply_to_id != msg.reply_to_id
                    || prev.pinned != msg.pinned
                    || prev.edited_at != msg.edited_at
                    || prev.deleted_at != msg.deleted_at
                    || prev.disappears_at != msg.disappears_at
                    || prev.schema_version != msg.schema_version
                    || !same_json(&prev.reactions, &msg.reactions)
                    || !same_json(&prev.attachments, &msg.attachments)
                    // A bot/plaintext row is always terminal `sent`: a stale
                    // `locked`/`waiting_key` local row must be reported as a
                    // change so the merge path re-runs and normalises it.
                    || (next_plaintext
                        && matches!(
                            prev.status,
                            MessageStatus::Locked
                                | MessageStatus::WaitingKey
                                | MessageStatus::Sending
                                | MessageStatus::Queued
                                | MessageStatus::Failed
                        ))
            }
        };
        if !changed {
            return Ok(RemoteMergeOutcome { changed: false, local_status });
        }

        let reactions_json =
            serde_json::to_string(&msg.reactions).map_err(|_| VeilError::SerializationError)?;
        let attachments_json =
            serde_json::to_string(&msg.attachments).map_err(|_| VeilError::SerializationError)?;
        let stored_content: Option<&str> = if self.stores_plaintext_content(msg) {
            msg.content.as_deref()
        } else {
            None
        };
        self.execute(
            r#"INSERT INTO messages
               (id, channel_id, sender_id, sender_device_id, ciphertext, iv,
                message_type, status, reply_to_id, pinned, reactions, attachments,
                edited_at, created_at, deleted_at, disappears_at, schema_version, crypto_meta,
                content)
               VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)
               ON CONFLICT(id) DO UPDATE SET
                   ciphertext = CASE WHEN excluded.ciphertext = '' THEN messages.ciphertext
                                     ELSE excluded.ciphertext END,
                   iv = CASE WHEN excluded.ciphertext = '' THEN messages.iv
                             ELSE excluded.iv END,
                   crypto_meta = COALESCE(excluded.crypto_meta, messages.crypto_meta),
                   content = CASE
                       WHEN excluded.ciphertext = 'bot-plaintext' OR excluded.iv = 'bot-plaintext'
                       THEN excluded.content
                       ELSE COALESCE(excluded.content, messages.content) END,
                   message_type = excluded.message_type,
                   reply_to_id = COALESCE(excluded.reply_to_id, messages.reply_to_id),
                   pinned = excluded.pinned,
                   reactions = excluded.reactions,
                   attachments = excluded.attachments,
                   edited_at = COALESCE(excluded.edited_at, messages.edited_at),
                   deleted_at = COALESCE(excluded.deleted_at, messages.deleted_at),
                   disappears_at = COALESCE(excluded.disappears_at, messages.disappears_at),
                   schema_version = excluded.schema_version,
                   status = CASE
                       WHEN excluded.ciphertext = 'bot-plaintext' OR excluded.iv = 'bot-plaintext'
                       THEN 'sent'
                       WHEN excluded.content IS NOT NULL
                            AND COALESCE(excluded.crypto_meta, '') = ''
                       THEN 'sent'
                       WHEN messages.status IN ('sending','failed','queued','waiting_key')
                       THEN messages.status ELSE excluded.status END"#,
            params![
                msg.id.to_string(),
                msg.channel_id.to_string(),
                msg.sender_id.to_string(),
                msg.sender_device_id.to_string(),
                msg.ciphertext,
                msg.iv,
                format!("{:?}", msg.message_type).to_lowercase(),
                status_db_string(&msg.status),
                msg.reply_to_id.map(|id| id.to_string()),
                msg.pinned as i32,
                reactions_json,
                attachments_json,
                msg.edited_at.map(|dt| dt.timestamp()),
                msg.created_at.timestamp(),
                msg.deleted_at.map(|dt| dt.timestamp()),
                msg.disappears_at.map(|dt| dt.timestamp()),
                msg.schema_version as i32,
                msg.crypto_meta,
                stored_content,
            ],
        )?;
        if ciphertext_changed || msg.deleted_at.is_some() {
            let _ = self.execute(
                "DELETE FROM mls_decrypted_cache WHERE message_id = ?1",
                params![msg.id.to_string()],
            );
        }
        Ok(RemoteMergeOutcome { changed: true, local_status })
    }

    /// Apply a remote tombstone (`deleted_at` set server-side) to a local row.
    /// Returns true when this was a new deletion for us (so the caller can tell
    /// the UI to drop the bubble).
    pub fn apply_remote_tombstone(&self, id: &Uuid, deleted_at: i64) -> VeilResult<bool> {
        let updated = self.execute(
            r#"UPDATE messages SET deleted_at = ?1, ciphertext = '', iv = '', content = NULL,
                      embed = NULL, components = NULL
               WHERE id = ?2 AND (deleted_at IS NULL OR deleted_at < ?1)"#,
            params![deleted_at, id.to_string()],
        )?;
        Ok(updated > 0)
    }

    /// Fetch messages for a channel (encrypted — caller decrypts)
    pub fn get_messages(
        &self,
        channel_id: &Uuid,
        before_id: Option<&Uuid>,
        limit: u32,
    ) -> VeilResult<Vec<Message>> {
        let limit = limit.min(100) as i64;
        let channel_str = channel_id.to_string();

        if let Some(before) = before_id {
            let cursor_created: Option<i64> = self.query_row(
                "SELECT created_at FROM messages WHERE id = ?1 AND channel_id = ?2",
                params![before.to_string(), channel_str],
                |r| r.get(0),
            ).ok();
            if let Some(ts) = cursor_created {
                return self.query_map(
                    r#"SELECT id, channel_id, sender_id, sender_device_id, ciphertext, iv,
                                  message_type, status, reply_to_id, pinned, reactions, attachments,
                                  edited_at, created_at, deleted_at, disappears_at, schema_version, crypto_meta, content
                           FROM messages
                           WHERE channel_id = ?1 AND deleted_at IS NULL AND (created_at < ?2 OR (created_at = ?2 AND id < ?3))
                           ORDER BY created_at DESC, id DESC LIMIT ?4"#,
                    params![channel_str, ts, before.to_string(), limit],
                    row_to_message,
                );
            }
            return self.query_map(
                r#"SELECT id, channel_id, sender_id, sender_device_id, ciphertext, iv,
                                 message_type, status, reply_to_id, pinned, reactions, attachments,
                                 edited_at, created_at, deleted_at, disappears_at, schema_version, crypto_meta, content
                          FROM messages
                          WHERE channel_id = ?1 AND deleted_at IS NULL AND id < ?2
                          ORDER BY created_at DESC, id DESC LIMIT ?3"#,
                params![channel_str, before.to_string(), limit],
                row_to_message,
            );
        }

        self.query_map(
            r#"SELECT id, channel_id, sender_id, sender_device_id, ciphertext, iv,
                              message_type, status, reply_to_id, pinned, reactions, attachments,
                              edited_at, created_at, deleted_at, disappears_at, schema_version, crypto_meta, content
                       FROM messages
                       WHERE channel_id = ?1 AND deleted_at IS NULL
                       ORDER BY created_at DESC, id DESC LIMIT ?2"#,
            params![channel_str, limit],
            row_to_message,
        )
    }

    /// Mark message as deleted (soft delete — cryptographic delete on server)
    /// IDs of live (not tombstoned) messages, newest first. `limit=0` → all.
    pub fn live_message_ids(&self, channel_id: &Uuid, limit: u32) -> VeilResult<Vec<Uuid>> {
        let sql_all = "SELECT id FROM messages WHERE channel_id = ?1 AND deleted_at IS NULL ORDER BY created_at DESC";
        let sql_limited = "SELECT id FROM messages WHERE channel_id = ?1 AND deleted_at IS NULL ORDER BY created_at DESC LIMIT ?2";
        let rows: Vec<String> = if limit == 0 {
            self.query_map(sql_all, rusqlite::params![channel_id.to_string()], |r| r.get(0))?
        } else {
            self.query_map(
                sql_limited,
                rusqlite::params![channel_id.to_string(), limit as i64],
                |r| r.get(0),
            )?
        };
        Ok(rows.into_iter().filter_map(|s| Uuid::parse_str(&s).ok()).collect())
    }

    /// Tombstone an explicit id set (used by remote-first purge).
    pub fn tombstone_messages_by_ids(&self, channel_id: &Uuid, ids: &[Uuid]) -> VeilResult<usize> {
        let now = chrono::Utc::now().timestamp();
        let mut n = 0usize;
        for id in ids {
            n += self.execute(
                "UPDATE messages SET deleted_at = ?1, ciphertext = '', iv = '', content = NULL, embed = NULL, components = NULL WHERE channel_id = ?2 AND id = ?3 AND deleted_at IS NULL",
                rusqlite::params![
                    now,
                    channel_id.to_string(),
                    id.to_string()
                ],
            )?;
        }
        Ok(n)
    }

    pub fn soft_delete_message(&self, message_id: &Uuid) -> VeilResult<()> {
        use chrono::Utc;
        self.execute(
            "UPDATE messages SET deleted_at = ?1, ciphertext = '', iv = '', content = NULL, embed = NULL, components = NULL WHERE id = ?2",
            params![Utc::now().timestamp(), message_id.to_string()],
        )?;
        Ok(())
    }

    /// Get pinned messages for a channel
    pub fn get_pinned_messages(&self, channel_id: &Uuid) -> VeilResult<Vec<Message>> {
        self.query_map(
            r#"SELECT id, channel_id, sender_id, sender_device_id, ciphertext, iv,
                      message_type, status, reply_to_id, pinned, reactions, attachments,
                      edited_at, created_at, deleted_at, disappears_at, schema_version, crypto_meta, content
               FROM messages
               WHERE channel_id = ?1 AND pinned = 1 AND deleted_at IS NULL
               ORDER BY created_at DESC"#,
            params![channel_id.to_string()],
            row_to_message,
        )
    }

    /// Fetch a single message by ID (encrypted — caller decrypts)
    pub fn get_message(&self, id: &Uuid) -> VeilResult<Option<Message>> {
        let rows = self.query_map(
            r#"SELECT id, channel_id, sender_id, sender_device_id, ciphertext, iv,
                      message_type, status, reply_to_id, pinned, reactions, attachments,
                      edited_at, created_at, deleted_at, disappears_at, schema_version, crypto_meta, content
               FROM messages WHERE id = ?1"#,
            params![id.to_string()],
            row_to_message,
        )?;
        Ok(rows.into_iter().next())
    }

    /// Re-store ciphertext + iv after an edit (re-encrypted with the same message key)
    pub fn update_message_ciphertext(
        &self,
        id: &Uuid,
        ciphertext: &str,
        iv: &str,
        edited_at: i64,
    ) -> VeilResult<()> {
        self.execute(
            "UPDATE messages SET ciphertext = ?1, iv = ?2, edited_at = ?3 WHERE id = ?4",
            params![ciphertext, iv, edited_at, id.to_string()],
        )?;
        Ok(())
    }

    /// Replace the stored ciphertext when a queued message is re-encrypted for
    /// its MLS group (flush path). Same columns, no edit timestamp.
    pub fn update_message_crypto(
        &self,
        id: &Uuid,
        ciphertext: &str,
        iv: &str,
        crypto_meta: Option<&str>,
    ) -> VeilResult<()> {
        self.execute(
            "UPDATE messages SET ciphertext = ?1, iv = ?2, crypto_meta = ?3 WHERE id = ?4",
            params![ciphertext, iv, crypto_meta, id.to_string()],
        )?;
        Ok(())
    }

    /// Persist plaintext for a bot row (backfilled from the server when a local
    /// row predates the `content` column). Only bot/plaintext rows may call it.
    pub fn update_message_plaintext_content(
        &self,
        id: &Uuid,
        content: Option<&str>,
    ) -> VeilResult<()> {
        self.execute(
            "UPDATE messages SET content = ?1, status = 'sent' WHERE id = ?2",
            params![content, id.to_string()],
        )?;
        Ok(())
    }

    /// Persist the opaque bot payloads (`embed` / `components`) for a bot row.
    /// They are stored as JSON text and never interpreted here.
    pub fn update_bot_message_payload(
        &self,
        id: &Uuid,
        content: Option<&str>,
        embed: Option<&str>,
        components: Option<&str>,
    ) -> VeilResult<()> {
        self.execute(
            r#"UPDATE messages SET
                   content = COALESCE(?1, content),
                   embed = ?2,
                   components = ?3
               WHERE id = ?4"#,
            params![content, embed, components, id.to_string()],
        )?;
        Ok(())
    }

    /// Read the stored bot payloads for one message: `(embed_json, components_json)`.
    pub fn get_message_bot_payload(
        &self,
        id: &Uuid,
    ) -> VeilResult<(Option<String>, Option<String>)> {
        let rows = self.query_map(
            "SELECT embed, components FROM messages WHERE id = ?1",
            params![id.to_string()],
            |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?)),
        )?;
        Ok(rows.into_iter().next().unwrap_or((None, None)))
    }

    /// Persist the full reactions list for a message
    pub fn update_message_reactions(&self, id: &Uuid, reactions: &[Reaction]) -> VeilResult<()> {
        let reactions_json = serde_json::to_string(reactions)
            .map_err(|_| VeilError::SerializationError)?;
        self.execute(
            "UPDATE messages SET reactions = ?1 WHERE id = ?2",
            params![reactions_json, id.to_string()],
        )?;
        Ok(())
    }

    /// Fetch all non-deleted messages (newest first) for local search.
    /// Caller decrypts and filters in memory — no plaintext search index.
    pub fn get_all_messages(&self, limit: u32) -> VeilResult<Vec<Message>> {
        let limit = limit.min(1000) as i64;
        self.query_map(
            r#"SELECT id, channel_id, sender_id, sender_device_id, ciphertext, iv,
                      message_type, status, reply_to_id, pinned, reactions, attachments,
                      edited_at, created_at, deleted_at, disappears_at, schema_version, crypto_meta, content
               FROM messages
               WHERE deleted_at IS NULL
               ORDER BY created_at DESC LIMIT ?1"#,
            params![limit],
            row_to_message,
        )
    }

    /// Update message status
    #[allow(dead_code)] // delivery receipts land next
    pub fn update_message_status(&self, message_id: &Uuid, status: &MessageStatus) -> VeilResult<()> {
        self.execute(
            "UPDATE messages SET status = ?1 WHERE id = ?2",
            params![status_db_string(status), message_id.to_string()],
        )?;
        Ok(())
    }

    // ── DM message-key cache (ratchet re-read support) ──────────────────────

    /// Store a decrypted ratchet message key, wrapped with the DB key.
    pub fn save_message_key(
        &self,
        message_id: &Uuid,
        key: &[u8; 32],
        db_key: Option<&[u8; 32]>,
    ) -> VeilResult<()> {
        let wrap_key = db_key.ok_or(VeilError::Unauthenticated)?;
        let (ct, nonce) = cipher::encrypt(wrap_key, key)?;
        self.execute(
            "INSERT OR REPLACE INTO message_keys (message_id, key_cipher, key_iv) VALUES (?1, ?2, ?3)",
            params![message_id.to_string(), ct, nonce],
        )?;
        Ok(())
    }

    /// Fetch a cached ratchet message key (None when not yet decrypted).
    pub fn get_message_key(
        &self,
        message_id: &Uuid,
        db_key: Option<&[u8; 32]>,
    ) -> VeilResult<Option<[u8; 32]>> {
        let wrap_key = db_key.ok_or(VeilError::Unauthenticated)?;
        let rows = self.query_map(
            "SELECT key_cipher, key_iv FROM message_keys WHERE message_id = ?1",
            params![message_id.to_string()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?;
        let Some((ct, nonce)) = rows.into_iter().next() else {
            return Ok(None);
        };
        let plaintext = cipher::decrypt(wrap_key, &ct, &nonce)?;
        let key: [u8; 32] = plaintext.try_into().map_err(|_| VeilError::DecryptionError)?;
        Ok(Some(key))
    }

    /// Drop a cached key (message edited → old ciphertext replaced).
    pub fn delete_message_key(&self, message_id: &Uuid) -> VeilResult<()> {
        self.execute(
            "DELETE FROM message_keys WHERE message_id = ?1",
            params![message_id.to_string()],
        )?;
        Ok(())
    }

    // ── DM sessions (ratchet state — encrypted at rest) ──────────────────────

    /// Bump whenever the meaning of a persisted `RatchetState` changes.
    /// v2 rows remain readable for backward compatibility while new sessions
    /// use v3 (directional initial chains + AAD binding).
    pub const DM_SESSION_VERSION: i64 = 3;

    /// Persist a DM ratchet state, encrypted with the DB key.
    ///
    /// This is the *creation* path (no row existed yet / the row was just
    /// deleted), so it writes unconditionally. Incremental saves use
    /// [`save_dm_session_checked`] so a stale in-memory state can never clobber
    /// a newer persisted one.
    pub fn save_dm_session(
        &self,
        channel_id: &Uuid,
        peer_id: &Uuid,
        ratchet_json: &str,
        db_key: Option<&[u8; 32]>,
    ) -> VeilResult<()> {
        let key = db_key.ok_or(VeilError::Unauthenticated)?;
        let stored = seal_ratchet(key, ratchet_json)?;
        self.execute(
            r#"INSERT OR REPLACE INTO dm_sessions (id, peer_id, ratchet_state, session_version, updated_at)
               VALUES (?1, ?2, ?3, ?4, unixepoch())"#,
            params![
                channel_id.to_string(),
                peer_id.to_string(),
                stored,
                Self::DM_SESSION_VERSION
            ],
        )?;
        Ok(())
    }

    /// Persist a DM ratchet state only when the row on disk is not newer than
    /// the copy this state was loaded from (`loaded_updated_at`).
    ///
    /// Compare-and-set happens inside one SQL statement, so it also holds for
    /// writers that do not share this process's per-channel mutex (e.g. a second
    /// app instance): the update clause is skipped when the persisted row has a
    /// higher `updated_at`, i.e. a newer session is never overwritten by an
    /// older in-memory copy. Returns `false` when the write was skipped.
    pub fn save_dm_session_checked(
        &self,
        channel_id: &Uuid,
        peer_id: &Uuid,
        ratchet_json: &str,
        db_key: Option<&[u8; 32]>,
        loaded_updated_at: Option<i64>,
    ) -> VeilResult<bool> {
        let key = db_key.ok_or(VeilError::Unauthenticated)?;
        let stored = seal_ratchet(key, ratchet_json)?;
        // A missing row has no version to compare against: `0` still refuses to
        // overwrite a row that another writer created in the meantime.
        let expected = loaded_updated_at.unwrap_or(0);
        let written = self.execute(
            r#"INSERT INTO dm_sessions (id, peer_id, ratchet_state, session_version, updated_at)
               VALUES (?1, ?2, ?3, ?4, unixepoch())
               ON CONFLICT(id) DO UPDATE SET
                   peer_id = excluded.peer_id,
                   ratchet_state = excluded.ratchet_state,
                   session_version = excluded.session_version,
                   updated_at = excluded.updated_at
               WHERE dm_sessions.updated_at <= ?5"#,
            params![
                channel_id.to_string(),
                peer_id.to_string(),
                stored,
                Self::DM_SESSION_VERSION,
                expected
            ],
        )?;
        Ok(written > 0)
    }

    /// `updated_at` of the persisted DM session, used as the compare-and-set
    /// version for [`save_dm_session_checked`].
    pub fn dm_session_updated_at(&self, channel_id: &Uuid) -> VeilResult<Option<i64>> {
        let rows = self.query_map(
            "SELECT updated_at FROM dm_sessions WHERE id = ?1",
            params![channel_id.to_string()],
            |row| row.get::<_, i64>(0),
        )?;
        Ok(rows.into_iter().next())
    }

    /// Load and decrypt a DM ratchet state.
    /// Returns `(peer_id, ratchet_json, session_version, updated_at)`.
    #[allow(dead_code)] // DM ratchet persistence wired by session commands
    pub fn load_dm_session(
        &self,
        channel_id: &Uuid,
        db_key: Option<&[u8; 32]>,
    ) -> VeilResult<Option<(Uuid, String, i64, i64)>> {
        let key = db_key.ok_or(VeilError::Unauthenticated)?;
        let row = self.query_map(
            "SELECT peer_id, ratchet_state, session_version, updated_at FROM dm_sessions WHERE id = ?1",
            params![channel_id.to_string()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )?;

        match row.into_iter().next() {
            Some((peer_id, stored, version, updated_at)) => {
                let peer = Uuid::parse_str(&peer_id).map_err(|_| VeilError::SerializationError)?;
                let ratchet_json = open_ratchet(key, &stored)?;
                Ok(Some((peer, ratchet_json, version, updated_at)))
            }
            None => Ok(None),
        }
    }

    /// Drop every cached DM message key of a channel. Used when a session is
    /// rebuilt from scratch: keys derived under the rejected session are no
    /// longer trustworthy.
    #[allow(dead_code)] // used by the DM session self-heal path
    pub fn delete_message_keys_for_channel(&self, channel_id: &Uuid) -> VeilResult<()> {
        self.execute(
            "DELETE FROM message_keys WHERE message_id IN (SELECT id FROM messages WHERE channel_id = ?1)",
            params![channel_id.to_string()],
        )?;
        Ok(())
    }

    /// Delete a DM session (e.g. peer identity key changed)
    #[allow(dead_code)] // DM ratchet persistence wired by session commands
    pub fn delete_dm_session(&self, channel_id: &Uuid) -> VeilResult<()> {
        self.execute(
            "DELETE FROM dm_sessions WHERE id = ?1",
            params![channel_id.to_string()],
        )?;
        Ok(())
    }
}

// ── Row mapping ──────────────────────────────────────────────────────────────

fn row_to_message(row: &rusqlite::Row<'_>) -> rusqlite::Result<Message> {
    use chrono::{DateTime, Utc};

    fn ts_to_dt(ts: Option<i64>) -> Option<DateTime<Utc>> {
        ts.and_then(|t| DateTime::from_timestamp(t, 0))
    }

    let parse_uuid = |s: &str| Uuid::parse_str(s);
    let reactions_json: String = row.get(10)?;
    let attachments_json: String = row.get(11)?;

    Ok(Message {
        id: parse_uuid(&row.get::<_, String>(0)?).unwrap_or_else(|_| Uuid::nil()),
        channel_id: parse_uuid(&row.get::<_, String>(1)?).unwrap_or_else(|_| Uuid::nil()),
        sender_id: parse_uuid(&row.get::<_, String>(2)?).unwrap_or_else(|_| Uuid::nil()),
        sender_device_id: parse_uuid(&row.get::<_, String>(3)?).unwrap_or_else(|_| Uuid::nil()),
        content: row.get(18)?,
        ciphertext: row.get(4)?,
        iv: row.get(5)?,
        crypto_meta: row.get(17)?,
        message_type: parse_message_type(&row.get::<_, String>(6)?),
        status: parse_message_status(&row.get::<_, String>(7)?),
        reply_to_id: row.get::<_, Option<String>>(8)?.as_deref().and_then(|s| parse_uuid(s).ok()),
        pinned: row.get::<_, i32>(9)? != 0,
        reactions: serde_json::from_str(&reactions_json).unwrap_or_default(),
        attachments: serde_json::from_str(&attachments_json).unwrap_or_default(),
        edited_at: ts_to_dt(row.get(12)?),
        created_at: ts_to_dt(Some(row.get(13)?)).unwrap_or_else(Utc::now),
        deleted_at: ts_to_dt(row.get(14)?),
        disappears_at: ts_to_dt(row.get(15)?),
        schema_version: row.get::<_, i32>(16)?.max(0) as u8,
    })
}

fn parse_message_type(s: &str) -> MessageType {
    serde_json::from_str::<MessageType>(&format!("\"{s}\""))
        .unwrap_or(MessageType::Text)
}

fn parse_message_status(s: &str) -> MessageStatus {
    serde_json::from_str::<MessageStatus>(&format!("\"{s}\""))
        .unwrap_or(MessageStatus::Sent)
}

/// Stable DB text for a status. Serde's snake_case names, so `WaitingKey`
/// round-trips as `waiting_key` (Debug-lowercase would produce `waitingkey`).
fn status_db_string(status: &MessageStatus) -> &'static str {
    match status {
        MessageStatus::Sending => "sending",
        MessageStatus::Sent => "sent",
        MessageStatus::Delivered => "delivered",
        MessageStatus::Read => "read",
        MessageStatus::Failed => "failed",
        MessageStatus::Queued => "queued",
        MessageStatus::Locked => "locked",
        MessageStatus::WaitingKey => "waiting_key",
    }
}

// ── Ratchet at-rest envelope ─────────────────────────────────────────────────

#[allow(dead_code)] // ratchet envelope used by session commands
fn seal_ratchet(key: &[u8; 32], ratchet_json: &str) -> VeilResult<String> {
    let (ciphertext, nonce) = cipher::encrypt(key, ratchet_json.as_bytes())?;
    Ok(format!("{nonce}.{ciphertext}"))
}

#[allow(dead_code)] // ratchet envelope used by session commands
fn open_ratchet(key: &[u8; 32], stored: &str) -> VeilResult<String> {
    let (nonce, ciphertext) = stored.split_once('.').ok_or(VeilError::DecryptionError)?;
    let plaintext = cipher::decrypt(key, ciphertext, nonce)?;
    String::from_utf8(plaintext).map_err(|_| VeilError::DecryptionError)
}

// ── Pending DM messages (peer key missing) ───────────────────────────────

impl Database {
    pub fn insert_pending_dm_encrypted(
        &self,
        id: &Uuid,
        channel_id: &Uuid,
        peer_id: &Uuid,
        content: &str,
        message_type: &str,
        reply_to_id: Option<&Uuid>,
        attachments: &[AttachmentRef],
        disappears_at: Option<i64>,
        db_key: Option<&[u8; 32]>,
    ) -> VeilResult<()> {
        let k = db_key.ok_or(VeilError::Unauthenticated)?;
        let attachments_json = serde_json::to_string(attachments)
            .map_err(|_| VeilError::SerializationError)?;
        let (ct, n) = cipher::encrypt(k, content.as_bytes())?;
        let (act, an) = cipher::encrypt(k, attachments_json.as_bytes())?;
        let (store_content, cipher, nonce, store_attachments, att_cipher, att_nonce) = (
            String::new(),
            Some(ct),
            Some(n),
            "[]".to_string(),
            Some(act),
            Some(an),
        );
        self.execute(
            r#"INSERT INTO pending_dm_messages
               (id, channel_id, peer_id, content, content_cipher, content_nonce, message_type, reply_to_id,
                attachments, attachments_cipher, attachments_nonce, disappears_at, created_at)
               VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)
               ON CONFLICT(id) DO UPDATE SET
                   channel_id = excluded.channel_id,
                   peer_id = excluded.peer_id,
                   content = excluded.content,
                   content_cipher = excluded.content_cipher,
                   content_nonce = excluded.content_nonce,
                   message_type = excluded.message_type,
                   reply_to_id = excluded.reply_to_id,
                   attachments = excluded.attachments,
                   attachments_cipher = excluded.attachments_cipher,
                   attachments_nonce = excluded.attachments_nonce,
                   disappears_at = excluded.disappears_at"#,
            params![
                id.to_string(),
                channel_id.to_string(),
                peer_id.to_string(),
                store_content,
                cipher,
                nonce,
                message_type,
                reply_to_id.map(|id| id.to_string()),
                store_attachments,
                att_cipher,
                att_nonce,
                disappears_at,
                chrono::Utc::now().timestamp(),
            ],
        )?;
        Ok(())
    }

    #[allow(dead_code)]
    pub fn get_pending_dms_by_peer(&self, peer_id: &Uuid) -> VeilResult<Vec<(Uuid, Uuid, String, String, Option<String>, Vec<AttachmentRef>, Option<i64>)>> {
        self.get_pending_dms_by_peer_decrypted(peer_id, None)
    }

    pub fn get_pending_dms_by_peer_decrypted(
        &self,
        peer_id: &Uuid,
        db_key: Option<&[u8; 32]>,
    ) -> VeilResult<Vec<(Uuid, Uuid, String, String, Option<String>, Vec<AttachmentRef>, Option<i64>)>> {
        type PendingRow = (
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            String,
            Option<String>,
            String,
            Option<String>,
            Option<String>,
            Option<i64>,
        );
        let rows: Vec<PendingRow> = self.query_map(
            "SELECT id, channel_id, content, content_cipher, content_nonce, message_type, reply_to_id, attachments, attachments_cipher, attachments_nonce, disappears_at FROM pending_dm_messages WHERE peer_id = ?1 ORDER BY created_at ASC",
            params![peer_id.to_string()],
            |row| Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
                row.get(8)?,
                row.get(9)?,
                row.get(10)?,
            )),
        )?;
        let mut out = Vec::with_capacity(rows.len());
        for (id_s, ch_s, content_plain, c_cipher, c_nonce, mtype, reply, att_json, a_cipher, a_nonce, dis) in rows {
            let is_encrypted = c_cipher.is_some();
            let decrypted_content = if let (Some(ct), Some(nc)) = (c_cipher, c_nonce) {
                db_key.and_then(|k| {
                    cipher::decrypt(k, &ct, &nc)
                        .ok()
                        .and_then(|b| String::from_utf8(b).ok())
                })
            } else {
                Some(content_plain)
            };
            let Some(content) = decrypted_content else {
                if is_encrypted { continue; } else { continue; }
            };
            let decrypted_att_json = match (a_cipher, a_nonce, db_key) {
                (Some(ct), Some(nc), Some(k)) => cipher::decrypt(k, &ct, &nc)
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok())
                    .unwrap_or_else(|| att_json.clone()),
                _ => att_json,
            };
            let attachments: Vec<AttachmentRef> = serde_json::from_str(&decrypted_att_json).unwrap_or_default();
            out.push((
                Uuid::parse_str(&id_s).unwrap_or_default(),
                Uuid::parse_str(&ch_s).unwrap_or_default(),
                content,
                mtype,
                reply,
                attachments,
                dis,
            ));
        }
        Ok(out)
    }

    pub fn delete_pending_dm(&self, id: &Uuid) -> VeilResult<()> {
        self.execute(
            "DELETE FROM pending_dm_messages WHERE id = ?1",
            params![id.to_string()],
        )?;
        Ok(())
    }

    #[allow(dead_code)]
    pub fn delete_all_pending_dms_for_peer(&self, peer_id: &Uuid) -> VeilResult<()> {
        self.execute(
            "DELETE FROM pending_dm_messages WHERE peer_id = ?1",
            params![peer_id.to_string()],
        )?;
        Ok(())
    }
}

// ── Incremental remote-sync cursor ─────────────────────────────────────────
//
// `sync_messages` used to pull a fixed first 200 rows and then skip everything
// it already had, so a channel whose total message count crossed 200 never
// received another message. The cursor below is the per-channel high-water
// mark (`server_received_at` of the newest row we merged) plus the last time we
// ran a full reconcile of the recent window (pins/reactions have no server
// timestamp column, so they cannot be fetched by range).
//
// The table is created lazily (idempotent DDL) instead of adding a migration so
// this module stays self-contained; `CREATE TABLE IF NOT EXISTS` is a no-op on
// every call after the first.

impl Database {
    fn ensure_message_sync_state(&self) -> VeilResult<()> {
        self.execute(
            r#"CREATE TABLE IF NOT EXISTS message_sync_state (
                   channel_id               TEXT PRIMARY KEY,
                   last_server_received_at  TEXT,
                   last_reconcile_at        INTEGER,
                   updated_at               INTEGER NOT NULL DEFAULT (unixepoch())
               )"#,
            [],
        )?;
        Ok(())
    }

    /// Read `(last_server_received_at, last_reconcile_at)` for a channel.
    pub fn load_message_sync_state(
        &self,
        channel_id: &Uuid,
    ) -> VeilResult<Option<(Option<String>, Option<i64>)>> {
        self.ensure_message_sync_state()?;
        let rows = self.query_map(
            "SELECT last_server_received_at, last_reconcile_at FROM message_sync_state WHERE channel_id = ?1",
            params![channel_id.to_string()],
            |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<i64>>(1)?)),
        )?;
        Ok(rows.into_iter().next())
    }

    /// Persist the sync cursor. `None` values keep the existing value, so a call
    /// that only advances the cursor cannot clear the reconcile timestamp (and
    /// vice versa).
    pub fn save_message_sync_state(
        &self,
        channel_id: &Uuid,
        cursor: Option<&str>,
        reconcile_at: Option<i64>,
    ) -> VeilResult<()> {
        self.ensure_message_sync_state()?;
        self.execute(
            r#"INSERT INTO message_sync_state
                   (channel_id, last_server_received_at, last_reconcile_at, updated_at)
               VALUES (?1, ?2, ?3, unixepoch())
               ON CONFLICT(channel_id) DO UPDATE SET
                   last_server_received_at = COALESCE(excluded.last_server_received_at,
                                                      message_sync_state.last_server_received_at),
                   last_reconcile_at = COALESCE(excluded.last_reconcile_at,
                                                message_sync_state.last_reconcile_at),
                   updated_at = excluded.updated_at"#,
            params![channel_id.to_string(), cursor, reconcile_at],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use rusqlite::Connection;
    use base64::engine::general_purpose::STANDARD as B64;
    use base64::Engine;
    use crate::crypto::{decrypt_aes_gcm, derive_message_key, encrypt_aes_gcm};

    const DB_KEY: [u8; 32] = [0x42; 32];

    fn test_db() -> Database {
        let db = Database {
            conn: Mutex::new(Connection::open_in_memory().unwrap()),
            link_cache_ready: std::sync::atomic::AtomicBool::new(false),
            mls_tables_ready: std::sync::atomic::AtomicBool::new(false),
            activity_tables_ready: std::sync::atomic::AtomicBool::new(false),
            roles_normalized: std::sync::atomic::AtomicBool::new(false),
        };
        db.run_migrations().unwrap();
        db
    }

    fn seed_channel(db: &Database, channel_id: &Uuid) {
        db.execute(
            "INSERT INTO channels (id, name) VALUES (?1, 'test')",
            rusqlite::params![channel_id.to_string()],
        )
        .unwrap();
    }

    fn encrypted_message(db_key: &[u8; 32], id: Uuid, channel_id: Uuid, content: &str) -> Message {
        let msg_key = derive_message_key(db_key, &id).unwrap();
        let (ct, nonce) = encrypt_aes_gcm(&msg_key, content.as_bytes()).unwrap();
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
            created_at: chrono::Utc::now(),
            deleted_at: None,
            disappears_at: None,
            schema_version: 1,
        }
    }

    fn decrypt(db_key: &[u8; 32], msg: &Message) -> Option<String> {
        let key = derive_message_key(db_key, &msg.id).ok()?;
        let ct = B64.decode(&msg.ciphertext).ok()?;
        let nonce = B64.decode(&msg.iv).ok()?;
        let plain = decrypt_aes_gcm(&key, &ct, &nonce).ok()?;
        String::from_utf8(plain).ok()
    }

    #[test]
    fn edit_message_reencrypts_content() {
        let db = test_db();
        let channel = Uuid::new_v4();
        seed_channel(&db, &channel);

        let msg_id = Uuid::new_v4();
        let msg = encrypted_message(&DB_KEY, msg_id, channel, "hello");
        db.insert_message(&msg).unwrap();

        let key = derive_message_key(&DB_KEY, &msg_id).unwrap();
        let (ct, nonce) = encrypt_aes_gcm(&key, b"edited content").unwrap();
        let now = chrono::Utc::now().timestamp();
        db.update_message_ciphertext(&msg_id, &B64.encode(&ct), &B64.encode(&nonce), now)
            .unwrap();

        let fetched = db.get_message(&msg_id).unwrap().unwrap();
        assert_eq!(decrypt(&DB_KEY, &fetched).unwrap(), "edited content");
        assert!(fetched.edited_at.is_some());
    }

    #[test]
    fn search_all_messages_is_case_insensitive() {
        let db = test_db();
        let channel = Uuid::new_v4();
        seed_channel(&db, &channel);

        let msg1 = encrypted_message(&DB_KEY, Uuid::new_v4(), channel, "selam");
        let msg2 = encrypted_message(&DB_KEY, Uuid::new_v4(), channel, "merhaba");
        db.insert_message(&msg1).unwrap();
        db.insert_message(&msg2).unwrap();

        let all = db.get_all_messages(1000).unwrap();
        assert_eq!(all.len(), 2);

        let needle = "SELAM".to_lowercase();
        let matches: Vec<String> = all
            .iter()
            .filter_map(|m| decrypt(&DB_KEY, m))
            .filter(|c| c.to_lowercase().contains(&needle))
            .collect();
        assert_eq!(matches, vec!["selam"]);
    }

    #[test]
    fn pinned_messages_are_decryptable() {
        let db = test_db();
        let channel = Uuid::new_v4();
        seed_channel(&db, &channel);

        let msg = encrypted_message(&DB_KEY, Uuid::new_v4(), channel, "pin me");
        db.insert_message(&msg).unwrap();
        db.execute(
            "UPDATE messages SET pinned = 1 WHERE id = ?1",
            rusqlite::params![msg.id.to_string()],
        )
        .unwrap();

        let pinned = db.get_pinned_messages(&channel).unwrap();
        assert_eq!(pinned.len(), 1);
        assert_eq!(decrypt(&DB_KEY, &pinned[0]).unwrap(), "pin me");
    }

    #[test]
    fn reactions_json_round_trips() {
        let db = test_db();
        let channel = Uuid::new_v4();
        seed_channel(&db, &channel);

        let msg = encrypted_message(&DB_KEY, Uuid::new_v4(), channel, "hi");
        db.insert_message(&msg).unwrap();

        let actor = Uuid::new_v4();
        let reactions = vec![Reaction {
            emoji: "👍".to_string(),
            user_ids: vec![actor],
            count: 1,
        }];
        db.update_message_reactions(&msg.id, &reactions).unwrap();

        let fetched = db.get_message(&msg.id).unwrap().unwrap();
        assert_eq!(fetched.reactions.len(), 1);
        assert_eq!(fetched.reactions[0].emoji, "👍");
        assert_eq!(fetched.reactions[0].user_ids, vec![actor]);
        assert_eq!(fetched.reactions[0].count, 1);
    }

    // ── Remote merge / sync cursor / DM session CAS ────────────────────────

    fn remote_message(id: Uuid, channel_id: Uuid, ciphertext: &str) -> Message {
        Message {
            ciphertext: ciphertext.to_string(),
            iv: "cmVtb3RlLWl2".to_string(),
            ..encrypted_message(&DB_KEY, id, channel_id, "unused")
        }
    }

    #[test]
    fn remote_upsert_never_downgrades_a_failed_local_row() {
        let db = test_db();
        let channel = Uuid::new_v4();
        seed_channel(&db, &channel);
        let id = Uuid::new_v4();

        let mut local = remote_message(id, channel, "bG9jYWw=");
        local.status = MessageStatus::Failed;
        // The failed row was produced by an encryption that did fill the
        // ciphertext; keep it real so the "empty ciphertext" rule is separate.
        db.insert_message(&local).unwrap();

        // The server row with the same id must not turn the failed bubble into
        // a "sent" row (the user still sees the retry affordance) ...
        let server = remote_message(id, channel, "c2VydmVy");
        let outcome = db.upsert_remote_message(&server).unwrap();
        assert!(outcome.changed);
        assert_eq!(outcome.local_status, Some(MessageStatus::Failed));
        let kept = db.get_message(&id).unwrap().unwrap();
        assert_eq!(kept.status, MessageStatus::Failed);
        // ... but its ciphertext/pin/reaction data is refreshed.
        assert_eq!(kept.ciphertext, "c2VydmVy");
    }

    #[test]
    fn remote_upsert_keeps_local_ciphertext_when_remote_is_empty() {
        let db = test_db();
        let channel = Uuid::new_v4();
        seed_channel(&db, &channel);
        let id = Uuid::new_v4();

        let mut local = remote_message(id, channel, "bG9jYWw=");
        local.status = MessageStatus::Sent;
        db.insert_message(&local).unwrap();

        let mut empty = remote_message(id, channel, "");
        empty.iv = String::new();
        db.upsert_remote_message(&empty).unwrap();

        let kept = db.get_message(&id).unwrap().unwrap();
        assert_eq!(kept.ciphertext, "bG9jYWw=");
        assert_eq!(kept.iv, "cmVtb3RlLWl2");
    }

    #[test]
    fn remote_upsert_reports_unchanged_rows() {
        let db = test_db();
        let channel = Uuid::new_v4();
        seed_channel(&db, &channel);
        let msg = remote_message(Uuid::new_v4(), channel, "Y3Q=");

        assert!(db.upsert_remote_message(&msg).unwrap().changed);
        assert!(!db.upsert_remote_message(&msg).unwrap().changed);
    }

    #[test]
    fn remote_tombstone_hides_and_clears_the_row_once() {
        let db = test_db();
        let channel = Uuid::new_v4();
        seed_channel(&db, &channel);
        let msg = encrypted_message(&DB_KEY, Uuid::new_v4(), channel, "sil beni");
        db.insert_message(&msg).unwrap();

        assert!(db.apply_remote_tombstone(&msg.id, 1_700_000_000).unwrap());
        // Re-applying the same tombstone is not a new change.
        assert!(!db.apply_remote_tombstone(&msg.id, 1_700_000_000).unwrap());
        assert!(!db.apply_remote_tombstone(&msg.id, 1_600_000_000).unwrap());

        let kept = db.get_message(&msg.id).unwrap().unwrap();
        assert!(kept.deleted_at.is_some());
        assert_eq!(kept.ciphertext, "");
        assert!(db.get_messages(&channel, None, 50).unwrap().is_empty());
    }

    #[test]
    fn bot_plaintext_row_persists_content_and_never_stays_locked() {
        let db = test_db();
        let channel = Uuid::new_v4();
        seed_channel(&db, &channel);
        let bot_id = Uuid::new_v4();

        let mut bot_msg = encrypted_message(&DB_KEY, Uuid::new_v4(), channel, "unused");
        bot_msg.sender_id = bot_id;
        bot_msg.ciphertext = BOT_PLAINTEXT_SENTINEL.to_string();
        bot_msg.iv = BOT_PLAINTEXT_SENTINEL.to_string();
        bot_msg.crypto_meta = None;
        bot_msg.content = Some("bot merhaba".to_string());
        bot_msg.status = MessageStatus::Locked;

        db.insert_message(&bot_msg).unwrap();
        let stored = db.get_message(&bot_msg.id).unwrap().unwrap();
        assert_eq!(stored.content.as_deref(), Some("bot merhaba"));
        // The sentinel alone is enough; the wire `author_is_bot` flag is also
        // accepted for a sender with no usable local profile row.
        assert!(is_plaintext_message(&stored, false));
        assert!(is_plaintext_message(&stored, true));

        // A remote refresh of the same bot row must update the text and force
        // the terminal status back to `sent` even from a stale locked row.
        let mut refreshed = stored.clone();
        refreshed.content = Some("bot düzenlendi".to_string());
        refreshed.status = MessageStatus::Sent;
        let outcome = db.upsert_remote_message(&refreshed).unwrap();
        assert!(outcome.changed);
        let merged = db.get_message(&bot_msg.id).unwrap().unwrap();
        assert_eq!(merged.content.as_deref(), Some("bot düzenlendi"));
        assert_eq!(merged.status, MessageStatus::Sent);

        // Embed-only bot rows keep their card/buttons in the payload columns.
        db.update_bot_message_payload(
            &bot_msg.id,
            None,
            Some(r#"{"title":"rank"}"#),
            Some(r#"[{"buttons":[]}]"#),
        )
        .unwrap();
        let (embed, components) = db.get_message_bot_payload(&bot_msg.id).unwrap();
        assert!(embed.unwrap().contains("rank"));
        assert!(components.unwrap().contains("buttons"));
    }

    #[test]
    fn user_e2ee_message_never_persists_plaintext_content() {
        let db = test_db();
        let channel = Uuid::new_v4();
        seed_channel(&db, &channel);

        let mut msg = encrypted_message(&DB_KEY, Uuid::new_v4(), channel, "gizli");
        // The send pipeline keeps the plaintext on the in-memory model only.
        msg.content = Some("gizli".to_string());
        db.insert_message(&msg).unwrap();

        let stored = db.get_message(&msg.id).unwrap().unwrap();
        assert_eq!(stored.content, None, "E2EE plaintext must never hit the DB");
    }

    #[test]
    fn plaintext_bot_tombstone_clears_its_content() {
        let db = test_db();
        let channel = Uuid::new_v4();
        seed_channel(&db, &channel);
        let bot_id = Uuid::new_v4();

        let mut bot_msg = encrypted_message(&DB_KEY, Uuid::new_v4(), channel, "unused");
        bot_msg.sender_id = bot_id;
        bot_msg.ciphertext = BOT_PLAINTEXT_SENTINEL.to_string();
        bot_msg.iv = BOT_PLAINTEXT_SENTINEL.to_string();
        bot_msg.crypto_meta = None;
        bot_msg.content = Some("silinecek bot metni".to_string());
        db.insert_message(&bot_msg).unwrap();

        assert!(db.apply_remote_tombstone(&bot_msg.id, 1_700_000_000).unwrap());
        let kept = db.get_message(&bot_msg.id).unwrap().unwrap();
        assert!(kept.deleted_at.is_some());
        assert_eq!(kept.content, None, "a tombstone must not keep bot plaintext");
        assert!(db.get_messages(&channel, None, 50).unwrap().is_empty());
    }

    #[test]
    fn sync_cursor_round_trips_and_merges_fields() {
        let db = test_db();
        let channel = Uuid::new_v4();

        assert!(db.load_message_sync_state(&channel).unwrap().is_none());
        db.save_message_sync_state(&channel, Some("2026-01-01T00:00:00Z"), None)
            .unwrap();
        let (cursor, reconcile) = db.load_message_sync_state(&channel).unwrap().unwrap();
        assert_eq!(cursor.as_deref(), Some("2026-01-01T00:00:00Z"));
        assert!(reconcile.is_none());

        db.save_message_sync_state(&channel, None, Some(42)).unwrap();
        let (cursor, reconcile) = db.load_message_sync_state(&channel).unwrap().unwrap();
        assert_eq!(
            cursor.as_deref(),
            Some("2026-01-01T00:00:00Z"),
            "advancing only the reconcile clock must keep the cursor"
        );
        assert_eq!(reconcile, Some(42));
    }

    #[test]
    fn dm_session_checked_save_never_overwrites_a_newer_row() {
        let db = test_db();
        let channel = Uuid::new_v4();
        let peer = Uuid::new_v4();

        // Creation (no row) always writes.
        assert!(db
            .save_dm_session_checked(&channel, &peer, "{\"v\":1}", Some(&DB_KEY), None)
            .unwrap());
        let loaded_at = db.dm_session_updated_at(&channel).unwrap().unwrap();

        // A stale state loaded before a newer write must be refused.
        assert!(!db
            .save_dm_session_checked(&channel, &peer, "{\"v\":0}", Some(&DB_KEY), Some(loaded_at - 1))
            .unwrap());
        let (_, json, _, _) = db.load_dm_session(&channel, Some(&DB_KEY)).unwrap().unwrap();
        assert_eq!(json, "{\"v\":1}");

        // The current version may advance.
        assert!(db
            .save_dm_session_checked(&channel, &peer, "{\"v\":2}", Some(&DB_KEY), Some(loaded_at))
            .unwrap());
    }

    #[test]
    fn pending_dm_insert_is_idempotent_for_the_same_id() {
        let db = test_db();
        let id = Uuid::new_v4();
        let channel = Uuid::new_v4();
        let peer = Uuid::new_v4();
        seed_channel(&db, &channel);

        db.insert_pending_dm_encrypted(
            &id, &channel, &peer, "merhaba", "text", None, &[], None, Some(&DB_KEY),
        )
        .unwrap();
        // A retry of the very same send (same bubble id) must not hit the
        // PRIMARY KEY, and must keep the plaintext readable.
        db.insert_pending_dm_encrypted(
            &id, &channel, &peer, "merhaba", "text", None, &[], None, Some(&DB_KEY),
        )
        .unwrap();

        let pending = db.get_pending_dms_by_peer_decrypted(&peer, Some(&DB_KEY)).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].2, "merhaba");
    }

    #[test]
    fn pending_dm_encrypted_attachments_and_empty_text_roundtrip() {
        let db = test_db();
        let id = Uuid::new_v4();
        let channel = Uuid::new_v4();
        let peer = Uuid::new_v4();
        let file_id = Uuid::new_v4();
        seed_channel(&db, &channel);

        let att = AttachmentRef {
            file_id,
            r2_key: format!("files/{channel}/{file_id}.bin"),
            size_bytes: 2048,
            content_key_ciphertext: None,
            mime_type_hint: Some("image/png".to_string()),
            file_name: Some("gizli.png".to_string()),
        };

        db.insert_pending_dm_encrypted(
            &id,
            &channel,
            &peer,
            "",
            "image",
            None,
            &[att],
            None,
            Some(&DB_KEY),
        )
        .unwrap();

        let (raw_att, att_cipher): (String, Option<String>) = db
            .query_row(
                "SELECT attachments, attachments_cipher FROM pending_dm_messages WHERE id = ?1",
                params![id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(raw_att, "[]");
        assert!(att_cipher.is_some());

        let pending = db.get_pending_dms_by_peer_decrypted(&peer, Some(&DB_KEY)).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].2, "");
        assert_eq!(pending[0].3, "image");
        assert_eq!(pending[0].5.len(), 1);
        assert_eq!(pending[0].5[0].file_id, file_id);
        assert_eq!(pending[0].5[0].file_name.as_deref(), Some("gizli.png"));
    }

    #[test]
    fn get_messages_pagination_uses_id_tie_breaker_for_same_second_rows() {
        let db = test_db();
        let channel = Uuid::new_v4();
        seed_channel(&db, &channel);

        let same_ts = chrono::DateTime::from_timestamp(1_750_000_000, 0).unwrap();
        let mut expected_ids = Vec::new();
        for i in 0..6u8 {
            // Craft deterministic UUIDs whose string ordering spans across the page split.
            let id = Uuid::from_bytes([i + 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, i + 1]);
            let mut m = encrypted_message(&DB_KEY, id, channel, &format!("msg-{i}"));
            m.created_at = same_ts;
            db.insert_message(&m).unwrap();
            expected_ids.push(id);
        }

        let page1 = db.get_messages(&channel, None, 3).unwrap();
        assert_eq!(page1.len(), 3);
        let page2 = db
            .get_messages(&channel, Some(&page1.last().unwrap().id), 3)
            .unwrap();
        assert_eq!(page2.len(), 3);

        let mut combined: std::collections::HashSet<Uuid> =
            page1.iter().map(|m| m.id).collect();
        for m in &page2 {
            assert!(combined.insert(m.id), "duplicate boundary message returned");
        }
        assert_eq!(combined.len(), 6, "same-second boundary message skipped");
        for id in expected_ids {
            assert!(combined.contains(&id), "missing message {id}");
        }
    }

    #[test]
    fn insert_pending_dm_encrypted_fails_closed_without_db_key() {
        let db = test_db();
        let id = Uuid::new_v4();
        let channel = Uuid::new_v4();
        let peer = Uuid::new_v4();
        seed_channel(&db, &channel);

        let err = db.insert_pending_dm_encrypted(
            &id, &channel, &peer, "top secret", "text", None, &[], None, None,
        );
        assert!(
            matches!(err, Err(VeilError::Unauthenticated)),
            "insert_pending_dm_encrypted must fail closed without db_key instead of writing plaintext"
        );

        let count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM pending_dm_messages WHERE id = ?1",
                params![id.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
    }
}
