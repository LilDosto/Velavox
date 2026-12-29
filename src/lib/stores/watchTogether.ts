import { get, writable } from 'svelte/store';
import { invoke } from '@tauri-apps/api/core';
import { authStore } from '$lib/stores/auth';
import { mediaStore } from '$lib/stores/media';
import { uiStore } from '$lib/stores/ui';
import { evaluateIncomingVersion } from '$lib/utils/watchTogetherSync';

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
  seq?: number;
  revision?: number;
  isHeartbeat?: boolean;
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
  receivedAt?: number;
  hostUserId?: string | null;
  actorId?: string;
  senderUserId?: string;
  senderName?: string;
}

export interface WatchTogetherState {
  isOpen: boolean;
  sessionId: string;
  seq: number;
  revision: number;
  url: string;
  title: string;
  playing: boolean;
  currentTime: number;
  playbackRate: number;
  hostUserId: string | null;
  actorId: string;
  updatedAt: number;
  receivedAt: number;
  lastRemotePacket: WatchTogetherPacket | null;
  lastPacketMode: 'accept' | 'heartbeat_drift_only' | null;
}

const INITIAL_STATE: WatchTogetherState = {
  isOpen: false,
  sessionId: '',
  seq: 0,
  revision: 0,
  url: '',
  title: '',
  playing: false,
  currentTime: 0,
  playbackRate: 1,
  hostUserId: null,
  actorId: '',
  updatedAt: 0,
  receivedAt: 0,
  lastRemotePacket: null,
  lastPacketMode: null,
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

function notifyRustWatchTogetherActive(active: boolean): void {
  try {
    void invoke('set_watch_together_active', { active }).catch(() => {});
  } catch {
    // Non-Tauri unit test environment.
  }
}

function createWatchTogetherStore() {
  const store = writable<WatchTogetherState>({ ...INITIAL_STATE });
  const closedSessions = new Set<string>();
  let wired = false;
  let lastConnectedRoom: unknown = null;
  let wasConnected = false;
  let lastReportedActive = false;

  function syncActiveFlag(active: boolean) {
    if (active === lastReportedActive) return;
    lastReportedActive = active;
    notifyRustWatchTogetherActive(active);
  }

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
    syncActiveFlag(false);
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
        wasConnected = false;
        resetLocal(true);
        return;
      }
      const room = mediaStore.getRoom();
      const connectedNow = Boolean(room && $media.connectionState === 'connected');
      if (connectedNow && (room !== lastConnectedRoom || !wasConnected)) {
        lastConnectedRoom = room;
        wasConnected = true;
        const myId = get(authStore).identity?.id;
        void mediaStore.sendRoomData({
          type: 'wt:request_state',
          senderUserId: myId,
          actorId: myId,
          sentAt: Date.now(),
        });
      } else if (!connectedNow) {
        wasConnected = false;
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
      const senderId = pkt.actorId || pkt.senderUserId || '';
      if (senderId && myId && senderId === myId) return;

      // Kesin kapatma: wt:close veya WATCH_STOP geldiğinde oturumu anında kilitle ve kapat
      if (pkt.type === 'wt:close' || pkt.type === 'WATCH_STOP') {
        const cur = get(store);
        markClosed(pkt.sessionId || cur.sessionId);
        resetLocal(false);
        return;
      }

      if (pkt.type === 'wt:request_state' || pkt.type === 'WATCH_SYNC_REQUEST') {
        // Aktif bileşen host durumunu hemen yanıtlayabilmesi için paketi ilet
        store.update((s) => ({ ...s, lastRemotePacket: pkt, lastPacketMode: null }));
        return;
      }

      const incomingSession = pkt.sessionId?.trim() || '';
      const cur = get(store);
      const rawSeq =
        typeof pkt.seq === 'number' && Number.isFinite(pkt.seq)
          ? pkt.seq
          : typeof pkt.revision === 'number' && Number.isFinite(pkt.revision)
            ? pkt.revision
            : null;
      const incomingSeq =
        rawSeq ?? (incomingSession && incomingSession === cur.sessionId ? cur.seq + 1 : 1);
      const incomingUpdatedAt = pkt.updatedAt ?? pkt.updatedAtMs ?? pkt.sentAt ?? Date.now();
      const isHeartbeat =
        pkt.isHeartbeat === true ||
        (pkt.action === 'sync' && pkt.type === 'wt:sync' && !pkt.url) ||
        pkt.type === 'WATCH_SYNC_STATE';

      const decision = evaluateIncomingVersion(
        {
          sessionId: cur.sessionId,
          seq: cur.seq,
          updatedAt: cur.updatedAt,
          actorId: cur.actorId,
        },
        {
          sessionId: incomingSession,
          seq: incomingSeq,
          updatedAt: incomingUpdatedAt,
          actorId: senderId,
          isHeartbeat,
          url: pkt.url,
        },
        closedSessions,
      );

      if (decision === 'ignore') {
        return;
      }

      const receivedAt = Date.now();
      const stampedPkt: WatchTogetherPacket = {
        ...pkt,
        seq: incomingSeq,
        revision: incomingSeq,
        actorId: senderId,
        isHeartbeat,
        receivedAt,
      };

      if (decision === 'heartbeat_drift_only') {
        // Heartbeat with equal seq: ONLY notify component to evaluate gentle drift;
        // never clobber playing, playbackRate, seq, or updatedAt.
        store.update((s) => ({
          ...s,
          lastRemotePacket: stampedPkt,
          lastPacketMode: 'heartbeat_drift_only',
        }));
        return;
      }

      const nextUrl = pkt.url?.trim() || cur.url;
      const nextPlaying = pkt.playing ?? pkt.isPlaying ?? cur.playing;
      const nextTime = pkt.currentTime ?? pkt.positionSec ?? cur.currentTime;
      const nextRate = pkt.playbackRate ?? cur.playbackRate;
      const nextHost = pkt.hostUserId !== undefined ? pkt.hostUserId : cur.hostUserId;
      const shouldAutoOpen =
        pkt.type === 'wt:open' ||
        pkt.type === 'WATCH_START' ||
        ((pkt.type === 'wt:sync' || pkt.type === 'WATCH_SYNC_STATE') && Boolean(nextUrl));

      if (shouldAutoOpen) {
        if (!get(uiStore).watchTogetherOpen) {
          uiStore.setWatchTogetherOpen(true);
        }
        syncActiveFlag(true);
      }

      store.set({
        isOpen: shouldAutoOpen ? true : cur.isOpen,
        sessionId: incomingSession || cur.sessionId || generateSessionId(),
        seq: incomingSeq,
        revision: incomingSeq,
        url: nextUrl,
        title: pkt.title ?? cur.title,
        playing: nextPlaying,
        currentTime: nextTime,
        playbackRate: nextRate,
        hostUserId: nextHost ?? null,
        actorId: senderId,
        updatedAt: incomingUpdatedAt,
        receivedAt,
        lastRemotePacket: stampedPkt,
        lastPacketMode: 'accept',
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
        seq: 1,
        revision: 1,
        url: input.url,
        title: input.title ?? input.url,
        playing: input.playing ?? true,
        currentTime: input.currentTime ?? 0,
        playbackRate: input.playbackRate ?? 1,
        hostUserId: hostId,
        actorId: senderUserId ?? '',
        updatedAt: now,
        receivedAt: now,
        lastRemotePacket: null,
        lastPacketMode: null,
      };
      store.set(next);
      syncActiveFlag(true);
      if (!get(uiStore).watchTogetherOpen) {
        uiStore.setWatchTogetherOpen(true);
      }

      void mediaStore.sendRoomData({
        type: 'wt:open',
        action: 'open',
        sessionId: sid,
        seq: 1,
        revision: 1,
        isHeartbeat: false,
        url: next.url,
        title: next.title,
        playing: next.playing,
        isPlaying: next.playing,
        currentTime: next.currentTime,
        positionSec: next.currentTime,
        playbackRate: next.playbackRate,
        hostUserId: hostId,
        actorId: senderUserId,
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
      isHeartbeat?: boolean;
    }): void {
      const cur = get(store);
      const sid = cur.sessionId || generateSessionId();
      if (closedSessions.has(sid)) return;
      const isHeartbeat = input.isHeartbeat === true;
      // Passive heartbeats reuse `cur.seq` so they never overtake a peer's explicit action.
      const nextSeq = isHeartbeat ? Math.max(1, cur.seq) : cur.seq + 1;
      const now = Date.now();
      const { senderUserId, senderName } = senderMeta();
      const hostId = input.hostUserId ?? cur.hostUserId ?? senderUserId ?? null;
      const url = input.url ?? cur.url;
      const title = input.title ?? cur.title;

      store.set({
        ...cur,
        isOpen: true,
        sessionId: sid,
        seq: nextSeq,
        revision: nextSeq,
        url,
        title,
        playing: input.playing,
        currentTime: input.currentTime,
        playbackRate: input.playbackRate,
        hostUserId: hostId,
        actorId: isHeartbeat ? cur.actorId : senderUserId ?? '',
        updatedAt: isHeartbeat ? cur.updatedAt : now,
        receivedAt: now,
      });
      syncActiveFlag(true);

      void mediaStore.sendRoomData({
        type: 'wt:sync',
        action: input.action,
        sessionId: sid,
        seq: nextSeq,
        revision: nextSeq,
        isHeartbeat,
        url,
        title,
        playing: input.playing,
        isPlaying: input.playing,
        currentTime: input.currentTime,
        positionSec: input.currentTime,
        playbackRate: input.playbackRate,
        hostUserId: hostId,
        actorId: senderUserId,
        senderUserId,
        senderName,
        updatedAt: isHeartbeat ? cur.updatedAt || now : now,
        updatedAtMs: isHeartbeat ? cur.updatedAt || now : now,
        sentAt: now,
      });
    },

    closeSession(broadcast = true): void {
      const cur = get(store);
      const sid = cur.sessionId;
      if (sid) markClosed(sid);

      if (broadcast && get(mediaStore).isInCall) {
        const { senderUserId, senderName } = senderMeta();
        const closeSeq = cur.seq + 1;
        void mediaStore.sendRoomData({
          type: 'wt:close',
          sessionId: sid || undefined,
          seq: closeSeq,
          revision: closeSeq,
          actorId: senderUserId,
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
        actorId: myId,
        senderUserId: myId,
        sentAt: Date.now(),
      });
    },
  };
}

export const watchTogetherStore = createWatchTogetherStore();
