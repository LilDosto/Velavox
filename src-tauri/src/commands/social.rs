//! Friends, DM and presence IPC commands
//! 
//! Local-first: friend graph is persisted locally; Supabase sync is
//! best-effort and never fails a command. Typing/presence are ephemeral.

use tauri::{Emitter, State};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use tracing::{debug, info, warn};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;

use crate::db::channels::FriendRow;
use crate::error::{VeilError, VeilResult};
use crate::models::channel::{Channel, ChannelType};
use crate::state::AppState;
use crate::config;

use super::spaces::{to_channel_info, ChannelInfo};

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct FriendInfo {
    pub user_id: String,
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FriendsAddInput {
    pub username: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupDmCreateInput {
    pub name: Option<String>,
    pub member_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)] // is_typing part of IPC contract; emitted over realtime
pub struct TypingSetInput {
    pub channel_id: String,
    pub is_typing: bool,
}

fn to_friend_info(row: &FriendRow) -> FriendInfo {
    let mapped_status = match row.status.as_str() {
        "accepted" | "friends" => "friends",
        "pending" | "pending_outgoing" | "outgoing" => "pending_outgoing",
        "pending_incoming" | "incoming" => "pending_incoming",
        "blocked" => "blocked",
        other => other,
    };
    let expose_totals = row.show_activity_badges;
    FriendInfo {
        user_id: row.user_id.to_string(),
        username: row.username.clone(),
        display_name: row.display_name.clone(),
        avatar_hash: row.avatar_hash.clone(),
        profile_gradient: row.profile_gradient.clone(),
        status: mapped_status.to_string(),
        online_status: row.online_status.clone(),
        total_game_seconds: if expose_totals { row.total_game_seconds.max(0) } else { 0 },
        total_music_seconds: if expose_totals { row.total_music_seconds.max(0) } else { 0 },
        show_activity_badges: row.show_activity_badges,
        unique_games_count: if expose_totals { row.unique_games_count.max(0) } else { 0 },
        unique_artists_count: if expose_totals { row.unique_artists_count.max(0) } else { 0 },
    }
}

fn parse_user_id(s: &str) -> VeilResult<Uuid> {
    Uuid::parse_str(s).map_err(|_| VeilError::InvalidInput("Invalid user ID".into()))
}

fn dm_channel_type_string(stored: &str) -> String {
    match stored {
        "direct_message" => "dm".to_string(),
        "group_direct_message" => "group_dm".to_string(),
        other => other.to_string(),
    }
}

fn sanitize_username_input(input: &str) -> String {
    let mut s = input.trim();
    // `to_ascii_lowercase` preserves exact UTF-8 byte lengths & offsets even with multi-byte chars (e.g. Turkish 'İ').
    let lower = s.to_ascii_lowercase();
    for marker in ["/u/", "/user/", "/profile/", "/friend-request/", "/add-friend/", "/friend/"] {
        if let Some(pos) = lower.find(marker) {
            s = &s[pos + marker.len()..];
            break;
        }
    }
    let s = s.split('?').next().unwrap_or(s);
    let s = s.split('#').next().unwrap_or(s);
    let s = s.split('/').next().unwrap_or(s);
    s.trim().trim_start_matches('@').trim().to_string()
}

/// RFC 3986 percent-encoding for PostgREST query parameter values.
/// Encodes every byte except ASCII unreserved characters (`A-Z`, `a-z`, `0-9`, `-`, `_`, `.`, `~`).
fn url_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

/// Escapes SQL `ILIKE` / PostgREST wildcard metacharacters (`\`, `%`, `_`, `*`)
/// so literal usernames match strictly without wildcards.
fn escape_ilike_literal(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 4);
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' | '*' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

/// Distinct user-facing messages so friend-request toasts never show
/// "Kullanıcı bulunamadı" for transport or auth faults.
const PROFILE_UNREACHABLE_MSG: &str = "Profil servisine ulaşılamadı. Bağlantınızı kontrol edin.";
const PROFILE_AUTH_MSG: &str = "Profil servisi erişiminizi reddetti. Lütfen tekrar oturum açın.";
const PROFILE_RATE_LIMIT_MSG: &str = "Çok fazla istek gönderildi. Lütfen kısa süre sonra tekrar deneyin.";
const PROFILE_SERVER_ERR_MSG: &str = "Sunucu geçici bir hata döndürdü. Lütfen tekrar deneyin.";

fn map_fetch_error(err: String) -> VeilError {
    let lower = err.to_lowercase();
    if lower.contains("timed out") || lower.contains("timeout") || lower.contains("connection") {
        return VeilError::Network(PROFILE_UNREACHABLE_MSG.into());
    }
    if lower.contains("rate limit") || lower.contains("429") {
        return VeilError::Network(PROFILE_RATE_LIMIT_MSG.into());
    }
    if lower.contains("authenticated")
        || lower.contains("permission denied")
        || lower.contains("401")
        || lower.contains("403")
        || lower.contains("status client error")
    {
        return VeilError::Network(PROFILE_AUTH_MSG.into());
    }
    if lower.contains("server returned")
        || lower.contains("http status")
        || lower.contains("500")
        || lower.contains("502")
        || lower.contains("503")
        || lower.contains("504")
    {
        return VeilError::Network(PROFILE_SERVER_ERR_MSG.into());
    }
    VeilError::Network(PROFILE_UNREACHABLE_MSG.into())
}

/// Executes a PostgREST `select` with automatic session ensure + single-flight
/// refresh retry on 401/403 so an expired JWT never masquerades as "not found".
/// Delegates to the shared auth helper so friends, DMs, spaces and members all
/// use one refresh gate.
async fn select_with_auth_retry<T: for<'de> Deserialize<'de>>(
    state: &AppState,
    table: &str,
    filter: &str,
    order: Option<&str>,
    limit: Option<u32>,
) -> VeilResult<Vec<T>> {
    super::auth::select_authenticated(state, table, filter, order, limit).await
}

pub(crate) fn should_retry_auth_error(err: &VeilError) -> bool {
    matches!(err, VeilError::Unauthenticated | VeilError::PermissionDenied)
}

async fn upsert_with_auth_retry<T: Serialize>(
    state: &AppState,
    table: &str,
    row: &T,
    on_conflict: &str,
) -> VeilResult<()> {
    super::auth::ensure_supabase_session(state).await;
    let first = {
        let api = state.network.read().await.api_snapshot();
        api.upsert(table, row, on_conflict).await
    };
    match first {
        Err(ref e) if should_retry_auth_error(e) => {
            if super::auth::force_refresh_supabase_session(state).await {
                let api = state.network.read().await.api_snapshot();
                api.upsert(table, row, on_conflict).await
            } else {
                first
            }
        }
        other => other,
    }
}

async fn rpc_void_with_auth_retry(
    state: &AppState,
    fn_name: &str,
    payload: &serde_json::Value,
) -> VeilResult<()> {
    super::auth::ensure_supabase_session(state).await;
    let first = {
        let api = state.network.read().await.api_snapshot();
        api.rpc_void(fn_name, payload).await
    };
    match first {
        Err(ref e) if should_retry_auth_error(e) => {
            if super::auth::force_refresh_supabase_session(state).await {
                let api = state.network.read().await.api_snapshot();
                api.rpc_void(fn_name, payload).await
            } else {
                first
            }
        }
        other => other,
    }
}

async fn delete_with_auth_retry(
    state: &AppState,
    table: &str,
    filter: &str,
) -> VeilResult<()> {
    super::auth::ensure_supabase_session(state).await;
    let first = {
        let api = state.network.read().await.api_snapshot();
        api.delete(table, filter).await
    };
    match first {
        Err(ref e) if should_retry_auth_error(e) => {
            if super::auth::force_refresh_supabase_session(state).await {
                let api = state.network.read().await.api_snapshot();
                api.delete(table, filter).await
            } else {
                first
            }
        }
        other => other,
    }
}

fn map_accept_friend_error(err: VeilError) -> VeilError {
    match err {
        VeilError::InvalidInput(_) | VeilError::ServerError { code: 400 } => VeilError::InvalidInput(
            "Bekleyen arkadaşlık isteği bulunamadı, iptal edilmiş veya engellenmiş.".into(),
        ),
        other => map_fetch_error(other.to_string()),
    }
}

async fn accept_friend_request_remote(state: &AppState, requester_id: &Uuid) -> VeilResult<()> {
    rpc_void_with_auth_retry(
        state,
        "accept_friend_request",
        &serde_json::json!({ "p_requester_id": requester_id.to_string() }),
    )
    .await
    .map_err(map_accept_friend_error)
}

fn evaluate_friend_add_guard(
    blocked_by_me: bool,
    blocked_by_peer: bool,
    is_bot: bool,
) -> VeilResult<()> {
    if is_bot {
        return Err(VeilError::InvalidInput(
            "Bot hesaplarına arkadaşlık isteği gönderilemez.".into(),
        ));
    }
    if blocked_by_me {
        return Err(VeilError::InvalidInput(
            "Bu kullanıcıyı engellediniz. İstek göndermek için önce engeli kaldırın.".into(),
        ));
    }
    if blocked_by_peer {
        return Err(VeilError::InvalidInput(
            "Bu kullanıcıya arkadaşlık isteği gönderilemiyor.".into(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DmOpenPlan {
    UseLocal(Uuid),
    AdoptRemote(Uuid),
    RepairLocalRemote(Uuid),
    CreateNew,
}

pub(crate) fn plan_dm_open(
    local_cid: Option<Uuid>,
    remote_lookup: Result<Option<Uuid>, &str>,
) -> Result<DmOpenPlan, String> {
    match remote_lookup {
        Ok(Some(remote)) => {
            if local_cid == Some(remote) {
                Ok(DmOpenPlan::UseLocal(remote))
            } else {
                Ok(DmOpenPlan::AdoptRemote(remote))
            }
        }
        Ok(None) => match local_cid {
            Some(local) => Ok(DmOpenPlan::RepairLocalRemote(local)),
            None => Ok(DmOpenPlan::CreateNew),
        },
        Err(err) => match local_cid {
            Some(local) => Ok(DmOpenPlan::UseLocal(local)),
            None => Err(err.to_string()),
        },
    }
}

async fn find_remote_direct_dm(
    state: &AppState,
    my_id: &Uuid,
    peer_id: &Uuid,
) -> VeilResult<Option<Uuid>> {
    let my_cm_filter = format!("user_id=eq.{}", my_id);
    let my_memberships =
        select_with_auth_retry::<serde_json::Value>(state, "channel_members", &my_cm_filter, None, Some(200))
            .await?;
    let mut my_cids: Vec<String> = my_memberships
        .iter()
        .filter_map(|m| m.get("channel_id").and_then(|v| v.as_str()).map(str::to_string))
        .collect();
    my_cids.sort();
    my_cids.dedup();
    if my_cids.is_empty() {
        return Ok(None);
    }

    let peer_cm_filter = format!("user_id=eq.{}&channel_id=in.({})", peer_id, my_cids.join(","));
    let peer_memberships =
        select_with_auth_retry::<serde_json::Value>(state, "channel_members", &peer_cm_filter, None, Some(100))
            .await?;
    let mut shared_cids: Vec<String> = peer_memberships
        .iter()
        .filter_map(|m| m.get("channel_id").and_then(|v| v.as_str()).map(str::to_string))
        .collect();
    shared_cids.sort();
    shared_cids.dedup();
    if shared_cids.is_empty() {
        return Ok(None);
    }

    let ch_filter = format!(
        "id=in.({})&space_id=is.null&channel_type=in.(dm,direct_message)",
        shared_cids.join(",")
    );
    let dm_channels = select_with_auth_retry::<serde_json::Value>(
        state,
        "channels",
        &ch_filter,
        Some("created_at.asc"),
        Some(10),
    )
    .await?;
    for ch in dm_channels {
        if let Some(cid_str) = ch.get("id").and_then(|v| v.as_str()) {
            if let Ok(cid) = Uuid::parse_str(cid_str) {
                return Ok(Some(cid));
            }
        }
    }
    Ok(None)
}

/// Authoritative remote profile lookup against Supabase `public.users`.
/// Returns `Ok(None)` ONLY when Supabase is unconfigured or every lookup strategy
/// succeeded with zero matching rows; auth/transport/RLS errors ALWAYS propagate
/// so they are never misreported as "Kullanıcı bulunamadı".
async fn fetch_profile_remotely(
    state: &AppState,
    username_or_id: &str,
    exclude_bots: bool,
) -> Result<Option<(Uuid, String, String, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>)>, VeilError> {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return Ok(None);
    }
    let clean = sanitize_username_input(username_or_id);
    if clean.is_empty() {
        return Ok(None);
    }

    let bot_suffix = if exclude_bots { "&is_bot=eq.false" } else { "" };
    let mut found_item: Option<serde_json::Value> = None;

    // 1. Direct UUID match if input is a valid UUID
    if let Ok(uid) = Uuid::parse_str(&clean) {
        match select_with_auth_retry::<serde_json::Value>(state, "users", &format!("id=eq.{}", uid), None, Some(1)).await {
            Ok(rows) => {
                if let Some(item) = rows.into_iter().next() {
                    found_item = Some(item);
                }
            }
            Err(e) => {
                warn!("Remote profile lookup failed (uuid): {}", e);
                return Err(map_fetch_error(e.to_string()));
            }
        }
    }

    // Properly percent-encoded values for PostgREST
    let clean_enc = url_encode_component(&clean);
    let ilike_enc = url_encode_component(&escape_ilike_literal(&clean));

    // 2. Exact username match (`users.username` is `citext` — case-insensitive & index-backed)
    if found_item.is_none() {
        match select_with_auth_retry::<serde_json::Value>(state, "users", &format!("username=eq.{}{}", clean_enc, bot_suffix), None, Some(1)).await {
            Ok(rows) => {
                if let Some(item) = rows.into_iter().next() {
                    found_item = Some(item);
                }
            }
            Err(e) => {
                warn!("Remote profile lookup failed (username=eq): {}", e);
                return Err(map_fetch_error(e.to_string()));
            }
        }
    }

    // 3. Fallback case-insensitive username `ilike` (in case schema uses `text` instead of `citext`)
    if found_item.is_none() {
        match select_with_auth_retry::<serde_json::Value>(state, "users", &format!("username=ilike.{}{}", ilike_enc, bot_suffix), None, Some(1)).await {
            Ok(rows) => {
                if let Some(item) = rows.into_iter().next() {
                    found_item = Some(item);
                }
            }
            Err(e) => {
                warn!("Remote profile lookup failed (username=ilike): {}", e);
                return Err(map_fetch_error(e.to_string()));
            }
        }
    }

    // 4. Exact case-insensitive display_name match (reject ambiguous non-unique display names)
    if found_item.is_none() {
        match select_with_auth_retry::<serde_json::Value>(state, "users", &format!("display_name=ilike.{}{}", ilike_enc, bot_suffix), None, Some(2)).await {
            Ok(rows) => {
                if rows.len() > 1 {
                    return Err(VeilError::InvalidInput(
                        "Bu görünen ada sahip birden fazla kullanıcı var. Lütfen @kullanıcı_adı ile ekleyin.".into(),
                    ));
                }
                if let Some(item) = rows.into_iter().next() {
                    found_item = Some(item);
                }
            }
            Err(e) => {
                warn!("Remote profile lookup failed (display_name=ilike): {}", e);
                return Err(map_fetch_error(e.to_string()));
            }
        }
    }

    let Some(item) = found_item else {
        return Ok(None);
    };
    if exclude_bots && item.get("is_bot").and_then(|v| v.as_bool()) == Some(true) {
        return Err(VeilError::InvalidInput(
            "Bot hesaplarına arkadaşlık isteği gönderilemez.".into(),
        ));
    }

    let uid_val = item.get("id").or_else(|| item.get("user_id"));
    let uid_str = match uid_val {
        Some(serde_json::Value::String(s)) => s.clone(),
        _ => return Ok(None),
    };
    let Some(uid) = Uuid::parse_str(&uid_str).ok() else {
        return Ok(None);
    };

    let uname = item.get("username")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&clean)
        .to_string();

    let display = item.get("display_name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&uname)
        .to_string();

    let avatar = item.get("avatar_hash")
        .or_else(|| item.get("avatarHash"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let banner = item.get("banner_hash")
        .or_else(|| item.get("bannerHash"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let profile_gradient = item.get("profile_gradient")
        .or_else(|| item.get("profileGradient"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty() && *s != "none")
        .map(str::to_string);

    let bio = item.get("bio")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut dh = item.get("dh_public_key").and_then(|v| v.as_str()).map(str::to_string);
    let mut signing = item.get("signing_public_key").and_then(|v| v.as_str()).map(str::to_string);

    if dh.is_none() || signing.is_none() {
        let dev_filter = format!("user_id=eq.{}&select=public_key,signing_public_key", uid);
        if let Ok(dev_rows) = select_with_auth_retry::<serde_json::Value>(state, "devices", &dev_filter, Some("created_at.desc"), Some(1)).await {
            if let Some(dev) = dev_rows.first() {
                dh = dev.get("public_key").and_then(|v| v.as_str()).map(str::to_string);
                signing = dev.get("signing_public_key").and_then(|v| v.as_str()).map(str::to_string);
            }
        }
    }

    Ok(Some((uid, uname, display, avatar, dh, signing, banner, bio, profile_gradient)))
}

/// Upserts our own side of a `friendships` row (`user_id = identity.id`) with
/// automatic JWT refresh on 401/403 and self-profile recovery on FK violation.
async fn upsert_own_friendship_remote(
    state: &AppState,
    identity: &crate::models::Identity,
    friend_id: &Uuid,
    status: &str,
) -> VeilResult<()> {
    let row = serde_json::json!({
        "user_id": identity.id.to_string(),
        "friend_id": friend_id.to_string(),
        "status": status,
    });

    match upsert_with_auth_retry(state, "friendships", &row, "user_id,friend_id").await {
        Ok(()) => Ok(()),
        Err(e) if should_retry_auth_error(&e) => Err(VeilError::Network(PROFILE_AUTH_MSG.into())),
        Err(e) => {
            // If our own `public.users` row was missing (FK constraint 409/400),
            // create it resiliently and retry the friendship upsert once.
            warn!("friendships upsert failed ({}), ensuring self users row and retrying", e);
            let api = state.network.read().await.api_snapshot();
            let _ = super::auth::upsert_remote_user_resilient(
                &api,
                &identity.id,
                &identity.username,
                &identity.display_name,
                identity.avatar_hash.as_deref(),
                identity.banner_hash.as_deref(),
                None,
                None,
            )
            .await;
            api.upsert("friendships", &row, "user_id,friend_id").await
        }
    }
}

/// Deletes both non-blocked directional rows of a friendship on Supabase (`friendships_delete_own` RLS).
async fn delete_friendship_pair_remote(
    state: &AppState,
    my_id: &Uuid,
    friend_id: &Uuid,
) -> VeilResult<()> {
    let f1 = format!("user_id=eq.{}&friend_id=eq.{}", my_id, friend_id);
    let f2 = format!("user_id=eq.{}&friend_id=eq.{}&status=neq.blocked", friend_id, my_id);
    delete_with_auth_retry(state, "friendships", &f1).await?;
    delete_with_auth_retry(state, "friendships", &f2).await
}

// ── Friends ─────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn friends_add(
    input: FriendsAddInput,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let identity = {
        let guard = state.get_or_restore_identity().await;
        guard.as_ref().ok_or(VeilError::Unauthenticated)?.clone()
    };
    let clean_username = sanitize_username_input(&input.username);

    if clean_username.is_empty() || clean_username.len() > 64 {
        return Err(VeilError::InvalidInput("Geçerli bir kullanıcı adı girin".into()));
    }
    if clean_username.eq_ignore_ascii_case(&identity.username) || clean_username == identity.id.to_string() {
        return Err(VeilError::InvalidInput("Kendine arkadaşlık isteği gönderemezsin".into()));
    }

    // Remote-first lookup when Supabase is configured so stale local UUIDs
    // never cause silent FK failures on the server. Never hold `state.db` across `.await`.
    let profile = if config::configured("VEILANON_SUPABASE_URL") {
        match fetch_profile_remotely(&state, &clean_username, true).await {
            Ok(Some((id, uname, display, avatar, dh, signing, banner, bio, grad))) => {
                let db = state.db.read().await;
                let _ = db.upsert_profile(
                    &id,
                    &uname,
                    &display,
                    avatar.as_deref(),
                    dh.as_deref(),
                    signing.as_deref(),
                    banner.as_deref(),
                    bio.as_deref(),
                    None,
                );
                let _ = db.set_user_profile_gradient(&id, grad.as_deref());
                Some((id, uname, display, avatar))
            }
            // Every strategy completed cleanly with 0 rows — genuinely not found
            Ok(None) => None,
            // Transport/auth failure must surface distinctly, never as "not found"
            Err(e) => return Err(e),
        }
    } else {
        let db = state.db.read().await;
        db.get_profile_by_username(&clean_username)?
    };

    let (friend_id, friend_uname, _friend_disp, _) = profile.ok_or_else(|| {
        VeilError::InvalidInput("Kullanıcı bulunamadı. Lütfen kullanıcı adını kontrol edin.".into())
    })?;
    if friend_id == identity.id {
        return Err(VeilError::InvalidInput("Kendine arkadaşlık isteği gönderemezsin".into()));
    }

    // Check existing relationship state (both remote & local) before mutating
    let local_status = {
        let db = state.db.read().await;
        db.get_friend_status(&identity.id, &friend_id)?
    };

    let mut already_friends = matches!(local_status.as_deref(), Some("friends") | Some("accepted"));
    let mut blocked_by_me = matches!(local_status.as_deref(), Some("blocked"));
    let mut blocked_by_peer = false;
    let mut incoming_pending = matches!(local_status.as_deref(), Some("pending_incoming") | Some("incoming"));
    let mut outgoing_pending = matches!(local_status.as_deref(), Some("pending_outgoing") | Some("outgoing") | Some("pending"));

    if config::configured("VEILANON_SUPABASE_URL") {
        let pair_filter = format!(
            "or=(and(user_id.eq.{me},friend_id.eq.{peer}),and(user_id.eq.{peer},friend_id.eq.{me}))",
            me = identity.id,
            peer = friend_id
        );
        let existing_rows = select_with_auth_retry::<serde_json::Value>(
            &state,
            "friendships",
            &pair_filter,
            None,
            Some(10),
        )
        .await
        .map_err(|e| {
            warn!("friends_add pair check failed: {}", e);
            map_fetch_error(e.to_string())
        })?;

        already_friends = false;
        blocked_by_me = false;
        blocked_by_peer = false;
        incoming_pending = false;
        outgoing_pending = false;

        for r in existing_rows {
            let r_user = r.get("user_id").and_then(|v| v.as_str()).unwrap_or("");
            let r_friend = r.get("friend_id").and_then(|v| v.as_str()).unwrap_or("");
            let r_status = r.get("status").and_then(|v| v.as_str()).unwrap_or("");
            if r_status == "accepted" {
                already_friends = true;
            } else if r_user == identity.id.to_string() && r_friend == friend_id.to_string() {
                if r_status == "blocked" {
                    blocked_by_me = true;
                } else if r_status == "pending" {
                    outgoing_pending = true;
                }
            } else if r_user == friend_id.to_string() && r_friend == identity.id.to_string() {
                if r_status == "blocked" {
                    blocked_by_peer = true;
                } else if r_status == "pending" {
                    incoming_pending = true;
                }
            }
        }
    }

    evaluate_friend_add_guard(blocked_by_me, blocked_by_peer, false)?;

    if already_friends {
        {
            let db = state.db.read().await;
            let _ = db.upsert_friend(&identity.id, &friend_id, "friends");
            let _ = db.upsert_friend(&friend_id, &identity.id, "friends");
        }
        let _ = state.app.emit("friends:changed", serde_json::json!({ "userId": friend_id.to_string() }));
        return Err(VeilError::InvalidInput(format!("@{} ile zaten arkadaşsınız.", friend_uname)));
    }

    // Mutual simultaneous request: the peer already sent us a pending request → auto-accept atomically!
    if incoming_pending {
        if config::configured("VEILANON_SUPABASE_URL") {
            accept_friend_request_remote(&state, &friend_id).await?;
        }
        {
            let db = state.db.read().await;
            db.upsert_friend(&identity.id, &friend_id, "friends")?;
            db.upsert_friend(&friend_id, &identity.id, "friends")?;
        }
        if config::configured("VEILANON_SUPABASE_URL") {
            let realtime = state.network.read().await.realtime.clone();
            realtime.broadcast(serde_json::json!({
                "type": "friend_request",
                "action": "accepted",
                "sender_id": identity.id.to_string(),
                "sender_username": identity.username,
                "sender_display_name": identity.display_name,
                "target_id": friend_id.to_string(),
            }));
        }
        let _ = state.app.emit("friends:changed", serde_json::json!({ "userId": friend_id.to_string() }));
        info!("Mutual friend request auto-accepted with {} ({})", friend_uname, friend_id);
        return Ok(());
    }

    if outgoing_pending {
        {
            let db = state.db.read().await;
            let _ = db.upsert_friend(&identity.id, &friend_id, "pending_outgoing");
        }
        if config::configured("VEILANON_SUPABASE_URL") {
            let realtime = state.network.read().await.realtime.clone();
            realtime.broadcast(serde_json::json!({
                "type": "friend_request",
                "action": "incoming",
                "sender_id": identity.id.to_string(),
                "sender_username": identity.username,
                "sender_display_name": identity.display_name,
                "sender_avatar_hash": identity.avatar_hash,
                "target_id": friend_id.to_string(),
            }));
        }
        let _ = state.app.emit("friends:changed", serde_json::json!({ "userId": friend_id.to_string() }));
        return Err(VeilError::InvalidInput(format!(
            "@{} kullanıcısına zaten bekleyen bir arkadaşlık isteğiniz var.",
            friend_uname
        )));
    }

    // Register outgoing request on Supabase `friendships` FIRST — surface any error
    // instead of writing a phantom local row that never reaches the recipient.
    if config::configured("VEILANON_SUPABASE_URL") {
        upsert_own_friendship_remote(&state, &identity, &friend_id, "pending")
            .await
            .map_err(|e| {
                warn!("friends_add remote upsert failed: {}", e);
                map_fetch_error(e.to_string())
            })?;
    }

    {
        let db = state.db.read().await;
        db.upsert_friend(&identity.id, &friend_id, "pending_outgoing")?;
    }

    if config::configured("VEILANON_SUPABASE_URL") {
        let realtime = state.network.read().await.realtime.clone();
        // Broadcast friend request signal over realtime so recipient is notified instantly
        realtime.broadcast(serde_json::json!({
            "type": "friend_request",
            "action": "incoming",
            "sender_id": identity.id.to_string(),
            "sender_username": identity.username,
            "sender_display_name": identity.display_name,
            "sender_avatar_hash": identity.avatar_hash,
            "target_id": friend_id.to_string(),
        }));
    }

    let _ = state.app.emit("friends:changed", serde_json::json!({ "userId": friend_id.to_string() }));
    info!("Friend request sent to {} ({})", friend_uname, friend_id);
    Ok(())
}

#[tauri::command]
pub async fn friends_accept(user_id: String, state: State<'_, AppState>) -> Result<(), VeilError> {
    let identity = {
        let guard = state.get_or_restore_identity().await;
        guard.as_ref().ok_or(VeilError::Unauthenticated)?.clone()
    };
    let friend_id = parse_user_id(&user_id)?;

    if config::configured("VEILANON_SUPABASE_URL") {
        accept_friend_request_remote(&state, &friend_id).await.map_err(|e| {
            warn!("friends_accept RPC failed: {}", e);
            e
        })?;
    }

    {
        let db = state.db.read().await;
        db.upsert_friend(&identity.id, &friend_id, "friends")?;
        db.upsert_friend(&friend_id, &identity.id, "friends")?;
    }

    if config::configured("VEILANON_SUPABASE_URL") {
        let realtime = state.network.read().await.realtime.clone();
        realtime.broadcast(serde_json::json!({
            "type": "friend_request",
            "action": "accepted",
            "sender_id": identity.id.to_string(),
            "sender_username": identity.username,
            "sender_display_name": identity.display_name,
            "target_id": friend_id.to_string(),
        }));
    }
    let _ = state.app.emit("friends:changed", serde_json::json!({ "userId": friend_id.to_string() }));
    info!("Friend accepted: {}", friend_id);
    Ok(())
}

#[tauri::command]
pub async fn friends_reject(user_id: String, state: State<'_, AppState>) -> Result<(), VeilError> {
    let identity = {
        let guard = state.get_or_restore_identity().await;
        guard.as_ref().ok_or(VeilError::Unauthenticated)?.clone()
    };
    let friend_id = parse_user_id(&user_id)?;

    if config::configured("VEILANON_SUPABASE_URL") {
        delete_friendship_pair_remote(&state, &identity.id, &friend_id)
            .await
            .map_err(|e| {
                warn!("friends_reject remote delete failed: {}", e);
                map_fetch_error(e.to_string())
            })?;
    }

    {
        let db = state.db.read().await;
        db.remove_friend(&identity.id, &friend_id)?;
        db.remove_friend(&friend_id, &identity.id)?;
    }

    if config::configured("VEILANON_SUPABASE_URL") {
        let realtime = state.network.read().await.realtime.clone();
        realtime.broadcast(serde_json::json!({
            "type": "friend_request",
            "action": "rejected",
            "sender_id": identity.id.to_string(),
            "target_id": friend_id.to_string(),
        }));
    }
    let _ = state.app.emit("friends:changed", serde_json::json!({ "userId": friend_id.to_string() }));
    info!("Friend request rejected: {}", friend_id);
    Ok(())
}

#[tauri::command]
pub async fn friends_cancel(user_id: String, state: State<'_, AppState>) -> Result<(), VeilError> {
    let identity = {
        let guard = state.get_or_restore_identity().await;
        guard.as_ref().ok_or(VeilError::Unauthenticated)?.clone()
    };
    let friend_id = parse_user_id(&user_id)?;

    if config::configured("VEILANON_SUPABASE_URL") {
        delete_friendship_pair_remote(&state, &identity.id, &friend_id)
            .await
            .map_err(|e| {
                warn!("friends_cancel remote delete failed: {}", e);
                map_fetch_error(e.to_string())
            })?;
    }

    {
        let db = state.db.read().await;
        db.remove_friend(&identity.id, &friend_id)?;
        db.remove_friend(&friend_id, &identity.id)?;
    }

    if config::configured("VEILANON_SUPABASE_URL") {
        let realtime = state.network.read().await.realtime.clone();
        realtime.broadcast(serde_json::json!({
            "type": "friend_request",
            "action": "cancelled",
            "sender_id": identity.id.to_string(),
            "target_id": friend_id.to_string(),
        }));
    }
    let _ = state.app.emit("friends:changed", serde_json::json!({ "userId": friend_id.to_string() }));
    info!("Friend request cancelled: {}", friend_id);
    Ok(())
}

#[tauri::command]
pub async fn friends_remove(user_id: String, state: State<'_, AppState>) -> Result<(), VeilError> {
    let identity = {
        let guard = state.get_or_restore_identity().await;
        guard.as_ref().ok_or(VeilError::Unauthenticated)?.clone()
    };
    let friend_id = parse_user_id(&user_id)?;

    if config::configured("VEILANON_SUPABASE_URL") {
        delete_friendship_pair_remote(&state, &identity.id, &friend_id)
            .await
            .map_err(|e| {
                warn!("friends_remove remote delete failed: {}", e);
                map_fetch_error(e.to_string())
            })?;
    }

    {
        let db = state.db.read().await;
        db.remove_friend(&identity.id, &friend_id)?;
        db.remove_friend(&friend_id, &identity.id)?;
    }

    if config::configured("VEILANON_SUPABASE_URL") {
        let realtime = state.network.read().await.realtime.clone();
        realtime.broadcast(serde_json::json!({
            "type": "friend_request",
            "action": "removed",
            "sender_id": identity.id.to_string(),
            "target_id": friend_id.to_string(),
        }));
    }
    let _ = state.app.emit("friends:changed", serde_json::json!({ "userId": friend_id.to_string() }));
    info!("Friend removed: {}", friend_id);
    Ok(())
}

#[tauri::command]
pub async fn friends_block(user_id: String, state: State<'_, AppState>) -> Result<(), VeilError> {
    let identity = {
        let guard = state.get_or_restore_identity().await;
        guard.as_ref().ok_or(VeilError::Unauthenticated)?.clone()
    };
    let friend_id = parse_user_id(&user_id)?;

    if config::configured("VEILANON_SUPABASE_URL") {
        // Remove peer->me non-blocked row if any (authenticated + 401 retry),
        // then mark me->peer as blocked cleanly.
        let reverse_filter = format!("user_id=eq.{}&friend_id=eq.{}&status=neq.blocked", friend_id, identity.id);
        delete_with_auth_retry(&state, "friendships", &reverse_filter)
            .await
            .map_err(|e| {
                warn!("friends_block reverse delete failed: {}", e);
                map_fetch_error(e.to_string())
            })?;
        upsert_own_friendship_remote(&state, &identity, &friend_id, "blocked")
            .await
            .map_err(|e| {
                warn!("friends_block remote upsert failed: {}", e);
                map_fetch_error(e.to_string())
            })?;
    }

    {
        let db = state.db.read().await;
        let _ = db.remove_friend(&friend_id, &identity.id);
        db.upsert_friend(&identity.id, &friend_id, "blocked")?;
    }

    if config::configured("VEILANON_SUPABASE_URL") {
        let realtime = state.network.read().await.realtime.clone();
        realtime.broadcast(serde_json::json!({
            "type": "friend_request",
            "action": "removed",
            "sender_id": identity.id.to_string(),
            "target_id": friend_id.to_string(),
        }));
    }

    let _ = state.app.emit("friends:changed", serde_json::json!({ "userId": friend_id.to_string() }));
    Ok(())
}

#[tauri::command]
pub async fn friends_unblock(user_id: String, state: State<'_, AppState>) -> Result<(), VeilError> {
    let identity = {
        let guard = state.get_or_restore_identity().await;
        guard.as_ref().ok_or(VeilError::Unauthenticated)?.clone()
    };
    let friend_id = parse_user_id(&user_id)?;

    if config::configured("VEILANON_SUPABASE_URL") {
        let filter = format!("user_id=eq.{}&friend_id=eq.{}", identity.id, friend_id);
        delete_with_auth_retry(&state, "friendships", &filter)
            .await
            .map_err(|e| {
                warn!("friends_unblock remote delete failed: {}", e);
                map_fetch_error(e.to_string())
            })?;
    }

    {
        let db = state.db.read().await;
        db.remove_friend(&identity.id, &friend_id)?;
    }

    let _ = state.app.emit("friends:changed", serde_json::json!({ "userId": friend_id.to_string() }));
    Ok(())
}

/// Priority helper for merging bidirectional Supabase `friendships` rows into a
/// single deterministic local status per peer:
/// `blocked` (3) > `friends` (2) > `pending_incoming` (1) > `pending_outgoing` (0).
fn friend_status_priority(status: &str) -> u8 {
    match status {
        "blocked" => 3,
        "friends" => 2,
        "pending_incoming" => 1,
        "pending_outgoing" => 0,
        _ => 0,
    }
}

#[tauri::command]
pub async fn friends_list(state: State<'_, AppState>) -> Result<Vec<FriendInfo>, VeilError> {
    let identity = {
        let guard = state.get_or_restore_identity().await;
        guard.as_ref().ok_or(VeilError::Unauthenticated)?.clone()
    };

    // 1. Remote sync: pull incoming & outgoing friendships (paginated) from Supabase and reconcile
    if config::configured("VEILANON_SUPABASE_URL") {
        let mut all_remote_rows: Vec<serde_json::Value> = Vec::new();
        let mut sync_err: Option<VeilError> = None;
        let page_size: u32 = 500;
        for page in 0..10u32 {
            let offset = page * page_size;
            let filter = format!(
                "or=(user_id.eq.{},friend_id.eq.{})&offset={}",
                identity.id, identity.id, offset
            );
            match select_with_auth_retry::<serde_json::Value>(
                &state,
                "friendships",
                &filter,
                Some("created_at.asc"),
                Some(page_size),
            )
            .await
            {
                Ok(rows) => {
                    let done = (rows.len() as u32) < page_size;
                    all_remote_rows.extend(rows);
                    if done {
                        break;
                    }
                }
                Err(e) => {
                    sync_err = Some(e);
                    break;
                }
            }
        }
        if let Some(e) = sync_err {
            warn!("friends_list remote sync failed (returning local cache): {}", e);
        } else {
            let remote_rows = all_remote_rows;
                let mut merged_status: std::collections::HashMap<Uuid, &'static str> = std::collections::HashMap::new();

                for r in &remote_rows {
                    let r_user = r.get("user_id").and_then(|v| v.as_str()).unwrap_or("");
                    let r_friend = r.get("friend_id").and_then(|v| v.as_str()).unwrap_or("");
                    let r_status = r.get("status").and_then(|v| v.as_str()).unwrap_or("pending");

                    let (Ok(u1), Ok(u2)) = (Uuid::parse_str(r_user), Uuid::parse_str(r_friend)) else {
                        continue;
                    };

                    let (peer_id, candidate): (Uuid, &'static str) = if u1 == identity.id {
                        let st = match r_status {
                            "accepted" => "friends",
                            "blocked" => "blocked",
                            _ => "pending_outgoing",
                        };
                        (u2, st)
                    } else if u2 == identity.id {
                        // If the OTHER user blocked us, do not surface them as blocked by us
                        if r_status == "blocked" {
                            continue;
                        }
                        let st = match r_status {
                            "accepted" => "friends",
                            _ => "pending_incoming",
                        };
                        (u1, st)
                    } else {
                        continue;
                    };

                    if peer_id == identity.id {
                        continue;
                    }

                    merged_status
                        .entry(peer_id)
                        .and_modify(|existing| {
                            if friend_status_priority(candidate) > friend_status_priority(existing) {
                                *existing = candidate;
                            }
                        })
                        .or_insert(candidate);
                }

                let mut peer_ids: Vec<String> = merged_status.keys().map(|u| u.to_string()).collect();
                peer_ids.sort();
                peer_ids.dedup();

                if !peer_ids.is_empty() {
                    // Sync peer profiles in bounded chunks to stay well below URL limits
                    for chunk in peer_ids.chunks(150) {
                        let joined = chunk.join(",");
                        let users_filter_full = format!(
                            "id=in.({})&select=id,username,display_name,avatar_hash,banner_hash,custom_status,profile_gradient,total_game_seconds,total_music_seconds,show_activity_badges,unique_games_count,unique_artists_count",
                            joined
                        );
                        let users_res = match select_with_auth_retry::<serde_json::Value>(&state, "users", &users_filter_full, None, Some(200)).await {
                            Ok(rows) => Ok(rows),
                            Err(_) => {
                                let users_filter_core = format!(
                                    "id=in.({})&select=id,username,display_name,avatar_hash",
                                    joined
                                );
                                select_with_auth_retry::<serde_json::Value>(&state, "users", &users_filter_core, None, Some(200)).await
                            }
                        };
                        if let Ok(users) = users_res {
                            let db = state.db.read().await;
                            for u in users {
                                if let (Some(uid_str), Some(uname)) = (
                                    u.get("id").and_then(|v| v.as_str()),
                                    u.get("username").and_then(|v| v.as_str()),
                                ) {
                                    if let Ok(uid) = Uuid::parse_str(uid_str) {
                                        let disp = u
                                            .get("display_name")
                                            .and_then(|v| v.as_str())
                                            .filter(|s| !s.is_empty())
                                            .unwrap_or(uname);
                                        let av = u.get("avatar_hash").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
                                        let ban = u.get("banner_hash").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
                                        let cs = u.get("custom_status").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
                                        let _ = db.upsert_profile(&uid, uname, disp, av, None, None, ban, None, cs);
                                        if u.get("profile_gradient").is_some() {
                                            let grad = u
                                                .get("profile_gradient")
                                                .and_then(|v| v.as_str())
                                                .filter(|s| !s.is_empty() && *s != "none");
                                            let _ = db.set_user_profile_gradient(&uid, grad);
                                        }
                                        let (bg, bm, bshow) = super::auth::extract_user_badge_fields(&u);
                                        if bg.is_some() || bm.is_some() || bshow.is_some() {
                                            let _ = db.set_user_profile_activity_badges(&uid, bg, bm, bshow);
                                        }
                                        let (bug, bua) = super::auth::extract_user_discovery_counts(&u);
                                        if bug.is_some() || bua.is_some() {
                                            let _ = db.set_user_profile_discovery_counts(&uid, bug, bua);
                                        }
                                    }
                                }
                            }
                        }

                        // Sync peer E2EE device keys (oldest -> newest so newest device wins upsert)
                        let dev_filter = format!("user_id=in.({})&select=user_id,public_key,signing_public_key", joined);
                        if let Ok(devices) = select_with_auth_retry::<serde_json::Value>(&state, "devices", &dev_filter, Some("created_at.asc"), Some(300)).await {
                            let db = state.db.read().await;
                            for d in devices {
                                if let (Some(uid_str), Some(pk), Some(spk)) = (
                                    d.get("user_id").and_then(|v| v.as_str()),
                                    d.get("public_key").and_then(|v| v.as_str()),
                                    d.get("signing_public_key").and_then(|v| v.as_str()),
                                ) {
                                    if let Ok(uid) = Uuid::parse_str(uid_str) {
                                        let _ = db.upsert_profile(&uid, "", "", None, Some(pk), Some(spk), None, None, None);
                                    }
                                }
                            }
                        }
                    }

                    // Sync peer presence (90s heartbeat TTL so "Çevrimiçi" tab stays accurate live)
                    let mut seen_presence: std::collections::HashSet<Uuid> = std::collections::HashSet::new();
                    let now = chrono::Utc::now();
                    for chunk in peer_ids.chunks(150) {
                        let presence_filter = format!("user_id=in.({})&select=user_id,status,heartbeat_at,last_seen", chunk.join(","));
                        if let Ok(presences) = select_with_auth_retry::<serde_json::Value>(&state, "presence", &presence_filter, None, Some(200)).await {
                            let db = state.db.read().await;
                            for p in presences {
                                if let Some(uid_str) = p.get("user_id").and_then(|v| v.as_str()) {
                                    if let Ok(uid) = Uuid::parse_str(uid_str) {
                                        seen_presence.insert(uid);
                                        let raw_status = p.get("status").and_then(|v| v.as_str()).unwrap_or("offline");
                                        let mut status_str = raw_status;
                                        if raw_status != "offline" && raw_status != "invisible" {
                                            let hb_str = p
                                                .get("heartbeat_at")
                                                .or_else(|| p.get("last_seen"))
                                                .and_then(|v| v.as_str())
                                                .unwrap_or("");
                                            if hb_str.is_empty() {
                                                status_str = "offline";
                                            } else if let Ok(hb_time) = chrono::DateTime::parse_from_rfc3339(hb_str) {
                                                if (now - hb_time.with_timezone(&chrono::Utc)).num_seconds() > 90 {
                                                    status_str = "offline";
                                                }
                                            } else {
                                                status_str = "offline";
                                            }
                                        } else if raw_status == "invisible" {
                                            status_str = "offline";
                                        }
                                        let _ = db.update_presence(&uid, status_str);
                                    }
                                }
                            }
                        }
                    }
                    let db = state.db.read().await;
                    for peer_uid in merged_status.keys() {
                        if !seen_presence.contains(peer_uid) {
                            let _ = db.update_presence(peer_uid, "offline");
                        }
                    }
                }

                // Bidirectional reconciliation: upsert active remote friendships AND prune
                // locally cached rows that were cancelled/rejected/removed remotely (including when remote_rows is empty).
                let db = state.db.read().await;
                for (peer_id, status) in &merged_status {
                    let _ = db.upsert_friend(&identity.id, peer_id, status);
                }
                if let Ok(local_rows) = db.list_friends(&identity.id) {
                    for local in local_rows {
                        if !merged_status.contains_key(&local.user_id) {
                            let _ = db.remove_friend(&identity.id, &local.user_id);
                        }
                    }
                }
        }
    }

    let db = state.db.read().await;
    let rows = db.list_friends(&identity.id)?;
    Ok(rows.iter().map(to_friend_info).collect())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DmOpenInput {
    pub user_id: String,
}

/// Helper to resolve display name and fetch profile for a peer
async fn resolve_peer_name(state: &AppState, peer_id: &Uuid) -> String {
    let db = state.db.read().await;
    if let Ok(Some((uname, disp, _, _, _))) = db.get_profile_by_id(peer_id) {
        if !disp.is_empty() {
            return disp;
        } else if !uname.is_empty() {
            return format!("@{uname}");
        }
    }
    drop(db);

    // Try fetching remotely from Supabase
    if config::configured("VEILANON_SUPABASE_URL") {
        let filter = format!("id=eq.{}&select=id,username,display_name,avatar_hash", peer_id);
        if let Ok(users) = select_with_auth_retry::<serde_json::Value>(state, "users", &filter, None, Some(1)).await {
            if let Some(u) = users.first() {
                let disp = u.get("display_name").and_then(|v| v.as_str()).unwrap_or("");
                let uname = u.get("username").and_then(|v| v.as_str()).unwrap_or("");
                let av = u.get("avatar_hash").and_then(|v| v.as_str());

                // Also fetch newest device keys
                let dev_filter = format!("user_id=eq.{}&select=public_key,signing_public_key", peer_id);
                let mut dh_pk: Option<String> = None;
                let mut sig_pk: Option<String> = None;
                if let Ok(devs) = select_with_auth_retry::<serde_json::Value>(state, "devices", &dev_filter, Some("created_at.desc"), Some(1)).await {
                    if let Some(d) = devs.first() {
                        dh_pk = d.get("public_key").and_then(|v| v.as_str()).map(str::to_string);
                        sig_pk = d.get("signing_public_key").and_then(|v| v.as_str()).map(str::to_string);
                    }
                }

                let db = state.db.read().await;
                let _ = db.upsert_profile(peer_id, uname, disp, av, dh_pk.as_deref(), sig_pk.as_deref(), None, None, None);
                if !disp.is_empty() { return disp.to_string(); }
                if !uname.is_empty() { return format!("@{uname}"); }
            }
        }
    }

    "Direkt Mesaj".to_string()
}

/// Find an existing strictly 1:1 DM channel (never a `group_dm`) in local SQLite.
///
/// Delegates to the canonical pair lookup, which also matches channels whose
/// membership rows are incomplete (deterministic `dm_pairs` key / stored peer
/// id) so stale rows can never produce a duplicate conversation.
fn find_direct_dm_local(
    db: &crate::db::Database,
    me: &Uuid,
    peer: &Uuid,
) -> VeilResult<Option<crate::db::channels::ChannelRow>> {
    db.find_direct_dm(me, peer)
}

/// Core 1:1 DM open/create helper shared by `dm_open` and single-peer `group_dm_create`.
/// Make sure a DM channel that already exists locally also exists in
/// Supabase with both memberships. Older builds returned the local row before
/// syncing it, so the first message hit a remote FK/RLS failure.
async fn ensure_remote_dm_channel(
    state: &AppState,
    channel_id: Uuid,
    peer_id: Uuid,
    name: &str,
    position: i32,
) {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return;
    }
    if let Err(err) = upsert_with_auth_retry(
        state,
        "channels",
        &serde_json::json!({
            "id": channel_id.to_string(),
            "name": name,
            "channel_type": "dm",
            "position": position,
            "is_e2ee": true,
        }),
        "id",
    )
    .await
    {
        warn!("DM channel repair failed for {}: {}", channel_id, err);
    }
    if let Err(err) = rpc_void_with_auth_retry(
        state,
        "create_dm_channel",
        &serde_json::json!({
            "p_channel_id": channel_id.to_string(),
            "p_peer_user_id": peer_id.to_string(),
            "p_caller_user_id": state.get_or_restore_identity().await.map(|i| i.id.to_string()).unwrap_or_default(),
        }),
    )
    .await
    {
        warn!("DM membership repair failed for {}: {}", channel_id, err);
    }
}

async fn dm_open_inner(
    user_id: &str,
    state: &AppState,
) -> Result<ChannelInfo, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let peer_id = parse_user_id(user_id)?;
    if peer_id == identity.id {
        return Err(VeilError::InvalidInput("Cannot DM yourself".into()));
    }

    let db = state.db.read().await;
    let is_blocked_locally = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM friends WHERE ((user_id = ?1 AND friend_id = ?2) OR (user_id = ?2 AND friend_id = ?1)) AND status = 'blocked')",
        rusqlite::params![identity.id.to_string(), peer_id.to_string()],
        |r| r.get::<_, bool>(0),
    ).unwrap_or(false);
    if is_blocked_locally {
        return Err(VeilError::InvalidInput("Engellenen kullanıcılarla direkt mesaj başlatılamaz.".into()));
    }
    let is_friend = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM friends WHERE user_id = ?1 AND friend_id = ?2 AND status IN ('friends', 'accepted'))",
        rusqlite::params![identity.id.to_string(), peer_id.to_string()],
        |r| r.get::<_, bool>(0),
    ).unwrap_or(false);
    drop(db);

    if !is_friend && config::configured("VEILANON_SUPABASE_URL") {
        let blk_filter = format!(
            "or=(and(user_id.eq.{},friend_id.eq.{}),and(user_id.eq.{},friend_id.eq.{}))&status=eq.blocked&select=user_id",
            identity.id, peer_id, peer_id, identity.id
        );
        if let Ok(blk_rows) = select_with_auth_retry::<serde_json::Value>(state, "friendships", &blk_filter, None, Some(1)).await {
            if !blk_rows.is_empty() {
                return Err(VeilError::InvalidInput("Engellenen kullanıcılarla direkt mesaj başlatılamaz.".into()));
            }
        }
    }

    if !is_friend {
        let my_dm_privacy = {
            let settings = state.settings.read().await;
            settings.dm_privacy.clone()
        };
        if my_dm_privacy == "nobody" {
            return Err(VeilError::InvalidInput("Direkt mesaj gönderiminiz gizlilik ayarlarınızda kapalıdır. Ayarlar > Gizlilik bölümünden değiştirebilirsiniz.".into()));
        }

        let mut target_dm_privacy = "everyone".to_string();
        if config::configured("VEILANON_SUPABASE_URL") {
            let filter = format!("id=eq.{}&select=dm_privacy", peer_id);
            if let Ok(rows) = select_with_auth_retry::<serde_json::Value>(state, "users", &filter, None, Some(1)).await {
                if let Some(first) = rows.first() {
                    if let Some(priv_val) = first.get("dm_privacy").and_then(|v| v.as_str()) {
                        target_dm_privacy = priv_val.to_string();
                    }
                }
            }
        }

        if target_dm_privacy == "nobody" {
            return Err(VeilError::InvalidInput("Bu kullanıcı direkt mesaj alımını kapatmıştır.".into()));
        }
        if target_dm_privacy == "friends" {
            return Err(VeilError::InvalidInput("Bu kullanıcı yalnızca arkadaşlarından direkt mesaj kabul etmektedir.".into()));
        }
        if target_dm_privacy == "same_server" {
            let db = state.db.read().await;
            let same_server = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM space_members sm1 JOIN space_members sm2 ON sm1.space_id = sm2.space_id WHERE sm1.user_id = ?1 AND sm2.user_id = ?2)",
                rusqlite::params![identity.id.to_string(), peer_id.to_string()],
                |r| r.get::<_, bool>(0),
            ).unwrap_or(false);
            drop(db);
            if !same_server {
                return Err(VeilError::InvalidInput("Bu kullanıcı yalnızca ortak sunucudaki kişilerden direkt mesaj kabul etmektedir.".into()));
            }
        }
    }

    // Ensure the peer profile exists locally before naming the DM. Without
    // this, opening a DM from a member/friend list could only fall back to
    // "Direkt Mesaj" because dm_open never fetched the remote users row.
    if config::configured("VEILANON_SUPABASE_URL") {
        let filter_full = format!(
            "id=eq.{}&select=username,display_name,avatar_hash,banner_hash,bio,custom_status,profile_gradient",
            peer_id
        );
        let row = match select_with_auth_retry::<serde_json::Value>(state, "users", &filter_full, None, Some(1)).await {
            Ok(rows) => rows.into_iter().next(),
            Err(_) => {
                let filter_fallback = format!(
                    "id=eq.{}&select=username,display_name,avatar_hash,banner_hash,bio,custom_status",
                    peer_id
                );
                select_with_auth_retry::<serde_json::Value>(state, "users", &filter_fallback, None, Some(1))
                    .await
                    .ok()
                    .and_then(|rows| rows.into_iter().next())
            }
        };
        if let Some(row) = row {
            let username = row.get("username").and_then(|v| v.as_str()).unwrap_or("");
            let display = row.get("display_name").and_then(|v| v.as_str()).unwrap_or(username);
            let avatar = row.get("avatar_hash").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
            let banner = row.get("banner_hash").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
            let bio = row.get("bio").and_then(|v| v.as_str());
            let custom = row.get("custom_status").and_then(|v| v.as_str());
            let db = state.db.read().await;
            let _ = db.upsert_profile(&peer_id, username, display, avatar, None, None, banner, bio, custom);
            if row.get("profile_gradient").is_some() {
                let grad = row
                    .get("profile_gradient")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty() && *s != "none");
                let _ = db.set_user_profile_gradient(&peer_id, grad);
            }
        }
    }

    let peer_name = resolve_peer_name(state, &peer_id).await;

    let local_row = {
        let db = state.db.read().await;
        find_direct_dm_local(&db, &identity.id, &peer_id)?
    };
    let local_cid = local_row.as_ref().map(|r| r.id);

    let plan = if config::configured("VEILANON_SUPABASE_URL") {
        let remote_res = find_remote_direct_dm(state, &identity.id, &peer_id).await;
        let err_str = remote_res.as_ref().err().map(|e| e.to_string());
        let lookup = match remote_res {
            Ok(v) => Ok(v),
            Err(_) => Err(err_str.as_deref().unwrap_or("DM lookup failed")),
        };
        plan_dm_open(local_cid, lookup)
    } else {
        match local_cid {
            Some(cid) => Ok(DmOpenPlan::UseLocal(cid)),
            None => Ok(DmOpenPlan::CreateNew),
        }
    };

    let plan = plan.map_err(map_fetch_error)?;

    match plan {
        DmOpenPlan::UseLocal(_) | DmOpenPlan::RepairLocalRemote(_) => {
            let row = local_row.ok_or_else(|| VeilError::InvalidInput("DM channel missing locally".into()))?;
            let mut info = to_channel_info(&row);
            info.channel_type = "dm".into();
            info.is_e2ee = true;
            info.name = peer_name.clone();
            info.peer_id = Some(peer_id.to_string());
            {
                let db = state.db.read().await;
                let profile = db.get_profile_by_id(&peer_id).ok().flatten();
                info.avatar_hash = profile.as_ref().and_then(|p| p.2.clone());
                info.online_status = profile.map(|p| p.4);
            }
            if matches!(plan, DmOpenPlan::RepairLocalRemote(_)) {
                ensure_remote_dm_channel(state, row.id, peer_id, &info.name, info.position).await;
            }
            Ok(info)
        }
        DmOpenPlan::AdoptRemote(matched_cid) => {
            let (row, avatar_hash, online_status) = {
                let db = state.db.read().await;
                // Re-point any forked local pair to the canonical remote channel id.
                let row = db.adopt_remote_direct_dm(&matched_cid, &identity.id, &peer_id, &peer_name)?;
                let profile = db.get_profile_by_id(&peer_id).ok().flatten();
                let avatar_hash = profile.as_ref().and_then(|p| p.2.clone());
                let online_status = profile.map(|p| p.4);
                (row, avatar_hash, online_status)
            };

            let _ = state.app.emit("channels:changed", ());
            Ok(ChannelInfo {
                id: matched_cid.to_string(),
                space_id: None,
                name: peer_name,
                channel_type: "dm".into(),
                position: row.position,
                is_nsfw: false,
                is_e2ee: true,
                unread_count: 0,
                mentioned: false,
                mention_count: 0,
                last_message_id: None,
                last_read_message_id: None,
                last_read_at: 0,
                topic: None,
                slow_mode_seconds: 0,
                avatar_hash,
                peer_id: Some(peer_id.to_string()),
                online_status,
                permission_overrides: Vec::new(),
            })
        }
        DmOpenPlan::CreateNew => {
            // Create ONE canonical 1:1 DM channel for the pair locally and on Supabase.
            let db_key = state.get_db_key().await;
            let (channel_id, channel_position) = {
                let db = state.db.read().await;
                let row = db.create_direct_dm(&identity.id, &peer_id, &peer_name, db_key.as_ref())?;
                (row.id, row.position)
            };
            let (avatar_hash, online_status) = {
                let db = state.db.read().await;
                let profile = db.get_profile_by_id(&peer_id).ok().flatten();
                (
                    profile.as_ref().and_then(|p| p.2.clone()),
                    profile.map(|p| p.4),
                )
            };

            if config::configured("VEILANON_SUPABASE_URL") {
                if let Err(e) = upsert_with_auth_retry(
                    state,
                    "channels",
                    &serde_json::json!({
                        "id": channel_id.to_string(),
                        "name": peer_name,
                        "channel_type": "dm",
                        "position": channel_position,
                        "is_e2ee": true,
                    }),
                    "id",
                )
                .await
                {
                    warn!("DM channel sync to Supabase failed: {}", e);
                }

                if let Err(e) = rpc_void_with_auth_retry(
                    state,
                    "create_dm_channel",
                    &serde_json::json!({
                        "p_channel_id": channel_id.to_string(),
                        "p_peer_user_id": peer_id.to_string(),
                        "p_caller_user_id": identity.id.to_string(),
                    }),
                )
                .await
                {
                    debug!("DM channel_members RPC failed ({}), falling back to direct upsert", e);
                    let _ = upsert_with_auth_retry(
                        state,
                        "channel_members",
                        &serde_json::json!({
                            "channel_id": channel_id.to_string(),
                            "user_id": identity.id.to_string(),
                        }),
                        "channel_id,user_id",
                    )
                    .await;
                    let _ = upsert_with_auth_retry(
                        state,
                        "channel_members",
                        &serde_json::json!({
                            "channel_id": channel_id.to_string(),
                            "user_id": peer_id.to_string(),
                        }),
                        "channel_id,user_id",
                    )
                    .await;
                }
            }

            let _ = state.app.emit("channels:changed", ());
            info!("DM channel opened");
            Ok(ChannelInfo {
                id: channel_id.to_string(),
                space_id: None,
                name: peer_name,
                channel_type: "dm".into(),
                position: channel_position,
                is_nsfw: false,
                is_e2ee: true,
                unread_count: 0,
                mentioned: false,
                mention_count: 0,
                last_message_id: None,
                last_read_message_id: None,
                last_read_at: 0,
                topic: None,
                slow_mode_seconds: 0,
                avatar_hash,
                peer_id: Some(peer_id.to_string()),
                online_status,
                permission_overrides: Vec::new(),
            })
        }
    }
}

/// Open (or create) a 1:1 DM channel with a user. Idempotent: an existing
/// 1:1 DM between the two users is returned as-is (never a group_dm).
#[tauri::command]
pub async fn dm_open(
    input: DmOpenInput,
    state: State<'_, AppState>,
) -> Result<ChannelInfo, VeilError> {
    dm_open_inner(&input.user_id, &state).await
}

#[tauri::command]
pub async fn dm_list(state: State<'_, AppState>) -> Result<Vec<ChannelInfo>, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;

    if config::configured("VEILANON_SUPABASE_URL") {
        super::auth::ensure_supabase_session(&state).await;
        let db_key = state.get_db_key().await;
        let filter = format!("user_id=eq.{}", identity.id);
        if let Ok(memberships) = select_with_auth_retry::<serde_json::Value>(
            &state,
            "channel_members",
            &filter,
            None,
            Some(1000),
        )
        .await
        {
            let mut remote_cids: Vec<String> = Vec::new();
            for m in &memberships {
                if let Some(cid) = m.get("channel_id").and_then(|v| v.as_str()) {
                    remote_cids.push(cid.to_string());
                }
            }

            // Çift yönlü mutabakat: Sunucudan silinen DM sohbetlerini yerel SQLite'tan da sil
            if !remote_cids.is_empty() {
                remote_cids.sort();
                remote_cids.dedup();
                let ch_filter = format!("id=in.({})&space_id=is.null", remote_cids.join(","));
                if let Ok(channels) = select_with_auth_retry::<serde_json::Value>(
                    &state,
                    "channels",
                    &ch_filter,
                    None,
                    Some(100),
                )
                .await
                {
                    // Do not delete local DMs just because a membership row is
                    // missing: new DMs can be created locally while the remote
                    // membership/channel sync is still propagating. Stale
                    // entries are hidden explicitly by the UI instead.
                    let _ = memberships.len();
                    let mut parsed_channels: Vec<Channel> = Vec::with_capacity(channels.len());
                    let mut dm_cid_strs: Vec<String> = Vec::with_capacity(channels.len());
                    for ch in channels {
                        if let (Some(cid_str), Some(cname)) = (
                            ch.get("id").and_then(|v| v.as_str()),
                            ch.get("name").and_then(|v| v.as_str()),
                        ) {
                            if let Ok(cid) = Uuid::parse_str(cid_str) {
                                let ctype_str = ch.get("channel_type").and_then(|v| v.as_str()).unwrap_or("dm");
                                let ctype = if ctype_str == "group_dm" || ctype_str == "group_direct_message" {
                                    ChannelType::GroupDirectMessage
                                } else {
                                    ChannelType::DirectMessage
                                };
                                dm_cid_strs.push(cid.to_string());
                                parsed_channels.push(Channel {
                                    id: cid,
                                    space_id: None,
                                    name: cname.to_string(),
                                    channel_type: ctype,
                                    position: ch.get("position").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                                    topic: None,
                                    is_nsfw: false,
                                    is_e2ee: true,
                                    slow_mode_seconds: 0,
                                    permission_overrides: Vec::new(),
                                    created_at: chrono::Utc::now(),
                                    last_message_id: None,
                                    unread_count: 0,
                                    mentioned: false,
                                });
                            }
                        }
                    }

                    // Single batched HTTP query for all DM channel members (replaces N+1 loop).
                    let mut members_by_channel: std::collections::HashMap<Uuid, Vec<Uuid>> =
                        std::collections::HashMap::new();
                    if !dm_cid_strs.is_empty() {
                        let cm_filter = format!(
                            "channel_id=in.({})&select=channel_id,user_id",
                            dm_cid_strs.join(",")
                        );
                        let cm_rows = select_with_auth_retry::<serde_json::Value>(
                            &state,
                            "channel_members",
                            &cm_filter,
                            None,
                            Some(1000),
                        )
                        .await
                        .unwrap_or_default();
                        for row in cm_rows {
                            if let (Some(cid), Some(uid)) = (
                                row.get("channel_id")
                                    .and_then(|v| v.as_str())
                                    .and_then(|s| Uuid::parse_str(s).ok()),
                                row.get("user_id")
                                    .and_then(|v| v.as_str())
                                    .and_then(|s| Uuid::parse_str(s).ok()),
                            ) {
                                members_by_channel.entry(cid).or_default().push(uid);
                            }
                        }
                    }

                    // Persist all synced DM channels & members in a single SQLite transaction.
                    let batch_items: Vec<(Channel, Vec<Uuid>)> = parsed_channels
                        .into_iter()
                        .map(|ch| {
                            let ms = members_by_channel.remove(&ch.id).unwrap_or_default();
                            (ch, ms)
                        })
                        .collect();
                    if !batch_items.is_empty() {
                        let db = state.db.read().await;
                        let _ = db.upsert_dm_channels_batch(&batch_items, &identity.id, db_key.as_ref());
                    }
                }
            }
        }
    }

    let db = state.db.read().await;
    let rows = db.list_dm_channels()?;
    let mut missing_peers: Vec<Uuid> = Vec::new();

    for row in &rows {
        let stored_type = row.channel_type.as_str();
        if stored_type == "direct_message" || stored_type == "dm" {
            if let Ok(members) = db.list_channel_members(&row.id) {
                if let Some(peer) = members.iter().find(|m| **m != identity.id) {
                    if let Ok(prof) = db.get_profile_by_id(peer) {
                        let needs_hydrate = match prof {
                            None => true,
                            Some((ref uname, ref disp, _, _, _)) => {
                                uname.trim().is_empty() && disp.trim().is_empty()
                            }
                        };
                        if needs_hydrate {
                            missing_peers.push(*peer);
                        }
                    }
                }
            }
        }
    }
    drop(db);

    if !missing_peers.is_empty() && config::configured("VEILANON_SUPABASE_URL") {
        missing_peers.sort();
        missing_peers.dedup();
        let p_ids: Vec<String> = missing_peers.iter().map(|u| u.to_string()).collect();
        let u_filter_full = format!("id=in.({})&select=id,username,display_name,avatar_hash,banner_hash,profile_gradient,total_game_seconds,total_music_seconds,show_activity_badges,unique_games_count,unique_artists_count", p_ids.join(","));
        let u_rows_res = match select_with_auth_retry::<serde_json::Value>(
            &state,
            "users",
            &u_filter_full,
            None,
            Some(100),
        )
        .await
        {
            Ok(rows) => Ok(rows),
            Err(_) => {
                let u_filter_fallback = format!("id=in.({})&select=id,username,display_name,avatar_hash,banner_hash", p_ids.join(","));
                select_with_auth_retry::<serde_json::Value>(
                    &state,
                    "users",
                    &u_filter_fallback,
                    None,
                    Some(100),
                )
                .await
            }
        };
        if let Ok(u_rows) = u_rows_res
        {
            let db = state.db.read().await;
            for u in u_rows {
                if let (Some(uid_str), Some(uname)) = (u.get("id").and_then(|v| v.as_str()), u.get("username").and_then(|v| v.as_str())) {
                    if let Ok(uid) = Uuid::parse_str(uid_str) {
                        let disp = u.get("display_name").and_then(|v| v.as_str()).unwrap_or("");
                        let av = u.get("avatar_hash").and_then(|v| v.as_str());
                        let _ = db.upsert_profile(&uid, uname, disp, av, None, None, None, None, None);
                        if u.get("profile_gradient").is_some() {
                            let grad = u
                                .get("profile_gradient")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty() && *s != "none");
                            let _ = db.set_user_profile_gradient(&uid, grad);
                        }
                        let (bg, bm, bshow) = super::auth::extract_user_badge_fields(&u);
                        if bg.is_some() || bm.is_some() || bshow.is_some() {
                            let _ = db.set_user_profile_activity_badges(&uid, bg, bm, bshow);
                        }
                        let (bug, bua) = super::auth::extract_user_discovery_counts(&u);
                        if bug.is_some() || bua.is_some() {
                            let _ = db.set_user_profile_discovery_counts(&uid, bug, bua);
                        }
                    }
                }
            }
        }
    }

    // Sync presence for all DM peers from Supabase (90s heartbeat TTL)
    {
        let mut peer_ids: Vec<Uuid> = Vec::new();
        {
            let db = state.db.read().await;
            for row in &rows {
                let stored_type = row.channel_type.as_str();
                if stored_type == "direct_message" || stored_type == "dm" {
                    if let Ok(members) = db.list_channel_members(&row.id) {
                        for m in &members {
                            if *m != identity.id && !peer_ids.contains(m) {
                                peer_ids.push(*m);
                            }
                        }
                    }
                }
            }
        }
        if !peer_ids.is_empty() && config::configured("VEILANON_SUPABASE_URL") {
            peer_ids.sort();
            peer_ids.dedup();
            let p_ids: Vec<String> = peer_ids.iter().map(|u| u.to_string()).collect();
            let presence_filter = format!("user_id=in.({})&select=user_id,status,heartbeat_at,last_seen", p_ids.join(","));
            if let Ok(presences) = select_with_auth_retry::<serde_json::Value>(
                &state,
                "presence",
                &presence_filter,
                None,
                Some(200),
            )
            .await
            {
                let now = chrono::Utc::now();
                let mut presence_updates: Vec<(Uuid, String)> = Vec::with_capacity(presences.len());
                for p in presences {
                    if let Some(uid_str) = p.get("user_id").and_then(|v| v.as_str()) {
                        if let Ok(uid) = Uuid::parse_str(uid_str) {
                            let raw_status = p.get("status").and_then(|v| v.as_str()).unwrap_or("offline");
                            let mut status_str = raw_status;
                            if raw_status != "offline" && raw_status != "invisible" {
                                let hb_str = p.get("heartbeat_at").or_else(|| p.get("last_seen")).and_then(|v| v.as_str()).unwrap_or("");
                                if hb_str.is_empty() {
                                    status_str = "offline";
                                } else if let Ok(hb_time) = chrono::DateTime::parse_from_rfc3339(hb_str) {
                                    if (now - hb_time.with_timezone(&chrono::Utc)).num_seconds() > 90 {
                                        status_str = "offline";
                                    }
                                } else {
                                    status_str = "offline";
                                }
                            } else if raw_status == "invisible" {
                                status_str = "offline";
                            }
                            presence_updates.push((uid, status_str.to_string()));
                        }
                    }
                }
                if !presence_updates.is_empty() {
                    let db = state.db.read().await;
                    let _ = db.update_presences_batch(&presence_updates);
                }
            }
        }
    }

    let db = state.db.read().await;
    let mut result = Vec::with_capacity(rows.len());
    for row in rows {
        let mut info = to_channel_info(&row);
        let stored_type = info.channel_type.clone();
        info.channel_type = dm_channel_type_string(&stored_type);
        info.is_e2ee = true;
        // 1:1 DMs render as the peer's name and avatar instead of a generic label.
        if stored_type == "direct_message" || stored_type == "dm" {
            let members = db.list_channel_members(&row.id)?;
            if let Some(peer) = members.iter().find(|m| **m != identity.id) {
                info.peer_id = Some(peer.to_string());
                if let Ok(Some((uname, disp, av, _bio, status))) = db.get_profile_by_id(peer) {
                    info.avatar_hash = av;
                    info.online_status = Some(status);
                    if !disp.trim().is_empty() {
                        info.name = disp;
                    } else if !uname.trim().is_empty() {
                        info.name = format!("@{uname}");
                    }
                }
            }
        }
        result.push(info);
    }
    Ok(result)
}

#[tauri::command]
pub async fn group_dm_create(
    input: GroupDmCreateInput,
    state: State<'_, AppState>,
) -> Result<ChannelInfo, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?.clone();

    if input.member_ids.is_empty() {
        return Err(VeilError::InvalidInput("Grup sohbeti için en az bir kişi seçmelisin.".into()));
    }

    let mut unique_peers: Vec<Uuid> = Vec::new();
    for member in &input.member_ids {
        let uid = parse_user_id(member)?;
        if uid != identity.id && !unique_peers.contains(&uid) {
            unique_peers.push(uid);
        }
    }
    if unique_peers.is_empty() {
        return Err(VeilError::InvalidInput("Grup sohbeti için en az bir arkadaş seçmelisin.".into()));
    }

    // Discord-style UX: if only 1 friend was picked without a custom group name,
    // open/reuse their private 1:1 DM instead of creating a 2-person group DM.
    let custom_name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string);
    if unique_peers.len() == 1 && custom_name.is_none() {
        return dm_open_inner(&unique_peers[0].to_string(), &state).await;
    }

    let name = match custom_name {
        Some(n) => n,
        None => {
            let mut peer_names: Vec<String> = Vec::new();
            for peer_uid in unique_peers.iter().take(4) {
                let n = resolve_peer_name(&state, peer_uid).await;
                if !n.is_empty() && n != "Direkt Mesaj" {
                    peer_names.push(n);
                }
            }
            if peer_names.is_empty() {
                "Grup Sohbeti".to_string()
            } else {
                peer_names.join(", ")
            }
        }
    };

    let db_key = state.get_db_key().await;
    let db = state.db.read().await;
    let position = db.next_channel_position(None)?;
    let channel = Channel {
        id: Uuid::new_v4(),
        space_id: None,
        name,
        channel_type: ChannelType::GroupDirectMessage,
        position,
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
    db.upsert_channel(&channel, db_key.as_ref())?;
    for uid in &unique_peers {
        db.add_channel_member(&channel.id, uid)?;
    }
    db.add_channel_member(&channel.id, &identity.id)?;
    drop(db);

    let mut all_members: Vec<Uuid> = Vec::with_capacity(unique_peers.len() + 1);
    all_members.push(identity.id);
    all_members.extend(&unique_peers);

    if config::configured("VEILANON_SUPABASE_URL") {
        let ch_row = serde_json::json!({
            "id": channel.id.to_string(),
            "name": channel.name,
            "channel_type": "group_dm",
            "position": channel.position,
            "is_e2ee": true,
        });
        let _ = upsert_with_auth_retry(&state, "channels", &ch_row, "id").await;
        let member_strs: Vec<String> = all_members.iter().map(|u| u.to_string()).collect();
        let _ = rpc_void_with_auth_retry(
            &state,
            "add_channel_members",
            &serde_json::json!({
                "p_channel_id": channel.id.to_string(),
                "p_user_ids": member_strs,
            }),
        )
        .await;
    }

    // Bootstrap OpenMLS deterministically via single leader (strict min UUID) to prevent epoch-0 split-brain.
    let ch_str = channel.id.to_string();
    if all_members.iter().min().copied() == Some(identity.id) {
        let _ = super::mls::mls_init_channel(ch_str.clone(), state.clone()).await;
    }
    let _ = super::mls::sync_channel_with_timeout(&state, &channel.id).await;

    let _ = state.app.emit("channels:changed", serde_json::json!({ "channelId": channel.id.to_string() }));
    info!("Group DM created"); // member list intentionally not logged
    Ok(ChannelInfo {
        id: channel.id.to_string(),
        space_id: None,
        name: channel.name,
        channel_type: "group_dm".into(),
        position,
        is_nsfw: false,
        is_e2ee: true,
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
    })
}

// ── Presence / typing ───────────────────────────────────────────────────────

pub(crate) async fn broadcast_presence_inner(
    state: &AppState,
    status: &str,
    emit_event: bool,
) -> Result<(), VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;

    let normalized = match status {
        "online" | "away" | "dnd" | "offline" | "invisible" => status.to_string(),
        _ => return Err(VeilError::InvalidInput("Invalid presence status".into())),
    };

    *state.current_presence.write().await = normalized.clone();

    let visibility = state.settings.read().await.presence_visibility.clone();
    let remote_status = match visibility {
        crate::state::PresenceVisibility::Nobody => "invisible".to_string(),
        _ => normalized.clone(),
    };

    let custom_status_owned: Option<String> = {
        let db = state.db.read().await;
        db.update_presence(&identity.id, &normalized)?;
        db.get_profile_full_by_id(&identity.id)
            .ok()
            .flatten()
            .and_then(|p| p.6)
    };
    let custom_status_str = custom_status_owned.as_deref();

    // Best-effort: mirror presence (never the profile) to the control plane.
    if config::configured("VEILANON_SUPABASE_URL") {
        let api = state.network.read().await.api_snapshot();
        let mut pres_payload = serde_json::json!({
            "user_id": identity.id.to_string(),
            "status": remote_status,
            "heartbeat_at": chrono::Utc::now().to_rfc3339(),
            "last_seen": chrono::Utc::now().to_rfc3339(),
        });
        if let Some(cs) = custom_status_str {
            pres_payload["custom_status"] = serde_json::json!(cs);
        }
        let _ = api.upsert("presence", &pres_payload, "user_id").await;
    }

    // Ephemeral signal over realtime for immediate presence sync
    let realtime = state.network.read().await.realtime.clone();
    let mut broadcast_payload = serde_json::json!({
        "type": "presence",
        "user_id": identity.id.to_string(),
        "status": remote_status,
    });
    if let Some(cs) = custom_status_str {
        broadcast_payload["custom_status"] = serde_json::json!(cs);
    }
    realtime.broadcast(broadcast_payload);

    if emit_event {
        let _ = state.app.emit("presence:changed", serde_json::json!({
            "userId": identity.id.to_string(),
            "status": normalized,
            "customStatus": custom_status_str,
        }));
    }

    Ok(())
}

#[tauri::command]
pub async fn presence_update(status: String, state: State<'_, AppState>) -> Result<(), VeilError> {
    broadcast_presence_inner(state.inner(), &status, true).await
}

#[tauri::command]
pub async fn typing_set(input: TypingSetInput, state: State<'_, AppState>) -> Result<(), VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    Uuid::parse_str(&input.channel_id).map_err(|_| VeilError::InvalidInput("Invalid channel ID".into()))?;
    if !state.settings.read().await.show_typing_indicator {
        return Ok(());
    }

    // Ephemeral signal over the realtime broadcast channel — never persisted.
    let realtime = state.network.read().await.realtime.clone();
    realtime.broadcast(serde_json::json!({
        "type": "typing",
        "channel_id": input.channel_id,
        "user_id": identity.id.to_string(),
        "username": identity.username,
        "display_name": identity.display_name,
        "is_typing": input.is_typing,
    }));
    Ok(())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserProfileResponse {
    pub user_id: String,
    pub username: String,
    pub display_name: String,
    pub avatar_hash: Option<String>,
    pub banner_hash: Option<String>,
    pub profile_gradient: Option<String>,
    pub bio: Option<String>,
    pub custom_status: Option<String>,
    pub online_status: String,
    pub friend_status: String,
    /// Kayıt/hesap açma tarihi (unix saniye). `showJoinDate` kapalıyken
    /// yalnızca kullanıcının kendi profili için doldurulur.
    pub created_at: Option<i64>,
    pub total_game_seconds: i64,
    pub total_music_seconds: i64,
    pub show_activity_badges: bool,
    pub unique_games_count: i64,
    pub unique_artists_count: i64,
}

/// Kapsamlı profil görünümü: yerel önbellekten okur, bio'yu DB anahtarıyla
/// çözer, arkadaşlık durumunu ekler. Uzak kullanıcı için de çalışır.
/// Query the Supabase `presence` table for a user's real online status,
/// applying the 90-second heartbeat TTL. Falls back to the locally cached
/// value when Supabase is unreachable or the row doesn't exist.
async fn fetch_real_presence(state: &AppState, user_id: &Uuid, local_fallback: &str) -> String {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return local_fallback.to_string();
    }
    let filter = format!("user_id=eq.{}&select=status,heartbeat_at,last_seen", user_id);
    let Ok(rows) = select_with_auth_retry::<serde_json::Value>(state, "presence", &filter, None, Some(1)).await else {
        return local_fallback.to_string();
    };
    let Some(first) = rows.first() else {
        return local_fallback.to_string();
    };
    let raw_status = first.get("status").and_then(|v| v.as_str()).unwrap_or("offline");
    if raw_status == "offline" || raw_status == "invisible" {
        return "offline".to_string();
    }
    let hb_str = first.get("heartbeat_at")
        .or_else(|| first.get("last_seen"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if let Ok(hb_time) = chrono::DateTime::parse_from_rfc3339(hb_str) {
        let now = chrono::Utc::now();
        if (now - hb_time.with_timezone(&chrono::Utc)).num_seconds() <= 90 {
            return raw_status.to_string();
        }
    }
    "offline".to_string()
}

#[tauri::command]
pub async fn get_user_profile(user_id: String, state: State<'_, AppState>) -> Result<UserProfileResponse, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let target = parse_user_id(&user_id)?;
    let is_self = target == identity.id;

    let show_join_date = {
        let settings = state.settings.read().await;
        settings.show_join_date || is_self
    };

    // Remote sync for profile if needed
    if !is_self && config::configured("VEILANON_SUPABASE_URL") {
        let u_filter_full = format!("id=eq.{}&select=id,username,display_name,avatar_hash,banner_hash,bio,custom_status,profile_gradient,total_game_seconds,total_music_seconds,show_activity_badges,unique_games_count,unique_artists_count", target);
        // Use the auth-retry helper: a stale access token must not silently
        // leave an old gradient in the local cache.
        let u_rows_res = match select_with_auth_retry::<serde_json::Value>(&state, "users", &u_filter_full, None, Some(1)).await {
            Ok(rows) => Ok(rows),
            Err(_) => {
                let u_filter_fallback = format!("id=eq.{}&select=id,username,display_name,avatar_hash,banner_hash,bio,custom_status", target);
                select_with_auth_retry::<serde_json::Value>(&state, "users", &u_filter_fallback, None, Some(1)).await
            }
        };
        if let Ok(u_rows) = u_rows_res {
            if let Some(u) = u_rows.first() {
                let uname = u.get("username").and_then(|v| v.as_str()).unwrap_or("");
                let disp = u.get("display_name").and_then(|v| v.as_str()).unwrap_or("");
                let av = u.get("avatar_hash").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
                let ban = u.get("banner_hash").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
                let cs = u.get("custom_status").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
                let grad = u
                    .get("profile_gradient")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty() && *s != "none")
                    .map(str::to_string);
                let db = state.db.read().await;
                let _ = db.upsert_profile(&target, uname, disp, av, None, None, None, None, None);
                // The remote profile is authoritative for gradients: always
                // overwrite the cache (including NULL, i.e. "Default").
                if u.get("profile_gradient").is_some() {
                    let _ = db.set_user_profile_gradient(&target, grad.as_deref());
                }
                if let Some(b) = ban {
                    let _ = db.set_user_profile_banner(&target, Some(b));
                }
                if let Some(c) = cs {
                    let _ = db.update_custom_status(&target, Some(c));
                }
                if u.get("profile_gradient").is_some() {
                    let grad = u
                        .get("profile_gradient")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty() && *s != "none");
                    let _ = db.set_user_profile_gradient(&target, grad);
                }
                let (bg, bm, bshow) = super::auth::extract_user_badge_fields(u);
                if bg.is_some() || bm.is_some() || bshow.is_some() {
                    let _ = db.set_user_profile_activity_badges(&target, bg, bm, bshow);
                }
                let (bug, bua) = super::auth::extract_user_discovery_counts(u);
                if bug.is_some() || bua.is_some() {
                    let _ = db.set_user_profile_discovery_counts(&target, bug, bua);
                }
            }
        }
    }

    let db_key = state.get_db_key().await;
    let db = state.db.read().await;
    let profile = db.get_profile_full_by_id(&target)?;
    let Some((username, display_name, avatar_hash, banner_hash, bio_ciphertext, online_status, custom_status, profile_gradient)) = profile else {
        // Kendi profili henüz önbelleğe yazılmadıysa (ilk açılış) satırı oluştur.
        if is_self {
            let _ = db.upsert_profile(
                &identity.id,
                &identity.username,
                &identity.display_name,
                identity.avatar_hash.as_deref(),
                Some(identity.identity_key_public.as_str()),
                Some(identity.signing_key_public.as_str()),
                None,
                None,
                None,
            );
            if let Some(ref b) = identity.banner_hash {
                let _ = db.set_user_profile_banner(&identity.id, Some(b));
            }
            if let Some(ref g) = identity.profile_gradient {
                let _ = db.set_user_profile_gradient(&identity.id, Some(g));
            }
            let (bg, bm, bshow) = db.get_local_activity_badges(&identity.id).unwrap_or((
                identity.total_game_seconds,
                identity.total_music_seconds,
                identity.show_activity_badges,
            ));
            let (ug_cnt, ua_cnt) = db.get_local_activity_discovery_counts(&identity.id).unwrap_or((
                identity.unique_games_count,
                identity.unique_artists_count,
            ));
            let real_status = fetch_real_presence(&state, &identity.id, "online").await;
            return Ok(UserProfileResponse {
                user_id: identity.id.to_string(),
                username: identity.username.clone(),
                display_name: identity.display_name.clone(),
                avatar_hash: identity.avatar_hash.clone(),
                banner_hash: identity.banner_hash.clone(),
                profile_gradient: identity.profile_gradient.clone(),
                bio: None,
                custom_status: None,
                online_status: real_status,
                friend_status: "friends".into(),
                created_at: if show_join_date {
                    db.get_profile_created_at(&identity.id).ok().flatten()
                        .or_else(|| Some(chrono::Utc::now().timestamp()))
                } else {
                    None
                },
                total_game_seconds: bg,
                total_music_seconds: bm,
                show_activity_badges: bshow,
                unique_games_count: ug_cnt,
                unique_artists_count: ua_cnt,
            });
        }
        return Err(VeilError::InvalidInput("User not found".into()));
    };

    let bio = match (bio_ciphertext, db_key) {
        (Some(encoded), Some(key)) => {
            let payload = B64.decode(&encoded).ok();
            payload
                .and_then(|p| {
                    if p.len() < 12 {
                        return None;
                    }
                    let split = p.len() - 12;
                    crate::crypto::decrypt_aes_gcm(&key, &p[..split], &p[split..]).ok()
                })
                .and_then(|plain| String::from_utf8(plain).ok())
                .or_else(|| Some(encoded.clone()))
        }
        (Some(plain), None) => Some(plain),
        _ => None,
    };
    let friend_status = if is_self {
        "friends".to_string()
    } else {
        let row = db.query_row(
            "SELECT status FROM friends WHERE user_id = ?1 AND friend_id = ?2",
            rusqlite::params![identity.id.to_string(), target.to_string()],
            |r| r.get::<_, String>(0),
        );
        row.unwrap_or_else(|_| "none".to_string())
    };

    let created_at = if show_join_date {
        db.get_profile_created_at(&target).ok().flatten()
    } else {
        None
    };
    let (raw_game_seconds, raw_music_seconds, show_activity_badges) = db.get_profile_activity_badges(&target);
    let (raw_games_count, raw_artists_count) = db.get_profile_discovery_counts(&target);
    let expose_totals = is_self || show_activity_badges;
    let total_game_seconds = if expose_totals { raw_game_seconds } else { 0 };
    let total_music_seconds = if expose_totals { raw_music_seconds } else { 0 };
    let unique_games_count = if expose_totals { raw_games_count } else { 0 };
    let unique_artists_count = if expose_totals { raw_artists_count } else { 0 };
    drop(db);

    let real_online_status = fetch_real_presence(&state, &target, &online_status).await;

    Ok(UserProfileResponse {
        user_id: target.to_string(),
        username,
        display_name,
        avatar_hash,
        banner_hash,
        profile_gradient,
        bio,
        custom_status,
        online_status: real_online_status,
        friend_status,
        created_at,
        total_game_seconds,
        total_music_seconds,
        show_activity_badges,
        unique_games_count,
        unique_artists_count,
    })
}

/// Canonical revision of the user-visible profile fields.
///
/// `AppLayout.svelte` reduces both this payload and realtime `users` rows to the
/// exact same string (`profileRevision`) and uses it to drop `user:updated`
/// echoes produced by its own `refresh_profile` call. Keep the field order in
/// sync with the webview helper.
fn profile_revision(
    username: &str,
    display_name: &str,
    avatar_hash: Option<&str>,
    banner_hash: Option<&str>,
    custom_status: Option<&str>,
    profile_gradient: Option<&str>,
    total_game_seconds: i64,
    total_music_seconds: i64,
    show_activity_badges: bool,
    unique_games_count: i64,
    unique_artists_count: i64,
) -> String {
    serde_json::json!([
        username,
        display_name,
        avatar_hash,
        banner_hash,
        custom_status,
        profile_gradient,
        total_game_seconds,
        total_music_seconds,
        show_activity_badges,
        unique_games_count,
        unique_artists_count
    ])
    .to_string()
}

/// Kendi profilini Supabase'ten yetkili olarak yeniden çeker ve yerel durumu
/// (local_identity + user_profiles + bellek içi identity) günceller; açılışta
/// ve realtime `user:updated`'da çağrılır — banner/avatar/gradyan her zaman DB ile senkron kalır.
#[tauri::command]
pub async fn refresh_profile(state: State<'_, AppState>) -> Result<UserProfileResponse, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?.clone();

    // Snapshot the visible row BEFORE applying anything remote. The emit at the
    // end is gated on this snapshot actually changing: emitting unconditionally
    // here used to make `user:updated` -> `refresh_profile` -> `user:updated`
    // a self-sustaining loop.
    let (previous_profile, previous_badges, previous_discovery) = {
        let db = state.db.read().await;
        (
            db.get_profile_full_by_id(&identity.id).ok().flatten(),
            db.get_local_activity_badges(&identity.id).ok(),
            db.get_local_activity_discovery_counts(&identity.id).ok(),
        )
    };

    if config::configured("VEILANON_SUPABASE_URL") {
        let filter_full = format!("id=eq.{}&select=id,username,display_name,avatar_hash,banner_hash,bio,custom_status,profile_gradient,total_game_seconds,total_music_seconds,show_activity_badges,unique_games_count,unique_artists_count", identity.id);
        let rows = match select_with_auth_retry::<serde_json::Value>(&state, "users", &filter_full, None, Some(1)).await {
            Ok(rows) => rows,
            Err(_) => {
                let filter_fallback = format!("id=eq.{}&select=id,username,display_name,avatar_hash,banner_hash,bio,custom_status", identity.id);
                select_with_auth_retry::<serde_json::Value>(&state, "users", &filter_fallback, None, Some(1))
                    .await
                    .unwrap_or_default()
            }
        };
        if let Some(u) = rows.first() {
            let ru = u.get("username").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
            let rd = u.get("display_name").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
            let ra = u.get("avatar_hash").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
            let rb = u.get("banner_hash").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
            let rc = u.get("custom_status").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
            let has_rg = u.get("profile_gradient").is_some();
            let rg = u
                .get("profile_gradient")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty() && *s != "none")
                .map(str::to_string);
            let (r_game, r_music, r_show_badges) = super::auth::extract_user_badge_fields(u);
            let (r_ug, r_ua) = super::auth::extract_user_discovery_counts(u);
            if r_game.is_some() || r_music.is_some() || r_show_badges.is_some() || r_ug.is_some() || r_ua.is_some() {
                let (mg, mm, mug, mua) = {
                    let db = state.db.read().await;
                    let (mg, mm) = db
                        .merge_local_activity_totals(&identity.id, r_game.unwrap_or(0), r_music.unwrap_or(0))
                        .unwrap_or((identity.total_game_seconds, identity.total_music_seconds));
                    let (mug, mua) = db
                        .merge_local_activity_discovery_counts(&identity.id, r_ug.unwrap_or(0), r_ua.unwrap_or(0))
                        .unwrap_or((identity.unique_games_count, identity.unique_artists_count));
                    if let Some(show) = r_show_badges {
                        let _ = db.set_local_show_activity_badges(&identity.id, show);
                    }
                    (mg, mm, mug, mua)
                };
                let mut guard = state.identity.write().await;
                if let Some(id) = guard.as_mut() {
                    id.total_game_seconds = mg;
                    id.total_music_seconds = mm;
                    id.unique_games_count = mug;
                    id.unique_artists_count = mua;
                    if let Some(show) = r_show_badges {
                        id.show_activity_badges = show;
                    }
                }
                super::activity::record_badge_remote_baseline(
                    r_game.unwrap_or(0),
                    r_music.unwrap_or(0),
                );
            }
            if ru.is_some() || rd.is_some() || ra.is_some() || rb.is_some() || rc.is_some() || has_rg {
                // Only take the remote banner when this device can actually
                // render it; a dangling remote hash would blank a working banner.
                let rb = super::auth::adopt_remote_banner(&state, identity.banner_hash.clone(), rb).await;
                {
                    let db = state.db.read().await;
                    let _ = db.execute(
                        "UPDATE local_identity SET username=COALESCE(?1, username), display_name=COALESCE(?2, display_name), avatar_hash=COALESCE(?3, avatar_hash), banner_hash=COALESCE(?4, banner_hash), custom_status=COALESCE(?5, custom_status) WHERE id=?6",
                        rusqlite::params![ru.as_deref(), rd.as_deref(), ra.as_deref(), rb.as_deref(), rc.as_deref(), identity.id.to_string()],
                    );
                    let _ = db.upsert_profile(
                        &identity.id,
                        ru.as_deref().unwrap_or(&identity.username),
                        rd.as_deref().unwrap_or(&identity.display_name),
                        ra.as_deref().or(identity.avatar_hash.as_deref()),
                        None,
                        None,
                        rb.as_deref().or(identity.banner_hash.as_deref()),
                        None,
                        rc.as_deref(),
                    );
                    if has_rg {
                        let _ = db.set_local_identity_gradient(&identity.id, rg.as_deref());
                        let _ = db.set_user_profile_gradient(&identity.id, rg.as_deref());
                    }
                }
                let mut guard = state.identity.write().await;
                if let Some(id) = guard.as_mut() {
                    if let Some(n) = ru { id.username = n; }
                    if let Some(n) = rd { id.display_name = n; }
                    if let Some(n) = ra { id.avatar_hash = Some(n); }
                    if let Some(n) = rb { id.banner_hash = Some(n); }
                    if has_rg { id.profile_gradient = rg.clone(); }
                }
            }
        }
    }

    let db_key = state.get_db_key().await;
    let (username, display_name, avatar_hash, banner_hash, bio_ciphertext, online_status, custom_status, profile_gradient, current_badges, current_discovery) = {
        let db = state.db.read().await;
        let profile = db.get_profile_full_by_id(&identity.id)?;
        let badges = db.get_local_activity_badges(&identity.id).unwrap_or((
            identity.total_game_seconds,
            identity.total_music_seconds,
            identity.show_activity_badges,
        ));
        let discovery = db.get_local_activity_discovery_counts(&identity.id).unwrap_or((
            identity.unique_games_count,
            identity.unique_artists_count,
        ));
        drop(db);
        let (u, d, a, b, bio, status, cs, grad) = profile.unwrap_or_else(|| (
            identity.username.clone(),
            identity.display_name.clone(),
            identity.avatar_hash.clone(),
            identity.banner_hash.clone(),
            None,
            "online".to_string(),
            None,
            identity.profile_gradient.clone(),
        ));
        (u, d, a, b, bio, status, cs, grad, badges, discovery)
    };

    // Only announce a profile update when the payload actually changed. The
    // webview refreshes profile + spaces + DMs on `user:updated`, so an
    // unconditional emit from this command feeds itself forever. Presence and
    // local-only refreshes (no remote row / identical row) therefore stay
    // silent, while real remote changes still propagate exactly once.
    let visible_changed = match previous_profile.as_ref() {
        None => true,
        Some(previous) => {
            previous.0 != username
                || previous.1 != display_name
                || previous.2 != avatar_hash
                || previous.3 != banner_hash
                || previous.6 != custom_status
                || previous.7 != profile_gradient
                || previous_badges != Some(current_badges)
                || previous_discovery != Some(current_discovery)
        }
    };

    if visible_changed {
        let revision = profile_revision(
            &username,
            &display_name,
            avatar_hash.as_deref(),
            banner_hash.as_deref(),
            custom_status.as_deref(),
            profile_gradient.as_deref(),
            current_badges.0,
            current_badges.1,
            current_badges.2,
            current_discovery.0,
            current_discovery.1,
        );
        let _ = state.app.emit(
            "user:updated",
            serde_json::json!({
                "id": identity.id.to_string(),
                "revision": revision,
                "username": &username,
                "display_name": &display_name,
                "avatar_hash": &avatar_hash,
                "banner_hash": &banner_hash,
                "custom_status": &custom_status,
                "profile_gradient": &profile_gradient,
                "total_game_seconds": current_badges.0,
                "total_music_seconds": current_badges.1,
                "show_activity_badges": current_badges.2,
                "unique_games_count": current_discovery.0,
                "unique_artists_count": current_discovery.1,
            }),
        );
        debug!(revision = %revision, "refresh_profile: emitted user:updated");
    } else {
        debug!("refresh_profile: profile unchanged, suppressed user:updated");
    }

    let bio = match (bio_ciphertext, db_key) {
        (Some(encoded), Some(key)) => {
            let payload = B64.decode(&encoded).ok();
            payload
                .and_then(|p| {
                    if p.len() < 12 {
                        return None;
                    }
                    let split = p.len() - 12;
                    crate::crypto::decrypt_aes_gcm(&key, &p[..split], &p[split..]).ok()
                })
                .and_then(|plain| String::from_utf8(plain).ok())
                .or_else(|| Some(encoded.clone()))
        }
        (Some(plain), None) => Some(plain),
        _ => None,
    };

    let real_online_status = fetch_real_presence(&state, &identity.id, &online_status).await;
    let (created_at, total_game_seconds, total_music_seconds, show_activity_badges, unique_games_count, unique_artists_count) = {
        let db = state.db.read().await;
        let created = db.get_profile_created_at(&identity.id).ok().flatten();
        let (g, m, s) = db.get_local_activity_badges(&identity.id).unwrap_or((0, 0, true));
        let (ug, ua) = db.get_local_activity_discovery_counts(&identity.id).unwrap_or((0, 0));
        (created, g, m, s, ug, ua)
    };

    Ok(UserProfileResponse {
        user_id: identity.id.to_string(),
        username,
        display_name,
        avatar_hash,
        banner_hash,
        profile_gradient,
        bio,
        custom_status,
        online_status: real_online_status,
        friend_status: "friends".into(),
        created_at,
        total_game_seconds,
        total_music_seconds,
        show_activity_badges,
        unique_games_count,
        unique_artists_count,
    })
}

/// Kullanıcı adından profil çözümleme — `veilanon://u/<username>` derin
/// bağlantıları ve https://veilanon.com/u/<username> paylaşım linkleri için.
#[tauri::command]
pub async fn resolve_username(username: String, state: State<'_, AppState>) -> Result<UserProfileResponse, VeilError> {
    let identity = {
        let guard = state.get_or_restore_identity().await;
        guard.as_ref().ok_or(VeilError::Unauthenticated)?.clone()
    };
    let clean_username = sanitize_username_input(&username);
    if clean_username.is_empty() || clean_username.len() > 64 {
        return Err(VeilError::InvalidInput("Invalid username".into()));
    }

    if clean_username.eq_ignore_ascii_case(&identity.username) || clean_username == identity.id.to_string() {
        let (full_self, (bg, bm, bshow), (ug_cnt, ua_cnt)) = {
            let db = state.db.read().await;
            (
                db.get_profile_full_by_id(&identity.id).ok().flatten(),
                db.get_local_activity_badges(&identity.id).unwrap_or((0, 0, true)),
                db.get_local_activity_discovery_counts(&identity.id).unwrap_or((0, 0)),
            )
        };
        let local_status = full_self.as_ref().map(|p| p.5.as_str()).unwrap_or("online");
        let real_status = fetch_real_presence(&state, &identity.id, local_status).await;
        return Ok(UserProfileResponse {
            user_id: identity.id.to_string(),
            username: identity.username.clone(),
            display_name: identity.display_name.clone(),
            avatar_hash: identity.avatar_hash.clone(),
            banner_hash: identity.banner_hash.clone(),
            profile_gradient: identity.profile_gradient.clone().or_else(|| full_self.as_ref().and_then(|p| p.7.clone())),
            bio: full_self.as_ref().and_then(|p| p.4.clone()),
            custom_status: full_self.as_ref().and_then(|p| p.6.clone()),
            online_status: real_status,
            friend_status: "friends".into(),
            created_at: None,
            total_game_seconds: bg,
            total_music_seconds: bm,
            show_activity_badges: bshow,
            unique_games_count: ug_cnt,
            unique_artists_count: ua_cnt,
        });
    }

    // Remote-first lookup when Supabase is configured (never holds `state.db` across `.await`)
    let profile = if config::configured("VEILANON_SUPABASE_URL") {
        match fetch_profile_remotely(&state, &clean_username, false).await {
            Ok(Some((id, uname, display, avatar, dh, signing, banner, bio, grad))) => {
                let db = state.db.read().await;
                let _ = db.upsert_profile(
                    &id,
                    &uname,
                    &display,
                    avatar.as_deref(),
                    dh.as_deref(),
                    signing.as_deref(),
                    banner.as_deref(),
                    bio.as_deref(),
                    None,
                );
                let _ = db.set_user_profile_gradient(&id, grad.as_deref());
                Some((id, uname, display, avatar))
            }
            Ok(None) => None,
            Err(e) => {
                // Fall back to local cache if network is unreachable
                let db = state.db.read().await;
                match db.get_profile_by_username(&clean_username)? {
                    Some(cached) => Some(cached),
                    None => return Err(e),
                }
            }
        }
    } else {
        let db = state.db.read().await;
        db.get_profile_by_username(&clean_username)?
    };
    let Some((target, target_username, display_name, avatar_hash)) = profile else {
        return Err(VeilError::InvalidInput("Kullanıcı bulunamadı. Lütfen kullanıcı adını kontrol edin.".into()));
    };

    let db = state.db.read().await;
    let friend_status = if target == identity.id {
        "friends".to_string()
    } else {
        let row = db.query_row(
            "SELECT status FROM friends WHERE user_id = ?1 AND friend_id = ?2",
            rusqlite::params![identity.id.to_string(), target.to_string()],
            |r| r.get::<_, String>(0),
        );
        row.unwrap_or_else(|_| "none".to_string())
    };

    let full_target = db.get_profile_full_by_id(&target).ok().flatten();
    let banner_hash = full_target.as_ref().and_then(|p| p.3.clone());
    let custom_status = full_target.as_ref().and_then(|p| p.6.clone());
    let profile_gradient = full_target.as_ref().and_then(|p| p.7.clone());
    let bio = full_target.as_ref().and_then(|p| p.4.clone());
    let local_status = full_target.as_ref().map(|p| p.5.as_str()).unwrap_or("offline");
    let (raw_game_seconds, raw_music_seconds, show_activity_badges) = db.get_profile_activity_badges(&target);
    let (raw_games_count, raw_artists_count) = db.get_profile_discovery_counts(&target);
    let expose_totals = target == identity.id || show_activity_badges;
    let total_game_seconds = if expose_totals { raw_game_seconds } else { 0 };
    let total_music_seconds = if expose_totals { raw_music_seconds } else { 0 };
    let unique_games_count = if expose_totals { raw_games_count } else { 0 };
    let unique_artists_count = if expose_totals { raw_artists_count } else { 0 };
    drop(db);

    let real_online_status = fetch_real_presence(&state, &target, local_status).await;

    Ok(UserProfileResponse {
        user_id: target.to_string(),
        username: target_username,
        display_name,
        avatar_hash,
        banner_hash,
        profile_gradient,
        bio,
        custom_status,
        online_status: real_online_status,
        friend_status,
        created_at: None,
        total_game_seconds,
        total_music_seconds,
        show_activity_badges,
        unique_games_count,
        unique_artists_count,
    })
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MutualSpaceInfo {
    pub id: String,
    pub name: String,
    pub icon_hash: Option<String>,
    pub member_count: u32,
    pub banner_hash: Option<String>,
    pub description: Option<String>,
    pub custom_link: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MutualFriendInfo {
    pub user_id: String,
    pub username: String,
    pub display_name: String,
    pub avatar_hash: Option<String>,
    pub online_status: String,
}

#[tauri::command]
pub async fn get_mutual_spaces(
    user_id: String,
    state: State<'_, AppState>,
) -> Result<Vec<MutualSpaceInfo>, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let target = parse_user_id(&user_id)?;

    let db = state.db.read().await;
    let spaces = db.list_spaces()?;
    let mut mutual = Vec::new();

    for space in spaces {
        if space.id == Uuid::nil() {
            continue;
        }
        let is_me_member = db.is_space_member(&space.id, &identity.id)?;
        let is_target_member = db.is_space_member(&space.id, &target)?;
        if is_me_member && is_target_member {
            mutual.push(MutualSpaceInfo {
                id: space.id.to_string(),
                name: space.name,
                icon_hash: space.icon_hash,
                member_count: space.member_count as u32,
                banner_hash: space.banner_hash,
                description: space.description,
                custom_link: space.custom_link,
            });
        }
    }

    Ok(mutual)
}

#[tauri::command]
pub async fn get_mutual_friends(
    user_id: String,
    state: State<'_, AppState>,
) -> Result<Vec<MutualFriendInfo>, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let target = parse_user_id(&user_id)?;

    let db = state.db.read().await;
    let my_friends = db.list_friends(&identity.id)?;
    let target_friends = db.list_friends(&target)?;

    let target_friend_ids: std::collections::HashSet<Uuid> = target_friends
        .iter()
        .filter(|f| f.status == "accepted" || f.status == "friends")
        .map(|f| f.user_id)
        .collect();

    let mut mutual = Vec::new();
    for mf in my_friends {
        if (mf.status == "accepted" || mf.status == "friends") && target_friend_ids.contains(&mf.user_id) && mf.user_id != identity.id && mf.user_id != target {
            let avatar_hash = db.get_profile_by_id(&mf.user_id).ok().flatten().and_then(|p| p.2);
            mutual.push(MutualFriendInfo {
                user_id: mf.user_id.to_string(),
                username: mf.username,
                display_name: mf.display_name,
                avatar_hash,
                online_status: mf.online_status,
            });
        }
    }

    Ok(mutual)
}

#[tauri::command]
pub async fn channel_members_list(
    channel_id: String,
    state: State<'_, AppState>,
) -> Result<Vec<super::spaces::MemberInfo>, VeilError> {
    let identity = state.get_or_restore_identity().await;
    let identity = identity.as_ref().ok_or(VeilError::Unauthenticated)?;
    let channel_uuid = Uuid::parse_str(&channel_id)
        .map_err(|_| VeilError::InvalidInput("Invalid channel ID".into()))?;

    let mut member_ids = {
        let db = state.db.read().await;
        db.list_channel_members(&channel_uuid)?
    };

    if config::configured("VEILANON_SUPABASE_URL") {
        let cm_filter = format!("channel_id=eq.{}&select=user_id", channel_uuid);
        if let Ok(cm_rows) = select_with_auth_retry::<serde_json::Value>(
            &state,
            "channel_members",
            &cm_filter,
            None,
            Some(100),
        )
        .await
        {
            let mut remote_ids: Vec<Uuid> = Vec::new();
            for row in cm_rows {
                if let Some(uid) = row
                    .get("user_id")
                    .and_then(|v| v.as_str())
                    .and_then(|s| Uuid::parse_str(s).ok())
                {
                    if !remote_ids.contains(&uid) {
                        remote_ids.push(uid);
                    }
                }
            }
            if !remote_ids.is_empty() {
                let db = state.db.read().await;
                for uid in &remote_ids {
                    let _ = db.add_channel_member(&channel_uuid, uid);
                }
                member_ids = db.list_channel_members(&channel_uuid).unwrap_or(remote_ids);
            }
        }
    }

    if !member_ids.contains(&identity.id) {
        member_ids.push(identity.id);
    }
    member_ids.sort();
    member_ids.dedup();

    let mut missing_profiles: Vec<Uuid> = Vec::new();
    {
        let db = state.db.read().await;
        for uid in &member_ids {
            let needs_fetch = match db.get_profile_by_id(uid).ok().flatten() {
                None => true,
                Some((uname, disp, _, _, _)) => uname.trim().is_empty() && disp.trim().is_empty(),
            };
            if needs_fetch {
                missing_profiles.push(*uid);
            }
        }
    }

    if !missing_profiles.is_empty() && config::configured("VEILANON_SUPABASE_URL") {
        let id_csv: Vec<String> = missing_profiles.iter().map(|u| u.to_string()).collect();
        let u_filter_full = format!(
            "id=in.({})&select=id,username,display_name,avatar_hash,banner_hash,online_status,profile_gradient,total_game_seconds,total_music_seconds,show_activity_badges",
            id_csv.join(",")
        );
        let u_rows_res = match select_with_auth_retry::<serde_json::Value>(
            &state,
            "users",
            &u_filter_full,
            None,
            Some(100),
        )
        .await
        {
            Ok(rows) => Ok(rows),
            Err(_) => {
                let u_filter_fallback = format!(
                    "id=in.({})&select=id,username,display_name,avatar_hash,banner_hash,online_status",
                    id_csv.join(",")
                );
                select_with_auth_retry::<serde_json::Value>(
                    &state,
                    "users",
                    &u_filter_fallback,
                    None,
                    Some(100),
                )
                .await
            }
        };
        if let Ok(u_rows) = u_rows_res
        {
            let db = state.db.read().await;
            for u in u_rows {
                if let (Some(uid_str), Some(uname)) = (
                    u.get("id").and_then(|v| v.as_str()),
                    u.get("username").and_then(|v| v.as_str()),
                ) {
                    if let Ok(uid) = Uuid::parse_str(uid_str) {
                        let disp = u.get("display_name").and_then(|v| v.as_str()).unwrap_or("");
                        let av = u.get("avatar_hash").and_then(|v| v.as_str());
                        let banner = u.get("banner_hash").and_then(|v| v.as_str());
                        let status = u.get("online_status").and_then(|v| v.as_str());
                        let _ = db.upsert_profile(&uid, uname, disp, av, banner, None, None, status, None);
                        if u.get("profile_gradient").is_some() {
                            let grad = u
                                .get("profile_gradient")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty() && *s != "none");
                            let _ = db.set_user_profile_gradient(&uid, grad);
                        }
                        let (bg, bm, bshow) = super::auth::extract_user_badge_fields(&u);
                        if bg.is_some() || bm.is_some() || bshow.is_some() {
                            let _ = db.set_user_profile_activity_badges(&uid, bg, bm, bshow);
                        }
                    }
                }
            }
        }
    }

    let mut presence_map: std::collections::HashMap<Uuid, String> = std::collections::HashMap::new();
    if config::configured("VEILANON_SUPABASE_URL") && !member_ids.is_empty() {
        let id_csv: Vec<String> = member_ids.iter().map(|u| u.to_string()).collect();
        let p_filter = format!(
            "user_id=in.({})&select=user_id,status,heartbeat_at,last_seen",
            id_csv.join(",")
        );
        if let Ok(p_rows) = select_with_auth_retry::<serde_json::Value>(
            &state,
            "presence",
            &p_filter,
            None,
            Some(100),
        )
        .await
        {
            let now = chrono::Utc::now();
            for row in p_rows {
                if let Some(uid) = row
                    .get("user_id")
                    .and_then(|v| v.as_str())
                    .and_then(|s| Uuid::parse_str(s).ok())
                {
                    let raw = row.get("status").and_then(|v| v.as_str()).unwrap_or("offline");
                    let fresh = row
                        .get("heartbeat_at")
                        .or_else(|| row.get("last_seen"))
                        .and_then(|v| v.as_str())
                        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                        .map(|t| (now - t.with_timezone(&chrono::Utc)).num_seconds() <= 90)
                        .unwrap_or(false);
                    let eff = if !fresh || raw == "offline" || (raw == "invisible" && uid != identity.id) {
                        "offline".to_string()
                    } else {
                        raw.to_string()
                    };
                    presence_map.insert(uid, eff);
                }
            }
        }
    }

    let db = state.db.read().await;
    let mut members = Vec::with_capacity(member_ids.len());
    for uid in member_ids {
        let (uname, disp, av, _, local_status) = db
            .get_profile_by_id(&uid)
            .ok()
            .flatten()
            .unwrap_or_else(|| (String::new(), String::new(), None, None, "offline".to_string()));
        let online_status = presence_map.remove(&uid).unwrap_or(local_status);
        let display_name = if !disp.trim().is_empty() {
            disp
        } else if !uname.trim().is_empty() {
            uname.clone()
        } else {
            format!("Kullanıcı-{}", &uid.to_string()[..6])
        };
        let username = if uname.trim().is_empty() {
            uid.to_string()[..8].to_string()
        } else {
            uname
        };
        let full_opt = db.get_profile_full_by_id(&uid).ok().flatten();
        let profile_gradient = full_opt.and_then(|p| p.7);
        let (raw_game_seconds, raw_music_seconds, show_activity_badges) =
            db.get_profile_activity_badges(&uid);
        let (raw_games_count, raw_artists_count) =
            db.get_profile_discovery_counts(&uid);
        let expose_totals = uid == identity.id || show_activity_badges;
        members.push(super::spaces::MemberInfo {
            user_id: uid.to_string(),
            username,
            display_name,
            avatar_hash: av,
            profile_gradient,
            role_ids: vec![],
            online_status,
            is_bot: false,
            timeout_until: None,
            total_game_seconds: if expose_totals { raw_game_seconds } else { 0 },
            total_music_seconds: if expose_totals { raw_music_seconds } else { 0 },
            show_activity_badges,
            unique_games_count: if expose_totals { raw_games_count } else { 0 },
            unique_artists_count: if expose_totals { raw_artists_count } else { 0 },
        });
    }

    Ok(members)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_fetch_error_when_timeout_returns_unreachable_message() {
        // Given a flattened transport timeout error
        let err = map_fetch_error("operation timed out".to_string());
        // Then it maps to the unreachable message, never to not-found semantics
        match err {
            VeilError::Network(msg) => assert_eq!(msg, PROFILE_UNREACHABLE_MSG),
            other => panic!("expected Network, got {other:?}"),
        }
    }

    #[test]
    fn map_fetch_error_when_connection_failure_returns_unreachable_message() {
        let err = map_fetch_error("error connecting to host".to_string());
        assert!(matches!(err, VeilError::Network(m) if m == PROFILE_UNREACHABLE_MSG));
    }

    #[test]
    fn map_fetch_error_when_auth_status_returns_auth_message() {
        let err = map_fetch_error("not authenticated".to_string());
        assert!(matches!(err, VeilError::Network(m) if m == PROFILE_AUTH_MSG));
    }

    #[test]
    fn map_fetch_error_when_server_status_returns_server_error_message() {
        let err = map_fetch_error("server returned an error: 502".to_string());
        assert!(matches!(err, VeilError::Network(m) if m == PROFILE_SERVER_ERR_MSG));

        let err_401 = map_fetch_error("HTTP status client error (401 Unauthorized)".to_string());
        assert!(matches!(err_401, VeilError::Network(m) if m == PROFILE_AUTH_MSG));

        let err_429 = map_fetch_error("HTTP 429 rate limit exceeded".to_string());
        assert!(matches!(err_429, VeilError::Network(m) if m == PROFILE_RATE_LIMIT_MSG));
    }

    #[test]
    fn map_fetch_error_when_unknown_returns_unreachable_by_default() {
        let err = map_fetch_error("something odd happened".to_string());
        assert!(matches!(err, VeilError::Network(m) if m == PROFILE_UNREACHABLE_MSG));
    }

    #[test]
    fn unreachable_and_auth_messages_are_distinct() {
        assert_ne!(PROFILE_UNREACHABLE_MSG, PROFILE_AUTH_MSG);
    }

    #[test]
    fn to_friend_info_masks_totals_when_badges_hidden() {
        let row = FriendRow {
            user_id: Uuid::new_v4(),
            username: "alice".into(),
            display_name: "Alice".into(),
            avatar_hash: None,
            profile_gradient: None,
            status: "accepted".into(),
            online_status: "online".into(),
            total_game_seconds: 72_000,
            total_music_seconds: 36_000,
            show_activity_badges: false,
            unique_games_count: 8,
            unique_artists_count: 15,
        };
        let hidden = to_friend_info(&row);
        assert_eq!(hidden.total_game_seconds, 0);
        assert_eq!(hidden.total_music_seconds, 0);
        assert_eq!(hidden.unique_games_count, 0);
        assert_eq!(hidden.unique_artists_count, 0);
        assert!(!hidden.show_activity_badges);

        let visible = to_friend_info(&FriendRow {
            show_activity_badges: true,
            ..row
        });
        assert_eq!(visible.total_game_seconds, 72_000);
        assert_eq!(visible.total_music_seconds, 36_000);
        assert_eq!(visible.unique_games_count, 8);
        assert_eq!(visible.unique_artists_count, 15);
        assert!(visible.show_activity_badges);
    }

    #[test]
    fn profile_revision_detects_activity_badge_changes() {
        let base = profile_revision("alice", "Alice", None, None, None, None, 18_000, 9_000, true, 3, 5);
        let toggled = profile_revision("alice", "Alice", None, None, None, None, 18_000, 9_000, false, 3, 5);
        let more_game = profile_revision("alice", "Alice", None, None, None, None, 36_000, 9_000, true, 3, 5);
        let more_music = profile_revision("alice", "Alice", None, None, None, None, 18_000, 18_000, true, 3, 5);
        let more_games_cnt = profile_revision("alice", "Alice", None, None, None, None, 18_000, 9_000, true, 4, 5);
        let more_artists_cnt = profile_revision("alice", "Alice", None, None, None, None, 18_000, 9_000, true, 3, 6);

        assert_ne!(base, toggled);
        assert_ne!(base, more_game);
        assert_ne!(base, more_music);
        assert_ne!(base, more_games_cnt);
        assert_ne!(base, more_artists_cnt);
    }

    #[test]
    fn dm_open_plan_rejects_new_uuid_on_remote_error_and_reconciles_forked_local() {
        let canonical = Uuid::new_v4();
        let forked = Uuid::new_v4();

        // Remote error with no local DM -> MUST return Err (never mint a fresh UUID).
        assert!(plan_dm_open(None, Err("401 Unauthorized")).is_err());

        // Remote error when local exists -> keep existing offline DM.
        assert_eq!(
            plan_dm_open(Some(forked), Err("offline")),
            Ok(DmOpenPlan::UseLocal(forked))
        );

        // Remote returns canonical DM while local holds forked UUID -> AdoptRemote(canonical).
        assert_eq!(
            plan_dm_open(Some(forked), Ok(Some(canonical))),
            Ok(DmOpenPlan::AdoptRemote(canonical))
        );

        // Matching canonical local + remote -> UseLocal(canonical).
        assert_eq!(
            plan_dm_open(Some(canonical), Ok(Some(canonical))),
            Ok(DmOpenPlan::UseLocal(canonical))
        );

        // Remote returns None and local missing -> safe to create new DM.
        assert_eq!(plan_dm_open(None, Ok(None)), Ok(DmOpenPlan::CreateNew));
    }

    #[test]
    fn adopt_remote_direct_dm_reconciles_forked_local_pair_to_canonical() {
        let mut db_path = std::env::temp_dir();
        db_path.push(format!("ldchat-dm-reconcile-{}.db", Uuid::new_v4()));
        let db = crate::db::Database::open(&db_path).expect("open temp db");
        db.run_migrations().expect("migrate temp db");
        let me = Uuid::new_v4();
        let peer = Uuid::new_v4();
        let canonical = Uuid::new_v4();

        let forked_row = db
            .create_direct_dm(&me, &peer, "Peer", None)
            .expect("create forked dm");
        assert_ne!(forked_row.id, canonical);

        let adopted = db
            .adopt_remote_direct_dm(&canonical, &me, &peer, "Peer")
            .expect("adopt canonical dm");
        assert_eq!(adopted.id, canonical);

        let resolved = db
            .find_direct_dm(&me, &peer)
            .expect("find dm")
            .expect("resolved dm row");
        assert_eq!(resolved.id, canonical);

        let _ = std::fs::remove_file(&db_path);
    }

    #[test]
    fn auth_retry_predicate_detects_401_and_403_only() {
        assert!(should_retry_auth_error(&VeilError::Unauthenticated));
        assert!(should_retry_auth_error(&VeilError::PermissionDenied));
        assert!(!should_retry_auth_error(&VeilError::Network("timeout".into())));
        assert!(!should_retry_auth_error(&VeilError::InvalidInput("bad".into())));
    }

    #[test]
    fn escape_ilike_literal_escapes_postgrest_wildcards() {
        assert_eq!(
            escape_ilike_literal(r"alice*_%\bob"),
            r"alice\*\_\%\\bob"
        );
    }

    #[test]
    fn evaluate_friend_add_guard_rejects_bots_and_blocks() {
        assert!(matches!(
            evaluate_friend_add_guard(false, false, true),
            Err(VeilError::InvalidInput(_))
        ));
        assert!(matches!(
            evaluate_friend_add_guard(true, false, false),
            Err(VeilError::InvalidInput(_))
        ));
        assert!(matches!(
            evaluate_friend_add_guard(false, true, false),
            Err(VeilError::InvalidInput(_))
        ));
        assert!(evaluate_friend_add_guard(false, false, false).is_ok());
    }

    #[test]
    fn map_accept_friend_error_maps_invalid_input_and_400() {
        assert!(matches!(
            map_accept_friend_error(VeilError::InvalidInput("missing".into())),
            VeilError::InvalidInput(_)
        ));
        assert!(matches!(
            map_accept_friend_error(VeilError::ServerError { code: 400 }),
            VeilError::InvalidInput(_)
        ));
        assert!(matches!(
            map_accept_friend_error(VeilError::Unauthenticated),
            VeilError::Network(msg) if msg == PROFILE_AUTH_MSG
        ));
    }
}

