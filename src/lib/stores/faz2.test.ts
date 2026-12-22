import { beforeEach, describe, expect, it, vi } from 'vitest';
import { get } from 'svelte/store';

function installBrowserGlobals() {
  const storage = new Map<string, string>();
  const mockStorage: Storage = {
    get length() {
      return storage.size;
    },
    key: (i: number) => [...storage.keys()][i] ?? null,
    getItem: (k: string) => storage.get(k) ?? null,
    setItem: (k: string, v: string) => {
      storage.set(k, v);
    },
    removeItem: (k: string) => {
      storage.delete(k);
    },
    clear: () => {
      storage.clear();
    },
  };
  Object.defineProperty(globalThis, 'localStorage', { value: mockStorage, configurable: true });
  Object.defineProperty(globalThis, 'window', {
    value: {
      __TAURI_INTERNALS__: {},
      localStorage: mockStorage,
      addEventListener() {},
      removeEventListener() {},
    },
    configurable: true,
  });
}

installBrowserGlobals();

const tauriMocks = vi.hoisted(() => {
  const invoke = vi.fn(async () => []);
  const broadcastHandlers = new Set<(event: { payload: Record<string, unknown> }) => void>();
  const listen = vi.fn(
    async (eventName: string, cb: (event: { payload: Record<string, unknown> }) => void) => {
      if (eventName === 'veilanon:broadcast') {
        broadcastHandlers.add(cb);
        return () => {
          broadcastHandlers.delete(cb);
        };
      }
      return () => {};
    }
  );
  return { invoke, listen, broadcastHandlers };
});

const apiMocks = vi.hoisted(() => {
  const loadChannelsDeferreds: Array<{ resolve: (chs: any[]) => void }> = [];
  const loadDmsDeferreds: Array<{ resolve: (dms: any[]) => void }> = [];
  return {
    loadChannelsDeferreds,
    loadDmsDeferreds,
    spaceApi: {
      list: vi.fn(async () => []),
      create: vi.fn(),
      delete: vi.fn(),
      leave: vi.fn(),
    },
    channelApi: {
      list: vi.fn(
        () =>
          new Promise<any[]>((resolve) => {
            loadChannelsDeferreds.push({ resolve });
          })
      ),
      listAllLocal: vi.fn(async () => []),
      create: vi.fn(),
      delete: vi.fn(),
      markRead: vi.fn(async () => undefined),
    },
    dmApi: {
      list: vi.fn(
        () =>
          new Promise<any[]>((resolve) => {
            loadDmsDeferreds.push({ resolve });
          })
      ),
      open: vi.fn(async (peerId: string) => ({
        id: `dm-${peerId}`,
        spaceId: null,
        name: `Peer ${peerId}`,
        channelType: 'dm' as const,
        position: 0,
        isNsfw: false,
        isE2ee: true,
        unreadCount: 0,
        mentioned: false,
        mentionCount: 0,
        lastMessageId: null,
        peerId,
        onlineStatus: 'online',
      })),
    },
    inviteApi: {},
    mlsApi: {
      syncSpace: vi.fn(async () => undefined),
    },
    presenceApi: {
      set: vi.fn(async () => undefined),
    },
    friendApi: {
      list: vi.fn(async (): Promise<any[]> => []),
      add: vi.fn(),
      accept: vi.fn(),
      reject: vi.fn(),
      cancel: vi.fn(),
      remove: vi.fn(),
      block: vi.fn(),
      unblock: vi.fn(),
    },
  };
});

const notifMocks = vi.hoisted(() => ({
  toastStore: {
    notifyFriendRequest: vi.fn(async () => undefined),
    success: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
  },
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: tauriMocks.invoke,
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: tauriMocks.listen,
}));

vi.mock('$lib/api/tauri', () => ({
  spaceApi: apiMocks.spaceApi,
  channelApi: apiMocks.channelApi,
  dmApi: apiMocks.dmApi,
  inviteApi: apiMocks.inviteApi,
  mlsApi: apiMocks.mlsApi,
  presenceApi: apiMocks.presenceApi,
  friendApi: apiMocks.friendApi,
}));

vi.mock('./notifications', () => ({
  toastStore: notifMocks.toastStore,
  syncNotificationUiStateToRust: vi.fn(async () => undefined),
}));

vi.mock('./auth', async () => {
  const { writable } = await import('svelte/store');
  return {
    authStore: writable({
      isAuthenticated: true,
      identity: { id: 'me-1', username: 'me', displayName: 'Me' },
    }),
  };
});

vi.mock('$lib/bots/api', () => ({
  BotApiError: class BotApiError extends Error {},
  botErrorMessage: () => '',
  dispatchBotCommand: vi.fn(),
  listCommands: vi.fn(async () => []),
  parseSlashCommand: vi.fn(() => null),
}));

vi.mock('$lib/utils/theme-apply', () => ({
  applyThemeTokensToDom: vi.fn(),
  applyCustomCssNode: vi.fn(),
}));

vi.mock('$lib/utils/css-sanitizer', () => ({
  sanitizeCss: (css: string) => css,
}));

import { spaceStore } from './spaces';
import { uiStore } from './ui';
import { friendsStore, normalizeFriendInput } from './friends';
import { messageStore, saveChannelCache } from './messages';
import { shouldHandleMlsWelcomeEvent } from '$lib/utils/mlsEvents';

describe('Faz 2 regression suite', () => {
  beforeEach(() => {
    localStorage.clear();
    spaceStore.reset();
    friendsStore.reset();
    messageStore.reset();
    apiMocks.loadChannelsDeferreds.length = 0;
    apiMocks.loadDmsDeferreds.length = 0;
    vi.clearAllMocks();
    tauriMocks.broadcastHandlers.clear();
  });

  it('uiStore.navigateSpace cancels stale channel load when user switches to a DM mid-flight', async () => {
    const navPromise = uiStore.navigateSpace('sp-1');
    expect(get(uiStore).activeSpaceId).toBe('sp-1');

    // User immediately opens a DM while space channels are still loading
    uiStore.navigateDm('dm-peer-9');
    expect(get(uiStore).activeDmId).toBe('dm-peer-9');
    expect(get(uiStore).activeSpaceId).toBeNull();

    // Late channel list response must NOT hijack activeDmId back into the space
    expect(apiMocks.loadChannelsDeferreds.length).toBe(1);
    apiMocks.loadChannelsDeferreds[0].resolve([
      {
        id: 'ch-genel',
        spaceId: 'sp-1',
        name: 'genel',
        channelType: 'text',
        position: 0,
        isNsfw: false,
        isE2ee: true,
        unreadCount: 0,
        mentioned: false,
        lastMessageId: null,
      },
    ]);
    await navPromise;

    const state = get(uiStore);
    expect(state.activeDmId).toBe('dm-peer-9');
    expect(state.activeSpaceId).toBeNull();
    expect(state.activeChannelId).toBeNull();
  });

  it('spaceStore.openDirectMessage preserves newly opened DM across an in-flight stale loadDms and unhides unhydrated DM on unread', async () => {
    // 1. Start a DM list fetch that lags behind and returns stale empty list
    const staleLoadPromise = spaceStore.loadDms();
    expect(apiMocks.loadDmsDeferreds.length).toBe(1);

    // 2. Open DM while stale loadDms is still in flight (queues trailing loadDms too)
    const opened = await spaceStore.openDirectMessage('peer-77');
    expect(opened.id).toBe('dm-peer-77');
    expect(get(spaceStore).dmChannels.some((c) => c.id === 'dm-peer-77')).toBe(true);

    // 3. Stale loadDms resolves with [] — recentlyOpenedDms keeps dm-peer-77 intact
    apiMocks.loadDmsDeferreds[0].resolve([]);
    await staleLoadPromise;
    expect(get(spaceStore).dmChannels.some((c) => c.id === 'dm-peer-77')).toBe(true);

    // Trailing queued loadDms resolves with the real server copy
    await Promise.resolve();
    if (apiMocks.loadDmsDeferreds.length > 1) {
      apiMocks.loadDmsDeferreds[1].resolve([opened]);
      await Promise.resolve();
    }

    // 4. Unread snapshot for a hidden DM that isn't hydrated in dmChannels yet must unhide it and trigger loadDms
    spaceStore.hideDm('dm-hidden-new');
    expect(get(spaceStore).hiddenDmIds).toContain('dm-hidden-new');
    spaceStore.applyChannelUnreadSnapshot('dm-hidden-new', 2, 1, true, 'msg-1');
    expect(get(spaceStore).hiddenDmIds).not.toContain('dm-hidden-new');
    expect(apiMocks.dmApi.list).toHaveBeenCalled();
  });

  it('normalizeFriendInput avoids Turkish uppercase dotted-I index shifting in share URLs', () => {
    expect(normalizeFriendInput('https://TTMADETHAT.SHOP/İ/u/alice?ref=1')).toBe('alice');
    expect(normalizeFriendInput('https://ttmadethat.shop/u/İbrahim')).toBe('İbrahim');
    expect(normalizeFriendInput('  @Bob  ')).toBe('Bob');
  });

  it('friendsStore broadcast ignores missing target_id and suppresses notifications from locally blocked senders', async () => {
    apiMocks.friendApi.list.mockResolvedValueOnce([
      {
        userId: 'blocked-u',
        username: 'troll',
        displayName: 'Troll',
        avatarHash: null,
        profileGradient: null,
        status: 'blocked',
        onlineStatus: 'offline',
        totalGameSeconds: 0,
        totalMusicSeconds: 0,
        showActivityBadges: false,
        uniqueGamesCount: 0,
        uniqueArtistsCount: 0,
      },
    ]);
    await friendsStore.load(true);
    const stop = friendsStore.initRealtime(() => 'me-1');
    // Allow async listen(...) promise to register handler
    await Promise.resolve();
    await Promise.resolve();

    expect(tauriMocks.broadcastHandlers.size).toBe(1);
    const [handler] = [...tauriMocks.broadcastHandlers];

    // Missing target_id must be ignored even if action is incoming
    handler({
      payload: {
        type: 'friend_request',
        action: 'incoming',
        sender_id: 'stranger-1',
        sender_username: 'stranger',
      },
    });
    expect(notifMocks.toastStore.notifyFriendRequest).not.toHaveBeenCalled();

    // Blocked sender targeting me must be suppressed
    handler({
      payload: {
        type: 'friend_request',
        action: 'incoming',
        sender_id: 'blocked-u',
        sender_username: 'troll',
        target_id: 'me-1',
      },
    });
    expect(notifMocks.toastStore.notifyFriendRequest).not.toHaveBeenCalled();

    // Legitimate incoming request targeting me triggers notification
    handler({
      payload: {
        type: 'friend_request',
        action: 'incoming',
        sender_id: 'alice-1',
        sender_username: 'alice',
        target_id: 'me-1',
      },
    });
    expect(notifMocks.toastStore.notifyFriendRequest).toHaveBeenCalledTimes(1);

    stop();
  });

  it('shouldHandleMlsWelcomeEvent accepts welcome_request broadcasts regardless of requester user_id', () => {
    expect(
      shouldHandleMlsWelcomeEvent(
        { channel_id: 'g-1', user_id: 'peer-requester', encoding: 'welcome_request' },
        'me-leader'
      )
    ).toBe(true);

    expect(
      shouldHandleMlsWelcomeEvent(
        { channel_id: 'g-1', user_id: 'other-user' },
        'me-leader'
      )
    ).toBe(false);

    expect(
      shouldHandleMlsWelcomeEvent(
        { channel_id: 'g-1', user_id: 'me-leader' },
        'me-leader'
      )
    ).toBe(true);
  });

  it('messageStore.syncChannel preserves unopened channel localStorage cache and drops unknown tombstones', async () => {
    vi.useFakeTimers();
    try {
      saveChannelCache('ch-unopened', [
        {
          id: 'old-1',
          channelId: 'ch-unopened',
          senderId: 'peer-1',
          content: 'eski 1',
          messageType: 'text',
          status: 'sent',
          replyToId: null,
          pinned: false,
          reactions: [],
          attachments: [],
          editedAt: null,
          createdAt: 1000,
          disappearsAt: null,
        },
        {
          id: 'old-2',
          channelId: 'ch-unopened',
          senderId: 'peer-1',
          content: 'eski 2',
          messageType: 'text',
          status: 'sent',
          replyToId: null,
          pinned: false,
          reactions: [],
          attachments: [],
          editedAt: null,
          createdAt: 1010,
          disappearsAt: null,
        },
      ]);

      tauriMocks.invoke.mockResolvedValueOnce([
        {
          id: 'new-3',
          channelId: 'ch-unopened',
          senderId: 'peer-1',
          content: 'yeni 3',
          messageType: 'text',
          status: 'sent',
          replyToId: null,
          pinned: false,
          reactions: [],
          attachments: [],
          editedAt: null,
          createdAt: 1020,
          disappearsAt: null,
        },
        {
          id: 'ghost-tombstone',
          channelId: 'ch-unopened',
          senderId: '00000000-0000-0000-0000-000000000000',
          content: null,
          messageType: 'text',
          status: 'sent',
          replyToId: null,
          pinned: false,
          reactions: [],
          attachments: [],
          editedAt: null,
          createdAt: 900,
          deletedAt: 950,
          disappearsAt: null,
        },
      ] as any);

      await messageStore.syncChannel('ch-unopened');
      vi.advanceTimersByTime(600);

      const savedRaw = localStorage.getItem('veilanon_msg_cache_ch-unopened');
      expect(savedRaw).toBeTruthy();
      const saved = JSON.parse(savedRaw!);
      expect(saved.map((m: { id: string }) => m.id)).toEqual(['old-1', 'old-2', 'new-3']);
      expect(get(messageStore).byChannel['ch-unopened']).toBeUndefined();
    } finally {
      vi.useRealTimers();
    }
  });
});
