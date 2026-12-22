import { describe, expect, it } from 'vitest';
import { mergeMessages, saveChannelCache, scrubLegacyAttachmentKeysFromStorage, shouldSurfaceIncomingMessage, isAmbiguousSendTimeout, type Message } from './messages';

const now = Date.now() / 1000;
function msg(overrides: Partial<Message>): Message {
  return {
    id: 'real-id',
    localKey: 'temp-id',
    channelId: 'chan',
    senderId: 'me',
    senderName: 'Me',
    content: 'hello',
    messageType: 'text',
    status: 'sent',
    replyToId: null,
    pinned: false,
    reactions: [],
    attachments: [],
    editedAt: null,
    createdAt: now,
    disappearsAt: null,
    isOwn: true,
    clientSentAt: now,
    ...overrides,
  };
}

describe('incoming message notification gate', () => {
  it('stays silent when active channel is focused and scrolled to bottom', () => {
    expect(shouldSurfaceIncomingMessage(true, true, true)).toBe(false);
  });

  it('surfaces messages for another channel, a background window, or a scrolled-up list', () => {
    expect(shouldSurfaceIncomingMessage(false, true, true)).toBe(true);
    expect(shouldSurfaceIncomingMessage(true, false, true)).toBe(true);
    expect(shouldSurfaceIncomingMessage(true, true, false)).toBe(true);
  });
});

describe('mergeMessages optimistic send', () => {
  it('keeps the optimistic message through empty, locked, and confirmed syncs', () => {
    const optimistic = msg({ id: 'temp-id', status: 'sending', clientSentAt: undefined });
    expect(mergeMessages([optimistic], [], { keepAllLocal: false, currentUserId: 'me' })).toHaveLength(1);

    const sent = msg({ id: 'real-id', status: 'sent' });
    const afterEmpty = mergeMessages([sent], [], { keepAllLocal: false, currentUserId: 'me' });
    expect(afterEmpty).toHaveLength(1);
    expect(afterEmpty[0].content).toBe('hello');

    const locked = msg({ id: 'real-id', status: 'locked', content: null });
    const afterLocked = mergeMessages([sent], [locked], { keepAllLocal: true, currentUserId: 'me' });
    expect(afterLocked).toHaveLength(1);
    expect(afterLocked[0].content).toBe('hello');
    expect(afterLocked[0].status).toBe('sent');

    const confirmed = msg({ id: 'real-id', status: 'sent', content: 'hello' });
    const afterConfirmed = mergeMessages([sent], [confirmed], { keepAllLocal: true, currentUserId: 'me' });
    expect(afterConfirmed).toHaveLength(1);
    expect(afterConfirmed[0].id).toBe('real-id');
    expect(afterConfirmed[0].content).toBe('hello');
  });
});

describe('attachment key scrubbing from localStorage', () => {
  it('strips legacy contentKeyCiphertext from cache writes and existing storage entries', () => {
    const store = new Map<string, string>();
    const mockStorage = {
      get length() { return store.size; },
      key(index: number) { return [...store.keys()][index] ?? null; },
      getItem(k: string) { return store.get(k) ?? null; },
      setItem(k: string, v: string) { store.set(k, v); },
      removeItem(k: string) { store.delete(k); },
      clear() { store.clear(); },
    };
    const prevWindow = (globalThis as { window?: unknown }).window;
    const prevLocalStorage = (globalThis as { localStorage?: unknown }).localStorage;
    Object.defineProperty(globalThis, 'localStorage', { value: mockStorage, configurable: true });
    Object.defineProperty(globalThis, 'window', { value: { localStorage: mockStorage }, configurable: true });

    try {
      const att = {
        fileId: 'f-1',
        r2Key: 'files/c/f-1.bin',
        sizeBytes: 42,
        contentKeyCiphertext: 'LEAKED_KEY:LEAKED_NONCE',
        mimeTypeHint: 'image/png',
        fileName: 'photo.png',
      };
      saveChannelCache('chan-1', [msg({ attachments: [att] })]);
      expect(mockStorage.getItem('veilanon_msg_cache_chan-1')).not.toContain('LEAKED_KEY');

      mockStorage.setItem(
        'veilanon_msg_cache_legacy',
        JSON.stringify([msg({ channelId: 'legacy', attachments: [att] })]),
      );
      scrubLegacyAttachmentKeysFromStorage();
      const scrubbed = mockStorage.getItem('veilanon_msg_cache_legacy') ?? '';
      expect(scrubbed).not.toContain('contentKeyCiphertext');
      expect(scrubbed).not.toContain('LEAKED_KEY');
    } finally {
      Object.defineProperty(globalThis, 'window', { value: prevWindow, configurable: true });
      Object.defineProperty(globalThis, 'localStorage', { value: prevLocalStorage, configurable: true });
    }
  });
});

describe('mergeMessages duplicate text safety and send timeout detection', () => {
  it('never collapses two distinct confirmed messages with identical text like ok', () => {
    const first = msg({
      id: 'srv-1',
      localKey: 'temp-1',
      content: 'ok',
      status: 'sent',
      createdAt: now - 10,
      clientSentAt: now - 10,
    });
    const second = msg({
      id: 'srv-2',
      localKey: undefined,
      content: 'ok',
      status: 'sent',
      createdAt: now - 5,
      clientSentAt: undefined,
    });

    const out = mergeMessages([first], [second], { keepAllLocal: true, currentUserId: 'me' });
    expect(out.map((m) => m.id)).toEqual(['srv-1', 'srv-2']);
    expect(out).toHaveLength(2);
  });

  it('keeps content matching active only for sending/queued optimistic messages', () => {
    const queued = msg({
      id: 'temp-q',
      content: 'ok',
      status: 'queued',
      createdAt: now - 5,
      clientSentAt: undefined,
    });
    const confirmed = msg({
      id: 'srv-q',
      localKey: undefined,
      content: 'ok',
      status: 'sent',
      createdAt: now - 4,
      clientSentAt: undefined,
    });
    const out = mergeMessages([queued], [confirmed], { keepAllLocal: false, currentUserId: 'me' });
    expect(out).toHaveLength(1);
    expect(out[0].id).toBe('srv-q');
    expect(out[0].status).toBe('sent');
  });

  it('identifies ambiguous backend send timeouts cleanly', () => {
    expect(isAmbiguousSendTimeout(new Error('Mesaj gönderilirken sunucu yanıt vermedi (zaman aşımı).'))).toBe(true);
    expect(isAmbiguousSendTimeout('SEND_TIMEOUT')).toBe(true);
    expect(isAmbiguousSendTimeout(new Error('İzin yok'))).toBe(false);
  });
});
