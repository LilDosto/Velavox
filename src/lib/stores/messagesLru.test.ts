import { describe, expect, it } from 'vitest';
import { evictOverflowChannels, type Message, type MessageState } from './messages';

function makeMsg(id: string, channelId: string, status: Message['status'] = 'sent'): Message {
  return {
    id,
    channelId,
    senderId: 'u1',
    content: `msg-${id}`,
    messageType: 'text',
    status,
    replyToId: null,
    pinned: false,
    reactions: [],
    attachments: [],
    editedAt: null,
    createdAt: 1000,
    disappearsAt: null,
  };
}

function makeState(channelIds: string[], overrides: Record<string, Message[]> = {}): MessageState {
  const byChannel: Record<string, Message[]> = {};
  const hasMore: Record<string, boolean> = {};
  const loading: Record<string, boolean> = {};
  for (const id of channelIds) {
    byChannel[id] = overrides[id] ?? [makeMsg(`m-${id}`, id)];
    hasMore[id] = true;
    loading[id] = false;
  }
  return { byChannel, hasMore, loading, typingUsers: {}, mlsPending: {} };
}

describe('messages channel LRU eviction', () => {
  const unconfirmed = new Set<Message['status']>(['sending', 'failed', 'queued', 'waiting_key']);

  it('evicts oldest idle channels beyond maxResident and flushes them via onEvict', () => {
    const ids = ['c1', 'c2', 'c3', 'c4', 'c5', 'c6', 'c7', 'c8', 'c9', 'c10'];
    const flushed: string[] = [];
    const res = evictOverflowChannels(
      makeState(ids),
      [...ids],
      'c10',
      unconfirmed,
      8,
      (cid) => flushed.push(cid),
    );

    expect(res.evicted).toEqual(['c1', 'c2']);
    expect(flushed).toEqual(['c1', 'c2']);
    expect(Object.keys(res.state.byChannel)).toHaveLength(8);
    expect(res.state.byChannel['c1']).toBeUndefined();
    expect(res.state.hasMore['c1']).toBeUndefined();
    expect(res.state.byChannel['c10']).toBeDefined();
    expect(res.lruOrder).toEqual(['c3', 'c4', 'c5', 'c6', 'c7', 'c8', 'c9', 'c10']);
  });

  it('preserves the active channel and any channel with unconfirmed local messages', () => {
    const ids = ['c1', 'c2', 'c3', 'c4'];
    const res = evictOverflowChannels(
      makeState(ids, {
        c1: [makeMsg('m1', 'c1', 'sending')],
        c2: [makeMsg('m2', 'c2', 'sent')],
        c3: [makeMsg('m3', 'c3', 'failed')],
        c4: [makeMsg('m4', 'c4', 'sent')],
      }),
      [...ids],
      'c2',
      unconfirmed,
      2,
    );

    // c1 (sending), c2 (active), and c3 (failed) are protected; only c4 is evicted.
    expect(res.evicted).toEqual(['c4']);
    expect(res.state.byChannel['c1']).toBeDefined();
    expect(res.state.byChannel['c2']).toBeDefined();
    expect(res.state.byChannel['c3']).toBeDefined();
    expect(res.state.byChannel['c4']).toBeUndefined();
  });
});
