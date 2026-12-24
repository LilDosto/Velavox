//! Persistent game/music activity history and profile showcase data.
//!
//! Tables are created lazily; no schema migration is required for existing
//! installs. Only aggregate metadata is stored (no message content).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{Emitter, State};

use crate::db::Database;
use crate::error::VeilResult;
use crate::state::AppState;

static BACKFILL_DONE: AtomicBool = AtomicBool::new(false);
static BACKFILL_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static PURGE_DONE: AtomicBool = AtomicBool::new(false);
static LAST_BACKFILL_ATTEMPT: Mutex<Option<Instant>> = Mutex::new(None);
const BACKFILL_COOLDOWN: Duration = Duration::from_secs(600);
const STALE_GAME_COVER_PREDICATE: &str = "cover_url IS NULL
    OR cover_url = ''
    OR cover_url LIKE '%/library_600x900%'
    OR cover_url LIKE '%/header.jpg%'
    OR cover_url LIKE '%bnetcmsus-a.akamaihd.net/cms/blog_header/2g/2G4VHH4Q7M0B1600000000000%'
    OR cover_url LIKE '%3d5b2f2a4b6f4f1f5c1e0b2c9d8a7f6e%'";

pub(crate) fn reset_backfill_state() {
    BACKFILL_DONE.store(false, Ordering::SeqCst);
    BACKFILL_IN_FLIGHT.store(false, Ordering::SeqCst);
    PURGE_DONE.store(false, Ordering::SeqCst);
    if let Ok(mut guard) = LAST_BACKFILL_ATTEMPT.lock() {
        *guard = None;
    }
}

/// Pick the best AppID to resolve a stale cover: explicit column first, then
/// the legacy `/apps/<id>/` URL segment, then the known-executable name map.
fn backfill_target_appid(app_id: Option<&str>, cover_url: Option<&str>, name: &str) -> Option<u32> {
    app_id
        .and_then(|v| v.trim().parse::<u32>().ok())
        .or_else(|| cover_url.and_then(super::activity::extract_steam_appid_from_url))
        .or_else(|| super::activity::known_steam_app_id_by_name(name))
}

fn store_resolved_game_cover(
    db: &Database,
    game_key: &str,
    app_id: u32,
    cover_url: &str,
) -> VeilResult<bool> {
    let changed = db.execute(
        "UPDATE activity_games SET cover_url = ?1, app_id = ?2 WHERE game_key = ?3",
        rusqlite::params![cover_url, app_id.to_string(), game_key],
    )?;
    Ok(changed > 0)
}

fn should_skip_completed_backfill(is_done: bool, has_stale_rows: Option<bool>) -> bool {
    is_done && has_stale_rows != Some(true)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameStat {
    pub name: String,
    pub total_minutes: i64,
    pub last_played_at: i64,
    pub cover_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub app_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackStat {
    pub title: String,
    pub artist: String,
    pub art_url: Option<String>,
    pub played_at: i64,
    pub play_count: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivitySummary {
    pub recent_games: Vec<GameStat>,
    pub top_games: Vec<GameStat>,
    pub recent_tracks: Vec<TrackStat>,
    pub top_tracks: Vec<TrackStat>,
}

impl ActivitySummary {
    pub(crate) fn is_empty(&self) -> bool {
        self.recent_games.is_empty()
            && self.top_games.is_empty()
            && self.recent_tracks.is_empty()
            && self.top_tracks.is_empty()
    }
}

pub(crate) fn ensure_tables(db: &Database) -> VeilResult<()> {
    if db.is_activity_tables_ready() {
        return Ok(());
    }
    db.execute(
        "CREATE TABLE IF NOT EXISTS activity_games (
            game_key TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            total_seconds INTEGER NOT NULL DEFAULT 0,
            last_played_at INTEGER NOT NULL DEFAULT 0,
            cover_url TEXT
        )",
        [],
    )?;
    db.execute(
        "CREATE TABLE IF NOT EXISTS activity_tracks (
            track_key TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            artist TEXT NOT NULL,
            art_url TEXT,
            played_at INTEGER NOT NULL DEFAULT 0,
            play_count INTEGER NOT NULL DEFAULT 1
        )",
        [],
    )?;
    // Migrate databases created before play_count existed.
    let has_play_count = db
        .query_map("PRAGMA table_info(activity_tracks)", [], |row| row.get::<_, String>(1))
        .map(|rows| rows.iter().any(|name| name == "play_count"))
        .unwrap_or(false);
    if !has_play_count {
        db.execute(
            "ALTER TABLE activity_tracks ADD COLUMN play_count INTEGER NOT NULL DEFAULT 1",
            [],
        )?;
    }
    db.execute(
        "CREATE INDEX IF NOT EXISTS idx_activity_tracks_recent ON activity_tracks(played_at DESC)",
        [],
    )?;
    db.execute(
        "CREATE INDEX IF NOT EXISTS idx_activity_tracks_top ON activity_tracks(play_count DESC, played_at DESC)",
        [],
    )?;
    // Optional Steam AppID for verified cover resolution (backfill). Keeping the
    // game_key name-based means existing rows never split or duplicate.
    let has_app_id = db
        .query_map("PRAGMA table_info(activity_games)", [], |row| row.get::<_, String>(1))
        .map(|rows| rows.iter().any(|name| name == "app_id"))
        .unwrap_or(false);
    if !has_app_id {
        db.execute("ALTER TABLE activity_games ADD COLUMN app_id TEXT", [])?;
    }
    db.execute(
        "CREATE TABLE IF NOT EXISTS activity_discovered_games (
            game_key TEXT PRIMARY KEY,
            first_seen_at INTEGER NOT NULL
        )",
        [],
    )?;
    db.execute(
        "CREATE TABLE IF NOT EXISTS activity_discovered_artists (
            artist_key TEXT PRIMARY KEY,
            first_seen_at INTEGER NOT NULL
        )",
        [],
    )?;
    db.mark_activity_tables_ready();
    Ok(())
}

fn game_key(name: &str, app_id: Option<&str>) -> String {
    app_id
        .filter(|v| !v.trim().is_empty())
        .map(|v| format!("app:{}", v.trim()))
        .unwrap_or_else(|| format!("name:{}", name.trim().to_lowercase()))
}

fn vertical_cover(url: Option<String>) -> Option<String> {
    url.filter(|u| !cover_is_broken_builtin(u))
}

fn cover_is_broken_builtin(url: &str) -> bool {
    let u = url.trim();
    u.contains("bnetcmsus-a.akamaihd.net/cms/blog_header/2g/2G4VHH4Q7M0B1600000000000")
        || u.contains("3d5b2f2a4b6f4f1f5c1e0b2c9d8a7f6e")
}

pub(crate) fn cover_is_stale(cover: Option<&str>) -> bool {
    match cover {
        None => true,
        Some(url) => {
            let u = url.trim();
            u.is_empty()
                || u.contains("library_600x900")
                || u.contains("/header.jpg")
                || cover_is_broken_builtin(u)
        }
    }
}

fn track_key(title: &str, artist: &str) -> String {
    format!(
        "{}|{}",
        title.trim().to_lowercase(),
        artist.trim().to_lowercase()
    )
}

pub(crate) fn clean_track_artist(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 8 && trimmed[trimmed.len() - 8..].eq_ignore_ascii_case(" - Topic") {
        trimmed[..trimmed.len() - 8].trim().to_string()
    } else {
        trimmed.to_string()
    }
}

/// Normalizes an artist display name for persistent discovery counting without
/// splitting on commas (preserving names like `"Tyler, The Creator"`).
pub(crate) fn normalize_discovered_artist_key(raw: &str) -> Option<String> {
    let cleaned = clean_track_artist(raw).trim().to_lowercase();
    if cleaned.is_empty()
        || matches!(
            cleaned.as_str(),
            "unknown"
                | "unknown artist"
                | "bilinmeyen"
                | "bilinmeyen sanatçı"
                | "bilinmeyen sanatci"
                | "various artists"
                | "n/a"
                | "none"
                | "-"
        )
    {
        return None;
    }
    Some(cleaned)
}

pub(crate) fn record_game_to_db(
    db: &Database,
    name: &str,
    seconds: u64,
    cover_url: Option<String>,
    app_id: Option<String>,
    min_seconds: u64,
) -> VeilResult<bool> {
    if seconds < min_seconds
        || name.trim().is_empty()
        || super::activity::is_blacklisted_activity_game(name, app_id.as_deref())
    {
        return Ok(false);
    }
    ensure_tables(db)?;
    db.execute(
        "INSERT INTO activity_games (game_key, name, total_seconds, last_played_at, cover_url, app_id)
         VALUES (?1, ?2, ?3, unixepoch(), ?4, ?5)
         ON CONFLICT(game_key) DO UPDATE SET
           name = excluded.name,
           total_seconds = activity_games.total_seconds + excluded.total_seconds,
           last_played_at = unixepoch(),
           cover_url = CASE
             WHEN excluded.cover_url IS NOT NULL
               AND excluded.cover_url NOT LIKE '%/library_600x900%'
               AND (
                 activity_games.cover_url IS NULL
                 OR activity_games.cover_url = ''
                 OR activity_games.cover_url LIKE '%/library_600x900%'
                 OR excluded.cover_url NOT LIKE '%/header.jpg%'
               )
             THEN excluded.cover_url
             ELSE activity_games.cover_url
           END,
           app_id = COALESCE(excluded.app_id, activity_games.app_id)",
        rusqlite::params![
            game_key(name, None),
            name.trim(),
            seconds as i64,
            vertical_cover(cover_url),
            app_id.as_deref().map(str::trim).filter(|v| !v.is_empty())
        ],
    )?;
    let _ = db.execute(
        "INSERT OR IGNORE INTO activity_discovered_games (game_key, first_seen_at) VALUES (?1, unixepoch())",
        rusqlite::params![game_key(name, None)],
    );
    Ok(true)
}

pub(crate) fn record_track_to_db(
    db: &Database,
    title: &str,
    artist: &str,
    art_url: Option<String>,
    seconds: u64,
    min_seconds: u64,
) -> VeilResult<bool> {
    if seconds < min_seconds || title.trim().is_empty() {
        return Ok(false);
    }
    let clean_artist = clean_track_artist(artist);
    ensure_tables(db)?;
    db.execute(
        "INSERT INTO activity_tracks (track_key, title, artist, art_url, played_at, play_count)
         VALUES (?1, ?2, ?3, ?4, unixepoch(), 1)
         ON CONFLICT(track_key) DO UPDATE SET
           art_url = COALESCE(excluded.art_url, activity_tracks.art_url),
           play_count = activity_tracks.play_count +
             (CASE WHEN activity_tracks.played_at < unixepoch() - 60 THEN 1 ELSE 0 END),
           played_at = unixepoch()",
        rusqlite::params![
            track_key(title, &clean_artist),
            title.trim(),
            clean_artist.trim(),
            art_url
        ],
    )?;
    if let Some(artist_key) = normalize_discovered_artist_key(&clean_artist) {
        let _ = db.execute(
            "INSERT OR IGNORE INTO activity_discovered_artists (artist_key, first_seen_at) VALUES (?1, unixepoch())",
            rusqlite::params![artist_key],
        );
    }
    // Preserve all cumulative listening history (consistent with `activity_games`):
    // never delete any track with `play_count > 1`, and only prune one-off
    // (`play_count <= 1`) rows well beyond the top-500 + recent-500 window.
    db.execute(
        "DELETE FROM activity_tracks
         WHERE COALESCE(play_count, 1) <= 1
           AND track_key NOT IN (
             SELECT track_key FROM activity_tracks ORDER BY played_at DESC LIMIT 500
           )
           AND track_key NOT IN (
             SELECT track_key FROM activity_tracks ORDER BY play_count DESC, played_at DESC LIMIT 500
           )",
        [],
    )?;
    Ok(true)
}

pub(crate) async fn record_game_activity_inner(
    state: &AppState,
    name: &str,
    seconds: u64,
    cover_url: Option<String>,
    app_id: Option<String>,
    min_seconds: u64,
    sync_remote: bool,
) -> Result<bool, String> {
    let written = {
        let db = state.db.read().await;
        record_game_to_db(&db, name, seconds, cover_url, app_id, min_seconds)
            .map_err(|e| e.to_string())?
    };
    if written {
        let _ = state.app.emit(
            "veilanon:activity-history-updated",
            serde_json::json!({ "kind": "game" }),
        );
        if sync_remote {
            sync_activity_summary_inner(state).await;
        }
    }
    Ok(written)
}

pub(crate) async fn record_track_activity_inner(
    state: &AppState,
    title: &str,
    artist: &str,
    art_url: Option<String>,
    seconds: u64,
    min_seconds: u64,
    sync_remote: bool,
) -> Result<bool, String> {
    let written = {
        let db = state.db.read().await;
        record_track_to_db(&db, title, artist, art_url, seconds, min_seconds)
            .map_err(|e| e.to_string())?
    };
    if written {
        let _ = state.app.emit(
            "veilanon:activity-history-updated",
            serde_json::json!({ "kind": "music" }),
        );
        if sync_remote {
            sync_activity_summary_inner(state).await;
        }
    }
    Ok(written)
}

#[tauri::command]
pub async fn record_game_activity(
    name: String,
    seconds: u64,
    cover_url: Option<String>,
    app_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    // Ignore accidental sub-minute launches from external callers.
    record_game_activity_inner(state.inner(), &name, seconds, cover_url, app_id, 60, true)
        .await
        .map(|_| ())
}

#[tauri::command]
pub async fn record_track_activity(
    title: String,
    artist: String,
    art_url: Option<String>,
    seconds: u64,
    state: State<'_, AppState>,
) -> Result<(), String> {
    // Only count a track once it has actually been listened to for 15+ s.
    record_track_activity_inner(state.inner(), &title, &artist, art_url, seconds, 15, true)
        .await
        .map(|_| ())
}

/// Monotonic merge from a remote Supabase `ActivitySummary` into local SQLite
/// on login/device switch so hours and track counts are never overwritten to zero.
pub(crate) fn merge_remote_summary_into_db(
    db: &Database,
    remote: &ActivitySummary,
) -> VeilResult<usize> {
    ensure_tables(db)?;
    let mut touched = 0usize;

    for game in remote.recent_games.iter().chain(remote.top_games.iter()) {
        let clean_name = game.name.trim();
        if clean_name.is_empty()
            || super::activity::is_blacklisted_activity_game(clean_name, game.app_id.as_deref())
        {
            continue;
        }
        let secs = game.total_minutes.max(0).saturating_mul(60);
        let resolved_appid = game
            .app_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .or_else(|| {
                backfill_target_appid(None, game.cover_url.as_deref(), clean_name)
                    .map(|id| id.to_string())
            });
        if super::activity::is_blacklisted_activity_game(clean_name, resolved_appid.as_deref()) {
            continue;
        }
        let official_or_cover = super::activity::builtin_cover(clean_name)
            .map(str::to_string)
            .or_else(|| {
                game.cover_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|u| !u.is_empty() && !cover_is_broken_builtin(u))
                    .map(str::to_string)
            });

        let changed = db.execute(
            "INSERT INTO activity_games (game_key, name, total_seconds, last_played_at, cover_url, app_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(game_key) DO UPDATE SET
               total_seconds = MAX(activity_games.total_seconds, excluded.total_seconds),
               last_played_at = MAX(activity_games.last_played_at, excluded.last_played_at),
               cover_url = CASE
                 WHEN activity_games.cover_url IS NULL OR activity_games.cover_url = '' THEN excluded.cover_url
                 WHEN activity_games.cover_url LIKE '%/library_600x900%'
                   AND excluded.cover_url IS NOT NULL
                   AND excluded.cover_url NOT LIKE '%/library_600x900%'
                 THEN excluded.cover_url
                 ELSE activity_games.cover_url
               END,
               app_id = COALESCE(activity_games.app_id, excluded.app_id)",
            rusqlite::params![
                game_key(clean_name, None),
                clean_name,
                secs,
                game.last_played_at.max(0),
                official_or_cover,
                resolved_appid,
            ],
        )?;
        let _ = db.execute(
            "INSERT OR IGNORE INTO activity_discovered_games (game_key, first_seen_at) VALUES (?1, ?2)",
            rusqlite::params![game_key(clean_name, None), game.last_played_at.max(0)],
        );
        touched += changed;
    }

    for track in remote.recent_tracks.iter().chain(remote.top_tracks.iter()) {
        let clean_title = track.title.trim();
        if clean_title.is_empty() {
            continue;
        }
        let clean_artist = clean_track_artist(&track.artist);
        let clean_art = track
            .art_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(str::to_string);
        let changed = db.execute(
            "INSERT INTO activity_tracks (track_key, title, artist, art_url, played_at, play_count)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(track_key) DO UPDATE SET
               played_at = MAX(activity_tracks.played_at, excluded.played_at),
               play_count = MAX(activity_tracks.play_count, excluded.play_count),
               art_url = COALESCE(NULLIF(activity_tracks.art_url, ''), excluded.art_url)",
            rusqlite::params![
                track_key(clean_title, &clean_artist),
                clean_title,
                clean_artist,
                clean_art,
                track.played_at.max(0),
                track.play_count.max(1),
            ],
        )?;
        if let Some(artist_key) = normalize_discovered_artist_key(&clean_artist) {
            let _ = db.execute(
                "INSERT OR IGNORE INTO activity_discovered_artists (artist_key, first_seen_at) VALUES (?1, ?2)",
                rusqlite::params![artist_key, track.played_at.max(0)],
            );
        }
        touched += changed;
    }

    Ok(touched)
}

/// Remove previously recorded blacklisted non-game utilities (e.g. Wallpaper
/// Engine, Lossless Scaling, Soundpad, Dedicated Servers) from local SQLite.
pub(crate) fn purge_blacklisted_games(db: &Database) -> VeilResult<usize> {
    ensure_tables(db)?;
    let rows = db.query_map(
        "SELECT game_key, name, app_id FROM activity_games",
        [],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        },
    )?;

    let mut deleted = 0usize;
    for (game_key, name, app_id) in rows {
        if super::activity::is_blacklisted_activity_game(&name, app_id.as_deref()) {
            deleted += db.execute(
                "DELETE FROM activity_games WHERE game_key = ?1",
                rusqlite::params![game_key],
            )?;
        }
    }
    Ok(deleted)
}

/// On sign-in / startup auth, merge any remote Supabase history into local SQLite
/// monotonically (`MAX`), run cleanup/cover backfill, and sync the combined state.
/// Returns `true` when remote user badge/discovery merge succeeded (or remote is not configured).
pub(crate) async fn sync_remote_merge_on_login(state: &AppState, user_id: &str) -> bool {
    let filter = format!("user_id=eq.{}", user_id);
    if let Ok(rows) = super::auth::select_authenticated::<RemoteActivityRow>(
        state,
        "activity_summaries",
        &filter,
        None,
        Some(1),
    )
    .await
    {
        if let Some(remote_summary) = rows.into_iter().next().and_then(|r| r.summary) {
            let merged = {
                let db = state.db.read().await;
                merge_remote_summary_into_db(&db, &remote_summary).unwrap_or(0)
            };
            if merged > 0 {
                let _ = state.app.emit(
                    "veilanon:activity-history-updated",
                    serde_json::json!({ "merged": merged }),
                );
            }
        }
    }

    let purged = {
        let db = state.db.read().await;
        purge_blacklisted_games(&db).unwrap_or(0)
    };
    PURGE_DONE.store(true, Ordering::SeqCst);
    if purged > 0 {
        let _ = state.app.emit(
            "veilanon:activity-history-updated",
            serde_json::json!({ "purged": purged }),
        );
    }

    backfill_stale_game_covers_inner(state).await;
    sync_activity_summary_inner(state).await;

    // Monotonic max(local, remote) badge sync on login + push backfilled totals once if local > remote.
    if let Ok(uid) = uuid::Uuid::parse_str(user_id) {
        let user_filter_full = format!(
            "id=eq.{}&select=total_game_seconds,total_music_seconds,show_activity_badges,unique_games_count,unique_artists_count",
            uid
        );
        let rows = match super::auth::select_authenticated::<serde_json::Value>(
            state,
            "users",
            &user_filter_full,
            None,
            Some(1),
        )
        .await
        {
            Ok(rows) => Ok(rows),
            Err(_) => {
                let user_filter_fb = format!(
                    "id=eq.{}&select=total_game_seconds,total_music_seconds,show_activity_badges",
                    uid
                );
                super::auth::select_authenticated::<serde_json::Value>(
                    state,
                    "users",
                    &user_filter_fb,
                    None,
                    Some(1),
                )
                .await
            }
        };
        if let Ok(rows) = rows {
            if let Some(row) = rows.first() {
                let (rg, rm, rshow) = super::auth::extract_user_badge_fields(row);
                let (rug, rua) = super::auth::extract_user_discovery_counts(row);
                let remote_game = rg.unwrap_or(0).max(0);
                let remote_music = rm.unwrap_or(0).max(0);
                let remote_games_cnt = rug.unwrap_or(0).max(0);
                let remote_artists_cnt = rua.unwrap_or(0).max(0);
                let (merged_g, merged_m, merged_show, merged_games_cnt, merged_artists_cnt) = {
                    let db = state.db.read().await;
                    let (mg, mm) = db.merge_local_activity_totals(&uid, remote_game, remote_music).unwrap_or((remote_game, remote_music));
                    if let Some(show) = rshow {
                        let _ = db.set_local_show_activity_badges(&uid, show);
                    }
                    let _ = db.sync_local_discovery_counts(&uid);
                    let (mg_cnt, ma_cnt) = db
                        .merge_local_activity_discovery_counts(&uid, remote_games_cnt, remote_artists_cnt)
                        .unwrap_or((remote_games_cnt, remote_artists_cnt));
                    let show_final = db.get_local_activity_badges(&uid).map(|v| v.2).unwrap_or(true);
                    (mg, mm, show_final, mg_cnt, ma_cnt)
                };
                {
                    let mut guard = state.identity.write().await;
                    if let Some(id_mut) = guard.as_mut() {
                        if id_mut.id == uid {
                            id_mut.total_game_seconds = merged_g;
                            id_mut.total_music_seconds = merged_m;
                            id_mut.show_activity_badges = merged_show;
                            id_mut.unique_games_count = merged_games_cnt;
                            id_mut.unique_artists_count = merged_artists_cnt;
                        }
                    }
                }
                super::activity::record_badge_remote_baseline(remote_game, remote_music);
                let _ = state.app.emit(
                    "veilanon:activity-badges-updated",
                    serde_json::json!({
                        "userId": uid.to_string(),
                        "totalGameSeconds": merged_g,
                        "totalMusicSeconds": merged_m,
                        "showActivityBadges": merged_show,
                        "uniqueGamesCount": merged_games_cnt,
                        "uniqueArtistsCount": merged_artists_cnt,
                    }),
                );
                if merged_g > remote_game
                    || merged_m > remote_music
                    || merged_games_cnt > remote_games_cnt
                    || merged_artists_cnt > remote_artists_cnt
                {
                    return super::activity::sync_user_activity_badges_remote(
                        state,
                        &uid,
                        merged_g,
                        merged_m,
                        merged_games_cnt,
                        merged_artists_cnt,
                    )
                    .await;
                }
                return true;
            }
        }
    }
    !crate::config::configured("VEILANON_SUPABASE_URL")
}

/// Upgrade stale/missing/broken covers across ALL local `activity_games` rows
/// without an arbitrary `LIMIT 10`, using bounded rate-limiting and cooldowns.
pub(crate) async fn backfill_stale_game_covers_inner(state: &AppState) {
    if BACKFILL_DONE.load(Ordering::SeqCst) {
        let has_stale_rows = stale_game_cover_rows_exist(state).await;
        if should_skip_completed_backfill(true, has_stale_rows) {
            return;
        }

        // New activity rows can appear after the previous scan completed. Let
        // those rows run immediately instead of keeping the old done/cooldown state.
        BACKFILL_DONE.store(false, Ordering::SeqCst);
        if let Ok(mut guard) = LAST_BACKFILL_ATTEMPT.lock() {
            *guard = None;
        }
    }
    if let Ok(guard) = LAST_BACKFILL_ATTEMPT.lock() {
        if let Some(at) = *guard {
            if at.elapsed() < BACKFILL_COOLDOWN {
                return;
            }
        }
    }
    if BACKFILL_IN_FLIGHT.swap(true, Ordering::SeqCst) {
        return;
    }

    let result: usize = {
        let rows = {
            let db = state.db.read().await;
            let _ = ensure_tables(&db);
            db.query_map(
                &format!(
                    "SELECT game_key, name, app_id, cover_url FROM activity_games
                     WHERE {STALE_GAME_COVER_PREDICATE}
                     ORDER BY CASE WHEN cover_url IS NULL OR trim(cover_url) = '' THEN 0 ELSE 1 END,
                              last_played_at DESC
                     LIMIT 50"
                ),
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .unwrap_or_default()
        };

        let mut updated = 0usize;
        let mut saw_resolvable_failure = false;

        for (game_key, name, app_id, cover_url) in rows {
            if let Some(official) = super::activity::builtin_cover(&name) {
                if cover_url.as_deref() != Some(official) {
                    let db = state.db.read().await;
                    let _ = db.execute(
                        "UPDATE activity_games SET cover_url = ?1 WHERE game_key = ?2",
                        rusqlite::params![official, game_key],
                    );
                    updated += 1;
                }
                continue;
            }

            let Some(target) = backfill_target_appid(app_id.as_deref(), cover_url.as_deref(), &name)
            else {
                // Non-Steam / unknown AppID game (e.g. Epic Games, standalone titles):
                // try name-based game_art lookup before giving up or clearing broken builtin URLs.
                #[cfg(target_os = "windows")]
                {
                    if let Some(resolved) = super::activity::resolve_game_art_by_name(&name).await {
                        if !resolved.is_empty() && cover_url.as_deref() != Some(resolved.as_str()) {
                            let resolved_appid =
                                backfill_target_appid(None, Some(&resolved), &name)
                                    .map(|id| id.to_string());
                            let db = state.db.read().await;
                            let _ = db.execute(
                                "UPDATE activity_games SET cover_url = ?1, app_id = COALESCE(?2, app_id) WHERE game_key = ?3",
                                rusqlite::params![resolved, resolved_appid, game_key],
                            );
                            updated += 1;
                            tokio::time::sleep(Duration::from_millis(250)).await;
                            continue;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(150)).await;
                }
                if cover_url
                    .as_deref()
                    .map(cover_is_broken_builtin)
                    .unwrap_or(false)
                {
                    let db = state.db.read().await;
                    let _ = db.execute(
                        "UPDATE activity_games SET cover_url = NULL WHERE game_key = ?1",
                        rusqlite::params![game_key],
                    );
                    updated += 1;
                }
                continue;
            };

            #[cfg(target_os = "windows")]
            {
                if let Some(resolved) = super::activity::resolve_steam_cover(target).await {
                    if cover_url.as_deref() != Some(resolved.as_str()) {
                        let db = state.db.read().await;
                        if store_resolved_game_cover(&db, &game_key, target, &resolved)
                            .unwrap_or(false)
                        {
                            updated += 1;
                        }
                    }
                } else {
                    saw_resolvable_failure = true;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = (target, &mut saw_resolvable_failure);
            }
        }
        let _ = saw_resolvable_failure;
        updated
    };

    if let Ok(mut guard) = LAST_BACKFILL_ATTEMPT.lock() {
        *guard = Some(Instant::now());
    }
    if stale_game_cover_rows_exist(state).await == Some(false) {
        BACKFILL_DONE.store(true, Ordering::SeqCst);
    }
    if result > 0 {
        let _ = state.app.emit(
            "veilanon:activity-history-updated",
            serde_json::json!({ "updated": result }),
        );
        sync_activity_summary_inner(state).await;
    }
    BACKFILL_IN_FLIGHT.store(false, Ordering::SeqCst);
}

async fn stale_game_cover_rows_exist(state: &AppState) -> Option<bool> {
    let db = state.db.read().await;
    db.query_map(
        &format!("SELECT COUNT(*) FROM activity_games WHERE {STALE_GAME_COVER_PREDICATE}"),
        [],
        |row| row.get::<_, i64>(0),
    )
    .ok()
    .and_then(|rows| rows.into_iter().next())
    .map(|count| count > 0)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearActivityHistoryResponse {
    pub local_cleared: bool,
    pub remote_cleared: bool,
    pub remote_error: Option<String>,
}

/// Atomically wipe all local game/music activity tables and reset local badge
/// totals inside a single SQLite transaction without touching messages,
/// sessions, friends, spaces, or E2EE keys.
pub(crate) fn clear_local_activity_tables(db: &Database) -> VeilResult<()> {
    ensure_tables(db)?;
    db.execute("SAVEPOINT clear_activity_history_sp", [])?;
    let res: VeilResult<()> = (|| {
        db.execute("DELETE FROM activity_games", [])?;
        db.execute("DELETE FROM activity_tracks", [])?;
        db.execute("DELETE FROM activity_discovered_games", [])?;
        db.execute("DELETE FROM activity_discovered_artists", [])?;
        let _ = db.execute(
            "UPDATE local_identity
             SET total_game_seconds = 0,
                 total_music_seconds = 0,
                 unique_games_count = 0,
                 unique_artists_count = 0",
            [],
        );
        Ok(())
    })();
    match res {
        Ok(()) => {
            db.execute("RELEASE SAVEPOINT clear_activity_history_sp", [])?;
            Ok(())
        }
        Err(err) => {
            let _ = db.execute("ROLLBACK TO SAVEPOINT clear_activity_history_sp", []);
            let _ = db.execute("RELEASE SAVEPOINT clear_activity_history_sp", []);
            Err(err)
        }
    }
}

/// Permanently delete all local and remote game/music activity history,
/// discovered counts, badge totals, and active live presence.
#[tauri::command]
pub async fn clear_all_activity_history(
    state: State<'_, AppState>,
) -> VeilResult<ClearActivityHistoryResponse> {
    {
        let db = state.db.read().await;
        clear_local_activity_tables(&db)?;
    }

    if let Some(id_mut) = state.identity.write().await.as_mut() {
        id_mut.total_game_seconds = 0;
        id_mut.total_music_seconds = 0;
        id_mut.unique_games_count = 0;
        id_mut.unique_artists_count = 0;
    }

    reset_backfill_state();
    let (remote_cleared, remote_error) =
        super::activity::clear_live_and_remote_activity(state.inner()).await;

    Ok(ClearActivityHistoryResponse {
        local_cleared: true,
        remote_cleared,
        remote_error,
    })
}

pub(crate) async fn sync_activity_summary_inner(state: &AppState) {
    let Some(identity) = state.get_or_restore_identity().await else {
        return;
    };
    let summary = {
        let db = state.db.read().await;
        summary_snapshot(&db)
    };
    let is_public = state.settings.read().await.show_activity;
    super::activity::persist_activity_summary(
        state,
        &identity.id.to_string(),
        &summary,
        is_public,
    )
    .await;
}

fn game_rows(db: &Database, order: &str) -> VeilResult<Vec<GameStat>> {
    ensure_tables(db)?;
    let mut rows = db.query_map(
        &format!(
            "SELECT name, total_seconds, last_played_at, cover_url, app_id
             FROM activity_games ORDER BY {order} LIMIT 15"
        ),
        [],
        |row| {
            let name: String = row.get(0)?;
            let stored: Option<String> = row.get(3)?;
            let app_id: Option<String> = row.get(4)?;
            let official = super::activity::builtin_cover(&name).map(str::to_string);
            Ok(GameStat {
                name,
                total_minutes: row.get::<_, i64>(1)? / 60,
                last_played_at: row.get(2)?,
                cover_url: official.or_else(|| vertical_cover(stored)),
                app_id,
            })
        },
    )?;
    rows.retain(|g| !super::activity::is_blacklisted_activity_game(&g.name, g.app_id.as_deref()));
    rows.truncate(3);
    Ok(rows)
}

fn track_rows(db: &Database, order: &str, limit: i64) -> Vec<TrackStat> {
    db.query_map(
        &format!(
            "SELECT title, artist, art_url, played_at, COALESCE(play_count, 1)
             FROM activity_tracks ORDER BY {order} LIMIT {limit}"
        ),
        [],
        |row| {
            Ok(TrackStat {
                title: row.get(0)?,
                artist: row.get(1)?,
                art_url: row.get(2)?,
                played_at: row.get(3)?,
                play_count: row.get::<_, Option<i64>>(4)?.unwrap_or(1),
            })
        },
    )
    .unwrap_or_default()
}

pub(crate) fn summary_snapshot(db: &Database) -> ActivitySummary {
    let recent_games = game_rows(db, "last_played_at DESC").unwrap_or_default();
    let top_games = game_rows(db, "total_seconds DESC").unwrap_or_default();
    let _ = ensure_tables(db);
    let recent_tracks = track_rows(db, "played_at DESC", 5);
    let top_tracks = track_rows(db, "play_count DESC, played_at DESC", 5);
    ActivitySummary {
        recent_games,
        top_games,
        recent_tracks,
        top_tracks,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RemoteActivityRow {
    #[serde(default)]
    summary: Option<ActivitySummary>,
    #[serde(rename = "is_public", alias = "isPublic", default)]
    is_public: bool,
}

fn normalize_user_id(value: &str) -> String {
    value.trim().to_lowercase()
}

fn is_foreign_user(user_id: Option<&str>, self_id: Option<&str>) -> bool {
    match user_id.map(str::trim).filter(|v| !v.is_empty()) {
        None => false,
        Some(id) => match self_id {
            None => true,
            Some(self_value) => normalize_user_id(self_value) != normalize_user_id(id),
        },
    }
}

#[tauri::command]
pub async fn get_activity_summary(
    user_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<ActivitySummary, String> {
    let self_id = state
        .identity
        .read()
        .await
        .as_ref()
        .map(|identity| identity.id.to_string());

    if !is_foreign_user(user_id.as_deref(), self_id.as_deref()) {
        if !PURGE_DONE.swap(true, Ordering::SeqCst) {
            let purged = {
                let db = state.db.read().await;
                purge_blacklisted_games(&db).unwrap_or(0)
            };
            if purged > 0 {
                sync_activity_summary_inner(state.inner()).await;
            }
        }
        backfill_stale_game_covers_inner(state.inner()).await;
        let db = state.db.read().await;
        return Ok(summary_snapshot(&db));
    }

    let Some(target) = user_id.as_deref().map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(ActivitySummary::default());
    };
    // The peer's history must never fall back to this device's local snapshot.
    let filter = format!("user_id=eq.{}", target);
    match super::auth::select_authenticated::<RemoteActivityRow>(
        state.inner(),
        "activity_summaries",
        &filter,
        None,
        Some(1),
    )
    .await
    {
        Ok(rows) => {
            let mut summary = rows
                .into_iter()
                .next()
                .filter(|row| row.is_public)
                .and_then(|row| row.summary)
                .unwrap_or_default();
            summary.recent_games.retain(|g| {
                !super::activity::is_blacklisted_activity_game(&g.name, g.app_id.as_deref())
            });
            summary.top_games.retain(|g| {
                !super::activity::is_blacklisted_activity_game(&g.name, g.app_id.as_deref())
            });
            resolve_summary_covers(&mut summary).await;
            Ok(summary)
        }
        Err(err) => Err(format!("activity summary fetch failed: {err}")),
    }
}

/// Resolve missing/stale covers across BOTH `recent_games` and `top_games` using
/// a memoized map (`HashMap<u32, Option<String>>`) so shared games in both lists
/// are updated in tandem with a single network lookup.
pub(crate) async fn resolve_summary_covers_with<F, Fut>(
    summary: &mut ActivitySummary,
    resolver: F,
) where
    F: FnMut(u32) -> Fut,
    Fut: Future<Output = Option<String>>,
{
    resolve_summary_covers_with_fallback(summary, resolver, |_name| async { None }).await;
}

/// Resolve missing/stale covers across BOTH `recent_games` and `top_games` using
/// memoized AppID and name-fallback lookups so both Steam and non-Steam (e.g. Epic)
/// titles are healed in tandem with a single network lookup per distinct game.
pub(crate) async fn resolve_summary_covers_with_fallback<F, Fut, NF, NFut>(
    summary: &mut ActivitySummary,
    mut resolver: F,
    mut name_resolver: NF,
) where
    F: FnMut(u32) -> Fut,
    Fut: Future<Output = Option<String>>,
    NF: FnMut(String) -> NFut,
    NFut: Future<Output = Option<String>>,
{
    let mut resolved: HashMap<u32, Option<String>> = HashMap::new();
    let mut resolved_by_name: HashMap<String, Option<String>> = HashMap::new();
    let mut lookups = 0usize;

    for game in summary
        .recent_games
        .iter_mut()
        .chain(summary.top_games.iter_mut())
    {
        if let Some(official) = super::activity::builtin_cover(&game.name) {
            game.cover_url = Some(official.to_string());
            continue;
        }
        if !cover_is_stale(game.cover_url.as_deref()) {
            continue;
        }
        let app_id = backfill_target_appid(
            game.app_id.as_deref(),
            game.cover_url.as_deref(),
            &game.name,
        );
        if let Some(app_id) = app_id {
            if let Some(cached) = resolved.get(&app_id) {
                if let Some(url) = cached {
                    game.cover_url = Some(url.clone());
                }
                continue;
            }

            if lookups >= 6 {
                continue;
            }
            lookups += 1;
            let url = resolver(app_id).await;
            resolved.insert(app_id, url.clone());
            if let Some(url) = url {
                game.cover_url = Some(url);
            }
            continue;
        }

        // No Steam AppID (e.g. Epic Games or non-Steam title): try name-based art lookup.
        let key = game_key(&game.name, None);
        if let Some(cached) = resolved_by_name.get(&key) {
            if let Some(url) = cached {
                game.cover_url = Some(url.clone());
            } else if game
                .cover_url
                .as_deref()
                .map(cover_is_broken_builtin)
                .unwrap_or(false)
            {
                game.cover_url = None;
            }
            continue;
        }

        if lookups < 6 && !game.name.trim().is_empty() {
            lookups += 1;
            let url = name_resolver(game.name.clone()).await;
            resolved_by_name.insert(key, url.clone());
            if let Some(url) = url {
                game.cover_url = Some(url);
                continue;
            }
        }

        if game
            .cover_url
            .as_deref()
            .map(cover_is_broken_builtin)
            .unwrap_or(false)
        {
            game.cover_url = None;
        }
    }
}

async fn resolve_summary_covers(summary: &mut ActivitySummary) {
    #[cfg(target_os = "windows")]
    {
        resolve_summary_covers_with_fallback(
            summary,
            |app_id| super::activity::resolve_steam_cover(app_id),
            |name| async move { super::activity::resolve_game_art_by_name(&name).await },
        )
        .await;
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = summary;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    use std::sync::Arc;

    fn test_db() -> (Database, PathBuf) {
        let mut path = std::env::temp_dir();
        path.push(format!("ldchat-activity-{}.db", uuid::Uuid::new_v4()));
        (Database::open(&path).unwrap(), path)
    }

    #[test]
    fn backfill_extracts_appid_and_updates_row() {
        let cover = "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/4001890/library_600x900.jpg";
        assert_eq!(super::super::activity::extract_steam_appid_from_url(cover), Some(4001890));
        assert_eq!(backfill_target_appid(None, Some(cover), "How to Fish"), Some(4001890));

        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE activity_games (game_key TEXT PRIMARY KEY, name TEXT NOT NULL, total_seconds INTEGER, last_played_at INTEGER, cover_url TEXT, app_id TEXT);
             INSERT INTO activity_games (game_key, name, cover_url, app_id) VALUES ('name:how to fish', 'How to Fish', 'https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/4001890/library_600x900.jpg', NULL);",
        ).unwrap();
        let header = "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/4001890/header_hashed.jpg";
        conn.execute(
            "UPDATE activity_games SET cover_url = ?1, app_id = ?2 WHERE game_key = ?3",
            rusqlite::params![header, "4001890", "name:how to fish"],
        )
        .unwrap();
        let (got_cover, got_app): (String, String) = conn
            .query_row(
                "SELECT cover_url, app_id FROM activity_games WHERE game_key = 'name:how to fish'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(got_cover, header);
        assert_eq!(got_app, "4001890");
    }

    #[test]
    fn backfill_resolves_and_persists_new_back4blood_alias_row() {
        let (db, path) = test_db();
        ensure_tables(&db).unwrap();
        db.execute(
            "INSERT INTO activity_games (game_key, name, total_seconds, last_played_at, cover_url, app_id)
             VALUES ('name:back4blood', 'back4blood', 164, 1000, NULL, NULL)",
            [],
        )
        .unwrap();

        let target = backfill_target_appid(None, None, "back4blood").unwrap();
        assert_eq!(target, 924970);
        let resolved = "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/924970/abc/library_capsule_2x.jpg";
        assert!(store_resolved_game_cover(&db, "name:back4blood", target, resolved).unwrap());

        let summary = summary_snapshot(&db);
        assert_eq!(summary.recent_games[0].app_id.as_deref(), Some("924970"));
        assert_eq!(summary.recent_games[0].cover_url.as_deref(), Some(resolved));

        drop(db);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }

    #[test]
    fn completed_backfill_reopens_when_new_stale_rows_arrive() {
        assert!(should_skip_completed_backfill(true, Some(false)));
        assert!(!should_skip_completed_backfill(true, Some(true)));
        assert!(should_skip_completed_backfill(true, None));
        assert!(!should_skip_completed_backfill(false, Some(true)));
    }

    #[test]
    fn record_upsert_replaces_stale_library_cover() {
        let (db, path) = test_db();
        ensure_tables(&db).unwrap();
        db.execute(
            "INSERT INTO activity_games (game_key, name, cover_url) VALUES ('name:how to fish', 'How to Fish', 'https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/4001890/library_600x900.jpg')",
            [],
        ).unwrap();
        let capsule = "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/4001890/280684ffc5/library_capsule_2x.jpg";
        record_game_to_db(&db, "How to Fish", 120, Some(capsule.into()), Some("4001890".into()), 60).unwrap();
        let got: String = db
            .query_row(
                "SELECT cover_url FROM activity_games WHERE game_key = 'name:how to fish'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(got, capsule);
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn cover_staleness_detects_legacy_header_and_broken_builtins() {
        assert!(cover_is_stale(None));
        assert!(cover_is_stale(Some("")));
        assert!(cover_is_stale(Some("https://x/apps/4001890/library_600x900.jpg")));
        assert!(cover_is_stale(Some("https://x/apps/4001890/45c4/header.jpg")));
        assert!(cover_is_stale(Some("https://bnetcmsus-a.akamaihd.net/cms/blog_header/2g/2G4VHH4Q7M0B1600000000000.jpg")));
        assert!(!cover_is_stale(Some("https://x/apps/4001890/2806/library_capsule_2x.jpg")));
    }

    #[tokio::test]
    async fn resolve_summary_covers_updates_both_recent_and_top_games_with_single_lookup() {
        let legacy = "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/4001890/library_600x900.jpg";
        let resolved_url = "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/4001890/abc/library_capsule_2x.jpg";
        let mut summary = ActivitySummary {
            recent_games: vec![
                GameStat {
                    name: "How to Fish".into(),
                    total_minutes: 45,
                    last_played_at: 1000,
                    cover_url: Some(legacy.into()),
                    app_id: Some("4001890".into()),
                },
                GameStat {
                    name: "Overwatch 2".into(),
                    total_minutes: 10,
                    last_played_at: 900,
                    cover_url: Some("https://bnetcmsus-a.akamaihd.net/cms/blog_header/2g/2G4VHH4Q7M0B1600000000000.jpg".into()),
                    app_id: None,
                },
            ],
            top_games: vec![GameStat {
                name: "How to Fish".into(),
                total_minutes: 45,
                last_played_at: 1000,
                cover_url: Some(legacy.into()),
                app_id: None,
            }],
            ..Default::default()
        };

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = calls.clone();
        resolve_summary_covers_with(&mut summary, move |app_id| {
            let calls_inner = calls_ref.clone();
            async move {
                calls_inner.fetch_add(1, AtomicOrdering::SeqCst);
                if app_id == 4001890 {
                    Some(resolved_url.to_string())
                } else {
                    Some(format!("https://cdn.example/{app_id}/capsule.jpg"))
                }
            }
        })
        .await;

        assert_eq!(summary.recent_games[0].cover_url.as_deref(), Some(resolved_url));
        assert_eq!(summary.top_games[0].cover_url.as_deref(), Some(resolved_url));
        assert_eq!(
            summary.recent_games[1].cover_url.as_deref(),
            Some("https://cdn.example/2357570/capsule.jpg")
        );
        // 4001890 resolved only ONCE despite appearing in both recent_games & top_games.
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 2);
    }

    #[test]
    fn merge_remote_summary_uses_monotonic_max_and_preserves_local_higher_stats() {
        let (db, path) = test_db();
        ensure_tables(&db).unwrap();
        db.execute(
            "INSERT INTO activity_games (game_key, name, total_seconds, last_played_at, cover_url, app_id)
             VALUES ('name:counter-strike 2', 'Counter-Strike 2', 3600, 2000, NULL, '730')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO activity_tracks (track_key, title, artist, art_url, played_at, play_count)
             VALUES ('song|artist', 'Song', 'Artist', NULL, 1000, 5)",
            [],
        )
        .unwrap();

        let remote = ActivitySummary {
            recent_games: vec![
                GameStat {
                    name: "Counter-Strike 2".into(),
                    total_minutes: 30, // 1800s < local 3600s -> keep 3600s
                    last_played_at: 1500,
                    cover_url: Some("https://cdn/cs2_capsule.jpg".into()),
                    app_id: Some("730".into()),
                },
                GameStat {
                    name: "Minecraft".into(),
                    total_minutes: 120,
                    last_played_at: 3000,
                    cover_url: Some("/game-covers/minecraft.svg".into()),
                    app_id: None,
                },
            ],
            top_games: vec![],
            recent_tracks: vec![TrackStat {
                title: "Song".into(),
                artist: "Artist - Topic".into(),
                art_url: Some("https://cdn/art.jpg".into()),
                played_at: 4000,
                play_count: 8,
            }],
            top_tracks: vec![],
        };

        merge_remote_summary_into_db(&db, &remote).unwrap();

        let (cs_secs, cs_last, cs_cover): (i64, i64, Option<String>) = db
            .query_row(
                "SELECT total_seconds, last_played_at, cover_url FROM activity_games WHERE game_key = 'name:counter-strike 2'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(cs_secs, 3600);
        assert_eq!(cs_last, 2000);
        assert_eq!(cs_cover.as_deref(), Some("https://cdn/cs2_capsule.jpg"));

        let mc_secs: i64 = db
            .query_row(
                "SELECT total_seconds FROM activity_games WHERE game_key = 'name:minecraft'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(mc_secs, 7200);

        let (plays, played_at, art): (i64, i64, Option<String>) = db
            .query_row(
                "SELECT play_count, played_at, art_url FROM activity_tracks WHERE track_key = 'song|artist'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(plays, 8);
        assert_eq!(played_at, 4000);
        assert_eq!(art.as_deref(), Some("https://cdn/art.jpg"));

        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn postgrest_snake_case_is_public_is_accepted() {
        let row: RemoteActivityRow = serde_json::from_str(
            r#"{
            "summary": {"recentGames":[{"name":"Minecraft","totalMinutes":3,"lastPlayedAt":1,"coverUrl":"/game-covers/minecraft.svg"}],"topGames":[],"recentTracks":[],"topTracks":[]},
            "is_public": true
        }"#,
        )
        .expect("postgrest row");
        assert!(row.is_public);
        assert_eq!(row.summary.unwrap().recent_games.len(), 1);
    }

    #[test]
    fn foreign_user_detection_is_case_insensitive() {
        assert!(!is_foreign_user(None, Some("ABC")));
        assert!(!is_foreign_user(Some(" abc "), Some("ABC")));
        assert!(is_foreign_user(Some("other"), Some("ABC")));
        assert!(is_foreign_user(Some("other"), None));
    }

    #[test]
    fn game_rows_are_ordered_and_capped() {
        let (db, path) = test_db();
        ensure_tables(&db).unwrap();
        for (name, seconds) in [("A", 3600), ("B", 7200), ("C", 1800), ("D", 300)] {
            db.execute(
                "INSERT INTO activity_games (game_key,name,total_seconds,last_played_at) VALUES (?1,?2,?3,?4)",
                rusqlite::params![name, name, seconds, seconds],
            )
            .unwrap();
        }
        let top = game_rows(&db, "total_seconds DESC").unwrap();
        assert_eq!(top.len(), 3);
        assert_eq!(top[0].name, "B");
        assert_eq!(top[1].name, "A");
        let recent = game_rows(&db, "last_played_at DESC").unwrap();
        assert_eq!(recent[0].name, "B");
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn track_rows_dedupe_and_keep_recent_order() {
        let (db, path) = test_db();
        ensure_tables(&db).unwrap();
        for (title, artist, at) in [("A", "X", 100), ("B", "Y", 200), ("A", "X", 300)] {
            db.execute(
                "INSERT INTO activity_tracks (track_key,title,artist,played_at) VALUES (?1,?2,?3,?4)
                 ON CONFLICT(track_key) DO UPDATE SET played_at=excluded.played_at",
                rusqlite::params![track_key(title, artist), title, artist, at],
            )
            .unwrap();
        }
        let count: i64 = db
            .query_row("SELECT COUNT(*) FROM activity_tracks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 2);
        let newest: String = db
            .query_row(
                "SELECT title FROM activity_tracks ORDER BY played_at DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(newest, "A");
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn migrates_old_track_table_without_play_count() {
        let (db, path) = test_db();
        db.execute(
            "CREATE TABLE activity_tracks (track_key TEXT PRIMARY KEY,title TEXT NOT NULL,artist TEXT NOT NULL,art_url TEXT,played_at INTEGER NOT NULL DEFAULT 0)",
            [],
        )
        .unwrap();
        ensure_tables(&db).unwrap();
        let cols = db
            .query_map("PRAGMA table_info(activity_tracks)", [], |r| r.get::<_, String>(1))
            .unwrap();
        assert!(cols.iter().any(|c| c == "play_count"));
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn polling_does_not_inflate_play_count() {
        let (db, path) = test_db();
        ensure_tables(&db).unwrap();
        let sql = "INSERT INTO activity_tracks (track_key,title,artist,played_at,play_count) VALUES (?1,?2,?3,unixepoch(),1)
            ON CONFLICT(track_key) DO UPDATE SET play_count=activity_tracks.play_count+(CASE WHEN activity_tracks.played_at < unixepoch()-60 THEN 1 ELSE 0 END), played_at=unixepoch()";
        for _ in 0..3 {
            db.execute(sql, rusqlite::params!["a|b", "A", "B"]).unwrap();
        }
        let count: i64 = db
            .query_row(
                "SELECT play_count FROM activity_tracks WHERE track_key='a|b'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
        db.execute(
            "UPDATE activity_tracks SET played_at=unixepoch()-120 WHERE track_key='a|b'",
            [],
        )
        .unwrap();
        db.execute(sql, rusqlite::params!["a|b", "A", "B"]).unwrap();
        let count: i64 = db
            .query_row(
                "SELECT play_count FROM activity_tracks WHERE track_key='a|b'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 2);
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn top_tracks_order_by_play_count() {
        let (db, path) = test_db();
        ensure_tables(&db).unwrap();
        for (key, title, count) in [("a", "A", 2), ("b", "B", 9), ("c", "C", 5)] {
            db.execute(
                "INSERT INTO activity_tracks (track_key,title,artist,art_url,played_at,play_count) VALUES (?1,?2,'X',NULL,unixepoch(),?3)",
                rusqlite::params![key, title, count],
            )
            .unwrap();
        }
        let summary = summary_snapshot(&db);
        assert_eq!(summary.top_tracks[0].title, "B");
        assert_eq!(summary.top_tracks[1].title, "C");
        assert_eq!(summary.top_tracks[0].play_count, 9);
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    #[ignore]
    fn live_summary_old_db_check() {
        let src = std::path::Path::new(&std::env::var("APPDATA").unwrap())
            .join("com.ldchat.desktop/ldchat.db");
        let copy = std::env::temp_dir().join("ldchat-live-crash-copy.db");
        let _ = std::fs::copy(&src, &copy);
        let db = Database::open(&copy).unwrap();
        let summary = summary_snapshot(&db);
        println!(
            "LIVE_SUMMARY games={} tracks={}",
            summary.recent_games.len(),
            summary.recent_tracks.len()
        );
        drop(db);
        let _ = std::fs::remove_file(copy);
    }

    #[test]
    fn summary_handles_turkish_names_and_null_play_count() {
        let (db, path) = test_db();
        db.execute(
            "CREATE TABLE activity_games (game_key TEXT PRIMARY KEY,name TEXT NOT NULL,total_seconds INTEGER NOT NULL DEFAULT 0,last_played_at INTEGER NOT NULL DEFAULT 0,cover_url TEXT)",
            [],
        )
        .unwrap();
        db.execute(
            "CREATE TABLE activity_tracks (track_key TEXT PRIMARY KEY,title TEXT NOT NULL,artist TEXT NOT NULL,art_url TEXT,played_at INTEGER NOT NULL DEFAULT 0,play_count INTEGER)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO activity_games (game_key,name,total_seconds,last_played_at,cover_url) VALUES ('g','Çığlık Oyunu',125,unixepoch(),NULL)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO activity_tracks (track_key,title,artist,art_url,played_at,play_count) VALUES ('t','Şımarık','Tarkan',NULL,unixepoch(),NULL)",
            [],
        )
        .unwrap();
        let summary = summary_snapshot(&db);
        assert_eq!(summary.recent_games[0].name, "Çığlık Oyunu");
        assert_eq!(summary.recent_games[0].total_minutes, 2);
        assert_eq!(summary.recent_tracks[0].title, "Şımarık");
        assert_eq!(summary.recent_tracks[0].play_count, 1);
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn track_keys_are_case_insensitive() {
        assert_eq!(track_key(" Song ", " Artist "), "song|artist");
    }

    #[test]
    fn purge_blacklisted_games_cleans_utilities_and_guards_new_writes() {
        let (db, path) = test_db();
        ensure_tables(&db).unwrap();

        for (k, name, app_id) in [
            ("name:wallpaper engine", "Wallpaper Engine", Some("431960")),
            ("name:lossless scaling", "Lossless Scaling", Some("993090")),
            ("name:palworld dedicated server", "Palworld Dedicated Server", None),
            ("name:stardew valley", "Stardew Valley", Some("413150")),
            ("name:minecraft", "Minecraft", None),
        ] {
            db.execute(
                "INSERT INTO activity_games (game_key, name, total_seconds, last_played_at, app_id) VALUES (?1, ?2, 3600, 1000, ?3)",
                rusqlite::params![k, name, app_id],
            )
            .unwrap();
        }

        let deleted = purge_blacklisted_games(&db).unwrap();
        assert_eq!(deleted, 3);

        let snap = summary_snapshot(&db);
        let names: Vec<&str> = snap.recent_games.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names.len(), 2);
        assert!(names.contains(&"Stardew Valley"));
        assert!(names.contains(&"Minecraft"));

        // Guard new writes and remote merges against blacklisted entries.
        assert!(!record_game_to_db(&db, "Wallpaper Engine", 120, None, Some("431960".into()), 1).unwrap());
        assert!(!record_game_to_db(&db, "OBS Studio", 120, None, Some("1905180".into()), 1).unwrap());

        let remote = ActivitySummary {
            recent_games: vec![
                GameStat {
                    name: "Soundpad".into(),
                    total_minutes: 99,
                    last_played_at: 5000,
                    cover_url: None,
                    app_id: Some("629520".into()),
                },
                GameStat {
                    name: "Counter-Strike 2".into(),
                    total_minutes: 45,
                    last_played_at: 5000,
                    cover_url: None,
                    app_id: Some("730".into()),
                },
            ],
            top_games: vec![],
            recent_tracks: vec![],
            top_tracks: vec![],
        };
        let merged = merge_remote_summary_into_db(&db, &remote).unwrap();
        assert_eq!(merged, 1);

        let after = summary_snapshot(&db);
        assert!(after.recent_games.iter().all(|g| g.name != "Soundpad" && g.name != "Wallpaper Engine"));
        assert!(after.recent_games.iter().any(|g| g.name == "Counter-Strike 2"));

        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn discovered_artists_survive_track_limit_20_and_ignore_unknown_or_short_skips() {
        let path = std::env::temp_dir().join(format!("ldchat_disc_artists_{}.db", uuid::Uuid::new_v4()));
        let db = Database::open(&path).unwrap();
        db.run_migrations().unwrap();
        let uid = uuid::Uuid::new_v4();
        db.execute(
            "INSERT INTO local_identity (id, username, display_name, dh_public_key, signing_public_key, device_id)
             VALUES (?1, 'u', 'U', 'pk', 'sk', ?2)",
            rusqlite::params![uid.to_string(), uuid::Uuid::new_v4().to_string()],
        ).unwrap();

        // 25 distinct artists including comma-separated name + ignored placeholders
        for idx in 1..=24 {
            assert!(record_track_to_db(&db, &format!("Track {idx}"), &format!("Artist {idx} - Topic"), None, 20, 1).unwrap());
        }
        assert!(record_track_to_db(&db, "Earfquake", "Tyler, The Creator", None, 20, 1).unwrap());
        assert!(record_track_to_db(&db, "Anon Track", "Unknown", None, 20, 1).unwrap());
        assert!(record_track_to_db(&db, "Anon Track 2", "Bilinmeyen", None, 20, 1).unwrap());
        // Short skip (< min_seconds = 15) must not write track or artist
        assert!(!record_track_to_db(&db, "Skipped", "Skipped Artist", None, 8, 15).unwrap());

        let tracks_remaining: i64 = db
            .query_row("SELECT COUNT(*) FROM activity_tracks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(tracks_remaining, 27);

        let (ug, ua) = db.sync_local_discovery_counts(&uid).unwrap();
        assert_eq!(ug, 0);
        assert_eq!(ua, 25, "all 25 valid artists must survive across 27+ recorded tracks");
        let tyler_exists: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM activity_discovered_artists WHERE artist_key = 'tyler, the creator')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(tyler_exists);

        drop(db);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }

    #[test]
    fn top_tracks_survive_many_one_off_tracks_while_recent_tracks_shows_latest_five() {
        let (db, path) = test_db();
        db.run_migrations().unwrap();
        ensure_tables(&db).unwrap();

        // Verify both performance indexes exist on activity_tracks.
        for idx_name in ["idx_activity_tracks_recent", "idx_activity_tracks_top"] {
            let exists: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = ?1)",
                    rusqlite::params![idx_name],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(exists, "missing index {idx_name}");
        }

        // Seed older, frequently played tracks.
        db.execute(
            "INSERT INTO activity_tracks (track_key, title, artist, art_url, played_at, play_count)
             VALUES (?1, 'Anthem One', 'Artist A', NULL, 1000, 12)",
            rusqlite::params![track_key("Anthem One", "Artist A")],
        )
        .unwrap();
        db.execute(
            "INSERT INTO activity_tracks (track_key, title, artist, art_url, played_at, play_count)
             VALUES (?1, 'Anthem Two', 'Artist B', NULL, 1100, 8)",
            rusqlite::params![track_key("Anthem Two", "Artist B")],
        )
        .unwrap();

        // Listen to 26 brand-new one-off tracks (1x each).
        for idx in 1..=26 {
            assert!(record_track_to_db(
                &db,
                &format!("Playlist Track {idx}"),
                &format!("Reading Artist {idx}"),
                None,
                30,
                1,
            )
            .unwrap());
            // Give strictly increasing timestamps so recent ordering is deterministic.
            db.execute(
                "UPDATE activity_tracks SET played_at = ?1 WHERE track_key = ?2",
                rusqlite::params![
                    2000 + idx as i64,
                    track_key(&format!("Playlist Track {idx}"), &format!("Reading Artist {idx}"))
                ],
            )
            .unwrap();
        }

        let total_rows: i64 = db
            .query_row("SELECT COUNT(*) FROM activity_tracks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total_rows, 28, "older high-play tracks and one-off tracks must both be retained");

        let summary = summary_snapshot(&db);
        assert_eq!(summary.top_tracks.len(), 5);
        assert_eq!(summary.top_tracks[0].title, "Anthem One");
        assert_eq!(summary.top_tracks[0].play_count, 12);
        assert_eq!(summary.top_tracks[1].title, "Anthem Two");
        assert_eq!(summary.top_tracks[1].play_count, 8);

        assert_eq!(summary.recent_tracks.len(), 5);
        let recent_titles: Vec<&str> = summary.recent_tracks.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(
            recent_titles,
            vec![
                "Playlist Track 26",
                "Playlist Track 25",
                "Playlist Track 24",
                "Playlist Track 23",
                "Playlist Track 22",
            ]
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }

    #[test]
    fn merge_remote_top_tracks_survives_subsequent_one_off_listening() {
        let (db, path) = test_db();
        ensure_tables(&db).unwrap();

        let remote = ActivitySummary {
            recent_games: vec![],
            top_games: vec![],
            recent_tracks: vec![TrackStat {
                title: "Recent Remote".into(),
                artist: "Remote Artist".into(),
                art_url: None,
                played_at: 1500,
                play_count: 1,
            }],
            top_tracks: vec![
                TrackStat {
                    title: "Legacy Favorite".into(),
                    artist: "Kid Cudi".into(),
                    art_url: None,
                    played_at: 500,
                    play_count: 15,
                },
                TrackStat {
                    title: "Second Favorite".into(),
                    artist: "Kanye West".into(),
                    art_url: None,
                    played_at: 600,
                    play_count: 9,
                },
            ],
        };

        let merged = merge_remote_summary_into_db(&db, &remote).unwrap();
        assert!(merged >= 3);

        // Listen to 25 new one-off tracks after login merge.
        for idx in 1..=25 {
            assert!(record_track_to_db(
                &db,
                &format!("New Track {idx}"),
                &format!("Ambient {idx}"),
                None,
                30,
                1,
            )
            .unwrap());
        }

        // Re-running remote merge on a subsequent startup must also preserve old top tracks.
        let _ = merge_remote_summary_into_db(&db, &remote).unwrap();

        let summary = summary_snapshot(&db);
        assert_eq!(summary.top_tracks[0].title, "Legacy Favorite");
        assert_eq!(summary.top_tracks[0].play_count, 15);
        assert_eq!(summary.top_tracks[1].title, "Second Favorite");
        assert_eq!(summary.top_tracks[1].play_count, 9);

        drop(db);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }

    #[test]
    fn m5_record_game_heals_empty_and_library600_with_header_and_summary_uses_name_fallback() {
        let (db, path) = test_db();
        ensure_tables(&db).unwrap();

        // Empty cover -> healed by header.jpg
        let header = "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/924970/header.jpg";
        assert!(record_game_to_db(&db, "Back 4 Blood", 120, Some(String::new()), None, 60).unwrap());
        assert!(record_game_to_db(&db, "Back 4 Blood", 60, Some(header.into()), None, 60).unwrap());
        let cover_after_empty: Option<String> = db
            .query_row(
                "SELECT cover_url FROM activity_games WHERE game_key = ?1",
                rusqlite::params![game_key("Back 4 Blood", None)],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cover_after_empty.as_deref(), Some(header));

        // Stale library_600x900 cover -> healed by header.jpg
        let stale = "https://cdn.cloudflare.steamstatic.com/steam/apps/1172470/library_600x900.jpg";
        let apex_header = "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/1172470/header.jpg";
        db.execute(
            "INSERT INTO activity_games (game_key, name, total_seconds, last_played_at, cover_url, app_id)
             VALUES (?1, 'Apex Legends', 300, unixepoch(), ?2, '1172470')",
            rusqlite::params![game_key("Apex Legends", None), stale],
        )
        .unwrap();
        assert!(record_game_to_db(&db, "Apex Legends", 60, Some(apex_header.into()), None, 60).unwrap());
        let cover_after_stale: Option<String> = db
            .query_row(
                "SELECT cover_url FROM activity_games WHERE game_key = ?1",
                rusqlite::params![game_key("Apex Legends", None)],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cover_after_stale.as_deref(), Some(apex_header));

        // Non-Steam / Epic title with no Steam AppID resolves via name_resolver fallback in summary
        let rt = tokio::runtime::Runtime::new().unwrap();
        let name_hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = name_hits.clone();
        let indie_header = "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/12345/header.jpg";
        let mut summary = ActivitySummary {
            recent_games: vec![GameStat {
                name: "Unknown Indie".into(),
                total_minutes: 10,
                last_played_at: 1000,
                cover_url: None,
                app_id: None,
            }],
            top_games: vec![GameStat {
                name: "Unknown Indie".into(),
                total_minutes: 10,
                last_played_at: 1000,
                cover_url: None,
                app_id: None,
            }],
            recent_tracks: vec![],
            top_tracks: vec![],
        };
        rt.block_on(resolve_summary_covers_with_fallback(
            &mut summary,
            |_app_id| async { None },
            move |_name| {
                let c = hits_clone.clone();
                async move {
                    c.fetch_add(1, AtomicOrdering::SeqCst);
                    Some(indie_header.to_string())
                }
            },
        ));
        assert_eq!(name_hits.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(summary.recent_games[0].cover_url.as_deref(), Some(indie_header));
        assert_eq!(summary.top_games[0].cover_url.as_deref(), Some(indie_header));

        drop(db);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }

    #[test]
    fn hiding_and_reenabling_activity_preserves_local_history() {
        let (db, path) = test_db();
        ensure_tables(&db).unwrap();

        assert!(record_game_to_db(&db, "Hades", 3600, None, Some("1145360".into()), 60).unwrap());
        assert!(record_track_to_db(&db, "Good Riddance", "Darren Korb", None, 120, 1).unwrap());

        let before = summary_snapshot(&db);
        assert_eq!(before.recent_games.len(), 1);
        assert_eq!(before.recent_tracks.len(), 1);

        // Toggling visibility off (`is_public = false`) only flips remote privacy flag;
        // it must NEVER delete rows from local SQLite tables.
        let hidden_patch = super::super::activity::summary_privacy_patch_payload();
        assert_eq!(hidden_patch.get("is_public"), Some(&serde_json::Value::Bool(false)));

        // Re-enabling visibility (`is_public = true`) reads back the exact preserved local history.
        let after = summary_snapshot(&db);
        assert_eq!(after.recent_games.len(), 1);
        assert_eq!(after.recent_games[0].name, "Hades");
        assert_eq!(after.recent_tracks.len(), 1);
        assert_eq!(after.recent_tracks[0].title, "Good Riddance");

        drop(db);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }

    #[test]
    fn clear_local_activity_tables_wipes_only_activity_and_preserves_other_tables() {
        let (db, path) = test_db();
        db.run_migrations().unwrap();
        ensure_tables(&db).unwrap();

        assert!(record_game_to_db(&db, "Celeste", 7200, None, Some("504230".into()), 60).unwrap());
        assert!(record_track_to_db(&db, "First Steps", "Lena Raine", None, 180, 1).unwrap());

        let space_id = uuid::Uuid::new_v4();
        let owner_id = uuid::Uuid::new_v4();
        let channel_id = uuid::Uuid::new_v4();
        db.insert_space(&space_id, "KeepMe", None, &owner_id).unwrap();
        db.execute(
            "INSERT INTO channels (id, space_id, name, channel_type, position, created_at)
             VALUES (?1, ?2, 'genel', 'text', 0, unixepoch())",
            rusqlite::params![channel_id.to_string(), space_id.to_string()],
        )
        .unwrap();

        clear_local_activity_tables(&db).unwrap();

        let summary = summary_snapshot(&db);
        assert!(summary.is_empty());
        let disc_games: i64 = db
            .query_row("SELECT COUNT(*) FROM activity_discovered_games", [], |r| r.get(0))
            .unwrap();
        let disc_artists: i64 = db
            .query_row("SELECT COUNT(*) FROM activity_discovered_artists", [], |r| r.get(0))
            .unwrap();
        assert_eq!(disc_games, 0);
        assert_eq!(disc_artists, 0);

        // Unrelated tables (spaces, channels) must remain completely untouched.
        let space_count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM spaces WHERE id = ?1",
                rusqlite::params![space_id.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        let ch_count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM channels WHERE id = ?1",
                rusqlite::params![channel_id.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(space_count, 1);
        assert_eq!(ch_count, 1);

        drop(db);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }
}
