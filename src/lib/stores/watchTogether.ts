import { get, writable } from 'svelte/store';
import { authStore } from '$lib/stores/auth';
import { mediaStore } from '$lib/stores/media';
import { uiStore } from '$lib/stores/ui';

export type WatchAction = 'open' | 'play' | 'pause' | 'seek' | 'rate' | 'sync';

export interface WatchTogetherPacket {
  type:
    | 'wt:open'
    | 'wt:close'
    | 'wt:sync'
    | 'wt:request_state'
    | 'WATCH_START'
    | 'WATCH_PLAY'
    | 'WATCH_PAUSE'
    | 'WATCH_SEEK'
    | 'WATCH_RATE'
    | 'WATCH_STOP'
    | 'WATCH_SYNC_STATE'
    | 'WATCH_SYNC_REQUEST'
    | 'yt_sync';
  action?: WatchAction;
  sessionId?: string;
  revision?: number;
  url?: string;
  title?: string;
  playing?: boolean;
  isPlaying?: boolean;
  currentTime?: number;
  positionSec?: number;
  playbackRate?: number;
  updatedAt?: number;
  updatedAtMs?: number;
  sentAt?: number;
  hostUserId?: string | null;
  senderUserId?: string;
  senderName?: string;
}

export interface WatchTogetherState {
  isOpen: boolean;
  sessionId: string;
  revision: number;
  url: string;
  title: string;
  playing: boolean;
  currentTime: number;
  playbackRate: number;
  hostUserId: string | null;
  updatedAt: number;
  lastRemotePacket: WatchTogetherPacket | null;
}

const INITIAL_STATE: WatchTogetherState = {
  isOpen: false,
  sessionId: '',
  revision: 0,
  url: '',
  title: '',
  playing: false,
  currentTime: 0,
  playbackRate: 1,
  hostUserId: null,
  updatedAt: 0,
  lastRemotePacket: null,
};

function generateSessionId(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return `wt-${crypto.randomUUID()}`;
  }
  return `wt-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 9)}`;
}

function senderMeta(): { senderUserId?: string; senderName: string } {
  const identity = get(authStore).identity;
  return {
    senderUserId: identity?.id,
    senderName: identity?.displayName || identity?.username || 'Bir katılımcı',
  };
}

function createWatchTogetherStore() {
  const store = writable<WatchTogetherState>({ ...INITIAL_STATE });
  const closedSessions = new Set<string>();
  let wired = false;
  let lastConnectedRoom: unknown = null;

  function markClosed(id: string | undefined | null) {
    const clean = id?.trim();
    if (!clean) return;
    closedSessions.add(clean);
    if (closedSessions.size > 64) {
      const oldest = closedSessions.values().next().value;
      if (oldest) closedSessions.delete(oldest);
    }
  }

  function resetLocal(clearClosed = false) {
    if (clearClosed) closedSessions.clear();
    store.set({ ...INITIAL_STATE });
    if (get(uiStore).watchTogetherOpen) {
      uiStore.setWatchTogetherOpen(false);
    }
  }

  function ensureWired() {
    if (wired) return;
    wired = true;

    mediaStore.subscribe(($media) => {
      if (!$media.isInCall) {
        lastConnectedRoom = null;
        resetLocal(true);
        return;
      }
      const room = mediaStore.getRoom();
      if (room && $media.connectionState === 'connected' && room !== lastConnectedRoom) {
        lastConnectedRoom = room;
        const myId = get(authStore).identity?.id;
        void mediaStore.sendRoomData({
          type: 'wt:request_state',
          senderUserId: myId,
          sentAt: Date.now(),
        });
      }
    });

    mediaStore.onRoomData((payload) => {
      if (!payload || typeof payload !== 'object') return;
      const pkt = payload as WatchTogetherPacket;
      if (!pkt.type) return;

      const isWatchPkt =
        pkt.type.startsWith('wt:') || pkt.type.startsWith('WATCH_') || pkt.type === 'yt_sync';
      if (!isWatchPkt) return;

      const myId = get(authStore).identity?.id;
      if (pkt.senderUserId && myId && pkt.senderUserId === myId) return;

      // Kesin kapatma: wt:close veya WATCH_STOP geldiğinde oturumu anında kilitle ve kapat
      if (pkt.type === 'wt:close' || pkt.type === 'WATCH_STOP') {
        const cur = get(store);
        markClosed(pkt.sessionId || cur.sessionId);
        resetLocal(false);
        return;
      }

      if (pkt.type === 'wt:request_state' || pkt.type === 'WATCH_SYNC_REQUEST') {
        // Aktif bileşen host durumunu hemen yanıtlayabilmesi için paketi ilet
        store.update((s) => ({ ...s, lastRemotePacket: pkt }));
        return;
      }

      const incomingSession = pkt.sessionId?.trim() || '';
      if (incomingSession && closedSessions.has(incomingSession)) {
        // Kapanmış bir oturuma ait gecikmiş veya bayat sync paketlerini tamamen yoksay
        return;
      }

      const cur = get(store);
      const incomingRev = typeof pkt.revision === 'number' ? pkt.revision : null;
      if (
        incomingSession &&
        cur.sessionId &&
        incomingSession === cur.sessionId &&
        incomingRev !== null &&
        incomingRev < cur.revision
      ) {
        return;
      }

      const nextUrl = pkt.url?.trim() || cur.url;
      const nextPlaying = pkt.playing ?? pkt.isPlaying ?? cur.playing;
      const nextTime = pkt.currentTime ?? pkt.positionSec ?? cur.currentTime;
      const nextRate = pkt.playbackRate ?? cur.playbackRate;
      const nextRev = incomingRev ?? (incomingSession === cur.sessionId ? cur.revision + 1 : 1);
      const nextHost = pkt.hostUserId !== undefined ? pkt.hostUserId : cur.hostUserId;
      const shouldAutoOpen =
        pkt.type === 'wt:open' ||
        pkt.type === 'WATCH_START' ||
        ((pkt.type === 'wt:sync' || pkt.type === 'WATCH_SYNC_STATE') && Boolean(nextUrl));

      if (shouldAutoOpen) {
        if (!get(uiStore).watchTogetherOpen) {
          uiStore.setWatchTogetherOpen(true);
        }
      }

      store.set({
        isOpen: shouldAutoOpen ? true : cur.isOpen,
        sessionId: incomingSession || cur.sessionId || generateSessionId(),
        revision: nextRev,
        url: nextUrl,
        title: pkt.title ?? cur.title,
        playing: nextPlaying,
        currentTime: nextTime,
        playbackRate: nextRate,
        hostUserId: nextHost ?? null,
        updatedAt: pkt.sentAt ?? pkt.updatedAt ?? pkt.updatedAtMs ?? Date.now(),
        lastRemotePacket: pkt,
      });
    });
  }

  ensureWired();

  return {
    subscribe: store.subscribe,

    openSession(input: {
      sessionId?: string;
      url: string;
      title?: string;
      playing?: boolean;
      currentTime?: number;
      playbackRate?: number;
      hostUserId?: string | null;
    }): string {
      const sid = input.sessionId?.trim() || generateSessionId();
      closedSessions.delete(sid);
      const now = Date.now();
      const { senderUserId, senderName } = senderMeta();
      const hostId = input.hostUserId ?? senderUserId ?? null;
      const next: WatchTogetherState = {
        isOpen: true,
        sessionId: sid,
        revision: 1,
        url: input.url,
        title: input.title ?? input.url,
        playing: input.playing ?? true,
        currentTime: input.currentTime ?? 0,
        playbackRate: input.playbackRate ?? 1,
        hostUserId: hostId,
        updatedAt: now,
        lastRemotePacket: null,
      };
      store.set(next);
      if (!get(uiStore).watchTogetherOpen) {
        uiStore.setWatchTogetherOpen(true);
      }

      void mediaStore.sendRoomData({
        type: 'wt:open',
        action: 'open',
        sessionId: sid,
        revision: 1,
        url: next.url,
        title: next.title,
        playing: next.playing,
        isPlaying: next.playing,
        currentTime: next.currentTime,
        positionSec: next.currentTime,
        playbackRate: next.playbackRate,
        hostUserId: hostId,
        senderUserId,
        senderName,
        updatedAt: now,
        updatedAtMs: now,
        sentAt: now,
      });
      return sid;
    },

    syncSession(input: {
      action: WatchAction;
      url?: string;
      title?: string;
      playing: boolean;
      currentTime: number;
      playbackRate: number;
      hostUserId?: string | null;
    }): void {
      const cur = get(store);
      const sid = cur.sessionId || generateSessionId();
      if (closedSessions.has(sid)) return;
      const nextRev = cur.revision + 1;
      const now = Date.now();
      const { senderUserId, senderName } = senderMeta();
      const hostId = input.hostUserId ?? cur.hostUserId ?? senderUserId ?? null;
      const url = input.url ?? cur.url;
      const title = input.title ?? cur.title;

      store.set({
        ...cur,
        isOpen: true,
        sessionId: sid,
        revision: nextRev,
        url,
        title,
        playing: input.playing,
        currentTime: input.currentTime,
        playbackRate: input.playbackRate,
        hostUserId: hostId,
        updatedAt: now,
      });

      void mediaStore.sendRoomData({
        type: 'wt:sync',
        action: input.action,
        sessionId: sid,
        revision: nextRev,
        url,
        title,
        playing: input.playing,
        isPlaying: input.playing,
        currentTime: input.currentTime,
        positionSec: input.currentTime,
        playbackRate: input.playbackRate,
        hostUserId: hostId,
        senderUserId,
        senderName,
        updatedAt: now,
        updatedAtMs: now,
        sentAt: now,
      });
    },

    closeSession(broadcast = true): void {
      const cur = get(store);
      const sid = cur.sessionId;
      if (sid) markClosed(sid);

      if (broadcast && get(mediaStore).isInCall) {
        const { senderUserId, senderName } = senderMeta();
        void mediaStore.sendRoomData({
          type: 'wt:close',
          sessionId: sid || undefined,
          revision: cur.revision + 1,
          senderUserId,
          senderName,
          sentAt: Date.now(),
        });
      }

      resetLocal(false);
    },

    requestState(): void {
      if (!get(mediaStore).isInCall) return;
      const myId = get(authStore).identity?.id;
      void mediaStore.sendRoomData({
        type: 'wt:request_state',
        senderUserId: myId,
        sentAt: Date.now(),
      });
    },
  };
}

export const watchTogetherStore = createWatchTogetherStore();
