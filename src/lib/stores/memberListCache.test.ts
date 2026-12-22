import { describe, expect, it, vi, beforeEach } from 'vitest';
import { get } from 'svelte/store';
import type { MemberInfo, RoleInfo } from '$lib/api/tauri';
import {
  applyPresencePayloadToMembers,
  applySinglePresenceUpdate,
  clearMemberListCache,
  getCachedMembers,
  getCachedRoles,
  getMemberCacheKey,
  markRemoteSyncAt,
  memberCacheVersion,
  runDedupedMemberSync,
  setCachedMembers,
  setCachedRoles,
  shouldSkipThrottledSync,
  MEMBER_SYNC_THROTTLE_MS,
} from './memberListCache';

function makeMember(overrides: Partial<MemberInfo> = {}): MemberInfo {
  return {
    userId: 'user-1',
    username: 'alice',
    displayName: 'Alice',
    avatarHash: null,
    roleIds: [],
    onlineStatus: 'offline',
    isBot: false,
    ...overrides,
  };
}

function makeRole(overrides: Partial<RoleInfo> = {}): RoleInfo {
  return {
    id: 'role-1',
    spaceId: 'space-1',
    name: 'Member',
    color: null,
    permissions: [],
    position: 1,
    isDefault: false,
    ...overrides,
  };
}

describe('memberListCache', () => {
  beforeEach(() => {
    clearMemberListCache();
  });

  it('persists cached members and roles across clear/reuse lifecycle', () => {
    const key = getMemberCacheKey('space-1', null);
    expect(key).toBe('space-1');
    expect(getMemberCacheKey(null, 'dm-9')).toBe('dm:dm-9');

    const members = [makeMember()];
    const roles = [makeRole()];
    setCachedMembers(key!, members);
    setCachedRoles('space-1', roles);

    expect(getCachedMembers(key!)).toEqual(members);
    expect(getCachedRoles('space-1')).toEqual(roles);

    clearMemberListCache();
    expect(getCachedMembers(key!)).toBeUndefined();
    expect(getCachedRoles('space-1')).toBeUndefined();
  });

  it('throttles recent remote syncs unless forced or empty', () => {
    const key = 'space-1';
    const now = 10_000;
    markRemoteSyncAt(key, now);

    expect(shouldSkipThrottledSync(key, false, true, now + 500)).toBe(true);
    expect(shouldSkipThrottledSync(key, true, true, now + 500)).toBe(false);
    expect(shouldSkipThrottledSync(key, false, false, now + 500)).toBe(false);
    expect(shouldSkipThrottledSync(key, false, true, now + MEMBER_SYNC_THROTTLE_MS + 1)).toBe(false);
  });

  it('deduplicates concurrent in-flight remote syncs for the same key', async () => {
    let calls = 0;
    const fetcher = vi.fn(async () => {
      calls += 1;
      await new Promise((r) => setTimeout(r, 15));
      return { members: [makeMember()], roles: [makeRole()] };
    });

    const [a, b] = await Promise.all([
      runDedupedMemberSync('space-1', fetcher),
      runDedupedMemberSync('space-1', fetcher),
    ]);

    expect(calls).toBe(1);
    expect(a.members).toHaveLength(1);
    expect(b.roles).toHaveLength(1);
  });

  it('updates member online status in-place from presence payloads while ignoring bots', () => {
    const humanA = makeMember({ userId: 'u-a', onlineStatus: 'offline' });
    const humanB = makeMember({ userId: 'u-b', onlineStatus: 'online' });
    const bot = makeMember({ userId: 'bot-1', onlineStatus: 'online', isBot: true });

    const single = applySinglePresenceUpdate([humanA, bot], 'u-a', 'dnd');
    expect(single.changed).toBe(true);
    expect(single.next[0].onlineStatus).toBe('dnd');

    const botAttempt = applySinglePresenceUpdate(single.next, 'bot-1', 'offline');
    expect(botAttempt.changed).toBe(false);
    expect(botAttempt.next[1].onlineStatus).toBe('online');

    const diff = applyPresencePayloadToMembers([humanA, humanB, bot], {
      joins: { 'u-a': { metas: [{ user_id: 'u-a', status: 'away' }] } },
      leaves: { 'u-b': { metas: [{ user_id: 'u-b', status: 'online' }] } },
    });
    expect(diff.recognized).toBe(true);
    expect(diff.changed).toBe(true);
    expect(diff.next.find((m) => m.userId === 'u-a')?.onlineStatus).toBe('away');
    expect(diff.next.find((m) => m.userId === 'u-b')?.onlineStatus).toBe('offline');
  });

  it('bumps memberCacheVersion when cached members change or clear', () => {
    const start = get(memberCacheVersion);
    setCachedMembers('space-1', [makeMember()]);
    const afterSet = get(memberCacheVersion);
    expect(afterSet).toBeGreaterThan(start);

    clearMemberListCache();
    expect(get(memberCacheVersion)).toBeGreaterThan(afterSet);
  });
});
