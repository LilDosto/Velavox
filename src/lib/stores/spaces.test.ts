import { beforeEach, describe, expect, it, vi } from 'vitest';
import { spaceApi, type SpaceInfo } from '$lib/api/tauri';
import { spaceStore, type Channel } from './spaces';

function makeChannel(overrides: Partial<Channel> = {}): Channel {
  return {
    id: 'ch-1',
    spaceId: 'sp-1',
    name: 'genel',
    channelType: 'text',
    position: 0,
    isNsfw: false,
    isE2ee: true,
    unreadCount: 0,
    mentioned: false,
    mentionCount: 0,
    lastMessageId: 'm-1',
    lastReadMessageId: null,
    lastReadAt: 0,
    topic: null,
    slowModeSeconds: 0,
    avatarHash: null,
    peerId: null,
    onlineStatus: null,
    isPrivate: false,
    ...overrides,
  };
}

function makeDm(overrides: Partial<Channel> = {}): Channel {
  return makeChannel({
    id: 'dm-1',
    spaceId: null,
    name: 'Alice',
    channelType: 'dm',
    peerId: 'u-alice',
    onlineStatus: 'online',
    lastMessageId: 'dm-m-1',
    lastReadMessageId: 'dm-m-1',
    ...overrides,
  });
}

describe('spaceStore no-op emission guards', () => {
  beforeEach(() => {
    spaceStore.reset();
  });

  it('skips emitting in markRead when the channel is already read with the same watermark', () => {
    spaceStore.setChannels('sp-1', [
      makeChannel({ id: 'ch-1', unreadCount: 3, mentionCount: 1, mentioned: true, lastMessageId: 'm-5' }),
    ]);

    let emissions = 0;
    const unsub = spaceStore.subscribe(() => {
      emissions += 1;
    });
    try {
      expect(emissions).toBe(1); // initial subscribe notification

      // First markRead clears unread and updates lastReadMessageId -> emits once.
      spaceStore.markRead('ch-1', 'm-5');
      expect(emissions).toBe(2);

      // Repeated markRead with already-read state -> 0 extra emissions.
      spaceStore.markRead('ch-1', 'm-5');
      spaceStore.markRead('ch-1');
      expect(emissions).toBe(2);

      // Non-existent channel -> 0 emissions.
      spaceStore.markRead('ch-unknown', 'm-1');
      expect(emissions).toBe(2);

      // Advancing watermark emits once.
      spaceStore.markRead('ch-1', 'm-6');
      expect(emissions).toBe(3);
    } finally {
      unsub();
    }
  });

  it('skips emitting in setDmChannels when the normalized DM list has not changed', () => {
    spaceStore.setDmChannels([makeDm()]);

    let emissions = 0;
    const unsub = spaceStore.subscribe(() => {
      emissions += 1;
    });
    try {
      expect(emissions).toBe(1);

      // Fresh array and fresh object with identical values -> 0 extra emissions.
      spaceStore.setDmChannels([makeDm()]);
      expect(emissions).toBe(1);

      // Changing a visible field (onlineStatus) emits once.
      spaceStore.setDmChannels([makeDm({ onlineStatus: 'away' })]);
      expect(emissions).toBe(2);

      // Adding a new DM emits once, and repeating it emits 0 times.
      spaceStore.setDmChannels([
        makeDm({ onlineStatus: 'away' }),
        makeDm({ id: 'dm-2', name: 'Bob', peerId: 'u-bob', lastMessageId: 'm-2', lastReadMessageId: 'm-2' }),
      ]);
      expect(emissions).toBe(3);

      spaceStore.setDmChannels([
        makeDm({ onlineStatus: 'away' }),
        makeDm({ id: 'dm-2', name: 'Bob', peerId: 'u-bob', lastMessageId: 'm-2', lastReadMessageId: 'm-2' }),
      ]);
      expect(emissions).toBe(3);
    } finally {
      unsub();
    }
  });

  it('skips emitting in loadSpaces when space list and bannerHash are unchanged, and emits when banner changes', async () => {
    const baseSpace: SpaceInfo = {
      id: 'sp-1',
      name: 'LD Chat',
      iconHash: 'icon-1',
      bannerHash: 'banner-1',
      ownerId: 'u-1',
      memberCount: 5,
      isOwner: true,
      myRoles: ['admin'],
      description: 'Test',
      customLink: null,
    };
    const spy = vi.spyOn(spaceApi, 'list').mockResolvedValue([{ ...baseSpace, myRoles: [...baseSpace.myRoles] }]);

    try {
      await spaceStore.loadSpaces();

      let emissions = 0;
      let latestBanner: string | null | undefined = null;
      const unsub = spaceStore.subscribe((s) => {
        emissions += 1;
        latestBanner = s.spaces[0]?.bannerHash;
      });
      try {
        expect(emissions).toBe(1);
        expect(latestBanner).toBe('banner-1');

        // Background refresh with identical values (including fresh myRoles array) -> 0 emissions.
        spy.mockResolvedValueOnce([{ ...baseSpace, myRoles: ['admin'] }]);
        await spaceStore.loadSpaces();
        expect(emissions).toBe(1);

        // Banner change triggers a single store emission with the new hash.
        spy.mockResolvedValueOnce([{ ...baseSpace, bannerHash: 'banner-2', myRoles: ['admin'] }]);
        await spaceStore.loadSpaces();
        expect(emissions).toBe(2);
        expect(latestBanner).toBe('banner-2');
      } finally {
        unsub();
      }
    } finally {
      spy.mockRestore();
    }
  });
});
