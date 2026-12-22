import { describe, expect, it } from 'vitest';
import {
  VOICE_PRESENCE_TTL_MS,
  VOICE_ROOM_RECONCILE_GRACE_MS,
  pruneStaleVoicePresence,
  reconcileVoicePresenceWithRoom,
} from './voicePresence';

describe('voicePresence TTL pruning and LiveKit room reconciliation', () => {
  it('drops stale voice_presence entries older than TTL while keeping fresh peers', () => {
    const now = 200_000;
    const map = {
      'ch-1': [
        { id: 'fresh-peer', lastSeen: now - 15_000 },
        { id: 'ghost-peer', lastSeen: now - VOICE_PRESENCE_TTL_MS - 1_000 },
      ],
      'ch-2': [
        { id: 'only-ghost', lastSeen: now - VOICE_PRESENCE_TTL_MS - 500 },
      ],
    };

    const pruned = pruneStaleVoicePresence(map, now);
    expect(pruned).toEqual({
      'ch-1': [{ id: 'fresh-peer', lastSeen: now - 15_000 }],
    });
    expect(pruneStaleVoicePresence(pruned!, now)).toBeNull();
  });

  it('evicts ghosts in the active channel not present in the authoritative LiveKit room', () => {
    const now = 300_000;
    const map = {
      'ch-voice': [
        { id: 'real-peer', lastSeen: now - 20_000 },
        { id: 'ghost-peer', lastSeen: now - 10_000 },
        { id: 'just-joined', lastSeen: now - 1_000 },
      ],
      'ch-other': [
        { id: 'other-room-peer', lastSeen: now - 10_000 },
      ],
    };

    const liveIds = new Set(['real-peer']);
    const next = reconcileVoicePresenceWithRoom(
      map,
      'ch-voice',
      liveIds,
      now,
      VOICE_ROOM_RECONCILE_GRACE_MS,
    );

    expect(next).toEqual({
      'ch-voice': [
        { id: 'real-peer', lastSeen: now - 20_000 },
        { id: 'just-joined', lastSeen: now - 1_000 },
      ],
      'ch-other': [
        { id: 'other-room-peer', lastSeen: now - 10_000 },
      ],
    });
  });

  it('deletes the channel key cleanly when all cached entries are ghosts', () => {
    const now = 400_000;
    const map = {
      'ch-empty': [{ id: 'ghost-1', lastSeen: now - 15_000 }],
    };
    const next = reconcileVoicePresenceWithRoom(map, 'ch-empty', new Set(), now);
    expect(next).toEqual({});
  });

  it('M3: post-grace sweep evicts ghosts that were shielded inside the 3.5s grace window', () => {
    const joinedAt = 500_000;
    const map = {
      'ch-voice': [
        { id: 'real-peer', lastSeen: joinedAt - 1_000 },
        { id: 'fresh-ghost', lastSeen: joinedAt - 500 },
      ],
    };
    const liveIds = new Set(['real-peer']);

    // Inside grace window: fresh-ghost is temporarily retained.
    const duringGrace = reconcileVoicePresenceWithRoom(
      map,
      'ch-voice',
      liveIds,
      joinedAt,
      VOICE_ROOM_RECONCILE_GRACE_MS,
    );
    expect(duringGrace).toBeNull();

    // Once grace expires (VOICE_ROOM_RECONCILE_GRACE_MS + 150ms), follow-up sweep evicts it.
    const afterGrace = reconcileVoicePresenceWithRoom(
      map,
      'ch-voice',
      liveIds,
      joinedAt + VOICE_ROOM_RECONCILE_GRACE_MS + 150,
      VOICE_ROOM_RECONCILE_GRACE_MS,
    );
    expect(afterGrace).toEqual({
      'ch-voice': [{ id: 'real-peer', lastSeen: joinedAt - 1_000 }],
    });
  });
});
