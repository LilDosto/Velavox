//! Space (community), channel, role, invite and member IPC commands
//! 
//! Local-first: every mutation is persisted locally before any network sync.
//! Supabase sync is best-effort — network failures never fail the command.

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use std::time::Instant;
use tracing::{info, warn};

use crate::db::channels::{
    permissions_from_value, permissions_to_value, BanRow, ChannelRow, InviteRow, JoinBundle,
    JoinChannel, JoinRole, JoinSpace, MemberRow, RemoteChannel, RoleRow, SpaceRow,
};
use crate::error::{VeilError, VeilResult};
use crate::models::channel::ChannelType;
use crate::models::space::Permissions;
use crate::state::AppState;
use crate::config;
use tauri::{Emitter, Manager, State};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;

// ── IPC shapes ──────────────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceInfo {
    pub id: String,
    pub name: String,
    pub icon_hash: Option<String>,
    pub owner_id: String,
    pub member_count: u32,
    pub is_owner: bool,
    pub my_roles: Vec<String>,
    pub banner_hash: Option<String>,
    pub description: Option<String>,
    pub custom_link: Option<String>,
    pub is_public: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelInfo {
    pub id: String,
    pub space_id: Option<String>,
    pub name: String,
    pub channel_type: String,
    pub position: i32,
    pub is_nsfw: bool,
    pub is_e2ee: bool,
    pub unread_count: u32,
    pub mentioned: bool,
    pub mention_count: u32,
    pub last_message_id: Option<String>,
    pub last_read_message_id: Option<String>,
    pub last_read_at: i64,
    pub topic: Option<String>,
    pub slow_mode_seconds: u32,
    pub avatar_hash: Option<String>,
    pub peer_id: Option<String>,
    pub online_status: Option<String>,
    #[serde(default)]
    pub permission_overrides: Vec<ChannelOverrideItem>,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct RoleInfo {
    pub id: String,
    pub space_id: String,
    pub name: String,
    pub color: Option<String>,
    pub permissions: Vec<String>,
    pub position: i32,
    pub is_default: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InviteInfo {
    pub id: String,
    pub code: String,
    pub space_id: String,
    pub creator_id: String,
    pub creator_name: Option<String>,
    pub max_uses: Option<u32>,
    pub used_count: u32,
    pub uses: u32,
    pub expires_at: Option<i64>,
    pub created_at: i64,
    pub url: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemberInfo {
    pub user_id: String,
    pub username: String,
    pub display_name: String,
    pub avatar_hash: Option<String>,
    pub profile_gradient: Option<String>,
    pub role_ids: Vec<String>,
    pub online_status: String,
    /// Bot platform account — MemberList renders the BOT badge from `isBot`.
    pub is_bot: bool,
    pub timeout_until: Option<i64>,
    pub total_game_seconds: i64,
    pub total_music_seconds: i64,
    pub show_activity_badges: bool,
    pub unique_games_count: i64,
    pub unique_artists_count: i64,
}

// ── Inputs (Tauri maps camelCase JS keys onto these snake_case fields) ───────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceCreateInput {
    pub name: String,
    pub icon_hash: Option<String>,
    pub is_public: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceUpdateInput {
    pub id: String,
    pub name: Option<String>,
    pub icon_hash: Option<String>,
    pub banner_hash: Option<String>,
    pub description: Option<String>,
    pub clear_icon: Option<bool>,
    pub clear_banner: Option<bool>,
    pub is_public: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceTransferOwnershipInput {
    pub space_id: String,
    pub new_owner_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelCreateInput {
    pub space_id: String,
    pub name: String,
    pub channel_type: String,
    pub position: Option<i32>,
    /// Legacy optional field — ignored; all channels are always E2EE.
    #[allow(dead_code)]
    pub e2ee: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelUpdateInput {
    pub id: String,
    pub name: Option<String>,
    pub position: Option<i32>,
    pub topic: Option<String>,
    pub slow_mode_seconds: Option<i32>,
    pub is_nsfw: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelsReorderInput {
    pub space_id: String,
    pub channel_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleCreateInput {
    pub space_id: String,
    pub name: String,
    pub color: Option<String>,
    pub permissions: Vec<String>,
    pub position: Option<i32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleUpdateInput {
    pub id: String,
    pub name: Option<String>,
    pub color: Option<String>,
    pub permissions: Option<Vec<String>>,
    pub position: Option<i32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RolesReorderInput {
    pub space_id: String,
    pub role_ids: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ChannelOverrideItem {
    pub target_id: String,
    pub target_type: String, // "role" | "member"
    pub allow: Vec<String>,
    pub deny: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelOverridesInput {
    pub channel_id: String,
    pub overrides: Vec<ChannelOverrideItem>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InviteCreateInput {
    pub space_id: String,
    pub max_uses: Option<u32>,
    pub expires_in_seconds: Option<i64>,
    pub expires_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemberUpdateInput {
    pub space_id: String,
    pub user_id: String,
    pub role_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BanInput {
    pub space_id: String,
    pub user_id: String,
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeoutInput {
    pub space_id: String,
    pub user_id: String,
    /// Unix saniye; 0 veya geçmiş bir değer susturmayı kaldırır.
    pub until: Option<i64>,
}

// ── Mapping helpers ─────────────────────────────────────────────────────────

fn to_space_info(row: &SpaceRow) -> SpaceInfo {
    SpaceInfo {
        id: row.id.to_string(),
        name: row.name.clone(),
        icon_hash: row.icon_hash.clone(),
        owner_id: row.owner_id.to_string(),
        member_count: row.member_count,
        is_owner: row.is_owner,
        my_roles: row.my_roles.iter().map(|r| r.to_string()).collect(),
        banner_hash: row.banner_hash.clone(),
        description: row.description.clone(),
        custom_link: row.custom_link.clone(),
        is_public: row.is_public,
    }
}

pub(crate) fn to_channel_info(row: &ChannelRow) -> ChannelInfo {
    to_channel_info_with_key(row, None)
}

pub(crate) fn to_channel_info_with_key(row: &ChannelRow, db_key: Option<&[u8; 32]>) -> ChannelInfo {
    let topic = match (&row.topic_ciphertext, db_key) {
        (Some(stored), Some(key)) => stored
            .split_once('.')
            .and_then(|(nonce, ct)| crate::db::cipher::decrypt(key, ct, nonce).ok())
            .and_then(|bytes| String::from_utf8(bytes).ok()),
        _ => None,
    };
    let permission_overrides = row
        .permission_overrides
        .iter()
        .map(|ov| ChannelOverrideItem {
            target_id: ov.target_id.to_string(),
            target_type: match ov.target_type {
                crate::models::channel::OverrideTarget::Role => "role".to_string(),
                crate::models::channel::OverrideTarget::Member => "member".to_string(),
            },
            allow: ov.allow.enabled_ids(),
            deny: ov.deny.enabled_ids(),
        })
        .collect();
    ChannelInfo {
        id: row.id.to_string(),
        space_id: row.space_id.map(|s| s.to_string()),
        name: row.name.clone(),
        channel_type: row.channel_type.clone(),
        position: row.position,
        is_nsfw: row.is_nsfw,
        is_e2ee: row.is_e2ee,
        unread_count: row.unread_count,
        mentioned: row.mentioned,
        mention_count: row.mention_count,
        last_message_id: row.last_message_id.map(|s| s.to_string()),
        last_read_message_id: row.last_read_message_id.map(|s| s.to_string()),
        last_read_at: row.last_read_at,
        topic,
        slow_mode_seconds: row.slow_mode_seconds,
        avatar_hash: None,
        peer_id: None,
        online_status: None,
        permission_overrides,
    }
}

fn to_role_info(row: &RoleRow) -> RoleInfo {
    RoleInfo {
        id: row.id.to_string(),
        space_id: row.space_id.to_string(),
        name: row.name.clone(),
        color: row.color.clone(),
        permissions: row.permissions.enabled_ids(),
        position: row.position,
        is_default: row.is_default,
    }
}

fn to_invite_info(row: &InviteRow) -> InviteInfo {
    InviteInfo {
        id: row.id.to_string(),
        code: row.code.clone(),
        space_id: row.space_id.to_string(),
        creator_id: row.creator_id.to_string(),
        creator_name: row.creator_name.clone(),
        max_uses: row.max_uses.filter(|&m| m > 0),
        used_count: row.used_count,
        uses: row.used_count,
        expires_at: row.expires_at.map(|dt| dt.timestamp()),
        created_at: row.created_at.timestamp(),
        url: format!("https://ttmadethat.shop/invite/{}", row.code),
    }
}

fn parse_remote_timestamp(v: &serde_json::Value) -> Option<chrono::DateTime<chrono::Utc>> {
    if let Some(s) = v.as_str() {
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
            return Some(dt.with_timezone(&chrono::Utc));
        }
        if let Ok(ts) = s.parse::<i64>() {
            return chrono::DateTime::from_timestamp(ts, 0);
        }
    } else if let Some(ts) = v.as_i64() {
        return chrono::DateTime::from_timestamp(ts, 0);
    }
    None
}

fn to_member_info(row: &MemberRow, viewer_id: Option<&Uuid>) -> MemberInfo {
    let now = chrono::Utc::now().timestamp();
    let is_self = viewer_id.map(|v| *v == row.user_id).unwrap_or(false);
    let expose_totals = !row.is_bot && (is_self || row.show_activity_badges);
    MemberInfo {
        user_id: row.user_id.to_string(),
        username: row.username.clone(),
        display_name: row.display_name.clone(),
        avatar_hash: row.avatar_hash.clone(),
        profile_gradient: row.profile_gradient.clone(),
        role_ids: row.role_ids.iter().map(|r| r.to_string()).collect(),
        // Bots have no presence heartbeat — they are online whenever installed.
        online_status: if row.is_bot {
            "online".to_string()
        } else {
            row.online_status.clone()
        },
        is_bot: row.is_bot,
        timeout_until: row.timeout_until.filter(|u| *u > now),
        total_game_seconds: if expose_totals { row.total_game_seconds.max(0) } else { 0 },
        total_music_seconds: if expose_totals { row.total_music_seconds.max(0) } else { 0 },
        show_activity_badges: !row.is_bot && row.show_activity_badges,
        unique_games_count: if expose_totals { row.unique_games_count.max(0) } else { 0 },
        unique_artists_count: if expose_totals { row.unique_artists_count.max(0) } else { 0 },
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BanInfo {
    pub user_id: String,
    pub username: String,
    pub display_name: String,
    pub banned_by: String,
    pub reason: Option<String>,
    pub created_at: i64,
}

fn to_ban_info(row: &BanRow) -> BanInfo {
    BanInfo {
        user_id: row.user_id.to_string(),
        username: row.username.clone(),
        display_name: row.display_name.clone(),
        banned_by: row.banned_by.to_string(),
        reason: row.reason.clone(),
        created_at: row.created_at.timestamp(),
    }
}

/// Discord-exact 5-step channel/space permission resolution using local SQLite state.
pub(crate) fn effective_channel_permissions(
    db: &crate::db::Database,
    space_id: &Uuid,
    channel_id: Option<&Uuid>,
    user_id: &Uuid,
    db_key: Option<&[u8; 32]>,
) -> VeilResult<Permissions> {
    let space = db
        .get_space(space_id)?
        .ok_or(VeilError::InvalidInput("Space not found".into()))?;
    let is_owner = space.owner_id == *user_id;
    if is_owner {
        return Ok(Permissions::all());
    }

    let members = db.list_space_members(space_id)?;
    let Some(member) = members.into_iter().find(|m| m.user_id == *user_id) else {
        return Ok(Permissions::default());
    };

    let now_sec = chrono::Utc::now().timestamp();
    let is_timed_out = member.timeout_until.is_some_and(|until| until > now_sec);

    let role_rows = db.list_roles(space_id)?;
    let all_roles: Vec<crate::models::space::Role> = role_rows
        .into_iter()
        .map(|r| crate::models::space::Role {
            id: r.id,
            space_id: r.space_id,
            name: r.name,
            color: r.color,
            permissions: r.permissions,
            position: r.position,
            is_default: r.is_default,
        })
        .collect();

    let overrides = if let Some(cid) = channel_id {
        db.get_channel(cid, db_key)?
            .map(|c| c.permission_overrides)
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    Ok(crate::models::space::resolve_channel_permissions(
        false,
        space_id,
        user_id,
        &member.role_ids,
        &all_roles,
        &overrides,
        is_timed_out,
    ))
}

/// Moderasyon yetkisi: sahip veya ilgili izne sahip bir rol üyesi (Administrator dahil).
pub(crate) fn can_moderate(
    db: &crate::db::Database,
    space_id: &Uuid,
    user_id: &Uuid,
    permission: &str,
) -> VeilResult<bool> {
    let perms = effective_channel_permissions(db, space_id, None, user_id, None)?;
    Ok(perms.has(permission))
}

/// Kullanıcının sunucudaki en yüksek rol seviyesini döndürür.
/// Sunucu sahibi için i32::MAX döner.
fn get_user_highest_role_position(
    db: &crate::db::Database,
    space_id: &Uuid,
    user_id: &Uuid,
) -> VeilResult<i32> {
    let space = db.get_space(space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;
    if space.owner_id == *user_id {
        return Ok(i32::MAX);
    }
    let member = db.list_space_members(space_id)?
        .into_iter()
        .find(|m| m.user_id == *user_id);
    let Some(member) = member else { return Ok(0) };
    let roles = db.list_roles(space_id)?;
    let mut highest = 0;
    for role in roles {
        if member.role_ids.contains(&role.id) && role.position > highest {
            highest = role.position;
        }
    }
    Ok(highest)
}

/// Hiyerarşik moderasyon kontrolü:
/// Çağıran üye hedef üyeyi atabilir / susturabilir / yasaklayabilir / rolünü değiştirebilir mi?
pub(crate) fn can_moderate_target(
    db: &crate::db::Database,
    space_id: &Uuid,
    caller_id: &Uuid,
    target_id: &Uuid,
    required_permission: &str,
) -> VeilResult<bool> {
    let space = db.get_space(space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;
    if *caller_id == *target_id {
        return Ok(false); // Kendi kendini atamaz/yasaklayamaz
    }
    if space.owner_id == *target_id {
        return Ok(false); // Sahibe hiçbir işlem yapılamaz
    }
    if space.owner_id == *caller_id {
        return Ok(true); // Sahip herkesi yönetebilir
    }
    if !can_moderate(db, space_id, caller_id, required_permission)? {
        return Ok(false);
    }
    let members = db.list_space_members(space_id)?;
    let caller_roles = members
        .iter()
        .find(|m| m.user_id == *caller_id)
        .map(|m| m.role_ids.clone())
        .unwrap_or_default();
    let target_roles = members
        .iter()
        .find(|m| m.user_id == *target_id)
        .map(|m| m.role_ids.clone())
        .unwrap_or_default();
    let all_roles: Vec<crate::models::space::Role> = db
        .list_roles(space_id)?
        .into_iter()
        .map(|r| crate::models::space::Role {
            id: r.id,
            space_id: r.space_id,
            name: r.name,
            color: r.color,
            permissions: r.permissions,
            position: r.position,
            is_default: r.is_default,
        })
        .collect();
    Ok(crate::models::space::can_actor_outrank(
        space.owner_id == *caller_id,
        space.owner_id == *target_id,
        &caller_roles,
        &target_roles,
        &all_roles,
    ))
}

/// Rol yönetimi hiyerarşi kontrolü:
/// Çağıran kişi belirli pozisyondaki bir rolü düzenleyebilir / silebilir / oluşturabilir mi?
fn can_manage_role_position(
    db: &crate::db::Database,
    space_id: &Uuid,
    caller_id: &Uuid,
    target_role_position: i32,
) -> VeilResult<bool> {
    let space = db.get_space(space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;
    if space.owner_id == *caller_id {
        return Ok(true);
    }
    if !can_moderate(db, space_id, caller_id, "manage_roles")? {
        return Ok(false);
    }
    let caller_rank = get_user_highest_role_position(db, space_id, caller_id)?;
    Ok(caller_rank > target_role_position)
}

fn parse_space_id(s: &str) -> VeilResult<Uuid> {
    Uuid::parse_str(s).map_err(|_| VeilError::InvalidInput("Invalid space ID".into()))
}

fn parse_channel_id(s: &str) -> VeilResult<Uuid> {
    Uuid::parse_str(s).map_err(|_| VeilError::InvalidInput("Invalid channel ID".into()))
}

/// Strict charset guard for PostgREST-interpolated invite codes / vanity links.
/// Blocks PostgREST filter injection characters (`,`, `.`, `&`, `=`, `(`, `)`, `*`, `%`).
pub(crate) fn validate_invite_or_link_token(raw: &str) -> VeilResult<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(VeilError::InvalidInput("Geçersiz davet kodu veya bağlantı".into()));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(VeilError::InvalidInput("Geçersiz davet kodu karakteri".into()));
    }
    Ok(trimmed)
}

/// Percent-encode a validated filter value before interpolating into a PostgREST query string.
pub(crate) fn encode_postgrest_value(raw: &str) -> String {
    url::form_urlencoded::byte_serialize(raw.as_bytes()).collect()
}

fn parse_channel_type(s: &str) -> VeilResult<ChannelType> {
    match s {
        "text" => Ok(ChannelType::Text),
        "voice" => Ok(ChannelType::Voice),
        "announcement" => Ok(ChannelType::Announcement),
        "forum" => Ok(ChannelType::Forum),
        "category" => Ok(ChannelType::Category),
        _ => Err(VeilError::InvalidInput("Invalid channel type".into())),
    }
}

/// Best-effort Supabase push — never fails the command; skipped entirely when
/// the Supabase URL env var is not configured.
async fn best_effort_insert(state: &AppState, table: &str, payload: serde_json::Value) {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return;
    }
    // Supabase columns are NOT NULL with defaults; a JSON null from an
    // Option<T> would be rejected with 400. Drop nulls so the DB default
    // ('' / 0 / false) applies instead.
    let payload = match payload {
        serde_json::Value::Object(map) => {
            let cleaned: serde_json::Map<String, serde_json::Value> = map
                .into_iter()
                .filter(|(_, v)| !v.is_null())
                .collect();
            serde_json::Value::Object(cleaned)
        }
        other => other,
    };
    super::auth::ensure_supabase_session(state).await;
    // Plain insert, not upsert: PostgREST `on_conflict` + RLS rejects
    // rows where the conflict column differs from auth.uid() (403) —
    // e.g. spaces.id vs owner_id. Clients always mint fresh UUIDs, so
    // the 409 collision window is effectively zero.
    let api = state.network.read().await.api_snapshot();
    let first = api.insert(table, &payload).await;
    if matches!(&first, Err(VeilError::Unauthenticated | VeilError::PermissionDenied))
        && super::auth::force_refresh_supabase_session(state).await
    {
        let api = state.network.read().await.api_snapshot();
        let _ = api.insert(table, &payload).await;
    }
}

/// Best-effort Supabase update — never fails the command.
async fn best_effort_update(state: &AppState, table: &str, payload: &serde_json::Value, filter: &str) {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return;
    }
    super::auth::ensure_supabase_session(state).await;
    let api = state.network.read().await.api_snapshot();
    let first = api.update(table, filter, payload).await;
    if matches!(&first, Err(VeilError::Unauthenticated | VeilError::PermissionDenied))
        && super::auth::force_refresh_supabase_session(state).await
    {
        let api = state.network.read().await.api_snapshot();
        let _ = api.update(table, filter, payload).await;
    }
}

/// Best-effort Supabase delete — never fails the command.
async fn best_effort_delete(state: &AppState, table: &str, filter: &str) {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return;
    }
    super::auth::ensure_supabase_session(state).await;
    let api = state.network.read().await.api_snapshot();
    let first = api.delete(table, filter).await;
    if matches!(&first, Err(VeilError::Unauthenticated | VeilError::PermissionDenied))
        && super::auth::force_refresh_supabase_session(state).await
    {
        let api = state.network.read().await.api_snapshot();
        let _ = api.delete(table, filter).await;
    }
}

// ── Remote channel/role reconciliation ─────────────────────────────────────

/// PostgREST caps a select at 500 rows. A page shorter than the cap is
/// provably complete; a full page is treated as possibly truncated, so a
/// reconciliation never deletes local rows from it.
const REMOTE_PAGE_LIMIT: u32 = 500;

const BANNED_JOIN_MESSAGE: &str =
    "Bu topluluktan yasaklandınız. Yasak kaldırılmadan topluluğa katılamazsınız.";

/// One reconciled page of remote channels plus whether the page is complete.
struct RemoteChannelPage {
    channels: Vec<RemoteChannel>,
    complete: bool,
}

fn remote_channel_from_value(ch: &serde_json::Value) -> Option<RemoteChannel> {
    let id = Uuid::parse_str(ch.get("id")?.as_str()?).ok()?;
    let permission_overrides = ch
        .get("permission_overrides")
        .and_then(|v| {
            serde_json::from_value::<Vec<crate::models::channel::PermissionOverride>>(v.clone()).ok()
        })
        .and_then(|ovs| serde_json::to_string(&ovs).ok());
    Some(RemoteChannel {
        id,
        name: ch.get("name").and_then(|v| v.as_str()).map(str::to_string),
        // Keep the remote channel type faithfully: mapping every unknown type
        // to `text` turned categories (and forum/announcement channels) into
        // text on every sync.
        channel_type: ch
            .get("channel_type")
            .and_then(|v| v.as_str())
            .map(|s| ChannelType::from_db_string(s).to_db_string()),
        position: ch.get("position").and_then(|v| v.as_i64()).map(|n| n as i32),
        is_nsfw: ch.get("is_nsfw").and_then(|v| v.as_bool()),
        is_e2ee: ch.get("is_e2ee").and_then(|v| v.as_bool()),
        topic: ch.get("topic").and_then(|v| v.as_str()).map(str::to_string),
        slow_mode_seconds: ch.get("slow_mode_seconds").and_then(|v| v.as_i64()).map(|n| n as i32),
        permission_overrides,
    })
}

/// Fetch a space's channels. `None` means the fetch did not succeed (offline,
/// auth error, …) and the caller must leave local rows untouched.
async fn fetch_remote_channels(state: &AppState, space_id: Uuid) -> Option<RemoteChannelPage> {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return None;
    }
    let filter = format!(
        "space_id=eq.{}&select=id,name,channel_type,position,is_nsfw,is_e2ee,topic,slow_mode_seconds,permission_overrides",
        space_id
    );
    let rows = {
        let api = state.network.read().await.api_snapshot();
        api.select::<serde_json::Value>(
            "channels",
            &filter,
            Some("position.asc"),
            Some(REMOTE_PAGE_LIMIT),
        )
        .await
    };
    match rows {
        Ok(rows) => {
            let parsed: Vec<RemoteChannel> =
                rows.iter().filter_map(remote_channel_from_value).collect();
            // A row that failed to parse means we cannot prove local absence is
            // a remote deletion.
            let complete = rows.len() < REMOTE_PAGE_LIMIT as usize && parsed.len() == rows.len();
            Some(RemoteChannelPage {
                channels: parsed,
                complete,
            })
        }
        Err(e) => {
            warn!("Remote channel fetch failed for space {}: {}", space_id, e);
            None
        }
    }
}

struct RemoteRoleRow {
    id: Uuid,
    name: String,
    color: Option<String>,
    permissions: Permissions,
    position: i32,
}

fn remote_role_from_value(r: &serde_json::Value) -> Option<RemoteRoleRow> {
    Some(RemoteRoleRow {
        id: Uuid::parse_str(r.get("id")?.as_str()?).ok()?,
        name: r.get("name")?.as_str()?.to_string(),
        color: r.get("color").and_then(|v| v.as_str()).map(str::to_string),
        permissions: permissions_from_value(
            r.get("permissions").unwrap_or(&serde_json::Value::Null),
        ),
        position: r.get("position").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
    })
}

async fn fetch_remote_roles(state: &AppState, space_id: Uuid) -> Option<Vec<RemoteRoleRow>> {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return None;
    }
    let filter = format!(
        "space_id=eq.{}&select=id,name,color,permissions,position",
        space_id
    );
    let rows = {
        let api = state.network.read().await.api_snapshot();
        api.select::<serde_json::Value>("roles", &filter, Some("position.asc"), Some(100))
            .await
            .ok()?
    };
    Some(rows.iter().filter_map(remote_role_from_value).collect())
}

/// Maximum pages fetched per paginated batch query (20 * 500 = 10,000 rows).
const MAX_BATCH_PAGES: usize = 20;
/// Maximum `space_id` UUIDs per `space_id=in.(...)` filter to keep PostgREST URLs short.
const BATCH_SPACE_CHUNK_SIZE: usize = 40;

/// Paginate a PostgREST `select` over `space_id=in.(...)` chunks so combined rows
/// across many spaces are never silently truncated at the 500-row PostgREST cap.
/// Returns `Some((rows, complete))` where `complete` is true only when every chunk
/// reached a terminal short page (`page.len() < REMOTE_PAGE_LIMIT`).
async fn select_authenticated_paginated_chunks(
    state: &AppState,
    table: &str,
    space_ids: &[String],
    select_cols: &str,
    order: Option<&str>,
) -> Option<(Vec<serde_json::Value>, bool)> {
    if !config::configured("VEILANON_SUPABASE_URL") || space_ids.is_empty() {
        return None;
    }
    let mut all_rows: Vec<serde_json::Value> = Vec::new();
    let mut all_complete = true;
    for chunk in space_ids.chunks(BATCH_SPACE_CHUNK_SIZE) {
        let base_filter = format!(
            "space_id=in.({})&select={}",
            chunk.join(","),
            select_cols
        );
        let mut offset: usize = 0;
        let mut chunk_complete = false;
        for _ in 0..MAX_BATCH_PAGES {
            let filter = if offset == 0 {
                base_filter.clone()
            } else {
                format!("{}&offset={}", base_filter, offset)
            };
            let page = super::auth::select_authenticated::<serde_json::Value>(
                state,
                table,
                &filter,
                order,
                Some(REMOTE_PAGE_LIMIT),
            )
            .await
            .ok()?;
            let page_len = page.len();
            all_rows.extend(page);
            if page_len < REMOTE_PAGE_LIMIT as usize {
                chunk_complete = true;
                break;
            }
            offset += page_len;
        }
        if !chunk_complete {
            all_complete = false;
        }
    }
    Some((all_rows, all_complete))
}

/// Targeted remote role/owner refresh for a single voice moderation actor & target.
/// Called ONCE from `realtime.rs` when local SQLite fails `authorize_voice_broadcast_event`
/// so newly promoted moderators or unvisited spaces do not suffer false-negative drops.
pub(crate) async fn refresh_actor_space_roles(
    state: &AppState,
    space_id: &Uuid,
    actor_id: &Uuid,
    target_user_id: &Uuid,
) -> bool {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return false;
    }
    let roles_filter = format!(
        "space_id=eq.{}&select=id,name,color,permissions,position",
        space_id
    );
    let space_filter = format!("id=eq.{}&select=id,owner_id", space_id);
    let rm_filter = if actor_id == target_user_id {
        format!("user_id=eq.{}&select=user_id,role_id", actor_id)
    } else {
        format!(
            "user_id=in.({},{})&select=user_id,role_id",
            actor_id, target_user_id
        )
    };

    let fetch = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        tokio::join!(
            super::auth::select_authenticated::<serde_json::Value>(
                state,
                "roles",
                &roles_filter,
                Some("position.asc"),
                Some(REMOTE_PAGE_LIMIT),
            ),
            super::auth::select_authenticated::<serde_json::Value>(
                state,
                "spaces",
                &space_filter,
                None,
                Some(1),
            ),
            super::auth::select_authenticated::<serde_json::Value>(
                state,
                "role_members",
                &rm_filter,
                None,
                Some(REMOTE_PAGE_LIMIT),
            ),
        )
    })
    .await;

    let Ok((roles_res, space_res, rm_res)) = fetch else {
        return false;
    };

    let mut refreshed_any = false;
    let mut space_role_ids: std::collections::HashSet<Uuid> = std::collections::HashSet::new();

    if let Ok(role_rows) = roles_res {
        let parsed: Vec<RemoteRoleRow> = role_rows
            .iter()
            .filter_map(remote_role_from_value)
            .collect();
        let db = state.db.read().await;
        for role in &parsed {
            space_role_ids.insert(role.id);
            let _ = db.upsert_role(
                &role.id,
                space_id,
                &role.name,
                role.color.as_deref(),
                &role.permissions,
                role.position,
            );
        }
        refreshed_any = true;
    } else {
        let db = state.db.read().await;
        if let Ok(local_roles) = db.list_roles(space_id) {
            for r in local_roles {
                space_role_ids.insert(r.id);
            }
        }
    }

    if let Ok(space_rows) = space_res {
        if let Some(owner_id) = space_rows
            .first()
            .and_then(|s| s.get("owner_id"))
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok())
        {
            let db = state.db.read().await;
            let _ = db.execute(
                "UPDATE spaces SET owner_id = ?1 WHERE id = ?2",
                rusqlite::params![owner_id.to_string(), space_id.to_string()],
            );
            let _ = db.add_space_member(space_id, &owner_id);
            let _ = db.set_space_owner(space_id, &owner_id, true);
            refreshed_any = true;
        }
    }

    if let Ok(rm_rows) = rm_res {
        let mut actor_roles: Vec<Uuid> = Vec::new();
        let mut target_roles: Vec<Uuid> = Vec::new();
        for row in &rm_rows {
            let Some(uid) = row
                .get("user_id")
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok())
            else {
                continue;
            };
            let Some(rid) = row
                .get("role_id")
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok())
            else {
                continue;
            };
            if !space_role_ids.contains(&rid) {
                continue;
            }
            if uid == *actor_id {
                actor_roles.push(rid);
            }
            if uid == *target_user_id {
                target_roles.push(rid);
            }
        }
        let db = state.db.read().await;
        let _ = db.update_space_member_roles(space_id, actor_id, &actor_roles);
        if actor_id != target_user_id {
            let _ = db.update_space_member_roles(space_id, target_user_id, &target_roles);
        }
        refreshed_any = true;
    }

    refreshed_any
}

/// Batched channel fetch for multiple spaces with PostgREST pagination so
/// combined channels across spaces never truncate at 500 rows.
async fn fetch_remote_channels_batch(
    state: &AppState,
    space_ids: &[String],
) -> Option<(std::collections::HashMap<Uuid, Vec<RemoteChannel>>, bool)> {
    let (rows, pages_complete) = select_authenticated_paginated_chunks(
        state,
        "channels",
        space_ids,
        "id,space_id,name,channel_type,position,is_nsfw,is_e2ee,topic,slow_mode_seconds,permission_overrides",
        Some("space_id.asc,position.asc,id.asc"),
    )
    .await?;
    let mut grouped: std::collections::HashMap<Uuid, Vec<RemoteChannel>> =
        std::collections::HashMap::new();
    let mut parsed_count = 0usize;
    for r in &rows {
        let Some(sid) = r
            .get("space_id")
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok())
        else {
            continue;
        };
        if let Some(ch) = remote_channel_from_value(r) {
            grouped.entry(sid).or_default().push(ch);
            parsed_count += 1;
        }
    }
    let complete = pages_complete && parsed_count == rows.len();
    Some((grouped, complete))
}

async fn fetch_remote_roles_batch(
    state: &AppState,
    space_ids: &[String],
) -> Option<std::collections::HashMap<Uuid, Vec<RemoteRoleRow>>> {
    let (rows, _) = select_authenticated_paginated_chunks(
        state,
        "roles",
        space_ids,
        "id,space_id,name,color,permissions,position",
        Some("space_id.asc,position.asc,id.asc"),
    )
    .await?;
    let mut grouped: std::collections::HashMap<Uuid, Vec<RemoteRoleRow>> =
        std::collections::HashMap::new();
    for r in &rows {
        let Some(sid) = r
            .get("space_id")
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok())
        else {
            continue;
        };
        if let Some(role) = remote_role_from_value(r) {
            grouped.entry(sid).or_default().push(role);
        }
    }
    Some(grouped)
}

async fn fetch_remote_memberships_batch(
    state: &AppState,
    space_ids: &[String],
) -> Option<std::collections::HashMap<Uuid, Vec<Uuid>>> {
    let (rows, _) = select_authenticated_paginated_chunks(
        state,
        "memberships",
        space_ids,
        "space_id,user_id",
        Some("space_id.asc,user_id.asc"),
    )
    .await?;
    let mut grouped: std::collections::HashMap<Uuid, Vec<Uuid>> =
        std::collections::HashMap::new();
    for m in &rows {
        if let (Some(sid), Some(uid)) = (
            m.get("space_id")
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok()),
            m.get("user_id")
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok()),
        ) {
            grouped.entry(sid).or_default().push(uid);
        }
    }
    Some(grouped)
}

/// Authoritative ban check before a join. The local `banned_members` cache can
/// be stale (or cleared by another device), so a configured control plane is
/// queried too; a match is cached locally and refused. When the remote check
/// cannot be completed we fail closed — otherwise a banned user could bypass
/// the ban simply by going offline.
async fn remote_ban_guard(
    state: &AppState,
    space_id: &Uuid,
    user_id: &Uuid,
) -> Result<(), VeilError> {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return Ok(());
    }
    let filter = format!(
        "space_id=eq.{}&user_id=eq.{}&select=space_id,banned_by,reason",
        space_id, user_id
    );
    let rows = super::auth::select_authenticated::<serde_json::Value>(
        state,
        "bans",
        &filter,
        None,
        Some(1),
    )
    .await;
    match rows {
        Ok(rows) if !rows.is_empty() => {
            let row = &rows[0];
            let banned_by = row
                .get("banned_by")
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok())
                .unwrap_or_else(Uuid::nil);
            let reason = row.get("reason").and_then(|v| v.as_str());
            {
                let db = state.db.read().await;
                let _ = db.ban_member(space_id, user_id, &banned_by, reason);
            }
            Err(VeilError::InvalidInput(BANNED_JOIN_MESSAGE.into()))
        }
        Ok(_) => Ok(()),
        Err(e) => {
            warn!("Remote ban check failed for space {}: {}", space_id, e);
            Err(VeilError::Network(
                "Yasak durumu doğrulanamadığı için katılım durduruldu. Lütfen tekrar dene."
                    .into(),
            ))
        }
    }
}

// ── Spaces ──────────────────────────────────────────────────────────────────

/// Direct banner hash lookup for a single space. The sidebar uses this when
/// a list payload arrives without the optional banner field.
#[tauri::command]
pub async fn space_banner(
    space_id: String,
    state: State<'_, AppState>,
) -> Result<Option<String>, VeilError> {
    let space_id = parse_space_id(&space_id)?;
    let db = state.db.read().await;
    Ok(db.get_space(&space_id)?.and_then(|row| row.banner_hash))
}

#[tauri::command]
pub async fn spaces_list(state: State<'_, AppState>) -> Result<Vec<SpaceInfo>, VeilError> {
    let user_id = {
        let identity = state.get_or_restore_identity().await;
        let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
        identity.id
    };

    // Remote sync: üye olunan veya sahip olunan sunucuları Supabase'den çek.
    if config::configured("VEILANON_SUPABASE_URL") {
        let membership_filter = format!("user_id=eq.{}&select=space_id", user_id);
        let owner_filter = format!("owner_id=eq.{}&select=id", user_id);

        // A failed read must never look like "the server has no spaces", so the
        // two results are kept as Option and both must succeed before deleting.
        let memberships = super::auth::select_authenticated::<serde_json::Value>(
            &state,
            "memberships",
            &membership_filter,
            None,
            Some(1000),
        )
        .await
        .ok();
        let owned = super::auth::select_authenticated::<serde_json::Value>(
            &state,
            "spaces",
            &owner_filter,
            None,
            Some(1000),
        )
        .await
        .ok();

        let mut all_space_ids: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for m in memberships.as_deref().unwrap_or_default() {
            if let Some(sid) = m.get("space_id").and_then(|v| v.as_str()) {
                all_space_ids.insert(sid.to_string());
            }
        }
        for o in owned.as_deref().unwrap_or_default() {
            if let Some(sid) = o.get("id").and_then(|v| v.as_str()) {
                all_space_ids.insert(sid.to_string());
            }
        }

        // Deleting local spaces is only safe when BOTH remote lists answered
        // with a provably complete page (a truncated page is not an
        // authoritative "these are all your spaces" statement).
        let memberships_complete = memberships
            .as_ref()
            .map(|rows| rows.len() < REMOTE_PAGE_LIMIT as usize)
            .unwrap_or(false);
        let owned_complete = owned
            .as_ref()
            .map(|rows| rows.len() < REMOTE_PAGE_LIMIT as usize)
            .unwrap_or(false);
        if memberships_complete && owned_complete {
            let db = state.db.read().await;
            if let Ok(local_spaces) = db.list_spaces() {
                for ls in local_spaces {
                    if ls.id != Uuid::nil() && !all_space_ids.contains(&ls.id.to_string()) {
                        let _ = db.delete_space(&ls.id);
                    }
                }
            }
        }

        let space_ids: Vec<String> = all_space_ids.into_iter().collect();
        if !space_ids.is_empty() {
            let spaces_filter = format!(
                "id=in.({})&select=id,name,icon_hash,owner_id,custom_link,banner_hash,description,is_public",
                space_ids.join(",")
            );
            let remote_spaces = super::auth::select_authenticated::<serde_json::Value>(
                &state,
                "spaces",
                &spaces_filter,
                None,
                Some(100),
            )
            .await
            .ok();

            if let Some(remote_spaces) = remote_spaces {
                let mut fetched_ids = std::collections::HashSet::new();
                let batch_space_ids: Vec<String> = remote_spaces
                    .iter()
                    .filter_map(|s| s.get("id").and_then(|v| v.as_str()).map(str::to_string))
                    .collect();

                // Fetch channels, roles, and memberships for ALL spaces in 3 parallel batched HTTP queries (replaces 3*N serial loop).
                let (mut batch_channels, mut batch_roles, mut batch_memberships) = tokio::join!(
                    fetch_remote_channels_batch(&state, &batch_space_ids),
                    fetch_remote_roles_batch(&state, &batch_space_ids),
                    fetch_remote_memberships_batch(&state, &batch_space_ids),
                );

                for s in remote_spaces {
                    let (Some(id_str), Some(name)) = (
                        s.get("id").and_then(|v| v.as_str()),
                        s.get("name").and_then(|v| v.as_str()),
                    ) else {
                        continue;
                    };
                    let Ok(id) = Uuid::parse_str(id_str) else { continue };
                    fetched_ids.insert(id);

                    let remote_icon = s.get("icon_hash").and_then(|v| v.as_str()).filter(|v| !v.is_empty()).map(str::to_string);
                    let link = s.get("custom_link").and_then(|v| v.as_str()).filter(|v| !v.is_empty());
                    let remote_banner = s.get("banner_hash").and_then(|v| v.as_str()).filter(|v| !v.is_empty()).map(str::to_string);
                    let recent_local_change = {
                        let modified = state.spaces_modified.read().await;
                        modified
                            .get(&id.to_string())
                            .map(|last_mod| last_mod.elapsed().as_secs() < 15)
                            .unwrap_or(false)
                    };
                    // A fresh local icon/banner must win over a stale/null remote row
                    // until the remote write has visibly propagated.
                    let (local_icon, local_banner) = {
                        let local = state.db.read().await.get_space(&id).ok().flatten();
                        match local {
                            Some(sp) => (sp.icon_hash, sp.banner_hash),
                            None => (None, None),
                        }
                    };
                    let effective_icon: Option<String> = if recent_local_change {
                        local_icon.clone().or(remote_icon.clone())
                    } else {
                        remote_icon.clone()
                    };
                    let banner: Option<String> = if recent_local_change {
                        local_banner.clone().or(remote_banner.clone())
                    } else {
                        remote_banner.clone()
                    };
                    let heal_banner = recent_local_change && remote_banner.is_none() && local_banner.is_some();
                    let desc = s.get("description").and_then(|v| v.as_str()).filter(|v| !v.is_empty());
                    let is_public = s.get("is_public").and_then(|v| v.as_bool()).unwrap_or(true);
                    let remote_owner_id = s
                        .get("owner_id")
                        .and_then(|v| v.as_str())
                        .and_then(|v| Uuid::parse_str(v).ok())
                        .unwrap_or(user_id);

                    let skip_owner = {
                        let modified = state.spaces_modified.read().await;
                        modified
                            .get(&id.to_string())
                            .map(|last_mod| last_mod.elapsed().as_secs() < 10)
                            .unwrap_or(false)
                    };
                    let effective_owner = if skip_owner {
                        // Keep local owner_id to avoid overwriting a just-completed transfer.
                        let db = state.db.read().await;
                        db.get_space(&id)
                            .ok()
                            .flatten()
                            .map(|local| local.owner_id)
                            .unwrap_or(remote_owner_id)
                    } else {
                        remote_owner_id
                    };

                    let channel_page = batch_channels.as_mut().map(|(map, complete)| RemoteChannelPage {
                        channels: map.remove(&id).unwrap_or_default(),
                        complete: *complete,
                    });
                    let remote_roles = batch_roles
                        .as_mut()
                        .map(|map| map.remove(&id).unwrap_or_default());
                    let remote_member_ids = batch_memberships
                        .as_mut()
                        .map(|map| map.remove(&id).unwrap_or_default());

                    let db = state.db.read().await;
                    let _ = db.insert_space_full(
                        &id,
                        name,
                        effective_icon.as_deref(),
                        &effective_owner,
                        banner.as_deref(),
                        desc,
                        link,
                        is_public,
                    );
                    if !recent_local_change {
                        if remote_banner.is_none() && local_banner.is_some() {
                            let _ = db.update_space(&id, None, None, Some(None), None);
                        }
                        if remote_icon.is_none() && local_icon.is_some() {
                            let _ = db.update_space(&id, None, Some(None), None, None);
                        }
                    }
                    let _ = db.add_space_member(&id, &user_id);
                    let _ = db.set_space_owner(&id, &user_id, effective_owner == user_id);

                    // Channels: upsert remote rows, remove locally cached rows
                    // only when the remote page was provably complete.
                    if let Some(page) = channel_page {
                        let _ = db.reconcile_space_channels(&id, &page.channels, page.complete);
                    }

                    if let Some(roles) = remote_roles {
                        for role in roles {
                            let _ = db.upsert_role(
                                &role.id,
                                &id,
                                &role.name,
                                role.color.as_deref(),
                                &role.permissions,
                                role.position,
                            );
                        }
                    }

                    if let Some(member_ids) = remote_member_ids {
                        for uid in member_ids {
                            let _ = db.add_space_member(&id, &uid);
                        }
                    }
                    drop(db);

                    if heal_banner {
                        if let Some(banner_hash) = local_banner.as_deref() {
                            // Remote row lost a banner the local DB still has
                            // (old best-effort write / reinstall): push it back.
                            best_effort_update(
                                &state,
                                "spaces",
                                &serde_json::json!({ "banner_hash": banner_hash }),
                                &format!("id=eq.{}", id),
                            )
                            .await;
                        }
                    }
                }

                // Role members for the current user (one remote read, then a
                // single short local write pass).
                let rm_filter = format!("user_id=eq.{}&select=role_id", user_id);
                let role_member_rows = super::auth::select_authenticated::<serde_json::Value>(
                    &state,
                    "role_members",
                    &rm_filter,
                    None,
                    Some(100),
                )
                .await
                .ok();
                if let Some(rm_rows) = role_member_rows {
                    let my_rids: Vec<Uuid> = rm_rows
                        .iter()
                        .filter_map(|rm| {
                            rm.get("role_id")
                                .and_then(|v| v.as_str())
                                .and_then(|s| Uuid::parse_str(s).ok())
                        })
                        .collect();
                    let db = state.db.read().await;
                    for space_id in &fetched_ids {
                        let _ = db.update_space_member_roles(space_id, &user_id, &my_rids);
                    }
                }
            }
        }
    }

    let db = state.db.read().await;
    let rows = db.list_spaces()?;
    Ok(rows.iter().map(to_space_info).collect())
}

#[tauri::command]
pub async fn spaces_create(
    input: SpaceCreateInput,
    state: State<'_, AppState>,
) -> Result<SpaceInfo, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;

    if input.name.trim().is_empty() || input.name.len() > 64 {
        return Err(VeilError::InvalidInput("Space name must be 1-64 characters".into()));
    }

    let is_public = input.is_public.unwrap_or(true);
    let id = Uuid::new_v4();
    {
        let db = state.db.read().await;
        db.insert_space_full(
            &id,
            input.name.trim(),
            input.icon_hash.as_deref(),
            &identity.id,
            None,
            None,
            None,
            is_public,
        )?;
        db.set_space_owner(&id, &identity.id, true)?;
        let _ = db.add_space_member(&id, &identity.id);
        let _ = db.upsert_profile(
            &identity.id,
            &identity.username,
            &identity.display_name,
            identity.avatar_hash.as_deref(),
            Some(&identity.identity_key_public),
            Some(&identity.signing_key_public),
            None,
            None,
            None,
        );
        let row = db.get_space(&id)?.ok_or(VeilError::DatabaseError(rusqlite::Error::QueryReturnedNoRows))?;
        let info = to_space_info(&row);
        drop(db);

        // Varsayılan kanallar: her topluluk #genel metin + Genel ses kanalıyla
        // açılır (Discord konvansiyonu). Sahibi isteyen silebilir.
        let db_key = state.get_db_key().await;
        let default_channels = [
            (Uuid::new_v4(), "genel".to_string(), ChannelType::Text),
            (Uuid::new_v4(), "Genel".to_string(), ChannelType::Voice),
        ];
        let mut payloads = Vec::with_capacity(2);
        for (idx, (chan_id, chan_name, chan_type)) in default_channels.iter().enumerate() {
            let channel = crate::models::channel::Channel {
                id: *chan_id,
                space_id: Some(id),
                name: chan_name.clone(),
                channel_type: chan_type.clone(),
                position: idx as i32,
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
            {
                let db = state.db.read().await;
                db.upsert_channel(&channel, db_key.as_ref())?;
            }
            if let Err(e) = super::mls::mls_init_channel(chan_id.to_string(), state.clone()).await {
                warn!("Default channel MLS init failed for {}: {}", chan_id, e);
            }
            payloads.push(serde_json::json!({
                "id": chan_id.to_string(),
                "space_id": id.to_string(),
                "name": chan_name,
                "channel_type": format!("{:?}", chan_type).to_lowercase(),
                "position": idx,
                "is_e2ee": true,
            }));
        }

        best_effort_insert(
            &state,
            "spaces",
            serde_json::json!({
                "id": id.to_string(),
                "name": input.name.trim(),
                "icon_hash": input.icon_hash,
                "owner_id": identity.id.to_string(),
                "is_public": is_public,
            }),
        )
        .await;
        best_effort_insert(
            &state,
            "memberships",
            serde_json::json!({
                "user_id": identity.id.to_string(),
                "space_id": id.to_string(),
            }),
        )
        .await;
        for payload in payloads {
            best_effort_insert(&state, "channels", payload).await;
        }
        info!("Space created");
        Ok(info)
    }
}

#[tauri::command]
pub async fn spaces_update(
    input: SpaceUpdateInput,
    state: State<'_, AppState>,
) -> Result<SpaceInfo, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&input.id)?;

    let db = state.db.read().await;
    let _row = db.get_space(&space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;
    if !can_moderate(&db, &space_id, &identity.id, "manage_space")? {
        return Err(VeilError::PermissionDenied);
    }

    if let Some(name) = &input.name {
        if name.trim().is_empty() || name.len() > 64 {
            return Err(VeilError::InvalidInput("Space name must be 1-64 characters".into()));
        }
    }
    if let Some(desc) = &input.description {
        if desc.chars().count() > 300 {
            return Err(VeilError::InvalidInput("Space description must be at most 300 characters".into()));
        }
    }

    let icon_opt = if input.clear_icon.unwrap_or(false) {
        Some(None)
    } else if let Some(i) = &input.icon_hash {
        Some(Some(i.as_str()))
    } else {
        None
    };

    let banner_opt = if input.clear_banner.unwrap_or(false) {
        Some(None)
    } else if let Some(b) = &input.banner_hash {
        Some(Some(b.as_str()))
    } else {
        None
    };

    let desc_opt = input.description.as_deref().map(Some);

    db.update_space(
        &space_id,
        input.name.as_deref(),
        icon_opt,
        banner_opt,
        desc_opt,
    )?;
    if let Some(pub_flag) = input.is_public {
        db.set_space_public(&space_id, pub_flag)?;
    }
    let row = db.get_space(&space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;
    drop(db);

    let mut remote_fields = serde_json::Map::new();
    if let Some(pub_flag) = input.is_public {
        remote_fields.insert("is_public".into(), serde_json::json!(pub_flag));
    }
    if let Some(name) = &input.name {
        remote_fields.insert("name".into(), serde_json::json!(name));
    }
    if input.clear_icon.unwrap_or(false) {
        remote_fields.insert("icon_hash".into(), serde_json::Value::Null);
    } else if let Some(icon) = &input.icon_hash {
        remote_fields.insert("icon_hash".into(), serde_json::json!(icon));
    }
    if input.clear_banner.unwrap_or(false) {
        remote_fields.insert("banner_hash".into(), serde_json::Value::Null);
    } else if let Some(banner) = &input.banner_hash {
        remote_fields.insert("banner_hash".into(), serde_json::json!(banner));
    }
    if let Some(desc) = &input.description {
        remote_fields.insert("description".into(), serde_json::json!(desc));
    }
    if !remote_fields.is_empty() {
        best_effort_update(
            &state,
            "spaces",
            &serde_json::Value::Object(remote_fields),
            &format!("id=eq.{}", space_id),
        )
        .await;
    }

    let _ = state.app.emit("space:updated", serde_json::json!({ "spaceId": space_id.to_string() }));
    Ok(to_space_info(&row))
}

#[tauri::command]
pub async fn spaces_transfer_ownership(
    input: SpaceTransferOwnershipInput,
    state: State<'_, AppState>,
) -> Result<SpaceInfo, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&input.space_id)?;
    let new_owner_id = Uuid::parse_str(&input.new_owner_id)
        .map_err(|_| VeilError::InvalidInput("Geçersiz hedef kullanıcı ID".into()))?;

    if new_owner_id == identity.id {
        return Err(VeilError::InvalidInput("Zaten bu topluluğun kurucu sahibisiniz".into()));
    }

    let db = state.db.read().await;
    let row = db.get_space(&space_id)?.ok_or(VeilError::InvalidInput("Topluluk bulunamadı".into()))?;
    if row.owner_id != identity.id {
        return Err(VeilError::PermissionDenied);
    }
    let mut is_member = db.is_space_member(&space_id, &new_owner_id)?;
    drop(db);

    if !is_member && config::configured("VEILANON_SUPABASE_URL") {
        let filter = format!("space_id=eq.{}&user_id=eq.{}", space_id, new_owner_id);
        let memberships = {
            let api = state.network.read().await.api_snapshot();
            api.select::<serde_json::Value>("memberships", &filter, None, Some(1)).await
        };
        if let Ok(memberships) = memberships {
            if !memberships.is_empty() {
                let db = state.db.read().await;
                let _ = db.add_space_member(&space_id, &new_owner_id);
                is_member = true;
            }
        }
    }

    if !is_member {
        return Err(VeilError::InvalidInput("Yeni sahip bu topluluğun bir üyesi olmalıdır".into()));
    }

    let db = state.db.read().await;
    db.transfer_space_ownership(&space_id, &new_owner_id)?;
    drop(db);

    // Record timestamp so spaces_list skips Supabase owner_id overwrite for 10s
    {
        let mut modified = state.spaces_modified.write().await;
        modified.insert(space_id.to_string(), Instant::now());
    }

    best_effort_update(
        &state,
        "spaces",
        &serde_json::json!({ "owner_id": new_owner_id.to_string() }),
        &format!("id=eq.{}", space_id),
    )
    .await;

    let db = state.db.read().await;
    let updated = db.get_space(&space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;
    let info = to_space_info(&updated);
    let _ = state.app.emit("space:updated", serde_json::json!({ "spaceId": space_id.to_string() }));
    let _ = state.app.emit("spaces:changed", ());
    let _ = state.app.emit("members:changed", serde_json::json!({ "spaceId": space_id.to_string() }));
    info!("Transferred ownership of space {} to {}", space_id, new_owner_id);
    Ok(info)
}

const MAX_SPACE_IMAGE_BYTES: usize = 10 * 1024 * 1024;

fn sniff_space_image_ext(bytes: &[u8]) -> Option<&'static str> {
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
        if meta.len() == 0 || meta.len() > MAX_SPACE_IMAGE_BYTES as u64 {
            return Err(VeilError::InvalidInput(
                "Görsel boyutu 1 byte ile 10 MB arasında olmalıdır.".into(),
            ));
        }
        std::fs::read(&safe_path).map_err(VeilError::FileError)?
    };
    if bytes.is_empty() || bytes.len() > MAX_SPACE_IMAGE_BYTES {
        return Err(VeilError::InvalidInput(
            "Görsel boyutu 1 byte ile 10 MB arasında olmalıdır.".into(),
        ));
    }
    let ext = sniff_space_image_ext(&bytes)
        .ok_or_else(|| VeilError::InvalidInput("Desteklenmeyen görsel formatı (PNG, JPG, GIF veya WEBP olmalıdır).".into()))?;
    Ok((bytes, ext.to_string()))
}

/// Store a banner image for a space (owner or `manage_space`). Bytes are written atomically
/// into the durable app-data `banners/` folder and mirrored to Supabase Storage
/// so other devices can render the same banner.
#[tauri::command]
pub async fn spaces_set_banner(
    space_id: String,
    path: String,
    state: State<'_, AppState>,
) -> Result<String, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&space_id)?;

    let previous_banner = {
        let db = state.db.read().await;
        let row = db.get_space(&space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;
        if !can_moderate(&db, &space_id, &identity.id, "manage_space")? {
            return Err(VeilError::PermissionDenied);
        }
        row.banner_hash.clone()
    };

    let data_dir = state.app.path().app_data_dir().ok();
    let (bytes, ext) = resolve_image_bytes(&path, data_dir.as_deref())?;
    if bytes.is_empty() {
        return Err(VeilError::InvalidInput("Banner görseli boş.".into()));
    }

    let banners_dir = super::auth::media_dir(&state.app, "banners")?;
    let hash = format!("local-{}.{}", Uuid::new_v4(), ext);
    super::auth::write_blob_atomic(&banners_dir, &hash, &bytes)?;

    {
        let db = state.db.read().await;
        db.update_space(&space_id, None, None, Some(Some(&hash)), None)?;
    }
    {
        let mut modified = state.spaces_modified.write().await;
        modified.insert(space_id.to_string(), Instant::now());
    }

    // Upload + remote write must succeed together. Swallowing either error left
    // the local/remote banner hashes pointing at different objects, and the next
    // `spaces_list` sync replaced a fresh local banner with a stale remote hash.
    if config::configured("VEILANON_SUPABASE_URL") {
        let remote_result = async {
            let api = state.network.read().await.api_snapshot();
            api.upload_blob(&format!("banners/{}", hash), bytes.clone()).await?;
            api.upload_blob(&format!("files/banners/{}", hash), bytes.clone()).await?;
            api.update(
                "spaces",
                &format!("id=eq.{}", space_id),
                &serde_json::json!({ "banner_hash": hash }),
            )
            .await
        }
        .await;

        if let Err(err) = remote_result {
            // Roll back the local change: a banner that only exists locally is
            // exactly what looked like "the banner deleted itself" after reload.
            let db = state.db.read().await;
            let _ = db.update_space(&space_id, None, None, Some(previous_banner.as_deref()), None);
            drop(db);
            let _ = state.app.emit("spaces:changed", ());
            warn!("Space banner upload/sync failed for {}: {}", space_id, err);
            return Err(err);
        }
    }

    let _ = state.app.emit("space:updated", serde_json::json!({ "spaceId": space_id.to_string() }));
    let _ = state.app.emit("spaces:changed", ());
    info!("Space banner updated");
    Ok(hash)
}

/// Store an icon image for a space (owner or `manage_space`).
#[tauri::command]
pub async fn spaces_set_icon(
    space_id: String,
    path: String,
    state: State<'_, AppState>,
) -> Result<String, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&space_id)?;

    let previous_icon = {
        let db = state.db.read().await;
        let row = db.get_space(&space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;
        if !can_moderate(&db, &space_id, &identity.id, "manage_space")? {
            return Err(VeilError::PermissionDenied);
        }
        row.icon_hash.clone()
    };

    let data_dir = state.app.path().app_data_dir().ok();
    let (bytes, ext) = resolve_image_bytes(&path, data_dir.as_deref())?;

    let avatars_dir = super::auth::media_dir(&state.app, "avatars")?;
    let hash = format!("local-{}.{}", Uuid::new_v4(), ext);
    super::auth::write_blob_atomic(&avatars_dir, &hash, &bytes)?;

    {
        let db = state.db.read().await;
        db.update_space(&space_id, None, Some(Some(&hash)), None, None)?;
    }
    {
        let mut modified = state.spaces_modified.write().await;
        modified.insert(space_id.to_string(), Instant::now());
    }

    if config::configured("VEILANON_SUPABASE_URL") {
        let remote_result = async {
            let api = state.network.read().await.api_snapshot();
            api.upload_blob(&format!("avatars/{}", hash), bytes.clone()).await?;
            api.upload_blob(&format!("files/avatars/{}", hash), bytes.clone()).await?;
            api.update(
                "spaces",
                &format!("id=eq.{}", space_id),
                &serde_json::json!({ "icon_hash": hash }),
            )
            .await
        }
        .await;

        if let Err(err) = remote_result {
            let db = state.db.read().await;
            let _ = db.update_space(&space_id, None, Some(previous_icon.as_deref()), None, None);
            drop(db);
            let _ = state.app.emit("spaces:changed", ());
            warn!("Space icon upload/sync failed for {}: {}", space_id, err);
            return Err(err);
        }
    }

    let _ = state.app.emit("space:updated", serde_json::json!({ "spaceId": space_id.to_string() }));
    let _ = state.app.emit("spaces:changed", ());
    info!("Space icon updated");
    Ok(hash)
}

#[tauri::command]
pub async fn spaces_delete(space_id: String, state: State<'_, AppState>) -> Result<(), VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&space_id)?;

    let db = state.db.read().await;
    let row = db.get_space(&space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;
    if row.owner_id != identity.id {
        return Err(VeilError::PermissionDenied);
    }
    db.delete_space(&space_id)?;
    drop(db);

    // Supabase: space'i sil, ilişkili kanalları, üyeleri ve davetleri temizle
    best_effort_delete(&state, "memberships", &format!("space_id=eq.{}", space_id)).await;
    best_effort_delete(&state, "channels", &format!("space_id=eq.{}", space_id)).await;
    let space_roles = {
        let db = state.db.read().await;
        db.list_roles(&space_id).unwrap_or_default()
    };
    let space_role_ids: Vec<String> = space_roles.iter().map(|r| r.id.to_string()).collect();
    if !space_role_ids.is_empty() {
        best_effort_delete(&state, "role_members", &format!("role_id=in.({})", space_role_ids.join(","))).await;
    }
    best_effort_delete(&state, "roles", &format!("space_id=eq.{}", space_id)).await;
    best_effort_delete(&state, "spaces", &format!("id=eq.{}", space_id)).await;

    let _ = state.app.emit("space:deleted", serde_json::json!({ "spaceId": space_id.to_string() }));
    let _ = state.app.emit("spaces:changed", ());
    info!("Space deleted");
    Ok(())
}

/// Topluluktan ayrıl (sahip olmayan üyeler için)
#[tauri::command]
pub async fn spaces_leave(space_id: String, state: State<'_, AppState>) -> Result<(), VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&space_id)?;

    {
        let db = state.db.read().await;
        if let Ok(Some(sp)) = db.get_space(&space_id) {
            if sp.owner_id == identity.id {
                return Err(VeilError::InvalidInput("Topluluk sahibi sunucudan ayrılamaz. Önce sahipliği devredin veya sunucuyu silin.".into()));
            }
        }
        let _ = db.remove_space_member(&space_id, &identity.id);
        let _ = db.delete_space(&space_id);
    }

    if config::configured("VEILANON_SUPABASE_URL") {
        let api = state.network.read().await.api_snapshot();
        let filter = format!("space_id=eq.{}&user_id=eq.{}", space_id, identity.id);
        let _ = api.delete("memberships", &filter).await;
    }

    let _ = state.app.emit("space:deleted", serde_json::json!({ "spaceId": space_id.to_string() }));
    let _ = state.app.emit("spaces:changed", ());
    info!("Left space: {}", space_id);
    Ok(())
}

// ── Channels ────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn channels_list(
    space_id: String,
    state: State<'_, AppState>,
) -> Result<Vec<ChannelInfo>, VeilError> {
    state.get_or_restore_identity().await.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&space_id)?;

    let db_key = state.get_db_key().await;

    // Remote reconciliation: other members' add/reorder/rename/delete must
    // propagate even when no realtime event was received. A failed or partial
    // page never deletes local rows.
    if let Some(page) = fetch_remote_channels(&state, space_id).await {
        let db = state.db.read().await;
        let _ = db.reconcile_space_channels(&space_id, &page.channels, page.complete);
        for ch in &page.channels {
            if let Some(ref topic) = ch.topic {
                let _ = db.set_channel_topic_plain(&ch.id, Some(topic.as_str()), db_key.as_ref());
            }
        }
    }

    let db = state.db.read().await;
    let rows = db.get_channels_for_space(&space_id)?;
    Ok(rows
        .iter()
        .map(|row| to_channel_info_with_key(row, db_key.as_ref()))
        .collect())
}

#[tauri::command]
pub async fn channels_list_all_local(state: State<'_, AppState>) -> Result<Vec<ChannelInfo>, VeilError> {
    state.get_or_restore_identity().await.as_ref().ok_or(VeilError::Unauthenticated)?;
    let db_key = state.get_db_key().await;
    let db = state.db.read().await;
    let rows = db.list_all_channels()?;
    Ok(rows
        .iter()
        .map(|row| to_channel_info_with_key(row, db_key.as_ref()))
        .collect())
}

#[tauri::command]
pub async fn channels_create(
    input: ChannelCreateInput,
    state: State<'_, AppState>,
) -> Result<ChannelInfo, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&input.space_id)?;
    let channel_type = parse_channel_type(&input.channel_type)?;

    if input.name.trim().is_empty() || input.name.len() > 64 {
        return Err(VeilError::InvalidInput("Channel name must be 1-64 characters".into()));
    }

    let db = state.db.read().await;
    if !can_moderate(&db, &space_id, &identity.id, "manage_channels")? {
        return Err(VeilError::PermissionDenied);
    }
    let position = input.position.unwrap_or(db.next_channel_position(Some(&space_id))?);
    // Always-on E2EE: every channel (text, voice, announcement, forum, etc.) is encrypted by default.
    let want_e2ee = true;
    let channel = crate::models::channel::Channel {
        id: Uuid::new_v4(),
        space_id: Some(space_id),
        name: input.name.trim().to_string(),
        channel_type: channel_type.clone(),
        position,
        topic: None,
        is_nsfw: false,
        is_e2ee: want_e2ee,
        slow_mode_seconds: 0,
        permission_overrides: Vec::new(),
        created_at: chrono::Utc::now(),
        last_message_id: None,
        unread_count: 0,
        mentioned: false,
    };
    let db_key = state.get_db_key().await;
    db.upsert_channel(&channel, db_key.as_ref())?;
    let row = db
        .get_channel(&channel.id, db_key.as_ref())?
        .ok_or(VeilError::InvalidInput("Channel not found".into()))?;

    let info = ChannelInfo {
        id: channel.id.to_string(),
        space_id: Some(space_id.to_string()),
        name: channel.name,
        channel_type: format!("{:?}", channel_type).to_lowercase(),
        position,
        is_nsfw: false,
        is_e2ee: want_e2ee,
        unread_count: 0,
        mentioned: false,
        mention_count: 0,
        last_message_id: None,
        last_read_message_id: None,
        last_read_at: 0,
        topic: None,
        slow_mode_seconds: 0,
        avatar_hash: None,
        peer_id: None,
        online_status: None,
        permission_overrides: Vec::new(),
    };
    let _ = row; // Full model available for future topic support
    drop(db);

    // Always-on E2EE: initialize MLS group session immediately for every non-category channel.
    if !matches!(channel_type, ChannelType::Category) {
        super::mls::mls_init_channel(info.id.clone(), state.clone()).await?;
    }

    best_effort_insert(
        &state,
        "channels",
        serde_json::json!({
            "id": info.id,
            "space_id": info.space_id,
            "name": info.name,
            "channel_type": info.channel_type,
            "position": info.position,
            "is_e2ee": true,
        }),
    )
    .await;

    // Welcome all existing space members into the new E2EE channel in the background
    // so the CreateChannelModal closes immediately once SQLite + MLS init + Supabase INSERT succeed.
    if !matches!(channel_type, ChannelType::Category) {
        let bg_app = state.app.clone();
        let bg_channel_id = channel.id;
        tauri::async_runtime::spawn(async move {
            let bg_state = tauri::Manager::state::<AppState>(&bg_app);
            if let Err(e) = super::mls::sync_channel_with_timeout(&bg_state, &bg_channel_id).await {
                warn!("Auto-MLS sync after channel creation failed for {}: {}", bg_channel_id, e);
            }
        });
    }
    info!("Channel created");
    Ok(info)
}

#[tauri::command]
pub async fn channels_update(
    input: ChannelUpdateInput,
    state: State<'_, AppState>,
) -> Result<ChannelInfo, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let channel_id = parse_channel_id(&input.id)?;
    let db_key = state.get_db_key().await;

    let (info, space_id, needs_mls, topic_changed, slow_mode_changed, nsfw_changed) = {
        let db = state.db.read().await;
        let channel = db
            .get_channel(&channel_id, db_key.as_ref())?
            .ok_or(VeilError::InvalidInput("Channel not found".into()))?;
        let space_id = channel
            .space_id
            .ok_or(VeilError::InvalidInput("DM channels are not editable here".into()))?;
        if !can_moderate(&db, &space_id, &identity.id, "manage_channels")? {
            return Err(VeilError::PermissionDenied);
        }

        let next_name = if let Some(name) = &input.name {
            if name.trim().is_empty() || name.len() > 64 {
                return Err(VeilError::InvalidInput("Channel name must be 1-64 characters".into()));
            }
            name.trim().to_string()
        } else {
            channel.name.clone()
        };
        let next_position = input.position.unwrap_or(channel.position);
        let next_nsfw = input.is_nsfw.unwrap_or(channel.is_nsfw);
        let next_slow_mode = input
            .slow_mode_seconds
            .map(|s| s.clamp(0, 21_600) as u32)
            .unwrap_or(channel.slow_mode_seconds);
        let next_topic = input
            .topic
            .as_deref()
            .map(|t| t.trim().chars().take(1024).collect::<String>());

        db.update_channel_details(
            &channel_id,
            &next_name,
            next_position,
            next_nsfw,
            next_slow_mode,
            next_topic.as_deref(),
            db_key.as_ref(),
        )?;

        let rows = db.get_channels_for_space(&space_id)?;
        let row = rows
            .iter()
            .find(|r| r.id == channel_id)
            .ok_or(VeilError::InvalidInput("Channel not found".into()))?;
        let info = to_channel_info_with_key(row, db_key.as_ref());
        let needs_mls = !matches!(
            channel.channel_type,
            ChannelType::Category | ChannelType::DirectMessage | ChannelType::GroupDirectMessage
        ) && !db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM mls_sessions WHERE channel_id = ?1)",
                rusqlite::params![channel_id.to_string()],
                |r| r.get::<_, bool>(0),
            )
            .unwrap_or(false);
        (
            info,
            space_id,
            needs_mls,
            next_topic,
            input.slow_mode_seconds.is_some(),
            input.is_nsfw.is_some(),
        )
    };

    if needs_mls {
        if let Err(e) = super::mls::mls_init_channel(channel_id.to_string(), state.clone()).await {
            warn!("Channel update MLS init warning for {}: {}", channel_id, e);
        }
    }

    let mut remote_patch = serde_json::Map::new();
    remote_patch.insert("name".into(), serde_json::json!(info.name));
    remote_patch.insert("position".into(), serde_json::json!(info.position));
    remote_patch.insert("is_e2ee".into(), serde_json::json!(true));
    if let Some(ref topic_val) = topic_changed {
        remote_patch.insert("topic".into(), serde_json::json!(topic_val));
    }
    if slow_mode_changed {
        remote_patch.insert("slow_mode_seconds".into(), serde_json::json!(info.slow_mode_seconds));
    }
    if nsfw_changed {
        remote_patch.insert("is_nsfw".into(), serde_json::json!(info.is_nsfw));
    }
    best_effort_update(
        &state,
        "channels",
        &serde_json::Value::Object(remote_patch),
        &format!("id=eq.{}", channel_id),
    )
    .await;

    let _ = state.app.emit(
        "channels:changed",
        serde_json::json!({ "spaceId": space_id.to_string(), "channelId": channel_id.to_string() }),
    );
    Ok(info)
}

#[tauri::command]
pub async fn channels_reorder(
    input: ChannelsReorderInput,
    state: State<'_, AppState>,
) -> Result<Vec<ChannelInfo>, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&input.space_id)?;

    if input.channel_ids.is_empty() {
        return Err(VeilError::InvalidInput("Kanal listesi boş olamaz".into()));
    }

    let ordered: Vec<Uuid> = input
        .channel_ids
        .iter()
        .filter_map(|s| Uuid::parse_str(s).ok())
        .collect();
    if ordered.len() != input.channel_ids.len() {
        return Err(VeilError::InvalidInput("Geçersiz kanal kimliği".into()));
    }

    let previous_order: Vec<Uuid>;
    {
        let db = state.db.read().await;
        let space = db
            .get_space(&space_id)?
            .ok_or(VeilError::InvalidInput("Space not found".into()))?;
        let is_admin = space.owner_id == identity.id
            || space.is_owner
            || can_moderate(&db, &space_id, &identity.id, "manage_channels")?;
        if !is_admin {
            return Err(VeilError::PermissionDenied);
        }

        // Every reordered channel must belong to this space.
        let existing = db.get_channels_for_space(&space_id)?;
        previous_order = existing.iter().map(|c| c.id).collect();
        let existing_ids: std::collections::HashSet<String> =
            existing.iter().map(|c| c.id.to_string()).collect();
        if !ordered.iter().all(|id| existing_ids.contains(&id.to_string())) {
            return Err(VeilError::InvalidInput("Kanal bu sunucuya ait değil".into()));
        }

        db.reorder_channels(&space_id, &ordered)?;
    }

    if config::configured("VEILANON_SUPABASE_URL") {
        super::auth::ensure_supabase_session(&state).await;
        let api = state.network.read().await.api_snapshot();
        for (idx, channel_id) in ordered.iter().enumerate() {
            let res = api
                .update(
                    "channels",
                    &format!("id=eq.{}&space_id=eq.{}", channel_id, space_id),
                    &serde_json::json!({ "position": idx as i32 }),
                )
                .await;
            if let Err(err) = res {
                let db = state.db.read().await;
                let _ = db.reorder_channels(&space_id, &previous_order);
                drop(db);
                let _ = state
                    .app
                    .emit("channels:changed", serde_json::json!({ "spaceId": space_id.to_string() }));
                return Err(err);
            }
        }
    }

    let db = state.db.read().await;
    let rows = db.get_channels_for_space(&space_id)?;
    let infos: Vec<ChannelInfo> = rows.iter().map(to_channel_info).collect();
    drop(db);

    let _ = state
        .app
        .emit("channels:changed", serde_json::json!({ "spaceId": space_id.to_string() }));
    info!(count = ordered.len(), "Channels reordered");
    Ok(infos)
}

#[tauri::command]
pub async fn channels_delete(channel_id: String, state: State<'_, AppState>) -> Result<(), VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let channel_id = parse_channel_id(&channel_id)?;

    let db = state.db.read().await;
    let db_key = state.get_db_key().await;
    let channel = db
        .get_channel(&channel_id, db_key.as_ref())?
        .ok_or(VeilError::InvalidInput("Channel not found".into()))?;

    if let Some(space_id) = channel.space_id {
        if !can_moderate(&db, &space_id, &identity.id, "manage_channels")? {
            return Err(VeilError::PermissionDenied);
        }
    }

    db.delete_channel(&channel_id)?;
    drop(db);

    best_effort_delete(&state, "messages", &format!("channel_id=eq.{}", channel_id)).await;
    best_effort_delete(&state, "channel_members", &format!("channel_id=eq.{}", channel_id)).await;
    best_effort_delete(&state, "channels", &format!("id=eq.{}", channel_id)).await;

    let _ = state.app.emit("channel:deleted", serde_json::json!({ "channelId": channel_id.to_string() }));
    info!("Channel deleted");
    Ok(())
}

// ── Roles ───────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn roles_list(space_id: String, state: State<'_, AppState>) -> Result<Vec<RoleInfo>, VeilError> {
    state.get_or_restore_identity().await.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&space_id)?;

    if config::configured("VEILANON_SUPABASE_URL") {
        // One scoped read: the network guard is dropped before the DB guard.
        if let Some(remote_roles) = fetch_remote_roles(&state, space_id).await {
            let db = state.db.read().await;
            for role in remote_roles {
                let _ = db.upsert_role(
                    &role.id,
                    &space_id,
                    &role.name,
                    role.color.as_deref(),
                    &role.permissions,
                    role.position,
                );
            }
        }
    }

    let db = state.db.read().await;
    let rows = db.list_roles(&space_id)?;
    Ok(rows.iter().map(to_role_info).collect())
}

/// Fast SQLite-only read of cached roles for instant member-list rendering.
#[tauri::command]
pub async fn roles_list_local(
    space_id: String,
    state: State<'_, AppState>,
) -> Result<Vec<RoleInfo>, VeilError> {
    state.get_or_restore_identity().await.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&space_id)?;
    let db = state.db.read().await;
    let rows = db.list_roles(&space_id)?;
    Ok(rows.iter().map(to_role_info).collect())
}

#[tauri::command]
pub async fn roles_create(
    input: RoleCreateInput,
    state: State<'_, AppState>,
) -> Result<RoleInfo, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&input.space_id)?;

    if input.name.trim().is_empty() || input.name.len() > 64 {
        return Err(VeilError::InvalidInput("Role name must be 1-64 characters".into()));
    }

    let id = Uuid::new_v4();
    let mut permissions = Permissions::default();
    permissions.apply_ids(&input.permissions);

    let row = {
        let db = state.db.read().await;
        let space = db.get_space(&space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;
        if space.owner_id != identity.id && !space.is_owner {
            if !can_moderate(&db, &space_id, &identity.id, "manage_roles")? {
                return Err(VeilError::PermissionDenied);
            }
            if permissions.administrator && !can_moderate(&db, &space_id, &identity.id, "administrator")? {
                return Err(VeilError::PermissionDenied);
            }
        }

        let position = match input.position {
            Some(pos) => {
                if !can_manage_role_position(&db, &space_id, &identity.id, pos)? {
                    return Err(VeilError::PermissionDenied);
                }
                pos
            }
            None => {
                let next_pos = db.next_role_position(&space_id)?;
                if space.owner_id == identity.id || space.is_owner {
                    next_pos
                } else {
                    let caller_rank = get_user_highest_role_position(&db, &space_id, &identity.id)?;
                    if caller_rank <= 1 {
                        return Err(VeilError::PermissionDenied);
                    }
                    next_pos.min(caller_rank - 1)
                }
            }
        };

        db.insert_role(&id, &space_id, input.name.trim(), input.color.as_deref(), &permissions, position)?;
        db.get_role(&id)?.ok_or(VeilError::InvalidInput("Role not found".into()))?
    };

    if config::configured("VEILANON_SUPABASE_URL") {
        let api = state.network.read().await.api_snapshot();
        let _ = api
            .insert(
                "roles",
                &serde_json::json!({
                    "id": id.to_string(),
                    "space_id": space_id.to_string(),
                    "name": input.name.trim(),
                    "color": input.color.as_deref().unwrap_or(""),
                    "position": row.position,
                    // One canonical format everywhere: the Permissions object.
                    "permissions": permissions_to_value(&permissions),
                }),
            )
            .await;
    }

    let _ = state.app.emit("roles:changed", serde_json::json!({ "spaceId": space_id.to_string() }));
    let _ = state.app.emit("members:changed", serde_json::json!({ "spaceId": space_id.to_string() }));
    Ok(to_role_info(&row))
}

#[tauri::command]
pub async fn roles_update(
    input: RoleUpdateInput,
    state: State<'_, AppState>,
) -> Result<RoleInfo, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let role_id = Uuid::parse_str(&input.id).map_err(|_| VeilError::InvalidInput("Invalid role ID".into()))?;

    let permissions = input.permissions.as_ref().map(|ids| {
        let mut p = Permissions::default();
        p.apply_ids(ids);
        p
    });

    let (row, role_space_id) = {
        let db = state.db.read().await;
        let role = db.get_role(&role_id)?.ok_or(VeilError::InvalidInput("Role not found".into()))?;
        let space = db.get_space(&role.space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;
        if space.owner_id != identity.id && !space.is_owner {
            if !can_moderate(&db, &role.space_id, &identity.id, "manage_roles")? {
                return Err(VeilError::PermissionDenied);
            }
            if permissions.as_ref().map_or(false, |p| p.administrator) && !can_moderate(&db, &role.space_id, &identity.id, "administrator")? {
                return Err(VeilError::PermissionDenied);
            }
        }

        if !can_manage_role_position(&db, &role.space_id, &identity.id, role.position)? {
            return Err(VeilError::PermissionDenied);
        }

        if let Some(new_pos) = input.position {
            if !can_manage_role_position(&db, &role.space_id, &identity.id, new_pos)? {
                return Err(VeilError::PermissionDenied);
            }
        }

        db.update_role(
            &role_id,
            input.name.as_deref(),
            Some(input.color.as_deref()),
            permissions.as_ref(),
            input.position,
        )?;
        let row = db.get_role(&role_id)?.ok_or(VeilError::InvalidInput("Role not found".into()))?;
        (row, role.space_id)
    };

    if config::configured("VEILANON_SUPABASE_URL") {
        let api = state.network.read().await.api_snapshot();
        let mut patch = serde_json::Map::new();
        if let Some(n) = &input.name {
            patch.insert("name".into(), serde_json::Value::String(n.clone()));
        }
        if let Some(c) = &input.color {
            patch.insert("color".into(), serde_json::Value::String(c.clone()));
        }
        if let Some(p) = input.position {
            patch.insert("position".into(), serde_json::Value::Number(p.into()));
        }
        if let Some(perm) = &permissions {
            // Canonical format: the Permissions JSON object (never a bare id array).
            patch.insert("permissions".into(), permissions_to_value(perm));
        }
        let _ = api
            .update("roles", &format!("id=eq.{}", role_id), &serde_json::Value::Object(patch))
            .await;
    }

    let _ = state.app.emit("roles:changed", serde_json::json!({ "spaceId": role_space_id.to_string() }));
    let _ = state.app.emit("members:changed", serde_json::json!({ "spaceId": role_space_id.to_string() }));
    Ok(to_role_info(&row))
}

#[tauri::command]
pub async fn roles_reorder(
    input: RolesReorderInput,
    state: State<'_, AppState>,
) -> Result<Vec<RoleInfo>, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&input.space_id)?;
    let db = state.db.read().await;

    let space = db.get_space(&space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;
    let is_owner = space.owner_id == identity.id || space.is_owner;
    if !is_owner && !can_moderate(&db, &space_id, &identity.id, "manage_roles")? {
        return Err(VeilError::PermissionDenied);
    }

    let role_uuids: Vec<Uuid> = input
        .role_ids
        .iter()
        .filter_map(|s| Uuid::parse_str(s).ok())
        .collect();

    // The client must send the complete role set for this space so a stale
    // list can never silently half-apply a hierarchy change.
    let before = db.list_roles(&space_id)?;
    if role_uuids.len() != before.len()
        || before.iter().any(|r| !role_uuids.contains(&r.id))
        || role_uuids.iter().any(|id| !before.iter().any(|r| r.id == *id))
    {
        return Err(VeilError::InvalidInput(
            "Rol sırası güncel değil; ayarları yenileyip tekrar dene.".into(),
        ));
    }
    let old_order: Vec<Uuid> = before.iter().map(|r| r.id).collect();
    let old_positions: Vec<(Uuid, i32)> = before.iter().map(|r| (r.id, r.position)).collect();

    if !is_owner {
        let total = role_uuids.len() as i32;
        for (idx, role_id) in role_uuids.iter().enumerate() {
            let new_pos = total - idx as i32;
            let old_pos = old_positions.iter().find(|(id, _)| id == role_id).map(|(_, p)| *p).unwrap_or(0);
            if new_pos != old_pos && (!can_manage_role_position(&db, &space_id, &identity.id, old_pos)? || !can_manage_role_position(&db, &space_id, &identity.id, new_pos)?) {
                return Err(VeilError::PermissionDenied);
            }
        }
    }

    db.reorder_roles(&space_id, &role_uuids)?;
    drop(db);

    // Persist to Supabase as well: local-only reordering used to be reverted on
    // the next settings reload (roles are re-read from the remote table).
    if config::configured("VEILANON_SUPABASE_URL") {
        super::auth::ensure_supabase_session(&state).await;
        let total = role_uuids.len() as i32;
        let mut applied: Vec<(Uuid, i32)> = Vec::new();
        let mut failure: Option<VeilError> = None;
        {
            let api = state.network.read().await.api_snapshot();
            for (idx, role_id) in role_uuids.iter().enumerate() {
                let position = total - idx as i32;
                let res = api
                    .update(
                        "roles",
                        &format!("id=eq.{}&space_id=eq.{}", role_id, space_id),
                        &serde_json::json!({ "position": position }),
                    )
                    .await;
                match res {
                    Ok(()) => applied.push((*role_id, position)),
                    Err(e) => {
                        failure = Some(e);
                        break;
                    }
                }
            }
            if failure.is_some() {
                // Remote rollback keyed by role id: the applied order is the NEW
                // order, so indexing into `old_positions` by position is wrong.
                for (role_id, _) in &applied {
                    if let Some((_, old_pos)) = old_positions.iter().find(|(id, _)| id == role_id) {
                        let _ = api
                            .update(
                                "roles",
                                &format!("id=eq.{}&space_id=eq.{}", role_id, space_id),
                                &serde_json::json!({ "position": old_pos }),
                            )
                            .await;
                    }
                }
            }
        }
        if let Some(err) = failure {
            let db = state.db.read().await;
            let _ = db.reorder_roles(&space_id, &old_order);
            let _ = state.app.emit("roles:changed", serde_json::json!({ "spaceId": space_id.to_string() }));
            let _ = state.app.emit("members:changed", serde_json::json!({ "spaceId": space_id.to_string() }));
            return Err(err);
        }
    }

    let _ = state.app.emit("roles:changed", serde_json::json!({ "spaceId": space_id.to_string() }));
    let _ = state.app.emit("members:changed", serde_json::json!({ "spaceId": space_id.to_string() }));
    let db = state.db.read().await;
    let updated_rows = db.list_roles(&space_id)?;
    Ok(updated_rows.iter().map(to_role_info).collect())
}

#[tauri::command]
pub async fn roles_delete(role_id: String, state: State<'_, AppState>) -> Result<(), VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let role_id = Uuid::parse_str(&role_id).map_err(|_| VeilError::InvalidInput("Invalid role ID".into()))?;
    let role_space_id = {
        let db = state.db.read().await;
        let role = db.get_role(&role_id)?.ok_or(VeilError::InvalidInput("Role not found".into()))?;
        let space = db.get_space(&role.space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;
        if space.owner_id != identity.id && !space.is_owner && !can_moderate(&db, &role.space_id, &identity.id, "manage_roles")? {
            return Err(VeilError::PermissionDenied);
        }

        if !can_manage_role_position(&db, &role.space_id, &identity.id, role.position)? {
            return Err(VeilError::PermissionDenied);
        }

        db.delete_role(&role_id)?;

        // Rolü taşıyan üyelerin atamalarını temizle (JSON dizisinden çıkar).
        let members = db.list_space_members(&role.space_id)?;
        for member in members {
            if member.role_ids.contains(&role_id) {
                let remaining: Vec<Uuid> = member
                    .role_ids
                    .iter()
                    .filter(|r| **r != role_id)
                    .copied()
                    .collect();
                let _ = db.update_space_member_roles(&role.space_id, &member.user_id, &remaining);
            }
        }
        role.space_id
    };

    if config::configured("VEILANON_SUPABASE_URL") {
        let api = state.network.read().await.api_snapshot();
        let _ = api.delete("roles", &format!("id=eq.{}", role_id)).await;
    }

    let _ = state.app.emit("roles:changed", serde_json::json!({ "spaceId": role_space_id.to_string() }));
    let _ = state.app.emit("members:changed", serde_json::json!({ "spaceId": role_space_id.to_string() }));
    info!("Role deleted");
    Ok(())
}

// ── Channel Overrides ────────────────────────────────────────────────────────

#[tauri::command]
pub async fn channels_update_overrides(
    input: ChannelOverridesInput,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let channel_id = parse_channel_id(&input.channel_id)?;
    let db = state.db.read().await;
    let db_key = state.get_db_key().await;
    let channel = db
        .get_channel(&channel_id, db_key.as_ref())?
        .ok_or(VeilError::InvalidInput("Channel not found".into()))?;
    let space_id = channel.space_id.ok_or(VeilError::InvalidInput("Only space channels have overrides".into()))?;

    if !can_moderate(&db, &space_id, &identity.id, "manage_channels")? {
        return Err(VeilError::PermissionDenied);
    }

    let overrides: Vec<crate::models::channel::PermissionOverride> = input
        .overrides
        .into_iter()
        .map(|item| {
            let mut allow = Permissions::default();
            allow.apply_ids(&item.allow);
            let mut deny = Permissions::default();
            deny.apply_ids(&item.deny);
            crate::models::channel::PermissionOverride {
                target_id: Uuid::parse_str(&item.target_id).unwrap_or_else(|_| Uuid::nil()),
                target_type: if item.target_type == "member" {
                    crate::models::channel::OverrideTarget::Member
                } else {
                    crate::models::channel::OverrideTarget::Role
                },
                allow,
                deny,
            }
        })
        .collect();

    db.update_channel_overrides(&channel_id, &overrides)?;
    drop(db);

    best_effort_update(
        &state,
        "channels",
        &serde_json::json!({ "permission_overrides": overrides }),
        &format!("id=eq.{}", channel_id),
    )
    .await;

    let _ = state.app.emit(
        "channels:changed",
        serde_json::json!({ "spaceId": space_id.to_string(), "channelId": channel_id.to_string() }),
    );
    Ok(())
}

#[tauri::command]
pub async fn channels_get_overrides(
    channel_id: String,
    state: State<'_, AppState>,
) -> Result<Vec<ChannelOverrideItem>, VeilError> {
    state.get_or_restore_identity().await.as_ref().ok_or(VeilError::Unauthenticated)?;
    let channel_id = parse_channel_id(&channel_id)?;
    let db = state.db.read().await;
    let db_key = state.get_db_key().await;
    let channel = db
        .get_channel(&channel_id, db_key.as_ref())?
        .ok_or(VeilError::InvalidInput("Channel not found".into()))?;

    let items = channel
        .permission_overrides
        .into_iter()
        .map(|ov| ChannelOverrideItem {
            target_id: ov.target_id.to_string(),
            target_type: match ov.target_type {
                crate::models::channel::OverrideTarget::Role => "role".to_string(),
                crate::models::channel::OverrideTarget::Member => "member".to_string(),
            },
            allow: ov.allow.enabled_ids(),
            deny: ov.deny.enabled_ids(),
        })
        .collect();
    Ok(items)
}

// ── Invites ─────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn invites_create(
    input: InviteCreateInput,
    state: State<'_, AppState>,
) -> Result<InviteInfo, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&input.space_id)?;

    {
        let db = state.db.read().await;
        let can_invite = can_moderate(&db, &space_id, &identity.id, "manage_invites")?
            || can_moderate(&db, &space_id, &identity.id, "manage_space")?;
        if !can_invite {
            return Err(VeilError::PermissionDenied);
        }
    }

    // Normalize max_uses: None or 0 means unlimited (Supabase CHECK requires NULL or > 0)
    let max_uses = input.max_uses.filter(|&m| m > 0);

    // Compute expiry: prefer expires_in_seconds (0 / None = never expires), fallback to unix expires_at
    let expires_at = if let Some(secs) = input.expires_in_seconds {
        if secs > 0 {
            Some(chrono::Utc::now() + chrono::Duration::seconds(secs))
        } else {
            None
        }
    } else if let Some(ts) = input.expires_at {
        if ts > 0 {
            chrono::DateTime::from_timestamp(ts, 0)
        } else {
            None
        }
    } else {
        None
    };

    // 8 bytes of entropy → 16 hex chars, uppercase, no ambiguous characters
    let code = hex::encode_upper(crate::crypto::random_bytes(8)?);
    let id = Uuid::new_v4();

    let row = {
        let db = state.db.read().await;
        db.insert_invite(&id, &code, &space_id, &identity.id, max_uses, expires_at)?;
        db.get_invite_by_code(&code)?
            .ok_or(VeilError::InvalidInput("Invite not found".into()))?
    };

    // Persist invite to Supabase (omitting null fields so DB defaults & CHECK constraints apply cleanly)
    if config::configured("VEILANON_SUPABASE_URL") {
        let mut payload = serde_json::Map::new();
        payload.insert("id".into(), serde_json::json!(id.to_string()));
        payload.insert("space_id".into(), serde_json::json!(space_id.to_string()));
        payload.insert("code".into(), serde_json::json!(code));
        payload.insert("creator_id".into(), serde_json::json!(identity.id.to_string()));
        if let Some(m) = max_uses {
            payload.insert("max_uses".into(), serde_json::json!(m));
        }
        if let Some(dt) = expires_at {
            payload.insert("expires_at".into(), serde_json::json!(dt.to_rfc3339()));
        }
        let api = state.network.read().await.api_snapshot();
        if let Err(e) = api
            .insert("invites", &serde_json::Value::Object(payload))
            .await
        {
            warn!("Supabase invite insert failed (kept in local cache): {}", e);
        }
    }

    let info = to_invite_info(&row);
    let _ = state.app.emit(
        "invites:changed",
        serde_json::json!({ "spaceId": space_id.to_string(), "code": info.code }),
    );
    Ok(info)
}

#[tauri::command]
pub async fn invites_list(
    space_id: String,
    state: State<'_, AppState>,
) -> Result<Vec<InviteInfo>, VeilError> {
    state
        .get_or_restore_identity()
        .await
        .as_ref()
        .ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&space_id)?;

    // Sync active invites from Supabase when configured (falling back cleanly to local SQLite offline)
    if config::configured("VEILANON_SUPABASE_URL") {
        let filter = format!(
            "space_id=eq.{}&select=id,code,space_id,creator_id,max_uses,used_count,expires_at,created_at",
            space_id
        );
        let remote_result = {
            let api = state.network.read().await.api_snapshot();
            api.select::<serde_json::Value>("invites", &filter, Some("created_at.desc"), Some(200))
                .await
        };
        match remote_result {
            Ok(remote_rows) => {
                let mut remote_codes: Vec<String> = Vec::with_capacity(remote_rows.len());
                let mut creator_ids: Vec<String> = Vec::new();
                {
                    let db = state.db.read().await;
                    for r in &remote_rows {
                        let Some(code) = r.get("code").and_then(|v| v.as_str()).filter(|c| !c.is_empty()) else {
                            continue;
                        };
                        let id = r
                            .get("id")
                            .and_then(|v| v.as_str())
                            .and_then(|s| Uuid::parse_str(s).ok())
                            .unwrap_or_else(Uuid::new_v4);
                        let creator_id = r
                            .get("creator_id")
                            .and_then(|v| v.as_str())
                            .and_then(|s| Uuid::parse_str(s).ok())
                            .unwrap_or_else(Uuid::nil);
                        if creator_id != Uuid::nil() {
                            creator_ids.push(creator_id.to_string());
                        }
                        let max_uses = r
                            .get("max_uses")
                            .and_then(|v| v.as_u64())
                            .filter(|&m| m > 0)
                            .map(|m| m as u32);
                        let used_count = r
                            .get("used_count")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0) as u32;
                        let expires_at = r.get("expires_at").and_then(parse_remote_timestamp);
                        let created_at = r
                            .get("created_at")
                            .and_then(parse_remote_timestamp)
                            .unwrap_or_else(chrono::Utc::now);

                        remote_codes.push(code.to_string());
                        let _ = db.upsert_invite(
                            &id,
                            code,
                            &space_id,
                            &creator_id,
                            max_uses,
                            used_count,
                            expires_at,
                            created_at,
                        );
                    }
                    let _ = db.reconcile_space_invites(&space_id, &remote_codes);
                }

                // Best-effort resolve creator display names into local profile cache
                creator_ids.sort();
                creator_ids.dedup();
                if !creator_ids.is_empty() {
                    let users_filter = format!(
                        "id=in.({})&select=id,username,display_name,avatar_hash",
                        creator_ids.join(",")
                    );
                    let users_result = {
                        let api = state.network.read().await.api_snapshot();
                        api.select::<serde_json::Value>("users", &users_filter, None, Some(100))
                            .await
                    };
                    if let Ok(users) = users_result {
                        let db = state.db.read().await;
                        for u in users {
                            if let (Some(uid_str), Some(uname), Some(disp)) = (
                                u.get("id").and_then(|v| v.as_str()),
                                u.get("username").and_then(|v| v.as_str()),
                                u.get("display_name").and_then(|v| v.as_str()),
                            ) {
                                if let Ok(uid) = Uuid::parse_str(uid_str) {
                                    let av = u.get("avatar_hash").and_then(|v| v.as_str());
                                    let _ = db.upsert_profile(
                                        &uid, uname, disp, av, None, None, None, None, None,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            Err(e) => {
                warn!("Supabase invites_list failed, using local cache: {}", e);
            }
        }
    }

    let now = chrono::Utc::now();
    let db = state.db.read().await;
    let mut rows = db.list_invites_for_space(&space_id)?;
    rows.retain(|inv| {
        let not_expired = inv.expires_at.map(|exp| exp > now).unwrap_or(true);
        let not_maxed = inv
            .max_uses
            .map(|max| max == 0 || inv.used_count < max)
            .unwrap_or(true);
        not_expired && not_maxed
    });
    rows.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(rows.iter().map(to_invite_info).collect())
}

#[tauri::command]
pub async fn invites_revoke(
    space_id: String,
    code: String,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&space_id)?;
    let clean_code = validate_invite_or_link_token(&code)?.to_uppercase();

    // Verify permission: server owner, admin/manage_invites/manage_space, or invite creator
    let authorized = {
        let db = state.db.read().await;
        let space = db
            .get_space(&space_id)?
            .ok_or(VeilError::InvalidInput("Topluluk bulunamadı".into()))?;
        let is_owner = space.owner_id == identity.id;
        let has_manage_perm = can_moderate(&db, &space_id, &identity.id, "manage_invites")?
            || can_moderate(&db, &space_id, &identity.id, "manage_space")?;
        let is_creator = db
            .get_invite_by_code(&clean_code)?
            .map(|inv| inv.space_id == space_id && inv.creator_id == identity.id)
            .unwrap_or(false);
        is_owner || has_manage_perm || is_creator
    };

    if !authorized {
        return Err(VeilError::PermissionDenied);
    }

    {
        let db = state.db.read().await;
        db.delete_invite_by_code(&space_id, &clean_code)?;
    }

    if config::configured("VEILANON_SUPABASE_URL") {
        let api = state.network.read().await.api_snapshot();
        let filter = format!(
            "space_id=eq.{}&code=eq.{}",
            space_id,
            encode_postgrest_value(&clean_code)
        );
        if let Err(e) = api.delete("invites", &filter).await {
            warn!("Supabase invite delete failed for {}: {}", clean_code, e);
        }
    }

    let _ = state.app.emit(
        "invites:changed",
        serde_json::json!({ "spaceId": space_id.to_string(), "code": clean_code }),
    );
    info!("Invite {} revoked for space {}", clean_code, space_id);
    Ok(())
}

#[tauri::command]
pub async fn invites_redeem(code: String, state: State<'_, AppState>) -> Result<SpaceInfo, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    
    let mut clean = code.trim().trim_start_matches('@');
    if let Some(pos) = clean.find("code=") {
        let after = &clean[pos + 5..];
        let end = after.find('&').unwrap_or(after.len());
        clean = &after[..end];
    }
    if let Some(stripped) = clean.strip_prefix("https://") {
        clean = stripped;
    } else if let Some(stripped) = clean.strip_prefix("http://") {
        clean = stripped;
    } else if let Some(stripped) = clean.strip_prefix("ldchat://") {
        clean = stripped;
    } else if let Some(stripped) = clean.strip_prefix("veilanon://") {
        clean = stripped;
    }
    let domains = [
        "veilanon.com/",
        "www.veilanon.com/",
        "veilanon.com.tr/",
        "www.veilanon.com.tr/",
        "veilanon.online/",
        "www.veilanon.online/",
        "veilanon.info/",
        "www.veilanon.info/",
        "localhost/",
        "127.0.0.1/",
    ];
    for d in domains {
        if let Some(stripped) = clean.strip_prefix(d) {
            clean = stripped;
            break;
        }
    }
    let prefixes = ["invite/", "join/", "c/", "server/", "space/"];
    for p in prefixes {
        if let Some(stripped) = clean.strip_prefix(p) {
            clean = stripped;
            break;
        }
    }
    if let Some(pos) = clean.find('?') {
        clean = &clean[..pos];
    }
    if let Some(pos) = clean.find('#') {
        clean = &clean[..pos];
    }
    let clean_code = validate_invite_or_link_token(clean.trim_end_matches('/').trim())?;

    let mut space_id_opt: Option<Uuid> = None;
    let mut matched_invite_code: Option<(String, u32)> = None;
    let mut redeemed_via_rpc = false;
    let now = chrono::Utc::now();

    // RLS-safe redemption: the SECURITY DEFINER RPC validates the code, the ban
    // state and the usage counter, then inserts the membership. This must run
    // BEFORE any `spaces` read, because private spaces are no longer readable by
    // non-members.
    if config::configured("VEILANON_SUPABASE_URL") {
        super::auth::ensure_supabase_session(&state).await;
        let redeem = {
            let api = state.network.read().await.api_snapshot();
            api.rpc::<serde_json::Value>(
                "redeem_space_invite",
                &serde_json::json!({ "p_code": clean_code }),
            )
            .await
        };
        match redeem {
            Ok(value) => {
                if let Some(sid) = value.as_str().and_then(|s| Uuid::parse_str(s).ok()) {
                    space_id_opt = Some(sid);
                    // The RPC already incremented used_count atomically and inserted membership.
                    matched_invite_code = None;
                    redeemed_via_rpc = true;
                }
            }
            Err(e) => {
                let err_msg = e.to_string().to_lowercase();
                if err_msg.contains("banned") || err_msg.contains("yasak") {
                    return Err(VeilError::InvalidInput(BANNED_JOIN_MESSAGE.into()));
                }
                if err_msg.contains("expired") || err_msg.contains("süresi dolmuş") || err_msg.contains("dolmus") {
                    return Err(VeilError::InvalidInput("Bu davet bağlantısının süresi dolmuş.".into()));
                }
                if err_msg.contains("max uses") || err_msg.contains("limit") || err_msg.contains("kullanım") {
                    return Err(VeilError::InvalidInput("Bu davet bağlantısı kullanım limitine ulaşmış.".into()));
                }
                tracing::debug!("redeem_space_invite RPC unavailable/failed: {}", e);
            }
        }
    }

    // 1. Önce yerel veritabanını kontrol et
    {
        let db = state.db.read().await;
        if let Ok(Some(inv)) = db.get_invite_by_code(clean_code) {
            if inv.expires_at.map(|exp| exp <= now).unwrap_or(false) {
                return Err(VeilError::InvalidInput("Bu davet bağlantısının süresi dolmuş".into()));
            }
            if inv.max_uses.map(|max| max > 0 && inv.used_count >= max).unwrap_or(false) {
                return Err(VeilError::InvalidInput("Bu davet bağlantısı kullanım limitine ulaşmış".into()));
            }
            space_id_opt = Some(inv.space_id);
            matched_invite_code = Some((inv.code.clone(), inv.used_count));
        } else if let Ok(Some(sp)) = db.get_space_by_custom_link(clean_code) {
            space_id_opt = Some(sp.id);
        } else if let Ok(sp_uuid) = Uuid::parse_str(clean_code) {
            if let Ok(Some(sp)) = db.get_space(&sp_uuid) {
                space_id_opt = Some(sp.id);
            }
        }
    }

    // 2. Yerelde bulunamadıysa Supabase üzerinden sorgula
    if space_id_opt.is_none() && config::configured("VEILANON_SUPABASE_URL") {
        // A. invites tablosunda ara
        let inv_filter = format!(
            "code=eq.{}&select=space_id,code,max_uses,used_count,expires_at",
            encode_postgrest_value(&clean_code.to_uppercase())
        );
        if let Ok(rows) = super::auth::select_authenticated::<serde_json::Value>(
            &state,
            "invites",
            &inv_filter,
            None,
            Some(1),
        )
        .await
        {
            if let Some(row) = rows.first() {
                let exp = row.get("expires_at").and_then(parse_remote_timestamp);
                if exp.map(|e| e <= now).unwrap_or(false) {
                    return Err(VeilError::InvalidInput("Bu davet bağlantısının süresi dolmuş".into()));
                }
                let max_uses = row.get("max_uses").and_then(|v| v.as_u64()).filter(|&m| m > 0).map(|m| m as u32);
                let used_count = row.get("used_count").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                if max_uses.map(|max| used_count >= max).unwrap_or(false) {
                    return Err(VeilError::InvalidInput("Bu davet bağlantısı kullanım limitine ulaşmış".into()));
                }
                if let Some(sid_str) = row.get("space_id").and_then(|v| v.as_str()) {
                    if let Ok(sid) = Uuid::parse_str(sid_str) {
                        space_id_opt = Some(sid);
                        let code_val = row
                            .get("code")
                            .and_then(|v| v.as_str())
                            .unwrap_or(clean_code)
                            .to_uppercase();
                        matched_invite_code = Some((code_val, used_count));
                    }
                }
            }
        }

        // B. spaces custom_link veya id ara
        if space_id_opt.is_none() {
            let sp_filter = if let Ok(uuid) = Uuid::parse_str(clean_code) {
                format!("id=eq.{}&select=id", uuid)
            } else {
                format!(
                    "custom_link=eq.{}&select=id",
                    encode_postgrest_value(&clean_code.to_lowercase())
                )
            };
            if let Ok(rows) = super::auth::select_authenticated::<serde_json::Value>(
                &state,
                "spaces",
                &sp_filter,
                None,
                Some(1),
            )
            .await
            {
                if let Some(row) = rows.first() {
                    if let Some(sid_str) = row.get("id").and_then(|v| v.as_str()) {
                        if let Ok(sid) = Uuid::parse_str(sid_str) {
                            space_id_opt = Some(sid);
                        }
                    }
                }
            }
        }
    }

    let space_id = space_id_opt.ok_or_else(|| VeilError::InvalidInput("Geçersiz veya süresi dolmuş davet kodu".into()))?;

    // Ban check BEFORE any join write. The local cache alone can be stale (or
    // wiped on another device), so a configured control plane is asked too.
    {
        let db = state.db.read().await;
        if db.is_banned(&space_id, &identity.id)? {
            return Err(VeilError::InvalidInput(BANNED_JOIN_MESSAGE.into()));
        }
    }
    remote_ban_guard(&state, &space_id, &identity.id).await?;

    // 3. Uzak sunucudan topluluk, kanal ve rol bilgilerini indir.
    // Eksik tek bir satır katılmayı engellemez; o satır atlanır.
    let mut join_space: Option<JoinSpace> = None;
    let mut join_channels: Vec<JoinChannel> = Vec::new();
    let mut join_roles: Vec<JoinRole> = Vec::new();
    if config::configured("VEILANON_SUPABASE_URL") {
        let sp_filter = format!("id=eq.{}&select=id,name,icon_hash,owner_id,custom_link,banner_hash,description,is_public", space_id);
        if let Ok(rows) = super::auth::select_authenticated::<serde_json::Value>(
            &state,
            "spaces",
            &sp_filter,
            None,
            Some(1),
        )
        .await
        {
            if let Some(s) = rows.first() {
                join_space = Some(join_space_from_remote(space_id, s, &identity.id));
            }
        }

        let ch_filter = format!("space_id=eq.{}&select=id,name,channel_type,position,is_nsfw,is_e2ee", space_id);
        if let Ok(ch_rows) = super::auth::select_authenticated::<serde_json::Value>(
            &state,
            "channels",
            &ch_filter,
            Some("position.asc"),
            Some(100),
        )
        .await
        {
            join_channels.extend(ch_rows.iter().filter_map(join_channel_from_remote));
        }

        let r_filter = format!("space_id=eq.{}&select=id,name,color,permissions,position", space_id);
        if let Ok(r_rows) = super::auth::select_authenticated::<serde_json::Value>(
            &state,
            "roles",
            &r_filter,
            Some("position.asc"),
            Some(100),
        )
        .await
        {
            join_roles.extend(r_rows.iter().filter_map(join_role_from_remote));
        }
    }

    // Yerel satır (çevrimdışı davet ya da uzak satır okunamadıysa) tek başına yeterli.
    if join_space.is_none() {
        let db = state.db.read().await;
        if let Some(sp) = db.get_space(&space_id)? {
            join_space = Some(join_space_from_row(&sp));
        }
    }
    let join_space = join_space.ok_or_else(|| {
        VeilError::Network("Topluluk bilgileri alınamadı, lütfen tekrar dene.".into())
    })?;

    // 4. Yerel yazma: uzay + roller + kanallar + üyelik TEK transaction'da.
    {
        let db = state.db.read().await;
        let bundle = JoinBundle {
            space: join_space,
            channels: join_channels,
            roles: join_roles,
            member_id: identity.id,
            member_role_ids: Vec::new(),
        };
        db.upsert_join_bundle(&bundle).map_err(|e| {
            tracing::error!(
                error = ?e,
                space_id = %space_id,
                command = "invites_redeem",
                "local join write failed"
            );
            VeilError::Network(
                "Sunucuya katılırken yerel veritabanı hatası oluştu, lütfen tekrar dene.".into(),
            )
        })?;
    }

    // 5. Supabase membership kaydını ekle ve davet kullanım sayacını artır
    if config::configured("VEILANON_SUPABASE_URL") {
        if !redeemed_via_rpc {
            best_effort_insert(
                &state,
                "memberships",
                serde_json::json!({
                    "user_id": identity.id.to_string(),
                    "space_id": space_id.to_string(),
                }),
            )
            .await;
        }
        // Publish KeyPackages immediately and consume any pending Welcomes/Commits for this space.
        let _ = super::mls::ensure_key_packages_published(&state).await;
        let _ = super::mls::sync_space_inner(&state, &space_id).await;
    }

    if !redeemed_via_rpc {
        if let Some((ref inv_code, prev_uses)) = matched_invite_code {
            {
                let db = state.db.read().await;
                let _ = db.increment_invite_uses(inv_code);
            }
            best_effort_update(
                &state,
                "invites",
                &serde_json::json!({ "used_count": prev_uses.saturating_add(1) }),
                &format!("code=eq.{}", inv_code),
            )
            .await;
        }
    }

    let db = state.db.read().await;
    let row = db.get_space(&space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;
    let _ = state.app.emit("spaces:changed", ());
    info!("Joined space {}", space_id);
    Ok(to_space_info(&row))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetCustomLinkInput {
    pub space_id: String,
    pub link: String,
}

/// Topluluğa özel, bir kez alınabilen kısa bağlantı (sahip). `veilanon.com/join/<link>`
/// ve `veilanon://join/<link>` biçimleriyle davet yerine kullanılabilir.
/// Bağlantı zaten alınmışsa değiştirilemez; boşaltılamaz — bu bilinçli bir
/// tasarım kararıdır (bağlantıyı paylaşanların erişiminin sürpriz biçimde
/// kesilmemesi için).
#[tauri::command]
pub async fn spaces_set_custom_link(
    input: SetCustomLinkInput,
    state: State<'_, AppState>,
) -> Result<SpaceInfo, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&input.space_id)?;

    let link = input.link.trim().to_lowercase();
    if link.is_empty() || link.len() < 2 || link.len() > 32 {
        return Err(VeilError::InvalidInput(
            "Bağlantı 2-32 karakter olmalı (küçük harf, rakam, tire)".into(),
        ));
    }
    if !link
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Err(VeilError::InvalidInput(
            "Bağlantı yalnızca küçük harf, rakam ve tire içerebilir".into(),
        ));
    }

    let row = {
        let db = state.db.read().await;
        let row = db.get_space(&space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;
        if row.owner_id != identity.id {
            return Err(VeilError::PermissionDenied);
        }

        // Aynı link başka bir toplulukta kullanılmış olmasın (local unique + Supabase unique).
        if let Some(other) = db.get_space_by_custom_link(&link)? {
            if other.id != space_id {
                return Err(VeilError::InvalidInput("Bu bağlantı zaten alınmış".into()));
            }
        }

        if !db.set_custom_link(&space_id, &link)? {
            return Err(VeilError::InvalidInput(
                "Bu topluluğun özel bağlantısı zaten var ve bir kez alınabilir".into(),
            ));
        }
        db.get_space(&space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?
    };

    // Kontrol düzlemine yansıt (best-effort; unique index orada da korur).
    // DB guard'ı bıraktıktan sonra ağ çağrısı yapılır.
    best_effort_update(
        &state,
        "spaces",
        &serde_json::json!({ "custom_link": link }),
        &format!("id=eq.{}", space_id),
    )
    .await;

    Ok(to_space_info(&row))
}

// ── Members ─────────────────────────────────────────────────────────────────

/// Reads the space's installed bots.
///
/// The bots migration names the install column `server_id` (the schema calls
/// the app's servers `spaces`), while a few deployments created it as
/// `space_id`. Only a *failed* read falls through to the second name: an empty
/// page is a real "no bots installed" answer and must not trigger a second
/// request that can only fail.
async fn select_bot_install_rows(
    state: &AppState,
    space_id: &Uuid,
) -> Option<Vec<serde_json::Value>> {
    for column in ["server_id", "space_id"] {
        let filter = format!("{column}=eq.{space_id}&select=bot_user_id,permissions");
        match super::auth::select_authenticated::<serde_json::Value>(
            state,
            "server_bots",
            &filter,
            None,
            Some(200),
        )
        .await
        {
            Ok(rows) => return Some(rows),
            Err(e) => {
                warn!(
                    "server_bots read via {} failed for space {}: {}",
                    column, space_id, e
                );
            }
        }
    }
    None
}

/// `users` rows for the installed bots. `bot_description` only exists once the
/// bots migration ran, so the query degrades to the column set every deployment
/// has (and finally to the set the human member sync already relies on). Null
/// bio/custom_status/avatar values are tolerated by the caller.
async fn fetch_bot_user_rows(state: &AppState, bot_ids: &[Uuid]) -> Vec<serde_json::Value> {
    if bot_ids.is_empty() {
        return Vec::new();
    }
    let id_list = bot_ids
        .iter()
        .map(|id| id.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let attempts = [
        format!("id=in.({id_list})&select=id,username,display_name,avatar_hash,banner_hash,bio,custom_status,is_bot,bot_description"),
        format!("id=in.({id_list})&select=id,username,display_name,avatar_hash,banner_hash,bio,custom_status,is_bot"),
        format!("id=in.({id_list})&select=id,username,display_name,avatar_hash,banner_hash,bio,custom_status"),
    ];
    for filter in attempts {
        if let Ok(rows) = super::auth::select_authenticated::<serde_json::Value>(
            state,
            "users",
            &filter,
            None,
            Some(200),
        )
        .await
        {
            return rows;
        }
    }
    Vec::new()
}

/// Role ids held by the bots, from `role_members` rows (`None` = the read
/// failed, so local role ids must be left alone rather than cleared). Bots get
/// roles through the bot API's MANAGE_ROLES path, so this is usually empty.
fn parse_bot_role_map(rows: Vec<serde_json::Value>) -> Vec<(Uuid, Vec<Uuid>)> {
    let mut by_user: std::collections::HashMap<Uuid, Vec<Uuid>> = std::collections::HashMap::new();
    for row in rows {
        let rid = row
            .get("role_id")
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok());
        let uid = row
            .get("user_id")
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok());
        if let (Some(rid), Some(uid)) = (rid, uid) {
            by_user.entry(uid).or_default().push(rid);
        }
    }
    by_user.into_iter().collect()
}

/// Look up which roles each installed bot holds inside `space_role_ids`.
/// Returns `None` if `role_members` query failed so callers leave cached role ids intact.
async fn fetch_bot_role_ids_for_roles(
    state: &AppState,
    space_role_ids: &[String],
    bot_ids: &[Uuid],
) -> Option<Vec<(Uuid, Vec<Uuid>)>> {
    if space_role_ids.is_empty() || bot_ids.is_empty() {
        return Some(Vec::new());
    }
    let bot_list = bot_ids
        .iter()
        .map(|id| id.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let filter = format!(
        "role_id=in.({})&user_id=in.({bot_list})&select=role_id,user_id",
        space_role_ids.join(",")
    );
    let rows = super::auth::select_authenticated::<serde_json::Value>(
        state,
        "role_members",
        &filter,
        None,
        Some(500),
    )
    .await
    .ok()?;
    Some(parse_bot_role_map(rows))
}

/// Distinct bot user ids from `server_bots` rows, independent of whether the
/// install query used the canonical `server_id` or the legacy `space_id` column.
fn bot_install_ids(rows: &[serde_json::Value]) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = rows
        .iter()
        .filter_map(|row| {
            row.get("bot_user_id")
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok())
        })
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// Mirrors a space's installed bots into the local DB.
///
/// ROOT CAUSE of the missing bots in the member list: the `bot-api` invite
/// route only writes `server_bots` (+ a `users` row with `is_bot = true`); it
/// never creates a `memberships` row, so a member list built from memberships
/// can never contain a bot. Here the install becomes a normal local member:
/// cached profile (`is_bot`, description), `space_members` row, roles and an
/// always-online presence, so every later local/offline read lists it too.
/// Mirror fetched bot `users`, optional role ids, and retired installs into SQLite.
fn apply_bot_sync_to_db(
    db: &crate::db::Database,
    space_id: &Uuid,
    installed: &[Uuid],
    user_rows: &[serde_json::Value],
    bot_roles: Option<Vec<(Uuid, Vec<Uuid>)>>,
    retire_missing: bool,
) {
    for u in user_rows {
        let Some(uid) = u
            .get("id")
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok())
        else {
            continue;
        };
        let username = u
            .get("username")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let display_name = u
            .get("display_name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let username = if username.is_empty() {
            format!("bot-{}", &uid.to_string()[..8])
        } else {
            username.to_string()
        };
        let display_name = if display_name.is_empty() {
            username.clone()
        } else {
            display_name.to_string()
        };
        let avatar_hash = u
            .get("avatar_hash")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        let description = u
            .get("bot_description")
            .and_then(|v| v.as_str())
            .or_else(|| u.get("bio").and_then(|v| v.as_str()))
            .filter(|s| !s.is_empty());

        let _ = db.upsert_bot_profile(&uid, &username, &display_name, avatar_hash, description);
        let _ = db.add_space_member(space_id, &uid);
        let _ = db.update_presence(&uid, "online");
    }

    if !installed.is_empty() && user_rows.is_empty() {
        warn!(
            "Installed bots for space {} could not be read from users; keeping the cached bot members",
            space_id
        );
    }

    if !installed.is_empty() && !user_rows.is_empty() {
        if let Some(bot_roles) = bot_roles {
            let by_user: std::collections::HashMap<Uuid, Vec<Uuid>> = bot_roles.into_iter().collect();
            let mirrored: Vec<Uuid> = user_rows
                .iter()
                .filter_map(|row| {
                    row.get("id")
                        .and_then(|v| v.as_str())
                        .and_then(|s| Uuid::parse_str(s).ok())
                })
                .collect();
            for bot_id in installed.iter().filter(|id| mirrored.contains(id)) {
                let role_ids = by_user.get(bot_id).cloned().unwrap_or_default();
                let _ = db.update_space_member_roles(space_id, bot_id, &role_ids);
            }
        }
    }

    if retire_missing {
        for uid in db.list_space_bot_member_ids(space_id).unwrap_or_default() {
            if !installed.contains(&uid) {
                let _ = db.remove_space_member(space_id, &uid);
            }
        }
    }
}

fn deduped_member_infos(
    db: &crate::db::Database,
    space_id: &Uuid,
    viewer_id: Option<&Uuid>,
) -> VeilResult<Vec<MemberInfo>> {
    let rows = db.list_space_members(space_id)?;
    let mut seen: std::collections::HashSet<Uuid> = std::collections::HashSet::new();
    let members = rows
        .iter()
        .filter(|row| seen.insert(row.user_id))
        .map(|row| to_member_info(row, viewer_id))
        .collect();
    Ok(members)
}

/// Fast SQLite-only read of cached server members so UI renders immediately on channel/server switch.
#[tauri::command]
pub async fn members_list_local(
    space_id: String,
    state: State<'_, AppState>,
) -> Result<Vec<MemberInfo>, VeilError> {
    let identity = state.get_or_restore_identity().await.ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&space_id)?;
    let db = state.db.read().await;
    deduped_member_infos(&db, &space_id, Some(&identity.id))
}

#[tauri::command]
pub async fn members_list(space_id: String, state: State<'_, AppState>) -> Result<Vec<MemberInfo>, VeilError> {
    let identity = state.get_or_restore_identity().await.ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&space_id)?;

    if config::configured("VEILANON_SUPABASE_URL") {
        let app_state = state.inner();
        let memberships_filter = format!("space_id=eq.{}&select=user_id,timeout_until", space_id);
        let roles_filter = format!("space_id=eq.{}&select=id,space_id,name,color,permissions,position", space_id);

        // Round 1: fetch memberships, roles, and bot installs concurrently.
        let (memberships_res, roles_res, bot_installs_opt) = tokio::join!(
            super::auth::select_authenticated::<serde_json::Value>(
                app_state,
                "memberships",
                &memberships_filter,
                None,
                Some(200),
            ),
            super::auth::select_authenticated::<serde_json::Value>(
                app_state,
                "roles",
                &roles_filter,
                Some("position.asc"),
                Some(100),
            ),
            select_bot_install_rows(app_state, &space_id),
        );

        let now = chrono::Utc::now().timestamp();
        let mut user_ids: Vec<String> = Vec::new();
        let mut timeout_updates: Vec<(Uuid, Option<i64>)> = Vec::new();
        if let Ok(memberships) = &memberships_res {
            for m in memberships {
                if let Some(uid_str) = m.get("user_id").and_then(|v| v.as_str()) {
                    user_ids.push(uid_str.to_string());
                    if let Ok(uid) = Uuid::parse_str(uid_str) {
                        let until_ts = m
                            .get("timeout_until")
                            .and_then(parse_remote_timestamp)
                            .map(|dt| dt.timestamp())
                            .filter(|t| *t > now);
                        timeout_updates.push((uid, until_ts));
                    }
                }
            }
            user_ids.sort();
            user_ids.dedup();
        }

        // Persist Round 1 roles & timeouts and collect up-to-date role IDs before Round 2.
        let space_role_ids: Vec<String> = {
            let db = state.db.read().await;
            if let Ok(remote_roles) = roles_res {
                for r in remote_roles {
                    if let (Some(id_str), Some(name)) = (
                        r.get("id").and_then(|v| v.as_str()),
                        r.get("name").and_then(|v| v.as_str()),
                    ) {
                        if let Ok(id) = Uuid::parse_str(id_str) {
                            let color = r.get("color").and_then(|v| v.as_str());
                            let position = r.get("position").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                            let perms = permissions_from_value(
                                r.get("permissions").unwrap_or(&serde_json::Value::Null),
                            );
                            let _ = db.upsert_role(&id, &space_id, name, color, &perms, position);
                        }
                    }
                }
            }
            for (uid, until_ts) in timeout_updates {
                let _ = db.set_member_timeout(&space_id, &uid, until_ts);
            }
            db.list_roles(&space_id)
                .unwrap_or_default()
                .into_iter()
                .map(|r| r.id.to_string())
                .collect()
        };

        let installed_bots: Vec<Uuid> = bot_installs_opt
            .as_deref()
            .map(bot_install_ids)
            .unwrap_or_default();

        // Round 2: fetch users, role_members, presence, bot users, and bot roles concurrently.
        let (users_res, role_members_res, presences_res, bot_user_rows, bot_roles_opt) = tokio::join!(
            async {
                if user_ids.is_empty() {
                    return Ok(Vec::new());
                }
                let users_filter_full = format!(
                    "id=in.({})&select=id,username,display_name,avatar_hash,banner_hash,bio,custom_status,profile_gradient,total_game_seconds,total_music_seconds,show_activity_badges,unique_games_count,unique_artists_count",
                    user_ids.join(",")
                );
                match super::auth::select_authenticated::<serde_json::Value>(
                    app_state,
                    "users",
                    &users_filter_full,
                    None,
                    Some(200),
                )
                .await
                {
                    Ok(rows) => Ok(rows),
                    Err(_) => {
                        let users_filter_fallback = format!(
                            "id=in.({})&select=id,username,display_name,avatar_hash,banner_hash,bio,custom_status",
                            user_ids.join(",")
                        );
                        super::auth::select_authenticated::<serde_json::Value>(
                            app_state,
                            "users",
                            &users_filter_fallback,
                            None,
                            Some(200),
                        )
                        .await
                    }
                }
            },
            async {
                if user_ids.is_empty() || space_role_ids.is_empty() {
                    return Ok(Vec::new());
                }
                let role_members_filter = format!("role_id=in.({})", space_role_ids.join(","));
                super::auth::select_authenticated::<serde_json::Value>(
                    app_state,
                    "role_members",
                    &role_members_filter,
                    None,
                    Some(500),
                )
                .await
            },
            async {
                if user_ids.is_empty() {
                    return Ok(Vec::new());
                }
                let presence_filter = format!(
                    "user_id=in.({})&select=user_id,status,heartbeat_at,last_seen",
                    user_ids.join(",")
                );
                super::auth::select_authenticated::<serde_json::Value>(
                    app_state,
                    "presence",
                    &presence_filter,
                    None,
                    Some(200),
                )
                .await
            },
            async {
                if installed_bots.is_empty() {
                    Vec::new()
                } else {
                    fetch_bot_user_rows(app_state, &installed_bots).await
                }
            },
            async {
                if installed_bots.is_empty() {
                    Some(Vec::new())
                } else {
                    fetch_bot_role_ids_for_roles(app_state, &space_role_ids, &installed_bots).await
                }
            }
        );

        let modified = state.role_members_modified.read().await;
        let mut profile_items: Vec<crate::db::MemberProfileSyncItem> = Vec::new();
        let mut role_assignments: Vec<(Uuid, Vec<Uuid>)> = Vec::new();
        let mut presence_updates: Vec<(Uuid, String)> = Vec::new();

        if !user_ids.is_empty() {
            if let Ok(users) = users_res {
                profile_items.reserve(users.len());
                for u in users {
                    if let (Some(uid_str), Some(uname), Some(disp)) = (
                        u.get("id").and_then(|v| v.as_str()),
                        u.get("username").and_then(|v| v.as_str()),
                        u.get("display_name").and_then(|v| v.as_str()),
                    ) {
                        if let Ok(uid) = Uuid::parse_str(uid_str) {
                            let has_gradient = u.get("profile_gradient").is_some();
                            let profile_gradient = u
                                .get("profile_gradient")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty() && *s != "none")
                                .map(str::to_string);
                            let (game_seconds, music_seconds, show_badges) =
                                super::auth::extract_user_badge_fields(&u);
                            let (unique_games, unique_artists) =
                                super::auth::extract_user_discovery_counts(&u);
                            profile_items.push(crate::db::MemberProfileSyncItem {
                                user_id: uid,
                                username: uname.to_string(),
                                display_name: disp.to_string(),
                                avatar_hash: u.get("avatar_hash").and_then(|v| v.as_str()).map(str::to_string),
                                banner_hash: u.get("banner_hash").and_then(|v| v.as_str()).map(str::to_string),
                                bio: u.get("bio").and_then(|v| v.as_str()).map(str::to_string),
                                custom_status: u.get("custom_status").and_then(|v| v.as_str()).map(str::to_string),
                                has_gradient,
                                profile_gradient,
                                game_seconds,
                                music_seconds,
                                show_badges,
                                unique_games,
                                unique_artists,
                            });
                        }
                    }
                }
            }

            if !space_role_ids.is_empty() {
                if let Ok(rm_rows) = role_members_res {
                    let mut user_roles_map: std::collections::HashMap<Uuid, Vec<Uuid>> =
                        std::collections::HashMap::new();
                    for uid_str in &user_ids {
                        if let Ok(uid) = Uuid::parse_str(uid_str) {
                            user_roles_map.insert(uid, Vec::new());
                        }
                    }
                    for rm in rm_rows {
                        if let (Some(rid_str), Some(uid_str)) = (
                            rm.get("role_id").and_then(|v| v.as_str()),
                            rm.get("user_id").and_then(|v| v.as_str()),
                        ) {
                            if let (Ok(rid), Ok(uid)) =
                                (Uuid::parse_str(rid_str), Uuid::parse_str(uid_str))
                            {
                                user_roles_map.entry(uid).or_default().push(rid);
                            }
                        }
                    }
                    for (uid, rids) in user_roles_map {
                        let key = format!("{}:{}", space_id, uid);
                        if let Some(last_mod) = modified.get(&key) {
                            if last_mod.elapsed().as_secs() < 5 {
                                continue;
                            }
                        }
                        role_assignments.push((uid, rids));
                    }
                }
            }

            if let Ok(presences) = presences_res {
                let now_utc = chrono::Utc::now();
                presence_updates.reserve(presences.len());
                for p in presences {
                    if let Some(uid_str) = p.get("user_id").and_then(|v| v.as_str()) {
                        if let Ok(uid) = Uuid::parse_str(uid_str) {
                            let mut status_str =
                                p.get("status").and_then(|v| v.as_str()).unwrap_or("offline");
                            if status_str != "offline" && status_str != "invisible" {
                                let hb_str = p
                                    .get("heartbeat_at")
                                    .or_else(|| p.get("last_seen"))
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("");
                                if !hb_str.is_empty() {
                                    if let Ok(hb_time) =
                                        chrono::DateTime::parse_from_rfc3339(hb_str)
                                    {
                                        if (now_utc - hb_time.with_timezone(&chrono::Utc))
                                            .num_seconds()
                                            > 90
                                        {
                                            status_str = "offline";
                                        }
                                    } else {
                                        status_str = "offline";
                                    }
                                } else {
                                    status_str = "offline";
                                }
                            }
                            if status_str == "invisible" {
                                status_str = "offline";
                            }
                            presence_updates.push((uid, status_str.to_string()));
                        }
                    }
                }
            }
        }
        drop(modified);

        let db = state.db.read().await;
        if !profile_items.is_empty() || !role_assignments.is_empty() || !presence_updates.is_empty() {
            let _ = db.apply_members_sync_batch(
                &space_id,
                &profile_items,
                &role_assignments,
                &presence_updates,
            );
        }

        if bot_installs_opt.is_some() {
            apply_bot_sync_to_db(
                &db,
                &space_id,
                &installed_bots,
                &bot_user_rows,
                bot_roles_opt,
                true,
            );
        }

        return deduped_member_infos(&db, &space_id, Some(&identity.id));
    }

    let db = state.db.read().await;
    deduped_member_infos(&db, &space_id, Some(&identity.id))
}

#[tauri::command]
pub async fn members_update(
    input: MemberUpdateInput,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&input.space_id)?;
    let user_id = Uuid::parse_str(&input.user_id).map_err(|_| VeilError::InvalidInput("Invalid user ID".into()))?;

    let role_ids: Vec<Uuid> = input
        .role_ids
        .iter()
        .filter_map(|s| Uuid::parse_str(s).ok())
        .collect();

    // All checks/reads/writes happen under ONE short DB guard. The guard is
    // dropped before any network await (and is never re-acquired while held).
    let space_role_ids: Vec<String> = {
        let db = state.db.read().await;
        let space = db.get_space(&space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;

        // Moderasyon ve hiyerarşi kontrolü
        let is_owner = space.owner_id == identity.id || space.is_owner;
        if !is_owner {
            if !can_moderate_target(&db, &space_id, &identity.id, &user_id, "manage_roles")? {
                return Err(VeilError::PermissionDenied);
            }

            // Çağıran kişi kendi en yüksek rolünden eşit veya daha yüksek bir rolü veremez/alamaz (sahip hariç)
            let caller_rank = get_user_highest_role_position(&db, &space_id, &identity.id)?;
            let all_roles = db.list_roles(&space_id)?;
            for role in &all_roles {
                if role_ids.contains(&role.id) && role.position >= caller_rank {
                    return Err(VeilError::PermissionDenied);
                }
            }
        }

        db.update_space_member_roles(&space_id, &user_id, &role_ids)?;

        db.list_roles(&space_id)
            .unwrap_or_default()
            .iter()
            .map(|r| r.id.to_string())
            .collect()
    };

    // Record timestamp so members_list skips Supabase overwrite for 5s
    {
        let mut modified = state.role_members_modified.write().await;
        modified.insert(format!("{}:{}", space_id, user_id), Instant::now());
    }

    if config::configured("VEILANON_SUPABASE_URL") {
        let api = state.network.read().await.api_snapshot();
        if !space_role_ids.is_empty() {
            if let Err(e) = api
                .delete("role_members", &format!("user_id=eq.{}&role_id=in.({})", user_id, space_role_ids.join(",")))
                .await
            {
                warn!("Supabase role_members delete failed for user {}: {}", user_id, e);
            }
        }
        for r_id in &role_ids {
            if let Err(e) = api
                .upsert(
                    "role_members",
                    &serde_json::json!({
                        "role_id": r_id.to_string(),
                        "user_id": user_id.to_string(),
                        "space_id": space_id.to_string(),
                    }),
                    "role_id,user_id",
                )
                .await
            {
                warn!("Supabase role_members upsert failed for role {}: {}", r_id, e);
            }
        }
    }

    let _ = state.app.emit("roles:changed", serde_json::json!({ "spaceId": space_id.to_string() }));
    let _ = state.app.emit("members:changed", serde_json::json!({ "spaceId": space_id.to_string(), "userId": user_id.to_string() }));
    Ok(())
}

// ── Moderation (kick / ban / timeout) ────────────────────────────────────────

/// Üyeyi topluluktan çıkarır (sahip veya kick_members izni + hiyerarşi üstünlüğü).
#[tauri::command]
pub async fn spaces_kick_member(
    input: BanInput,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&input.space_id)?;
    let user_id = Uuid::parse_str(&input.user_id).map_err(|_| VeilError::InvalidInput("Invalid user ID".into()))?;
    if user_id == identity.id {
        return Err(VeilError::InvalidInput("Kendi kendini atamazsın".into()));
    }

    let db = state.db.read().await;
    let space = db.get_space(&space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;
    if space.owner_id == user_id {
        return Err(VeilError::InvalidInput("Sahip atılamaz".into()));
    }
    if !can_moderate_target(&db, &space_id, &identity.id, &user_id, "kick_members")? {
        return Err(VeilError::PermissionDenied);
    }
    if !db.is_space_member(&space_id, &user_id)? {
        return Err(VeilError::InvalidInput("Bu kullanıcı üye değil".into()));
    }
    db.remove_space_member(&space_id, &user_id)?;
    drop(db);

    best_effort_delete(&state, "memberships", &format!("user_id=eq.{}&space_id=eq.{}", user_id, space_id)).await;
    super::mls::revoke_member_from_space_channels(&state, &space_id, &user_id).await;
    info!("Member kicked");
    Ok(())
}

/// Üyeyi yasaklar: üyelik silinir + ban listesine eklenir (davetle bile dönemez).
#[tauri::command]
pub async fn spaces_ban_member(
    input: BanInput,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&input.space_id)?;
    let user_id = Uuid::parse_str(&input.user_id).map_err(|_| VeilError::InvalidInput("Invalid user ID".into()))?;
    if user_id == identity.id {
        return Err(VeilError::InvalidInput("Kendi kendini yasaklayamazsın".into()));
    }

    let db = state.db.read().await;
    let space = db.get_space(&space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;
    if space.owner_id == user_id {
        return Err(VeilError::InvalidInput("Sahip yasaklanamaz".into()));
    }
    if !can_moderate_target(&db, &space_id, &identity.id, &user_id, "ban_members")? {
        return Err(VeilError::PermissionDenied);
    }
    db.ban_member(&space_id, &user_id, &identity.id, input.reason.as_deref())?;
    if db.is_space_member(&space_id, &user_id)? {
        db.remove_space_member(&space_id, &user_id)?;
    }
    drop(db);

    best_effort_insert(
        &state,
        "bans",
        serde_json::json!({
            "space_id": space_id.to_string(),
            "user_id": user_id.to_string(),
            "banned_by": identity.id.to_string(),
            "reason": input.reason,
        }),
    )
    .await;
    best_effort_delete(&state, "memberships", &format!("user_id=eq.{}&space_id=eq.{}", user_id, space_id)).await;
    super::mls::revoke_member_from_space_channels(&state, &space_id, &user_id).await;
    info!("Member banned");
    Ok(())
}

/// Banı kaldırır (sahip veya ban_members izni).
#[tauri::command]
pub async fn spaces_unban_member(
    input: BanInput,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&input.space_id)?;
    let user_id = Uuid::parse_str(&input.user_id).map_err(|_| VeilError::InvalidInput("Invalid user ID".into()))?;

    let db = state.db.read().await;
    let space = db.get_space(&space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;
    if space.owner_id != identity.id && !space.is_owner && !can_moderate(&db, &space_id, &identity.id, "ban_members")? {
        return Err(VeilError::PermissionDenied);
    }
    db.unban_member(&space_id, &user_id)?;
    drop(db);

    best_effort_delete(&state, "bans", &format!("user_id=eq.{}&space_id=eq.{}", user_id, space_id)).await;
    info!("Member unbanned");
    Ok(())
}

/// Geçici susturma: belirtilen süreye kadar mesaj gönderimi engellenir.
/// `until` = 0 veya geçmiş bir değer susturmayı kaldırır.
#[tauri::command]
pub async fn spaces_timeout_member(
    input: TimeoutInput,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&input.space_id)?;
    let user_id = Uuid::parse_str(&input.user_id).map_err(|_| VeilError::InvalidInput("Invalid user ID".into()))?;
    if user_id == identity.id {
        return Err(VeilError::InvalidInput("Kendi kendine süre veremezsin".into()));
    }

    let db = state.db.read().await;
    let space = db.get_space(&space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;
    if space.owner_id == user_id {
        return Err(VeilError::InvalidInput("Sahibe süre verilemez".into()));
    }
    if !can_moderate_target(&db, &space_id, &identity.id, &user_id, "timeout_members")? {
        return Err(VeilError::PermissionDenied);
    }
    let now = chrono::Utc::now().timestamp();
    let until = input.until.filter(|u| *u > now);
    db.set_member_timeout(&space_id, &user_id, until)?;
    drop(db);

    let timeout_iso: serde_json::Value = until
        .and_then(|u| chrono::DateTime::from_timestamp(u, 0))
        .map(|dt| serde_json::Value::String(dt.to_rfc3339()))
        .unwrap_or(serde_json::Value::Null);
    best_effort_update(
        &state,
        "memberships",
        &serde_json::json!({ "timeout_until": timeout_iso }),
        &format!("user_id=eq.{}&space_id=eq.{}", user_id, space_id),
    )
    .await;
    info!("Member timed out");
    Ok(())
}

/// Yasaklı üyelerin listesi (sahip veya ban_members izni).
#[tauri::command]
pub async fn spaces_bans_list(
    space_id: String,
    state: State<'_, AppState>,
) -> Result<Vec<BanInfo>, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let space_id = parse_space_id(&space_id)?;

    let db = state.db.read().await;
    let space = db.get_space(&space_id)?.ok_or(VeilError::InvalidInput("Space not found".into()))?;
    if space.owner_id != identity.id && !space.is_owner && !can_moderate(&db, &space_id, &identity.id, "ban_members")? {
        return Ok(Vec::new());
    }
    let rows = db.list_bans(&space_id)?;
    Ok(rows.iter().map(to_ban_info).collect())
}

/// Keşfet & Arama: Toplulukları arama ve listeleme (Yerel + Supabase)
#[tauri::command]
pub async fn spaces_search_public(
    query: Option<String>,
    state: State<'_, AppState>,
) -> Result<Vec<SpaceInfo>, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let my_user_id = identity.as_ref().map(|id| id.id.to_string()).unwrap_or_default();

    let q = query.unwrap_or_default().trim().to_lowercase();
    let mut discovered: std::collections::HashMap<Uuid, SpaceInfo> = std::collections::HashMap::new();

    if config::configured("VEILANON_SUPABASE_URL") {
        let api = state.network.read().await.api_snapshot();
        let sanitized_q: String = q
            .chars()
            .filter(|c| !matches!(c, ',' | '(' | ')' | '*' | '%' | '&' | '=' | '\\'))
            .take(64)
            .collect();
        let encoded_q: String = sanitized_q
            .bytes()
            .flat_map(|b| match b {
                b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => vec![b as char],
                b' ' => vec!['%', '2', '0'],
                other => format!("%{:02X}", other).chars().collect(),
            })
            .collect();
        let filter = if encoded_q.is_empty() {
            "is_public=eq.true&select=id,name,icon_hash,owner_id,custom_link,banner_hash,description,is_public".to_string()
        } else {
            format!(
                "is_public=eq.true&or=(name.ilike.%25{}%25,custom_link.ilike.%25{}%25)&select=id,name,icon_hash,owner_id,custom_link,banner_hash,description,is_public",
                encoded_q, encoded_q
            )
        };
        if let Ok(remote_spaces) = api.select::<serde_json::Value>("spaces", &filter, None, Some(50)).await {
            let space_ids: Vec<String> = remote_spaces.iter().filter_map(|s| s.get("id").and_then(|v| v.as_str()).map(str::to_string)).collect();
            let mut member_counts: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
            if !space_ids.is_empty() {
                let m_filter = format!("space_id=in.({})&select=space_id", space_ids.join(","));
                if let Ok(memberships) = api.select::<serde_json::Value>("memberships", &m_filter, None, Some(500)).await {
                    for m in &memberships {
                        if let Some(sid) = m.get("space_id").and_then(|v| v.as_str()) {
                            *member_counts.entry(sid.to_string()).or_insert(0) += 1;
                        }
                    }
                }
            }

            for s in remote_spaces {
                if let (Some(id_str), Some(name)) = (s.get("id").and_then(|v| v.as_str()), s.get("name").and_then(|v| v.as_str())) {
                    if let Ok(id) = Uuid::parse_str(id_str) {
                        let icon = s.get("icon_hash").and_then(|v| v.as_str()).map(str::to_string);
                        let owner_str = s.get("owner_id").and_then(|v| v.as_str()).unwrap_or("");
                        let is_owner = !my_user_id.is_empty() && owner_str == my_user_id;
                        let link = s.get("custom_link").and_then(|v| v.as_str()).map(str::to_string);
                        let banner = s.get("banner_hash").and_then(|v| v.as_str()).map(str::to_string);
                        let desc = s.get("description").and_then(|v| v.as_str()).map(str::to_string);
                        let count = member_counts.get(id_str).copied().unwrap_or(1);

                        discovered.insert(id, SpaceInfo {
                            id: id.to_string(),
                            name: name.to_string(),
                            icon_hash: icon,
                            owner_id: owner_str.to_string(),
                            member_count: count,
                            is_owner,
                            my_roles: if is_owner { vec!["Owner".into()] } else { Vec::new() },
                            banner_hash: banner,
                            description: desc,
                            custom_link: link,
                            is_public: s.get("is_public").and_then(|v| v.as_bool()).unwrap_or(true),
                        });
                    }
                }
            }
        }
    }

    let db = state.db.read().await;
    if let Ok(spaces) = db.list_spaces() {
        for s in spaces {
            if s.id == Uuid::nil() || !s.is_public { continue; }
            if q.is_empty()
                || s.name.to_lowercase().contains(&q)
                || s.description.as_ref().map(|d| d.to_lowercase().contains(&q)).unwrap_or(false)
                || s.custom_link.as_ref().map(|l| l.to_lowercase().contains(&q)).unwrap_or(false)
            {
                discovered.insert(s.id, to_space_info(&s));
            }
        }
    }

    let mut result: Vec<SpaceInfo> = discovered.into_values().collect();
    result.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(result)
}

/// Yerel `spaces` satırını katılma paketinin uzay parçasına çevir.
fn join_space_from_row(sp: &SpaceRow) -> JoinSpace {
    JoinSpace {
        id: sp.id,
        name: sp.name.clone(),
        icon_hash: sp.icon_hash.clone(),
        owner_id: sp.owner_id,
        banner_hash: sp.banner_hash.clone(),
        description: sp.description.clone(),
        custom_link: sp.custom_link.clone(),
        is_public: sp.is_public,
    }
}

/// Supabase `spaces` satırından katılma paketinin uzay parçası. Eksik alan
/// varsayılana düşer — tek eksik kolon katılmayı engellemez.
fn join_space_from_remote(id: Uuid, s: &serde_json::Value, fallback_owner: &Uuid) -> JoinSpace {
    let owner_id = s
        .get("owner_id")
        .and_then(|v| v.as_str())
        .and_then(|v| Uuid::parse_str(v).ok())
        .unwrap_or(*fallback_owner);
    JoinSpace {
        id,
        name: s
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|n| !n.is_empty())
            .unwrap_or("Topluluk")
            .to_string(),
        icon_hash: s.get("icon_hash").and_then(|v| v.as_str()).map(str::to_string),
        owner_id,
        banner_hash: s.get("banner_hash").and_then(|v| v.as_str()).map(str::to_string),
        description: s.get("description").and_then(|v| v.as_str()).map(str::to_string),
        custom_link: s.get("custom_link").and_then(|v| v.as_str()).map(str::to_string),
        is_public: s.get("is_public").and_then(|v| v.as_bool()).unwrap_or(true),
    }
}

/// Uzak kanal satırı; eksik `id`/`name` satırı atlar, diğer alanlar varsayılana düşer.
fn join_channel_from_remote(ch: &serde_json::Value) -> Option<JoinChannel> {
    let id = Uuid::parse_str(ch.get("id")?.as_str()?).ok()?;
    let name = ch.get("name")?.as_str()?.to_string();
    let ctype = ChannelType::from_db_string(
        ch.get("channel_type").and_then(|v| v.as_str()).unwrap_or("text"),
    );
    Some(JoinChannel {
        id,
        name,
        channel_type: ctype.to_db_string(),
        position: ch.get("position").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
        is_nsfw: ch.get("is_nsfw").and_then(|v| v.as_bool()).unwrap_or(false),
        is_e2ee: ch.get("is_e2ee").and_then(|v| v.as_bool()).unwrap_or(true),
    })
}

/// Uzak rol satırı; eksik `id`/`name` satırı atlar.
fn join_role_from_remote(r: &serde_json::Value) -> Option<JoinRole> {
    let id = Uuid::parse_str(r.get("id")?.as_str()?).ok()?;
    let name = r.get("name")?.as_str()?.to_string();
    Some(JoinRole {
        id,
        name,
        color: r.get("color").and_then(|v| v.as_str()).map(str::to_string),
        permissions: permissions_from_value(
            r.get("permissions").unwrap_or(&serde_json::Value::Null),
        ),
        position: r.get("position").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
    })
}

/// Açık / Özel bağlantı ile topluluğa katıl
#[tauri::command]
pub async fn spaces_join_public(
    space_id_or_link: String,
    state: State<'_, AppState>,
) -> Result<SpaceInfo, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let trimmed = space_id_or_link.trim().trim_start_matches('@');
    let trimmed = if let Some(stripped) = trimmed.strip_prefix("https://veilanon.com/join/") {
        stripped
    } else if let Some(stripped) = trimmed.strip_prefix("ldchat://join/") {
        stripped
    } else if let Some(stripped) = trimmed.strip_prefix("veilanon://join/") {
        stripped
    } else {
        trimmed
    };

    let trimmed = validate_invite_or_link_token(trimmed)?;

    let mut space_id_opt: Option<Uuid> = None;
    let mut join_space: Option<JoinSpace> = None;

    // 1. Önce yerel veritabanında ara
    {
        let db = state.db.read().await;
        let found = if let Ok(uuid) = Uuid::parse_str(trimmed) {
            db.get_space(&uuid).ok().flatten()
        } else {
            db.get_space_by_custom_link(trimmed).ok().flatten()
        };
        if let Some(sp) = found {
            if !sp.is_public && sp.owner_id != identity.id && !db.is_space_member(&sp.id, &identity.id).unwrap_or(false) {
                return Err(VeilError::PermissionDenied);
            }
            space_id_opt = Some(sp.id);
            join_space = Some(join_space_from_row(&sp));
        }
    }

    // 2. Yerelde bulunamazsa Supabase üzerinden sorgula
    if space_id_opt.is_none() && config::configured("VEILANON_SUPABASE_URL") {
        let api = state.network.read().await.api_snapshot();
        let filter = if let Ok(uuid) = Uuid::parse_str(trimmed) {
            format!("id=eq.{}&select=id,name,icon_hash,owner_id,custom_link,banner_hash,description,is_public", uuid)
        } else {
            format!(
                "custom_link=eq.{}&select=id,name,icon_hash,owner_id,custom_link,banner_hash,description,is_public",
                encode_postgrest_value(&trimmed.to_lowercase())
            )
        };
        if let Ok(rows) = api.select::<serde_json::Value>("spaces", &filter, None, Some(1)).await {
            if let Some(s) = rows.first() {
                let is_pub = s.get("is_public").and_then(|v| v.as_bool()).unwrap_or(true);
                let owner_str = s.get("owner_id").and_then(|v| v.as_str()).unwrap_or("");
                if !is_pub && owner_str != identity.id.to_string() {
                    return Err(VeilError::InvalidInput("Bu topluluk yalnızca davet bağlantısı ile katılıma açıktır.".into()));
                }
                if let Some(sid_str) = s.get("id").and_then(|v| v.as_str()) {
                    if let Ok(sid) = Uuid::parse_str(sid_str) {
                        space_id_opt = Some(sid);
                        join_space = Some(join_space_from_remote(sid, s, &identity.id));
                    }
                }
            }
        }
    }

    let space_id = space_id_opt.ok_or_else(|| VeilError::InvalidInput("Topluluk bulunamadı veya bağlantı geçersiz".into()))?;
    let join_space = join_space.ok_or_else(|| {
        VeilError::Network("Topluluk bilgileri alınamadı, lütfen tekrar dene.".into())
    })?;

    // Ban check BEFORE any join write. The local cache alone can be stale (or
    // wiped on another device), so a configured control plane is asked too.
    {
        let db = state.db.read().await;
        if db.is_banned(&space_id, &identity.id)? {
            return Err(VeilError::InvalidInput(BANNED_JOIN_MESSAGE.into()));
        }
    }
    remote_ban_guard(&state, &space_id, &identity.id).await?;

    // 3. Kanalları ve rolleri Supabase'den indir (eksik satır katılmayı engellemez)
    let mut join_channels: Vec<JoinChannel> = Vec::new();
    let mut join_roles: Vec<JoinRole> = Vec::new();
    if config::configured("VEILANON_SUPABASE_URL") {
        let api = state.network.read().await.api_snapshot();
        let ch_filter = format!("space_id=eq.{}&select=id,name,channel_type,position,is_nsfw,is_e2ee", space_id);
        if let Ok(ch_rows) = api.select::<serde_json::Value>("channels", &ch_filter, Some("position.asc"), Some(100)).await {
            join_channels.extend(ch_rows.iter().filter_map(join_channel_from_remote));
        }

        let r_filter = format!("space_id=eq.{}&select=id,name,color,permissions,position", space_id);
        if let Ok(r_rows) = api.select::<serde_json::Value>("roles", &r_filter, Some("position.asc"), Some(100)).await {
            join_roles.extend(r_rows.iter().filter_map(join_role_from_remote));
        }
    }

    // 4. Yerel yazma: topluluk + roller + kanallar + üyelik TEK transaction'da.
    // Üyelik ve uzay yazımı burada bölünemez.
    {
        let db = state.db.read().await;
        let bundle = JoinBundle {
            space: join_space,
            channels: join_channels,
            roles: join_roles,
            member_id: identity.id,
            member_role_ids: Vec::new(),
        };
        db.upsert_join_bundle(&bundle).map_err(|e| {
            tracing::error!(
                error = ?e,
                space_id = %space_id,
                command = "spaces_join_public",
                "local join write failed"
            );
            VeilError::Network(
                "Sunucuya katılırken yerel veritabanı hatası oluştu, lütfen tekrar dene.".into(),
            )
        })?;
    }

    // 5. Supabase membership kaydı
    if config::configured("VEILANON_SUPABASE_URL") {
        best_effort_insert(
            &state,
            "memberships",
            serde_json::json!({
                "user_id": identity.id.to_string(),
                "space_id": space_id.to_string(),
            }),
        )
        .await;
        // Publish KeyPackages immediately and consume any pending Welcomes/Commits for this space.
        let _ = super::mls::ensure_key_packages_published(&state).await;
        let _ = super::mls::sync_space_inner(&state, &space_id).await;
    }

    let db = state.db.read().await;
    let updated_row = db.get_space(&space_id)?.ok_or(VeilError::InvalidInput("Topluluk bulunamadı".into()))?;
    let _ = state.app.emit("spaces:changed", ());
    info!("Joined space {}", space_id);
    Ok(to_space_info(&updated_row))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_channel_rows_keep_category_and_dm_types() {
        let id = Uuid::new_v4().to_string();
        let category = serde_json::json!({
            "id": id,
            "name": "Kategori",
            "channel_type": "category",
            "position": 3,
            "is_nsfw": false,
            "is_e2ee": true,
        });
        let parsed = remote_channel_from_value(&category).expect("category row parses");
        assert_eq!(parsed.channel_type.as_deref(), Some("category"));
        assert_eq!(parsed.position, Some(3));

        let dm = serde_json::json!({
            "id": Uuid::new_v4().to_string(),
            "name": "Peer",
            "channel_type": "dm",
        });
        let parsed = remote_channel_from_value(&dm).expect("dm row parses");
        assert_eq!(parsed.channel_type.as_deref(), Some("dm"));
        // Omitted fields stay None so an upsert cannot fabricate defaults.
        assert_eq!(parsed.position, None);
        assert_eq!(parsed.is_nsfw, None);
    }

    #[test]
    fn remote_role_rows_accept_legacy_array_and_canonical_object() {
        let role_id = Uuid::new_v4().to_string();
        let legacy = serde_json::json!({
            "id": role_id,
            "name": "Admin",
            "permissions": ["administrator", "manage_roles"],
            "position": 1,
        });
        let parsed = remote_role_from_value(&legacy).expect("legacy array parses");
        assert!(parsed.permissions.administrator);
        assert!(parsed.permissions.manage_roles);

        let mut canonical = Permissions::default();
        canonical.ban_members = true;
        let object = serde_json::json!({
            "id": Uuid::new_v4().to_string(),
            "name": "Mod",
            "permissions": permissions_to_value(&canonical),
            "position": 2,
        });
        let parsed = remote_role_from_value(&object).expect("canonical object parses");
        assert!(parsed.permissions.ban_members);
        assert!(!parsed.permissions.administrator);

        // Partial object: only the supplied boolean is enabled.
        let partial = serde_json::json!({
            "id": Uuid::new_v4().to_string(),
            "name": "Partial",
            "permissions": { "kickMembers": true },
        });
        let parsed = remote_role_from_value(&partial).expect("partial object parses");
        assert!(parsed.permissions.kick_members);
        assert!(!parsed.permissions.ban_members);
    }

    #[test]
    fn member_info_exposes_is_bot_and_keeps_bots_online() {
        let bot = MemberRow {
            user_id: Uuid::new_v4(),
            username: "helper".into(),
            display_name: "Helper".into(),
            avatar_hash: None,
            profile_gradient: None,
            role_ids: Vec::new(),
            online_status: "offline".into(),
            is_bot: true,
            timeout_until: None,
            total_game_seconds: 0,
            total_music_seconds: 0,
            show_activity_badges: true,
            unique_games_count: 0,
            unique_artists_count: 0,
        };
        let info = to_member_info(&bot, None);
        assert_eq!(info.online_status, "online", "bots are always online");
        let json = serde_json::to_value(&info).expect("MemberInfo serializes");
        // The frontend keys off camelCase `isBot` to render the BOT badge.
        assert_eq!(json["isBot"], serde_json::json!(true));
        assert_eq!(json["onlineStatus"], serde_json::json!("online"));

        let human = MemberRow {
            user_id: Uuid::new_v4(),
            username: "peer".into(),
            display_name: "Peer".into(),
            avatar_hash: None,
            profile_gradient: None,
            role_ids: Vec::new(),
            online_status: "away".into(),
            is_bot: false,
            timeout_until: None,
            total_game_seconds: 0,
            total_music_seconds: 0,
            show_activity_badges: true,
            unique_games_count: 0,
            unique_artists_count: 0,
        };
        let info = to_member_info(&human, None);
        assert_eq!(info.online_status, "away");
        let json = serde_json::to_value(&info).expect("MemberInfo serializes");
        assert_eq!(json["isBot"], serde_json::json!(false));
    }

    #[test]
    fn bot_install_rows_are_parsed_from_either_column_name() {
        let space_id = Uuid::new_v4();
        let bot_a = Uuid::new_v4();
        let bot_b = Uuid::new_v4();
        // `server_id` is the canonical column; `space_id` is the legacy one.
        // Only `bot_user_id` matters for the union, so both shapes parse.
        for column in ["server_id", "space_id"] {
            let mut row_a = serde_json::json!({ "bot_user_id": bot_a.to_string(), "permissions": 3 });
            row_a[column] = serde_json::json!(space_id.to_string());
            let row_b = serde_json::json!({ "bot_user_id": bot_b.to_string(), "permissions": 0 });
            let ids = bot_install_ids(&[row_a, row_b]);
            assert_eq!(ids.len(), 2, "{column} install rows parse");
            assert!(ids.contains(&bot_a) && ids.contains(&bot_b));
        }

        // Duplicates collapse and a row without an id is ignored.
        let duplicate = serde_json::json!({ "bot_user_id": bot_a.to_string() });
        assert_eq!(bot_install_ids(&[duplicate.clone(), duplicate]), vec![bot_a]);
        assert!(bot_install_ids(&[serde_json::json!({ "permissions": 1 })]).is_empty());
    }

    #[test]
    fn deduped_member_infos_and_local_roles_read_sqlite_without_network() {
        let tmp_path = std::env::temp_dir().join(format!("ldchat_spaces_test_{}.db", Uuid::new_v4()));
        let db = crate::db::Database::open(&tmp_path).expect("open test sqlite db");
        db.run_migrations().expect("run migrations");

        let owner_id = Uuid::new_v4();
        let member_id = Uuid::new_v4();
        let space_id = Uuid::new_v4();
        let role_id = Uuid::new_v4();

        db.upsert_profile(&owner_id, "owner", "Owner", None, None, None, None, None, None)
            .expect("insert owner");
        db.upsert_profile(&member_id, "alice", "Alice", None, None, None, None, None, None)
            .expect("insert alice");
        db.insert_space(&space_id, "Test Space", None, &owner_id)
            .expect("insert space");
        db.upsert_role(&role_id, &space_id, "Moderator", Some("#5865f2"), &Permissions::default(), 1)
            .expect("insert role");
        db.add_space_member(&space_id, &owner_id).expect("add owner member");
        db.add_space_member(&space_id, &member_id).expect("add alice member");
        db.update_space_member_roles(&space_id, &member_id, &[role_id])
            .expect("assign role");
        db.update_presence(&member_id, "online").expect("update presence");

        let roles: Vec<RoleInfo> = db.list_roles(&space_id).expect("list roles").iter().map(to_role_info).collect();
        assert_eq!(roles.len(), 1);
        assert_eq!(roles[0].name, "Moderator");

        let members = deduped_member_infos(&db, &space_id, Some(&owner_id)).expect("list local members");
        assert_eq!(members.len(), 2);
        let alice = members.iter().find(|m| m.user_id == member_id.to_string()).expect("alice found");
        assert_eq!(alice.role_ids, vec![role_id.to_string()]);
        assert_eq!(alice.online_status, "online");

        drop(db);
        let _ = std::fs::remove_file(&tmp_path);
        let _ = std::fs::remove_file(tmp_path.with_extension("db-wal"));
        let _ = std::fs::remove_file(tmp_path.with_extension("db-shm"));
    }

    #[test]
    fn parse_bot_role_map_groups_multiple_roles_per_bot() {
        let bot_a = Uuid::new_v4();
        let role_1 = Uuid::new_v4();
        let role_2 = Uuid::new_v4();
        let rows = vec![
            serde_json::json!({ "role_id": role_1.to_string(), "user_id": bot_a.to_string() }),
            serde_json::json!({ "role_id": role_2.to_string(), "user_id": bot_a.to_string() }),
            serde_json::json!({ "role_id": "not-a-uuid", "user_id": bot_a.to_string() }),
        ];
        let parsed = parse_bot_role_map(rows);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].0, bot_a);
        assert_eq!(parsed[0].1, vec![role_1, role_2]);
    }

    #[test]
    fn to_member_info_masks_badge_totals_for_hidden_foreign_users_only() {
        let user_id = Uuid::new_v4();
        let viewer_id = Uuid::new_v4();
        let hidden_row = MemberRow {
            user_id,
            username: "hidden_user".into(),
            display_name: "Hidden".into(),
            avatar_hash: None,
            profile_gradient: None,
            role_ids: Vec::new(),
            online_status: "online".into(),
            is_bot: false,
            timeout_until: None,
            total_game_seconds: 42_000,
            total_music_seconds: 19_000,
            show_activity_badges: false,
            unique_games_count: 9,
            unique_artists_count: 14,
        };
        let foreign_view = to_member_info(&hidden_row, Some(&viewer_id));
        assert_eq!(foreign_view.total_game_seconds, 0);
        assert_eq!(foreign_view.total_music_seconds, 0);
        assert_eq!(foreign_view.unique_games_count, 0);
        assert_eq!(foreign_view.unique_artists_count, 0);
        assert!(!foreign_view.show_activity_badges);

        let self_view = to_member_info(&hidden_row, Some(&user_id));
        assert_eq!(self_view.total_game_seconds, 42_000);
        assert_eq!(self_view.total_music_seconds, 19_000);
        assert_eq!(self_view.unique_games_count, 9);
        assert_eq!(self_view.unique_artists_count, 14);
        assert!(!self_view.show_activity_badges);

        let bot_row = MemberRow {
            is_bot: true,
            show_activity_badges: true,
            ..hidden_row
        };
        let bot_view = to_member_info(&bot_row, Some(&viewer_id));
        assert_eq!(bot_view.total_game_seconds, 0);
        assert_eq!(bot_view.total_music_seconds, 0);
        assert_eq!(bot_view.unique_games_count, 0);
        assert_eq!(bot_view.unique_artists_count, 0);
        assert!(!bot_view.show_activity_badges);
    }

    #[test]
    fn postgrest_invite_and_link_validator_blocks_filter_injection() {
        assert_eq!(validate_invite_or_link_token("ABCD1234_ef-9").unwrap(), "ABCD1234_ef-9");
        for bad in [
            "",
            "   ",
            "abc,or(id.eq.1)",
            "code&select=*",
            "code.eq.1",
            "code=1",
            "code%20space",
            "a/b",
            &"a".repeat(65),
        ] {
            assert!(
                validate_invite_or_link_token(bad).is_err(),
                "expected PostgREST injection token `{bad}` to be rejected"
            );
        }
    }
}


