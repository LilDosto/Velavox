/**
 * Pure ephemeral `voice_presence` ghost-pruning & LiveKit room reconciliation
 * helpers used by `ChannelList.svelte`.
 */

/** Active voice clients refresh their presence broadcast every 20 seconds. */
export const VOICE_PRESENCE_HEARTBEAT_MS = 20_000;

/** Entries older than 65 seconds without a heartbeat are dropped as stale ghosts. */
export const VOICE_PRESENCE_TTL_MS = 65_000;

/**
 * Grace window when reconciling against LiveKit `remoteParticipants` so a peer
 * whose `voice_presence: join` arrived slightly ahead of LiveKit's room event
 * is not prematurely evicted.
 */
export const VOICE_ROOM_RECONCILE_GRACE_MS = 3_500;

export interface VoicePresenceEntryLike {
  id: string;
  lastSeen: number;
}

/** Remove entries whose `lastSeen` is older than `ttlMs`. Returns `null` when unchanged. */
export function pruneStaleVoicePresence<T extends VoicePresenceEntryLike>(
  map: Record<string, T[]>,
  nowMs: number = Date.now(),
  ttlMs: number = VOICE_PRESENCE_TTL_MS,
): Record<string, T[]> | null {
  const cutoff = nowMs - ttlMs;
  let changed = false;
  const next: Record<string, T[]> = {};
  for (const [cid, list] of Object.entries(map)) {
    const fresh = list.filter((u) => u.lastSeen >= cutoff);
    if (fresh.length !== list.length) changed = true;
    if (fresh.length > 0) next[cid] = fresh;
  }
  return changed ? next : null;
}

/**
 * Reconcile the cached `remoteVoiceUsers` map for `activeChannelId` against the
 * authoritative LiveKit room participant IDs. Any user listed in
 * `map[activeChannelId]` who is NOT in `liveParticipantIds` (and whose last
 * broadcast is older than `graceMs`) is evicted immediately as a ghost.
 * Returns `null` when nothing changed.
 */
export function reconcileVoicePresenceWithRoom<T extends VoicePresenceEntryLike>(
  map: Record<string, T[]>,
  activeChannelId: string,
  liveParticipantIds: ReadonlySet<string>,
  nowMs: number = Date.now(),
  graceMs: number = VOICE_ROOM_RECONCILE_GRACE_MS,
): Record<string, T[]> | null {
  const list = map[activeChannelId];
  if (!list || list.length === 0) return null;

  const filtered = list.filter((u) => {
    const bareId = u.id.replace(/^bot-/, '');
    if (liveParticipantIds.has(u.id) || liveParticipantIds.has(bareId)) {
      return true;
    }
    // Keep very recently joined peers briefly while LiveKit completes signaling.
    return nowMs - u.lastSeen < graceMs;
  });

  if (filtered.length === list.length) return null;

  const next: Record<string, T[]> = { ...map };
  if (filtered.length > 0) {
    next[activeChannelId] = filtered;
  } else {
    delete next[activeChannelId];
  }
  return next;
}
