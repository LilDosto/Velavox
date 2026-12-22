import { describe, expect, it } from 'vitest';
import { get } from 'svelte/store';
import {
  PEER_ACTIVITY_TTL_MS,
  agePeerActivitiesOnResync,
  cachePeerActivitySummary,
  getCachedPeerActivitySummary,
  handlePeerPresenceStatus,
  localActivities,
  localActivity,
  peerActivities,
  peerActivity,
  peerActivitySummaries,
  pruneStalePeerActivities,
  resetActivityStore,
  setPeerActivity,
} from './activity';

const summary = {
  recentGames: [{ name: 'Stardew Valley', totalMinutes: 27, lastPlayedAt: 1, coverUrl: null }],
  topGames: [],
  recentTracks: [],
  topTracks: [],
};

describe('peer activity history', () => {
  it('keeps the persisted summary after the live game session ends', () => {
    resetActivityStore();
    setPeerActivity('u1', { kind: 'playing', name: 'Stardew Valley' }, summary);
    expect(get(peerActivitySummaries).get('u1')?.recentGames[0].name).toBe('Stardew Valley');
    setPeerActivity('u1', null);
    expect(get(peerActivitySummaries).get('u1')?.recentGames[0].name).toBe('Stardew Valley');
  });

  it('does not cache empty summaries so persisted history is re-fetched', () => {
    cachePeerActivitySummary('u2', { recentGames: [], topGames: [], recentTracks: [], topTracks: [] });
    expect(getCachedPeerActivitySummary('u2')).toBeNull();
    cachePeerActivitySummary('u3', summary);
    expect(getCachedPeerActivitySummary('u3')?.recentGames[0].name).toBe('Stardew Valley');
  });

  it('tracks simultaneous game and music without overwriting each other and supports legacy single payloads', () => {
    resetActivityStore();
    const game = { kind: 'playing' as const, name: 'Counter-Strike 2', startedAt: 100 };
    const music = { kind: 'listening' as const, name: 'Nightcall', detail: 'Kavinsky', startedAt: 200 };

    setPeerActivity('u4', game, undefined, { game, music });
    expect(get(peerActivities).get('u4')).toEqual({ game, music });
    expect(get(peerActivity).get('u4')).toEqual(game);

    // Stopping game promotes music to primary while preserving music slot
    setPeerActivity('u4', music, undefined, { game: null, music });
    expect(get(peerActivities).get('u4')).toEqual({ game: null, music });
    expect(get(peerActivity).get('u4')).toEqual(music);

    // Legacy single-activity payload routing by kind
    setPeerActivity('u5', { kind: 'listening', name: 'Starboy', detail: 'The Weeknd', startedAt: 300 });
    expect(get(peerActivities).get('u5')?.game).toBeNull();
    expect(get(peerActivities).get('u5')?.music?.name).toBe('Starboy');

    setPeerActivity('u6', { kind: 'playing', name: 'Minecraft', startedAt: 400 });
    expect(get(peerActivities).get('u6')?.game?.name).toBe('Minecraft');
    expect(get(peerActivities).get('u6')?.music).toBeNull();

    resetActivityStore();
    expect(get(peerActivities).size).toBe(0);
    expect(get(peerActivity).size).toBe(0);
    expect(get(localActivities)).toEqual({ game: null, music: null });
    expect(get(localActivity)).toBeNull();
  });

  it('clears peer activity immediately on explicit null dual payload while keeping summary', () => {
    resetActivityStore();
    const game = { kind: 'playing' as const, name: 'VALORANT', startedAt: 100 };
    const music = { kind: 'listening' as const, name: 'Starboy', detail: 'The Weeknd', startedAt: 200 };

    setPeerActivity('u7', game, summary, { game, music });
    expect(get(peerActivities).get('u7')).toEqual({ game, music });

    setPeerActivity('u7', null, summary, { game: null, music: null });
    expect(get(peerActivities).has('u7')).toBe(false);
    expect(get(peerActivity).has('u7')).toBe(false);
    expect(get(peerActivitySummaries).get('u7')?.recentGames[0].name).toBe('Stardew Valley');
  });

  it('expires stale peer activities after PEER_ACTIVITY_TTL_MS unless refreshed by rebroadcast', () => {
    resetActivityStore();
    const game = { kind: 'playing' as const, name: 'Minecraft', startedAt: 500 };

    setPeerActivity('u8', game, summary, { game, music: null }, 1_000);
    pruneStalePeerActivities(1_000 + PEER_ACTIVITY_TTL_MS - 1_000);
    expect(get(peerActivities).get('u8')?.game?.name).toBe('Minecraft');

    // Rebroadcast refreshes TTL.
    setPeerActivity('u8', game, summary, { game, music: null }, 1_000 + 20_000);
    pruneStalePeerActivities(1_000 + PEER_ACTIVITY_TTL_MS + 5_000);
    expect(get(peerActivities).get('u8')?.game?.name).toBe('Minecraft');

    // Without another rebroadcast past PEER_ACTIVITY_TTL_MS, live activity clears cleanly.
    pruneStalePeerActivities(1_000 + 20_000 + PEER_ACTIVITY_TTL_MS + 1);
    expect(get(peerActivities).has('u8')).toBe(false);
    expect(get(peerActivitySummaries).get('u8')?.recentGames[0].name).toBe('Stardew Valley');
  });

  it('clears peer activity on offline/invisible presence and ages entries on resync', () => {
    resetActivityStore();
    const music = { kind: 'listening' as const, name: 'Nightcall', detail: 'Kavinsky', startedAt: 900 };

    setPeerActivity('u9', music, undefined, { game: null, music }, 10_000);
    handlePeerPresenceStatus('u9', 'online');
    expect(get(peerActivities).has('u9')).toBe(true);

    handlePeerPresenceStatus('u9', 'invisible');
    expect(get(peerActivities).has('u9')).toBe(false);

    setPeerActivity('u10', music, undefined, { game: null, music }, 50_000);
    agePeerActivitiesOnResync(50_000);
    pruneStalePeerActivities(50_000 + 35_001);
    expect(get(peerActivities).has('u10')).toBe(false);
  });

  it('preserves existing summary on empty public payload and wipes only on explicit isPublic=false', () => {
    resetActivityStore();
    const emptySummary = { recentGames: [], topGames: [], recentTracks: [], topTracks: [] };

    setPeerActivity('u11', null, summary, { game: null, music: null }, 1_000, true);
    expect(get(peerActivitySummaries).get('u11')?.recentGames[0].name).toBe('Stardew Valley');
    expect(getCachedPeerActivitySummary('u11', true)?.recentGames[0].name).toBe('Stardew Valley');

    // Empty summary while is_public is true (or omitted) must NOT overwrite existing history
    setPeerActivity('u11', null, emptySummary, { game: null, music: null }, 2_000, true);
    expect(get(peerActivitySummaries).get('u11')?.recentGames[0].name).toBe('Stardew Valley');
    expect(getCachedPeerActivitySummary('u11', true)?.recentGames[0].name).toBe('Stardew Valley');

    setPeerActivity('u11', null, emptySummary, { game: null, music: null }, 3_000, undefined);
    expect(get(peerActivitySummaries).get('u11')?.recentGames[0].name).toBe('Stardew Valley');

    // Explicit isPublic === false clears both live store and cached summary
    setPeerActivity('u11', null, emptySummary, { game: null, music: null }, 4_000, false);
    expect(get(peerActivitySummaries).has('u11')).toBe(false);
    expect(getCachedPeerActivitySummary('u11', true)).toBeNull();
  });
});
