import { writable } from 'svelte/store';
import type { MemberInfo, PresenceStatus, RoleInfo } from '$lib/api/tauri';

const memberCache = new Map<string, MemberInfo[]>();
const roleCache = new Map<string, RoleInfo[]>();
const lastRemoteSyncAt = new Map<string, number>();
const inFlightRemote = new Map<string, Promise<{ members: MemberInfo[]; roles: RoleInfo[] }>>();

/** Bumped whenever cached space members change so passive readers (MessageItem) re-derive reactively. */
export const memberCacheVersion = writable(0);

export const MEMBER_SYNC_THROTTLE_MS = 1500;

export function getMemberCacheKey(spaceId: string | null, groupDmId: string | null): string | null {
  if (spaceId) return spaceId;
  if (groupDmId) return `dm:${groupDmId}`;
  return null;
}

export function getCachedMembers(cacheKey: string): MemberInfo[] | undefined {
  return memberCache.get(cacheKey);
}

export function setCachedMembers(cacheKey: string, list: MemberInfo[]): void {
  memberCache.set(cacheKey, list);
  memberCacheVersion.update((v) => v + 1);
}

export function getCachedRoles(spaceId: string): RoleInfo[] | undefined {
  return roleCache.get(spaceId);
}

export function setCachedRoles(spaceId: string, list: RoleInfo[]): void {
  roleCache.set(spaceId, list);
}

export function getLastRemoteSyncAt(cacheKey: string): number {
  return lastRemoteSyncAt.get(cacheKey) ?? 0;
}

export function markRemoteSyncAt(cacheKey: string, now = Date.now()): void {
  lastRemoteSyncAt.set(cacheKey, now);
}

export function shouldSkipThrottledSync(
  cacheKey: string,
  force: boolean,
  hasCachedData: boolean,
  now = Date.now()
): boolean {
  if (force || !hasCachedData) return false;
  return now - getLastRemoteSyncAt(cacheKey) < MEMBER_SYNC_THROTTLE_MS;
}

/**
 * Deduplicates concurrent remote member+role refreshes for the same server/DM key.
 */
export function runDedupedMemberSync(
  cacheKey: string,
  fetcher: () => Promise<{ members: MemberInfo[]; roles: RoleInfo[] }>
): Promise<{ members: MemberInfo[]; roles: RoleInfo[] }> {
  const existing = inFlightRemote.get(cacheKey);
  if (existing) return existing;

  const task = fetcher().finally(() => {
    if (inFlightRemote.get(cacheKey) === task) {
      inFlightRemote.delete(cacheKey);
    }
  });
  inFlightRemote.set(cacheKey, task);
  return task;
}

export function clearMemberListCache(): void {
  memberCache.clear();
  roleCache.clear();
  lastRemoteSyncAt.clear();
  inFlightRemote.clear();
  memberCacheVersion.update((v) => v + 1);
}

const VALID_PRESENCE = new Set<PresenceStatus>(['online', 'away', 'dnd', 'offline']);

function normalizePresenceStatus(raw: unknown, fallback: PresenceStatus = 'online'): PresenceStatus {
  if (typeof raw !== 'string') return fallback;
  if (raw === 'invisible') return 'offline';
  return VALID_PRESENCE.has(raw as PresenceStatus) ? (raw as PresenceStatus) : fallback;
}

export function applySinglePresenceUpdate(
  list: MemberInfo[],
  userId: string,
  status: PresenceStatus
): { next: MemberInfo[]; changed: boolean } {
  let changed = false;
  const next = list.map((m) => {
    if (m.userId === userId && !m.isBot && m.onlineStatus !== status) {
      changed = true;
      return { ...m, onlineStatus: status };
    }
    return m;
  });
  return { next: changed ? next : list, changed };
}

/**
 * Applies `veilanon:presence` (presence_state / presence_diff / flat event)
 * in-place so global heartbeats never force full `members_list` HTTP syncs.
 */
export function applyPresencePayloadToMembers(
  list: MemberInfo[],
  payload: unknown
): { next: MemberInfo[]; changed: boolean; recognized: boolean } {
  if (!payload || typeof payload !== 'object') {
    return { next: list, changed: false, recognized: false };
  }

  const record = payload as Record<string, unknown>;
  const updates = new Map<string, PresenceStatus>();

  const directUid = record.user_id ?? record.userId;
  if (typeof directUid === 'string' && directUid.length > 0) {
    updates.set(directUid, normalizePresenceStatus(record.status, 'online'));
  }

  const collectGroup = (
    group: unknown,
    fallbackStatus: PresenceStatus,
    forceStatus = false
  ) => {
    if (!group || typeof group !== 'object') return false;
    let found = false;
    for (const [key, entry] of Object.entries(group as Record<string, unknown>)) {
      if (!entry || typeof entry !== 'object') continue;
      const metas = (entry as { metas?: unknown }).metas;
      if (Array.isArray(metas) && metas.length > 0) {
        const meta = metas[0] as { user_id?: unknown; userId?: unknown; status?: unknown };
        const uid =
          typeof meta?.user_id === 'string'
            ? meta.user_id
            : typeof meta?.userId === 'string'
              ? meta.userId
              : key;
        if (uid) {
          found = true;
          updates.set(
            uid,
            forceStatus ? fallbackStatus : normalizePresenceStatus(meta?.status, fallbackStatus)
          );
        }
      } else if (key) {
        found = true;
        updates.set(key, fallbackStatus);
      }
    }
    return found;
  };

  let recognized = updates.size > 0;
  if ('joins' in record || 'leaves' in record) {
    // Process leaves first (forcing offline regardless of stale meta.status) so a simultaneous join wins.
    if (collectGroup(record.leaves, 'offline', true)) recognized = true;
    if (collectGroup(record.joins, 'online', false)) recognized = true;
  } else if (!recognized) {
    // Phoenix `presence_state` map keyed by presence key -> `{ metas: [...] }`
    if (collectGroup(record, 'online', false)) recognized = true;
  }

  if (updates.size === 0) {
    return { next: list, changed: false, recognized };
  }

  let changed = false;
  const next = list.map((m) => {
    if (m.isBot) return m;
    const status = updates.get(m.userId);
    if (status && m.onlineStatus !== status) {
      changed = true;
      return { ...m, onlineStatus: status };
    }
    return m;
  });

  return { next: changed ? next : list, changed, recognized };
}
