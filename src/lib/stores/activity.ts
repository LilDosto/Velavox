import { invoke } from '@tauri-apps/api/core';
import type { ActivitySummary } from '$lib/api/tauri';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { derived, writable, type Readable } from 'svelte/store';
import { settingsApi, type AppSettings } from '$lib/api/tauri';

/** Mirrors `LocalActivity` in `src-tauri/src/commands/activity.rs`. */
export interface LocalActivity {
  kind: 'playing' | 'listening';
  name: string;
  detail?: string | null;
  imageUrl?: string | null;
  appId?: string | null;
  /** Unix seconds. */
  startedAt?: number | null;
}

/** Paired live game + music state so both render simultaneously. */
export interface LiveActivities {
  game: LocalActivity | null;
  music: LocalActivity | null;
}

type ActivityAwareSettings = AppSettings & { showActivity?: boolean };

const localPair = writable<LiveActivities>({ game: null, music: null });
const peerPairs = writable<Map<string, LiveActivities>>(new Map());
const peerUpdatedAt = new Map<string, number>();
export const PEER_ACTIVITY_TTL_MS = 65_000;
const peerSummaries = writable<Map<string, ActivitySummary>>(new Map());
const artworkCache = new Map<string, string | null>();
const peerHistoryCache = new Map<string, { at: number; summary: ActivitySummary }>();
const MAX_ACTIVITY_CACHE_ENTRIES = 256;

function setBoundedMap<K, V>(map: Map<K, V>, key: K, val: V, limit = MAX_ACTIVITY_CACHE_ENTRIES) {
  if (map.has(key)) map.delete(key);
  while (map.size >= limit) {
    const oldest = map.keys().next().value;
    if (oldest === undefined) break;
    map.delete(oldest);
  }
  map.set(key, val);
}

export function getCachedPeerActivitySummary(userId: string, allowStale = false): ActivitySummary | null {
  const entry = peerHistoryCache.get(userId);
  if (!entry) return null;
  if (!allowStale && Date.now() - entry.at > 60_000) {
    return null;
  }
  return entry.summary;
}

function summaryHasContent(summary: ActivitySummary | null | undefined): boolean {
  return !!summary && !!(
    summary.recentGames?.length ||
    summary.topGames?.length ||
    summary.recentTracks?.length ||
    summary.topTracks?.length
  );
}

export function cachePeerActivitySummary(userId: string, summary: ActivitySummary): void {
  if (!userId) return;
  if (!summaryHasContent(summary)) {
    peerHistoryCache.delete(userId);
    return;
  }
  setBoundedMap(peerHistoryCache, userId, { at: Date.now(), summary });
}

/** Paired local activities (`game` + `music`) mirrored directly from Rust ActivityEngine. */
export const localActivities: Readable<LiveActivities> = { subscribe: localPair.subscribe };
/** Paired peer activities (`game` + `music`) keyed by user id. */
export const peerActivities: Readable<Map<string, LiveActivities>> = { subscribe: peerPairs.subscribe };
/** Primary local activity ("Şu An Dinliyor / Oynuyor") — game preferred over music. */
export const localActivity: Readable<LocalActivity | null> = derived(
  localPair,
  ($pair) => $pair.game ?? $pair.music,
);
/** Primary peer activities keyed by user id — game preferred over music. */
export const peerActivity: Readable<Map<string, LocalActivity>> = derived(peerPairs, ($map) => {
  const out = new Map<string, LocalActivity>();
  for (const [userId, pair] of $map) {
    const primary = pair.game ?? pair.music;
    if (primary) out.set(userId, primary);
  }
  return out;
});
/** Peer activity showcase summaries keyed by user id. */
export const peerActivitySummaries: Readable<Map<string, ActivitySummary>> = { subscribe: peerSummaries.subscribe };

export function formatActivityElapsedShort(
  startedAt: number | null | undefined,
  nowSec: number,
): string {
  if (!startedAt || startedAt <= 0) return '';
  const totalSec = Math.max(0, Math.floor(nowSec - startedAt));
  if (totalSec < 60) return '< 1 dk';
  const totalMin = Math.floor(totalSec / 60);
  if (totalMin < 60) return `${totalMin} dk`;
  const hours = Math.floor(totalMin / 60);
  const mins = totalMin % 60;
  return mins > 0 ? `${hours} sa ${mins} dk` : `${hours} sa`;
}

export function formatActivityElapsedLong(
  startedAt: number | null | undefined,
  kind: 'playing' | 'listening',
  nowSec: number,
): string {
  const verb = kind === 'listening' ? 'dinliyor' : 'oynuyor';
  if (!startedAt || startedAt <= 0) return verb === 'dinliyor' ? 'Şu an dinliyor' : 'Şu an oynuyor';
  const totalSec = Math.max(0, Math.floor(nowSec - startedAt));
  if (totalSec < 60) return 'Az önce başladı';
  const totalMin = Math.floor(totalSec / 60);
  if (totalMin < 60) return `${totalMin} dakikadır ${verb}`;
  const hours = Math.floor(totalMin / 60);
  const mins = totalMin % 60;
  return mins > 0 ? `${hours} sa ${mins} dk · ${verb}` : `${hours} saattir ${verb}`;
}

export async function fetchActivityArtwork(activity: LocalActivity | null | undefined): Promise<string | null> {
  if (!activity || !activity.name) return null;
  if (activity.imageUrl) return activity.imageUrl;
  const key = `${activity.kind}|${activity.name.trim().toLowerCase()}|${(activity.detail ?? '').trim().toLowerCase()}`;
  if (artworkCache.has(key)) {
    return artworkCache.get(key) ?? null;
  }
  if (!isTauri()) return null;
  try {
    const url = await invoke<string | null>('get_activity_artwork', {
      kind: activity.kind,
      name: activity.name,
      detail: activity.detail ?? null,
    });
    const clean = url && url.trim() ? url.trim() : null;
    setBoundedMap(artworkCache, key, clean);
    return clean;
  } catch {
    setBoundedMap(artworkCache, key, null);
    return null;
  }
}

let enabled = true;
let lastSignature = '';
let settingsListening = false;
let peerListener: Promise<UnlistenFn> | null = null;
let presenceChangedUnlisten: Promise<UnlistenFn> | null = null;
let resyncUnlisten: Promise<UnlistenFn> | null = null;
let peerPruneTimer: ReturnType<typeof setInterval> | null = null;
let localActivityUnlisten: UnlistenFn | null = null;
let watcherGen = 0;

function isTauri(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

function signature(activity: LocalActivity | null): string {
  if (!activity) return '';
  return [activity.kind, activity.name, activity.detail ?? '', activity.imageUrl ?? ''].join('|');
}

function pairSignature(pair: LiveActivities): string {
  if (!pair.game && !pair.music) return '';
  return `${signature(pair.game)}||${signature(pair.music)}`;
}

function normalizeIncomingPair(
  payload:
    | LiveActivities
    | { game?: LocalActivity | null; music?: LocalActivity | null }
    | LocalActivity
    | null
    | undefined,
): LiveActivities {
  if (!payload || typeof payload !== 'object') {
    return { game: null, music: null };
  }
  if ('game' in payload || 'music' in payload) {
    const dual = payload as { game?: LocalActivity | null; music?: LocalActivity | null };
    return {
      game: dual.game && dual.game.name ? dual.game : null,
      music: dual.music && dual.music.name ? dual.music : null,
    };
  }
  const single = payload as LocalActivity;
  if (!single.name) return { game: null, music: null };
  return single.kind === 'listening'
    ? { game: null, music: single }
    : { game: single, music: null };
}

function resolveSlotStart(next: LocalActivity | null, prev: LocalActivity | null): LocalActivity | null {
  if (!next || !next.name) return null;
  const sameItem =
    prev &&
    prev.kind === next.kind &&
    prev.name === next.name &&
    (prev.detail ?? '') === (next.detail ?? '');
  const resolvedStart =
    next.startedAt && next.startedAt > 0
      ? next.startedAt
      : sameItem && prev?.startedAt
        ? prev.startedAt
        : Math.floor(Date.now() / 1000);
  return { ...next, startedAt: resolvedStart };
}

export function setPeerActivity(
  userId: string,
  activity: LocalActivity | null,
  summary?: ActivitySummary | null,
  dual?: { game?: LocalActivity | null; music?: LocalActivity | null },
  nowMs = Date.now(),
  isPublic?: boolean,
): void {
  if (isPublic === false) {
    // Explicit privacy turn-off: drop cached history immediately so a
    // privacy switch cannot leave the old activity visible.
    peerSummaries.update((map) => {
      if (!map.has(userId)) return map;
      const next = new Map(map);
      next.delete(userId);
      return next;
    });
    peerHistoryCache.delete(userId);
  } else if (summary && summaryHasContent(summary)) {
    peerSummaries.update((map) => new Map(map).set(userId, summary));
    cachePeerActivitySummary(userId, summary);
  }
  const incoming = normalizeIncomingPair(dual !== undefined ? dual : activity);
  peerPairs.update((map) => {
    const next = new Map(map);
    const prev = map.get(userId);
    const nextGame = resolveSlotStart(incoming.game, prev?.game ?? null);
    const nextMusic = resolveSlotStart(incoming.music, prev?.music ?? null);
    if (nextGame || nextMusic) {
      next.set(userId, { game: nextGame, music: nextMusic });
      peerUpdatedAt.set(userId, nowMs);
    } else {
      // Keep the last persisted summary when the live session ends; closing a
      // game must not erase the user's recent history from their profile.
      next.delete(userId);
      peerUpdatedAt.delete(userId);
    }
    return next;
  });
}

export function pruneStalePeerActivities(nowMs = Date.now()): void {
  peerPairs.update((map) => {
    if (map.size === 0) return map;
    let changed = false;
    const next = new Map(map);
    for (const userId of map.keys()) {
      const updatedAt = peerUpdatedAt.get(userId);
      if (updatedAt === undefined || nowMs - updatedAt > PEER_ACTIVITY_TTL_MS) {
        next.delete(userId);
        peerUpdatedAt.delete(userId);
        changed = true;
      }
    }
    return changed ? next : map;
  });
}

export function handlePeerPresenceStatus(userId: string, status: string | null | undefined): void {
  if (!userId) return;
  if (status === 'offline' || status === 'invisible') {
    setPeerActivity(userId, null);
  }
}

export function agePeerActivitiesOnResync(nowMs = Date.now()): void {
  const clampTarget = nowMs - (PEER_ACTIVITY_TTL_MS - 35_000);
  for (const [userId, updatedAt] of peerUpdatedAt) {
    if (updatedAt > clampTarget) {
      peerUpdatedAt.set(userId, clampTarget);
    }
  }
}

function mirrorLocalActivities(payload: LiveActivities | LocalActivity | null | undefined): void {
  const next = enabled ? normalizeIncomingPair(payload) : { game: null, music: null };
  const sig = pairSignature(next);
  if (sig !== lastSignature) {
    lastSignature = sig;
    localPair.set(next);
  }
}

function hydrateLocalActivities(expectedGen?: number): void {
  void invoke<LiveActivities>('get_local_activities')
    .then((pair) => {
      if (expectedGen === undefined || expectedGen === watcherGen) {
        mirrorLocalActivities(pair);
      }
    })
    .catch(() => {
      void invoke<LocalActivity | null>('get_local_activity')
        .then((act) => {
          if (expectedGen === undefined || expectedGen === watcherGen) {
            mirrorLocalActivities(act);
          }
        })
        .catch(() => {});
    });
}

function onSettingsUpdated(): void {
  settingsApi
    .get()
    .then((settings) => {
      enabled = (settings as ActivityAwareSettings).showActivity !== false;
      if (!enabled) {
        lastSignature = '';
        localPair.set({ game: null, music: null });
      } else {
        hydrateLocalActivities();
      }
    })
    .catch(() => {});
}

/** Lazy, idempotent listener for peers' activity broadcasts. */
export function initPeerActivityListener(): void {
  if (!isTauri()) return;
  if (!peerListener) {
    peerListener = listen<{
      type?: string;
      user_id?: string;
      status?: string;
      is_public?: boolean;
      activity?: LocalActivity | null;
      game?: LocalActivity | null;
      music?: LocalActivity | null;
      summary?: ActivitySummary | null;
    }>('veilanon:broadcast', (event) => {
      const payload = event.payload;
      if (!payload?.user_id) return;
      if (payload.type === 'presence_activity') {
        if ('game' in payload || 'music' in payload) {
          setPeerActivity(payload.user_id, payload.activity ?? null, payload.summary, {
            game: payload.game ?? null,
            music: payload.music ?? null,
          }, Date.now(), payload.is_public);
        } else {
          setPeerActivity(payload.user_id, payload.activity ?? null, payload.summary, undefined, Date.now(), payload.is_public);
        }
      } else if (payload.type === 'presence') {
        handlePeerPresenceStatus(payload.user_id, payload.status);
      }
    });
    peerListener.catch(() => {
      peerListener = null;
    });
  }
  if (!presenceChangedUnlisten) {
    presenceChangedUnlisten = listen<{ user_id?: string; userId?: string; status?: string }>(
      'presence:changed',
      (event) => {
        const p = event.payload;
        const uid = p?.user_id || p?.userId;
        if (uid) {
          handlePeerPresenceStatus(uid, p?.status);
        }
      },
    );
    presenceChangedUnlisten.catch(() => {
      presenceChangedUnlisten = null;
    });
  }
  if (!resyncUnlisten) {
    resyncUnlisten = listen('veilanon:realtime-resync', () => {
      agePeerActivitiesOnResync();
    });
    resyncUnlisten.catch(() => {
      resyncUnlisten = null;
    });
  }
  if (!peerPruneTimer && typeof setInterval !== 'undefined') {
    peerPruneTimer = setInterval(() => {
      pruneStalePeerActivities();
    }, 5_000);
  }
}

/**
 * Subscribe to the Rust ActivityEngine's live events and peer broadcasts.
 * Session timing, SQLite writes, Supabase sync, and rebroadcasts all run in Rust.
 */
export async function startActivityWatcher(): Promise<void> {
  if (!isTauri()) return;
  const myGen = ++watcherGen;
  initPeerActivityListener();

  if (!settingsListening) {
    settingsListening = true;
    window.addEventListener('veilanon:settings-updated', onSettingsUpdated);
  }

  try {
    const settings = await settingsApi.get();
    if (myGen !== watcherGen) return;
    enabled = (settings as ActivityAwareSettings).showActivity !== false;
  } catch {
    enabled = true;
  }

  if (localActivityUnlisten === null) {
    const unlisten = await listen<LiveActivities | LocalActivity | null>(
      'veilanon:local-activity-tick',
      (event) => {
        mirrorLocalActivities(event.payload ?? null);
      },
    );
    if (myGen !== watcherGen) {
      unlisten();
      return;
    }
    localActivityUnlisten = unlisten;
  }

  // Hydrate initial state from Rust ActivityEngine immediately.
  if (enabled) {
    hydrateLocalActivities(myGen);
  } else {
    localPair.set({ game: null, music: null });
  }
}

export function stopActivityWatcher(): void {
  watcherGen++;
  if (settingsListening) {
    settingsListening = false;
    window.removeEventListener('veilanon:settings-updated', onSettingsUpdated);
  }
  if (peerListener) {
    const pending = peerListener;
    peerListener = null;
    pending.then((unlisten) => unlisten()).catch(() => {});
  }
  if (presenceChangedUnlisten) {
    const pending = presenceChangedUnlisten;
    presenceChangedUnlisten = null;
    pending.then((unlisten) => unlisten()).catch(() => {});
  }
  if (resyncUnlisten) {
    const pending = resyncUnlisten;
    resyncUnlisten = null;
    pending.then((unlisten) => unlisten()).catch(() => {});
  }
  if (peerPruneTimer) {
    clearInterval(peerPruneTimer);
    peerPruneTimer = null;
  }
  if (localActivityUnlisten) {
    localActivityUnlisten();
    localActivityUnlisten = null;
  }
  lastSignature = '';
  localPair.set({ game: null, music: null });
}

export function resetActivityStore(): void {
  lastSignature = '';
  localPair.set({ game: null, music: null });
  peerPairs.set(new Map());
  peerUpdatedAt.clear();
  peerSummaries.set(new Map());
  artworkCache.clear();
  peerHistoryCache.clear();
}
