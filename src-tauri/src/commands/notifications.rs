//! Authoritative Notification, Unread & Tray Badge Engine
//!
//! Owns incoming realtime/sync message notification decisions, `message.id`
//! deduplication, native OS toast dispatch (`tauri-plugin-notification`),
//! taskbar attention (`request_user_attention`), and tray unread tooltip.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State, UserAttentionType};
use tauri_plugin_notification::NotificationExt;
use tokio::sync::RwLock;
use tracing::debug;
use uuid::Uuid;

use crate::error::VeilError;
use crate::state::{AppState, NotificationPreview};

use super::messages::MessageResponse;

const MAX_NOTIFIED_IDS: usize = 512;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NotificationTarget {
    pub space_id: Option<String>,
    pub channel_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IncomingNotificationEvent {
    pub id: String,
    pub kind: String,
    pub channel_id: String,
    pub space_id: Option<String>,
    pub space_name: Option<String>,
    pub channel_name: String,
    pub sender_id: String,
    pub sender_name: String,
    pub sender_avatar_hash: Option<String>,
    pub body: String,
    pub is_mention: bool,
    pub is_dm: bool,
    pub play_web_audio: bool,
    pub os_notified: bool,
    pub is_muted: bool,
    pub record_in_center: bool,
    pub timestamp: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelUnreadSnapshotEvent {
    pub channel_id: String,
    pub unread_count: u32,
    pub mention_count: u32,
    pub mentioned: bool,
    pub last_message_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagesSyncedEvent<'a> {
    pub channel_id: &'a str,
    pub messages: &'a [MessageResponse],
}

#[derive(Debug, Clone)]
pub struct NotifySettingsSnapshot {
    pub desktop_notifications: bool,
    pub notification_sound: bool,
    pub mention_only: bool,
    pub dnd_suppress_notifications: bool,
    pub notification_preview: NotificationPreview,
    pub taskbar_flash: bool,
    pub sound_current_channel_message: bool,
}

#[derive(Debug, Clone)]
pub struct NotifyContext {
    pub is_active_channel: bool,
    pub window_focused: bool,
    pub window_visible: bool,
    pub chat_at_bottom: bool,
    pub is_dm: bool,
    pub is_mention: bool,
    pub is_muted: bool,
    pub is_dnd_active: bool,
    pub is_self: bool,
    pub is_deleted: bool,
    pub is_locked_or_local: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotifyDecision {
    pub count_unread: bool,
    pub notify_os: bool,
    pub play_web_audio: bool,
    pub flash_taskbar: bool,
}

#[derive(Debug)]
struct NotificationRuntime {
    active_channel_id: Option<String>,
    chat_at_bottom: bool,
    window_focused: bool,
    window_visible: bool,
    muted_channels: HashSet<String>,
    muted_spaces: HashSet<String>,
    taskbar_flash: bool,
    unread_badge_enabled: bool,
    sound_current_channel_message: bool,
    notified_ids: VecDeque<String>,
    notified_set: HashSet<String>,
    last_notification_target: Option<NotificationTarget>,
    app_started_at: i64,
}

impl Default for NotificationRuntime {
    fn default() -> Self {
        Self {
            active_channel_id: None,
            chat_at_bottom: true,
            window_focused: true,
            window_visible: true,
            muted_channels: HashSet::new(),
            muted_spaces: HashSet::new(),
            taskbar_flash: true,
            unread_badge_enabled: true,
            sound_current_channel_message: false,
            notified_ids: VecDeque::with_capacity(MAX_NOTIFIED_IDS),
            notified_set: HashSet::with_capacity(MAX_NOTIFIED_IDS),
            last_notification_target: None,
            app_started_at: chrono::Utc::now().timestamp(),
        }
    }
}

impl NotificationRuntime {
    fn mark_notified(&mut self, msg_id: &str) -> bool {
        if self.notified_set.contains(msg_id) {
            return false;
        }
        if self.notified_ids.len() >= MAX_NOTIFIED_IDS {
            if let Some(oldest) = self.notified_ids.pop_front() {
                self.notified_set.remove(&oldest);
            }
        }
        self.notified_ids.push_back(msg_id.to_string());
        self.notified_set.insert(msg_id.to_string());
        true
    }

    #[cfg(test)]
    fn has_notified(&self, msg_id: &str) -> bool {
        self.notified_set.contains(msg_id)
    }

    fn reset(&mut self) {
        self.active_channel_id = None;
        self.chat_at_bottom = true;
        self.muted_channels.clear();
        self.muted_spaces.clear();
        self.taskbar_flash = true;
        self.unread_badge_enabled = true;
        self.sound_current_channel_message = false;
        self.notified_ids.clear();
        self.notified_set.clear();
        self.last_notification_target = None;
        self.app_started_at = chrono::Utc::now().timestamp();
    }
}

static RUNTIME: OnceLock<Arc<RwLock<NotificationRuntime>>> = OnceLock::new();

fn runtime() -> &'static Arc<RwLock<NotificationRuntime>> {
    RUNTIME.get_or_init(|| Arc::new(RwLock::new(NotificationRuntime::default())))
}

fn is_word_boundary_char(ch: char) -> bool {
    !ch.is_alphanumeric() && ch != '_'
}

fn has_mention_token(lower_content: &str, token_lower: &str) -> bool {
    if token_lower.is_empty() {
        return false;
    }
    let needle = format!("@{token_lower}");
    let mut search_from = 0usize;
    while let Some(rel) = lower_content[search_from..].find(&needle) {
        let abs_start = search_from + rel;
        let abs_end = abs_start + needle.len();
        let prev_ok = if abs_start == 0 {
            true
        } else {
            lower_content[..abs_start]
                .chars()
                .next_back()
                .map(|c| !c.is_alphanumeric() && c != '@')
                .unwrap_or(true)
        };
        let next_ok = if abs_end >= lower_content.len() {
            true
        } else {
            lower_content[abs_end..]
                .chars()
                .next()
                .map(is_word_boundary_char)
                .unwrap_or(true)
        };
        if prev_ok && next_ok {
            return true;
        }
        search_from = abs_start + 1;
    }
    false
}

/// Detect `@everyone`, `@here`, `@username`, `@display_name`, or a direct reply
/// to one of our own messages.
pub fn is_mention_or_reply(
    content: Option<&str>,
    username: &str,
    display_name: &str,
    reply_to_own_message: bool,
) -> bool {
    if reply_to_own_message {
        return true;
    }
    let Some(text) = content else {
        return false;
    };
    if text.trim().is_empty() {
        return false;
    }
    let lower = text.to_lowercase();
    if has_mention_token(&lower, "everyone") || has_mention_token(&lower, "here") {
        return true;
    }
    let uname = username.trim().to_lowercase();
    if !uname.is_empty() && has_mention_token(&lower, &uname) {
        return true;
    }
    let dname = display_name.trim().to_lowercase();
    if dname.len() >= 2 && dname != uname && has_mention_token(&lower, &dname) {
        return true;
    }
    false
}

pub fn evaluate_notify_decision(
    settings: &NotifySettingsSnapshot,
    ctx: &NotifyContext,
) -> NotifyDecision {
    if ctx.is_self || ctx.is_deleted || ctx.is_locked_or_local {
        return NotifyDecision {
            count_unread: false,
            notify_os: false,
            play_web_audio: false,
            flash_taskbar: false,
        };
    }

    let in_live_view =
        ctx.is_active_channel && ctx.window_focused && ctx.window_visible && ctx.chat_at_bottom;
    let dnd_suppressed = ctx.is_dnd_active && settings.dnd_suppress_notifications;

    if in_live_view {
        let play_web_audio = settings.notification_sound
            && settings.sound_current_channel_message
            && !dnd_suppressed
            && (!ctx.is_muted || ctx.is_mention);
        return NotifyDecision {
            count_unread: false,
            notify_os: false,
            play_web_audio,
            flash_taskbar: false,
        };
    }

    let mention_gate_ok = !settings.mention_only || ctx.is_mention || ctx.is_dm;
    let mute_gate_ok = !ctx.is_muted || ctx.is_mention;
    let allowed = !dnd_suppressed && mention_gate_ok && mute_gate_ok;

    NotifyDecision {
        count_unread: true,
        notify_os: allowed && settings.desktop_notifications,
        // While hidden in tray (`!window_visible`), Windows native toast plays
        // the OS notification chime; suppressing Web Audio prevents delayed/double
        // playback if WebView2 resumes later.
        play_web_audio: allowed && settings.notification_sound && ctx.window_visible,
        flash_taskbar: allowed && settings.taskbar_flash && !ctx.window_focused && ctx.window_visible,
    }
}

fn is_locked_or_local_status(status: &str) -> bool {
    matches!(
        status,
        "locked" | "waiting_key" | "sending" | "queued" | "failed"
    )
}

fn format_channel_label(channel_name: &str) -> String {
    let clean = channel_name.trim().trim_start_matches('#').trim();
    if clean.is_empty() {
        "#kanal".to_string()
    } else {
        format!("#{clean}")
    }
}

fn extract_embed_summary(embed: &serde_json::Value) -> Option<String> {
    let obj = match embed {
        serde_json::Value::Array(items) => items.first()?,
        other => other,
    };
    let map = obj.as_object()?;
    let title = map
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let desc = map
        .get("description")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match (title, desc) {
        (Some(t), Some(d)) => return Some(format!("{t} — {d}")),
        (Some(t), None) => return Some(t.to_string()),
        (None, Some(d)) => return Some(d.to_string()),
        (None, None) => {}
    }

    if let Some(fields) = map.get("fields").and_then(|v| v.as_array()) {
        for f in fields {
            let fname = f
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let fval = f
                .get("value")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match (fname, fval) {
                (Some(n), Some(v)) => return Some(format!("{n}: {v}")),
                (None, Some(v)) => return Some(v.to_string()),
                (Some(n), None) => return Some(n.to_string()),
                (None, None) => {}
            }
        }
    }
    None
}

fn truncate_preview(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    let mut chars = trimmed.chars();
    let preview: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{preview}…")
    } else {
        preview
    }
}

fn format_notification_display(
    msg: &MessageResponse,
    sender_name: &str,
    channel_name: &str,
    is_dm: bool,
    preview: &NotificationPreview,
) -> (String, String) {
    let full_title = if is_dm {
        sender_name.to_string()
    } else {
        let ch_label = format_channel_label(channel_name);
        format!("{sender_name} ({ch_label})")
    };
    let text_preview = || {
        if let Some(ref text) = msg.content {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return truncate_preview(trimmed, 140);
            }
        }
        if let Some(ref embed) = msg.embed {
            if let Some(summary) = extract_embed_summary(embed) {
                return truncate_preview(&summary, 140);
            }
        }
        if !msg.attachments.is_empty() {
            "[Ek Dosya]".to_string()
        } else {
            "Yeni mesaj".to_string()
        }
    };
    match preview {
        NotificationPreview::Full => (full_title, text_preview()),
        NotificationPreview::Sender => (full_title, "Yeni mesaj".to_string()),
        NotificationPreview::None => ("Velavox".to_string(), "Yeni bildirim".to_string()),
    }
}

pub fn setup_notification_handlers(_app: &tauri::App) {}

pub fn set_window_focused(app: &AppHandle, focused: bool) {
    let app_clone = app.clone();
    tauri::async_runtime::spawn(async move {
        {
            let mut rt = runtime().write().await;
            rt.window_focused = focused;
            if focused {
                rt.window_visible = true;
            }
        }
        let _ = app_clone.emit("veilanon:window-focus", focused);
    });
}

pub fn set_window_visible(visible: bool) {
    tauri::async_runtime::spawn(async move {
        let mut rt = runtime().write().await;
        rt.window_visible = visible;
        if !visible {
            rt.window_focused = false;
        }
    });
}

pub async fn take_last_notification_target() -> Option<NotificationTarget> {
    let mut rt = runtime().write().await;
    rt.last_notification_target.take()
}

pub async fn clear_notification_runtime(app: &AppHandle) {
    {
        let mut rt = runtime().write().await;
        rt.reset();
    }
    if let Some(tray) = app.tray_by_id("main-tray") {
        let _ = tray.set_tooltip(Some("Velavox"));
    }
}

pub async fn refresh_tray_badge_inner(state: &AppState) {
    let (muted_channels, muted_spaces, badge_enabled) = {
        let rt = runtime().read().await;
        (
            rt.muted_channels.clone(),
            rt.muted_spaces.clone(),
            rt.unread_badge_enabled,
        )
    };
    let summary = {
        let db = state.db.read().await;
        db.total_unread_summary(&muted_channels, &muted_spaces)
    };
    let (total_unread, total_mentions) = summary.unwrap_or((0, 0));
    let tooltip = if !badge_enabled || (total_unread == 0 && total_mentions == 0) {
        "Velavox".to_string()
    } else if total_mentions > 0 {
        format!("Velavox — {total_mentions} bahsetme, {total_unread} okunmamış")
    } else {
        format!("Velavox — {total_unread} okunmamış")
    };
    if let Some(tray) = state.app.tray_by_id("main-tray") {
        let _ = tray.set_tooltip(Some(&tooltip));
    }
}

async fn retry_async_backoff<T, E, F, Fut>(backoff_ms: &[u64], mut op: F) -> Result<T, E>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, E>>,
{
    let mut attempt = 0usize;
    loop {
        match op().await {
            Ok(val) => return Ok(val),
            Err(err) => {
                let Some(&delay_ms) = backoff_ms.get(attempt) else {
                    return Err(err);
                };
                attempt += 1;
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            }
        }
    }
}

pub async fn handle_realtime_message_insert(state: &AppState, channel_id: &str) {
    match retry_async_backoff(&[500, 1500], || {
        super::messages::sync_messages_inner(state, channel_id)
    })
    .await
    {
        Ok(outcome) => {
            if !outcome.messages.is_empty() {
                let _ = state.app.emit(
                    "veilanon:messages-synced",
                    MessagesSyncedEvent {
                        channel_id,
                        messages: &outcome.messages,
                    },
                );
            }
            process_incoming_messages(
                state,
                channel_id,
                &outcome.messages,
                &outcome.fresh_ids,
                &outcome.newly_unlocked_ids,
                true,
            )
            .await;
        }
        Err(e) => {
            debug!(
                "Realtime message sync failed after retries for channel {}: {}",
                channel_id, e
            );
            let _ = state.app.emit(
                "veilanon:realtime-channel-refresh",
                serde_json::json!({ "channel_id": channel_id }),
            );
        }
    }
}

pub async fn process_incoming_messages(
    state: &AppState,
    channel_id: &str,
    messages: &[MessageResponse],
    fresh_ids: &HashSet<String>,
    newly_unlocked_ids: &[String],
    from_realtime: bool,
) {
    if messages.is_empty() || (fresh_ids.is_empty() && newly_unlocked_ids.is_empty()) {
        return;
    }
    let Some(identity) = state.get_or_restore_identity().await else {
        return;
    };
    let self_id_str = identity.id.to_string();
    let Ok(channel_uuid) = Uuid::parse_str(channel_id) else {
        return;
    };

    let unlocked_set: HashSet<&str> = newly_unlocked_ids.iter().map(String::as_str).collect();

    let (space_id, space_name, channel_name, is_dm, is_dnd_active, reply_owners) = {
        let db = state.db.read().await;
        let ch = db.get_channel_row(&channel_uuid).ok().flatten();
        let space_id_uuid = ch.as_ref().and_then(|r| r.space_id);
        let space_id = space_id_uuid.map(|s| s.to_string());
        let space_name = space_id_uuid
            .and_then(|sid| db.get_space(&sid).ok().flatten())
            .map(|s| s.name);
        let ch_name = ch
            .as_ref()
            .map(|r| r.name.clone())
            .unwrap_or_else(|| "Sohbet".to_string());
        let is_dm = ch
            .as_ref()
            .map(|r| {
                r.space_id.is_none()
                    || matches!(
                        r.channel_type.as_str(),
                        "dm" | "direct_message" | "group_dm" | "group_direct_message"
                    )
            })
            .unwrap_or(false);
        let dnd = db
            .get_profile_by_id(&identity.id)
            .ok()
            .flatten()
            .map(|p| p.4 == "dnd")
            .unwrap_or(false);

        let mut reply_owners: HashMap<String, bool> = HashMap::new();
        for msg in messages {
            if let Some(ref reply_id) = msg.reply_to_id {
                if !reply_owners.contains_key(reply_id) {
                    let is_own = Uuid::parse_str(reply_id)
                        .ok()
                        .and_then(|rid| db.get_message(&rid).ok().flatten())
                        .map(|orig| orig.sender_id == identity.id)
                        .unwrap_or(false);
                    reply_owners.insert(reply_id.clone(), is_own);
                }
            }
        }
        (space_id, space_name, ch_name, is_dm, dnd, reply_owners)
    };

    let app_settings = state.settings.read().await.clone();
    let (rt_active_ch, rt_bottom, rt_focused, rt_visible, is_muted, taskbar_flash, sound_current, app_started_at) = {
        let rt = runtime().read().await;
        let muted = rt.muted_channels.contains(channel_id)
            || space_id
                .as_deref()
                .map(|sid| rt.muted_spaces.contains(sid))
                .unwrap_or(false);
        (
            rt.active_channel_id.clone(),
            rt.chat_at_bottom,
            rt.window_focused,
            rt.window_visible,
            muted,
            rt.taskbar_flash,
            rt.sound_current_channel_message,
            rt.app_started_at,
        )
    };

    let settings_snap = NotifySettingsSnapshot {
        desktop_notifications: app_settings.desktop_notifications,
        notification_sound: app_settings.notification_sound,
        mention_only: app_settings.mention_only,
        dnd_suppress_notifications: app_settings.dnd_suppress_notifications,
        notification_preview: app_settings.notification_preview.clone(),
        taskbar_flash,
        sound_current_channel_message: sound_current,
    };

    let is_active_channel = rt_active_ch.as_deref() == Some(channel_id);
    let mut unread_changed = false;

    for msg in messages {
        let is_fresh = fresh_ids.contains(&msg.id);
        let is_unlocked = unlocked_set.contains(msg.id.as_str());
        if !is_fresh && !is_unlocked {
            continue;
        }
        if msg.deleted_at.is_some()
            || is_locked_or_local_status(&msg.status)
            || msg.sender_id == self_id_str
        {
            continue;
        }
        if !from_realtime && !is_unlocked && msg.created_at < app_started_at - 120 {
            continue;
        }

        // Dedup by message ID ONLY AFTER verifying it is decrypted (not locked).
        {
            let mut rt = runtime().write().await;
            if !rt.mark_notified(&msg.id) {
                continue;
            }
        }

        let reply_to_own = msg
            .reply_to_id
            .as_deref()
            .and_then(|rid| reply_owners.get(rid).copied())
            .unwrap_or(false);
        // Normal DMs keep `is_mention = false` unless they genuinely `@mention` or
        // reply to our message, so they appear under Tümü instead of Bahsetmeler.
        let is_mention = is_mention_or_reply(
            msg.content.as_deref(),
            &identity.username,
            &identity.display_name,
            reply_to_own,
        );

        let ctx = NotifyContext {
            is_active_channel,
            window_focused: rt_focused,
            window_visible: rt_visible,
            chat_at_bottom: rt_bottom,
            is_dm,
            is_mention,
            is_muted,
            is_dnd_active,
            is_self: false,
            is_deleted: false,
            is_locked_or_local: false,
        };
        let decision = evaluate_notify_decision(&settings_snap, &ctx);

        if decision.count_unread {
            let db = state.db.read().await;
            if let Ok((unread_count, mention_count)) = db.increment_unread(&channel_uuid, is_mention)
            {
                unread_changed = true;
                let _ = state.app.emit(
                    "veilanon:channel-unread-updated",
                    ChannelUnreadSnapshotEvent {
                        channel_id: channel_id.to_string(),
                        unread_count,
                        mention_count,
                        mentioned: mention_count > 0,
                        last_message_id: Some(msg.id.clone()),
                    },
                );
            }
        }

        let sender_name = msg
            .sender_name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| channel_name.clone());
        let (os_title, body) = format_notification_display(
            msg,
            &sender_name,
            &channel_name,
            is_dm,
            &settings_snap.notification_preview,
        );
        let kind = if is_dm {
            "dm"
        } else if is_mention {
            "mention"
        } else {
            "message"
        };

        let mut os_notified = false;
        if decision.notify_os {
            let mut builder = state
                .app
                .notification()
                .builder()
                .title(&os_title)
                .body(&body)
                .extra("channelId", channel_id);
            if let Some(ref sid) = space_id {
                builder = builder.extra("spaceId", sid.as_str());
            }
            if builder.show().is_ok() {
                os_notified = true;
                let mut rt = runtime().write().await;
                rt.last_notification_target = Some(NotificationTarget {
                    space_id: space_id.clone(),
                    channel_id: channel_id.to_string(),
                });
            }
        }

        if decision.flash_taskbar {
            if let Some(window) = state.app.get_webview_window("main") {
                let _ = window.request_user_attention(Some(UserAttentionType::Informational));
            }
        }

        let _ = state.app.emit(
            "veilanon:incoming-notification",
            IncomingNotificationEvent {
                id: msg.id.clone(),
                kind: kind.to_string(),
                channel_id: channel_id.to_string(),
                space_id: space_id.clone(),
                space_name: space_name.clone(),
                channel_name: channel_name.clone(),
                sender_id: msg.sender_id.clone(),
                sender_name,
                sender_avatar_hash: msg.sender_avatar_hash.clone(),
                body,
                is_mention,
                is_dm,
                play_web_audio: decision.play_web_audio,
                os_notified,
                is_muted,
                record_in_center: decision.count_unread,
                timestamp: msg.created_at,
            },
        );
    }

    if unread_changed {
        refresh_tray_badge_inner(state).await;
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationUiStateInput {
    pub active_channel_id: Option<String>,
    pub chat_at_bottom: Option<bool>,
    pub muted_channels: Option<Vec<String>>,
    pub muted_spaces: Option<Vec<String>>,
    pub taskbar_flash: Option<bool>,
    pub unread_badge_enabled: Option<bool>,
    pub sound_current_channel_message: Option<bool>,
}

#[tauri::command]
pub async fn set_notification_ui_state(
    input: NotificationUiStateInput,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let mut badge_dirty = false;
    {
        let mut rt = runtime().write().await;
        rt.active_channel_id = input.active_channel_id;
        if let Some(bottom) = input.chat_at_bottom {
            rt.chat_at_bottom = bottom;
        }
        if let Some(muted) = input.muted_channels {
            rt.muted_channels = muted.into_iter().collect();
            badge_dirty = true;
        }
        if let Some(muted_sp) = input.muted_spaces {
            rt.muted_spaces = muted_sp.into_iter().collect();
            badge_dirty = true;
        }
        if let Some(flash) = input.taskbar_flash {
            rt.taskbar_flash = flash;
        }
        if let Some(badge) = input.unread_badge_enabled {
            rt.unread_badge_enabled = badge;
            badge_dirty = true;
        }
        if let Some(current_sound) = input.sound_current_channel_message {
            rt.sound_current_channel_message = current_sound;
        }
    }
    if badge_dirty {
        refresh_tray_badge_inner(&state).await;
    }
    Ok(())
}

#[tauri::command]
pub async fn refresh_tray_badge(state: State<'_, AppState>) -> Result<(), VeilError> {
    refresh_tray_badge_inner(&state).await;
    Ok(())
}

#[tauri::command]
pub async fn consume_last_notification_target() -> Result<Option<NotificationTarget>, VeilError> {
    Ok(take_last_notification_target().await)
}

#[tauri::command]
pub async fn send_test_notification(state: State<'_, AppState>) -> Result<(), VeilError> {
    state
        .app
        .notification()
        .builder()
        .title("Velavox — Test Bildirimi")
        .body("Masaüstü ve sesli bildirimler sorunsuz çalışıyor.")
        .show()
        .map_err(|e| VeilError::InvalidInput(format!("Notification failed: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_settings() -> NotifySettingsSnapshot {
        NotifySettingsSnapshot {
            desktop_notifications: true,
            notification_sound: true,
            mention_only: false,
            dnd_suppress_notifications: true,
            notification_preview: NotificationPreview::Full,
            taskbar_flash: true,
            sound_current_channel_message: false,
        }
    }

    #[test]
    fn mention_and_reply_detection_handles_boundaries_and_self_reply() {
        assert!(is_mention_or_reply(Some("Selam @everyone"), "alice", "AliceDev", false));
        assert!(is_mention_or_reply(Some("@here kontrol"), "alice", "AliceDev", false));
        assert!(is_mention_or_reply(Some("Hey @Alice!"), "alice", "AliceDev", false));
        assert!(is_mention_or_reply(Some("bak @AliceDev?"), "alice", "AliceDev", false));
        assert!(!is_mention_or_reply(Some("hey @alicexyz"), "alice", "AliceDev", false));
        assert!(!is_mention_or_reply(Some("email test@example.com"), "alice", "AliceDev", false));
        assert!(is_mention_or_reply(Some("tamamdır"), "alice", "AliceDev", true));
        assert!(!is_mention_or_reply(None, "alice", "AliceDev", false));
    }

    #[test]
    fn locked_messages_never_notify_or_mark_dedup() {
        let mut rt = NotificationRuntime::default();
        let settings = default_settings();
        let decision = evaluate_notify_decision(
            &settings,
            &NotifyContext {
                is_active_channel: false,
                window_focused: false,
                window_visible: true,
                chat_at_bottom: true,
                is_dm: true,
                is_mention: true,
                is_muted: false,
                is_dnd_active: false,
                is_self: false,
                is_deleted: false,
                is_locked_or_local: true,
            },
        );
        assert_eq!(
            decision,
            NotifyDecision {
                count_unread: false,
                notify_os: false,
                play_web_audio: false,
                flash_taskbar: false,
            }
        );
        assert!(!rt.has_notified("msg-locked-1"));
        assert!(rt.mark_notified("msg-locked-1"));
        assert!(!rt.mark_notified("msg-locked-1"));
    }

    #[test]
    fn dedup_prevents_double_notification_for_same_message_id() {
        let mut rt = NotificationRuntime::default();
        assert!(rt.mark_notified("m1"));
        assert!(!rt.mark_notified("m1"), "duplicate message ID must be ignored");
        for idx in 0..MAX_NOTIFIED_IDS + 5 {
            assert!(rt.mark_notified(&format!("bulk-{idx}")));
        }
        assert!(!rt.has_notified("m1"), "bounded ring buffer evicts oldest entries");
    }

    #[test]
    fn muted_channel_suppresses_normal_but_allows_mentions() {
        let settings = default_settings();
        let normal_muted = evaluate_notify_decision(
            &settings,
            &NotifyContext {
                is_active_channel: false,
                window_focused: false,
                window_visible: true,
                chat_at_bottom: true,
                is_dm: false,
                is_mention: false,
                is_muted: true,
                is_dnd_active: false,
                is_self: false,
                is_deleted: false,
                is_locked_or_local: false,
            },
        );
        assert!(normal_muted.count_unread);
        assert!(!normal_muted.notify_os);
        assert!(!normal_muted.play_web_audio);
        assert!(!normal_muted.flash_taskbar);

        let mention_muted = evaluate_notify_decision(
            &settings,
            &NotifyContext {
                is_active_channel: false,
                window_focused: false,
                window_visible: true,
                chat_at_bottom: true,
                is_dm: false,
                is_mention: true,
                is_muted: true,
                is_dnd_active: false,
                is_self: false,
                is_deleted: false,
                is_locked_or_local: false,
            },
        );
        assert!(mention_muted.notify_os);
        assert!(mention_muted.play_web_audio);
        assert!(mention_muted.flash_taskbar);
    }

    #[test]
    fn tray_hidden_uses_os_toast_without_web_audio() {
        let settings = default_settings();
        let hidden = evaluate_notify_decision(
            &settings,
            &NotifyContext {
                is_active_channel: true,
                window_focused: false,
                window_visible: false,
                chat_at_bottom: true,
                is_dm: true,
                is_mention: true,
                is_muted: false,
                is_dnd_active: false,
                is_self: false,
                is_deleted: false,
                is_locked_or_local: false,
            },
        );
        assert!(hidden.count_unread);
        assert!(hidden.notify_os, "hidden tray window must fire OS toast");
        assert!(
            !hidden.play_web_audio,
            "hidden tray window disables Web Audio so OS native chime plays cleanly without double sound"
        );
        assert!(!hidden.flash_taskbar);
    }

    #[test]
    fn active_focused_bottom_channel_skips_unread_and_os_toast() {
        let mut settings = default_settings();
        let base_ctx = NotifyContext {
            is_active_channel: true,
            window_focused: true,
            window_visible: true,
            chat_at_bottom: true,
            is_dm: true,
            is_mention: true,
            is_muted: false,
            is_dnd_active: false,
            is_self: false,
            is_deleted: false,
            is_locked_or_local: false,
        };
        assert_eq!(
            evaluate_notify_decision(&settings, &base_ctx),
            NotifyDecision {
                count_unread: false,
                notify_os: false,
                play_web_audio: false,
                flash_taskbar: false,
            }
        );

        settings.sound_current_channel_message = true;
        assert!(evaluate_notify_decision(&settings, &base_ctx).play_web_audio);

        // When scrolled up while focused, unread & toast activate so user isn't misled.
        let scrolled_up = NotifyContext {
            chat_at_bottom: false,
            ..base_ctx
        };
        let d = evaluate_notify_decision(&settings, &scrolled_up);
        assert!(d.count_unread);
        assert!(d.notify_os);
    }

    #[test]
    fn format_channel_label_strips_duplicate_hash() {
        assert_eq!(format_channel_label("duyuru"), "#duyuru");
        assert_eq!(format_channel_label("#duyuru"), "#duyuru");
        assert_eq!(format_channel_label("## 💬genel"), "#💬genel");
        assert_eq!(format_channel_label("   "), "#kanal");
    }

    #[test]
    fn embed_preview_extracts_title_description_and_respects_privacy() {
        let base_msg = MessageResponse {
            id: "m1".into(),
            channel_id: "c1".into(),
            sender_id: "bot".into(),
            sender_name: Some("LD BOT".into()),
            sender_avatar_hash: None,
            sender_role_color: None,
            author_is_bot: true,
            sender_total_game_seconds: 0,
            sender_total_music_seconds: 0,
            sender_show_activity_badges: false,
            sender_unique_games_count: 0,
            sender_unique_artists_count: 0,
            content: Some("  ".into()),
            embed: Some(serde_json::json!([{
                "title": "Yeni Duyuru",
                "description": "Sunucu bakimi tamamlandi."
            }])),
            components: None,
            message_type: "text".into(),
            status: "sent".into(),
            reply_to_id: None,
            pinned: false,
            reactions: Vec::new(),
            attachments: Vec::new(),
            edited_at: None,
            created_at: 100,
            deleted_at: None,
            disappears_at: None,
        };
        let (title, body) = format_notification_display(
            &base_msg,
            "LD BOT",
            "#duyuru",
            false,
            &NotificationPreview::Full,
        );
        assert_eq!(title, "LD BOT (#duyuru)");
        assert_eq!(body, "Yeni Duyuru — Sunucu bakimi tamamlandi.");

        let field_msg = MessageResponse {
            id: "m2".into(),
            channel_id: "c1".into(),
            sender_id: "bot".into(),
            sender_name: Some("LD BOT".into()),
            sender_avatar_hash: None,
            sender_role_color: None,
            author_is_bot: true,
            sender_total_game_seconds: 0,
            sender_total_music_seconds: 0,
            sender_show_activity_badges: false,
            sender_unique_games_count: 0,
            sender_unique_artists_count: 0,
            content: None,
            embed: Some(serde_json::json!({
                "fields": [{ "name": "Durum", "value": "Aktif" }]
            })),
            components: None,
            message_type: "text".into(),
            status: "sent".into(),
            reply_to_id: None,
            pinned: false,
            reactions: Vec::new(),
            attachments: Vec::new(),
            edited_at: None,
            created_at: 101,
            deleted_at: None,
            disappears_at: None,
        };
        let (_, field_body) = format_notification_display(
            &field_msg,
            "LD BOT",
            "duyuru",
            false,
            &NotificationPreview::Full,
        );
        assert_eq!(field_body, "Durum: Aktif");

        let (sender_title, sender_body) = format_notification_display(
            &base_msg,
            "LD BOT",
            "duyuru",
            false,
            &NotificationPreview::Sender,
        );
        assert_eq!(sender_title, "LD BOT (#duyuru)");
        assert_eq!(sender_body, "Yeni mesaj");

        let (hidden_title, hidden_body) = format_notification_display(
            &base_msg,
            "LD BOT",
            "duyuru",
            false,
            &NotificationPreview::None,
        );
        assert_eq!(hidden_title, "Velavox");
        assert_eq!(hidden_body, "Yeni bildirim");
    }

    #[test]
    fn dm_without_mention_stays_non_mention_while_mention_only_allows_dms() {
        let mut settings = default_settings();
        settings.mention_only = true;
        let is_mention = is_mention_or_reply(Some("Selam naber"), "alice", "AliceDev", false);
        assert!(!is_mention, "plain DM text must not be flagged as mention");

        let dm_decision = evaluate_notify_decision(
            &settings,
            &NotifyContext {
                is_active_channel: false,
                window_focused: false,
                window_visible: true,
                chat_at_bottom: true,
                is_dm: true,
                is_mention,
                is_muted: false,
                is_dnd_active: false,
                is_self: false,
                is_deleted: false,
                is_locked_or_local: false,
            },
        );
        assert!(dm_decision.count_unread);
        assert!(dm_decision.notify_os, "mention_only still permits DMs");
    }

    #[tokio::test]
    async fn retry_async_backoff_recovers_after_transient_failures_and_gives_up_cleanly() {
        let mut attempts = 0usize;
        let ok = retry_async_backoff(&[1, 1], || {
            attempts += 1;
            let n = attempts;
            async move {
                if n < 3 {
                    Err("transient")
                } else {
                    Ok("synced")
                }
            }
        })
        .await;
        assert_eq!(ok, Ok("synced"));
        assert_eq!(attempts, 3);

        let mut fail_attempts = 0usize;
        let failed: Result<(), &'static str> = retry_async_backoff(&[1, 1], || {
            fail_attempts += 1;
            async move { Err("still offline") }
        })
        .await;
        assert_eq!(failed, Err("still offline"));
        assert_eq!(fail_attempts, 3);
    }
}
