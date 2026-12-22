/**
 * 1:1 call signaling — ringing / accept / decline / end.
 *
 * Transport: the existing Supabase realtime broadcast bridge
 * (`veilanon:broadcast`, topic `realtime:broadcast:veilanon`). Payloads are
 * ephemeral, client-filtered by `targetId`, exactly like `friend_request`.
 *
 * Event shapes (see `broadcast_call_signal` in src-tauri/src/commands/media.rs):
 *   call_invite  { channelId, targetId, fromUserId, fromUsername, fromDisplayName,
 *                  fromAvatarHash, video, sentAt, callId? }
 *   call_accept / call_decline / call_end — same shape, `video` carries the original call mode.
 *
 * The callee tracks the accepted peer and `callId` itself so both sides can
 * always broadcast `call_end` to each other and close exactly once.
 */
import { writable, get } from 'svelte/store';
import { listen } from '@tauri-apps/api/event';
import { invoke } from '@tauri-apps/api/core';
import type { Room } from 'livekit-client';
import {
  getLoadedMediaStore,
  onMediaStoreLoaded,
  type MediaStoreBridge,
} from './mediaLiveState';
import { authStore } from './auth';
import { uiStore } from './ui';
import { spaceStore } from './spaces';
import { toastStore } from './notifications';
import { humanizeError } from '$lib/utils/humanizeError';
import { settingsApi } from '$lib/api/tauri';
import { startRing, stopRing } from '$lib/utils/soundEngine';
import { registerSessionCleanup } from './sessionCleanup';

export interface IncomingCall {
  channelId: string;
  fromUserId: string;
  fromUsername: string;
  fromDisplayName: string;
  fromAvatarHash: string | null;
  video: boolean;
  sentAt: number;
  callId: string | null;
}

export const incomingCall = writable<IncomingCall | null>(null);

const RING_TIMEOUT_MS = 30_000;
const LEGACY_INVITE_DEDUPE_MS = 12_000;
const CALL_ID_DEDUPE_MS = 60_000;

interface ActiveCall {
  channelId: string;
  peerId: string;
  video: boolean;
  callId: string | null;
}

const PARTICIPANT_DISCONNECTED_EVENT = 'participantDisconnected';

let unlisten: (() => void) | null = null;
let ringTimer: ReturnType<typeof setTimeout> | null = null;
let mediaLoadUnsubscribe: (() => void) | null = null;
let mediaUnsubscribe: (() => void) | null = null;
let initialized = false;
let activeCall: ActiveCall | null = null;
let connectingCall: ActiveCall | null = null;
let connectingCancelled = false;
let watchedRoom: Room | null = null;
let roomUnsubscribe: (() => void) | null = null;
let closingLocally = false;
const handledInvites = new Map<string, number>();

async function ensureMediaStoreLoaded(): Promise<MediaStoreBridge> {
  const loaded = getLoadedMediaStore();
  if (loaded) return loaded;
  const mod = await import('./media');
  return mod.mediaStore;
}

function getMediaSnapshot(): {
  isInCall: boolean;
  callMode: string;
  channelId: string | null;
  isCameraOn: boolean;
  directCallPeerId: string | null;
} {
  const m = getLoadedMediaStore();
  if (!m) {
    return {
      isInCall: false,
      callMode: 'idle',
      channelId: null,
      isCameraOn: false,
      directCallPeerId: null,
    };
  }
  return get(m);
}

function currentUserId(): string | null {
  return get(authStore).identity?.id ?? null;
}

function pruneHandledInvites(now = Date.now()) {
  for (const [k, expiresAt] of handledInvites.entries()) {
    if (expiresAt <= now) handledInvites.delete(k);
  }
}

function markInviteHandled(callId: string | null, channelId: string, peerId: string) {
  const now = Date.now();
  pruneHandledInvites(now);
  if (callId) {
    handledInvites.set(`id:${callId}`, now + CALL_ID_DEDUPE_MS);
  }
  if (channelId && peerId) {
    handledInvites.set(`pair:${channelId}:${peerId}`, now + LEGACY_INVITE_DEDUPE_MS);
  }
}

function isInviteHandled(callId: string | null, channelId: string, peerId: string): boolean {
  const now = Date.now();
  pruneHandledInvites(now);
  if (callId) {
    return handledInvites.has(`id:${callId}`);
  }
  return handledInvites.has(`pair:${channelId}:${peerId}`);
}

function clearRingTimer() {
  if (ringTimer) {
    clearTimeout(ringTimer);
    ringTimer = null;
  }
}

function closeBanner() {
  clearRingTimer();
  // Answer / decline / timeout / remote end / reject all stop any active ring
  // immediately (both incoming and outgoing).
  stopRing();
  incomingCall.set(null);
}

async function ringtoneEnabled(): Promise<boolean> {
  try {
    const settings = await settingsApi.get();
    return settings.soundCalls !== false;
  } catch {
    return true;
  }
}

function sendSignal(
  kind: 'call_accept' | 'call_decline' | 'call_end',
  channelId: string,
  peerId: string,
  video: boolean,
  callId?: string | null,
): void {
  if (!channelId || !peerId) return;
  invoke('broadcast_call_signal', {
    input: { kind, channelId, peerId, video, callId: callId ?? undefined },
  }).catch((err) => {
    console.warn(`[call] ${kind} broadcast failed:`, err);
  });
}

/** The 1:1 call this client is in (or connecting to), whichever side started it. */
function resolveActiveCall(): ActiveCall | null {
  if (activeCall) return activeCall;
  if (connectingCall) return connectingCall;
  const m = getLoadedMediaStore();
  if (!m) return null;
  const direct = m.getDirectCallInfo();
  if (direct) return direct;
  const state = get(m);
  const peer = m.getCallPeerId();
  if (state.isInCall && state.callMode === 'direct_call' && state.channelId && peer) {
    return { channelId: state.channelId, peerId: peer, video: state.isCameraOn, callId: null };
  }
  return null;
}

/**
 * End the call locally (leave the room, reset state) exactly once. Used for
 * remote `call_decline` / `call_end` and for the peer leaving the room.
 * Returns false when another close is already in flight (duplicate signals).
 */
function closeCallLocally(): boolean {
  if (closingLocally) return false;
  closingLocally = true;
  closeBanner();
  activeCall = null;
  connectingCall = null;
  connectingCancelled = true;
  const m = getLoadedMediaStore();
  if (!m) {
    closingLocally = false;
    return true;
  }
  void m.leaveVoice().catch(() => {}).finally(() => {
    closingLocally = false;
  });
  return true;
}

function teardownRoomWatch() {
  if (roomUnsubscribe) {
    try {
      roomUnsubscribe();
    } catch { /* listener already gone */ }
    roomUnsubscribe = null;
  }
  watchedRoom = null;
}

/** End the call when the only remote participant (the 1:1 peer) leaves. */
function watchRoom() {
  const m = getLoadedMediaStore();
  const room = (m?.getRoom() ?? null) as Room | null;
  if (room === watchedRoom) return;
  teardownRoomWatch();
  watchedRoom = room;
  if (!room) return;

  const onParticipantDisconnected = (participant: { identity: string }) => {
    // Stale room (we switched channels / are tearing down) must not end a call.
    if (getLoadedMediaStore()?.getRoom() !== room) return;
    // `resolveActiveCall()` also covers the caller, whose peer id lives in the
    // media store rather than in `activeCall`.
    if (!resolveActiveCall()) return;
    // The map can still contain the leaving participant when this fires, so
    // check by identity instead of trusting `remoteParticipants.size`.
    for (const remote of room.remoteParticipants.values()) {
      if (remote.identity !== participant.identity) return;
    }
    if (!closeCallLocally()) return;
    toastStore.info('Karşı taraf aramadan ayrıldı.');
  };

  (room as unknown as { on: (ev: string, cb: (p: { identity: string }) => void) => void }).on(
    PARTICIPANT_DISCONNECTED_EVENT,
    onParticipantDisconnected,
  );
  roomUnsubscribe = () =>
    (room as unknown as { off: (ev: string, cb: (p: { identity: string }) => void) => void }).off(
      PARTICIPANT_DISCONNECTED_EVENT,
      onParticipantDisconnected,
    );
}

/** Keep local call bookkeeping in sync with the media store. */
function syncCallState(state = getMediaSnapshot()): void {
  const m = getLoadedMediaStore();
  if (!state.isInCall || state.callMode !== 'direct_call') {
    // Any local teardown we did not originate (tray, a store-level leave, a
    // failed join, a channel switch) still has to tell the peer. `end()` and
    // `closeCallLocally()` clear `activeCall` before leaving, so a normal local
    // hang-up or an already-handled remote end never double-broadcasts.
    if (activeCall && !connectingCall) {
      const call = activeCall;
      activeCall = null;
      if (!call.callId || !m?.wasDirectCallTimedOut(call.callId)) {
        sendSignal('call_end', call.channelId, call.peerId, call.video, call.callId);
      }
    }
    teardownRoomWatch();
    return;
  }

  // A different voice room means the previous 1:1 call is over.
  if (activeCall && activeCall.channelId !== state.channelId) {
    activeCall = null;
  }
  if (!activeCall) {
    const direct = m?.getDirectCallInfo() ?? null;
    const peer = direct?.peerId ?? state.directCallPeerId ?? m?.getCallPeerId() ?? null;
    if (peer && state.channelId) {
      activeCall = {
        channelId: state.channelId,
        peerId: peer,
        video: state.isCameraOn,
        callId: direct?.callId ?? null,
      };
    }
  }
  watchRoom();
}

function handleBroadcast(p: Record<string, unknown> | null | undefined) {
  if (!p || typeof p !== 'object') return;
  const me = currentUserId();
  if (!me) return;
  const fromUserId = typeof p.fromUserId === 'string' ? p.fromUserId : '';
  if (!fromUserId || fromUserId === me) return; // ignore own echo

  const type = p.type;
  const channelId = typeof p.channelId === 'string' ? p.channelId : '';
  const targetId = typeof p.targetId === 'string' ? p.targetId : '';
  const callId = typeof p.callId === 'string' && p.callId ? p.callId : null;
  const video = p.video === true;

  if (type === 'call_invite') {
    if (targetId !== me || !channelId) return;
    const current = getMediaSnapshot();

    // Glare: both sides initiated a 1:1 call on the exact same DM channel simultaneously.
    if (current.isInCall && current.callMode === 'direct_call' && current.channelId === channelId) {
      markInviteHandled(callId, channelId, fromUserId);
      closeBanner();
      getLoadedMediaStore()?.markDirectCallConnected(channelId);
      sendSignal('call_accept', channelId, fromUserId, video, callId);
      if (!activeCall) {
        activeCall = { channelId, peerId: fromUserId, video, callId };
      }
      watchRoom();
      return;
    }

    // Idempotent retry suppression while ringing, connecting, active, or recently handled.
    const alreadyRinging = get(incomingCall);
    if (
      alreadyRinging &&
      ((callId && alreadyRinging.callId === callId) ||
        (alreadyRinging.channelId === channelId && alreadyRinging.fromUserId === fromUserId))
    ) {
      return;
    }
    if (
      (connectingCall &&
        connectingCall.channelId === channelId &&
        connectingCall.peerId === fromUserId) ||
      (activeCall && activeCall.channelId === channelId && activeCall.peerId === fromUserId) ||
      isInviteHandled(callId, channelId, fromUserId)
    ) {
      return;
    }

    // Busy only if already in a DIFFERENT 1:1 call or mid-accept on another call.
    if (
      (current.isInCall && current.callMode === 'direct_call' && current.channelId !== channelId) ||
      Boolean(connectingCall)
    ) {
      markInviteHandled(callId, channelId, fromUserId);
      sendSignal('call_decline', channelId, fromUserId, video, callId);
      return;
    }
    if (alreadyRinging) {
      // Already ringing for another caller: decline the second caller so they aren't stranded.
      markInviteHandled(callId, channelId, fromUserId);
      sendSignal('call_decline', channelId, fromUserId, video, callId);
      return;
    }

    // Note: if the user is in a server voice channel (`callMode === 'voice_channel'`),
    // do NOT auto-decline — show IncomingCall so they can switch or decline explicitly.
    incomingCall.set({
      channelId,
      fromUserId,
      fromUsername: typeof p.fromUsername === 'string' ? p.fromUsername : '',
      fromDisplayName:
        (typeof p.fromDisplayName === 'string' && p.fromDisplayName) ||
        (typeof p.fromUsername === 'string' && p.fromUsername) ||
        'Bilinmeyen kullanıcı',
      fromAvatarHash: typeof p.fromAvatarHash === 'string' ? p.fromAvatarHash : null,
      video,
      sentAt: typeof p.sentAt === 'number' ? p.sentAt : Date.now(),
      callId,
    });
    void (async () => {
      if (!(await ringtoneEnabled())) return;
      const currentRing = get(incomingCall);
      if (!currentRing || currentRing.fromUserId !== fromUserId) return;
      startRing('incoming');
    })();

    clearRingTimer();
    ringTimer = setTimeout(() => {
      const call = get(incomingCall);
      if (!call) return;
      markInviteHandled(call.callId, call.channelId, call.fromUserId);
      closeBanner();
      sendSignal('call_decline', call.channelId, call.fromUserId, call.video, call.callId);
      toastStore.info(`${call.fromDisplayName} araması yanıtlanmadı.`);
    }, RING_TIMEOUT_MS);
    return;
  }

  if (type === 'call_accept') {
    if (targetId && targetId !== me) return;
    const current = getMediaSnapshot();
    if (!current.isInCall || current.callMode !== 'direct_call' || current.channelId !== channelId) {
      return;
    }
    const expected = resolveActiveCall()?.peerId ?? null;
    if (expected && fromUserId !== expected) return;
    getLoadedMediaStore()?.markDirectCallConnected(channelId);
    return;
  }

  if (type === 'call_decline') {
    if (targetId && targetId !== me) return;
    markInviteHandled(callId, channelId, fromUserId);
    const current = getMediaSnapshot();
    if (!current.isInCall || current.callMode !== 'direct_call' || current.channelId !== channelId) {
      return;
    }
    const expected = resolveActiveCall()?.peerId ?? null;
    if (expected && fromUserId !== expected) return;
    closeBanner();
    const name =
      (typeof p.fromDisplayName === 'string' && p.fromDisplayName) ||
      (typeof p.fromUsername === 'string' && p.fromUsername) ||
      'Karşı taraf';
    if (closeCallLocally()) {
      toastStore.warning(`${name} aramayı reddetti.`);
    }
    return;
  }

  if (type === 'call_end') {
    if (targetId && targetId !== me) return;
    markInviteHandled(callId, channelId, fromUserId);
    // A caller may hang up while this side is still ringing — stop the banner.
    const ringing = get(incomingCall);
    if (ringing && ringing.channelId === channelId && ringing.fromUserId === fromUserId) {
      closeBanner();
    }
    if (
      connectingCall &&
      connectingCall.channelId === channelId &&
      connectingCall.peerId === fromUserId
    ) {
      connectingCancelled = true;
      connectingCall = null;
      if (closeCallLocally()) {
        toastStore.info('Arama sonlandırıldı.');
      }
      return;
    }
    const current = getMediaSnapshot();
    if (!current.isInCall || current.callMode !== 'direct_call' || current.channelId !== channelId) {
      return;
    }
    const expected = resolveActiveCall()?.peerId ?? null;
    if (expected && fromUserId !== expected) return;
    if (closeCallLocally()) {
      toastStore.info('Arama sonlandırıldı.');
    }
  }
}

export const callStore = {
  /** Whether this client is currently in or connecting to a 1:1 direct call. */
  hasActiveDirectCall(): boolean {
    return Boolean(activeCall || connectingCall || getLoadedMediaStore()?.getDirectCallInfo());
  },

  /** Attach the realtime listener (idempotent, Tauri only). */
  async init(): Promise<void> {
    if (initialized || !('__TAURI_INTERNALS__' in window)) return;
    initialized = true;
    mediaLoadUnsubscribe = onMediaStoreLoaded((m) => {
      if (mediaUnsubscribe) mediaUnsubscribe();
      mediaUnsubscribe = m.subscribe((state) => syncCallState(state));
      syncCallState(get(m));
    });
    try {
      const fn = await listen<Record<string, unknown>>('veilanon:broadcast', (event) =>
        handleBroadcast(event.payload),
      );
      if (!initialized) {
        fn();
      } else {
        unlisten = fn;
      }
    } catch (err) {
      console.warn('[call] realtime listener unavailable:', err);
    }
  },

  dispose(): void {
    initialized = false;
    closeBanner();
    teardownRoomWatch();
    activeCall = null;
    connectingCall = null;
    connectingCancelled = false;
    handledInvites.clear();
    if (mediaLoadUnsubscribe) {
      mediaLoadUnsubscribe();
      mediaLoadUnsubscribe = null;
    }
    if (mediaUnsubscribe) {
      mediaUnsubscribe();
      mediaUnsubscribe = null;
    }
    if (unlisten) {
      try {
        unlisten();
      } catch { /* already detached */ }
      unlisten = null;
    }
  },

  /** Reset call session state on sign-out without detaching the root broadcast listener. */
  resetSession(): void {
    closeBanner();
    teardownRoomWatch();
    connectingCancelled = true;
    connectingCall = null;
    activeCall = null;
    handledInvites.clear();
  },

  /** Accept the ringing invite: hydrate/unhide DM, leave any server voice, join DM room. */
  async accept(): Promise<void> {
    const call = get(incomingCall);
    if (!call) return;
    markInviteHandled(call.callId, call.channelId, call.fromUserId);
    connectingCall = {
      channelId: call.channelId,
      peerId: call.fromUserId,
      video: call.video,
      callId: call.callId,
    };
    connectingCancelled = false;
    closeBanner();
    try {
      // Ensure the DM is visible and hydrated in spaceStore before navigating/rendering chrome.
      spaceStore.unhideDm(call.channelId);
      if (!get(spaceStore).dmChannels.some((d) => d.id === call.channelId)) {
        await spaceStore.loadDms().catch(() => {});
        spaceStore.unhideDm(call.channelId);
      }
      if (connectingCancelled) {
        connectingCall = null;
        return;
      }

      uiStore.navigateDm(call.channelId);
      const media = await ensureMediaStoreLoaded();
      if (connectingCancelled) {
        connectingCall = null;
        return;
      }
      const joined = await media.acceptDirectCall(
        call.fromUserId,
        call.channelId,
        call.video,
        call.callId,
      );
      const live = get(media);
      if (connectingCancelled || !joined || !live.isInCall || live.channelId !== call.channelId) {
        const shouldTeardown = connectingCancelled && live.isInCall && live.channelId === call.channelId;
        connectingCall = null;
        if (shouldTeardown) {
          await media.leaveVoice().catch(() => {});
        }
        return;
      }

      activeCall = connectingCall;
      connectingCall = null;
      sendSignal('call_accept', call.channelId, call.fromUserId, call.video, call.callId);
      watchRoom();
      toastStore.success(call.video ? 'Görüntülü arama kabul edildi.' : 'Sesli arama kabul edildi.');
    } catch (err) {
      connectingCall = null;
      activeCall = null;
      sendSignal('call_decline', call.channelId, call.fromUserId, call.video, call.callId);
      // The join may have announced presence before failing.
      void invoke('leave_voice_channel').catch(() => {});
      toastStore.error(humanizeError(err, 'Aramaya katılınamadı.'));
    }
  },

  /** Decline the ringing invite (also used by the 30 s timeout). */
  decline(): void {
    const call = get(incomingCall);
    if (!call) return;
    markInviteHandled(call.callId, call.channelId, call.fromUserId);
    closeBanner();
    sendSignal('call_decline', call.channelId, call.fromUserId, call.video, call.callId);
  },

  /** Hang up an active 1:1 call: tell the peer once, then leave. */
  end(): void {
    const call = resolveActiveCall();
    closeBanner();
    if (call) {
      markInviteHandled(call.callId, call.channelId, call.peerId);
      sendSignal('call_end', call.channelId, call.peerId, call.video, call.callId);
    }
    // Clear before leaving so the ParticipantDisconnected / syncCallState events fired
    // during our own teardown can never trigger a second close / broadcast / toast.
    connectingCancelled = true;
    connectingCall = null;
    activeCall = null;
    teardownRoomWatch();
    const m = getLoadedMediaStore();
    if (m) void m.leaveVoice();
  },
};

registerSessionCleanup('call', () => {
  callStore.resetSession();
});
