import { describe, expect, it, vi } from 'vitest';
import { get } from 'svelte/store';
import { isMentionForMe } from '$lib/utils/mentions';

function installMockStorage(initial: Record<string, string> = {}) {
  const store = new Map<string, string>(Object.entries(initial));
  const mockStorage = {
    get length() {
      return store.size;
    },
    key(index: number) {
      return [...store.keys()][index] ?? null;
    },
    getItem(k: string) {
      return store.get(k) ?? null;
    },
    setItem(k: string, v: string) {
      store.set(k, v);
    },
    removeItem(k: string) {
      store.delete(k);
    },
    clear() {
      store.clear();
    },
  };
  const prevWindow = (globalThis as { window?: unknown }).window;
  const prevLocalStorage = (globalThis as { localStorage?: unknown }).localStorage;
  Object.defineProperty(globalThis, 'localStorage', { value: mockStorage, configurable: true });
  Object.defineProperty(globalThis, 'window', {
    value: {
      localStorage: mockStorage,
      addEventListener() {},
      removeEventListener() {},
    },
    configurable: true,
  });
  return {
    store,
    restore() {
      Object.defineProperty(globalThis, 'window', { value: prevWindow, configurable: true });
      Object.defineProperty(globalThis, 'localStorage', { value: prevLocalStorage, configurable: true });
    },
  };
}

describe('isMentionForMe', () => {
  it('treats replies to own messages as mentions regardless of text', () => {
    expect(
      isMentionForMe('tamamdir', {
        username: 'dosto',
        online: true,
        canMentionEveryone: false,
        replyToOwnMessage: true,
      })
    ).toBe(true);
    expect(
      isMentionForMe('selam @dosto', {
        username: 'dosto',
        online: false,
        canMentionEveryone: false,
        replyToOwnMessage: false,
      })
    ).toBe(true);
    expect(
      isMentionForMe('selam herkes', {
        username: 'dosto',
        online: true,
        canMentionEveryone: true,
        replyToOwnMessage: false,
      })
    ).toBe(false);
  });
});

describe('settingsPrefs reactionNotifyMode migration', () => {
  it('migrates legacy dm_only and never values cleanly', async () => {
    const env1 = installMockStorage({
      ldchat_settings_prefs_v1: JSON.stringify({ reactionNotifyMode: 'dm_only' }),
    });
    try {
      vi.resetModules();
      const mod1 = await import('./settingsPrefs');
      expect(get(mod1.settingsPrefs).reactionNotifyMode).toBe('own_messages');
    } finally {
      env1.restore();
    }

    const env2 = installMockStorage({
      ldchat_settings_prefs_v1: JSON.stringify({ reactionNotifyMode: 'never' }),
    });
    try {
      vi.resetModules();
      const mod2 = await import('./settingsPrefs');
      expect(get(mod2.settingsPrefs).reactionNotifyMode).toBe('off');
    } finally {
      env2.restore();
    }
  });
});

describe('notification mutes, reaction routing & sign-out hygiene', () => {
  it('toggles muted channels/spaces, filters reactions, and resets cleanly on sign-out', async () => {
    const env = installMockStorage();
    try {
      vi.resetModules();
      const notifMod = await import('./notifications');
      const prefsMod = await import('./settingsPrefs');

      expect(notifMod.toggleChannelMute('ch-1')).toBe(true);
      expect(notifMod.isChannelMuted('ch-1')).toBe(true);
      expect(notifMod.toggleSpaceMute('sp-1')).toBe(true);
      expect(notifMod.isSpaceMuted('sp-1')).toBe(true);

      prefsMod.settingsPrefs.update({ reactionNotifyMode: 'own_messages' });
      await notifMod.toastStore.notifyReaction({
        channelId: 'ch-open',
        spaceId: 'sp-open',
        channelName: 'genel',
        messageId: 'm-other',
        emoji: '🔥',
        reactorName: 'Ali',
        isOwnMessage: false,
      });
      expect(get(notifMod.notificationStore)).toHaveLength(0);

      await notifMod.toastStore.notifyReaction({
        channelId: 'ch-open',
        spaceId: 'sp-open',
        channelName: 'genel',
        messageId: 'm-own',
        emoji: '🔥',
        reactorName: 'Ali',
        isOwnMessage: true,
      });
      expect(get(notifMod.notificationStore)).toHaveLength(1);
      expect(get(notifMod.notificationStore)[0].title).toContain('🔥');

      // Muted space suppresses reaction notifications even on own messages
      await notifMod.toastStore.notifyReaction({
        channelId: 'ch-in-muted',
        spaceId: 'sp-1',
        channelName: 'muted',
        messageId: 'm-own-2',
        emoji: '❤️',
        reactorName: 'Ali',
        isOwnMessage: true,
      });
      expect(get(notifMod.notificationStore)).toHaveLength(1);

      notifMod.resetNotificationStore();
      expect(get(notifMod.notificationStore)).toHaveLength(0);
      expect(get(notifMod.mutedChannelsStore).size).toBe(0);
      expect(get(notifMod.mutedSpacesStore).size).toBe(0);
      expect(env.store.has('veilanon_notifications_history_v1')).toBe(false);
      expect(env.store.has('ldchat_muted_channels')).toBe(false);
      expect(env.store.has('ldchat_muted_spaces')).toBe(false);
    } finally {
      env.restore();
    }
  });
});

describe('spaceStore unread snapshot & markRead watermark', () => {
  it('tracks mentionCount, applies exact snapshots, and sets lastReadMessageId on markRead', async () => {
    const env = installMockStorage();
    try {
      vi.resetModules();
      const { spaceStore } = await import('./spaces');
      spaceStore.setChannels('sp-1', [
        {
          id: 'ch-1',
          spaceId: 'sp-1',
          name: 'genel',
          channelType: 'text',
          position: 0,
          isNsfw: false,
          isE2ee: true,
          unreadCount: 0,
          mentionCount: 0,
          mentioned: false,
          lastMessageId: null,
          lastReadMessageId: null,
          lastReadAt: 0,
        },
      ]);

      spaceStore.applyChannelUnreadSnapshot('ch-1', 4, 2, true, 'msg-4');
      let ch = get(spaceStore).channelsBySpace['sp-1'][0];
      expect(ch.unreadCount).toBe(4);
      expect(ch.mentionCount).toBe(2);
      expect(ch.mentioned).toBe(true);
      expect(ch.lastMessageId).toBe('msg-4');

      spaceStore.markRead('ch-1', 'msg-4');
      ch = get(spaceStore).channelsBySpace['sp-1'][0];
      expect(ch.unreadCount).toBe(0);
      expect(ch.mentionCount).toBe(0);
      expect(ch.mentioned).toBe(false);
      expect(ch.lastReadMessageId).toBe('msg-4');
      expect((ch.lastReadAt ?? 0) > 0).toBe(true);
    } finally {
      env.restore();
    }
  });
});

describe('NotificationCenter helpers, dedup & preview privacy', () => {
  it('normalizes duplicate # prefixes and extracts embed previews', async () => {
    const { formatChannelTag, extractEmbedPreview } = await import('./notifications');
    expect(formatChannelTag('duyuru')).toBe('#duyuru');
    expect(formatChannelTag('#duyuru')).toBe('#duyuru');
    expect(formatChannelTag('## 💬genel')).toBe('#💬genel');
    expect(formatChannelTag('')).toBe('#kanal');

    expect(
      extractEmbedPreview([{ title: 'Bakim', description: 'Sistem yenilendi.' }])
    ).toBe('Bakim — Sistem yenilendi.');
    expect(
      extractEmbedPreview({ fields: [{ name: 'Versiyon', value: 'v1.2.2' }] })
    ).toBe('Versiyon: v1.2.2');
    expect(extractEmbedPreview(null)).toBeNull();
  });

  it('deduplicates existing stored notifications on load and rejects duplicate messageId', async () => {
    const env = installMockStorage({
      veilanon_notifications_history_v1: JSON.stringify([
        { id: '1', messageId: 'msg-1', type: 'message', title: 'T1', body: 'B1', timestamp: 1000, read: false },
        { id: '2', messageId: 'msg-1', type: 'message', title: 'T1', body: 'B1', timestamp: 1020, read: false },
        { id: '3', channelId: 'c1', type: 'system', title: 'Sys', body: 'Body', timestamp: 2001, read: false },
        { id: '4', channelId: 'c1', type: 'system', title: 'Sys', body: 'Body', timestamp: 2003, read: false },
      ]),
    });
    try {
      vi.resetModules();
      const { notificationStore } = await import('./notifications');
      expect(get(notificationStore)).toHaveLength(2);

      const first = notificationStore.add({
        messageId: 'msg-new',
        type: 'message',
        title: 'A',
        body: 'Hello',
        channelId: 'c2',
      });
      expect(first).not.toBeNull();
      const dup = notificationStore.add({
        messageId: 'msg-new',
        type: 'message',
        title: 'A',
        body: 'Hello',
        channelId: 'c2',
      });
      expect(dup).toBeNull();
      expect(get(notificationStore)).toHaveLength(3);
    } finally {
      env.restore();
    }
  });

  it('masks NotificationCenter history when notificationPreview is sender or none', async () => {
    const env = installMockStorage();
    try {
      vi.resetModules();
      const tauriMod = await import('$lib/api/tauri');
      const getSpy = vi.spyOn(tauriMod.settingsApi, 'get').mockResolvedValue({
        notificationPreview: 'sender',
        desktopNotifications: false,
        notificationSound: false,
        mentionOnly: false,
        dndSuppressNotifications: true,
        soundMessages: true,
        soundMentions: true,
        soundFriends: true,
      } as unknown as import('$lib/api/tauri').AppSettings);

      const notifMod = await import('./notifications');
      await notifMod.toastStore.notifyMessage({
        messageId: 'm-sender',
        senderName: 'LD BOT',
        content: '',
        embed: { title: 'Gizli Embed Basligi' },
        channelName: '#duyuru',
        channelId: 'ch-bot',
        spaceId: 'sp-1',
        spaceName: 'LD Sunucu',
      });

      const itemsSender = get(notifMod.notificationStore);
      expect(itemsSender).toHaveLength(1);
      expect(itemsSender[0].title).toBe('#duyuru · LD BOT');
      expect(itemsSender[0].body).toBe('Yeni mesaj');
      expect(itemsSender[0].body).not.toContain('Gizli Embed Basligi');

      // Wait out cooldown and switch preview to 'none'
      getSpy.mockResolvedValue({
        notificationPreview: 'none',
        desktopNotifications: false,
        notificationSound: false,
        mentionOnly: false,
        dndSuppressNotifications: true,
        soundMessages: true,
        soundMentions: true,
        soundFriends: true,
      } as unknown as import('$lib/api/tauri').AppSettings);
      notifMod.invalidateNotificationSettingsCache();
      await new Promise((r) => setTimeout(r, 1600));

      await notifMod.toastStore.notifyMessage({
        messageId: 'm-none',
        senderName: 'Gizli Kullanici',
        content: 'Cok gizli metin',
        channelName: 'ozel',
        channelId: 'ch-2',
        spaceId: 'sp-1',
      });
      const itemsNone = get(notifMod.notificationStore);
      expect(itemsNone).toHaveLength(2);
      expect(itemsNone[0].title).toBe('Velavox');
      expect(itemsNone[0].body).toBe('Yeni bildirim');
      expect(itemsNone[0].username).toBeUndefined();
      expect(itemsNone[0].spaceName).toBeUndefined();
    } finally {
      vi.restoreAllMocks();
      env.restore();
    }
  });
});
