//! "Şu An Dinliyor / Oynuyor" rich presence — Rust-owned local detection &
//! session persistence engine.
//!
//! All game/music detection, wall-clock session tracking, SQLite checkpoints,
//! Supabase `activity_summaries` sync, and realtime `presence_activity`
//! broadcasts execute inside this Rust core so minimizing to tray or WebView2
//! suspension never drops playtime or live status.

use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};
use tauri::{Emitter, Manager, State};

use crate::config;
use crate::error::VeilError;
use crate::state::AppState;
use super::activity_history;

const TICK_INTERVAL_SECS: u64 = 4;
const REBROADCAST_INTERVAL_SECS: u64 = 15;
const CLEAR_REBROADCAST_TICKS: u8 = 2;
const LOGIN_MERGE_RETRY_SECS: u64 = 15;
const GAME_CHECKPOINT_SECS: f64 = 60.0;
const MUSIC_CHECKPOINT_SECS: f64 = 60.0;
const TRACK_MIN_SECS: f64 = 15.0;
const MAX_STEP_DELTA_SECS: f64 = 120.0;
const BADGE_REMOTE_SYNC_INTERVAL_SECS: u64 = 15 * 60;
const BADGE_REMOTE_SYNC_MIN_DELTA_SECS: i64 = 300;
const BADGE_TIER_THRESHOLDS_SECS: &[i64] = &[
    5 * 3600,
    10 * 3600,
    20 * 3600,
    50 * 3600,
    75 * 3600,
    100 * 3600,
];

static LAST_ACTIVITY_SYNC: StdMutex<Option<(String, bool, Instant)>> = StdMutex::new(None);
static LAST_BADGE_SYNC: StdMutex<Option<(i64, i64, Instant)>> = StdMutex::new(None);
static ART_PREFETCH_IN_FLIGHT: Lazy<StdMutex<HashSet<String>>> =
    Lazy::new(|| StdMutex::new(HashSet::new()));
static ENGINE_OP_LOCK: Lazy<tokio::sync::Mutex<()>> = Lazy::new(|| tokio::sync::Mutex::new(()));
static ENGINE_STATE: Lazy<StdMutex<EngineRuntimeState>> =
    Lazy::new(|| StdMutex::new(EngineRuntimeState::default()));

const ART_CACHE_MAX_ENTRIES: usize = 256;
const ART_POSITIVE_TTL: Duration = Duration::from_secs(86_400);
const ART_NEGATIVE_TTL: Duration = Duration::from_secs(300);

fn insert_bounded_cache_at<K: Eq + std::hash::Hash + Clone, V>(
    map: &mut std::collections::HashMap<K, (V, Instant)>,
    key: K,
    value: V,
    ttl: Duration,
    now: Instant,
) {
    if map.len() >= ART_CACHE_MAX_ENTRIES && !map.contains_key(&key) {
        map.retain(|_, (_, at)| now.saturating_duration_since(*at) < ttl);
        if map.len() >= ART_CACHE_MAX_ENTRIES {
            let mut entries: Vec<(K, Instant)> = map.iter().map(|(k, (_, at))| (k.clone(), *at)).collect();
            entries.sort_by_key(|(_, at)| *at);
            let remove_count = (entries.len() / 2).max(1);
            for (k, _) in entries.into_iter().take(remove_count) {
                map.remove(&k);
            }
        }
    }
    map.insert(key, (value, now));
}

/// Stale-While-Revalidate cache reader:
/// - Fresh positive (`Some(url)` within `positive_ttl`) -> `(Some(url), false)`
/// - Stale positive (`Some(url)` past `positive_ttl`)   -> `(Some(url), true)` (keep showing while refreshing!)
/// - Fresh negative (`None` within `negative_ttl`)      -> `(None, false)`
/// - Missing or expired negative                        -> `(None, true)`
fn read_art_cache_swr<K: Eq + std::hash::Hash>(
    map: &std::collections::HashMap<K, (Option<String>, Instant)>,
    key: &K,
    positive_ttl: Duration,
    negative_ttl: Duration,
    now: Instant,
) -> (Option<String>, bool) {
    match map.get(key) {
        Some((Some(url), at)) => {
            let needs_refresh = now.saturating_duration_since(*at) >= positive_ttl;
            (Some(url.clone()), needs_refresh)
        }
        Some((None, at)) => {
            let needs_refresh = now.saturating_duration_since(*at) >= negative_ttl;
            (None, needs_refresh)
        }
        None => (None, true),
    }
}

/// Stale-While-Revalidate cache writer:
/// - New `Some(url)` replaces the entry with a fresh timestamp.
/// - Transient refresh failure (`None`) NEVER erases or overwrites an existing
///   positive `Some(url)` with a negative cache entry; it preserves the valid
///   cover and bumps the timestamp so retries back off cleanly.
fn write_art_cache_swr<K: Eq + std::hash::Hash + Clone>(
    map: &mut std::collections::HashMap<K, (Option<String>, Instant)>,
    key: K,
    fetched: Option<String>,
    positive_ttl: Duration,
    now: Instant,
) -> Option<String> {
    if let Some(url) = fetched {
        insert_bounded_cache_at(map, key, Some(url.clone()), positive_ttl, now);
        return Some(url);
    }
    if let Some((Some(existing), at)) = map.get_mut(&key) {
        *at = now;
        return Some(existing.clone());
    }
    insert_bounded_cache_at(map, key, None, positive_ttl, now);
    None
}

pub(crate) fn clear_activity_caches() {
    if let Ok(mut guard) = LAST_ACTIVITY_SYNC.lock() {
        *guard = None;
    }
    if let Ok(mut guard) = LAST_BADGE_SYNC.lock() {
        *guard = None;
    }
    if let Ok(mut guard) = ART_PREFETCH_IN_FLIGHT.lock() {
        guard.clear();
    }
    #[cfg(target_os = "windows")]
    windows_sources::clear_first_seen();
}

pub(crate) fn badge_tier_for_seconds(secs: i64) -> u8 {
    let mut tier = 0u8;
    for &threshold in BADGE_TIER_THRESHOLDS_SECS {
        if secs >= threshold {
            tier += 1;
        }
    }
    tier
}

/// Gate for sparse Supabase `public.users` writes so active play/listening never
/// triggers realtime `members:changed` storms. Syncs only when:
/// 1) a new badge tier (`5/10/20/50/75/100` h) is unlocked, OR
/// 2) a game/music session ends with new accumulated seconds, OR
/// 3) at least 15 minutes passed since the last sync AND >= 300 s accrued.
pub(crate) fn should_sync_badge_totals(
    prev_game: i64,
    prev_music: i64,
    next_game: i64,
    next_music: i64,
    session_ended: bool,
    last_synced_game: i64,
    last_synced_music: i64,
    elapsed_since_last_sync: Option<Duration>,
) -> bool {
    if next_game <= last_synced_game && next_music <= last_synced_music {
        return false;
    }
    if badge_tier_for_seconds(next_game) > badge_tier_for_seconds(last_synced_game)
        || badge_tier_for_seconds(next_music) > badge_tier_for_seconds(last_synced_music)
        || badge_tier_for_seconds(next_game) > badge_tier_for_seconds(prev_game)
        || badge_tier_for_seconds(next_music) > badge_tier_for_seconds(prev_music)
    {
        return true;
    }
    if session_ended {
        return true;
    }
    let delta = (next_game - last_synced_game).max(0) + (next_music - last_synced_music).max(0);
    if delta < BADGE_REMOTE_SYNC_MIN_DELTA_SECS {
        return false;
    }
    elapsed_since_last_sync
        .map(|d| d >= Duration::from_secs(BADGE_REMOTE_SYNC_INTERVAL_SECS))
        .unwrap_or(true)
}

pub(crate) fn record_badge_remote_baseline(remote_game: i64, remote_music: i64) {
    if let Ok(mut guard) = LAST_BADGE_SYNC.lock() {
        *guard = Some((remote_game.max(0), remote_music.max(0), Instant::now()));
    }
}

pub(crate) async fn sync_user_activity_badges_remote(
    state: &AppState,
    user_id: &uuid::Uuid,
    game_seconds: i64,
    music_seconds: i64,
    unique_games_count: i64,
    unique_artists_count: i64,
) -> bool {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return false;
    }
    super::auth::ensure_supabase_session(state).await;
    let rpc_params = serde_json::json!({
        "p_game_seconds": game_seconds.max(0),
        "p_music_seconds": music_seconds.max(0),
        "p_unique_games": unique_games_count.max(0),
        "p_unique_artists": unique_artists_count.max(0),
    });
    let mut rpc_res = {
        let api = state.network.read().await.api_snapshot();
        api.rpc_void("sync_own_activity_badges", &rpc_params).await
    };
    if matches!(rpc_res, Err(VeilError::Unauthenticated | VeilError::PermissionDenied))
        && super::auth::force_refresh_supabase_session(state).await
    {
        let api = state.network.read().await.api_snapshot();
        rpc_res = api.rpc_void("sync_own_activity_badges", &rpc_params).await;
    }
    if rpc_res.is_ok() {
        record_badge_remote_baseline(game_seconds, music_seconds);
        return true;
    }
    // Only fall back to legacy direct PATCH if the RPC is not yet deployed (404).
    if !matches!(rpc_res, Err(VeilError::ServerError { code: 404 })) {
        if let Err(err) = rpc_res {
            tracing::debug!("activity badge totals RPC sync skipped/failed: {err}");
        }
        return false;
    }

    let filter = format!("id=eq.{}", user_id);
    let payload = serde_json::json!({
        "total_game_seconds": game_seconds.max(0),
        "total_music_seconds": music_seconds.max(0),
        "unique_games_count": unique_games_count.max(0),
        "unique_artists_count": unique_artists_count.max(0),
    });
    let mut res = {
        let api = state.network.read().await.api_snapshot();
        api.update("users", &filter, &payload).await
    };
    if matches!(res, Err(VeilError::Unauthenticated | VeilError::PermissionDenied))
        && super::auth::force_refresh_supabase_session(state).await
    {
        let api = state.network.read().await.api_snapshot();
        res = api.update("users", &filter, &payload).await;
    }
    match res {
        Ok(_) => {
            record_badge_remote_baseline(game_seconds, music_seconds);
            true
        }
        Err(_) => {
            let fallback_payload = serde_json::json!({
                "total_game_seconds": game_seconds.max(0),
                "total_music_seconds": music_seconds.max(0),
            });
            let mut fb_res = {
                let api = state.network.read().await.api_snapshot();
                api.update("users", &filter, &fallback_payload).await
            };
            if matches!(fb_res, Err(VeilError::Unauthenticated | VeilError::PermissionDenied))
                && super::auth::force_refresh_supabase_session(state).await
            {
                let api = state.network.read().await.api_snapshot();
                fb_res = api.update("users", &filter, &fallback_payload).await;
            }
            match fb_res {
                Ok(_) => {
                    record_badge_remote_baseline(game_seconds, music_seconds);
                    true
                }
                Err(err) => {
                    tracing::debug!("activity badge totals remote sync skipped/failed: {err}");
                    false
                }
            }
        }
    }
}

#[derive(Default)]
struct EngineRuntimeState {
    tracker: SessionTracker,
    current_live: LocalActivities,
    last_live_sig: Option<String>,
    last_remote_live: LocalActivities,
    last_remote_sig: Option<String>,
    last_broadcast_at: Option<Instant>,
    clear_broadcasts_remaining: u8,
    merged_user_id: Option<String>,
    last_merge_attempt_at: Option<Instant>,
    initialized: bool,
}

pub(crate) fn should_attempt_login_merge(
    merged_user_id: Option<&str>,
    current_uid: &str,
    last_attempt_at: Option<Instant>,
    now: Instant,
) -> bool {
    if merged_user_id == Some(current_uid) {
        return false;
    }
    if merged_user_id.is_some() {
        return true;
    }
    last_attempt_at
        .map(|at| now.saturating_duration_since(at) >= Duration::from_secs(LOGIN_MERGE_RETRY_SECS))
        .unwrap_or(true)
}

pub(crate) fn decide_broadcast_action(
    last_remote_sig: Option<&str>,
    next_remote_sig: Option<&str>,
    is_remote_empty: bool,
    any_slot_cleared: bool,
    last_broadcast_at: Option<Instant>,
    clear_broadcasts_remaining: &mut u8,
    force_broadcast: bool,
    now: Instant,
) -> (bool, bool) {
    let changed = last_remote_sig != next_remote_sig;

    if any_slot_cleared {
        *clear_broadcasts_remaining = CLEAR_REBROADCAST_TICKS;
    } else if !is_remote_empty && changed {
        *clear_broadcasts_remaining = 0;
    }

    let rebroadcast_due = last_broadcast_at
        .map(|at| now.saturating_duration_since(at) >= Duration::from_secs(REBROADCAST_INTERVAL_SECS))
        .unwrap_or(true);

    let should_broadcast = if changed || force_broadcast {
        true
    } else if *clear_broadcasts_remaining > 0 {
        *clear_broadcasts_remaining -= 1;
        true
    } else if !is_remote_empty {
        rebroadcast_due
    } else {
        false
    };

    (changed, should_broadcast)
}

fn summary_hash(summary: &activity_history::ActivitySummary) -> String {
    serde_json::to_string(summary).unwrap_or_default()
}

fn should_sync_summary(
    last: Option<&(String, bool, Instant)>,
    next_hash: &str,
    is_public: bool,
    _now: Instant,
) -> bool {
    match last {
        None => true,
        Some((hash, was_public, _at)) => *was_public != is_public || hash != next_hash,
    }
}

fn should_skip_empty_summary_persist(
    summary_is_empty: bool,
    is_public: bool,
    merged_user_id: Option<&str>,
    user_id: &str,
) -> bool {
    is_public && summary_is_empty && merged_user_id != Some(user_id)
}

fn summary_sync_payload(
    user_id: &str,
    summary: &activity_history::ActivitySummary,
    is_public: bool,
) -> serde_json::Value {
    serde_json::json!({
        "user_id": user_id,
        "summary": if is_public { serde_json::to_value(summary).unwrap_or_default() } else { serde_json::json!({}) },
        "is_public": is_public,
        "updated_at": chrono::Utc::now().to_rfc3339(),
    })
}

/// Privacy-off patch: preserves the remote `summary` JSON while setting `is_public = false`.
pub(crate) fn summary_privacy_patch_payload() -> serde_json::Value {
    serde_json::json!({
        "is_public": false,
        "updated_at": chrono::Utc::now().to_rfc3339(),
    })
}

pub(crate) async fn persist_activity_summary(
    state: &AppState,
    user_id: &str,
    summary: &activity_history::ActivitySummary,
    is_public: bool,
) {
    if !config::configured("VEILANON_SUPABASE_URL") {
        return;
    }
    let merged_uid = ENGINE_STATE
        .lock()
        .ok()
        .and_then(|st| st.merged_user_id.clone());
    if should_skip_empty_summary_persist(summary.is_empty(), is_public, merged_uid.as_deref(), user_id)
    {
        return;
    }
    let next_hash = format!("{user_id}|{}", summary_hash(summary));
    let should_write = {
        let last = LAST_ACTIVITY_SYNC.lock().ok().and_then(|guard| guard.clone());
        should_sync_summary(last.as_ref(), &next_hash, is_public, Instant::now())
    };
    if !should_write {
        return;
    }
    super::auth::ensure_supabase_session(state).await;
    let res = if is_public {
        let payload = summary_sync_payload(user_id, summary, true);
        let mut r = {
            let api = state.network.read().await.api_snapshot();
            api.upsert("activity_summaries", &payload, "user_id").await
        };
        if matches!(r, Err(VeilError::Unauthenticated | VeilError::PermissionDenied))
            && super::auth::force_refresh_supabase_session(state).await
        {
            let api = state.network.read().await.api_snapshot();
            r = api.upsert("activity_summaries", &payload, "user_id").await;
        }
        r
    } else {
        let patch = summary_privacy_patch_payload();
        let filter = format!("user_id=eq.{}", user_id);
        let mut r = {
            let api = state.network.read().await.api_snapshot();
            api.update("activity_summaries", &filter, &patch).await
        };
        if matches!(r, Err(VeilError::Unauthenticated | VeilError::PermissionDenied))
            && super::auth::force_refresh_supabase_session(state).await
        {
            let api = state.network.read().await.api_snapshot();
            r = api.update("activity_summaries", &filter, &patch).await;
        }
        r
    };
    match res {
        Ok(()) => {
            if let Ok(mut guard) = LAST_ACTIVITY_SYNC.lock() {
                *guard = Some((next_hash, is_public, Instant::now()));
            }
        }
        Err(err) => tracing::warn!("activity summary sync failed: {err}"),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalActivity {
    /// "playing" (game) or "listening" (music).
    pub kind: String,
    pub name: String,
    pub detail: Option<String>,
    pub image_url: Option<String>,
    /// Steam AppID when known; used to resolve a verified cover asynchronously.
    /// String form so the IPC contract matches `activity.ts` `appId?: string | null`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    /// Unix seconds — when the song/game started (best effort).
    pub started_at: Option<i64>,
}

/// Paired local live activities so playing a game and listening to music at the
/// same time are tracked and published independently without overwriting each other.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalActivities {
    pub game: Option<LocalActivity>,
    pub music: Option<LocalActivity>,
}

impl LocalActivities {
    pub fn primary(&self) -> Option<LocalActivity> {
        self.game.clone().or_else(|| self.music.clone())
    }

    pub fn is_empty(&self) -> bool {
        self.game.is_none() && self.music.is_none()
    }

    pub fn from_single(activity: Option<LocalActivity>) -> Self {
        match activity {
            Some(act) if act.kind == "listening" => Self {
                game: None,
                music: Some(act),
            },
            Some(act) => Self {
                game: Some(act),
                music: None,
            },
            None => Self::default(),
        }
    }
}

/// Executable → (display name, optional Steam AppID). First match wins, so order is priority.
const GAMES: &[(&str, &str, Option<u32>)] = &[
    ("valorant-win64-shipping.exe", "VALORANT", None),
    ("valorant.exe", "VALORANT", None),
    ("league of legends.exe", "League of Legends", None),
    ("leagueclientux.exe", "League of Legends", None),
    ("lor.exe", "Legends of Runeterra", None),
    ("fortniteclient-win64-shipping.exe", "Fortnite", None),
    ("robloxplayerbeta.exe", "Roblox", None),
    ("overwatch.exe", "Overwatch 2", Some(2357570)),
    ("wow.exe", "World of Warcraft", None),
    ("wowclassic.exe", "World of Warcraft", None),
    ("cs2.exe", "Counter-Strike 2", Some(730)),
    ("cyberpunk2077.exe", "Cyberpunk 2077", Some(1091500)),
    ("gta5.exe", "GTA V", Some(271590)),
    ("gtaiv.exe", "GTA IV", Some(12210)),
    ("stardew valley.exe", "Stardew Valley", Some(413150)),
    ("stardewmoddingapi.exe", "Stardew Valley", Some(413150)),
    ("phasmophobia.exe", "Phasmophobia", Some(739630)),
    ("fc26.exe", "EA SPORTS FC 26", Some(3405690)),
    ("rocketleague.exe", "Rocket League", Some(252950)),
    ("minecraft.windows.exe", "Minecraft", None),
    ("back4blood.exe", "Back 4 Blood", Some(924970)),
    ("back4blood-win64-shipping.exe", "Back 4 Blood", Some(924970)),
    ("eldenring.exe", "Elden Ring", Some(1245620)),
    ("bg3.exe", "Baldur's Gate 3", Some(1086940)),
    ("bg3_dx11.exe", "Baldur's Gate 3", Some(1086940)),
    ("terraria.exe", "Terraria", Some(105600)),
    ("rustclient.exe", "Rust", Some(252490)),
    ("r5apex.exe", "Apex Legends", Some(1172470)),
    ("dota2.exe", "Dota 2", Some(570)),
    ("lethal company.exe", "Lethal Company", Some(1966720)),
    ("hades.exe", "Hades", Some(1145360)),
    ("hollow_knight.exe", "Hollow Knight", Some(367520)),
];

/// Executable-derived names that differ from their canonical game title.
const GAME_NAME_ALIASES: &[(&str, u32)] = &[("back4blood", 924970)];

/// Helper/launcher/utility processes that must never count as gameplay.
/// Note: real-game mod runners (`stardewmoddingapi.exe`, `tmodloader.exe`,
/// `javaw.exe`, `java.exe`, `minecraft.windows.exe`) are intentionally NOT listed.
const NOT_GAMES: &[&str] = &[
    "riotclientservices.exe",
    "riotclientux.exe",
    "riotclientcrashhandler.exe",
    "vgc.exe",
    "vgtray.exe",
    "epicgameslauncher.exe",
    "epicwebhelper.exe",
    "epiconlineservicesuserhelper.exe",
    "epiconlineserviceshost.exe",
    "epiconlineservicesuihelper.exe",
    "eosoverlayrenderer-win64-shipping.exe",
    "eosoverlayrenderer-win32-shipping.exe",
    "easyanticheat.exe",
    "easyanticheat_eos.exe",
    "easyanticheat_eos_setup.exe",
    "beservice.exe",
    "bedaisy.exe",
    "start_protected_game.exe",
    "crashreportclient.exe",
    "unrealcrashreporter.exe",
    "unrealcefsubprocess.exe",
    "ue4prereqsetup_x64.exe",
    "ueprereqsetup_x64.exe",
    "vc_redist.x64.exe",
    "vc_redist.x86.exe",
    "dxsetup.exe",
    "tlauncher.exe",
    "prismlauncher.exe",
    "multimc.exe",
    "curseforge.exe",
    "modrinth app.exe",
    "minecraftlauncher.exe",
    "lunar client.exe",
    "badlion client.exe",
    "feather.exe",
    "atlauncher.exe",
    "sklauncher.exe",
    "legacy launcher.exe",
    "steam.exe",
    "steamwebhelper.exe",
    // Desktop / Wallpaper / VR Overlay
    "wallpaper32.exe",
    "wallpaper64.exe",
    "ui32.exe",
    "webwallpaper32.exe",
    "applicationwallpaperinject32.exe",
    "applicationwallpaperinject64.exe",
    "displayfusion.exe",
    "displayfusionhookapp32.exe",
    "displayfusionhookapp64.exe",
    "displayfusionservice.exe",
    "virtualdesktop.streamer.exe",
    "virtualdesktop.server.exe",
    "virtualdesktop.service.exe",
    "virtual desktop.exe",
    "desktopplus.exe",
    "desktopplusui.exe",
    "xsoverlay.exe",
    "ovrtoolkit.exe",
    "advancedsettings.exe",
    "turnsignal.exe",
    "fpsvr.exe",
    "vrserver.exe",
    "vrmonitor.exe",
    "vrcompositor.exe",
    "vrdashboard.exe",
    "rainmeter.exe",
    "lively.exe",
    "lively.ui.winui.exe",
    "translucenttb.exe",
    // Scaling / Screen / Crosshair / FPS Overlay
    "losslessscaling.exe",
    "borderlessgaming.exe",
    "crosshairx.exe",
    "crosshairv2.exe",
    "hudsight.exe",
    "fpsmonitor.exe",
    "fpsmonitor64.exe",
    "capframex.exe",
    "msiafterburner.exe",
    "rtss.exe",
    "rtsshooksloader64.exe",
    // Audio / Streaming / Capture / VTuber / Avatar
    "soundpad.exe",
    "obs64.exe",
    "obs32.exe",
    "sharex.exe",
    "action.exe",
    "action_x64.exe",
    "action_svc.exe",
    "vtube studio.exe",
    "animaze.exe",
    "facerig.exe",
    "warudo.exe",
    "streamavatars.exe",
    "veadotube-mini.exe",
    "veadotube.exe",
    "voicemoddesktop.exe",
    "voicemod.exe",
    "medal.exe",
    "medalencoder.exe",
    "overwolf.exe",
    "overwolfbrowser.exe",
    "overwolfhelper.exe",
    // Benchmark / System / Controller / Mod Managers
    "3dmark.exe",
    "pcmark10.exe",
    "vrmark.exe",
    "driverbooster.exe",
    "controllercompanion.exe",
    "ds4windows.exe",
    "joytokey.exe",
    "rewasd.exe",
    "rewasdengine.exe",
    "processlasso.exe",
    "governor.exe",
    "vortex.exe",
    "modorganizer.exe",
    "wemod.exe",
    "cheatengine-x86_64.exe",
    "cheatengine-x86_64-sse4-avx2.exe",
    "cheatengine-i386.exe",
    "playnite.desktopapp.exe",
    "playnite.fullscreenapp.exe",
    "heroic.exe",
    // 3D / Design / Engine / Dev Tools
    "blender.exe",
    "aseprite.exe",
    "krita.exe",
    "godot.exe",
    "gamemaker.exe",
    "sfm.exe",
    "rpgmv.exe",
    "rpgmz.exe",
    "rpgvxace.exe",
    "rpgvx.exe",
    "rpgxp.exe",
];

/// Steam AppIDs for non-game utilities, overlays, tools, VTubers, benchmarks,
/// and engines that must never be detected or persisted as played games.
const BLACKLISTED_STEAM_APP_IDS: &[u32] = &[
    431960,  // Wallpaper Engine
    227260,  // DisplayFusion
    382110,  // Virtual Desktop
    1494460, // Desktop+
    1173510, // XSOverlay
    1068820, // OVR Toolkit
    1009850, // OVR Advanced Settings
    689580,  // TurnSignal
    908520,  // fpsVR
    250820,  // SteamVR
    993090,  // Lossless Scaling
    388080,  // Borderless Gaming
    1366800, // Crosshair X
    2250040, // Crosshair V2
    1477830, // HudSight
    966610,  // FPS Monitor
    629520,  // Soundpad
    1905180, // OBS Studio
    400040,  // ShareX
    228180,  // Action!
    1325860, // VTube Studio
    1364390, // Animaze
    274920,  // FaceRig
    2079120, // Warudo
    665300,  // Stream Avatars
    223850,  // 3DMark
    524390,  // PCMark 10
    464170,  // VRMark
    920490,  // Driver Booster
    367670,  // Controller Companion
    228980,  // Steamworks Common Redistributables
    365670,  // Blender
    431730,  // Aseprite
    280680,  // Krita
    404790,  // Godot Engine
    1670460, // GameMaker
    1840,    // Source Filmmaker
];

const BLACKLISTED_APP_NAMES: &[&str] = &[
    "wallpaper engine",
    "displayfusion",
    "virtual desktop",
    "virtual desktop classic",
    "desktop",
    "xsoverlay",
    "ovr toolkit",
    "ovr advanced settings",
    "turnsignal",
    "fpsvr",
    "steamvr",
    "rainmeter",
    "lively wallpaper",
    "translucenttb",
    "lossless scaling",
    "borderless gaming",
    "crosshair x",
    "crosshair v2",
    "hudsight",
    "fps monitor",
    "capframex",
    "msi afterburner",
    "rtss",
    "rivatuner statistics server",
    "soundpad",
    "obs studio",
    "sharex",
    "action",
    "vtube studio",
    "animaze",
    "animaze by facerig",
    "facerig",
    "warudo",
    "stream avatars",
    "veadotube",
    "veadotube mini",
    "voicemod",
    "medal",
    "overwolf",
    "3dmark",
    "pcmark 10",
    "vrmark",
    "driver booster",
    "driver booster for steam",
    "controller companion",
    "steamworks common redistributables",
    "ds4windows",
    "joytokey",
    "rewasd",
    "process lasso",
    "vortex",
    "mod organizer",
    "mod organizer 2",
    "wemod",
    "cheat engine",
    "playnite",
    "heroic",
    "heroic games launcher",
    "blender",
    "aseprite",
    "krita",
    "godot",
    "godot engine",
    "gamemaker",
    "gamemaker studio 2",
    "source filmmaker",
];

const BLACKLISTED_NAME_SUBSTRINGS: &[&str] = &[
    "dedicated server",
    "redistributable",
    "soundtrack",
    "proton ",
    "steam linux runtime",
    "rpg maker",
    "wallpaper engine",
    "lossless scaling",
    "soundpad",
    "obs studio",
    "vtube studio",
    "displayfusion",
    "borderless gaming",
    "crosshair x",
    "crosshair v2",
    "ovr toolkit",
    "ovr advanced settings",
    "fps monitor",
    "source filmmaker",
    "mod organizer",
    "cheat engine",
    "driver booster",
    "3dmark",
    "pcmark 10",
    "vrmark",
];

pub(crate) fn is_blacklisted_steam_appid(app_id: u32) -> bool {
    BLACKLISTED_STEAM_APP_IDS.contains(&app_id)
}

pub(crate) fn is_blacklisted_process_exe(exe_name: &str) -> bool {
    let exe = exe_name.trim().to_ascii_lowercase();
    if exe.is_empty() {
        return false;
    }
    // Always protect real-game mod runners & Minecraft runtimes/clients.
    if matches!(
        exe.as_str(),
        "stardewmoddingapi.exe"
            | "tmodloader.exe"
            | "minecraft.windows.exe"
            | "minecraft.exe"
            | "javaw.exe"
            | "java.exe"
    ) || exe.starts_with("craftrise")
        || exe.starts_with("sonoyuncu")
        || exe.starts_with("salwyrr")
        || exe.starts_with("zulu")
    {
        return false;
    }
    if NOT_GAMES.contains(&exe.as_str()) {
        return true;
    }
    exe.starts_with("godot")
        || exe.starts_with("cheatengine")
        || exe.starts_with("veadotube")
        || exe.starts_with("rpgmaker")
        || exe.starts_with("3dmark")
        || exe.starts_with("pcmark")
        || exe.starts_with("vrmark")
        || exe.starts_with("displayfusion")
        || exe.starts_with("eosoverlayrenderer")
        || exe.starts_with("easyanticheat")
        || exe.starts_with("epiconlineservices")
        || exe.starts_with("crashreportclient")
        || exe.starts_with("unrealeditor")
        || exe.starts_with("ue4editor")
}

pub(crate) fn is_blacklisted_activity_game(name: &str, app_id: Option<&str>) -> bool {
    let norm = normalize_game_name(name);
    let raw_lower = name.trim().to_ascii_lowercase();

    // Protect legitimate game mod loaders / Minecraft regardless of wrapper text.
    if norm == "stardew valley"
        || norm == "minecraft"
        || norm == "tmodloader"
        || raw_lower.contains("stardewmoddingapi")
        || raw_lower.contains("tmodloader")
    {
        return false;
    }

    if app_id
        .and_then(|v| v.trim().parse::<u32>().ok())
        .map(is_blacklisted_steam_appid)
        .unwrap_or(false)
    {
        return true;
    }

    if raw_lower == "desktop+" || raw_lower == "action!" {
        return true;
    }
    if norm.is_empty() {
        return false;
    }
    // Avoid blocking generic word "desktop" unless exact "desktop+" (handled above).
    if norm != "desktop" && BLACKLISTED_APP_NAMES.contains(&norm.as_str()) {
        return true;
    }
    if BLACKLISTED_NAME_SUBSTRINGS
        .iter()
        .any(|needle| raw_lower.contains(needle))
    {
        return true;
    }
    norm.split_whitespace()
        .any(|tok| tok == "sdk" || tok == "proton")
}

pub(crate) fn builtin_cover(name: &str) -> Option<&'static str> {
    match normalize_game_name(name).as_str() {
        "league of legends" => Some("https://ddragon.leagueoflegends.com/cdn/img/champion/loading/Ahri_0.jpg"),
        "valorant" => Some("https://media.valorant-api.com/agents/add6443a-41bd-e414-f6ad-e58d267f4e95/fullportrait.png"),
        "legends of runeterra" => Some("https://ddragon.leagueoflegends.com/cdn/14.1.1/img/profileicon/588.png"),
        "fortnite" => Some("https://cdn2.unrealengine.com/fnbr-keyart-1920x1080-6f1b8f0c0f5d.jpg"),
        "minecraft" => Some("/game-covers/minecraft.svg"),
        _ => None,
    }
}

pub(crate) fn normalize_game_name(name: &str) -> String {
    let cleaned: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() || c.is_whitespace() { c } else { ' ' })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Extract a Steam AppID from a `/apps/<id>/` URL segment (used to backfill
/// games whose cover URL is the legacy guessed `library_600x900.jpg` path).
pub(crate) fn extract_steam_appid_from_url(url: &str) -> Option<u32> {
    let idx = url.find("/apps/")? + "/apps/".len();
    let rest = &url[idx..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u32>().ok()
}

pub(crate) fn known_steam_app_id_by_name(name: &str) -> Option<u32> {
    let lower = normalize_game_name(name);
    GAME_NAME_ALIASES
        .iter()
        .find_map(|(alias, app_id)| (normalize_game_name(alias) == lower).then_some(*app_id))
        .or_else(|| {
            GAMES.iter().find_map(|(_, game_name, app_id)| {
                (normalize_game_name(game_name) == lower)
                    .then_some(*app_id)
                    .flatten()
            })
        })
}

#[cfg(target_os = "windows")]
pub(crate) async fn resolve_steam_cover(app_id: u32) -> Option<String> {
    if let Some(url) = windows_sources::steam_vertical_capsule(app_id).await {
        return Some(url);
    }
    if let Some(url) = windows_sources::steam_appdetails_cover(app_id).await {
        return Some(url);
    }
    windows_sources::steam_header_fallback(app_id).await
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EpicManifest {
    pub app_name: String,
    pub display_name: String,
    pub install_location: String,
    pub launch_executable: String,
    pub launch_exe_name: Option<String>,
    pub candidate_exe_names: Vec<String>,
}

impl EpicManifest {
    fn first_seen_key(&self) -> String {
        let base = if !self.app_name.is_empty() {
            &self.app_name
        } else {
            &self.display_name
        };
        format!("epic:{}", base.to_ascii_lowercase())
    }

    pub(crate) fn matches_exe_name(&self, proc_name: &str) -> bool {
        if let Some(expected) = self.launch_exe_name.as_deref() {
            if proc_name.eq_ignore_ascii_case(expected) {
                return true;
            }
        }
        self.candidate_exe_names
            .iter()
            .any(|cand| proc_name.eq_ignore_ascii_case(cand))
    }
}

fn strip_icon_index(raw: &str) -> &str {
    let trimmed = raw.trim().trim_matches('"');
    if let Some((path_part, suffix)) = trimmed.rsplit_once(',') {
        let s = suffix.trim();
        if !s.is_empty() && s.trim_start_matches('-').chars().all(|c| c.is_ascii_digit()) {
            return path_part.trim().trim_matches('"');
        }
    }
    trimmed
}

fn is_ignored_install_exe(lower_name: &str) -> bool {
    is_blacklisted_process_exe(lower_name)
        || lower_name.contains("unins")
        || lower_name.contains("uninstall")
        || lower_name.contains("setup")
        || lower_name.contains("prereq")
        || lower_name.contains("vcredist")
        || lower_name.contains("vc_redist")
        || lower_name.contains("dxsetup")
        || lower_name.contains("redist")
        || lower_name.contains("crash")
        || lower_name.contains("report")
        || lower_name.contains("updater")
        || lower_name.contains("installer")
        || lower_name.contains("easyanticheat")
        || lower_name.contains("battleye")
}

fn is_ignored_install_subdir(lower_dir: &str) -> bool {
    matches!(
        lower_dir,
        "content"
            | "paks"
            | "movies"
            | "saved"
            | "logs"
            | "cache"
            | "engine"
            | "easyanticheat"
            | "battleye"
            | "eac"
            | "redist"
            | "_commonredist"
            | "directx"
            | "prerequisites"
            | "installers"
            | "support"
            | "crashreport"
            | "crashhandler"
            | "launcher"
            | ".egstore"
    )
}

/// Discover non-blacklisted game `.exe` basenames under an Epic `InstallLocation`
/// (up to depth 4, skipping heavy asset/redist folders) so anti-cheat-protected
/// binaries whose `ExecutablePath` is unreadable still match deterministically.
pub(crate) fn discover_install_exe_names(install_location: &str) -> Vec<String> {
    let root = std::path::Path::new(install_location);
    if !root.is_dir() {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut stack: Vec<(std::path::PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        if out.len() >= 16 {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                if depth < 4 {
                    let dir_name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    if !is_ignored_install_subdir(&dir_name) {
                        stack.push((path, depth + 1));
                    }
                }
            } else if ft.is_file() {
                let file_name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if file_name.ends_with(".exe")
                    && !is_ignored_install_exe(&file_name)
                    && seen.insert(file_name.clone())
                {
                    out.push(file_name);
                    if out.len() >= 16 {
                        break;
                    }
                }
            }
        }
    }
    out
}

fn enrich_manifest_candidates(manifest: &mut EpicManifest) {
    let mut seen: HashSet<String> = HashSet::new();
    if let Some(ref launch) = manifest.launch_exe_name {
        if seen.insert(launch.clone()) && !manifest.candidate_exe_names.iter().any(|c| c == launch)
        {
            manifest.candidate_exe_names.push(launch.clone());
        }
    }
    for cand in discover_install_exe_names(&manifest.install_location) {
        if seen.insert(cand.clone()) && !manifest.candidate_exe_names.iter().any(|c| c == &cand) {
            manifest.candidate_exe_names.push(cand);
        }
    }
}

fn extract_exe_basename(raw: &str) -> Option<String> {
    let trimmed = strip_icon_index(raw);
    if trimmed.is_empty() {
        return None;
    }
    let file = trimmed
        .rsplit(|c| c == '\\' || c == '/')
        .next()?
        .trim()
        .to_ascii_lowercase();
    if file.ends_with(".exe") && !is_blacklisted_process_exe(&file) {
        Some(file)
    } else {
        None
    }
}

pub(crate) fn parse_epic_manifest_entry(json: &str) -> Option<EpicManifest> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    if value
        .get("bIsIncompleteInstall")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return None;
    }
    let app_name = value
        .get("AppName")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    let main_game_app = value
        .get("MainGameAppName")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    // Skip DLC / add-on manifests that share the parent game's InstallLocation so
    // they never hijack the base game's DisplayName.
    if !app_name.is_empty()
        && !main_game_app.is_empty()
        && !app_name.eq_ignore_ascii_case(main_game_app)
    {
        return None;
    }
    // Skip pure Unreal Engine / plugin / editor tool manifests.
    if let Some(cats) = value.get("AppCategories").and_then(|v| v.as_array()) {
        let lower_cats: Vec<String> = cats
            .iter()
            .filter_map(|c| c.as_str().map(|s| s.trim().to_ascii_lowercase()))
            .collect();
        let has_game_cat = lower_cats
            .iter()
            .any(|c| c == "games" || c.starts_with("games/"));
        let is_engine_or_plugin = lower_cats
            .iter()
            .any(|c| c == "engines" || c == "plugins" || c == "editors" || c == "assets");
        if is_engine_or_plugin && !has_game_cat {
            return None;
        }
    }
    let name = value.get("DisplayName")?.as_str()?.trim();
    let install = value.get("InstallLocation")?.as_str()?.trim();
    if name.is_empty() || install.is_empty() {
        return None;
    }
    if is_blacklisted_activity_game(name, None) {
        return None;
    }
    let launch = value
        .get("LaunchExecutable")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    let launch_exe_name = extract_exe_basename(launch);
    let candidate_exe_names = launch_exe_name.iter().cloned().collect();
    Some(EpicManifest {
        app_name: app_name.to_string(),
        display_name: name.to_string(),
        install_location: normalize_win_path(install),
        launch_executable: launch.to_string(),
        launch_exe_name,
        candidate_exe_names,
    })
}

/// Parse Epic Games Launcher v2 (`com.epicgames.eglv2\installations.jsonl`) append-only
/// installation journal. Later lines for the same `installationId` supersede earlier ones.
pub(crate) fn parse_epic_v2_installations_jsonl(
    text: &str,
    display_names: &std::collections::HashMap<String, String>,
) -> Vec<EpicManifest> {
    let mut latest_by_id: std::collections::HashMap<String, serde_json::Value> =
        std::collections::HashMap::new();
    let mut order: Vec<String> = Vec::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || !line.starts_with('{') {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let Some(install_id) = value
            .get("installationId")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let key = install_id.to_ascii_lowercase();
        if !latest_by_id.contains_key(&key) {
            order.push(key.clone());
        }
        latest_by_id.insert(key, value);
    }

    let mut out = Vec::new();
    for key in order {
        let Some(value) = latest_by_id.get(&key) else {
            continue;
        };
        if value.get("deleted").and_then(|v| v.as_bool()).unwrap_or(false)
            || value
                .get("uninstalled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        {
            continue;
        }
        if value.get("complete").and_then(|v| v.as_bool()) == Some(false) {
            continue;
        }
        let Some(dir) = value
            .get("dir")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let namespace = value
            .get("namespace")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let artifact_id = value
            .get("artifactId")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if namespace.eq_ignore_ascii_case("ue")
            || artifact_id.starts_with("UE_")
            || artifact_id.starts_with("UE4")
        {
            continue;
        }

        let norm_install = normalize_win_path(dir);
        let folder_name = norm_install.rsplit('\\').next().unwrap_or("").trim();

        let display_name = (!artifact_id.is_empty())
            .then(|| display_names.get(&format!("artifact:{}", artifact_id.to_ascii_lowercase())))
            .flatten()
            .or_else(|| display_names.get(&format!("dir:{norm_install}")))
            .map(|s| s.as_str())
            .or_else(|| {
                value
                    .get("displayName")
                    .or_else(|| value.get("DisplayName"))
                    .or_else(|| value.get("title"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(folder_name);

        if display_name.is_empty() || is_blacklisted_activity_game(display_name, None) {
            continue;
        }

        let launch = value
            .get("launchExecutable")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let launch_exe_name = extract_exe_basename(launch);
        let candidate_exe_names = launch_exe_name.iter().cloned().collect();
        let app_name = if !artifact_id.is_empty() {
            artifact_id.to_string()
        } else {
            key
        };

        out.push(EpicManifest {
            app_name,
            display_name: display_name.to_string(),
            install_location: norm_install,
            launch_executable: launch.to_string(),
            launch_exe_name,
            candidate_exe_names,
        });
    }
    out
}

fn parse_epic_manifest(json: &str) -> Option<(String, String, String)> {
    let entry = parse_epic_manifest_entry(json)?;
    if entry.launch_executable.is_empty() {
        return None;
    }
    Some((entry.display_name, entry.install_location, entry.launch_executable))
}

fn parse_epic_launcher_installed_dat(json: &str) -> Vec<EpicManifest> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let Some(list) = value.get("InstallationList").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in list {
        let Some(install) = item.get("InstallLocation").and_then(|v| v.as_str()).map(str::trim) else {
            continue;
        };
        if install.is_empty() {
            continue;
        }
        let app_name = item
            .get("AppName")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        // Skip Unreal Engine installs (`UE_5.4`, etc.)
        if app_name.starts_with("UE_") || app_name.starts_with("UE4") {
            continue;
        }
        let norm_install = normalize_win_path(install);
        let folder_name = norm_install
            .rsplit('\\')
            .next()
            .unwrap_or("")
            .trim();
        let display_name = item
            .get("DisplayName")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(folder_name);
        if display_name.is_empty() || is_blacklisted_activity_game(display_name, None) {
            continue;
        }
        out.push(EpicManifest {
            app_name: app_name.to_string(),
            display_name: display_name.to_string(),
            install_location: norm_install,
            launch_executable: String::new(),
            launch_exe_name: None,
            candidate_exe_names: Vec::new(),
        });
    }
    out
}

fn normalize_win_path(path: &str) -> String {
    let trimmed = path.trim().trim_matches('"');
    let stripped = trimmed
        .strip_prefix(r"\\?\")
        .or_else(|| trimmed.strip_prefix("//?/"))
        .unwrap_or(trimmed);
    let mut normalized = String::with_capacity(stripped.len());
    let mut prev_slash = false;
    for ch in stripped.chars() {
        let c = if ch == '/' { '\\' } else { ch };
        if c == '\\' {
            if !prev_slash {
                normalized.push('\\');
            }
            prev_slash = true;
        } else {
            normalized.push(c.to_ascii_lowercase());
            prev_slash = false;
        }
    }
    while normalized.ends_with('\\') && normalized.len() > 3 {
        normalized.pop();
    }
    if normalized.ends_with('\\') && !normalized.ends_with(":\\") {
        normalized.pop();
    }
    normalized
}

fn path_matches_install_dir(process_path: &str, install_path: &str) -> bool {
    if process_path.is_empty() || install_path.is_empty() {
        return false;
    }
    let norm_proc = normalize_win_path(process_path);
    let norm_inst = normalize_win_path(install_path);
    norm_proc == norm_inst || norm_proc.starts_with(&(norm_inst + "\\"))
}

fn steam_install_path(lib: &str, dir: &str) -> String {
    format!(
        "{}\\steamapps\\common\\{}",
        normalize_win_path(lib),
        dir.trim().trim_matches('\\')
    )
    .to_ascii_lowercase()
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Pure, wall-clock-accurate session tracker owning game + music accumulation
/// independently so playing a game while listening to music counts both cleanly.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum HistoryFlushAction {
    Game {
        name: String,
        seconds: u64,
        cover_url: Option<String>,
        app_id: Option<String>,
        session_ended: bool,
    },
    Track {
        title: String,
        artist: String,
        art_url: Option<String>,
        seconds: u64,
        increment_play_count: bool,
        session_ended: bool,
    },
}

#[derive(Debug, Clone)]
struct ActiveGameSession {
    sig: String,
    name: String,
    cover_url: Option<String>,
    app_id: Option<String>,
    seconds: f64,
    last_tick: Instant,
    checkpointed: bool,
}

#[derive(Debug, Clone)]
struct ActiveTrackSession {
    sig: String,
    title: String,
    artist: String,
    art_url: Option<String>,
    elapsed_total: f64,
    seconds: f64,
    last_tick: Instant,
    recorded_once: bool,
    checkpointed: bool,
}

#[derive(Debug, Default)]
pub(crate) struct SessionTracker {
    game: Option<ActiveGameSession>,
    track: Option<ActiveTrackSession>,
}

impl SessionTracker {
    fn game_sig(act: &LocalActivity) -> String {
        format!(
            "game|{}|{}",
            act.name.trim().to_lowercase(),
            act.app_id.as_deref().unwrap_or("")
        )
    }

    fn track_sig(act: &LocalActivity) -> String {
        format!(
            "track|{}|{}",
            act.name.trim().to_lowercase(),
            act.detail.as_deref().unwrap_or("").trim().to_lowercase()
        )
    }

    pub(crate) fn tick(
        &mut self,
        game: Option<&LocalActivity>,
        music: Option<&LocalActivity>,
        now: Instant,
    ) -> Vec<HistoryFlushAction> {
        let mut actions = Vec::new();
        self.tick_game(game, now, &mut actions);
        self.tick_music(music, now, &mut actions);
        actions
    }

    pub(crate) fn flush_all(&mut self, now: Instant) -> Vec<HistoryFlushAction> {
        let mut actions = Vec::new();
        if let Some(mut s) = self.game.take() {
            let delta = now.saturating_duration_since(s.last_tick).as_secs_f64();
            if delta <= MAX_STEP_DELTA_SECS {
                s.seconds += delta;
            }
            if s.seconds >= GAME_CHECKPOINT_SECS || (s.checkpointed && s.seconds >= 1.0) {
                actions.push(HistoryFlushAction::Game {
                    name: s.name,
                    seconds: s.seconds.round().max(1.0) as u64,
                    cover_url: s.cover_url,
                    app_id: s.app_id,
                    session_ended: true,
                });
            }
        }
        if let Some(mut s) = self.track.take() {
            let delta = now.saturating_duration_since(s.last_tick).as_secs_f64();
            if delta <= MAX_STEP_DELTA_SECS {
                s.elapsed_total += delta;
                s.seconds += delta;
            }
            if (!s.recorded_once && s.elapsed_total >= TRACK_MIN_SECS)
                || (s.checkpointed && s.seconds >= 1.0)
            {
                actions.push(HistoryFlushAction::Track {
                    title: s.title,
                    artist: s.artist,
                    art_url: s.art_url,
                    seconds: s.seconds.round().max(1.0) as u64,
                    increment_play_count: !s.recorded_once,
                    session_ended: true,
                });
            }
        }
        actions
    }

    fn tick_game(
        &mut self,
        game: Option<&LocalActivity>,
        now: Instant,
        actions: &mut Vec<HistoryFlushAction>,
    ) {
        let valid_game = game.filter(|a| !a.name.trim().is_empty());
        let next_sig = valid_game.map(Self::game_sig);

        if let (Some(s), Some(sig), Some(act)) = (self.game.as_mut(), next_sig.as_deref(), valid_game)
        {
            if s.sig == sig {
                let delta = now.saturating_duration_since(s.last_tick).as_secs_f64();
                s.last_tick = now;
                if delta <= MAX_STEP_DELTA_SECS {
                    s.seconds += delta;
                }
                if act.image_url.is_some() {
                    s.cover_url = act.image_url.clone();
                }
                if act.app_id.is_some() {
                    s.app_id = act.app_id.clone();
                }
                if s.seconds >= GAME_CHECKPOINT_SECS {
                    let whole = s.seconds.floor() as u64;
                    s.seconds -= whole as f64;
                    s.checkpointed = true;
                    actions.push(HistoryFlushAction::Game {
                        name: s.name.clone(),
                        seconds: whole,
                        cover_url: s.cover_url.clone(),
                        app_id: s.app_id.clone(),
                        session_ended: false,
                    });
                }
                return;
            }
        }

        // Game stopped or switched: flush previous session cleanly.
        if let Some(mut old) = self.game.take() {
            let delta = now.saturating_duration_since(old.last_tick).as_secs_f64();
            if delta <= MAX_STEP_DELTA_SECS {
                old.seconds += delta;
            }
            if old.seconds >= GAME_CHECKPOINT_SECS || (old.checkpointed && old.seconds >= 1.0) {
                actions.push(HistoryFlushAction::Game {
                    name: old.name,
                    seconds: old.seconds.round().max(1.0) as u64,
                    cover_url: old.cover_url,
                    app_id: old.app_id,
                    session_ended: true,
                });
            }
        }

        if let (Some(sig), Some(act)) = (next_sig, valid_game) {
            self.game = Some(ActiveGameSession {
                sig,
                name: act.name.trim().to_string(),
                cover_url: act.image_url.clone(),
                app_id: act.app_id.clone(),
                seconds: 0.0,
                last_tick: now,
                checkpointed: false,
            });
        }
    }

    fn tick_music(
        &mut self,
        music: Option<&LocalActivity>,
        now: Instant,
        actions: &mut Vec<HistoryFlushAction>,
    ) {
        let valid_music = music.filter(|a| !a.name.trim().is_empty());
        let next_sig = valid_music.map(Self::track_sig);

        if let (Some(s), Some(sig), Some(act)) =
            (self.track.as_mut(), next_sig.as_deref(), valid_music)
        {
            if s.sig == sig {
                let delta = now.saturating_duration_since(s.last_tick).as_secs_f64();
                s.last_tick = now;
                if delta <= MAX_STEP_DELTA_SECS {
                    s.elapsed_total += delta;
                    s.seconds += delta;
                }
                if act.image_url.is_some() {
                    s.art_url = act.image_url.clone();
                }
                if !s.recorded_once && s.elapsed_total >= TRACK_MIN_SECS {
                    let whole = s.seconds.floor() as u64;
                    if whole >= 1 {
                        s.seconds -= whole as f64;
                        s.recorded_once = true;
                        s.checkpointed = true;
                        actions.push(HistoryFlushAction::Track {
                            title: s.title.clone(),
                            artist: s.artist.clone(),
                            art_url: s.art_url.clone(),
                            seconds: whole,
                            increment_play_count: true,
                            session_ended: false,
                        });
                    }
                } else if s.recorded_once && s.seconds >= MUSIC_CHECKPOINT_SECS {
                    let whole = s.seconds.floor() as u64;
                    s.seconds -= whole as f64;
                    s.checkpointed = true;
                    actions.push(HistoryFlushAction::Track {
                        title: s.title.clone(),
                        artist: s.artist.clone(),
                        art_url: s.art_url.clone(),
                        seconds: whole,
                        increment_play_count: false,
                        session_ended: false,
                    });
                }
                return;
            }
        }

        if let Some(mut old) = self.track.take() {
            let delta = now.saturating_duration_since(old.last_tick).as_secs_f64();
            if delta <= MAX_STEP_DELTA_SECS {
                old.elapsed_total += delta;
                old.seconds += delta;
            }
            if (!old.recorded_once && old.elapsed_total >= TRACK_MIN_SECS)
                || (old.checkpointed && old.seconds >= 1.0)
            {
                actions.push(HistoryFlushAction::Track {
                    title: old.title,
                    artist: old.artist,
                    art_url: old.art_url,
                    seconds: old.seconds.round().max(1.0) as u64,
                    increment_play_count: !old.recorded_once,
                    session_ended: true,
                });
            }
        }

        if let (Some(sig), Some(act)) = (next_sig, valid_music) {
            self.track = Some(ActiveTrackSession {
                sig,
                title: act.name.trim().to_string(),
                artist: act.detail.clone().unwrap_or_default(),
                art_url: act.image_url.clone(),
                elapsed_total: 0.0,
                seconds: 0.0,
                last_tick: now,
                recorded_once: false,
                checkpointed: false,
            });
        }
    }
}

#[cfg(target_os = "windows")]
pub(crate) async fn resolve_game_art_by_name(name: &str) -> Option<String> {
    windows_sources::game_art(name, None).await
}

#[cfg(target_os = "windows")]
mod windows_sources {
    use super::{builtin_cover, normalize_win_path, now_unix, path_matches_install_dir, steam_install_path, LocalActivity, GAMES};
    use once_cell::sync::Lazy;
    use std::collections::{HashMap, HashSet};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// Persistent `source_key -> first time seen (unix seconds)`.
    /// Pruned only when the matching game/process truly exits.
    static FIRST_SEEN: Lazy<Mutex<HashMap<String, i64>>> = Lazy::new(|| Mutex::new(HashMap::new()));
    static PROCESS_SYS: Lazy<Mutex<sysinfo::System>> =
        Lazy::new(|| Mutex::new(sysinfo::System::new()));

    pub(super) fn clear_first_seen() {
        FIRST_SEEN.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Snapshot of a running process with all visible window titles belonging to its PID.
    #[derive(Debug, Clone, Default)]
    pub(super) struct ProcessInfo {
        pub name: String,
        pub path: String,
        pub pid: u32,
        pub cmd: Vec<String>,
        pub titles: Vec<String>,
    }

    /// Collect ALL visible top-level window titles grouped by PID (never first-wins).
    pub(super) fn window_titles_by_pid() -> HashMap<u32, Vec<String>> {
        use windows::core::BOOL;
        use windows::Win32::Foundation::{HWND, LPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
            IsWindowVisible,
        };

        unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let titles = &mut *(lparam.0 as *mut HashMap<u32, Vec<String>>);
            if IsWindowVisible(hwnd).as_bool() {
                let len = GetWindowTextLengthW(hwnd);
                if len > 0 {
                    let mut buf = vec![0u16; (len + 1) as usize];
                    let copied = GetWindowTextW(hwnd, &mut buf);
                    if copied > 0 {
                        let title = String::from_utf16_lossy(&buf[..copied as usize])
                            .trim()
                            .to_string();
                        if !title.is_empty() {
                            let mut pid = 0u32;
                            GetWindowThreadProcessId(hwnd, Some(&mut pid));
                            if pid != 0 {
                                titles.entry(pid).or_default().push(title);
                            }
                        }
                    }
                }
            }
            BOOL(1)
        }

        let mut titles = HashMap::new();
        let _ = unsafe {
            EnumWindows(
                Some(collect),
                LPARAM(&mut titles as *mut HashMap<u32, Vec<String>> as isize),
            )
        };
        titles
    }

    pub(super) fn split_windows_cmdline(cmdline: &str) -> Vec<String> {
        let mut args = Vec::new();
        let mut current = String::new();
        let mut in_quotes = false;
        let mut has_token = false;

        for ch in cmdline.chars() {
            match ch {
                '"' => {
                    in_quotes = !in_quotes;
                    has_token = true;
                }
                c if c.is_whitespace() && !in_quotes => {
                    if has_token {
                        args.push(std::mem::take(&mut current));
                        has_token = false;
                    }
                }
                _ => {
                    current.push(ch);
                    has_token = true;
                }
            }
        }
        if has_token {
            args.push(current);
        }
        args
    }

    #[cfg(target_os = "windows")]
    unsafe fn query_process_image_path(handle: windows::Win32::Foundation::HANDLE) -> Option<String> {
        use windows::Win32::System::Threading::{QueryFullProcessImageNameW, PROCESS_NAME_WIN32};
        use windows::core::PWSTR;

        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        if QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok()
            && len > 0
        {
            let raw = String::from_utf16_lossy(&buf[..len as usize]);
            let lower = raw.replace('/', "\\").to_ascii_lowercase();
            return Some(lower.strip_prefix("\\\\?\\").unwrap_or(&lower).to_string());
        }
        None
    }

    #[cfg(target_os = "windows")]
    unsafe fn query_process_cmdline(handle: windows::Win32::Foundation::HANDLE) -> Option<Vec<String>> {
        use windows::Win32::Foundation::HANDLE;

        #[repr(C)]
        struct UnicodeString {
            length: u16,
            maximum_length: u16,
            buffer: *const u16,
        }

        #[link(name = "ntdll")]
        unsafe extern "system" {
            fn NtQueryInformationProcess(
                process_handle: HANDLE,
                process_information_class: u32,
                process_information: *mut core::ffi::c_void,
                process_information_length: u32,
                return_length: *mut u32,
            ) -> i32;
        }

        const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
        let mut needed: u32 = 0;
        let status = NtQueryInformationProcess(
            handle,
            PROCESS_COMMAND_LINE_INFORMATION,
            core::ptr::null_mut(),
            0,
            &mut needed,
        );
        // STATUS_INFO_LENGTH_MISMATCH (0xC0000004) or STATUS_BUFFER_TOO_SMALL (0xC0000023)
        if needed == 0 || (status != -1073741820 && status != -1073741789) {
            return None;
        }
        let cap = (needed as usize).min(256 * 1024);
        let mut buf = vec![0u8; cap];
        let mut actual: u32 = 0;
        let status2 = NtQueryInformationProcess(
            handle,
            PROCESS_COMMAND_LINE_INFORMATION,
            buf.as_mut_ptr() as *mut core::ffi::c_void,
            buf.len() as u32,
            &mut actual,
        );
        if status2 < 0 || (actual as usize) < core::mem::size_of::<UnicodeString>() {
            return None;
        }
        let us = &*(buf.as_ptr() as *const UnicodeString);
        if us.buffer.is_null() || us.length == 0 {
            return None;
        }
        let buf_start = buf.as_ptr() as usize;
        let buf_end = buf_start + buf.len();
        let ptr_addr = us.buffer as usize;
        let byte_len = us.length as usize;
        if ptr_addr < buf_start || ptr_addr.saturating_add(byte_len) > buf_end || byte_len % 2 != 0 {
            return None;
        }
        let slice = core::slice::from_raw_parts(us.buffer, byte_len / 2);
        let cmd_str = String::from_utf16_lossy(slice);
        let args = split_windows_cmdline(&cmd_str);
        if args.is_empty() { None } else { Some(args) }
    }

    #[cfg(target_os = "windows")]
    fn query_process_fallback(
        pid: u32,
        need_path: bool,
        need_cmd: bool,
    ) -> Option<(Option<String>, Option<Vec<String>>)> {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

        unsafe {
            let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return None;
            };
            let fb_path = if need_path {
                query_process_image_path(handle)
            } else {
                None
            };
            let fb_cmd = if need_cmd {
                query_process_cmdline(handle)
            } else {
                None
            };
            let _ = CloseHandle(handle);
            if fb_path.is_none() && fb_cmd.is_none() {
                None
            } else {
                Some((fb_path, fb_cmd))
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    fn query_process_fallback(
        _pid: u32,
        _need_path: bool,
        _need_cmd: bool,
    ) -> Option<(Option<String>, Option<Vec<String>>)> {
        None
    }

    /// Cache of PIDs where `OpenProcess`/`NtQueryInformationProcess` failed
    /// (typically protected Windows system/anti-cheat processes) so we do not
    /// hammer the kernel with doomed syscalls every 4 s.
    static FAILED_PID_CACHE: Lazy<Mutex<HashMap<u32, Instant>>> =
        Lazy::new(|| Mutex::new(HashMap::new()));
    const FAILED_PID_TTL: Duration = Duration::from_secs(120);

    /// Pure helper for testing/pruning the failed-PID negative cache.
    pub(super) fn should_skip_failed_pid(
        cache: &HashMap<u32, Instant>,
        pid: u32,
        now: Instant,
    ) -> bool {
        cache
            .get(&pid)
            .map(|seen| now.saturating_duration_since(*seen) < FAILED_PID_TTL)
            .unwrap_or(false)
    }

    /// One in-process `sysinfo` scan paired with a caller-supplied `EnumWindows`
    /// title map (shared with SMTC music detection so `EnumWindows` runs once per tick).
    fn process_snapshot_with_titles(mut titles: HashMap<u32, Vec<String>>) -> Vec<ProcessInfo> {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, UpdateKind};

        let mut system = PROCESS_SYS.lock().unwrap_or_else(|e| e.into_inner());
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            ProcessRefreshKind::new().with_exe(UpdateKind::OnlyIfNotSet),
        );
        // Fetch command lines only for Java/Minecraft candidates instead of retaining
        // argv vectors for all 250-400 OS processes.
        let java_pids: Vec<sysinfo::Pid> = system
            .processes()
            .values()
            .filter(|p| {
                let n = p.name().to_string_lossy();
                n.eq_ignore_ascii_case("java.exe") || n.eq_ignore_ascii_case("javaw.exe")
            })
            .map(|p| p.pid())
            .collect();
        if !java_pids.is_empty() {
            system.refresh_processes_specifics(
                ProcessesToUpdate::Some(&java_pids),
                ProcessRefreshKind::new().with_cmd(UpdateKind::OnlyIfNotSet),
            );
        }
        let now = Instant::now();
        let mut failed_pids = FAILED_PID_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        // Prune expired or exited PIDs so the negative cache stays tiny.
        let live_pids: std::collections::HashSet<u32> = system
            .processes()
            .keys()
            .map(|p| p.as_u32())
            .collect();
        failed_pids.retain(|pid, seen| {
            live_pids.contains(pid) && now.saturating_duration_since(*seen) < FAILED_PID_TTL
        });

        system
            .processes()
            .values()
            .map(|process| {
                let mut path = process
                    .exe()
                    .map(|value| value.to_string_lossy().replace('/', "\\").to_ascii_lowercase())
                    .unwrap_or_default();
                path = path.strip_prefix("\\\\?\\").unwrap_or(&path).to_string();
                let pid = process.pid().as_u32();
                let process_titles = titles.remove(&pid).unwrap_or_default();
                let mut name = process.name().to_string_lossy().to_ascii_lowercase();
                let is_java = name == "java.exe" || name == "javaw.exe";
                let mut cmd: Vec<String> = if is_java {
                    process
                        .cmd()
                        .iter()
                        .map(|value| value.to_string_lossy().to_string())
                        .collect()
                } else {
                    Vec::new()
                };
                if pid > 4
                    && (path.is_empty() || (is_java && cmd.is_empty()))
                    && !should_skip_failed_pid(&failed_pids, pid, now)
                {
                    if let Some((fb_path, fb_cmd)) =
                        query_process_fallback(pid, path.is_empty(), is_java && cmd.is_empty())
                    {
                        if path.is_empty() {
                            if let Some(p) = fb_path {
                                path = p;
                            }
                        }
                        if cmd.is_empty() {
                            if let Some(c) = fb_cmd {
                                cmd = c;
                            }
                        }
                    } else {
                        failed_pids.insert(pid, now);
                    }
                }
                if name.is_empty() && !path.is_empty() {
                    if let Some(file) = path.rsplit('\\').next() {
                        name = file.to_string();
                    }
                }
                ProcessInfo {
                    name,
                    path,
                    pid,
                    cmd,
                    titles: process_titles,
                }
            })
            .collect()
    }

    fn clean_minecraft_version(raw: &str) -> Option<String> {
        let value = raw.trim().trim_matches('"').trim();
        let lower = value.to_ascii_lowercase();
        let value = if lower.starts_with("minecraft ") {
            value[10..].trim()
        } else {
            value
        };
        let value = value
            .strip_prefix('v')
            .or_else(|| value.strip_prefix('V'))
            .unwrap_or(value);
        if value.is_empty()
            || value.len() > 64
            || !value.chars().any(|character| character.is_ascii_digit())
        {
            return None;
        }
        Some(value.to_string())
    }

    /// Fallback version extractor from a visible window title when `cmd` is
    /// empty (e.g. elevated process). Matches patterns like `1.21.4` or `26.4`.
    pub(super) fn minecraft_version_from_title(title: &str) -> Option<String> {
        for raw_token in title.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | '*' | '—' | '–' | '/' | ',' | ':')) {
            let trimmed = raw_token.trim().trim_start_matches(['v', 'V']);
            let core = trimmed
                .split(['-', '+'])
                .next()
                .unwrap_or("")
                .trim();
            let mut parts = core.split('.');
            let (Some(major), Some(minor)) = (parts.next(), parts.next()) else {
                continue;
            };
            if !major.is_empty()
                && !minor.is_empty()
                && major.len() <= 3
                && minor.len() <= 3
                && major.chars().all(|c| c.is_ascii_digit())
                && minor.chars().all(|c| c.is_ascii_digit())
                && parts.all(|p| !p.is_empty() && p.len() <= 3 && p.chars().all(|c| c.is_ascii_digit()))
            {
                return Some(core.to_string());
            }
        }
        None
    }

    /// `--version` is present in vanilla, TLauncher, Fabric, Quilt, Prism, MultiMC and Forge launches.
    pub(super) fn minecraft_version_from_cmd(cmd: &[String]) -> Option<String> {
        let mut index = 0;
        while index < cmd.len() {
            let arg = &cmd[index];
            let lower = arg.to_ascii_lowercase();
            if lower == "--version" {
                if let Some(version) = cmd
                    .get(index + 1)
                    .and_then(|value| clean_minecraft_version(value))
                {
                    return Some(version);
                }
            } else if lower.starts_with("--version=") {
                if let Some(version) = clean_minecraft_version(&arg[10..]) {
                    return Some(version);
                }
            }
            index += 1;
        }
        None
    }

    const MINECRAFT_TITLE_NEEDLES: &[&str] = &[
        "minecraft",
        "lunar client",
        "prism launcher",
        "multimc",
        "badlion client",
        "feather client",
        "atlauncher",
        "modrinth",
        "tlauncher",
        "legacy launcher",
        "tl legacy",
        "sklauncher",
        "craftrise",
        "sonoyuncu",
        "salwyrr",
        "curseforge",
        "rlcraft",
        "all the mods",
        "skyfactory",
        "feed the beast",
        "labymod",
        "atm9",
        "atm10",
        "better mc",
        "cobblemon",
        "pixelmon",
        "neoforge",
    ];

    fn is_non_game_shell_or_browser(base: &str) -> bool {
        matches!(
            base,
            "chrome"
                | "msedge"
                | "firefox"
                | "brave"
                | "opera"
                | "opera_gx"
                | "vivaldi"
                | "zen"
                | "arc"
                | "waterfox"
                | "librewolf"
                | "explorer"
                | "code"
                | "cursor"
                | "windsurf"
                | "devenv"
                | "idea64"
                | "pycharm64"
                | "webstorm64"
                | "discord"
                | "ld-chat"
                | "slack"
                | "teams"
                | "telegram"
                | "whatsapp"
                | "spotify"
                | "vlc"
                | "mpv"
                | "windowsterminal"
                | "powershell"
                | "pwsh"
                | "cmd"
                | "conhost"
                | "steam"
                | "steamwebhelper"
                | "searchhost"
                | "shellexperiencehost"
                | "applicationframehost"
        )
    }

    fn is_minecraft_launcher_menu_title(title_lower: &str) -> bool {
        matches!(
            title_lower,
            "minecraft launcher"
                | "tlauncher"
                | "prismlauncher"
                | "multimc"
                | "modrinth app"
                | "curseforge"
                | "atlauncher"
                | "sklauncher"
                | "craftrise launcher"
                | "sonoyuncu launcher"
        ) || title_lower.starts_with("minecraft launcher ")
            || ((title_lower.starts_with("prism launcher")
                || title_lower.starts_with("multimc ")
                || title_lower.starts_with("tlauncher "))
                && !title_lower.contains("minecraft"))
    }

    fn is_strong_minecraft_gameplay_title(raw_title: &str) -> bool {
        let t = raw_title.trim().to_ascii_lowercase();
        if t.is_empty() || is_minecraft_launcher_menu_title(&t) {
            return false;
        }
        t.starts_with("minecraft*")
            || t.starts_with("minecraft 1.")
            || t.starts_with("minecraft 26.")
            || t == "minecraft"
            || (t.contains("craftrise") && !t.contains("launcher"))
            || (t.contains("sonoyuncu") && !t.contains("launcher"))
            || ((t.contains("minecraft") || t.contains("salwyrr"))
                && minecraft_version_from_title(raw_title).is_some())
    }

    /// Classify a Java / Bedrock / custom-client Minecraft process.
    /// Scans ALL visible window titles (`process.titles`) so multi-window or
    /// elevated Java processes (empty `path` / empty `cmd`) still match cleanly.
    pub(super) fn minecraft_java_match(process: &ProcessInfo) -> Option<(u8, Option<String>)> {
        let name = process.name.to_ascii_lowercase();
        let base = name.strip_suffix(".exe").unwrap_or(&name);
        if base == "minecraft.windows" {
            let version = process
                .titles
                .iter()
                .find_map(|t| minecraft_version_from_title(t));
            return Some((2, version));
        }

        let is_java_runtime = base.starts_with("javaw")
            || base == "java"
            || base.starts_with("java-")
            || base.starts_with("zulu");
        let is_mc_client_exe = base == "minecraft"
            || base.starts_with("craftrise")
            || base.starts_with("sonoyuncu")
            || base.starts_with("salwyrr");

        let cmdline = process.cmd.join(" ").to_ascii_lowercase();
        let title_match = process.titles.iter().any(|raw_title| {
            let title = raw_title.trim().to_ascii_lowercase();
            !title.is_empty()
                && !is_minecraft_launcher_menu_title(&title)
                && MINECRAFT_TITLE_NEEDLES
                    .iter()
                    .any(|needle| title.contains(needle))
        });
        let strong_title_match = process
            .titles
            .iter()
            .any(|raw_title| is_strong_minecraft_gameplay_title(raw_title));

        let client_signature = [
            "net.minecraft.client.main.main",
            "net.fabricmc.loader",
            "knotclient",
            "cpw.mods.bootstraplauncher",
            "net.minecraftforge",
            "net.neoforged",
            "net.minecraft.launchwrapper.launch",
            "org.prismlauncher",
            "org.multimc",
            "io.github.zekerzhayard",
            "com.mojang",
            "com.moonsworth.lunar",
            "net.badlion",
            "net.digitalingot.feather",
            "net.labymod",
        ]
        .iter()
        .any(|signature| cmdline.contains(signature));

        let path_hint = [
            ".minecraft",
            ".tlauncher",
            "prismlauncher",
            "multimc",
            "modrinth",
            "curseforge",
            "atlauncher",
            "sklauncher",
            "microsoft.4297127d64ec6",
            "java-runtime-",
            ".lunarclient",
            "com.moonsworth.lunar",
            ".badlion",
            "net.badlion",
            ".feather",
            "net.digitalingot.feather",
            ".craftrise",
            "craftrise",
            ".sonoyuncu",
            "sonoyuncu",
        ]
        .iter()
        .any(|hint| cmdline.contains(hint) || process.path.contains(hint));

        let version = minecraft_version_from_cmd(&process.cmd).or_else(|| {
            process
                .titles
                .iter()
                .find_map(|t| minecraft_version_from_title(t))
        });

        if is_java_runtime {
            if client_signature || title_match {
                return Some((2, version));
            }
            if path_hint {
                return Some((1, version));
            }
            return None;
        }

        if is_mc_client_exe {
            if client_signature || strong_title_match {
                return Some((2, version));
            }
            // Dedicated Turkish/custom clients (CraftRise/SonOyuncu/Salwyrr) match
            // when not stuck solely on an explicit launcher menu title.
            if base != "minecraft" && process.titles.is_empty() && path_hint {
                return Some((1, version));
            }
            return None;
        }

        if !super::is_blacklisted_process_exe(&name)
            && !is_non_game_shell_or_browser(base)
            && strong_title_match
        {
            return Some((2, version));
        }

        None
    }

    /// `{artist}|{title}` → (cover url, fetched at). 10 min TTL, negatives cached too.
    static ART_CACHE: Lazy<Mutex<HashMap<String, (Option<String>, Instant)>>> =
        Lazy::new(|| Mutex::new(HashMap::new()));

    const ART_USER_AGENT: &str = "LD Chat/1.0 (steam cover resolver)";
    const ART_TIMEOUT: Duration = Duration::from_secs(8);

    fn art_client() -> reqwest::Client {
        crate::network::http_pool::client_default()
    }

    fn clean_artist(raw: &str) -> String {
        let trimmed = raw.trim();
        let bullet = trimmed.split('•').next().unwrap_or(trimmed).trim();
        let dash = bullet.split(" - ").next().unwrap_or(bullet).trim();
        normalize_artist(dash)
    }

    pub(super) fn allowed_dedicated_music_source(aumid: &str) -> bool {
        let id = aumid.trim().to_lowercase();
        if id.is_empty() {
            return false;
        }
        const ALLOWED: &[&str] = &[
            "youtube_music_desktop_app",
            "ytmdesktop",
            "th-ch.youtube-music",
            "youtube-music",
            "spotify",
            "applemusic",
            "appleinc.applemusicwin",
            "itunes",
            "tidal",
            "deezer",
            "foobar2000",
            "aimp",
            "musicbee",
            "soundcloud",
        ];
        ALLOWED.iter().any(|needle| id.contains(needle))
    }

    fn is_browser_aumid(aumid: &str) -> bool {
        let id = aumid.trim().to_lowercase();
        const BROWSERS: &[&str] = &[
            "chrome",
            "msedge",
            "edge",
            "brave",
            "opera",
            "vivaldi",
            "firefox",
            "zen",
            "waterfox",
            "arc",
            "308046b0af4a39cb",
        ];
        BROWSERS.iter().any(|b| id.contains(b))
    }

    /// Evaluate whether an SMTC session belongs to an allowed music app or
    /// YouTube Music / Spotify Web tab (excluding plain YouTube videos & streams).
    pub(super) fn is_allowed_smtc_session(
        aumid: &str,
        browser_titles: &[String],
        is_video_playback: bool,
        title: &str,
        artist: &str,
    ) -> bool {
        if allowed_dedicated_music_source(aumid) {
            return !is_video_playback;
        }
        if !is_browser_aumid(aumid) {
            return false;
        }
        if is_video_playback {
            return false;
        }

        let low_title = title.trim().to_lowercase();
        let low_artist = artist.trim().to_lowercase();
        let mut saw_music_web = false;
        let mut song_is_plain_youtube_or_stream = false;

        for win in browser_titles {
            let w = win.trim().to_lowercase();
            if w.is_empty() {
                continue;
            }
            let is_ytmusic_tab = w.contains("youtube music");
            let is_spotify_tab = w.contains("spotify") && !w.ends_with(" - youtube");
            if is_ytmusic_tab || is_spotify_tab {
                saw_music_web = true;
            }

            let mentions_track = (!low_title.is_empty() && w.contains(&low_title))
                || (!low_artist.is_empty() && w.contains(&low_artist));
            if mentions_track
                && !is_ytmusic_tab
                && !is_spotify_tab
                && (w.ends_with(" - youtube")
                    || w.contains(" - youtube - ")
                    || w.contains("twitch")
                    || w.contains("kick.com")
                    || w.contains("kick "))
            {
                song_is_plain_youtube_or_stream = true;
            }
        }

        saw_music_web && !song_is_plain_youtube_or_stream
    }

    type SmtcRequest = (Vec<String>, std::sync::mpsc::SyncSender<Option<LocalActivity>>);

    /// Number of consecutive SMTC timeouts or full-channel stalls before we
    /// assume the COM MTA worker thread is wedged inside a WinRT call and
    /// respawn a fresh worker.
    pub(crate) const SMTC_MAX_CONSECUTIVE_TIMEOUTS: u8 = 3;

    #[derive(Debug)]
    struct SmtcWorker {
        tx: std::sync::mpsc::SyncSender<SmtcRequest>,
        consecutive_timeouts: u8,
    }

    pub(crate) fn smtc_should_respawn(consecutive_timeouts: u8) -> bool {
        consecutive_timeouts >= SMTC_MAX_CONSECUTIVE_TIMEOUTS
    }

    fn spawn_smtc_worker() -> Option<SmtcWorker> {
        let (tx, rx) = std::sync::mpsc::sync_channel::<SmtcRequest>(1);
        let spawned = std::thread::Builder::new()
            .name("smtc-music-worker".into())
            .spawn(move || {
                use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
                let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                while let Ok((browser_titles, reply_tx)) = rx.recv() {
                    let res = detect_music_inner(&browser_titles);
                    let _ = reply_tx.send(res);
                }
            });
        spawned.ok().map(|_| SmtcWorker {
            tx,
            consecutive_timeouts: 0,
        })
    }

    /// Single persistent COM MTA worker thread for SMTC polling, guarded by a
    /// mutex so wedged or exited workers are automatically respawned.
    /// Avoids spawning ~900 OS threads/hour while keeping WinRT off Tauri's STA thread.
    static SMTC_WORKER: Lazy<std::sync::Mutex<Option<SmtcWorker>>> =
        Lazy::new(|| std::sync::Mutex::new(spawn_smtc_worker()));

    /// Query SMTC on the persistent MTA worker using pre-collected window titles.
    pub fn detect_music_with_titles(browser_titles: Vec<String>) -> Option<LocalActivity> {
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        let sent_ok = {
            let mut guard = SMTC_WORKER.lock().ok()?;
            if guard.is_none() {
                *guard = spawn_smtc_worker();
            }
            let Some(worker) = guard.as_mut() else {
                return None;
            };
            match worker.tx.try_send((browser_titles, reply_tx)) {
                Ok(()) => true,
                Err(std::sync::mpsc::TrySendError::Disconnected(req)) => {
                    tracing::warn!("SMTC worker thread disconnected — respawning");
                    *guard = spawn_smtc_worker();
                    guard
                        .as_ref()
                        .and_then(|w| w.tx.try_send(req).ok())
                        .is_some()
                }
                Err(std::sync::mpsc::TrySendError::Full(_)) => {
                    worker.consecutive_timeouts = worker.consecutive_timeouts.saturating_add(1);
                    if smtc_should_respawn(worker.consecutive_timeouts) {
                        tracing::warn!(
                            "SMTC worker wedged ({} consecutive stalls) — respawning",
                            worker.consecutive_timeouts
                        );
                        *guard = spawn_smtc_worker();
                    }
                    false
                }
            }
        };
        if !sent_ok {
            return None;
        }
        match reply_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(activity) => {
                if let Ok(mut guard) = SMTC_WORKER.lock() {
                    if let Some(worker) = guard.as_mut() {
                        worker.consecutive_timeouts = 0;
                    }
                }
                activity
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                tracing::warn!("SMTC worker exited mid-request — respawning");
                if let Ok(mut guard) = SMTC_WORKER.lock() {
                    *guard = spawn_smtc_worker();
                }
                None
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if let Ok(mut guard) = SMTC_WORKER.lock() {
                    if let Some(worker) = guard.as_mut() {
                        worker.consecutive_timeouts = worker.consecutive_timeouts.saturating_add(1);
                        if smtc_should_respawn(worker.consecutive_timeouts) {
                            tracing::warn!(
                                "SMTC worker timed out {} times consecutively — respawning",
                                worker.consecutive_timeouts
                            );
                            *guard = spawn_smtc_worker();
                        }
                    }
                }
                None
            }
        }
    }

    /// Pick the first actively playing SMTC session from dedicated music apps or
    /// YouTube Music / Spotify Web browser tabs.
    fn detect_music_inner(browser_titles: &[String]) -> Option<LocalActivity> {
        use std::future::IntoFuture;
        use windows::Media::Control::{
            GlobalSystemMediaTransportControlsSessionManager as Manager,
            GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
        };
        use windows::Media::MediaPlaybackType;

        let manager = Manager::RequestAsync()
            .ok()
            .and_then(|op| {
                tauri::async_runtime::block_on(async {
                    tokio::time::timeout(Duration::from_secs(2), op.into_future()).await.ok()
                })
            })
            .and_then(|res| res.ok())?;
        let sessions = manager.GetSessions().ok()?;

        for session in sessions {
            let playing = session
                .GetPlaybackInfo()
                .ok()
                .and_then(|info| info.PlaybackStatus().ok())
                .map(|status| status == PlaybackStatus::Playing)
                .unwrap_or(false);
            if !playing {
                continue;
            }
            let aumid = session
                .SourceAppUserModelId()
                .map(|v| v.to_string())
                .unwrap_or_default();

            let Ok(Ok(props)) = session.TryGetMediaPropertiesAsync().map(|op| {
                tauri::async_runtime::block_on(async {
                    tokio::time::timeout(Duration::from_secs(2), op.into_future()).await
                })
            }) else {
                continue;
            };
            let Ok(props) = props else {
                continue;
            };
            let is_video = props
                .PlaybackType()
                .ok()
                .and_then(|kind| kind.Value().ok())
                == Some(MediaPlaybackType::Video);

            let title = props
                .Title()
                .map(|value| value.to_string())
                .unwrap_or_default()
                .trim()
                .to_string();
            if title.is_empty() {
                continue;
            }
            let mut raw_artist = props
                .Artist()
                .map(|value| value.to_string())
                .unwrap_or_default();
            if raw_artist.trim().is_empty() {
                raw_artist = props
                    .AlbumArtist()
                    .map(|value| value.to_string())
                    .unwrap_or_default();
            }
            if raw_artist.trim().is_empty() {
                raw_artist = props
                    .Subtitle()
                    .map(|value| value.to_string())
                    .unwrap_or_default();
            }
            let artist = clean_artist(&raw_artist);

            if !is_allowed_smtc_session(&aumid, &browser_titles, is_video, &title, &artist) {
                continue;
            }
            if !is_music_metadata(&title, &artist) {
                continue;
            }

            // Timeline position -> wall-clock start (100 ns ticks).
            let started_at = session
                .GetTimelineProperties()
                .ok()
                .and_then(|timeline| timeline.Position().ok())
                .map(|position| now_unix() - position.Duration / 10_000_000)
                .filter(|started| *started > 0);

            return Some(LocalActivity {
                kind: "listening".to_string(),
                name: title,
                detail: (!artist.is_empty()).then_some(artist),
                image_url: None,
                app_id: None,
                started_at,
            });
        }
        None
    }

    /// YouTube Music reports label channels as "Artist - Topic"; strip the suffix
    /// before displaying or searching iTunes.
    pub(crate) fn normalize_artist(artist: &str) -> String {
        let trimmed = artist.trim();
        let lower = trimmed.to_lowercase();
        let suffix = " - topic";
        if lower.ends_with(suffix) {
            trimmed[..trimmed.len() - suffix.len()].trim().to_string()
        } else {
            trimmed.to_string()
        }
    }

    /// Reject SMTC entries that are clearly videos, livestreams, podcasts or
    /// placeholders. Keeps valid tracks containing `"Remix"` or `"Mix"`.
    pub(crate) fn is_music_metadata(title: &str, artist: &str) -> bool {
        let title = title.trim().to_lowercase();
        let artist = artist.trim().to_lowercase();
        if title.is_empty() || artist.is_empty() {
            return false;
        }
        if matches!(
            artist.as_str(),
            "youtube" | "youtube music" | "spotify" | "browser" | "chrome" | "microsoft edge"
        ) {
            return false;
        }
        const REJECT: &[&str] = &[
            "official video",
            "music video",
            "lyrics video",
            "lyric video",
            "live stream",
            "livestream",
            "live at",
            "live performance",
            "concert",
            "full album",
            "podcast",
            "interview",
            "trailer",
            "teaser",
            "canlı yayın",
            "canlı",
            "yayın",
            "radyo",
            "radio",
            "1 hour",
            "10 hours",
            "episode",
            "bölüm",
            "gameplay",
            "walkthrough",
        ];
        !REJECT.iter().any(|needle| title.contains(needle))
    }

    fn epic_manifest_fingerprint(paths: &[std::path::PathBuf]) -> Vec<(String, Option<std::time::SystemTime>)> {
        paths
            .iter()
            .map(|p| {
                let mtime = std::fs::metadata(p).and_then(|m| m.modified()).ok();
                (p.to_string_lossy().to_string(), mtime)
            })
            .collect()
    }

    fn reg_read_string_hkey(
        root: windows::Win32::System::Registry::HKEY,
        subkey: &str,
        value_name: &str,
    ) -> Option<String> {
        use windows::core::PCWSTR;
        use windows::Win32::System::Registry::{RegGetValueW, RRF_RT_REG_SZ};

        let sk = encode_wide(subkey);
        let vn = encode_wide(value_name);
        let mut size: u32 = 0;
        let status = unsafe {
            RegGetValueW(
                root,
                PCWSTR(sk.as_ptr()),
                PCWSTR(vn.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                None,
                Some(&mut size),
            )
        };
        if status.0 != 0 || size < 2 {
            return None;
        }
        let mut buf = vec![0u16; (size as usize + 1) / 2];
        let status = unsafe {
            RegGetValueW(
                root,
                PCWSTR(sk.as_ptr()),
                PCWSTR(vn.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
                Some(&mut size),
            )
        };
        if status.0 != 0 {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let text = String::from_utf16_lossy(&buf[..len])
            .trim()
            .trim_matches('"')
            .to_string();
        (!text.is_empty()).then_some(text)
    }

    /// Enumerate installed Epic Games entries from Windows Uninstall registry keys
    /// (`HKCU`/`HKLM\...\Uninstall\EpicGames-*`). Works for Epic Games Launcher v2
    /// (`com.epicgames.eglv2`) and provides official human-readable `DisplayName`s.
    fn epic_registry_uninstall_entries() -> Vec<super::EpicManifest> {
        use windows::core::{PCWSTR, PWSTR};
        use windows::Win32::System::Registry::{
            RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER,
            HKEY_LOCAL_MACHINE, KEY_READ,
        };

        let roots: &[(HKEY, &str)] = &[
            (
                HKEY_CURRENT_USER,
                r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
            (
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
            (
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
        ];

        let mut out = Vec::new();
        for &(root, base_path) in roots {
            let base_w = encode_wide(base_path);
            let mut hkey = HKEY::default();
            let open_status = unsafe {
                RegOpenKeyExW(root, PCWSTR(base_w.as_ptr()), Some(0), KEY_READ, &mut hkey)
            };
            if open_status.0 != 0 {
                continue;
            }
            let mut index: u32 = 0;
            loop {
                let mut name_buf = [0u16; 256];
                let mut name_len: u32 = name_buf.len() as u32;
                let enum_status = unsafe {
                    RegEnumKeyExW(
                        hkey,
                        index,
                        Some(PWSTR(name_buf.as_mut_ptr())),
                        &mut name_len,
                        None,
                        None,
                        None,
                        None,
                    )
                };
                index += 1;
                if enum_status.0 != 0 {
                    break;
                }
                let sub_name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
                let is_epic_prefix = sub_name.len() > 10
                    && sub_name[..10].eq_ignore_ascii_case("EpicGames-");
                if !is_epic_prefix {
                    continue;
                }
                let full_subkey = format!(r"{base_path}\{sub_name}");
                let Some(display_name) = reg_read_string_hkey(root, &full_subkey, "DisplayName")
                else {
                    continue;
                };
                let Some(install_loc) =
                    reg_read_string_hkey(root, &full_subkey, "InstallLocation")
                else {
                    continue;
                };
                if super::is_blacklisted_activity_game(&display_name, None) {
                    continue;
                }
                let epic_app_id = reg_read_string_hkey(root, &full_subkey, "EpicAppId");
                let artifact_id = epic_app_id
                    .as_deref()
                    .and_then(|id| id.rsplit(':').next())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&sub_name[10..])
                    .to_string();
                if artifact_id.starts_with("UE_") || artifact_id.starts_with("UE4") {
                    continue;
                }
                let display_icon = reg_read_string_hkey(root, &full_subkey, "DisplayIcon");
                let launch_exe_name = display_icon
                    .as_deref()
                    .and_then(super::extract_exe_basename);
                let candidate_exe_names = launch_exe_name.iter().cloned().collect();
                out.push(super::EpicManifest {
                    app_name: artifact_id,
                    display_name,
                    install_location: normalize_win_path(&install_loc),
                    launch_executable: display_icon
                        .as_deref()
                        .map(super::strip_icon_index)
                        .unwrap_or("")
                        .to_string(),
                    launch_exe_name,
                    candidate_exe_names,
                });
            }
            unsafe {
                let _ = RegCloseKey(hkey);
            }
        }
        out
    }

    fn epic_games() -> Vec<super::EpicManifest> {
        type EpicCache = (
            Instant,
            Vec<(String, Option<std::time::SystemTime>)>,
            Vec<super::EpicManifest>,
        );
        static CACHE: Lazy<Mutex<Option<EpicCache>>> = Lazy::new(|| Mutex::new(None));

        let program_data =
            std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into());
        let local_app_data = std::env::var("LOCALAPPDATA").ok();
        let egl_appdata_path =
            reg_read_string_hkcu(r"Software\Epic Games\EpicGamesLauncher", "AppDataPath");

        let mut manifest_dirs = vec![
            std::path::PathBuf::from(&program_data)
                .join("Epic")
                .join("EpicGamesLauncher")
                .join("Data")
                .join("Manifests"),
        ];
        if let Some(ref lad) = local_app_data {
            manifest_dirs.push(
                std::path::PathBuf::from(lad)
                    .join("EpicGamesLauncher")
                    .join("Data")
                    .join("Manifests"),
            );
        }
        if let Some(ref egl_dir) = egl_appdata_path {
            let p = std::path::PathBuf::from(egl_dir).join("Data").join("Manifests");
            if !manifest_dirs.contains(&p) {
                manifest_dirs.push(p);
            }
        }

        // Epic Games Launcher v2 (`com.epicgames.eglv2\installations.jsonl`)
        let mut eglv2_jsonl_paths: Vec<std::path::PathBuf> = Vec::new();
        if let Some(ref egl_dir) = egl_appdata_path {
            eglv2_jsonl_paths.push(std::path::PathBuf::from(egl_dir).join("installations.jsonl"));
        }
        if let Some(ref lad) = local_app_data {
            let p = std::path::PathBuf::from(lad)
                .join("com.epicgames.eglv2")
                .join("installations.jsonl");
            if !eglv2_jsonl_paths.contains(&p) {
                eglv2_jsonl_paths.push(p);
            }
        }

        let launcher_installed_path = std::path::PathBuf::from(&program_data)
            .join("Epic")
            .join("UnrealEngineLauncher")
            .join("LauncherInstalled.dat");

        let mut watch_paths = manifest_dirs.clone();
        watch_paths.extend(eglv2_jsonl_paths.iter().cloned());
        watch_paths.push(launcher_installed_path.clone());
        let fingerprint = epic_manifest_fingerprint(&watch_paths);

        {
            let guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((at, cached_fp, list)) = guard.as_ref() {
                if at.elapsed() < Duration::from_secs(90) && *cached_fp == fingerprint {
                    return list.clone();
                }
            }
        }

        // Collect Windows Uninstall Registry Epic entries first so we have official
        // `DisplayName`s (e.g. "Back 4 Blood") to enrich EGL v2 `installations.jsonl`.
        let reg_entries = epic_registry_uninstall_entries();
        let mut display_names: HashMap<String, String> = HashMap::new();
        for entry in &reg_entries {
            if !entry.app_name.is_empty() {
                display_names.insert(
                    format!("artifact:{}", entry.app_name.to_ascii_lowercase()),
                    entry.display_name.clone(),
                );
            }
            display_names.insert(
                format!("dir:{}", entry.install_location),
                entry.display_name.clone(),
            );
        }

        let mut games: Vec<super::EpicManifest> = Vec::new();
        let mut seen_installs: HashSet<String> = HashSet::new();

        // 1. Legacy EGL v1 `.item` manifests
        for dir in &manifest_dirs {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let is_item = entry
                        .path()
                        .extension()
                        .and_then(|v| v.to_str())
                        .map(|ext| ext.eq_ignore_ascii_case("item"))
                        .unwrap_or(false);
                    if !is_item {
                        continue;
                    }
                    if let Ok(text) = std::fs::read_to_string(entry.path()) {
                        if let Some(manifest) = super::parse_epic_manifest_entry(&text) {
                            if seen_installs.insert(manifest.install_location.clone()) {
                                games.push(manifest);
                            }
                        }
                    }
                }
            }
        }

        // 2. EGL v2 `com.epicgames.eglv2\installations.jsonl`
        for jsonl_path in &eglv2_jsonl_paths {
            if let Ok(text) = std::fs::read_to_string(jsonl_path) {
                for manifest in super::parse_epic_v2_installations_jsonl(&text, &display_names) {
                    if seen_installs.insert(manifest.install_location.clone()) {
                        games.push(manifest);
                    }
                }
            }
        }

        // 3. Windows Uninstall Registry `EpicGames-*` entries not already listed
        for entry in reg_entries {
            if seen_installs.insert(entry.install_location.clone()) {
                games.push(entry);
            }
        }

        // 4. Legacy `LauncherInstalled.dat` fallback
        if let Ok(text) = std::fs::read_to_string(&launcher_installed_path) {
            for manifest in super::parse_epic_launcher_installed_dat(&text) {
                if seen_installs.insert(manifest.install_location.clone()) {
                    games.push(manifest);
                }
            }
        }

        // Scan each InstallLocation (up to depth 4, skipping asset/redist dirs) for
        // real game `.exe` basenames so anti-cheat-protected binaries match even
        // when `LaunchExecutable` is blacklisted (`start_protected_game.exe`) and
        // `ExecutablePath` is unreadable.
        for manifest in &mut games {
            super::enrich_manifest_candidates(manifest);
        }

        // Prefer the most specific (longest) InstallLocation when checking paths
        games.sort_by(|a, b| b.install_location.len().cmp(&a.install_location.len()));

        *CACHE.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((Instant::now(), fingerprint, games.clone()));
        games
    }

    pub(super) fn normalize_window_title_for_game(title: &str) -> String {
        let mut s = title
            .replace('\u{2122}', " ") // ™
            .replace('\u{00ae}', " ") // ®
            .replace('\u{00a9}', " "); // ©
        // Strip common parenthetical/bracketed renderer & build suffixes
        for suffix in [
            "(dx11)",
            "(dx12)",
            "(directx 11)",
            "(directx 12)",
            "(directx11)",
            "(directx12)",
            "(vulkan)",
            "(64-bit)",
            "(64 bit)",
            "(x64)",
            "(win64)",
            "(shipping)",
            "(epic)",
            "[dx11]",
            "[dx12]",
            "[64-bit]",
        ] {
            let lower = s.to_ascii_lowercase();
            if let Some(idx) = lower.find(suffix) {
                s.replace_range(idx..idx + suffix.len(), " ");
            }
        }
        super::normalize_game_name(&s)
    }

    pub(super) fn window_title_matches_epic_game(titles: &[String], display_name: &str) -> bool {
        let wanted = normalize_window_title_for_game(display_name);
        if wanted.len() < 4 {
            return false;
        }
        let compact_wanted: String = wanted.chars().filter(|c| !c.is_whitespace()).collect();
        titles.iter().any(|t| {
            let norm = normalize_window_title_for_game(t);
            if norm.is_empty() {
                return false;
            }
            if norm == wanted || norm.starts_with(&format!("{wanted} ")) {
                return true;
            }
            if compact_wanted.len() >= 6 {
                let compact_norm: String = norm.chars().filter(|c| !c.is_whitespace()).collect();
                if compact_norm == compact_wanted {
                    return true;
                }
            }
            false
        })
    }

    fn match_epic_manifest<'a>(
        snapshot: &[ProcessInfo],
        epic: &'a [super::EpicManifest],
    ) -> Option<&'a super::EpicManifest> {
        // Pass 1 (Highest confidence): non-blacklisted process whose full path lives inside InstallLocation
        for manifest in epic {
            if super::is_blacklisted_activity_game(&manifest.display_name, None) {
                continue;
            }
            let path_hit = snapshot.iter().any(|p| {
                !super::is_blacklisted_process_exe(&p.name)
                    && !p.path.is_empty()
                    && path_matches_install_dir(&p.path, &manifest.install_location)
            });
            if path_hit {
                return Some(manifest);
            }
        }

        // Pass 2 (Anti-cheat / elevated fallback): when OpenProcess + QueryFullProcessImageNameW
        // could not read `path`, match via LaunchExecutable / discovered InstallLocation `.exe`
        // basenames or normalized visible window title.
        for manifest in epic {
            if super::is_blacklisted_activity_game(&manifest.display_name, None) {
                continue;
            }
            let fallback_hit = snapshot.iter().any(|p| {
                if super::is_blacklisted_process_exe(&p.name) || !p.path.is_empty() {
                    return false;
                }
                if manifest.matches_exe_name(&p.name) {
                    return true;
                }
                window_title_matches_epic_game(&p.titles, &manifest.display_name)
            });
            if fallback_hit {
                return Some(manifest);
            }
        }

        None
    }

    fn encode_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// In-process Win32 Registry read for `REG_SZ` under `HKEY_CURRENT_USER`
    /// (zero subprocess / `reg.exe` spawn).
    fn reg_read_string_hkcu(subkey: &str, value_name: &str) -> Option<String> {
        use windows::core::PCWSTR;
        use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

        let sk = encode_wide(subkey);
        let vn = encode_wide(value_name);
        let mut size: u32 = 0;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(sk.as_ptr()),
                PCWSTR(vn.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                None,
                Some(&mut size),
            )
        };
        if status.0 != 0 || size < 2 {
            return None;
        }
        let mut buf = vec![0u16; (size as usize + 1) / 2];
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(sk.as_ptr()),
                PCWSTR(vn.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
                Some(&mut size),
            )
        };
        if status.0 != 0 {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let text = String::from_utf16_lossy(&buf[..len]).trim().trim_matches('"').to_string();
        (!text.is_empty()).then_some(text)
    }

    /// In-process Win32 Registry read for `REG_DWORD` (with `REG_SZ` fallback)
    /// under `HKEY_CURRENT_USER`.
    fn reg_read_dword_hkcu(subkey: &str, value_name: &str) -> Option<u32> {
        use windows::core::PCWSTR;
        use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

        let sk = encode_wide(subkey);
        let vn = encode_wide(value_name);
        let mut val: u32 = 0;
        let mut size: u32 = std::mem::size_of::<u32>() as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(sk.as_ptr()),
                PCWSTR(vn.as_ptr()),
                RRF_RT_REG_DWORD,
                None,
                Some(&mut val as *mut u32 as *mut core::ffi::c_void),
                Some(&mut size),
            )
        };
        if status.0 == 0 {
            return Some(val);
        }
        reg_read_string_hkcu(subkey, value_name).map(|s| parse_running_appid(&s))
    }

    pub(super) fn parse_running_appid(raw: &str) -> u32 {
        let value = raw.trim();
        if let Some(hex) = value.strip_prefix("0x").or_else(|| value.strip_prefix("0X")) {
            u32::from_str_radix(hex, 16).unwrap_or(0)
        } else {
            value.parse().unwrap_or(0)
        }
    }

    pub(super) fn parse_vdf_paths(text: &str) -> Vec<String> {
        let mut paths = Vec::new();
        for line in text.lines() {
            if !line.to_ascii_lowercase().contains("\"path\"") {
                continue;
            }
            if let Some(path) = line.split('"').filter(|s| !s.trim().is_empty()).last() {
                paths.push(path.replace("\\\\", "\\").trim_end_matches('\\').to_string());
            }
        }
        paths
    }

    fn acf_value(text: &str, key: &str) -> Option<String> {
        let marker = format!("\"{key}\"");
        let rest = &text[text.find(&marker)? + marker.len()..];
        let start = rest.find('"')? + 1;
        let end = rest[start..].find('"')? + start;
        Some(rest[start..end].to_string())
    }

    pub(super) fn steam_games() -> Vec<(u32, String, String, String)> {
        static CACHE: Lazy<Mutex<Option<(Instant, Vec<(u32, String, String, String)>)>>> =
            Lazy::new(|| Mutex::new(None));
        if let Some((at, list)) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            if at.elapsed() < Duration::from_secs(300) {
                return list.clone();
            }
        }
        let root = reg_read_string_hkcu(r"Software\Valve\Steam", "SteamPath")
            .unwrap_or_else(|| r"C:\Program Files (x86)\Steam".into());
        let root = normalize_win_path(&root);
        let mut libs = vec![root.clone()];
        if let Ok(text) = std::fs::read_to_string(
            std::path::Path::new(&root).join("steamapps/libraryfolders.vdf"),
        ) {
            libs.extend(
                parse_vdf_paths(&text)
                    .into_iter()
                    .map(|p| normalize_win_path(&p)),
            );
        }
        libs.sort();
        libs.dedup();
        let mut games = Vec::new();
        for lib in libs {
            let Ok(entries) =
                std::fs::read_dir(std::path::Path::new(&lib).join("steamapps"))
            else {
                continue;
            };
            for entry in entries.flatten() {
                let file = entry.file_name().to_string_lossy().to_string();
                if !file.starts_with("appmanifest_") || !file.ends_with(".acf") {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(entry.path()) else {
                    continue;
                };
                let Some(appid) = acf_value(&text, "appid").and_then(|v| v.parse::<u32>().ok()) else {
                    continue;
                };
                let Some(display) = acf_value(&text, "name") else {
                    continue;
                };
                let Some(dir) = acf_value(&text, "installdir") else {
                    continue;
                };
                if super::is_blacklisted_activity_game(&display, Some(&appid.to_string())) {
                    continue;
                }
                let install = steam_install_path(&lib, &dir);
                games.push((appid, display, dir, install));
            }
        }
        *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), games.clone()));
        games
    }

    pub(super) fn detect_game_from_snapshot(
        snapshot: &[ProcessInfo],
        games: &[(u32, String, String, String)],
        running_appid: u32,
        epic: &[super::EpicManifest],
        now: i64,
        first_seen: &mut HashMap<String, i64>,
    ) -> Option<LocalActivity> {
        if snapshot.is_empty() && running_appid == 0 {
            first_seen.clear();
            return None;
        }

        let running_names: HashSet<String> =
            snapshot.iter().map(|p| p.name.to_ascii_lowercase()).collect();
        let running_pids: HashSet<u32> = snapshot.iter().map(|p| p.pid).collect();
        let active_proc_paths: Vec<(String, String)> = snapshot
            .iter()
            .filter(|p| !super::is_blacklisted_process_exe(&p.name))
            .map(|p| (p.name.to_ascii_lowercase(), normalize_win_path(&p.path)))
            .collect();

        // Collect all currently active Steam AppIDs & Epic paths so FIRST_SEEN
        // survives across 15s ticks without ever resetting started_at to `now`.
        let mut active_steam_keys: HashSet<String> = HashSet::new();
        if running_appid > 0 && !super::is_blacklisted_steam_appid(running_appid) {
            if games
                .iter()
                .find(|g| g.0 == running_appid)
                .map(|(appid, name, _, _)| !super::is_blacklisted_activity_game(name, Some(&appid.to_string())))
                .unwrap_or(true)
            {
                active_steam_keys.insert(format!("steam:{running_appid}"));
            }
        }
        for (appid, name, _dir, install_path) in games {
            if super::is_blacklisted_activity_game(name, Some(&appid.to_string())) {
                continue;
            }
            if active_proc_paths
                .iter()
                .any(|(_n, p)| path_matches_install_dir(p, install_path))
            {
                active_steam_keys.insert(format!("steam:{appid}"));
            }
        }

        let mut active_epic_keys: HashSet<String> = HashSet::new();
        for manifest in epic {
            if super::is_blacklisted_activity_game(&manifest.display_name, None) {
                continue;
            }
            let matched = snapshot.iter().any(|p| {
                if super::is_blacklisted_process_exe(&p.name) {
                    return false;
                }
                if !p.path.is_empty() && path_matches_install_dir(&p.path, &manifest.install_location) {
                    return true;
                }
                if p.path.is_empty() {
                    if manifest.matches_exe_name(&p.name) {
                        return true;
                    }
                    if window_title_matches_epic_game(&p.titles, &manifest.display_name) {
                        return true;
                    }
                }
                false
            });
            if matched {
                active_epic_keys.insert(manifest.first_seen_key());
            }
        }

        first_seen.retain(|key, _| {
            if let Some(pid) = key.strip_prefix("java:") {
                return pid
                    .parse::<u32>()
                    .map(|id| running_pids.contains(&id))
                    .unwrap_or(false);
            }
            if key.starts_with("steam:") {
                return active_steam_keys.contains(key);
            }
            if key.starts_with("epic:") {
                return active_epic_keys.contains(key);
            }
            if let Some(exe) = key.strip_prefix("exe:") {
                return running_names.contains(exe);
            }
            running_names.contains(key)
        });

        // 1. Minecraft (Java launchers + elevated/multi-window + Bedrock)
        let mut best: Option<(u8, &ProcessInfo, Option<String>)> = None;
        for process in snapshot {
            if let Some((score, version)) = minecraft_java_match(process) {
                if best
                    .as_ref()
                    .map(|(best_score, _, _)| score > *best_score)
                    .unwrap_or(true)
                {
                    best = Some((score, process, version));
                }
            }
        }
        if let Some((_score, process, version)) = best {
            let key = format!("java:{}", process.pid);
            let started_at = *first_seen.entry(key).or_insert(now);
            return Some(LocalActivity {
                kind: "playing".into(),
                name: "Minecraft".into(),
                detail: version.map(|value| format!("Sürüm {value}")),
                image_url: builtin_cover("Minecraft").map(|url| url.to_string()),
                app_id: None,
                started_at: Some(started_at),
            });
        }

        // 2. Steam RunningAppID (only if matching an installed Steam manifest; Non-Steam
        //    shortcuts won't match here and fall through to path / GAMES / Epic detection).
        if running_appid > 0 && !super::is_blacklisted_steam_appid(running_appid) {
            if let Some((appid, name, _dir, _path)) = games.iter().find(|g| g.0 == running_appid) {
                if !super::is_blacklisted_activity_game(name, Some(&appid.to_string())) {
                    let key = format!("steam:{appid}");
                    let started_at = *first_seen.entry(key).or_insert(now);
                    return Some(LocalActivity {
                        kind: "playing".into(),
                        name: name.clone(),
                        detail: None,
                        image_url: None,
                        app_id: Some(appid.to_string()),
                        started_at: Some(started_at),
                    });
                }
            }
        }

        // 3. Steam `\steamapps\common\<installdir>` path match
        for (appid, name, _dir, install_path) in games {
            if super::is_blacklisted_activity_game(name, Some(&appid.to_string())) {
                continue;
            }
            if active_proc_paths
                .iter()
                .any(|(_proc_name, path)| path_matches_install_dir(path, install_path))
            {
                let key = format!("steam:{appid}");
                let started_at = *first_seen.entry(key).or_insert(now);
                return Some(LocalActivity {
                    kind: "playing".into(),
                    name: name.clone(),
                    detail: None,
                    image_url: None,
                    app_id: Some(appid.to_string()),
                    started_at: Some(started_at),
                });
            }
        }

        // 4. Epic manifests must precede the executable fallback: an Epic build
        //    can share the same process name as a known Steam game, but retains
        //    its launcher detail and still receives the canonical Steam AppID.
        if let Some(manifest) = match_epic_manifest(snapshot, epic) {
            let key = manifest.first_seen_key();
            let started_at = *first_seen.entry(key).or_insert(now);
            return Some(LocalActivity {
                kind: "playing".to_string(),
                name: manifest.display_name.clone(),
                detail: Some("Epic Games".to_string()),
                image_url: builtin_cover(&manifest.display_name).map(|u| u.to_string()),
                app_id: super::known_steam_app_id_by_name(&manifest.display_name)
                    .map(|id| id.to_string()),
                started_at: Some(started_at),
            });
        }

        // 5. Known standalone / non-Steam executable map (`GAMES`)
        if let Some((exe, name, app_id)) = GAMES.iter().find(|(exe, name, app_id)| {
            !super::is_blacklisted_process_exe(exe)
                && !super::is_blacklisted_activity_game(
                    name,
                    app_id.map(|v| v.to_string()).as_deref(),
                )
                && running_names.contains(*exe)
        }) {
            let started_at = *first_seen
                .entry(format!("exe:{exe}"))
                .or_insert(now);
            return Some(LocalActivity {
                kind: "playing".to_string(),
                name: (*name).to_string(),
                detail: None,
                image_url: builtin_cover(name).map(|u| u.to_string()),
                app_id: app_id.map(|v| v.to_string()),
                started_at: Some(started_at),
            });
        }

        None
    }

    pub fn detect_game_with_titles(titles: HashMap<u32, Vec<String>>) -> Option<LocalActivity> {
        let snapshot = process_snapshot_with_titles(titles);
        let games = steam_games();
        let running_appid =
            reg_read_dword_hkcu(r"Software\Valve\Steam", "RunningAppID").unwrap_or(0);
        let epic = epic_games();
        let now = now_unix();
        let mut first_seen = FIRST_SEEN.lock().unwrap_or_else(|e| e.into_inner());
        detect_game_from_snapshot(&snapshot, &games, running_appid, &epic, now, &mut first_seen)
    }

    static APPDETAILS_CACHE: Lazy<Mutex<HashMap<u32, (Option<String>, Instant)>>> =
        Lazy::new(|| Mutex::new(HashMap::new()));

    pub(crate) fn parse_store_capsule(body: &serde_json::Value) -> Option<String> {
        let items = body.get("response")?.get("store_items")?.as_array()?;
        for item in items {
            let assets = item.get("assets")?;
            let format = assets.get("asset_url_format")?.as_str()?;
            let capsule = assets
                .get("library_capsule_2x")
                .or_else(|| assets.get("library_capsule"))?
                .as_str()?;
            return Some(
                format!("https://shared.fastly.steamstatic.com/store_item_assets/{format}")
                    .replace("${FILENAME}", capsule),
            );
        }
        None
    }

    static CAPSULE_CACHE: Lazy<Mutex<HashMap<u32, (Option<String>, Instant)>>> =
        Lazy::new(|| Mutex::new(HashMap::new()));

    pub(crate) async fn steam_vertical_capsule(app_id: u32) -> Option<String> {
        let now = Instant::now();
        {
            let cache = CAPSULE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let (cached, needs_refresh) = super::read_art_cache_swr(
                &cache,
                &app_id,
                super::ART_POSITIVE_TTL,
                super::ART_NEGATIVE_TTL,
                now,
            );
            if !needs_refresh {
                return cached;
            }
        }
        let found = {
            let client = art_client();
            let input = format!(
                r#"{{"ids":[{{"appid":{app_id}}}],"context":{{"country_code":"US"}},"data_request":{{"include_assets":true}}}}"#
            );
            let response = client
                .get("https://api.steampowered.com/IStoreBrowseService/GetItems/v1/")
                .timeout(ART_TIMEOUT)
                .header(reqwest::header::USER_AGENT, ART_USER_AGENT)
                .query(&[("input_json", input)])
                .send()
                .await;
            match response {
                Ok(response) if response.status().is_success() => response
                    .json::<serde_json::Value>()
                    .await
                    .ok()
                    .and_then(|body| parse_store_capsule(&body)),
                _ => None,
            }
        };
        let mut cache = CAPSULE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        super::write_art_cache_swr(
            &mut cache,
            app_id,
            found,
            super::ART_POSITIVE_TTL,
            Instant::now(),
        )
    }

    pub(crate) fn parse_appdetails_cover(body: &serde_json::Value, app_id: u32) -> Option<String> {
        let app = body.get(app_id.to_string())?;
        if app.get("success").and_then(|v| v.as_bool()) != Some(true) {
            return None;
        }
        app.get("data")?
            .get("header_image")?
            .as_str()
            .map(str::to_string)
            .filter(|s| !s.is_empty())
    }

    pub(crate) async fn steam_appdetails_cover(app_id: u32) -> Option<String> {
        let now = Instant::now();
        {
            let cache = APPDETAILS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let (cached, needs_refresh) = super::read_art_cache_swr(
                &cache,
                &app_id,
                super::ART_POSITIVE_TTL,
                super::ART_NEGATIVE_TTL,
                now,
            );
            if !needs_refresh {
                return cached;
            }
        }
        let found = {
            let client = art_client();
            let response = client
                .get("https://store.steampowered.com/api/appdetails/")
                .timeout(ART_TIMEOUT)
                .header(reqwest::header::USER_AGENT, ART_USER_AGENT)
                .query(&[("appids", app_id.to_string())])
                .send()
                .await;
            match response {
                Ok(response) if response.status().is_success() => {
                    match response.json::<serde_json::Value>().await {
                        Ok(body) => parse_appdetails_cover(&body, app_id),
                        Err(err) => {
                            tracing::warn!("steam appdetails parse failed app={app_id}: {err}");
                            None
                        }
                    }
                }
                Ok(response) => {
                    tracing::warn!("steam appdetails status {} app={app_id}", response.status());
                    None
                }
                Err(err) => {
                    tracing::warn!("steam appdetails request failed app={app_id}: {err}");
                    None
                }
            }
        };
        let mut cache = APPDETAILS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        super::write_art_cache_swr(
            &mut cache,
            app_id,
            found,
            super::ART_POSITIVE_TTL,
            Instant::now(),
        )
    }

    /// Last-resort Steam Store `header.jpg` check when both `IStoreBrowseService`
    /// and `appdetails` fail or rate-limit. Only returns URLs verified with HTTP 2xx.
    pub(crate) async fn steam_header_fallback(app_id: u32) -> Option<String> {
        let candidate = format!(
            "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/{app_id}/header.jpg"
        );
        let client = art_client();
        let ok = client
            .head(&candidate)
            .timeout(ART_TIMEOUT)
            .header(reqwest::header::USER_AGENT, ART_USER_AGENT)
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false);
        if ok {
            let mut cache = APPDETAILS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            super::write_art_cache_swr(
                &mut cache,
                app_id,
                Some(candidate.clone()),
                super::ART_POSITIVE_TTL,
                Instant::now(),
            )
        } else {
            None
        }
    }

    /// Steam Store vertical capsule / verified header cover art. Cached with SWR;
    /// refresh errors never wipe a previously valid cover.
    pub async fn game_art(name: &str, steam_app_id: Option<u32>) -> Option<String> {
        if let Some(url) = builtin_cover(name) {
            return Some(url.to_string());
        }
        if let Some(id) = steam_app_id.or_else(|| super::known_steam_app_id_by_name(name)) {
            return super::resolve_steam_cover(id).await;
        }
        let term = name.trim();
        if term.is_empty() {
            return None;
        }
        let key = format!("game|{}", term.to_lowercase());
        {
            let cache = ART_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let (cached, needs_refresh) = super::read_art_cache_swr(
                &cache,
                &key,
                super::ART_POSITIVE_TTL,
                super::ART_NEGATIVE_TTL,
                Instant::now(),
            );
            if !needs_refresh {
                return cached;
            }
        }

        let mut found: Option<String> = None;
        let mut store_id: Option<u64> = None;
        let mut tiny_fallback: Option<String> = None;
        {
            let client = art_client();
            let response = client
                .get("https://store.steampowered.com/api/storesearch/")
                .timeout(ART_TIMEOUT)
                .header(reqwest::header::USER_AGENT, ART_USER_AGENT)
                .query(&[("term", term), ("l", "english"), ("cc", "US")])
                .send()
                .await;
            if let Ok(response) = response {
                if let Ok(body) = response.json::<serde_json::Value>().await {
                    let wanted = super::normalize_game_name(term);
                    let wanted_prefix = format!("{wanted} ");
                    if let Some(items) = body.get("items").and_then(|v| v.as_array()) {
                        let mut prefix_match: Option<(u64, Option<String>)> = None;
                        for item in items {
                            let candidate =
                                item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                            let norm = super::normalize_game_name(candidate);
                            let id = item.get("id").and_then(|v| v.as_u64());
                            let tiny = item
                                .get("tiny_image")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty())
                                .map(str::to_string);
                            if norm == wanted {
                                store_id = id;
                                tiny_fallback = tiny;
                                if store_id.is_some() {
                                    break;
                                }
                            } else if prefix_match.is_none()
                                && norm.starts_with(&wanted_prefix)
                                && id.is_some()
                            {
                                prefix_match = Some((id.unwrap(), tiny));
                            }
                        }
                        if store_id.is_none() {
                            if let Some((id, tiny)) = prefix_match {
                                store_id = Some(id);
                                tiny_fallback = tiny;
                            }
                        }
                    }
                }
            }
        }

        if let Some(id) = store_id {
            found = super::resolve_steam_cover(id as u32).await.or(tiny_fallback);
        }

        let mut cache = ART_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        super::write_art_cache_swr(
            &mut cache,
            key,
            found,
            super::ART_POSITIVE_TTL,
            Instant::now(),
        )
    }

    /// iTunes Search API cover art, 600x600. Cached with SWR; refresh errors
    /// preserve any previously valid cover.
    pub async fn album_art(artist: &str, title: &str) -> Option<String> {
        let term = format!("{artist} {title}").trim().to_string();
        if term.is_empty() {
            return None;
        }
        let key = format!("{artist}|{title}");
        {
            let cache = ART_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let (cached, needs_refresh) = super::read_art_cache_swr(
                &cache,
                &key,
                super::ART_POSITIVE_TTL,
                super::ART_NEGATIVE_TTL,
                Instant::now(),
            );
            if !needs_refresh {
                return cached;
            }
        }

        let mut found: Option<String> = None;
        {
            let client = art_client();
            let response = client
                .get("https://itunes.apple.com/search")
                .timeout(ART_TIMEOUT)
                .header(reqwest::header::USER_AGENT, ART_USER_AGENT)
                .query(&[("term", term.as_str()), ("limit", "1"), ("entity", "song")])
                .send()
                .await;
            if let Ok(response) = response {
                if let Ok(body) = response.json::<serde_json::Value>().await {
                    found = body
                        .pointer("/results/0/artworkUrl100")
                        .and_then(|value| value.as_str())
                        .map(|url| url.replace("100x100bb", "600x600bb"));
                }
            }
        }

        let mut cache = ART_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        super::write_art_cache_swr(
            &mut cache,
            key,
            found,
            super::ART_POSITIVE_TTL,
            Instant::now(),
        )
    }

    fn fresh_steam_cover_status(app_id: u32) -> (Option<String>, bool) {
        let now = Instant::now();
        let (cap_val, cap_refresh) = {
            let cache = CAPSULE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            super::read_art_cache_swr(
                &cache,
                &app_id,
                super::ART_POSITIVE_TTL,
                super::ART_NEGATIVE_TTL,
                now,
            )
        };
        if cap_val.is_some() {
            return (cap_val, cap_refresh);
        }
        let (app_val, app_refresh) = {
            let cache = APPDETAILS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            super::read_art_cache_swr(
                &cache,
                &app_id,
                super::ART_POSITIVE_TTL,
                super::ART_NEGATIVE_TTL,
                now,
            )
        };
        if app_val.is_some() {
            return (app_val, app_refresh);
        }
        (None, cap_refresh || app_refresh)
    }

    pub(super) fn cached_game_art(name: &str, steam_app_id: Option<u32>) -> (Option<String>, bool) {
        if let Some(url) = builtin_cover(name) {
            return (Some(url.to_string()), false);
        }
        if let Some(id) = steam_app_id.or_else(|| super::known_steam_app_id_by_name(name)) {
            return fresh_steam_cover_status(id);
        }
        let term = name.trim();
        if term.is_empty() {
            return (None, false);
        }
        let key = format!("game|{}", term.to_lowercase());
        let cache = ART_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        super::read_art_cache_swr(
            &cache,
            &key,
            super::ART_POSITIVE_TTL,
            super::ART_NEGATIVE_TTL,
            Instant::now(),
        )
    }

    pub(super) fn cached_album_art(artist: &str, title: &str) -> (Option<String>, bool) {
        let term = format!("{artist} {title}").trim().to_string();
        if term.is_empty() {
            return (None, false);
        }
        let key = format!("{artist}|{title}");
        let cache = ART_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        super::read_art_cache_swr(
            &cache,
            &key,
            super::ART_POSITIVE_TTL,
            super::ART_NEGATIVE_TTL,
            Instant::now(),
        )
    }
}

fn activity_signature(activity: Option<&LocalActivity>) -> Option<String> {
    let act = activity?;
    Some(format!(
        "{}|{}|{}|{}",
        act.kind,
        act.name,
        act.detail.as_deref().unwrap_or(""),
        act.image_url.as_deref().unwrap_or(""),
    ))
}

fn activities_signature(live: &LocalActivities) -> Option<String> {
    if live.is_empty() {
        return None;
    }
    Some(format!(
        "{}||{}",
        activity_signature(live.game.as_ref()).unwrap_or_default(),
        activity_signature(live.music.as_ref()).unwrap_or_default(),
    ))
}

fn emit_local_activities(app: &tauri::AppHandle, live: &LocalActivities) {
    if let Ok(payload) = serde_json::to_value(live) {
        let _ = app.emit("veilanon:local-activity-tick", payload);
    }
}

pub(crate) fn build_presence_activity_payload(
    user_id: &str,
    live: &LocalActivities,
    summary: &activity_history::ActivitySummary,
    is_public: bool,
) -> serde_json::Value {
    let published_summary = if is_public {
        summary.clone()
    } else {
        activity_history::ActivitySummary::default()
    };
    let activity_val = if is_public {
        live.primary()
            .and_then(|a| serde_json::to_value(a).ok())
            .unwrap_or(serde_json::Value::Null)
    } else {
        serde_json::Value::Null
    };
    let game_val = if is_public {
        live.game
            .as_ref()
            .and_then(|a| serde_json::to_value(a).ok())
            .unwrap_or(serde_json::Value::Null)
    } else {
        serde_json::Value::Null
    };
    let music_val = if is_public {
        live.music
            .as_ref()
            .and_then(|a| serde_json::to_value(a).ok())
            .unwrap_or(serde_json::Value::Null)
    } else {
        serde_json::Value::Null
    };
    serde_json::json!({
        "type": "presence_activity",
        "user_id": user_id,
        "is_public": is_public,
        "activity": activity_val,
        "game": game_val,
        "music": music_val,
        "summary": published_summary,
    })
}

#[cfg(target_os = "windows")]
fn spawn_artwork_prefetch(game: Option<&LocalActivity>, music: Option<&LocalActivity>, need_game_art: bool, need_music_art: bool) {
    if need_game_art {
        if let Some(g) = game {
            let prefetch_key = format!(
                "game|{}|{}",
                g.name.trim().to_lowercase(),
                g.app_id.as_deref().unwrap_or("")
            );
            let inserted = ART_PREFETCH_IN_FLIGHT
                .lock()
                .map(|mut set| set.insert(prefetch_key.clone()))
                .unwrap_or(false);
            if inserted {
                let name = g.name.clone();
                let app_id = g.app_id.as_deref().and_then(|v| v.parse::<u32>().ok());
                tauri::async_runtime::spawn(async move {
                    let _ = windows_sources::game_art(&name, app_id).await;
                    if let Ok(mut set) = ART_PREFETCH_IN_FLIGHT.lock() {
                        set.remove(&prefetch_key);
                    }
                });
            }
        }
    }
    if need_music_art {
        if let Some(m) = music {
            if let Some(detail) = m.detail.as_ref() {
                let prefetch_key = format!(
                    "music|{}|{}",
                    detail.trim().to_lowercase(),
                    m.name.trim().to_lowercase()
                );
                let inserted = ART_PREFETCH_IN_FLIGHT
                    .lock()
                    .map(|mut set| set.insert(prefetch_key.clone()))
                    .unwrap_or(false);
                if inserted {
                    let artist = detail.clone();
                    let title = m.name.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = windows_sources::album_art(&artist, &title).await;
                        if let Ok(mut set) = ART_PREFETCH_IN_FLIGHT.lock() {
                            set.remove(&prefetch_key);
                        }
                    });
                }
            }
        }
    }
}

async fn detect_local_activities() -> (Option<LocalActivity>, Option<LocalActivity>) {
    #[cfg(target_os = "windows")]
    {
        // Share ONE EnumWindows snapshot across game detection and SMTC music detection.
        let titles_by_pid = tauri::async_runtime::spawn_blocking(windows_sources::window_titles_by_pid)
            .await
            .unwrap_or_default();
        let flat_titles: Vec<String> = titles_by_pid.values().flatten().cloned().collect();
        let (game_res, music_res) = tokio::join!(
            tauri::async_runtime::spawn_blocking(move || windows_sources::detect_game_with_titles(titles_by_pid)),
            tauri::async_runtime::spawn_blocking(move || windows_sources::detect_music_with_titles(flat_titles)),
        );

        let mut need_game_art = false;
        let mut game = game_res.ok().flatten();
        if let Some(ref mut g) = game {
            let legacy_guess = g
                .image_url
                .as_deref()
                .map(|url| url.contains("/library_600x900.jpg"))
                .unwrap_or(false);
            if g.image_url.is_none() || legacy_guess {
                let app_id = g.app_id.as_deref().and_then(|v| v.parse::<u32>().ok());
                let (cached_url, missing) = windows_sources::cached_game_art(&g.name, app_id);
                g.image_url = cached_url;
                need_game_art = missing;
            }
        }

        let mut need_music_art = false;
        let mut music = music_res.ok().flatten();
        if let Some(ref mut m) = music {
            if let Some(detail) = m.detail.clone() {
                let (cached_url, missing) = windows_sources::cached_album_art(&detail, &m.name);
                m.image_url = cached_url;
                need_music_art = missing;
            }
        }

        if need_game_art || need_music_art {
            spawn_artwork_prefetch(game.as_ref(), music.as_ref(), need_game_art, need_music_art);
        }

        (game, music)
    }
    #[cfg(not(target_os = "windows"))]
    {
        (None, None)
    }
}

async fn apply_flush_actions(state: &AppState, actions: Vec<HistoryFlushAction>) {
    let mut changed = false;
    let mut add_game_secs: i64 = 0;
    let mut add_music_secs: i64 = 0;
    let mut any_session_ended = false;

    for action in actions {
        match action {
            HistoryFlushAction::Game {
                name,
                seconds,
                cover_url,
                app_id,
                session_ended,
            } => {
                if let Ok(true) = activity_history::record_game_activity_inner(
                    state, &name, seconds, cover_url, app_id, 1, false,
                )
                .await
                {
                    changed = true;
                    add_game_secs = add_game_secs.saturating_add(seconds as i64);
                    if session_ended {
                        any_session_ended = true;
                    }
                }
            }
            HistoryFlushAction::Track {
                title,
                artist,
                art_url,
                seconds,
                increment_play_count,
                session_ended,
            } => {
                if increment_play_count {
                    if let Ok(true) = activity_history::record_track_activity_inner(
                        state, &title, &artist, art_url, seconds, 1, false,
                    )
                    .await
                    {
                        changed = true;
                    }
                }
                if !title.trim().is_empty() && seconds > 0 {
                    add_music_secs = add_music_secs.saturating_add(seconds as i64);
                    if session_ended {
                        any_session_ended = true;
                    }
                }
            }
        }
    }
    if changed {
        activity_history::sync_activity_summary_inner(state).await;
    }

    if add_game_secs > 0 || add_music_secs > 0 || any_session_ended {
        if let Some(identity) = state.get_or_restore_identity().await {
            let (prev_game, prev_music, show_badges, next_game, next_music, next_games_cnt, next_artists_cnt) = {
                let db = state.db.read().await;
                let (pg, pm, show) = db.get_local_activity_badges(&identity.id).unwrap_or((0, 0, true));
                let (ng, nm) = db
                    .add_local_activity_seconds(&identity.id, add_game_secs, add_music_secs)
                    .unwrap_or((pg + add_game_secs, pm + add_music_secs));
                let (ug, ua) = db
                    .sync_local_discovery_counts(&identity.id)
                    .unwrap_or((identity.unique_games_count, identity.unique_artists_count));
                (pg, pm, show, ng, nm, ug, ua)
            };
            {
                let mut guard = state.identity.write().await;
                if let Some(id_mut) = guard.as_mut() {
                    if id_mut.id == identity.id {
                        id_mut.total_game_seconds = next_game;
                        id_mut.total_music_seconds = next_music;
                        id_mut.unique_games_count = next_games_cnt;
                        id_mut.unique_artists_count = next_artists_cnt;
                    }
                }
            }
            let _ = state.app.emit(
                "veilanon:activity-badges-updated",
                serde_json::json!({
                    "userId": identity.id.to_string(),
                    "totalGameSeconds": next_game,
                    "totalMusicSeconds": next_music,
                    "showActivityBadges": show_badges,
                    "uniqueGamesCount": next_games_cnt,
                    "uniqueArtistsCount": next_artists_cnt,
                }),
            );
            let last_sync = LAST_BADGE_SYNC.lock().ok().and_then(|g| *g);
            let (last_g, last_m, elapsed) = match last_sync {
                Some((g, m, at)) => (g, m, Some(at.elapsed())),
                None => (prev_game, prev_music, None),
            };
            if should_sync_badge_totals(
                prev_game,
                prev_music,
                next_game,
                next_music,
                any_session_ended,
                last_g,
                last_m,
                elapsed,
            ) {
                let _ = sync_user_activity_badges_remote(
                    state,
                    &identity.id,
                    next_game,
                    next_music,
                    next_games_cnt,
                    next_artists_cnt,
                )
                .await;
            }
        }
    }
}

async fn broadcast_presence_activity_now(
    state: &AppState,
    user_id: &str,
    live: &LocalActivities,
    is_public: bool,
) -> activity_history::ActivitySummary {
    let summary = {
        let db = state.db.read().await;
        activity_history::summary_snapshot(&db)
    };
    let payload = build_presence_activity_payload(user_id, live, &summary, is_public);
    let realtime = state.network.read().await.realtime.clone();
    realtime.broadcast(payload);
    summary
}

async fn publish_activity_snapshot(
    state: &AppState,
    user_id: &str,
    live: &LocalActivities,
    is_public: bool,
) {
    let summary = broadcast_presence_activity_now(state, user_id, live, is_public).await;
    persist_activity_summary(state, user_id, &summary, is_public).await;
}

async fn run_engine_tick(state: &AppState, force_broadcast: bool) {
    let _op_guard = ENGINE_OP_LOCK.lock().await;

    let Some(identity) = state.get_or_restore_identity().await else {
        let had_live = {
            let mut st = ENGINE_STATE.lock().unwrap_or_else(|e| e.into_inner());
            let was_live = !st.current_live.is_empty();
            st.tracker = SessionTracker::default();
            st.current_live = LocalActivities::default();
            st.last_live_sig = None;
            st.last_remote_live = LocalActivities::default();
            st.last_remote_sig = None;
            st.last_broadcast_at = None;
            st.clear_broadcasts_remaining = 0;
            st.merged_user_id = None;
            st.last_merge_attempt_at = None;
            st.initialized = false;
            was_live
        };
        if had_live {
            emit_local_activities(&state.app, &LocalActivities::default());
        }
        return;
    };

    let uid = identity.id.to_string();
    let needs_login_merge = {
        let st = ENGINE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        should_attempt_login_merge(
            st.merged_user_id.as_deref(),
            &uid,
            st.last_merge_attempt_at,
            Instant::now(),
        )
    };
    if needs_login_merge {
        let merge_ok = activity_history::sync_remote_merge_on_login(state, &uid).await;
        let mut st = ENGINE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        st.last_merge_attempt_at = Some(Instant::now());
        if merge_ok {
            st.merged_user_id = Some(uid.clone());
        }
    }

    let is_public = state.settings.read().await.show_activity;
    if !is_public {
        let now = Instant::now();
        let (flushes, changed) = {
            let mut st = ENGINE_STATE.lock().unwrap_or_else(|e| e.into_inner());
            let flushes = st.tracker.flush_all(now);
            let was_live = !st.current_live.is_empty();
            st.current_live = LocalActivities::default();
            let changed = was_live || force_broadcast;
            st.last_live_sig = None;
            st.last_remote_live = LocalActivities::default();
            st.last_remote_sig = None;
            st.last_broadcast_at = Some(now);
            st.clear_broadcasts_remaining = 0;
            st.initialized = true;
            (flushes, changed)
        };
        if changed {
            emit_local_activities(&state.app, &LocalActivities::default());
        }
        let summary = broadcast_presence_activity_now(state, &uid, &LocalActivities::default(), false).await;
        apply_flush_actions(state, flushes).await;
        persist_activity_summary(state, &uid, &summary, false).await;
        return;
    }

    let presence_status = state.current_presence.read().await.clone();
    let hidden_by_presence = presence_status == "invisible" || presence_status == "offline";

    let (game, music) = detect_local_activities().await;
    let now = Instant::now();
    let live = LocalActivities { game, music };
    let next_sig = activities_signature(&live);
    let broadcast_live = if hidden_by_presence {
        LocalActivities::default()
    } else {
        live.clone()
    };
    let next_remote_sig = activities_signature(&broadcast_live);

    let (flushes, local_changed, should_broadcast) = {
        let mut st = ENGINE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let flushes = st.tracker.tick(live.game.as_ref(), live.music.as_ref(), now);
        let local_changed = st.last_live_sig != next_sig;
        let any_slot_cleared = (st.last_remote_live.game.is_some() && broadcast_live.game.is_none())
            || (st.last_remote_live.music.is_some() && broadcast_live.music.is_none());
        let prev_remote_sig = st.last_remote_sig.clone();
        let mut clear_rem = st.clear_broadcasts_remaining;
        let (_remote_changed, should_broadcast) = decide_broadcast_action(
            prev_remote_sig.as_deref(),
            next_remote_sig.as_deref(),
            broadcast_live.is_empty(),
            any_slot_cleared,
            st.last_broadcast_at,
            &mut clear_rem,
            force_broadcast && !hidden_by_presence,
            now,
        );
        st.clear_broadcasts_remaining = clear_rem;
        st.current_live = live.clone();
        st.last_live_sig = next_sig;
        st.last_remote_live = broadcast_live.clone();
        st.last_remote_sig = next_remote_sig;
        st.initialized = true;
        if should_broadcast {
            st.last_broadcast_at = Some(now);
        }
        (flushes, local_changed, should_broadcast)
    };

    if local_changed || force_broadcast {
        emit_local_activities(&state.app, &live);
    }
    let broadcasted_summary = if should_broadcast {
        Some(broadcast_presence_activity_now(state, &uid, &broadcast_live, true).await)
    } else {
        None
    };

    apply_flush_actions(state, flushes).await;

    if let Some(summary) = broadcasted_summary {
        persist_activity_summary(state, &uid, &summary, true).await;
    }
}

/// Clear in-memory activity engine state/caches and wipe remote Supabase
/// activity summary, badge totals, and live presence after an explicit user
/// deletion (`clear_all_activity_history`).
pub(crate) async fn clear_live_and_remote_activity(state: &AppState) -> (bool, Option<String>) {
    let _op_guard = ENGINE_OP_LOCK.lock().await;
    let now = Instant::now();
    {
        let mut st = ENGINE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        st.tracker = Default::default();
        st.current_live = LocalActivities::default();
        st.last_live_sig = None;
        st.last_remote_live = LocalActivities::default();
        st.last_remote_sig = None;
        st.last_broadcast_at = Some(now);
        st.clear_broadcasts_remaining = 0;
    }
    clear_activity_caches();
    emit_local_activities(&state.app, &LocalActivities::default());
    let _ = state.app.emit(
        "veilanon:activity-history-updated",
        serde_json::json!({ "cleared": true }),
    );

    if !config::configured("VEILANON_SUPABASE_URL") {
        return (true, None);
    }
    let Some(identity) = state.get_or_restore_identity().await else {
        return (true, None);
    };

    let uid = identity.id.to_string();
    let is_public = state.settings.read().await.show_activity;
    let empty_summary = activity_history::ActivitySummary::default();

    let _ = broadcast_presence_activity_now(state, &uid, &LocalActivities::default(), is_public).await;

    super::auth::ensure_supabase_session(state).await;
    let payload = summary_sync_payload(&uid, &empty_summary, is_public);
    let mut summary_res = {
        let api = state.network.read().await.api_snapshot();
        api.upsert("activity_summaries", &payload, "user_id").await
    };
    if matches!(summary_res, Err(VeilError::Unauthenticated | VeilError::PermissionDenied))
        && super::auth::force_refresh_supabase_session(state).await
    {
        let api = state.network.read().await.api_snapshot();
        summary_res = api.upsert("activity_summaries", &payload, "user_id").await;
    }

    let badges_ok = sync_user_activity_badges_remote(state, &identity.id, 0, 0, 0, 0).await;

    match (summary_res, badges_ok) {
        (Ok(()), true) => (true, None),
        (Err(e), _) => (false, Some(format!("Uzak aktivite özeti temizlenemedi: {e}"))),
        (Ok(()), false) => (
            false,
            Some("Uzak rozet sayaçları sıfırlanamadı (çevrimdışı veya ağ hatası).".to_string()),
        ),
    }
}

/// Handle live `show_activity` privacy toggles immediately from `update_settings`.
pub(crate) async fn handle_show_activity_changed(state: &AppState, show_activity: bool) {
    if show_activity {
        run_engine_tick(state, true).await;
        return;
    }
    let _op_guard = ENGINE_OP_LOCK.lock().await;
    let now = Instant::now();
    let flushes = {
        let mut st = ENGINE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let f = st.tracker.flush_all(now);
        st.current_live = LocalActivities::default();
        st.last_live_sig = None;
        st.last_remote_live = LocalActivities::default();
        st.last_remote_sig = None;
        st.last_broadcast_at = Some(now);
        st.clear_broadcasts_remaining = 0;
        f
    };
    emit_local_activities(&state.app, &LocalActivities::default());
    if let Some(identity) = state.get_or_restore_identity().await {
        let uid = identity.id.to_string();
        let summary = broadcast_presence_activity_now(state, &uid, &LocalActivities::default(), false).await;
        apply_flush_actions(state, flushes).await;
        persist_activity_summary(state, &uid, &summary, false).await;
    } else {
        apply_flush_actions(state, flushes).await;
    }
}

/// Immediately re-publish presence and current live activity when realtime
/// connects or recovers from a WebSocket drop.
pub(crate) async fn handle_realtime_reconnected(state: &AppState) {
    let Some(identity) = state.get_or_restore_identity().await else {
        return;
    };
    let status = state.current_presence.read().await.clone();
    let hidden_by_presence = status == "invisible" || status == "offline";
    if !hidden_by_presence {
        let _ = super::social::broadcast_presence_inner(state, &status, false).await;
    }
    let is_public = state.settings.read().await.show_activity;
    let live = {
        let st = ENGINE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if is_public && !hidden_by_presence {
            st.current_live.clone()
        } else {
            LocalActivities::default()
        }
    };
    publish_activity_snapshot(state, &identity.id.to_string(), &live, is_public).await;
}

/// Deterministically flush accumulated game/music time to SQLite + Supabase
/// on tray quit or account sign-out.
pub(crate) async fn flush_and_shutdown(state: &AppState) {
    let _op_guard = ENGINE_OP_LOCK.lock().await;
    let now = Instant::now();
    let flushes = {
        let mut st = ENGINE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let f = st.tracker.flush_all(now);
        st.current_live = LocalActivities::default();
        st.last_live_sig = None;
        st.last_remote_live = LocalActivities::default();
        st.last_remote_sig = None;
        st.last_broadcast_at = None;
        st.clear_broadcasts_remaining = 0;
        st.merged_user_id = None;
        st.last_merge_attempt_at = None;
        st.initialized = false;
        f
    };

    if let Some(identity) = state.get_or_restore_identity().await {
        apply_flush_actions(state, flushes).await;
        let is_public = state.settings.read().await.show_activity;
        publish_activity_snapshot(
            state,
            &identity.id.to_string(),
            &LocalActivities::default(),
            is_public,
        )
        .await;
    }
    emit_local_activities(&state.app, &LocalActivities::default());
}

/// Background ActivityEngine loop. Owns detection, playtime tracking, SQLite
/// checkpoints, and Supabase / Realtime publishing completely independently of WebView2.
pub(crate) fn spawn_activity_watcher(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let mut interval = tokio::time::interval(Duration::from_secs(TICK_INTERVAL_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            let Some(state) = app.try_state::<AppState>() else {
                continue;
            };
            run_engine_tick(state.inner(), false).await;
        }
    });
}

/// Current primary local rich presence. Reads from the Rust ActivityEngine snapshot
/// when active (or runs one immediate scan if called before the first engine tick).
#[tauri::command]
pub async fn get_local_activity(state: State<'_, AppState>) -> Result<Option<LocalActivity>, VeilError> {
    if !state.settings.read().await.show_activity {
        return Ok(None);
    }
    {
        let st = ENGINE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if st.initialized {
            return Ok(st.current_live.primary());
        }
    }
    let (game, music) = detect_local_activities().await;
    Ok(game.or(music))
}

/// Current paired local rich presence (`{ game, music }`) so callers can render
/// simultaneous game + music statuses without one shadowing the other.
#[tauri::command]
pub async fn get_local_activities(state: State<'_, AppState>) -> Result<LocalActivities, VeilError> {
    if !state.settings.read().await.show_activity {
        return Ok(LocalActivities::default());
    }
    {
        let st = ENGINE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if st.initialized {
            return Ok(st.current_live.clone());
        }
    }
    let (game, music) = detect_local_activities().await;
    Ok(LocalActivities { game, music })
}

/// Tıklanan kullanıcı/aktivite kartı için oyun kapağı veya albüm görseli çözer.
#[tauri::command]
pub async fn get_activity_artwork(
    kind: String,
    name: String,
    detail: Option<String>,
) -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        if kind == "listening" {
            let artist = detail.unwrap_or_default();
            return windows_sources::album_art(&artist, &name).await;
        }
        return windows_sources::game_art(&name, None).await;
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (kind, name, detail);
        None
    }
}

/// One post-auth sync so an existing local history becomes visible to peers
/// without waiting for the next game/music session to start.
#[tauri::command]
pub async fn sync_activity_summary(state: State<'_, AppState>) -> Result<(), String> {
    let Some(identity) = state.get_or_restore_identity().await else {
        return Ok(());
    };
    let _ = activity_history::sync_remote_merge_on_login(state.inner(), &identity.id.to_string()).await;
    Ok(())
}

/// Mirror the local activity to peers over the existing realtime broadcast
/// channel (`presence_activity`, same topic as typing/voice presence).
#[tauri::command]
pub async fn broadcast_activity(
    activity: Option<LocalActivity>,
    state: State<'_, AppState>,
) -> Result<(), VeilError> {
    let Some(identity) = state.get_or_restore_identity().await else {
        return Ok(());
    };
    let is_public = state.settings.read().await.show_activity;
    let live = LocalActivities::from_single(activity);
    publish_activity_snapshot(state.inner(), &identity.id.to_string(), &live, is_public).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steam_install_path_uses_steamapps_common() {
        assert_eq!(
            steam_install_path(r"D:\SteamLibrary\", "How to Fish"),
            r"d:\steamlibrary\steamapps\common\how to fish"
        );
        assert_eq!(
            steam_install_path(r"C:/Program Files (x86)/Steam", "Counter-Strike Global Offensive"),
            r"c:\program files (x86)\steam\steamapps\common\counter-strike global offensive"
        );
    }

    #[test]
    fn steam_exact_match_rejects_spin_off() {
        assert_ne!(
            normalize_game_name("League of Legends"),
            normalize_game_name("CONVERGENCE: A League of Legends Story")
        );
        assert_eq!(normalize_game_name("VALORANT™"), "valorant");
    }

    #[test]
    fn riot_and_minecraft_launchers_are_excluded() {
        for exe in ["riotclientservices.exe", "vgc.exe", "vgtray.exe", "prismlauncher.exe", "tlauncher.exe"] {
            assert!(NOT_GAMES.contains(&exe), "{exe} missing from NOT_GAMES");
        }
        assert!(GAMES.iter().any(|(exe, name, _)| *exe == "leagueclientux.exe" && *name == "League of Legends"));
        assert_eq!(known_steam_app_id_by_name("Overwatch 2"), Some(2357570));
    }

    #[test]
    fn back_4_blood_executables_and_compact_name_resolve_to_steam_appid() {
        for exe in ["back4blood.exe", "back4blood-win64-shipping.exe"] {
            assert!(GAMES.iter().any(|(mapped_exe, name, app_id)| {
                *mapped_exe == exe && *name == "Back 4 Blood" && *app_id == Some(924970)
            }));
        }
        assert_eq!(known_steam_app_id_by_name("Back 4 Blood"), Some(924970));
        assert_eq!(known_steam_app_id_by_name("back4blood"), Some(924970));
    }

    #[test]
    fn parses_epic_manifest_launch_executable() {
        let json = r#"{"DisplayName":"Fortnite","InstallLocation":"C:\\Games\\Fortnite","LaunchExecutable":"FortniteGame\\Binaries\\Win64\\FortniteClient-Win64-Shipping.exe"}"#;
        assert_eq!(
            parse_epic_manifest(json),
            Some((
                "Fortnite".into(),
                "c:\\games\\fortnite".into(),
                "FortniteGame\\Binaries\\Win64\\FortniteClient-Win64-Shipping.exe".into()
            ))
        );
    }

    #[test]
    fn local_activity_serializes_camel_case() {
        let activity = LocalActivity {
            kind: "listening".into(),
            name: "Şarkı".into(),
            detail: Some("Sanatçı".into()),
            image_url: None,
            app_id: None,
            started_at: Some(1),
        };
        let json = serde_json::to_value(&activity).unwrap();
        assert_eq!(json["kind"], "listening");
        assert_eq!(json["name"], "Şarkı");
        assert_eq!(json["detail"], "Sanatçı");
        assert!(json["imageUrl"].is_null());
        assert_eq!(json["startedAt"], 1);
    }

    #[test]
    fn activity_sync_dedupes_and_writes_changed_summaries_immediately() {
        let summary = activity_history::ActivitySummary::default();
        let hash = summary_hash(&summary);
        let now = Instant::now();
        assert!(!should_sync_summary(
            Some(&(hash.clone(), true, now - Duration::from_secs(20))),
            &hash,
            true,
            now
        ));
        assert!(should_sync_summary(
            Some(&(hash.clone(), true, now - Duration::from_secs(20))),
            "changed",
            true,
            now
        ));
        assert!(should_sync_summary(
            Some(&("same".into(), true, now)),
            "same",
            false,
            now
        ));
    }

    #[test]
    fn privacy_payload_is_empty_and_private() {
        let summary = activity_history::ActivitySummary::default();
        let payload = summary_sync_payload("user-1", &summary, false);
        assert_eq!(payload["is_public"], false);
        assert_eq!(payload["summary"], serde_json::json!({}));
    }

    #[test]
    fn privacy_patch_payload_sets_private_without_wiping_summary() {
        let patch = summary_privacy_patch_payload();
        let obj = patch.as_object().expect("patch must be JSON object");
        assert_eq!(obj.get("is_public"), Some(&serde_json::json!(false)));
        assert!(!obj.contains_key("summary"), "privacy PATCH must not overwrite remote summary");
        assert!(obj.contains_key("updated_at"));
    }

    #[test]
    fn empty_summary_persist_is_skipped_before_login_merge_completes() {
        assert!(should_skip_empty_summary_persist(true, true, None, "u1"));
        assert!(should_skip_empty_summary_persist(true, true, Some("u2"), "u1"));
        assert!(!should_skip_empty_summary_persist(true, true, Some("u1"), "u1"));
        assert!(!should_skip_empty_summary_persist(false, true, None, "u1"));
        assert!(!should_skip_empty_summary_persist(true, false, None, "u1"));
    }

    #[test]
    fn session_tracker_accumulates_checkpoints_flushes_on_end_and_tracks_music_independently() {
        let mut tracker = SessionTracker::default();
        let t0 = Instant::now();
        let game = LocalActivity {
            kind: "playing".into(),
            name: "Minecraft".into(),
            detail: Some("Sürüm 1.21.4".into()),
            image_url: Some("/game-covers/minecraft.svg".into()),
            app_id: None,
            started_at: Some(100),
        };
        let track = LocalActivity {
            kind: "listening".into(),
            name: "Midnight Remix".into(),
            detail: Some("Artist".into()),
            image_url: Some("https://cdn/art.jpg".into()),
            app_id: None,
            started_at: Some(100),
        };

        assert!(tracker.tick(Some(&game), Some(&track), t0).is_empty());

        // +15s: track meets 15s threshold (recorded once with play_count=true), game not yet at 60s.
        let t15 = t0 + Duration::from_secs(15);
        let a15 = tracker.tick(Some(&game), Some(&track), t15);
        assert_eq!(
            a15,
            vec![HistoryFlushAction::Track {
                title: "Midnight Remix".into(),
                artist: "Artist".into(),
                art_url: Some("https://cdn/art.jpg".into()),
                seconds: 15,
                increment_play_count: true,
                session_ended: false,
            }]
        );

        // +60s from t0: game hits 60s checkpoint; continuous same track hasn't reached next +60s yet.
        let t60 = t0 + Duration::from_secs(60);
        let a60 = tracker.tick(Some(&game), Some(&track), t60);
        assert_eq!(
            a60,
            vec![HistoryFlushAction::Game {
                name: "Minecraft".into(),
                seconds: 60,
                cover_url: Some("/game-covers/minecraft.svg".into()),
                app_id: None,
                session_ended: false,
            }]
        );

        // +75s from t0 (+60s since 15s): music hits 60s checkpoint WITHOUT incrementing play_count again.
        let t75 = t0 + Duration::from_secs(75);
        let a75 = tracker.tick(Some(&game), Some(&track), t75);
        assert_eq!(
            a75,
            vec![HistoryFlushAction::Track {
                title: "Midnight Remix".into(),
                artist: "Artist".into(),
                art_url: Some("https://cdn/art.jpg".into()),
                seconds: 60,
                increment_play_count: false,
                session_ended: false,
            }]
        );

        // +95s: app shuts down -> remaining 35s of game and remaining 20s of track flush with session_ended=true.
        let t95 = t0 + Duration::from_secs(95);
        let flush = tracker.flush_all(t95);
        assert_eq!(
            flush,
            vec![
                HistoryFlushAction::Game {
                    name: "Minecraft".into(),
                    seconds: 35,
                    cover_url: Some("/game-covers/minecraft.svg".into()),
                    app_id: None,
                    session_ended: true,
                },
                HistoryFlushAction::Track {
                    title: "Midnight Remix".into(),
                    artist: "Artist".into(),
                    art_url: Some("https://cdn/art.jpg".into()),
                    seconds: 20,
                    increment_play_count: false,
                    session_ended: true,
                },
            ]
        );
    }

    #[test]
    fn sparse_badge_sync_gates_regular_checkpoints_until_tier_end_or_interval() {
        let five_h = 5 * 3600;
        // Normal 60s checkpoint after 2 minutes -> DO NOT spam Supabase users table.
        assert!(!should_sync_badge_totals(
            60,
            0,
            120,
            0,
            false,
            60,
            0,
            Some(Duration::from_secs(120)),
        ));
        // Crossing 5h tier -> sync immediately.
        assert!(should_sync_badge_totals(
            five_h - 30,
            0,
            five_h + 30,
            0,
            false,
            five_h - 30,
            0,
            Some(Duration::from_secs(60)),
        ));
        // Session ended with new seconds -> sync immediately.
        assert!(should_sync_badge_totals(
            100,
            0,
            160,
            0,
            true,
            100,
            0,
            Some(Duration::from_secs(60)),
        ));
        // >= 15 min elapsed AND >= 300s accrued -> sync.
        assert!(should_sync_badge_totals(
            1000,
            0,
            1360,
            0,
            false,
            1000,
            0,
            Some(Duration::from_secs(16 * 60)),
        ));
        // >= 15 min elapsed BUT < 300s accrued -> skip.
        assert!(!should_sync_badge_totals(
            1000,
            0,
            1180,
            0,
            false,
            1000,
            0,
            Some(Duration::from_secs(16 * 60)),
        ));
    }

    #[cfg(target_os = "windows")]
    mod win_tests {
        use std::collections::HashMap;
        use super::super::windows_sources::*;
        use super::super::*;

        fn java_proc(pid: u32, path: &str, cmd: &[&str], titles: &[&str]) -> ProcessInfo {
            ProcessInfo {
                name: "javaw.exe".into(),
                path: path.to_ascii_lowercase(),
                pid,
                cmd: cmd.iter().map(|s| s.to_string()).collect(),
                titles: titles.iter().map(|s| s.to_string()).collect(),
            }
        }

        #[test]
        fn music_whitelist_and_browser_smtc_allow_ytm_and_spotify_web_only() {
            for id in [
                "com.squirrel.youtube_music_desktop_app.youtube-music-desktop-app",
                "Spotify.exe",
                "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify",
                "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App",
            ] {
                assert!(allowed_dedicated_music_source(id), "{id}");
                assert!(is_allowed_smtc_session(id, &[], false, "Song", "Artist"), "{id}");
            }

            // Browser SMTC requires YouTube Music or Spotify Web window and no plain YouTube video tab matching song.
            assert!(is_allowed_smtc_session(
                "Chrome",
                &["Nightcall (Remix) - YouTube Music - Google Chrome".into()],
                false,
                "Nightcall (Remix)",
                "Kavinsky",
            ));
            assert!(is_allowed_smtc_session(
                "MSEdge",
                &["Spotify – Web Player - Microsoft Edge".into()],
                false,
                "Starboy",
                "The Weeknd",
            ));
            // Plain YouTube video in Chrome -> rejected
            assert!(!is_allowed_smtc_session(
                "Chrome",
                &["Funny Cats Compilation - YouTube - Google Chrome".into()],
                false,
                "Funny Cats Compilation",
                "Channel",
            ));
            // Browser playing a YouTube video even when YTM is open in another Chrome window -> rejected
            assert!(!is_allowed_smtc_session(
                "Chrome",
                &[
                    "YouTube Music - Google Chrome".into(),
                    "Gameplay Trailer - YouTube - Google Chrome".into(),
                ],
                false,
                "Gameplay Trailer",
                "IGN",
            ));
            // Unknown non-browser desktop player (VLC) -> rejected
            assert!(!is_allowed_smtc_session("VLC", &["Song".into()], false, "Song", "Artist"));
        }

        #[test]
        fn music_metadata_keeps_remix_and_rejects_videos_and_livestreams() {
            assert!(is_music_metadata("Daft Punk Remix", "Artist"));
            assert!(is_music_metadata("Club Mix 2026", "DJ"));
            assert!(!is_music_metadata("Song", ""));
            assert!(!is_music_metadata("Song (Official Video)", "Artist"));
            assert!(!is_music_metadata("Canlı Yayın", "Streamer"));
            assert!(!is_music_metadata("Chill Beats Livestream", "Radio"));
            assert!(!is_music_metadata("Song", "YouTube Music"));
            assert_eq!(normalize_artist("Tarkan - Topic"), "Tarkan");
        }

        #[test]
        fn parses_steam_vdf_and_running_appid() {
            let vdf = r#""libraryfolders"
{
  "0"
  {
    "path" "C:\\Program Files (x86)\\Steam"
  }
  "1"
  {
    "path" "D:\\SteamLibrary"
  }
}"#;
            let paths = parse_vdf_paths(vdf);
            assert!(paths.iter().any(|p| p.eq_ignore_ascii_case("D:\\SteamLibrary")));
            assert_eq!(parse_running_appid("413150"), 413150);
        }

        #[test]
        fn minecraft_detected_across_all_launchers_steam_non_steam_and_multi_window_elevated() {
            // 1. Official / TLauncher command line
            let tlauncher = java_proc(
                101,
                r"c:\program files\java\jre\bin\javaw.exe",
                &["javaw.exe", "-cp", r"C:\Users\u\AppData\Roaming\.minecraft\client.jar", "net.minecraft.client.main.Main", "--version", "1.21.4"],
                &[],
            );
            assert_eq!(minecraft_java_match(&tlauncher), Some((2, Some("1.21.4".into()))));

            // 2. Prism Launcher + MultiMC + Modrinth + CurseForge + SKLauncher + Resmi title variants
            for (title, expected_ver) in [
                ("Minecraft* 1.21.4 - Singleplayer", Some("1.21.4")),
                ("Prism Launcher — Minecraft 1.20.1", Some("1.20.1")),
                ("MultiMC 5 - Minecraft 1.19.2", Some("1.19.2")),
                ("CurseForge - All the Mods 9 (1.20.1)", Some("1.20.1")),
                ("Modrinth App — Minecraft 1.21", Some("1.21")),
                ("SKLauncher — Minecraft 1.20.4", Some("1.20.4")),
                ("Lunar Client 1.21.4", Some("1.21.4")),
                ("Badlion Client Minecraft 1.8.9", Some("1.8.9")),
                ("Feather Client 1.20.6", Some("1.20.6")),
            ] {
                let p = java_proc(200, "", &[], &["GLFW Hidden Window", title]);
                assert_eq!(
                    minecraft_java_match(&p),
                    Some((2, expected_ver.map(str::to_string))),
                    "failed on title={title}"
                );
            }

            // 3. Elevated process: sysinfo returns empty exe() path & empty cmd(),
            // first window is generic overlay/helper, SECOND window has Minecraft title!
            let elevated = ProcessInfo {
                name: "javaw.exe".into(),
                path: "".into(),
                pid: 777,
                cmd: vec![],
                titles: vec!["JCEF Web Overlay".into(), "Minecraft* 26.4".into()],
            };
            assert_eq!(
                minecraft_java_match(&elevated),
                Some((2, Some("26.4".into())))
            );

            // 4. Same game across two distinct user environments: normal vs elevated + multi-window + Steam Non-Steam shortcut (unknown running_appid)
            let normal_snap = vec![tlauncher.clone()];
            let elevated_snap = vec![elevated.clone()];
            let mut fs1 = HashMap::new();
            let mut fs2 = HashMap::new();
            // Simulate Steam Non-Steam shortcut RunningAppID = 3987654321 (not in steam .acf list)
            let act_normal = detect_game_from_snapshot(&normal_snap, &[], 3987654321, &[], 500, &mut fs1).unwrap();
            let act_elev = detect_game_from_snapshot(&elevated_snap, &[], 3987654321, &[], 500, &mut fs2).unwrap();
            assert_eq!(act_normal.name, "Minecraft");
            assert_eq!(act_elev.name, "Minecraft");
            assert_eq!(act_elev.started_at, Some(500));

            // Subsequent tick at t=530 must preserve FIRST_SEEN started_at=500 (never reset!)
            let act_elev_next = detect_game_from_snapshot(&elevated_snap, &[], 3987654321, &[], 530, &mut fs2).unwrap();
            assert_eq!(act_elev_next.started_at, Some(500));
        }

        #[test]
        fn detects_steam_game_via_steamapps_common_path_and_preserves_first_seen() {
            let steam_games = vec![(
                4001890,
                "How to Fish".to_string(),
                "How to Fish".to_string(),
                steam_install_path(r"D:\SteamLibrary", "How to Fish"),
            )];
            let snap = vec![ProcessInfo {
                name: "how to fish.exe".into(),
                path: r"D:\SteamLibrary\steamapps\common\How to Fish\HowToFish.exe".into(),
                pid: 888,
                cmd: vec![],
                titles: vec!["How to Fish".into()],
            }];
            let mut first_seen = HashMap::new();
            let first = detect_game_from_snapshot(&snap, &steam_games, 0, &[], 1000, &mut first_seen)
                .expect("steam game matched via \\steamapps\\common\\");
            assert_eq!(first.name, "How to Fish");
            assert_eq!(first.app_id.as_deref(), Some("4001890"));
            assert_eq!(first.started_at, Some(1000));

            let second = detect_game_from_snapshot(&snap, &steam_games, 0, &[], 1045, &mut first_seen).unwrap();
            assert_eq!(second.started_at, Some(1000));
        }

        #[test]
        fn epic_manifest_parser_handles_games_dlcs_incomplete_and_engine_entries() {
            let valid_json = r#"{
                "AppName": "Fortnite",
                "MainGameAppName": "Fortnite",
                "DisplayName": "Fortnite",
                "InstallLocation": "C:\\Program Files\\Epic Games\\Fortnite",
                "LaunchExecutable": "FortniteGame/Binaries/Win64/FortniteClient-Win64-Shipping.exe",
                "AppCategories": ["public", "games", "applications"],
                "bIsIncompleteInstall": false
            }"#;
            let parsed = parse_epic_manifest_entry(valid_json).expect("valid Epic manifest");
            assert_eq!(parsed.app_name, "Fortnite");
            assert_eq!(parsed.display_name, "Fortnite");
            assert_eq!(parsed.install_location, r"c:\program files\epic games\fortnite");
            assert_eq!(
                parsed.launch_exe_name.as_deref(),
                Some("fortniteclient-win64-shipping.exe")
            );

            // Incomplete install must be skipped
            let incomplete = r#"{
                "AppName": "Sugar",
                "DisplayName": "Rocket League",
                "InstallLocation": "D:\\Epic Games\\rocketleague",
                "LaunchExecutable": "Binaries\\Win64\\RocketLeague.exe",
                "bIsIncompleteInstall": true
            }"#;
            assert!(parse_epic_manifest_entry(incomplete).is_none());

            // DLC manifest sharing InstallLocation must be skipped so it never hijacks base game name
            let dlc = r#"{
                "AppName": "AlanWake2DeluxeUpgrade",
                "MainGameAppName": "AlanWake2",
                "DisplayName": "Alan Wake 2 - Deluxe Upgrade",
                "InstallLocation": "C:\\Users\\player\\Epic Games\\AlanWake2",
                "LaunchExecutable": "",
                "bIsIncompleteInstall": false
            }"#;
            assert!(parse_epic_manifest_entry(dlc).is_none());

            // Unreal Engine editor/plugin entry must be skipped
            let engine = r#"{
                "AppName": "UE_5.4",
                "DisplayName": "Unreal Engine 5.4",
                "InstallLocation": "C:\\Program Files\\Epic Games\\UE_5.4",
                "LaunchExecutable": "Engine/Binaries/Win64/UnrealEditor.exe",
                "AppCategories": ["engines", "editors"],
                "bIsIncompleteInstall": false
            }"#;
            assert!(parse_epic_manifest_entry(engine).is_none());

            // Third-party launcher Epic game with empty LaunchExecutable is still accepted via InstallLocation
            let empty_launch = r#"{
                "AppName": "Rdr2Epic",
                "DisplayName": "Red Dead Redemption 2",
                "InstallLocation": "D:/Games/Epic Games/RedDeadRedemption2/",
                "LaunchExecutable": "",
                "bIsIncompleteInstall": false
            }"#;
            let parsed_empty = parse_epic_manifest_entry(empty_launch).expect("valid path-only manifest");
            assert_eq!(parsed_empty.install_location, r"d:\games\epic games\reddeadredemption2");
            assert!(parsed_empty.launch_exe_name.is_none());
        }

        #[test]
        fn detects_epic_unreal_shipping_binary_and_users_epic_games_path() {
            let epic = vec![
                parse_epic_manifest_entry(
                    r#"{
                        "AppName": "Chivalry2",
                        "MainGameAppName": "Chivalry2",
                        "DisplayName": "Chivalry 2",
                        "InstallLocation": "D:\\Games\\Chivalry2",
                        "LaunchExecutable": "Chivalry2Launcher.exe",
                        "bIsIncompleteInstall": false
                    }"#,
                )
                .unwrap(),
                parse_epic_manifest_entry(
                    r#"{
                        "AppName": "AlanWake2",
                        "MainGameAppName": "AlanWake2",
                        "DisplayName": "Alan Wake 2",
                        "InstallLocation": "C:\\Users\\player\\Epic Games\\AlanWake2",
                        "LaunchExecutable": "AlanWake2.exe",
                        "bIsIncompleteInstall": false
                    }"#,
                )
                .unwrap(),
            ];

            // 1. Unreal Engine shipping binary nested under InstallLocation (different from LaunchExecutable)
            let snap_shipping = vec![
                ProcessInfo {
                    name: "epicgameslauncher.exe".into(),
                    path: r"C:\Program Files (x86)\Epic Games\Launcher\Portal\Binaries\Win64\EpicGamesLauncher.exe".into(),
                    pid: 100,
                    cmd: vec![],
                    titles: vec!["Epic Games Launcher".into()],
                },
                ProcessInfo {
                    name: "chivalry2-win64-shipping.exe".into(),
                    path: r"D:\Games\Chivalry2\TBL\Binaries\Win64\Chivalry2-Win64-Shipping.exe".into(),
                    pid: 200,
                    cmd: vec![],
                    titles: vec!["Chivalry 2".into()],
                },
            ];
            let mut first_seen = HashMap::new();
            let act = detect_game_from_snapshot(&snap_shipping, &[], 0, &epic, 2000, &mut first_seen)
                .expect("Epic Unreal *-Win64-Shipping.exe must match DisplayName");
            assert_eq!(act.name, "Chivalry 2");
            assert_eq!(act.detail.as_deref(), Some("Epic Games"));
            assert_eq!(act.started_at, Some(2000));

            // 2. Game installed inside C:\Users\...\Epic Games\... must NOT be blocked by launcher filters
            let snap_users_dir = vec![ProcessInfo {
                name: "alanwake2.exe".into(),
                path: r"C:\Users\player\Epic Games\AlanWake2\AlanWake2.exe".into(),
                pid: 300,
                cmd: vec![],
                titles: vec!["Alan Wake 2".into()],
            }];
            let act2 = detect_game_from_snapshot(&snap_users_dir, &[], 0, &epic, 2100, &mut first_seen)
                .expect("Game under C:\\Users\\...\\Epic Games\\... must be detected");
            assert_eq!(act2.name, "Alan Wake 2");
            assert_eq!(act2.detail.as_deref(), Some("Epic Games"));
        }

        #[test]
        fn detects_protected_epic_game_when_path_is_empty_and_rejects_epic_helpers() {
            let epic = vec![
                parse_epic_manifest_entry(
                    r#"{
                        "AppName": "Catnip",
                        "MainGameAppName": "Catnip",
                        "DisplayName": "Borderlands 3",
                        "InstallLocation": "C:\\Program Files\\Epic Games\\Borderlands3",
                        "LaunchExecutable": "OakGame\\Binaries\\Win64\\Borderlands3.exe",
                        "bIsIncompleteInstall": false
                    }"#,
                )
                .unwrap(),
                parse_epic_manifest_entry(
                    r#"{
                        "AppName": "FallGuys",
                        "MainGameAppName": "FallGuys",
                        "DisplayName": "Fall Guys",
                        "InstallLocation": "C:\\Program Files\\Epic Games\\FallGuys",
                        "LaunchExecutable": "start_protected_game.exe",
                        "bIsIncompleteInstall": false
                    }"#,
                )
                .unwrap(),
            ];

            // 1. Helper/anti-cheat processes even inside InstallLocation must NEVER count as games
            let helpers_only = vec![
                ProcessInfo {
                    name: "epicgameslauncher.exe".into(),
                    path: r"C:\Program Files (x86)\Epic Games\Launcher\Portal\Binaries\Win64\EpicGamesLauncher.exe".into(),
                    pid: 1,
                    cmd: vec![],
                    titles: vec!["Epic Games Launcher".into()],
                },
                ProcessInfo {
                    name: "crashreportclient.exe".into(),
                    path: r"C:\Program Files\Epic Games\Fortnite\Engine\Binaries\Win64\CrashReportClient.exe".into(),
                    pid: 2,
                    cmd: vec![],
                    titles: vec![],
                },
                ProcessInfo {
                    name: "easyanticheat_eos.exe".into(),
                    path: r"C:\Program Files\Epic Games\Fortnite\EasyAntiCheat\EasyAntiCheat_EOS.exe".into(),
                    pid: 3,
                    cmd: vec![],
                    titles: vec![],
                },
                ProcessInfo {
                    name: "eosoverlayrenderer-win64-shipping.exe".into(),
                    path: r"C:\Program Files\Epic Games\Fortnite\EOSOverlayRenderer-Win64-Shipping.exe".into(),
                    pid: 4,
                    cmd: vec![],
                    titles: vec![],
                },
                ProcessInfo {
                    name: "start_protected_game.exe".into(),
                    path: r"C:\Program Files\Epic Games\FallGuys\start_protected_game.exe".into(),
                    pid: 5,
                    cmd: vec![],
                    titles: vec![],
                },
                ProcessInfo {
                    name: "beservice.exe".into(),
                    path: r"C:\Program Files\Epic Games\Fortnite\BattlEye\BEService.exe".into(),
                    pid: 6,
                    cmd: vec![],
                    titles: vec![],
                },
            ];
            let mut first_seen = HashMap::new();
            assert!(
                detect_game_from_snapshot(&helpers_only, &[], 0, &epic, 3000, &mut first_seen).is_none(),
                "Epic launcher, CrashReportClient, EAC, EOSOverlay, BEService, and start_protected_game must not report as games"
            );

            // 2. Anti-cheat protected Epic game (not in static GAMES table) with empty `path`:
            //    matched via LaunchExecutable basename (`borderlands3.exe`)
            let protected_bl3 = vec![ProcessInfo {
                name: "borderlands3.exe".into(),
                path: "".into(),
                pid: 400,
                cmd: vec![],
                titles: vec!["OakGame".into()],
            }];
            let act_bl3 = detect_game_from_snapshot(&protected_bl3, &[], 0, &epic, 3100, &mut first_seen)
                .expect("Protected Borderlands 3 with empty path must match via LaunchExecutable");
            assert_eq!(act_bl3.name, "Borderlands 3");
            assert_eq!(act_bl3.detail.as_deref(), Some("Epic Games"));
            assert_eq!(act_bl3.started_at, Some(3100));

            // 3. Anti-cheat protected Fall Guys (whose LaunchExecutable is `start_protected_game.exe`,
            //    excluded as a helper!) with empty `path`: matched safely via visible window title!
            let protected_fg = vec![ProcessInfo {
                name: "fallguys_client_game.exe".into(),
                path: "".into(),
                pid: 500,
                cmd: vec![],
                titles: vec!["Fall Guys".into()],
            }];
            let act_fg = detect_game_from_snapshot(&protected_fg, &[], 0, &epic, 3200, &mut first_seen)
                .expect("Protected Fall Guys with empty path must match via window title");
            assert_eq!(act_fg.name, "Fall Guys");
            assert_eq!(act_fg.detail.as_deref(), Some("Epic Games"));
            assert_eq!(act_fg.started_at, Some(3200));

            // Subsequent tick preserves FIRST_SEEN started_at
            let act_fg_next = detect_game_from_snapshot(&protected_fg, &[], 0, &epic, 3260, &mut first_seen).unwrap();
            assert_eq!(act_fg_next.started_at, Some(3200));
        }

        #[test]
        fn detects_live_epic_v2_back4blood_eac_empty_path_and_shipping_candidates() {
            // Exact live EGL v2 `com.epicgames.eglv2\installations.jsonl` format where
            // earlier journal lines have `complete: false` and the final line has `complete: true`.
            let jsonl = concat!(
                r#"{"version":1,"writtenAt":"2026-12-21T23:53:17Z","entries":2}"#, "\n",
                r#"{"installationId":"53DDC1F4EA234C200B77BF6DA638DFD3","complete":false,"dir":"D:\\Games\\Back4Blood\\Back4Blood","platform":"Windows","namespace":"57dfd95548214a138218e56cd9e5b9d8","itemId":"fbd7b395d7d64b9882f447e751dfe598","artifactId":"bbe875bfeaa1414d908fc8278e3359a2","launchExecutable":"Back4Blood.exe"}"#, "\n",
                r#"{"installationId":"53DDC1F4EA234C200B77BF6DA638DFD3","complete":true,"dir":"D:\\Games\\Back4Blood\\Back4Blood","platform":"Windows","namespace":"57dfd95548214a138218e56cd9e5b9d8","itemId":"fbd7b395d7d64b9882f447e751dfe598","artifactId":"bbe875bfeaa1414d908fc8278e3359a2","launchExecutable":"Back4Blood.exe"}"#, "\n"
            );

            // Registry Uninstall display name enrichment (`HKCU\...\Uninstall\EpicGames-bbe875bfeaa1414d908fc8278e3359a2`)
            let mut reg_names = HashMap::new();
            reg_names.insert(
                "artifact:bbe875bfeaa1414d908fc8278e3359a2".to_string(),
                "Back 4 Blood".to_string(),
            );

            let parsed = parse_epic_v2_installations_jsonl(jsonl, &reg_names);
            assert_eq!(parsed.len(), 1);
            assert_eq!(parsed[0].display_name, "Back 4 Blood");
            assert_eq!(parsed[0].app_name, "bbe875bfeaa1414d908fc8278e3359a2");
            assert_eq!(parsed[0].install_location, r"d:\games\back4blood\back4blood");
            assert_eq!(parsed[0].launch_exe_name.as_deref(), Some("back4blood.exe"));

            // Live snapshot: Back4Blood.exe protected by EasyAntiCheat_EOS (empty path) alongside EGL v2 & EOSOverlay
            let live_snap = vec![
                ProcessInfo {
                    name: "epicgameslauncher.exe".into(),
                    path: r"C:\Users\player\AppData\Local\Epic Games\Launcher\EpicGamesLauncher.exe".into(),
                    pid: 15688,
                    cmd: vec![],
                    titles: vec!["Epic Games Launcher".into()],
                },
                ProcessInfo {
                    name: "easyanticheat_eos.exe".into(),
                    path: "".into(),
                    pid: 10556,
                    cmd: vec![],
                    titles: vec![],
                },
                ProcessInfo {
                    name: "eosoverlayrenderer-win64-shipping.exe".into(),
                    path: r"C:\Users\player\AppData\Local\Epic Games\Launcher\Overlay\EOSOverlayRenderer-Win64-Shipping.exe".into(),
                    pid: 23736,
                    cmd: vec![],
                    titles: vec![],
                },
                ProcessInfo {
                    name: "back4blood.exe".into(),
                    path: "".into(),
                    pid: 24016,
                    cmd: vec![],
                    titles: vec!["Back 4 Blood".into()],
                },
            ];
            let mut first_seen = HashMap::new();
            let act = detect_game_from_snapshot(&live_snap, &[], 0, &parsed, 5000, &mut first_seen)
                .expect("Live Back 4 Blood under EGL v2 + EAC empty path must be detected");
            assert_eq!(act.name, "Back 4 Blood");
            assert_eq!(act.detail.as_deref(), Some("Epic Games"));
            assert_eq!(act.app_id.as_deref(), Some("924970"));
            assert_eq!(act.started_at, Some(5000));

            // Also verify nested `Binaries/Win64/*-Win64-Shipping.exe` candidate discovery when
            // `LaunchExecutable` is blacklisted (`start_protected_game.exe`) and process path is empty
            // AND window title does not match DisplayName.
            let tmp_root = std::env::temp_dir().join(format!("ldchat_epic_cand_{}", uuid::Uuid::new_v4()));
            let shipping_dir = tmp_root.join("Gobi").join("Binaries").join("Win64");
            let eac_dir = tmp_root.join("EasyAntiCheat");
            std::fs::create_dir_all(&shipping_dir).unwrap();
            std::fs::create_dir_all(&eac_dir).unwrap();
            std::fs::write(shipping_dir.join("MyGame-Win64-Shipping.exe"), b"").unwrap();
            std::fs::write(tmp_root.join("start_protected_game.exe"), b"").unwrap();
            std::fs::write(eac_dir.join("EasyAntiCheat_EOS_Setup.exe"), b"").unwrap();

            let mut manifest = EpicManifest {
                app_name: "testgame".into(),
                display_name: "My Protected Game".into(),
                install_location: normalize_win_path(&tmp_root.to_string_lossy()),
                launch_executable: "start_protected_game.exe".into(),
                launch_exe_name: extract_exe_basename("start_protected_game.exe"),
                candidate_exe_names: Vec::new(),
            };
            assert!(manifest.launch_exe_name.is_none());
            enrich_manifest_candidates(&mut manifest);
            assert!(manifest.candidate_exe_names.contains(&"mygame-win64-shipping.exe".to_string()));
            assert!(!manifest.candidate_exe_names.contains(&"start_protected_game.exe".to_string()));
            assert!(!manifest.candidate_exe_names.contains(&"easyanticheat_eos_setup.exe".to_string()));

            let shipping_snap = vec![ProcessInfo {
                name: "mygame-win64-shipping.exe".into(),
                path: "".into(),
                pid: 9999,
                cmd: vec![],
                titles: vec!["UnrealWindow".into()],
            }];
            let act2 = detect_game_from_snapshot(&shipping_snap, &[], 0, &[manifest], 5100, &mut first_seen)
                .expect("Nested Shipping binary discovered under InstallLocation must match even with empty path and blacklisted LaunchExecutable");
            assert_eq!(act2.name, "My Protected Game");

            let _ = std::fs::remove_dir_all(&tmp_root);
        }

        #[test]
        fn normalizes_epic_window_titles_with_trademarks_and_renderer_suffixes() {
            assert!(window_title_matches_epic_game(
                &["Control™ (DX12)".to_string()],
                "Control"
            ));
            assert!(window_title_matches_epic_game(
                &["Cyberpunk 2077®  -  (DirectX 12)".to_string()],
                "Cyberpunk 2077"
            ));
            assert!(window_title_matches_epic_game(
                &["Back 4 Blood (DX11)".to_string()],
                "Back4Blood"
            ));
            assert!(window_title_matches_epic_game(
                &["Alan Wake 2: Deluxe Edition (64-bit)".to_string()],
                "Alan Wake 2"
            ));
        }

        #[test]
        fn ignores_background_javaw_without_minecraft_signatures() {
            let helper = java_proc(
                911,
                r"C:\Program Files\Java\bin\javaw.exe",
                &[r"C:\Program Files\Java\bin\javaw.exe", "-jar", r"C:\Tools\background-helper.jar"],
                &["Background Agent", "Tray Helper"],
            );
            assert_eq!(minecraft_java_match(&helper), None);
        }

        #[test]
        fn launcher_executables_alone_are_not_games() {
            for (exe, path, title) in [
                ("tlauncher.exe", r"c:\users\u\appdata\roaming\.tlauncher\tlauncher.exe", "TLauncher"),
                ("prismlauncher.exe", r"c:\prism\prismlauncher.exe", "Prism Launcher 9.0"),
                ("multimc.exe", r"c:\multimc\multimc.exe", "MultiMC 5"),
            ] {
                let proc_info = ProcessInfo {
                    name: exe.into(),
                    path: path.into(),
                    pid: 9001,
                    cmd: vec![path.into()],
                    titles: vec![title.into()],
                };
                assert_eq!(minecraft_java_match(&proc_info), None, "{exe} matched java");
                let mut fs = HashMap::new();
                assert_eq!(
                    detect_game_from_snapshot(&[proc_info], &[], 0, &[], 1000, &mut fs),
                    None,
                    "{exe} should not count as gameplay"
                );
            }
        }

        #[test]
        fn parse_store_capsule_and_appdetails_cover_work() {
            let body = serde_json::json!({
                "response": { "store_items": [ { "assets": {
                    "asset_url_format": "steam/apps/4001890/${FILENAME}?t=1792508550",
                    "library_capsule_2x": "280684ffc5/library_capsule_2x.jpg"
                } } ] }
            });
            assert_eq!(
                parse_store_capsule(&body),
                Some("https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/4001890/280684ffc5/library_capsule_2x.jpg?t=1792508550".to_string())
            );
            let details = serde_json::json!({
                "4001890": {
                    "success": true,
                    "data": { "header_image": "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/4001890/header_hashed.jpg" }
                }
            });
        assert_eq!(
            parse_appdetails_cover(&details, 4001890),
            Some("https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/4001890/header_hashed.jpg".to_string())
        );
    }

        #[test]
        fn utility_apps_and_tool_patterns_are_blacklisted_while_modded_games_stay_allowed() {
            for (name, app_id) in [
                ("Wallpaper Engine", Some("431960")),
                ("Lossless Scaling", Some("993090")),
                ("Soundpad", Some("629520")),
                ("OBS Studio", Some("1905180")),
                ("Blender", Some("365670")),
                ("3DMark", Some("223850")),
                ("VTube Studio", Some("1325860")),
                ("Desktop+", Some("1494460")),
                ("Crosshair X", Some("1366800")),
                ("Palworld Dedicated Server", None),
                ("Half-Life SDK", None),
                ("Hollow Knight Soundtrack", None),
                ("Proton Experimental", None),
                ("Steam Linux Runtime 3.0 (sniper)", None),
                ("RPG Maker MZ", None),
                ("MSI Afterburner", None),
                ("Rainmeter", None),
                ("Vortex", None),
                ("WeMod", None),
                ("Cheat Engine", None),
            ] {
                assert!(
                    is_blacklisted_activity_game(name, app_id),
                    "expected {name} ({app_id:?}) to be blacklisted"
                );
            }

            // Mod runners and real games must NOT be blocked.
            assert!(!is_blacklisted_activity_game("Stardew Valley", Some("413150")));
            assert!(!is_blacklisted_activity_game("StardewModdingAPI", None));
            assert!(!is_blacklisted_activity_game("tModLoader", Some("1281930")));
            assert!(!is_blacklisted_activity_game("Minecraft", None));
            assert!(!is_blacklisted_process_exe("StardewModdingAPI.exe"));
            assert!(!is_blacklisted_process_exe("tModLoader.exe"));
            assert!(is_blacklisted_process_exe("wallpaper64.exe"));
            assert!(is_blacklisted_process_exe("losslessscaling.exe"));
            assert!(is_blacklisted_process_exe("obs64.exe"));

            let steam_games = vec![
                (
                    431960,
                    "Wallpaper Engine".to_string(),
                    "wallpaper_engine".to_string(),
                    steam_install_path(r"C:\Steam", "wallpaper_engine"),
                ),
                (
                    993090,
                    "Lossless Scaling".to_string(),
                    "Lossless Scaling".to_string(),
                    steam_install_path(r"C:\Steam", "Lossless Scaling"),
                ),
                (
                    413150,
                    "Stardew Valley".to_string(),
                    "Stardew Valley".to_string(),
                    steam_install_path(r"C:\Steam", "Stardew Valley"),
                ),
            ];
            let blocked_snap = vec![
                ProcessInfo {
                    name: "wallpaper64.exe".into(),
                    path: r"C:\Steam\steamapps\common\wallpaper_engine\wallpaper64.exe".into(),
                    pid: 1,
                    cmd: vec![],
                    titles: vec!["Wallpaper Engine".into()],
                },
                ProcessInfo {
                    name: "losslessscaling.exe".into(),
                    path: r"C:\Steam\steamapps\common\Lossless Scaling\LosslessScaling.exe".into(),
                    pid: 2,
                    cmd: vec![],
                    titles: vec![],
                },
                ProcessInfo {
                    name: "soundpad.exe".into(),
                    path: r"C:\Steam\steamapps\common\Soundpad\Soundpad.exe".into(),
                    pid: 3,
                    cmd: vec![],
                    titles: vec![],
                },
                ProcessInfo {
                    name: "obs64.exe".into(),
                    path: r"C:\Program Files\obs-studio\bin\64bit\obs64.exe".into(),
                    pid: 4,
                    cmd: vec![],
                    titles: vec![],
                },
            ];
            let mut fs = HashMap::new();
            assert_eq!(
                detect_game_from_snapshot(&blocked_snap, &steam_games, 431960, &[], 1000, &mut fs),
                None
            );

            let smapi_snap = vec![
                blocked_snap[0].clone(),
                ProcessInfo {
                    name: "stardewmoddingapi.exe".into(),
                    path: r"C:\Steam\steamapps\common\Stardew Valley\StardewModdingAPI.exe".into(),
                    pid: 5,
                    cmd: vec![],
                    titles: vec!["Stardew Valley".into()],
                },
            ];
            let detected = detect_game_from_snapshot(&smapi_snap, &steam_games, 0, &[], 2000, &mut fs)
                .expect("SMAPI must still be detected as Stardew Valley");
            assert_eq!(detected.name, "Stardew Valley");
            assert_eq!(detected.app_id.as_deref(), Some("413150"));
        }
    }

    #[test]
    fn presence_activity_payload_carries_both_game_and_music_with_legacy_primary() {
        let game = LocalActivity {
            kind: "playing".into(),
            name: "Counter-Strike 2".into(),
            detail: None,
            image_url: None,
            app_id: Some("730".into()),
            started_at: Some(100),
        };
        let music = LocalActivity {
            kind: "listening".into(),
            name: "Nightcall".into(),
            detail: Some("Kavinsky".into()),
            image_url: None,
            app_id: None,
            started_at: Some(200),
        };
        let dual = LocalActivities {
            game: Some(game.clone()),
            music: Some(music.clone()),
        };
        let summary = activity_history::ActivitySummary::default();

        let payload = build_presence_activity_payload("u1", &dual, &summary, true);
        assert_eq!(payload["type"], "presence_activity");
        assert_eq!(payload["activity"]["name"], "Counter-Strike 2");
        assert_eq!(payload["game"]["name"], "Counter-Strike 2");
        assert_eq!(payload["music"]["name"], "Nightcall");

        let music_only = LocalActivities {
            game: None,
            music: Some(music),
        };
        let music_payload = build_presence_activity_payload("u1", &music_only, &summary, true);
        assert_eq!(music_payload["activity"]["name"], "Nightcall");
        assert!(music_payload["game"].is_null());
        assert_eq!(music_payload["music"]["name"], "Nightcall");

        let private_payload = build_presence_activity_payload("u1", &dual, &summary, false);
        assert!(private_payload["activity"].is_null());
        assert!(private_payload["game"].is_null());
        assert!(private_payload["music"].is_null());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn minecraft_detects_custom_clients_modpacks_msstore_and_ignores_browsers() {
        use super::windows_sources::{minecraft_java_match, ProcessInfo};
        // CraftRise & SonOyuncu custom executables and MS Store java-runtime paths
        let craftrise = ProcessInfo {
            name: "craftrise-x64.exe".into(),
            path: r"c:\users\u\appdata\roaming\.craftrise\craftrise-x64.exe".into(),
            pid: 501,
            cmd: vec![],
            titles: vec!["CraftRise 1.8.9".into()],
        };
        assert_eq!(minecraft_java_match(&craftrise), Some((2, Some("1.8.9".into()))));

        let msstore_lunar = ProcessInfo {
            name: "zulu-21.exe".into(),
            path: r"c:\program files\windowsapps\microsoft.4297127d64ec6\java-runtime-delta\bin\zulu-21.exe".into(),
            pid: 502,
            cmd: vec![r"-Djava.library.path=C:\Users\u\.lunarclient\natives".into()],
            titles: vec![],
        };
        assert_eq!(minecraft_java_match(&msstore_lunar), Some((1, None)));

        let atm10 = ProcessInfo {
            name: "javaw.exe".into(),
            path: String::new(),
            pid: 503,
            cmd: vec![],
            titles: vec!["ATM10 - NeoForge 1.21.1".into()],
        };
        assert_eq!(minecraft_java_match(&atm10), Some((2, Some("1.21.1".into()))));

        // Official Minecraft.exe open only on launcher menu must not match,
        // while a non-blacklisted custom binary showing gameplay window title matches.
        let launcher_only = ProcessInfo {
            name: "minecraft.exe".into(),
            path: r"c:\xboxgames\minecraft launcher\content\minecraft.exe".into(),
            pid: 504,
            cmd: vec![],
            titles: vec!["Minecraft Launcher".into()],
        };
        assert_eq!(minecraft_java_match(&launcher_only), None);

        let renamed_client = ProcessInfo {
            name: "customclient.exe".into(),
            path: r"c:\games\customclient.exe".into(),
            pid: 505,
            cmd: vec![],
            titles: vec!["Minecraft* 1.21.4 - Multiplayer".into()],
        };
        assert_eq!(minecraft_java_match(&renamed_client), Some((2, Some("1.21.4".into()))));

        // Browsers with Minecraft titles must never match as Minecraft.
        let browser = ProcessInfo {
            name: "chrome.exe".into(),
            path: r"c:\program files\google\chrome\application\chrome.exe".into(),
            pid: 506,
            cmd: vec![],
            titles: vec!["Minecraft* 1.21.4".into()],
        };
        assert_eq!(minecraft_java_match(&browser), None);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn split_windows_cmdline_preserves_quoted_paths() {
        use super::windows_sources::split_windows_cmdline;
        let parsed = split_windows_cmdline(
            r#""C:\Program Files\Java\bin\javaw.exe" -cp "C:\Users\My User\.lunarclient\game.jar" net.minecraft.client.main.Main --version "1.21.4""#,
        );
        assert_eq!(
            parsed,
            vec![
                r"C:\Program Files\Java\bin\javaw.exe",
                "-cp",
                r"C:\Users\My User\.lunarclient\game.jar",
                "net.minecraft.client.main.Main",
                "--version",
                "1.21.4",
            ]
        );
    }

    #[test]
    fn presence_activity_clear_payload_explicitly_serializes_null_fields() {
        let summary = activity_history::ActivitySummary::default();
        let empty = LocalActivities::default();
        let payload = build_presence_activity_payload("user-1", &empty, &summary, true);
        let obj = payload.as_object().expect("payload must be an object");
        assert_eq!(obj.get("is_public"), Some(&serde_json::json!(true)));
        assert!(obj.get("activity").is_some_and(|v| v.is_null()));
        assert!(obj.get("game").is_some_and(|v| v.is_null()));
        assert!(obj.get("music").is_some_and(|v| v.is_null()));
        let serialized = serde_json::to_string(&payload).unwrap();
        assert!(serialized.contains("\"activity\":null"));
        assert!(serialized.contains("\"game\":null"));
        assert!(serialized.contains("\"music\":null"));
        assert_eq!(
            build_presence_activity_payload("user-1", &empty, &summary, false)["is_public"],
            serde_json::json!(false)
        );
    }

    #[test]
    fn broadcast_decision_never_throttles_start_or_clear_and_retries_clear() {
        let t0 = Instant::now();
        let mut clear_rem = 0u8;

        // None -> Some: immediately broadcasts even without prior timestamp.
        let (changed, bcast) = decide_broadcast_action(
            None,
            Some("playing|Game||"),
            false,
            false,
            Some(t0),
            &mut clear_rem,
            false,
            t0 + Duration::from_secs(1),
        );
        assert!(changed);
        assert!(bcast);
        assert_eq!(clear_rem, 0);

        // Unchanged active state 4s later -> throttled until REBROADCAST_INTERVAL_SECS (15s).
        let t1 = t0 + Duration::from_secs(1);
        let (changed, bcast) = decide_broadcast_action(
            Some("playing|Game||"),
            Some("playing|Game||"),
            false,
            false,
            Some(t1),
            &mut clear_rem,
            false,
            t1 + Duration::from_secs(4),
        );
        assert!(!changed);
        assert!(!bcast);

        // Unchanged active state 15s later -> heartbeat rebroadcast.
        let (changed, bcast) = decide_broadcast_action(
            Some("playing|Game||"),
            Some("playing|Game||"),
            false,
            false,
            Some(t1),
            &mut clear_rem,
            false,
            t1 + Duration::from_secs(REBROADCAST_INTERVAL_SECS),
        );
        assert!(!changed);
        assert!(bcast);

        // Some -> None just 1s after rebroadcast -> NEVER throttled + schedules CLEAR_REBROADCAST_TICKS retries.
        let t_bcast = t1 + Duration::from_secs(REBROADCAST_INTERVAL_SECS);
        let (changed, bcast) = decide_broadcast_action(
            Some("playing|Game||"),
            None,
            true,
            true,
            Some(t_bcast),
            &mut clear_rem,
            false,
            t_bcast + Duration::from_secs(1),
        );
        assert!(changed);
        assert!(bcast);
        assert_eq!(clear_rem, CLEAR_REBROADCAST_TICKS);

        // Next 2 empty ticks rebroadcast the clear confirmation, then stop.
        for expected_rem in (0..CLEAR_REBROADCAST_TICKS).rev() {
            let (ch, bc) = decide_broadcast_action(
                None,
                None,
                true,
                false,
                Some(t_bcast + Duration::from_secs(1)),
                &mut clear_rem,
                false,
                t_bcast + Duration::from_secs(5),
            );
            assert!(!ch);
            assert!(bc);
            assert_eq!(clear_rem, expected_rem);
        }

        let (ch_done, bc_done) = decide_broadcast_action(
            None,
            None,
            true,
            false,
            Some(t_bcast + Duration::from_secs(5)),
            &mut clear_rem,
            false,
            t_bcast + Duration::from_secs(9),
        );
        assert!(!ch_done);
        assert!(!bc_done);
        assert_eq!(clear_rem, 0);
    }

    #[test]
    fn decide_broadcast_action_retries_partial_slot_clear() {
        let t0 = Instant::now();
        let mut clear_rem = 0u8;

        // Game + Music -> Game only (music stopped): changed + schedules 2 clear retries
        let (changed, bcast) = decide_broadcast_action(
            Some("playing|Game||::listening|Song|Artist|"),
            Some("playing|Game||"),
            false,
            true,
            Some(t0),
            &mut clear_rem,
            false,
            t0 + Duration::from_secs(2),
        );
        assert!(changed);
        assert!(bcast);
        assert_eq!(clear_rem, CLEAR_REBROADCAST_TICKS);

        // Next 2 unchanged game-only ticks still send confirmation retries
        for expected_rem in (0..CLEAR_REBROADCAST_TICKS).rev() {
            let (_ch, bc) = decide_broadcast_action(
                Some("playing|Game||"),
                Some("playing|Game||"),
                false,
                false,
                Some(t0 + Duration::from_secs(2)),
                &mut clear_rem,
                false,
                t0 + Duration::from_secs(6),
            );
            assert!(bc);
            assert_eq!(clear_rem, expected_rem);
        }

        // Subsequent tick within REBROADCAST_INTERVAL_SECS is throttled again
        let (_ch, bc_after) = decide_broadcast_action(
            Some("playing|Game||"),
            Some("playing|Game||"),
            false,
            false,
            Some(t0 + Duration::from_secs(6)),
            &mut clear_rem,
            false,
            t0 + Duration::from_secs(10),
        );
        assert!(!bc_after);
    }

    #[test]
    fn login_merge_retries_until_remote_sync_succeeds_then_stops() {
        let t0 = Instant::now();
        // Auto-login startup: not merged yet -> attempt immediately
        assert!(should_attempt_login_merge(None, "u1", None, t0));
        // If remote sync failed at t0 -> wait LOGIN_MERGE_RETRY_SECS before retry
        assert!(!should_attempt_login_merge(
            None,
            "u1",
            Some(t0),
            t0 + Duration::from_secs(LOGIN_MERGE_RETRY_SECS - 1),
        ));
        assert!(should_attempt_login_merge(
            None,
            "u1",
            Some(t0),
            t0 + Duration::from_secs(LOGIN_MERGE_RETRY_SECS),
        ));
        // Once merged_user_id matches current uid -> never repeat
        assert!(!should_attempt_login_merge(
            Some("u1"),
            "u1",
            Some(t0),
            t0 + Duration::from_secs(600),
        ));
        // Switched user -> attempt again
        assert!(should_attempt_login_merge(
            Some("u1"),
            "u2",
            Some(t0),
            t0 + Duration::from_secs(1),
        ));
    }

    #[test]
    fn session_tracker_does_not_accumulate_after_session_ends() {
        let mut tracker = SessionTracker::default();
        let t0 = Instant::now();
        let game = LocalActivity {
            kind: "playing".into(),
            name: "Minecraft".into(),
            detail: None,
            image_url: None,
            app_id: None,
            started_at: Some(100),
        };
        let music = LocalActivity {
            kind: "listening".into(),
            name: "Track".into(),
            detail: Some("Artist".into()),
            image_url: None,
            app_id: None,
            started_at: Some(100),
        };

        assert!(tracker.tick(Some(&game), Some(&music), t0).is_empty());
        assert_eq!(tracker.tick(Some(&game), Some(&music), t0 + Duration::from_secs(60)).len(), 2);

        // Both end at +65s -> tail flushes with session_ended = true.
        let end_actions = tracker.tick(None, None, t0 + Duration::from_secs(65));
        assert_eq!(end_actions.len(), 2);

        // Subsequent empty ticks (+125s and +1265s) must never accumulate extra time.
        assert!(tracker.tick(None, None, t0 + Duration::from_secs(125)).is_empty());
        assert!(tracker.tick(None, None, t0 + Duration::from_secs(1265)).is_empty());
        assert!(tracker.flush_all(t0 + Duration::from_secs(1300)).is_empty());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn failed_pid_cache_skips_recent_failures_and_expires_after_ttl() {
        let t0 = Instant::now();
        let mut cache = std::collections::HashMap::new();
        cache.insert(4242u32, t0);

        assert!(windows_sources::should_skip_failed_pid(&cache, 4242, t0 + Duration::from_secs(30)));
        assert!(!windows_sources::should_skip_failed_pid(&cache, 9999, t0 + Duration::from_secs(30)));
        assert!(!windows_sources::should_skip_failed_pid(&cache, 4242, t0 + Duration::from_secs(125)));
    }

    #[test]
    fn art_cache_swr_preserves_existing_cover_on_refresh_failure() {
        let t0 = Instant::now();
        let key = "game|back 4 blood".to_string();
        let cover = "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/924970/library_600x900_2x.jpg".to_string();
        let mut cache = std::collections::HashMap::new();

        // Store initial positive cover
        assert_eq!(
            write_art_cache_swr(&mut cache, key.clone(), Some(cover.clone()), ART_POSITIVE_TTL, t0),
            Some(cover.clone())
        );

        // Fresh read -> returns cover, no refresh needed
        let (val, refresh) = read_art_cache_swr(&cache, &key, ART_POSITIVE_TTL, ART_NEGATIVE_TTL, t0 + Duration::from_secs(600));
        assert_eq!(val.as_deref(), Some(cover.as_str()));
        assert!(!refresh);

        // Past positive TTL -> Stale-While-Revalidate STILL serves valid cover while requesting refresh
        let stale_at = t0 + ART_POSITIVE_TTL + Duration::from_secs(5);
        let (val, refresh) = read_art_cache_swr(&cache, &key, ART_POSITIVE_TTL, ART_NEGATIVE_TTL, stale_at);
        assert_eq!(val.as_deref(), Some(cover.as_str()));
        assert!(refresh);

        // Refresh fails (rate limit / network blip -> None): MUST preserve existing cover, never poison with None
        let preserved = write_art_cache_swr(&mut cache, key.clone(), None, ART_POSITIVE_TTL, stale_at);
        assert_eq!(preserved.as_deref(), Some(cover.as_str()));
        let (after_val, after_refresh) = read_art_cache_swr(&cache, &key, ART_POSITIVE_TTL, ART_NEGATIVE_TTL, stale_at + Duration::from_secs(10));
        assert_eq!(after_val.as_deref(), Some(cover.as_str()));
        assert!(!after_refresh);

        // Unknown game with no prior cover caches negative result for ART_NEGATIVE_TTL only
        let unknown = "game|nonexistent-title".to_string();
        assert_eq!(write_art_cache_swr(&mut cache, unknown.clone(), None, ART_POSITIVE_TTL, t0), None);
        assert_eq!(
            read_art_cache_swr(&cache, &unknown, ART_POSITIVE_TTL, ART_NEGATIVE_TTL, t0 + Duration::from_secs(60)),
            (None, false)
        );
        assert_eq!(
            read_art_cache_swr(&cache, &unknown, ART_POSITIVE_TTL, ART_NEGATIVE_TTL, t0 + ART_NEGATIVE_TTL + Duration::from_secs(1)),
            (None, true)
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn m8_smtc_worker_respawn_threshold_triggers_at_three_consecutive_stalls() {
        assert!(!windows_sources::smtc_should_respawn(0));
        assert!(!windows_sources::smtc_should_respawn(1));
        assert!(!windows_sources::smtc_should_respawn(2));
        assert!(windows_sources::smtc_should_respawn(
            windows_sources::SMTC_MAX_CONSECUTIVE_TIMEOUTS
        ));
        assert!(windows_sources::smtc_should_respawn(5));
    }
}
