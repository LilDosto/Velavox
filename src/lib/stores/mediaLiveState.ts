/**
 * High-frequency reactive slices split out of `mediaStore` so 2 s WebRTC stats
 * ticks and 50 ms VAD / ActiveSpeakers events only wake components that render
 * ping, diagnostics, or speaking rings — never the entire application tree.
 */
import { writable, get } from 'svelte/store';
import type { WebRtcDiagnostics } from '$lib/utils/rtcStats';

export interface MediaStatsState {
  latencyMs: number | null;
  webrtcStats: WebRtcDiagnostics | null;
}

export interface MediaSpeakingState {
  local: boolean;
  /** Active remote speaker keys (participant sid and/or identity/name). */
  remoteIds: ReadonlySet<string>;
}

const INITIAL_STATS: MediaStatsState = {
  latencyMs: null,
  webrtcStats: null,
};

const INITIAL_SPEAKING: MediaSpeakingState = {
  local: false,
  remoteIds: new Set<string>(),
};

export const mediaStatsStore = writable<MediaStatsState>(INITIAL_STATS);
export const mediaSpeakingStore = writable<MediaSpeakingState>(INITIAL_SPEAKING);
/** Lightweight boolean mirrors of `mediaStore` (zero LiveKit imports). */
export const mediaCallActiveStore = writable<boolean>(false);
export const mediaInServerVoiceStore = writable<boolean>(false);
export const mediaScreenShareActiveStore = writable<boolean>(false);

export function syncMediaLiveFlags(state: {
  isInCall: boolean;
  callMode?: string;
  isScreenSharing?: boolean;
  participants?: Array<{ isScreenSharing?: boolean }>;
}): void {
  const active = Boolean(state.isInCall);
  if (get(mediaCallActiveStore) !== active) {
    mediaCallActiveStore.set(active);
  }
  const inServerVoice = active && state.callMode === 'voice_channel';
  if (get(mediaInServerVoiceStore) !== inServerVoice) {
    mediaInServerVoiceStore.set(inServerVoice);
  }
  const screenActive = Boolean(
    state.isScreenSharing || state.participants?.some((p) => p.isScreenSharing),
  );
  if (get(mediaScreenShareActiveStore) !== screenActive) {
    mediaScreenShareActiveStore.set(screenActive);
  }
}

export function setMediaCallActive(active: boolean): void {
  if (get(mediaCallActiveStore) !== active) {
    mediaCallActiveStore.set(active);
  }
}

/**
 * Lazy runtime bridge so cold-start modules (`call.ts`, `updater.ts`) can react
 * to `mediaStore` as soon as it loads without statically importing `livekit-client`.
 */
export interface MediaStoreBridge {
  subscribe: (run: (value: any) => void) => () => void;
  getRoom: () => any;
  getDirectCallInfo: () => { channelId: string; peerId: string; video: boolean; callId: string | null } | null;
  getCallPeerId: () => string | null;
  wasDirectCallTimedOut: (callId: string | null | undefined) => boolean;
  markDirectCallConnected: (channelId?: string) => void;
  acceptDirectCall: (peerId: string, channelId: string, video: boolean, callId?: string | null) => Promise<boolean>;
  leaveVoice: () => Promise<void>;
}

let loadedMediaStore: MediaStoreBridge | null = null;
const mediaLoadListeners = new Set<(store: MediaStoreBridge) => void>();

export function registerMediaStoreBridge(store: MediaStoreBridge): void {
  loadedMediaStore = store;
  for (const cb of Array.from(mediaLoadListeners)) {
    try {
      cb(store);
    } catch { /* best effort */ }
  }
}

export function getLoadedMediaStore(): MediaStoreBridge | null {
  return loadedMediaStore;
}

export function onMediaStoreLoaded(cb: (store: MediaStoreBridge) => void): () => void {
  mediaLoadListeners.add(cb);
  if (loadedMediaStore) {
    try {
      cb(loadedMediaStore);
    } catch { /* best effort */ }
  }
  return () => {
    mediaLoadListeners.delete(cb);
  };
}

function videoDiagEqual(
  a: WebRtcDiagnostics['outboundVideo'],
  b: WebRtcDiagnostics['outboundVideo'],
): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return (
    a.codec === b.codec &&
    a.encoderImplementation === b.encoderImplementation &&
    a.decoderImplementation === b.decoderImplementation &&
    a.width === b.width &&
    a.height === b.height &&
    a.fps === b.fps &&
    a.bitrateKbps === b.bitrateKbps &&
    a.packetLossPct === b.packetLossPct &&
    a.qualityLimitationReason === b.qualityLimitationReason
  );
}

function areWebRtcDiagnosticsEqual(
  a: WebRtcDiagnostics | null,
  b: WebRtcDiagnostics | null,
): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return (
    a.rttMs === b.rttMs &&
    a.protocol === b.protocol &&
    a.candidateType === b.candidateType &&
    a.availableOutgoingKbps === b.availableOutgoingKbps &&
    videoDiagEqual(a.outboundVideo, b.outboundVideo) &&
    videoDiagEqual(a.inboundVideo, b.inboundVideo)
  );
}

export function updateMediaStats(
  latencyMs: number | null,
  webrtcStats: WebRtcDiagnostics | null,
): void {
  const prev = get(mediaStatsStore);
  const nextLatency = latencyMs !== null ? latencyMs : prev.latencyMs;
  if (prev.latencyMs === nextLatency && areWebRtcDiagnosticsEqual(prev.webrtcStats, webrtcStats)) {
    return;
  }
  mediaStatsStore.set({
    latencyMs: nextLatency,
    webrtcStats,
  });
}

export function setMediaLatencyHint(latencyMs: number | null): void {
  mediaStatsStore.update((prev) => ({
    ...prev,
    latencyMs: latencyMs === null ? null : (prev.latencyMs ?? latencyMs),
  }));
}

export function setLocalSpeaking(speaking: boolean): void {
  const cur = get(mediaSpeakingStore);
  if (cur.local === speaking) return;
  mediaSpeakingStore.set({ local: speaking, remoteIds: cur.remoteIds });
}

export function setRemoteSpeakerIds(nextIds: ReadonlySet<string>): void {
  const cur = get(mediaSpeakingStore);
  if (cur.remoteIds.size === nextIds.size) {
    let same = true;
    for (const id of nextIds) {
      if (!cur.remoteIds.has(id)) {
        same = false;
        break;
      }
    }
    if (same) return;
  }
  mediaSpeakingStore.set({ local: cur.local, remoteIds: new Set(nextIds) });
}

export function isRemoteSpeaking(
  state: MediaSpeakingState,
  ...keys: Array<string | null | undefined>
): boolean {
  if (state.remoteIds.size === 0) return false;
  for (const k of keys) {
    if (k && state.remoteIds.has(k)) return true;
  }
  return false;
}

export function resetMediaLiveState(): void {
  mediaStatsStore.set({ latencyMs: null, webrtcStats: null });
  const cur = get(mediaSpeakingStore);
  if (cur.local || cur.remoteIds.size > 0) {
    mediaSpeakingStore.set({ local: false, remoteIds: new Set<string>() });
  }
}
