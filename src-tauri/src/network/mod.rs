//! Network subsystem
//! 
//! All outbound content is already encrypted before reaching this layer.
//! Network errors are logged without revealing payload content.

pub mod api;
pub mod http_pool;
pub mod realtime;
pub mod retry;
pub mod sync;

pub use api::ApiClient;
pub use realtime::RealtimeManager;

use tracing::{debug, info};
use uuid::Uuid;

use crate::db::Database;
use crate::models::message::{MessageStatus, QueuedMessage};

pub struct NetworkManager {
    pub api: ApiClient,
    pub realtime: RealtimeManager,
}

impl NetworkManager {
    /// Cloneable snapshot of the REST client so background work can drop the
    /// `state.network` read guard before long HTTP loops (token refresh needs
    /// the write guard).
    pub fn api_snapshot(&self) -> ApiClient {
        self.api.clone()
    }

    /// Offline-queue flush that owns its API client snapshot and therefore
    /// never blocks `network.write()` (token refresh) or holds `state.db` across HTTP awaits.
    pub async fn flush_offline_queue_locked(
        state: &crate::state::AppState,
        sender_device_id: Uuid,
        sender_id: Uuid,
    ) -> usize {
        use tauri::Emitter;

        let pending: Vec<QueuedMessage> = {
            let db = state.db.read().await;
            match db.get_pending_queue(25) {
                Ok(p) => p,
                Err(e) => {
                    debug!("Queue read failed: {}", e);
                    return 0;
                }
            }
        };
        if pending.is_empty() {
            return 0;
        }

        crate::commands::auth::ensure_supabase_session(state).await;
        let mut api = state.network.read().await.api_snapshot();

        let mut flushed = 0;
        for queued in pending {
            let msg = &queued.message;
            let is_mls = msg.crypto_meta.as_deref() == Some("mls");
            let iv = if is_mls && msg.iv.is_empty() {
                crate::commands::messages::MLS_IV_PLACEHOLDER
            } else {
                msg.iv.as_str()
            };
            let payload = serde_json::json!({
                "id": msg.id.to_string(),
                "channel_id": msg.channel_id.to_string(),
                "sender_device_id": sender_device_id.to_string(),
                "sender_id": sender_id.to_string(),
                "ciphertext": msg.ciphertext,
                "iv": iv,
                "crypto_meta": msg.crypto_meta,
                "message_type": message_type_str(&msg.message_type),
                "reply_to_id": msg.reply_to_id.map(|r| r.to_string()),
                "pinned": msg.pinned,
                "attachments": crate::commands::messages::sanitize_attachments(&msg.attachments),
                "schema_version": 1,
                "client_created_at": msg.created_at.to_rfc3339(),
                "disappears_at": msg.disappears_at.map(|dt| dt.to_rfc3339()),
            });
            let payload = match payload {
                serde_json::Value::Object(map) => serde_json::Value::Object(
                    map.into_iter().filter(|(_, v)| !v.is_null()).collect(),
                ),
                other => other,
            };

            let first = api.insert_checked("messages", &payload).await;
            let insert_res = match first {
                Err(
                    crate::error::VeilError::Unauthenticated
                    | crate::error::VeilError::PermissionDenied,
                ) => {
                    if crate::commands::auth::force_refresh_supabase_session(state).await {
                        api = state.network.read().await.api_snapshot();
                        api.insert_checked("messages", &payload).await
                    } else {
                        first
                    }
                }
                other => other,
            };
            let delivered = match insert_res {
                Ok(n) if n > 0 => true,
                Err(crate::error::VeilError::DuplicateConflict) => true,
                _ => false,
            };
            {
                let db = state.db.read().await;
                if delivered {
                    if db.update_message_status(&msg.id, &MessageStatus::Sent).is_ok() {
                        let _ = db.dequeue_message(&queued.id);
                    }
                    flushed += 1;
                } else {
                    let _ = db.increment_retry_count(&queued.id);
                }
            }
            if delivered {
                let _ = state.app.emit(
                    "veilanon:message-status",
                    serde_json::json!({
                        "channelId": msg.channel_id.to_string(),
                        "messageId": msg.id.to_string(),
                        "status": "sent",
                    }),
                );
            }
        }

        if flushed > 0 {
            info!("Flushed {} queued message(s)", flushed);
        }
        flushed
    }

    pub async fn flush_offline_queue_with(
        api: ApiClient,
        db: &Database,
        sender_device_id: Uuid,
        sender_id: Uuid,
    ) -> usize {
        let pending: Vec<QueuedMessage> = match db.get_pending_queue(25) {
            Ok(p) => p,
            Err(e) => {
                debug!("Queue read failed: {}", e);
                return 0;
            }
        };

        let mut flushed = 0;
        for queued in pending {
            let msg = &queued.message;
            let is_mls = msg.crypto_meta.as_deref() == Some("mls");
            let iv = if is_mls && msg.iv.is_empty() {
                crate::commands::messages::MLS_IV_PLACEHOLDER
            } else {
                msg.iv.as_str()
            };
            let payload = serde_json::json!({
                "id": msg.id.to_string(),
                "channel_id": msg.channel_id.to_string(),
                "sender_device_id": sender_device_id.to_string(),
                "sender_id": sender_id.to_string(),
                "ciphertext": msg.ciphertext,
                "iv": iv,
                "crypto_meta": msg.crypto_meta,
                "message_type": message_type_str(&msg.message_type),
                "reply_to_id": msg.reply_to_id.map(|r| r.to_string()),
                "pinned": msg.pinned,
                "attachments": crate::commands::messages::sanitize_attachments(&msg.attachments),
                "schema_version": 1,
                "client_created_at": msg.created_at.to_rfc3339(),
                "disappears_at": msg.disappears_at.map(|dt| dt.to_rfc3339()),
            });
            let payload = match payload {
                serde_json::Value::Object(map) => serde_json::Value::Object(
                    map.into_iter().filter(|(_, v)| !v.is_null()).collect(),
                ),
                other => other,
            };

            let delivered = match api.insert_checked("messages", &payload).await {
                Ok(n) if n > 0 => true,
                Err(crate::error::VeilError::DuplicateConflict) => true,
                _ => false,
            };
            if delivered {
                if db.update_message_status(&msg.id, &MessageStatus::Sent).is_ok() {
                    let _ = db.dequeue_message(&queued.id);
                }
                flushed += 1;
            } else {
                let _ = db.increment_retry_count(&queued.id);
            }
        }

        if flushed > 0 {
            info!("Flushed {} queued message(s)", flushed);
        }
        flushed
    }

    pub fn new() -> Self {
        Self {
            api: ApiClient::new(),
            realtime: RealtimeManager::new(),
        }
    }

    #[allow(dead_code)] // surfaced by the connection-status UI in a later iteration
    pub fn is_connected(&self) -> bool {
        self.realtime.is_connected()
    }

    /// Push queued ciphertext messages to the control plane. Called by the
    /// background flush loop; returns how many messages were delivered.
    ///
    /// `sender_id` comes from the live identity: the queued row only stores the
    /// ciphertext, and a nil sender id is rejected by the `messages` RLS check
    /// (`sender_id = auth.uid()`) with a permanent 403.
    #[allow(dead_code)]
    pub async fn flush_offline_queue(
        &self,
        db: &Database,
        sender_device_id: Uuid,
        sender_id: Uuid,
    ) -> usize {
        Self::flush_offline_queue_with(self.api.clone(), db, sender_device_id, sender_id).await
    }
}

/// Wire name of a message type (mirrors `send_message`'s payload mapping).
fn message_type_str(t: &crate::models::message::MessageType) -> &'static str {
    use crate::models::message::MessageType;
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
