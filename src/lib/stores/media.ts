/**
 * Media store — LiveKit voice/video state
 *
 * State is driven by LiveKit events, not optimistic UI flips: every local
 * track publish/mute change updates the store from the room's real state so
 * the mic button, camera tile and screen-share overlay can never desync.
 */
import { writable, get } from 'svelte/store';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { humanizeError, humanizeMediaError } from '$lib/utils/humanizeError';
import type {
  Room,
  ExternalE2EEKeyProvider,
  E2EEOptions,
  LocalAudioTrack,
  LocalTrackPublication,
  Participant,
  RemoteParticipant,
  RemoteTrack,
  RemoteTrackPublication,
  AudioCaptureOptions,
  VideoCaptureOptions,
  TrackPublishOptions,
  Track as LiveKitTrack,
} from 'livekit-client';

type LiveKitModule = typeof import('livekit-client');
let livekitMod: LiveKitModule | null = null;
let livekitLoadPromise: Promise<LiveKitModule> | null = null;

async function loadLiveKit(): Promise<LiveKitModule> {
  if (livekitMod) return livekitMod;
  livekitLoadPromise ??= import('livekit-client').then((mod) => {
    livekitMod = mod;
    return mod;
  });
  return livekitLoadPromise;
}

// Local mirror of LiveKit's wire-value enums so `livekit-client` stays out of
// the startup bundle until a user joins a voice channel or starts a call.
const Track = {
  Source: {
    Camera: 'camera' as LiveKitTrack.Source.Camera,
    Microphone: 'microphone' as LiveKitTrack.Source.Microphone,
    ScreenShare: 'screen_share' as LiveKitTrack.Source.ScreenShare,
    ScreenShareAudio: 'screen_share_audio' as LiveKitTrack.Source.ScreenShareAudio,
    Unknown: 'unknown' as LiveKitTrack.Source.Unknown,
  },
  Kind: {
    Audio: 'audio' as LiveKitTrack.Kind.Audio,
    Video: 'video' as LiveKitTrack.Kind.Video,
    Unknown: 'unknown' as LiveKitTrack.Kind.Unknown,
  },
} as const;

const VideoPresets = {
  h720: { resolution: { width: 1280, height: 720, frameRate: 30, aspectRatio: 16 / 9 } },
} as const;
import { settingsApi, mlsApi, nativeMediaApi, type NativeShareStatus } from '$lib/api/tauri';
import { toastStore } from '$lib/stores/notifications';
import { spaceStore } from '$lib/stores/spaces';
import { settingsPrefs } from '$lib/stores/settingsPrefs';
import {
  isLiveScreenVideoPublication,
  isLowScreenTrackPublication,
  isOwnScreenPublisher,
  isScreenPublisherIdentity,
  normalizeVoiceParticipantId,
  screenPublisherOwnerId,
  SecondaryLayerRequesterRegistry,
  type LowLayerProfile,
  type SecondaryLayerTarget,
} from '$lib/utils/nativeScreenShare';
import { flushTrackDetachNow } from '$lib/utils/videoTrackHandoff';
import {
  effectiveContentHint,
  effectiveDegradationPreference,
  loadScreenShareQuality,
  resolutionToCapture,
  saveScreenShareQuality,
  screenShareMaxBitrate,
  type ScreenShareQuality as ScreenSharePreset,
  type ScreenShareResolution,
} from '$lib/utils/screenShareQuality';
import {
  applySimulcastTierToEncodings,
  applyVideoPlayoutDelayHint,
  buildCameraPublishOptions,
  createAdaptationCounters,
  extractSenderStatsSample,
  mapConnectionQuality,
  screenShareAudioBitrateForTier,
  stepUplinkTier,
  VIDEO_PLAYOUT_DELAY_HINT_SEC,
  type AdaptationCounters,
  type LiveConnectionQuality,
  type UplinkTier,
  type ViewerVideoQualityPref,
} from '$lib/utils/mediaAdaptation';
import {
  DEFAULT_WEBCAM_PROFILE,
  WEBCAM_PROFILES,
  WEBCAM_PROFILE_OPTIONS,
  buildWebcamCaptureOptions,
  buildWebcamMediaTrackConstraints,
  buildWebcamPublishOptions,
  detectHardwareWebcamCodec,
  evaluateCameraStallDecision,
  fallbackWebcamProfile,
  getWebcamProfile,
  normalizeWebcamProfile,
  saveWebcamProfile,
  type WebcamProfileId,
} from '$lib/utils/cameraQuality';
import {
  computeStartBitrateKbps,
  injectStartBitrateSdp,
  isLowBandwidthUplink,
  probeHardwareVideoCodecs,
  type VideoCodecId,
} from '$lib/utils/bppEngine';
import {
  createRttSmoother,
  extractActiveCandidatePairStats,
  extractAudioStreamDiag,
  extractSplitVideoDiags,
  isSoftwareCpuBottleneck,
  pushRttSample,
  type BitrateCounterSnapshot,
  type RttSmootherState,
  type WebRtcDiagnostics,
} from '$lib/utils/rtcStats';
import {
  AiNoiseSuppressionProcessor,
  buildMicrophoneCaptureOptions,
  isAiNoiseSuppressionMode,
  preloadNoiseSuppressionAssets,
  resolveNoiseSuppressionMode,
  type MicSettingsLike,
  type NoiseSuppressionMode,
} from '$lib/audio';
import { playSound, type SoundEvent } from '$lib/utils/soundEngine';

export type CameraQualityPreset = WebcamProfileId | 'auto' | 'low' | 'balanced' | 'high';
export type CameraQualityTier = UplinkTier;

export const CAMERA_QUALITY_OPTIONS: Array<{
  value: WebcamProfileId;
  label: string;
  desc: string;
}> = WEBCAM_PROFILE_OPTIONS.map((p) => ({
  value: p.id,
  label: p.label,
  desc: p.desc,
}));

const VIEWER_DATA_SAVER_KEY = 'ldchat_viewer_data_saver';
const VIEWER_VIDEO_QUALITY_KEY = 'velavox_viewer_video_quality';

function saveCameraQualityPref(preset: CameraQualityPreset): void {
  saveWebcamProfile(normalizeWebcamProfile(preset));
}

function loadViewerVideoQualityPref(): ViewerVideoQualityPref {
  try {
    if (typeof localStorage !== 'undefined') {
      const saved = localStorage.getItem(VIEWER_VIDEO_QUALITY_KEY);
      if (saved === 'auto' || saved === 'high' || saved === 'medium' || saved === 'low') {
        return saved;
      }
    }
  } catch { /* ignore */ }
  return 'auto';
}

function saveViewerVideoQualityPref(pref: ViewerVideoQualityPref): void {
  try {
    if (typeof localStorage !== 'undefined') {
      localStorage.setItem(VIEWER_VIDEO_QUALITY_KEY, pref);
    }
  } catch { /* ignore */ }
}

function loadViewerDataSaverPref(): boolean {
  try {
    if (typeof localStorage !== 'undefined') {
      return localStorage.getItem(VIEWER_DATA_SAVER_KEY) === 'true';
    }
  } catch { /* ignore */ }
  return false;
}

function saveViewerDataSaverPref(enabled: boolean): void {
  try {
    if (typeof localStorage !== 'undefined') {
      localStorage.setItem(VIEWER_DATA_SAVER_KEY, enabled ? 'true' : 'false');
    }
  } catch { /* ignore */ }
}

function initialTierForPreset(preset: CameraQualityPreset): CameraQualityTier {
  const normalized = normalizeWebcamProfile(preset);
  if (normalized === '360p15') return 'low';
  if (normalized === '480p30') return 'balanced';
  return 'high';
}

export interface ScreenShareOptions {
  resolution?: { width: number; height: number };
  resolutionPreset?: ScreenShareResolution;
  frameRate?: number;
  audio?: boolean;
  nativeSource?: import('$lib/utils/screenShareQuality').NativeCaptureSelection | null;
}

export interface ScreenShareQuality {
  width: number;
  height: number;
  frameRate: number;
  label: string;
}

export const SCREEN_SHARE_PRESETS: ScreenShareQuality[] = [
  { width: 1920, height: 1080, frameRate: 60, label: '1080p · 60 FPS (Yüksek Kalite / Akıcı - Önerilen)' },
  { width: 1920, height: 1080, frameRate: 30, label: '1080p · 30 FPS (Full HD Standart)' },
  { width: 1280, height: 720, frameRate: 60, label: '720p · 60 FPS (Akıcı HD)' },
  { width: 1280, height: 720, frameRate: 30, label: '720p · 30 FPS (Dengeli)' },
  { width: 854, height: 480, frameRate: 30, label: '480p · 30 FPS (Düşük Bant Genişliği)' },
  { width: 854, height: 480, frameRate: 15, label: '480p · 15 FPS (Tasarruf Modu)' },
];

export type CallMode = 'idle' | 'voice_channel' | 'direct_call';
export type DirectCallPhase = 'idle' | 'ringing' | 'connected';

export const DIRECT_CALL_INVITE_RETRY_DELAYS_MS = [3_000, 7_000] as const;
export const DIRECT_CALL_TIMEOUT_MS = 35_000;

export interface VoiceState {
  isInCall: boolean;
  channelId: string | null;
  roomName: string | null;
  callMode: CallMode;
  directCallPhase: DirectCallPhase;
  directCallPeerId: string | null;
  connectionState: 'connecting' | 'connected' | 'reconnecting' | 'disconnected';
  isMuted: boolean;
  isDeafened: boolean;
  isServerMuted: boolean;
  isServerDeafened: boolean;
  canSpeak: boolean;
  isSpeaking: boolean;
  micUnavailable: boolean;
  micError: string | null;
  isCameraOn: boolean;
  isCameraBusy: boolean;
  cameraQuality: WebcamProfileId;
  activeCameraTier: CameraQualityTier;
  isScreenSharing: boolean;
  activeScreenShareTier: UplinkTier;
  selectedNativeSource: import('$lib/utils/screenShareQuality').NativeCaptureSelection | null;
  nativeShareStatus: NativeShareStatus | null;
  /** Monotonic revision bumped whenever a remote `screen_stopped` signal suppresses or releases a tile. */
  screenShareStopRev: number;
  connectionQuality: LiveConnectionQuality;
  viewerDataSaver: boolean;
  viewerVideoQuality: ViewerVideoQualityPref;
  isE2ee: boolean;
  e2eeScope: string;
  /** Round-trip time to the LiveKit SFU in milliseconds (null while unknown). */
  latencyMs: number | null;
  /** Live WebRTC transport & video diagnostics from the active candidate pair. */
  webrtcStats: WebRtcDiagnostics | null;
  /** Currently active microphone noise suppression engine/mode. */
  activeNoiseSuppression: NoiseSuppressionMode;
  participants: ParticipantInfo[];
}

import { shouldApplyServerVoiceModeration } from '$lib/utils/voiceModeration';
export { shouldApplyServerVoiceModeration };

import { registerSessionCleanup } from './sessionCleanup';
import {
  haveNativeShareStructuralFieldsChanged,
  isStatsPopoverOpen,
  mediaSpeakingStore,
  registerMediaStoreBridge,
  resetMediaLiveState,
  setLocalSpeaking,
  syncMediaLiveFlags,
  setMediaLatencyHint,
  setRemoteSpeakerIds,
  updateMediaStats,
  updateNativeShareStats,
} from './mediaLiveState';

/** Meta passed to room-data subscribers alongside the parsed JSON payload. */
export interface RoomDataMeta {
  topic: string | null;
  participantSid: string | null;
  senderIdentity: string | null;
}

/** Handler registered through `mediaStore.onRoomData`. */
export type RoomDataHandler = (payload: unknown, meta: RoomDataMeta) => void;

export interface ParticipantInfo {
  id: string;
  userId?: string;
  name: string;
  avatarHash: string | null;
  isMuted: boolean;
  isDeafened?: boolean;
  isSpeaking: boolean;
  isVideoOn: boolean;
  isScreenSharing: boolean;
  isBot?: boolean;
}

/** Minimal structural view of livekit's engine (typing only what we read). */
interface EngineLike {
  pcManager?: {
    publisher?: { getStats(): Promise<RTCStatsReport> };
    subscriber?: { getStats(): Promise<RTCStatsReport> };
  } | null;
}

const DEFAULT_AUDIO_OPTS: AudioCaptureOptions = buildMicrophoneCaptureOptions(null);

const FALLBACK_WEBRTC_AUDIO_OPTS: AudioCaptureOptions = {
  deviceId: { ideal: 'default' },
  echoCancellation: true,
  noiseSuppression: true,
  autoGainControl: true,
  channelCount: 1,
};

export function microphoneErrorText(err: unknown): string {
  const name = (err as { name?: string } | null)?.name;
  if (name === 'NotAllowedError' || name === 'PermissionDeniedError') {
    return 'Mikrofon izni verilmedi — Windows ve uygulama izinlerini kontrol edin.';
  }
  if (name === 'NotReadableError' || name === 'TrackStartError') {
    return 'Mikrofon başka bir uygulama tarafından kullanılıyor veya okunamıyor.';
  }
  if (name === 'NotFoundError' || name === 'OverconstrainedError' || name === 'DevicesNotFoundError') {
    return 'Seçili mikrofon bulunamadı — lütfen başka bir mikrofon seçin.';
  }
  return humanizeError(err, 'Mikrofon başlatılamadı.');
}

/** Set Opus music maxBitrate (64–160 kbps) on the active screen-share audio sender. */
async function setScreenAudioSenderBitrate(activeRoom: Room, maxBitrate: number): Promise<void> {
  try {
    const pub = activeRoom.localParticipant.getTrackPublication(Track.Source.ScreenShareAudio);
    const track = pub?.track as { sender?: RTCRtpSender } | undefined;
    const sender = track?.sender ?? (pub as { audioTrack?: { sender?: RTCRtpSender } } | undefined)?.audioTrack?.sender;
    if (!sender || typeof sender.getParameters !== 'function') return;
    const params = sender.getParameters();
    if (!params.encodings || params.encodings.length === 0) {
      params.encodings = [{} as RTCRtpEncodingParameters];
    }
    for (const encoding of params.encodings) {
      encoding.maxBitrate = maxBitrate;
    }
    await sender.setParameters(params);
  } catch {
    /* sender tuning is best effort */
  }
}

/**
 * MLS-aware variant of LiveKit's `ExternalE2EEKeyProvider`.
 *
 * The stock provider always stores its shared key at index 0 and hard-codes
 * `ratchetWindowSize: 0`. On an MLS epoch change the call key is replaced, so
 * simply calling `setKey()` again overwrites index 0 while receivers still hold
 * frames encrypted with the previous epoch key at that same index — those
 * frames fail to decrypt (one-way / silent audio). The SFrame trailer carries the
 * key index, and every participant derives the same per-epoch export key, so
 * installing each epoch key at a monotonically increasing index (the MLS epoch)
 * lets receivers keep the previous epoch in their keyring and decrypt both old
 * and new frames.
 */
type MlsE2eeKeyProviderInstance = ExternalE2EEKeyProvider & {
  setKey(key: string | Uint8Array | ArrayBuffer, keyIndex?: number): Promise<void>;
};

let cachedMlsKeyProviderCtor:
  | (new (ratchetWindowSize?: number) => MlsE2eeKeyProviderInstance)
  | null = null;

function getMlsE2eeKeyProviderCtor(
  lk: LiveKitModule,
): new (ratchetWindowSize?: number) => MlsE2eeKeyProviderInstance {
  if (cachedMlsKeyProviderCtor) return cachedMlsKeyProviderCtor;

  class MlsE2eeKeyProvider extends lk.ExternalE2EEKeyProvider {
    constructor(ratchetWindowSize = 4) {
      super();
      // `ExternalE2EEKeyProvider` forces `ratchetWindowSize: 0`; widen it so the
      // worker keeps neighbouring epoch keys available while frames are in flight.
      // `getOptions()` exposes the live options object the room hands to the worker.
      const options = this.getOptions();
      if (options) {
        options.ratchetWindowSize = Math.max(2, Math.trunc(ratchetWindowSize));
        if (typeof options.keyringSize !== 'number' || options.keyringSize < 16) {
          options.keyringSize = 16;
        }
      }
    }

    /**
     * Install `key` at an explicit, monotonically increasing epoch index.
     * `ExternalE2EEKeyProvider.setKey()` ignores key indices entirely, so the
     * material is derived exactly like the SDK does (PBKDF2 for strings, HKDF for
     * raw bytes) and handed to the internal key-registration hook with the index.
     */
    override async setKey(
      key: string | Uint8Array | ArrayBuffer,
      keyIndex?: number,
    ): Promise<void> {
      const raw =
        typeof key === 'string'
          ? new TextEncoder().encode(key)
          : key instanceof Uint8Array
            ? key
            : new Uint8Array(key);
      const material = await crypto.subtle.importKey(
        'raw',
        raw,
        typeof key === 'string' ? { name: 'PBKDF2' } : 'HKDF',
        false,
        ['deriveBits', 'deriveKey'],
      );
      if (keyIndex === undefined) {
        // Stock behaviour when no epoch index is supplied.
        (this as unknown as {
          onSetEncryptionKey(material: CryptoKey, participantIdentity?: string): void;
        }).onSetEncryptionKey(material);
        return;
      }
      // `onSetEncryptionKey` is marked @internal in the SDK typings, but it is the
      // only API that records key material together with its explicit index.
      (this as unknown as {
        onSetEncryptionKey(
          material: CryptoKey,
          participantIdentity?: string,
          keyIndex?: number,
        ): void;
      }).onSetEncryptionKey(material, undefined, Math.max(0, Math.trunc(keyIndex)));
    }
  }

  cachedMlsKeyProviderCtor = MlsE2eeKeyProvider;
  return cachedMlsKeyProviderCtor;
}

function createMediaStore() {
  const initialCameraQuality = DEFAULT_WEBCAM_PROFILE;
  const initialCameraTier = initialTierForPreset(initialCameraQuality);
  const initialViewerDataSaver = loadViewerDataSaverPref();
  const initialViewerVideoQuality = loadViewerVideoQualityPref();

  const rawStore = writable<VoiceState>({
    isInCall: false,
    channelId: null,
    roomName: null,
    callMode: 'idle',
    directCallPhase: 'idle',
    directCallPeerId: null,
    connectionState: 'disconnected',
    isMuted: false,
    isDeafened: false,
    isServerMuted: false,
    isServerDeafened: false,
    canSpeak: true,
    isSpeaking: false,
    micUnavailable: false,
    micError: null,
    isCameraOn: false,
    isCameraBusy: false,
    cameraQuality: initialCameraQuality,
    activeCameraTier: initialCameraTier,
    isScreenSharing: false,
    activeScreenShareTier: 'high',
    selectedNativeSource: null,
    nativeShareStatus: null,
    screenShareStopRev: 0,
    connectionQuality: 'unknown',
    viewerDataSaver: initialViewerDataSaver,
    viewerVideoQuality: initialViewerVideoQuality,
    isE2ee: false,
    e2eeScope: '',
    latencyMs: null,
    webrtcStats: null,
    activeNoiseSuppression: 'rnnoise',
    participants: [],
  });
  const subscribe = rawStore.subscribe;
  const set = (value: VoiceState) => {
    rawStore.set(value);
    syncMediaLiveFlags(value);
  };
  const update = (fn: (state: VoiceState) => VoiceState) => {
    rawStore.update((prev) => {
      const next = fn(prev);
      syncMediaLiveFlags(next);
      return next;
    });
  };

  let room: Room | null = null;
  let activeKeyProvider: MlsE2eeKeyProviderInstance | null = null;
  /** E2EE worker owned by the active room; terminated whenever the room is disposed. */
  let activeE2eeWorker: Worker | null = null;
  /** Index of the MLS epoch key currently installed (`0` = first key, monotonic). */
  let e2eeKeyIndex = 0;
  /** Last MLS call key installed, so an unchanged epoch does not churn keys. */
  let e2eeKeyFingerprint: string | null = null;
  /** Serialises overlapping MLS epoch refreshes; only the newest may install a key. */
  let e2eeRefreshSeq = 0;
  /** Human-readable scope of the active MLS media encryption (e.g. group E2EE). */
  let e2eeScopeLabel = '';
  let audioOpts: AudioCaptureOptions = DEFAULT_AUDIO_OPTS;
  let currentMicSettings: MicSettingsLike = {};
  let activeNsProcessor: AiNoiseSuppressionProcessor | null = null;
  let fallbackTrackAudioCtx: AudioContext | null = null;
  let nsSyncSeq = 0;
  let latencyTimer: ReturnType<typeof setInterval> | null = null;
  let localAudioCtx: AudioContext | null = null;
  let localAnalyser: AnalyserNode | null = null;
  let localVadSource: MediaStreamAudioSourceNode | null = null;
  let localVadTimer: ReturnType<typeof setInterval> | null = null;
  let vadTrackCleanup: (() => void) | null = null;
  /** Track analysed by the local VAD; reused so track events do not rebuild audio. */
  let localVadTrack: MediaStreamTrack | null = null;
  /** Last time each participant was reported as an active speaker (ms). */
  const speakingSeenAt = new Map<string, number>();
  /** Remote deafen state keyed by user id (mirrored from voice_presence). */
  const remoteDeafenedByUserId = new Map<string, boolean>();
  let speakingWatchdog: ReturnType<typeof setInterval> | null = null;
  /** Fallback mode (no local VAD): last time the server reported the local mic as active. */
  let localSpeakingSeenAt = 0;
  let isJoining = false;
  /**
   * Generation counter for connect/disconnect races. Every joinVoice /
   * switchVoiceChannel / leaveVoice starts a new generation; a connect whose
   * captured generation is stale must dispose itself instead of becoming a
   * ghost room or clobbering the newest session.
   */
  let joinSeq = 0;
  let screenShareGen = 0;
  let latestVoiceIntent: 'join' | 'leave' = 'leave';
  let pendingLeaveCleanup: Promise<void> | null = null;
  /** True while the native Rust companion publisher (`screen:<userId>`) is active. */
  let nativeShareActive = false;
  let nativeShareStarting = false;
  let pendingKeyframeOnStart = false;
  let nativeShareUpdating = false;
  let screenQualityUpdateSeq = 0;
  let pendingScreenQuality: ScreenSharePreset | null = null;
  let screenQualityDrainPromise: Promise<void> | null = null;
  let nativeShareStatusPollInFlight = false;
  let nativeMediaEventsWired = false;
  const secondaryLayerRequesters = new SecondaryLayerRequesterRegistry();
  let lastSecondaryTargetKey = 'off';
  /** Remote screen share owners suppressed immediately upon `screen_stopped` data-channel signal. */
  const suppressedScreenOwners = new Map<
    string,
    { stoppedAt: number; suppressedTrackSids: Set<string> }
  >();
  let screenShareStopRevCounter = 0;

  function bumpScreenShareStopRev() {
    screenShareStopRevCounter++;
    update((s) => ({ ...s, screenShareStopRev: screenShareStopRevCounter }));
  }

  function isScreenPublicationSuppressedInternal(
    ownerId: string | null | undefined,
    trackSid?: string | null,
  ): boolean {
    if (!ownerId) return false;
    const entry = suppressedScreenOwners.get(ownerId);
    if (!entry) return false;
    if (trackSid && entry.suppressedTrackSids.size > 0 && !entry.suppressedTrackSids.has(trackSid)) {
      return false;
    }
    return true;
  }

  function clearSuppressedScreenOwner(ownerId: string | null | undefined): boolean {
    if (!ownerId || !suppressedScreenOwners.has(ownerId)) return false;
    suppressedScreenOwners.delete(ownerId);
    bumpScreenShareStopRev();
    return true;
  }

  function broadcastScreenStopped(targetRoom: Room | null): Promise<boolean> {
    const localId = targetRoom?.localParticipant?.identity;
    if (!targetRoom || !localId || typeof targetRoom.localParticipant?.publishData !== 'function') {
      return Promise.resolve(false);
    }
    try {
      const bytes = new TextEncoder().encode(
        JSON.stringify({
          type: 'screen_stopped',
          ownerId: localId,
          ts: Date.now(),
        }),
      );
      return Promise.race([
        targetRoom.localParticipant.publishData(bytes, { reliable: true }).then(() => true),
        new Promise<boolean>((resolve) => setTimeout(() => resolve(false), 300)),
      ]).catch(() => false);
    } catch {
      return Promise.resolve(false);
    }
  }

  function clearNativeShareLocalState(emitStopSfx = false) {
    const hadNative = nativeShareActive;
    if (hadNative && room) {
      void broadcastScreenStopped(room);
    }
    screenShareGen++;
    nativeShareActive = false;
    nativeShareStarting = false;
    pendingKeyframeOnStart = false;
    nativeShareUpdating = false;
    pendingScreenQuality = null;
    nativeShareStatusPollInFlight = false;
    secondaryLayerRequesters.clear();
    lastSecondaryTargetKey = 'off';
    updateNativeShareStats(null);
    update((s) => ({
      ...s,
      isScreenSharing: Boolean(room?.localParticipant?.isScreenShareEnabled),
      nativeShareStatus: null,
      selectedNativeSource: null,
    }));
    if (hadNative && emitStopSfx) {
      playSfx('streamStop');
    }
  }

  function ensureNativeMediaEventListeners() {
    if (nativeMediaEventsWired || typeof window === 'undefined') return;
    nativeMediaEventsWired = true;
    void Promise.resolve(
      listen<{ reason?: string }>('native-media:stopped', (event) => {
        const reason = event?.payload?.reason;
        clearNativeShareLocalState(true);
        if (reason === 'source_closed') {
          toastStore.info('Paylaşılan pencere kapandığı için ekran paylaşımı durduruldu.');
        }
      }),
    ).catch(() => {});
    void Promise.resolve(
      listen<{ message?: string }>('native-media:error', (event) => {
        const msg = humanizeMediaError(event?.payload?.message, 'screen');
        clearNativeShareLocalState(true);
        toastStore.error(msg);
      }),
    ).catch(() => {});
  }

  function syncSecondaryLayerTarget(forceOff = false) {
    const target: SecondaryLayerTarget =
      forceOff || !nativeShareActive
        ? { enabled: false, maxHeight: null, fps: null }
        : secondaryLayerRequesters.resolveTarget();
    const key = target.enabled ? `${target.maxHeight}p${target.fps}` : 'off';
    if (key === lastSecondaryTargetKey) return;
    lastSecondaryTargetKey = key;
    if (!nativeShareActive && !forceOff) return;
    void nativeMediaApi
      .setSecondaryLayer({
        enabled: target.enabled,
        maxHeight: target.maxHeight,
        fps: target.fps,
      })
      .catch((err) => {
        console.warn('[native-media] setSecondaryLayer failed:', err);
      });
  }
  /** User's own mute intent — deafen is tracked separately so undeafen restores it. */
  let mutedByUser = false;
  let previewStream: MediaStream | null = null;
  let cameraGen = 0;
  let cameraWantedByUser = false;
  let activeCameraEndedCleanup: (() => void) | null = null;
  let cameraHotplugRecoveryInFlight = false;
  let cameraEndedRetryUsed = false;
  let cameraStallFallbackStep = 0;
  let cameraStallTimer: ReturnType<typeof setTimeout> | null = null;
  let cameraMuteTimer: ReturnType<typeof setTimeout> | null = null;
  let cameraHealthyCooldownTimer: ReturnType<typeof setTimeout> | null = null;
  let activeCameraMode: 'svc' | 'simulcast' | 'single' = 'simulcast';
  const CAMERA_STALL_WATCHDOG_MS = 4_500;
  const CAMERA_MUTE_RECOVERY_MS = 2_500;
  const CAMERA_HEALTHY_COOLDOWN_MS = 30_000;
  let lastEncryptionErrorRecoveryAt = 0;
  const ENCRYPTION_ERROR_RECOVERY_COOLDOWN_MS = 20_000;
  /** Peer of the 1:1 call this client initiated (for decline/end filtering). */
  let callPeerId: string | null = null;
  let activeCallId: string | null = null;
  let lastTimedOutCallId: string | null = null;
  let inviteRetryTimers: ReturnType<typeof setTimeout>[] = [];
  let outgoingCallTimeoutTimer: ReturnType<typeof setTimeout> | null = null;
  let outgoingRingTimer: ReturnType<typeof setTimeout> | null = null;
  let ringRequestGen = 0;
  let deviceChangeCleanup: (() => void) | null = null;
  let activeMicEndedCleanup: (() => void) | null = null;
  let hotplugRecovering = false;

  const MASTER_VOL_KEY = 'veil_master_vol';
  const participantVolumeMap: Record<string, number> = {};
  const screenShareVolumeMap: Record<string, number> = {};
  const screenShareLastNonZeroVolMap: Record<string, number> = {};
  let masterVolume = (() => {
    if (typeof window !== 'undefined') {
      try {
        const stored = localStorage.getItem(MASTER_VOL_KEY);
        if (stored !== null) {
          const val = parseFloat(stored);
          if (!Number.isNaN(val)) return Math.min(1, Math.max(0, val));
        }
      } catch { /* ignored */ }
    }
    return 1;
  })();

  interface RemoteAudioGraph {
    source: MediaStreamAudioSourceNode;
    gain: GainNode;
    trackSid: string;
    participantId: string;
    sourceType: LiveKitTrack.Source;
    trackId: string;
  }
  let remoteAudioCtx: AudioContext | null = null;
  const remoteAudioGraphs = new Map<string, RemoteAudioGraph>();

  function resolveParticipantVolKey(idOrSid: string, targetRoom: Room | null = room): string {
    if (!idOrSid) return '';
    const normalizedInput = normalizeVoiceParticipantId(idOrSid);
    if (targetRoom) {
      let p = targetRoom.remoteParticipants.get(idOrSid);
      if (!p) {
        p = Array.from(targetRoom.remoteParticipants.values()).find(
          (x) =>
            x.identity === idOrSid ||
            x.sid === idOrSid ||
            normalizeVoiceParticipantId(x.identity, x.metadata) === normalizedInput
        );
      }
      if (p?.identity) {
        return normalizeVoiceParticipantId(p.identity, p.metadata);
      }
    }
    return normalizedInput;
  }

  function disconnectRemoteAudioGraph(trackSid: string) {
    const graph = remoteAudioGraphs.get(trackSid);
    if (!graph) return;
    remoteAudioGraphs.delete(trackSid);
    try { graph.source.disconnect(); } catch { /* already disconnected */ }
    try { graph.gain.disconnect(); } catch { /* already disconnected */ }
  }

  function clearAllRemoteAudioGraphs() {
    for (const key of Array.from(remoteAudioGraphs.keys())) {
      disconnectRemoteAudioGraph(key);
    }
    if (remoteAudioCtx) {
      const ctx = remoteAudioCtx;
      remoteAudioCtx = null;
      if (ctx.state !== 'closed') {
        void ctx.close().catch(() => {});
      }
    }
  }

  /** Live data-channel subscribers (soundboard, watch-together, …). */
  const roomDataHandlers = new Set<RoomDataHandler>();

  /** Parse a raw `RoomEvent.DataReceived` payload and fan it out; malformed data is dropped. */
  function dispatchRoomData(payload: Uint8Array, participant?: RemoteParticipant, topic?: string) {
    if (!payload || payload.byteLength === 0) return;
    let parsed: unknown;
    try {
      parsed = JSON.parse(new TextDecoder().decode(payload));
    } catch {
      return;
    }
    if (!parsed || typeof parsed !== 'object') return;
    const meta: RoomDataMeta = {
      topic: typeof topic === 'string' && topic ? topic : null,
      participantSid: participant?.sid ?? null,
      senderIdentity: participant?.identity ?? null,
    };
    // Control-plane signaling for the on-demand secondary spatial layer (`screen-low`).
    // Keyed strictly on the verified LiveKit sender identity (`participant.identity`).
    const msg = parsed as Record<string, unknown>;
    if (msg.type === 'screen_low_layer' && nativeShareActive && room) {
      const localId = room.localParticipant?.identity;
      const senderId = participant?.identity;
      if (localId && senderId && msg.targetOwnerId === localId && !isScreenPublisherIdentity(senderId)) {
        const action = msg.action;
        if (action === 'request' || action === 'heartbeat') {
          const profile: LowLayerProfile = msg.profile === '480p30' ? '480p30' : '720p30';
          secondaryLayerRequesters.upsert(senderId, profile, Date.now());
          syncSecondaryLayerTarget();
        } else if (action === 'release') {
          if (secondaryLayerRequesters.remove(senderId)) {
            syncSecondaryLayerTarget();
          }
        }
      }
      return;
    }
    if (msg.type === 'screen_keyframe_req' && (nativeShareActive || nativeShareStarting) && room) {
      const localId = room.localParticipant?.identity;
      const senderId = participant?.identity;
      if (localId && senderId && msg.targetOwnerId === localId && !isScreenPublisherIdentity(senderId)) {
        if (nativeShareStarting) {
          pendingKeyframeOnStart = true;
        }
        void nativeMediaApi.requestKeyframe().catch(() => {});
      }
      return;
    }
    if (msg.type === 'screen_stopped' && room) {
      const senderId = participant?.identity;
      const ownerId = typeof msg.ownerId === 'string' ? msg.ownerId : senderId;
      if (senderId && ownerId && ownerId === senderId && !isScreenPublisherIdentity(senderId)) {
        handleRemoteScreenStopped(room, ownerId);
      }
      return;
    }
    for (const handler of Array.from(roomDataHandlers)) {
      try {
        handler(parsed, meta);
      } catch (err) {
        console.warn('[media] room-data handler failed:', err);
      }
    }
  }

  /**
   * Soft UI cue. Synchronous static call avoids dynamic-import microtask latency
   * while remaining completely non-blocking and fault-tolerant.
   * Only the SFX engine's own enable flag gates this — never `soundCalls`.
   */
  function playSfx(event: SoundEvent) {
    try {
      playSound(event);
    } catch {
      // A broken/blocked audio stack must never break a voice action.
    }
  }

  function clearOutgoingRingTimer() {
    if (outgoingRingTimer) {
      clearTimeout(outgoingRingTimer);
      outgoingRingTimer = null;
    }
  }

  function clearDirectCallTimers() {
    clearOutgoingRingTimer();
    if (outgoingCallTimeoutTimer) {
      clearTimeout(outgoingCallTimeoutTimer);
      outgoingCallTimeoutTimer = null;
    }
    if (inviteRetryTimers.length > 0) {
      for (const t of inviteRetryTimers) {
        clearTimeout(t);
      }
      inviteRetryTimers = [];
    }
  }

  function nextCallId(): string {
    if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
      return crypto.randomUUID();
    }
    return `call-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
  }

  function startRingSfx(direction: 'incoming' | 'outgoing') {
    const seq = ++ringRequestGen;
    clearOutgoingRingTimer();
    void settingsApi
      .get()
      .then((s) => s.soundCalls !== false)
      .catch(() => true)
      .then((allowed) => {
        if (!allowed || seq !== ringRequestGen) return;
        return import('$lib/utils/soundEngine').then((m) => {
          if (seq !== ringRequestGen) return;
          m.startRing(direction);
        });
      })
      .catch(() => {});
  }

  function stopRingSfx() {
    ringRequestGen++;
    clearOutgoingRingTimer();
    void import('$lib/utils/soundEngine')
      .then((m) => m.stopRing())
      .catch(() => {});
  }

  function markDirectCallConnectedInternal(channelId?: string) {
    clearDirectCallTimers();
    stopRingSfx();
    const st = get({ subscribe });
    if (
      st.isInCall &&
      st.callMode === 'direct_call' &&
      (!channelId || st.channelId === channelId) &&
      st.directCallPhase !== 'connected'
    ) {
      update((s) => ({ ...s, directCallPhase: 'connected' }));
      playSfx('join');
    }
  }

  function getParticipantVolumeInternal(participantId: string): number {
    if (!participantId) return 1;
    const key = resolveParticipantVolKey(participantId);
    if (participantVolumeMap[key] !== undefined) {
      return participantVolumeMap[key];
    }
    if (participantVolumeMap[participantId] !== undefined) {
      return participantVolumeMap[participantId];
    }
    if (typeof window !== 'undefined') {
      try {
        const stored =
          localStorage.getItem(`veil_voice_vol_${key}`) ??
          (key !== participantId ? localStorage.getItem(`veil_voice_vol_${participantId}`) : null);
        if (stored !== null) {
          const val = parseFloat(stored);
          if (!Number.isNaN(val)) {
            const clamped = Math.min(2, Math.max(0, val));
            participantVolumeMap[key] = clamped;
            return clamped;
          }
        }
      } catch { /* ignored */ }
    }
    return 1;
  }

  function getScreenShareVolumeInternal(participantId: string): number {
    if (!participantId) return 1;
    const key = resolveParticipantVolKey(participantId);
    if (screenShareVolumeMap[key] !== undefined) {
      return screenShareVolumeMap[key];
    }
    if (screenShareVolumeMap[participantId] !== undefined) {
      return screenShareVolumeMap[participantId];
    }
    if (typeof window !== 'undefined') {
      try {
        const stored =
          localStorage.getItem(`veil_screen_vol_${key}`) ??
          (key !== participantId ? localStorage.getItem(`veil_screen_vol_${participantId}`) : null);
        if (stored !== null) {
          const val = parseFloat(stored);
          if (!Number.isNaN(val)) {
            const clamped = Math.min(2, Math.max(0, val));
            screenShareVolumeMap[key] = clamped;
            return clamped;
          }
        }
      } catch { /* ignored */ }
    }
    return 1;
  }

  function computeEffectiveAudioVolume(source: LiveKitTrack.Source, participantId: string): number {
    if (get({ subscribe }).isDeafened) return 0;
    const key = resolveParticipantVolKey(participantId);
    const baseVol = source === Track.Source.ScreenShareAudio
      ? getScreenShareVolumeInternal(key)
      : getParticipantVolumeInternal(key);
    return Math.min(2, Math.max(0, baseVol * masterVolume));
  }

  function applyAudioVolumesForRoom(targetRoom: Room | null) {
    if (!targetRoom) return;
    const isDeafened = get({ subscribe }).isDeafened;
    for (const graph of remoteAudioGraphs.values()) {
      const volKey = resolveParticipantVolKey(graph.participantId, targetRoom);
      graph.participantId = volKey;
      const effectiveVol = computeEffectiveAudioVolume(graph.sourceType, volKey);
      graph.gain.gain.value = isDeafened ? 0 : effectiveVol;
    }
    for (const p of targetRoom.remoteParticipants.values()) {
      const volKey = resolveParticipantVolKey(p.identity || p.sid, targetRoom);
      const micEffective = computeEffectiveAudioVolume(Track.Source.Microphone, volKey);
      const screenEffective = computeEffectiveAudioVolume(Track.Source.ScreenShareAudio, volKey);
      try {
        p.setVolume(Math.min(1, micEffective), Track.Source.Microphone);
        p.setVolume(Math.min(1, screenEffective), Track.Source.ScreenShareAudio);
      } catch { /* ignored */ }
    }
    if (typeof document !== 'undefined') {
      document.querySelectorAll<HTMLAudioElement>('audio[id^="lk-audio-"]').forEach((el) => {
        const trackSid = el.id.replace(/^lk-audio-/, '');
        if (remoteAudioGraphs.has(trackSid)) {
          // Keep Chromium WebRTC decoding active while Web Audio GainNode drives output.
          el.muted = true;
          el.volume = 0;
          return;
        }
        const source = (el.dataset.source as LiveKitTrack.Source) || Track.Source.Microphone;
        const pid = el.dataset.participantId || el.dataset.participantSid || '';
        el.muted = isDeafened;
        el.volume = Math.min(1, computeEffectiveAudioVolume(source, pid));
      });
    }
  }

  async function loadAudioOpts(): Promise<AudioCaptureOptions> {
    try {
      const s = await settingsApi.get();
      currentMicSettings = s;
      const outputVol = (s as { outputVolume?: number }).outputVolume;
      if (outputVol !== undefined) {
        masterVolume = Math.min(1, Math.max(0, (outputVol ?? 100) / 100));
      }
      const mode = resolveNoiseSuppressionMode(s);
      preloadNoiseSuppressionAssets(mode);
      return buildMicrophoneCaptureOptions(s);
    } catch {
      return DEFAULT_AUDIO_OPTS;
    }
  }

  function destroyActiveNsProcessor() {
    nsSyncSeq++;
    const proc = activeNsProcessor;
    activeNsProcessor = null;
    if (proc) {
      void proc.destroy().catch(() => {});
    }
    const ctx = fallbackTrackAudioCtx;
    fallbackTrackAudioCtx = null;
    if (ctx && ctx.state !== 'closed') {
      void ctx.close().catch(() => {});
    }
  }

  /**
   * Synchronize the LiveKit microphone LocalAudioTrack with the user's selected
   * noise suppression mode, AEC, and Post-NS AGC settings.
   *
   * Strictly enforces:
   *   1. Mic -> AEC -> AI NS (DeepFilterNet3 / RNNoise) -> Post-NS AGC + Limiter
   *   2. 48 kHz / 480-sample framing with AudioWorklet resampler fallback
   *   3. Browser WebRTC `noiseSuppression: false` & `autoGainControl: false` when AI NS is active
   *   4. Graceful DeepFilterNet3 -> RNNoise -> WebRTC fallback so mic audio NEVER breaks
   *
   * Strictly touches ONLY `Track.Source.Microphone` (never `ScreenShareAudio`).
   */
  async function syncMicrophoneNoiseProcessor(
    targetRoom: Room | null,
    explicitSettings?: MicSettingsLike,
    opts?: { forceRebind?: boolean },
  ): Promise<void> {
    const mySeq = ++nsSyncSeq;
    let s = explicitSettings;
    if (!s) {
      try {
        s = await settingsApi.get();
        currentMicSettings = s;
      } catch {
        s = currentMicSettings;
      }
    } else {
      currentMicSettings = s;
    }
    if (mySeq !== nsSyncSeq) return;

    const mode = resolveNoiseSuppressionMode(s);
    const aec = s.echoCancellation ?? true;
    const agc = s.autoGainControl ?? true;

    const micPub = typeof targetRoom?.localParticipant?.getTrackPublication === 'function'
      ? targetRoom.localParticipant.getTrackPublication(Track.Source.Microphone)
      : undefined;
    const localAudioTrack = micPub?.audioTrack as LocalAudioTrack | undefined;

    if (!targetRoom || room !== targetRoom || !localAudioTrack) {
      if (!isAiNoiseSuppressionMode(mode) && activeNsProcessor) {
        const old = activeNsProcessor;
        activeNsProcessor = null;
        await old.destroy().catch(() => {});
      }
      update((st) => ({ ...st, activeNoiseSuppression: mode }));
      return;
    }

    if (opts?.forceRebind) {
      if (typeof localAudioTrack.getProcessor === 'function' && localAudioTrack.getProcessor()) {
        await localAudioTrack.stopProcessor().catch(() => {});
      }
      if (activeNsProcessor) {
        const old = activeNsProcessor;
        activeNsProcessor = null;
        await old.destroy().catch(() => {});
      }
      if (mySeq !== nsSyncSeq || room !== targetRoom) return;
    }

    if (isAiNoiseSuppressionMode(mode)) {
      // Rules #1 & #3: ensure AEC runs first at capture while browser NS & AGC are OFF
      await localAudioTrack
        .applyConstraints({
          echoCancellation: aec,
          noiseSuppression: false,
          autoGainControl: false,
          voiceIsolation: false,
        })
        .catch(() => {});
      if (mySeq !== nsSyncSeq || room !== targetRoom) return;

      // Fast path: hot-update or hot-swap engine on the already-attached AI processor
      if (activeNsProcessor && localAudioTrack.getProcessor() === activeNsProcessor) {
        activeNsProcessor.updateConfig({ agcEnabled: agc });
        if (activeNsProcessor.getStatus().requestedMode !== mode) {
          try {
            await activeNsProcessor.switchEngine(mode);
          } catch (swapErr) {
            console.warn('[AI-NS] Engine hot-swap failed, falling back to WebRTC NS:', swapErr);
            await localAudioTrack.stopProcessor().catch(() => {});
            await activeNsProcessor.destroy().catch(() => {});
            activeNsProcessor = null;
            await localAudioTrack
              .applyConstraints({
                echoCancellation: aec,
                noiseSuppression: true,
                autoGainControl: agc,
              })
              .catch(() => {});
            update((st) => ({ ...st, activeNoiseSuppression: 'webrtc' }));
            toastStore.info('AI gürültü bastırma başlatılamadı, standart WebRTC moduna geçildi.');
            startLocalVad();
            return;
          }
        }
        if (mySeq !== nsSyncSeq || room !== targetRoom) return;
        const effective = activeNsProcessor.getStatus().activeEngine;
        update((st) => ({ ...st, activeNoiseSuppression: effective }));
        startLocalVad();
        return;
      }

      // Ensure LocalAudioTrack has an AudioContext attached before setProcessor()
      const trackWithCtx = localAudioTrack as unknown as { audioContext?: AudioContext };
      if (!trackWithCtx.audioContext) {
        await targetRoom.startAudio().catch(() => {});
      }
      if (!trackWithCtx.audioContext) {
        const AudioCtx =
          window.AudioContext ||
          (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
        if (AudioCtx) {
          if (!fallbackTrackAudioCtx || fallbackTrackAudioCtx.state === 'closed') {
            try {
              fallbackTrackAudioCtx = new AudioCtx({ sampleRate: 48000, latencyHint: 'interactive' });
            } catch {
              fallbackTrackAudioCtx = new AudioCtx();
            }
          }
          localAudioTrack.setAudioContext(fallbackTrackAudioCtx);
        }
      }

      const processor = new AiNoiseSuppressionProcessor({
        mode,
        agcEnabled: agc,
        onFallback: (_from, to) => {
          if (room !== targetRoom) return;
          if (to === 'rnnoise') {
            update((st) => ({ ...st, activeNoiseSuppression: 'rnnoise' }));
            toastStore.info('DeepFilterNet3 yüklenemedi, hafif RNNoise AI motoruna geçildi.');
          } else {
            // Runtime WebRTC fallback if WASM processor fails mid-call
            if (activeNsProcessor === processor) {
              activeNsProcessor = null;
            }
            update((st) => ({ ...st, activeNoiseSuppression: 'webrtc' }));
            toastStore.info('AI gürültü bastırma devre dışı kaldı, standart WebRTC moduna geçildi.');
            void localAudioTrack
              .stopProcessor()
              .catch(() => {})
              .then(() =>
                localAudioTrack
                  .applyConstraints({
                    echoCancellation: aec,
                    noiseSuppression: true,
                    autoGainControl: agc,
                  })
                  .catch(() => {}),
              )
              .then(() => {
                if (room === targetRoom) startLocalVad();
              });
          }
        },
      });

      try {
        await localAudioTrack.setProcessor(processor);
        if (mySeq !== nsSyncSeq || room !== targetRoom) {
          if (localAudioTrack.getProcessor() === processor) {
            await localAudioTrack.stopProcessor().catch(() => {});
          }
          await processor.destroy().catch(() => {});
          return;
        }
        if (activeNsProcessor && activeNsProcessor !== processor) {
          await activeNsProcessor.destroy().catch(() => {});
        }
        activeNsProcessor = processor;
        const effective = processor.getStatus().activeEngine;
        update((st) => ({ ...st, activeNoiseSuppression: effective }));
        startLocalVad();
      } catch (err) {
        console.warn('[AI-NS] Failed to attach AI processor, falling back to WebRTC NS:', err);
        await processor.destroy().catch(() => {});
        if (mySeq !== nsSyncSeq || room !== targetRoom) return;
        activeNsProcessor = null;
        await localAudioTrack
          .applyConstraints({
            echoCancellation: aec,
            noiseSuppression: true,
            autoGainControl: agc,
          })
          .catch(() => {});
        update((st) => ({ ...st, activeNoiseSuppression: 'webrtc' }));
        toastStore.info('AI gürültü bastırma başlatılamadı, standart WebRTC moduna geçildi.');
        startLocalVad();
      }
      return;
    }

    // Non-AI modes ('webrtc' or 'off'): cleanly remove AI processor & apply browser constraints
    if (localAudioTrack.getProcessor()) {
      await localAudioTrack.stopProcessor().catch(() => {});
    }
    if (activeNsProcessor) {
      const old = activeNsProcessor;
      activeNsProcessor = null;
      await old.destroy().catch(() => {});
    }
    if (mySeq !== nsSyncSeq || room !== targetRoom) return;

    await localAudioTrack
      .applyConstraints({
        echoCancellation: aec,
        noiseSuppression: mode === 'webrtc',
        autoGainControl: agc,
      })
      .catch(() => {});
    update((st) => ({ ...st, activeNoiseSuppression: mode }));
    startLocalVad();
  }

  /** Reuse one local VAD AudioContext per call; create it lazily, never per track event. */
  function ensureLocalAudioContext(): AudioContext | null {
    if (localAudioCtx && localAudioCtx.state !== 'closed') return localAudioCtx;
    localAudioCtx = null;
    localAnalyser = null;
    const AudioCtx = window.AudioContext || (window as any).webkitAudioContext;
    if (!AudioCtx) return null;
    try {
      localAudioCtx = new AudioCtx();
    } catch {
      localAudioCtx = null;
    }
    return localAudioCtx;
  }

  function startLocalVad() {
    try {
      const lp = room?.localParticipant;
      const pub = lp?.getTrackPublication(Track.Source.Microphone);
      const localAudioTrack = pub?.audioTrack as LocalAudioTrack | undefined;
      // Measure the AI-denoised processedTrack when active so background noise never triggers speaking ring
      const mediaStreamTrack =
        localAudioTrack?.getProcessor()?.processedTrack ?? localAudioTrack?.mediaStreamTrack;
      if (!mediaStreamTrack) {
        stopLocalVad();
        return;
      }
      // Track events fire constantly (publish/mute/unmute). When this exact
      // track is already analysed there is nothing to rebuild: recreating the
      // AudioContext on every event caused speaking-ring flicker and leaked
      // AudioContexts in WebView2.
      if (localVadTimer && localAnalyser && localVadTrack === mediaStreamTrack) {
        return;
      }

      stopLocalVad();
      localVadTrack = mediaStreamTrack;

      // Safety reset: a dead/ended/muted track must never leave the ring lit.
      const onTrackGone = () => {
        setLocalSpeaking(false);
      };
      mediaStreamTrack.addEventListener('ended', onTrackGone);
      mediaStreamTrack.addEventListener('mute', onTrackGone);
      vadTrackCleanup = () => {
        mediaStreamTrack.removeEventListener('ended', onTrackGone);
        mediaStreamTrack.removeEventListener('mute', onTrackGone);
      };

      const stream = new MediaStream([mediaStreamTrack]);
      const ctx = ensureLocalAudioContext();
      if (!ctx) return;
      // A suspended context yields silence, which used to keep the ring off.
      if (ctx.state === 'suspended') void ctx.resume().catch(() => {});
      const source = ctx.createMediaStreamSource(stream);
      const analyser = ctx.createAnalyser();
      analyser.fftSize = 1024;
      analyser.smoothingTimeConstant = 0;
      source.connect(analyser);
      localVadSource = source;
      localAnalyser = analyser;

      // Hysteresis VAD: attack above -48 dB, release below -54 dB, 280 ms hold.
      const ATTACK_DB = -48;
      const RELEASE_DB = -54;
      const HOLD_MS = 280;
      const TICK_MS = 50;
      const floatBuf = new Float32Array(analyser.fftSize);
      const byteBuf = new Uint8Array(analyser.fftSize);
      let holdUntil = 0;
      let lastFrameAt = Date.now();

      const readLevelDb = (): number | null => {
        if (typeof analyser.getFloatTimeDomainData === 'function') {
          analyser.getFloatTimeDomainData(floatBuf);
          let sum = 0;
          for (let i = 0; i < floatBuf.length; i++) sum += floatBuf[i] * floatBuf[i];
          const rms = Math.sqrt(sum / floatBuf.length);
          if (!Number.isFinite(rms) || rms <= 0) return null;
          return 20 * Math.log10(rms);
        }
        analyser.getByteTimeDomainData(byteBuf);
        let sum = 0;
        for (let i = 0; i < byteBuf.length; i++) {
          const v = (byteBuf[i] - 128) / 128;
          sum += v * v;
        }
        const rms = Math.sqrt(sum / byteBuf.length);
        if (!Number.isFinite(rms) || rms <= 0) return null;
        return 20 * Math.log10(rms);
      };

      localVadTimer = setInterval(() => {
        if (!room || !localAnalyser) return;
        const current = get({ subscribe });
        const speakingNow = get(mediaSpeakingStore).local;
        if (current.isMuted || current.isDeafened) {
          holdUntil = 0;
          if (speakingNow) setLocalSpeaking(false);
          return;
        }
        if (localAudioCtx?.state === 'suspended') {
          void localAudioCtx.resume().catch(() => {});
        }

        const level = readLevelDb();
        const now = Date.now();
        if (level === null) {
          // No usable frames: bail out instead of holding a stale state.
          if (now - lastFrameAt > 400 && speakingNow) {
            holdUntil = 0;
            setLocalSpeaking(false);
          }
          return;
        }
        lastFrameAt = now;

        if (level >= ATTACK_DB) {
          holdUntil = now + HOLD_MS;
          if (!speakingNow) setLocalSpeaking(true);
          return;
        }

        if (level < RELEASE_DB) {
          if (holdUntil !== 0 && now >= holdUntil && speakingNow) {
            holdUntil = 0;
            setLocalSpeaking(false);
          }
          return;
        }

        // Between release and attack: keep the current state (hysteresis band).
        if (speakingNow) holdUntil = now + HOLD_MS;
      }, TICK_MS);
    } catch {
      // Local VAD is best-effort
    }
  }

  function stopLocalVad(closeContext = false) {
    if (localVadTimer) {
      clearInterval(localVadTimer);
      localVadTimer = null;
    }
    vadTrackCleanup?.();
    vadTrackCleanup = null;
    try {
      localVadSource?.disconnect();
    } catch { /* already disconnected */ }
    localVadSource = null;
    localAnalyser = null;
    localVadTrack = null;
    if (closeContext && localAudioCtx) {
      // Only call teardown closes the shared context: mute/unmute and track
      // churn keep reusing it, which is what prevents the AudioContext leak.
      void localAudioCtx.close().catch(() => {});
      localAudioCtx = null;
    }
    setLocalSpeaking(false);
  }

  /**
   * Remote speaking is event driven: LiveKit only re-emits ActiveSpeakersChanged
   * when the set changes, so a lost "stopped speaking" event left the green ring
   * latched on. Clear any speaking flag that has not been refreshed for 2.2s.
   */
  function startSpeakingWatchdog() {
    if (speakingWatchdog) return;
    const SPEAKING_TTL_MS = 2200;
    speakingWatchdog = setInterval(() => {
      const now = Date.now();
      const state = get({ subscribe });
      const speakingState = get(mediaSpeakingStore);
      if (speakingState.remoteIds.size > 0) {
        const nextRemote = new Set<string>();
        for (const id of speakingState.remoteIds) {
          const seen = speakingSeenAt.get(id);
          if (seen !== undefined && now - seen < SPEAKING_TTL_MS) {
            nextRemote.add(id);
          }
        }
        if (nextRemote.size !== speakingState.remoteIds.size) {
          setRemoteSpeakerIds(nextRemote);
        }
      }
      if (
        !localVadTimer &&
        speakingState.local &&
        !state.isMuted &&
        localSpeakingSeenAt > 0 &&
        now - localSpeakingSeenAt > SPEAKING_TTL_MS
      ) {
        localSpeakingSeenAt = 0;
        setLocalSpeaking(false);
      }
    }, 400);
  }

  function stopSpeakingWatchdog() {
    if (speakingWatchdog) {
      clearInterval(speakingWatchdog);
      speakingWatchdog = null;
    }
  }

  /** Refresh the local mic/camera/screen state from the room's real tracks. */
  function syncLocalState() {
    if (!room) return;
    const lp = room.localParticipant;
    const isMicEnabled = lp.isMicrophoneEnabled;
    const isCamEnabled = lp.isCameraEnabled;
    const isScreenEnabled = nativeShareActive || lp.isScreenShareEnabled;
    update(s => ({
      ...s,
      isMuted: !isMicEnabled || !s.canSpeak || s.isServerMuted || s.isDeafened,
      isCameraOn: isCamEnabled,
      isScreenSharing: isScreenEnabled,
      isSpeaking: isMicEnabled && s.canSpeak && !s.isServerMuted ? s.isSpeaking : false,
    }));
    if (isMicEnabled) {
      startLocalVad();
    } else {
      stopLocalVad();
    }
  }

  const CAMERA_RESOLUTION = VideoPresets.h720.resolution;
  const CAMERA_LOW_RESOLUTION = { width: 640, height: 360, frameRate: 24 };
  let camCounters: AdaptationCounters = createAdaptationCounters();
  let screenCounters: AdaptationCounters = createAdaptationCounters();

  function withTimeout<T>(promise: Promise<T>, ms: number, label: string): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`${label} zaman aşımına uğradı.`)), ms);
      promise.then(
        (v) => { clearTimeout(timer); resolve(v); },
        (e) => { clearTimeout(timer); reject(e); },
      );
    });
  }

  function resetAdaptiveCounters() {
    camCounters = createAdaptationCounters();
    screenCounters = createAdaptationCounters();
  }

  function cameraCaptureOptions(deviceId: string | null, preset = get({ subscribe }).cameraQuality): VideoCaptureOptions {
    return buildWebcamCaptureOptions(normalizeWebcamProfile(preset), deviceId);
  }

  async function applyCameraTierToActiveSender(targetRoom: Room, tier: CameraQualityTier): Promise<boolean> {
    try {
      const pub = targetRoom.localParticipant.getTrackPublication(Track.Source.Camera);
      if (!pub?.track || pub.isMuted) return false;
      const sender = (pub.track as { sender?: RTCRtpSender } | undefined)?.sender;
      if (!sender || typeof sender.getParameters !== 'function' || typeof sender.setParameters !== 'function') {
        return false;
      }
      const params = sender.getParameters();
      if (!params.encodings || params.encodings.length === 0) return false;

      // Never mutate scaleResolutionDownBy on active SVC encodings (can throw or reset encoder).
      const hasSvc = params.encodings.some((enc) =>
        Boolean((enc as RTCRtpEncodingParameters & { scalabilityMode?: string }).scalabilityMode),
      );
      if (hasSvc) {
        return false;
      }

      const profileSpec = getWebcamProfile(get({ subscribe }).cameraQuality);
      const msSettings =
        typeof (pub.track as { mediaStreamTrack?: MediaStreamTrack }).mediaStreamTrack?.getSettings === 'function'
          ? (pub.track as { mediaStreamTrack?: MediaStreamTrack }).mediaStreamTrack!.getSettings()
          : {};
      applySimulcastTierToEncodings(
        params.encodings,
        'camera',
        tier,
        profileSpec.maxBitrate,
        profileSpec.fps,
        {
          sourceWidth: msSettings.width ?? profileSpec.width,
          sourceHeight: msSettings.height ?? profileSpec.height,
          codec: activeCameraCodec,
          availableOutgoingBitrate: lastAvailableOutgoingBitrate,
        },
      );
      params.degradationPreference = profileSpec.degradationPreference;
      await sender.setParameters(params);
      console.info('[camera] adapted simulcast tier ->', tier, `profile=${profileSpec.id} layers=${params.encodings.length}`);
      return true;
    } catch (err) {
      console.warn('[camera] sender setParameters skipped, keeping active profile:', err);
      return false;
    }
  }

  async function applyScreenShareTierToActiveSender(
    targetRoom: Room,
    tier: UplinkTier,
    quality: ScreenSharePreset,
  ): Promise<boolean> {
    try {
      const pub = targetRoom.localParticipant.getTrackPublication(Track.Source.ScreenShare);
      if (!pub?.track || pub.isMuted) return false;
      const sender = (pub.track as { sender?: RTCRtpSender } | undefined)?.sender;
      if (!sender || typeof sender.getParameters !== 'function' || typeof sender.setParameters !== 'function') {
        return false;
      }
      const params = sender.getParameters();
      if (!params.encodings || params.encodings.length === 0) return false;

      const maxBitrate = screenShareMaxBitrate(quality.resolution, quality.fps);
      const msSettings =
        typeof (pub.track as { mediaStreamTrack?: MediaStreamTrack }).mediaStreamTrack?.getSettings === 'function'
          ? (pub.track as { mediaStreamTrack?: MediaStreamTrack }).mediaStreamTrack!.getSettings()
          : {};
      applySimulcastTierToEncodings(params.encodings, 'screen', tier, maxBitrate, quality.fps, {
        contentHint: effectiveContentHint(quality),
        sourceWidth: msSettings.width ?? (quality.resolution === '720p' ? 1280 : quality.resolution === '480p' ? 854 : 1920),
        sourceHeight: msSettings.height ?? (quality.resolution === '720p' ? 720 : quality.resolution === '480p' ? 480 : 1080),
        codec: activeScreenCodec,
        availableOutgoingBitrate: lastAvailableOutgoingBitrate,
      });
      params.degradationPreference = effectiveDegradationPreference(quality);
      await sender.setParameters(params);
      if (quality.audio) {
        await setScreenAudioSenderBitrate(targetRoom, screenShareAudioBitrateForTier(tier));
      }
      console.info('[screen] adapted simulcast tier ->', tier, `layers=${params.encodings.length} max=${maxBitrate}`);
      return true;
    } catch (err) {
      console.warn('[screen] sender setParameters skipped:', err);
      return false;
    }
  }

  function cameraErrorText(err: unknown): string {
    return humanizeMediaError(err, 'camera');
  }

  function countNonScreenRemoteParticipants(targetRoom: Room | null): number {
    if (!targetRoom?.remoteParticipants) return 0;
    let count = 0;
    for (const p of targetRoom.remoteParticipants.values()) {
      if (!isScreenPublisherIdentity(p.identity)) count++;
    }
    return count;
  }

  function clearCameraStallTimer() {
    if (cameraStallTimer) {
      clearTimeout(cameraStallTimer);
      cameraStallTimer = null;
    }
  }

  function scheduleCameraStallWatchdog(
    activeRoom: Room,
    camGen: number,
    deviceId: string | null,
    profileId: WebcamProfileId,
    usedCodec: VideoCodecId,
  ): void {
    clearCameraStallTimer();
    cameraStallTimer = setTimeout(() => {
      cameraStallTimer = null;
      if (room !== activeRoom || cameraGen !== camGen || !cameraWantedByUser) return;
      void (async () => {
        const lp = activeRoom.localParticipant;
        const pub =
          typeof lp?.getTrackPublication === 'function'
            ? lp.getTrackPublication(Track.Source.Camera)
            : undefined;
        const msTrack = pub?.track?.mediaStreamTrack;
        const localTrackLive = Boolean(pub?.track && msTrack && msTrack.readyState === 'live');
        const settings =
          msTrack && typeof msTrack.getSettings === 'function' ? msTrack.getSettings() : undefined;
        const localCaptureDimsZero = Boolean(
          settings &&
            typeof settings.width === 'number' &&
            typeof settings.height === 'number' &&
            (settings.width === 0 || settings.height === 0),
        );
        const remoteViewerCount = countNonScreenRemoteParticipants(activeRoom);
        let hasOutboundVideoReport = false;
        let framesEncoded = 0;
        let bytesSent = 0;
        if (remoteViewerCount > 0 && localTrackLive) {
          const sender = (pub?.track as { sender?: RTCRtpSender } | undefined)?.sender;
          if (sender && typeof sender.getStats === 'function') {
            const report = await sender.getStats().catch(() => null);
            report?.forEach((raw) => {
              const r = raw as unknown as Record<string, unknown>;
              if (
                r.type === 'outbound-rtp' &&
                (r.kind === 'video' || r.mediaType === 'video') &&
                r.active !== false
              ) {
                hasOutboundVideoReport = true;
                if (typeof r.framesEncoded === 'number') {
                  framesEncoded += r.framesEncoded;
                }
                if (typeof r.bytesSent === 'number') {
                  bytesSent += r.bytesSent;
                }
              }
            });
          }
        }

        if (room !== activeRoom || cameraGen !== camGen || !cameraWantedByUser) return;
        const decision = evaluateCameraStallDecision({
          localTrackLive,
          localCaptureDimsZero,
          remoteViewerCount,
          hasOutboundVideoReport,
          framesEncoded,
          bytesSent,
        });
        if (decision === 'healthy' || decision === 'ok_alone_dynacast') {
          return;
        }
        console.warn(`[camera] stall watchdog triggered (${decision}) step=${cameraStallFallbackStep} codec=${usedCodec}`);
        if (cameraStallFallbackStep >= 2) {
          cameraWantedByUser = false;
          await dropCameraPublication(activeRoom).catch(() => {});
          if (room === activeRoom) syncLocalState();
          toastStore.error('Kameradan görüntü alınamadı. Kamera sürücünü veya başka uygulamaların erişimini kontrol et.');
          return;
        }
        cameraStallFallbackStep++;
        const nextCodec: VideoCodecId = usedCodec === 'vp9' ? 'h264' : 'vp8';
        const nextProfile =
          cameraStallFallbackStep >= 2
            ? (fallbackWebcamProfile(profileId) ?? '360p15')
            : profileId;
        try {
          await dropCameraPublication(activeRoom);
          if (room !== activeRoom || !cameraWantedByUser) return;
          const retryGen = ++cameraGen;
          await enableCamera(deviceId, {
            gen: retryGen,
            fromRecovery: true,
            forcedCodec: nextCodec,
            forcedProfile: nextProfile,
            disableSvc: true,
          });
          if (room === activeRoom) syncLocalState();
        } catch (err) {
          if (room === activeRoom) {
            cameraWantedByUser = false;
            await dropCameraPublication(activeRoom).catch(() => {});
            syncLocalState();
            toastStore.error(cameraErrorText(err));
          }
        }
      })();
    }, CAMERA_STALL_WATCHDOG_MS);
  }

  /**
   * Publish Track.Source.Camera on the active room and prove the result is a
   * live track. A stale/unplugged saved deviceId (OverconstrainedError,
   * NotFoundError, NotReadableError) is retried once with the default camera —
   * otherwise the call silently stays without video. Never swallows an error.
   */
  async function enableCamera(
    preferredDeviceId?: string | null,
    opts?: {
      gen?: number;
      fromRecovery?: boolean;
      forcedCodec?: VideoCodecId;
      forcedProfile?: WebcamProfileId;
      disableSvc?: boolean;
    },
  ): Promise<LocalTrackPublication> {
    const activeRoom = room;
    if (!activeRoom) throw new Error('Ses odasına bağlı değilsiniz.');
    const startGen = joinSeq;
    const camGen = opts?.gen ?? cameraGen;
    const lp = activeRoom.localParticipant;
    const isStaleCameraAttempt = () =>
      room !== activeRoom || joinSeq !== startGen || cameraGen !== camGen;

    let deviceId: string | null =
      preferredDeviceId !== undefined ? normalizeDeviceId(preferredDeviceId) : null;
    if (preferredDeviceId === undefined) {
      try {
        deviceId = normalizeDeviceId((await settingsApi.get()).videoDeviceId ?? null);
      } catch { /* fall back to the default camera */ }
      if (isStaleCameraAttempt()) {
        throw new Error('Kamera başlatma iptal edildi (oturum değişti).');
      }
    }

    const publish = async (id: string | null): Promise<LocalTrackPublication> => {
      // Always drop any previous/muted camera publication first so LiveKit never
      // silently ignores capOpts/pubOpts by falling into track.unmute().
      if (typeof lp.getTrackPublication === 'function' && lp.getTrackPublication(Track.Source.Camera)) {
        await dropCameraPublication(activeRoom);
        if (isStaleCameraAttempt()) {
          throw new Error('Kamera başlatma iptal edildi (oturum değişti).');
        }
      }
      setRoomVideoCaptureDevice(activeRoom, id);

      let profileId = opts?.forcedProfile ?? normalizeWebcamProfile(get({ subscribe }).cameraQuality);
      const tier = initialTierForPreset(profileId);
      camCounters = createAdaptationCounters();
      update(s => ({ ...s, activeCameraTier: tier }));

      const stCurr = get({ subscribe });
      // Do NOT feed audio-only availableOutgoingBitrate into initial camera BWE checks
      // (a mic-only room typically reports 300-1500 kbps and wrongly throttles cameras to 480p24).
      const lowBandwidth = isLowBandwidthUplink({
        availableOutgoingBitrate: null,
        connectionQuality: stCurr.connectionQuality,
        saveData: getSaveDataPref(),
        downlinkMbps: getEstimatedDownlinkMbps(),
      });
      const e2eeActive = Boolean(
        activeRoom.localParticipant?.isE2EEEnabled || stCurr.isE2ee || activeKeyProvider,
      );
      const hardwareAcceleration = get(settingsPrefs).hardwareAcceleration !== false;
      const hw = opts?.forcedCodec
        ? {
            codec: opts.forcedCodec,
            mode: (lowBandwidth ? 'single' : 'simulcast') as 'svc' | 'simulcast' | 'single',
            scalabilityMode: undefined,
            powerEfficient: false,
          }
        : await detectHardwareWebcamCodec({
            lowBandwidth,
            e2eeActive,
            hardwareAcceleration,
          });
      if (isStaleCameraAttempt()) {
        throw new Error('Kamera başlatma iptal edildi (oturum değişti).');
      }
      const effectiveMode = opts?.disableSvc && hw.mode === 'svc' ? 'simulcast' : hw.mode;
      activeCameraCodec = hw.codec;
      activeCameraMode = effectiveMode;
      let triedUnconstrainedFallback = false;
      let pub: LocalTrackPublication | undefined;
      while (true) {
        const capOpts = triedUnconstrainedFallback
          ? (id ? { deviceId: { exact: id } } : undefined)
          : cameraCaptureOptions(id, profileId);
        const pubOpts = buildWebcamPublishOptions(profileId, hw.codec, {
          useSvc: effectiveMode === 'svc',
          scalabilityMode: effectiveMode === 'svc' ? hw.scalabilityMode : undefined,
          backupCodec: !lowBandwidth && effectiveMode === 'svc',
          lowBandwidth: lowBandwidth || triedUnconstrainedFallback,
        });
        try {
          pub = await withTimeout(
            lp.setCameraEnabled(true, capOpts, pubOpts),
            10_000,
            'Kamera başlatma',
          );
          break;
        } catch (primaryErr) {
          if (isStaleCameraAttempt()) {
            await dropCameraPublication(activeRoom);
            throw new Error('Kamera başlatma iptal edildi (oturum değişti).');
          }
          const errName = (primaryErr as { name?: string } | null)?.name;
          if (errName === 'OverconstrainedError') {
            const lower = fallbackWebcamProfile(profileId);
            if (lower) {
              console.warn(`[camera] ${profileId} unsupported by sensor, falling back to ${lower}`);
              profileId = lower;
              continue;
            }
            if (!triedUnconstrainedFallback) {
              console.warn('[camera] all profiles Overconstrained — trying bare { video: true } fallback');
              triedUnconstrainedFallback = true;
              continue;
            }
            await dropCameraPublication(activeRoom);
            throw primaryErr;
          }
          if (errName === 'NotFoundError' || errName === 'NotReadableError' || errName === 'NotAllowedError') {
            await dropCameraPublication(activeRoom);
            throw primaryErr;
          }
          await dropCameraPublication(activeRoom);
          if (isStaleCameraAttempt()) {
            throw new Error('Kamera başlatma iptal edildi (oturum değişti).');
          }
          const fallbackCodec: VideoCodecId = hw.codec === 'h264' ? 'vp8' : 'h264';
          activeCameraCodec = fallbackCodec;
          try {
            pub = await withTimeout(
              lp.setCameraEnabled(
                true,
                capOpts,
                buildWebcamPublishOptions(profileId, fallbackCodec, { lowBandwidth }),
              ),
              10_000,
              'Kamera başlatma',
            );
          } catch (fallbackErr) {
            await dropCameraPublication(activeRoom);
            throw fallbackErr;
          }
          break;
        }
      }
      pub = pub ?? (typeof lp.getTrackPublication === 'function' ? lp.getTrackPublication(Track.Source.Camera) : undefined);
      if (isStaleCameraAttempt()) {
        if (pub?.track) {
          try { pub.track.stop(); } catch { /* best effort */ }
          try { pub.track.mediaStreamTrack?.stop(); } catch { /* best effort */ }
          await lp.unpublishTrack(pub.track).catch(() => {});
        }
        await dropCameraPublication(activeRoom);
        throw new Error('Kamera başlatma iptal edildi (oturum değişti).');
      }
      const msTrack = pub?.track?.mediaStreamTrack;
      if (!pub?.track || msTrack?.readyState !== 'live') {
        await dropCameraPublication(activeRoom);
        throw new Error('Kamera yayını oluştu ama canlı video track yok');
      }
      const spec = WEBCAM_PROFILES[profileId];
      if ('contentHint' in msTrack) {
        try {
          msTrack.contentHint = spec.contentHint;
        } catch { /* unsupported */ }
      }
      wireActiveCameraHotplug(activeRoom);
      if (!opts?.fromRecovery) {
        cameraEndedRetryUsed = false;
        cameraStallFallbackStep = 0;
      }
      scheduleCameraStallWatchdog(activeRoom, camGen, id, profileId, activeCameraCodec);
      const activeId = (msTrack.getSettings?.() as MediaTrackSettings | undefined)?.deviceId;
      console.info('[camera] published local', pub.trackSid, pub.source, `profile=${profileId} codec=${activeCameraCodec} simulcast=${spec.simulcast}`, activeId ?? id ?? 'default');
      return pub;
    };

    let firstError: unknown;
    if (deviceId) {
      try {
        return await publish(deviceId);
      } catch (err) {
        firstError = err;
        console.warn('[camera] saved deviceId failed, retrying with default camera:', err);
        await dropCameraPublication(activeRoom);
        setRoomVideoCaptureDevice(activeRoom, null);
        if (isStaleCameraAttempt()) {
          throw new Error('Kamera başlatma iptal edildi (oturum değişti).');
        }
        // Give exclusive Windows camera drivers a brief moment to release the handle.
        await new Promise((resolve) => setTimeout(resolve, 200));
        if (isStaleCameraAttempt()) {
          throw new Error('Kamera başlatma iptal edildi (oturum değişti).');
        }
      }
    }
    try {
      return await publish(null);
    } catch (err) {
      await dropCameraPublication(activeRoom);
      throw firstError ?? err;
    }
  }

  let latencyProbeInFlight = false;
  let softwareEncoderWarned = false;
  let rttSmoother: RttSmootherState = createRttSmoother();
  let lastAvailableOutgoingBitrate: number | null = null;
  let activeScreenCodec: VideoCodecId = 'h264';
  let activeCameraCodec: VideoCodecId = 'h264';
  const wrappedPeerConnections = new WeakSet<object>();

  function getEstimatedDownlinkMbps(): number | null {
    try {
      const conn = (navigator as Navigator & { connection?: { downlink?: number; saveData?: boolean } }).connection;
      return typeof conn?.downlink === 'number' && Number.isFinite(conn.downlink) ? conn.downlink : null;
    } catch {
      return null;
    }
  }

  function getSaveDataPref(): boolean {
    try {
      const conn = (navigator as Navigator & { connection?: { saveData?: boolean } }).connection;
      return conn?.saveData === true;
    } catch {
      return false;
    }
  }

  function installStartBitrateHook(targetRoom: Room): void {
    const wrapPc = (pc: RTCPeerConnection | null | undefined) => {
      if (!pc || typeof pc.setLocalDescription !== 'function' || wrappedPeerConnections.has(pc)) return;
      wrappedPeerConnections.add(pc);
      const origSetLocal = pc.setLocalDescription.bind(pc);
      pc.setLocalDescription = (async (desc?: RTCLocalSessionDescriptionInit) => {
        if (desc && desc.type === 'offer' && typeof desc.sdp === 'string' && desc.sdp.includes('m=video')) {
          const stNow = get({ subscribe });
          const preset = loadScreenShareQuality();
          const targetMax = stNow.isScreenSharing
            ? screenShareMaxBitrate(preset.resolution, preset.fps)
            : getWebcamProfile(stNow.cameraQuality).maxBitrate;
          const startKbps = computeStartBitrateKbps({
            estimatedUplinkBps: lastAvailableOutgoingBitrate,
            connectionQuality: stNow.connectionQuality,
            saveData: getSaveDataPref(),
            targetMaxBitrateBps: targetMax,
          });
          const patched = injectStartBitrateSdp(desc.sdp, startKbps);
          return origSetLocal({ ...desc, sdp: patched });
        }
        return origSetLocal(desc as RTCLocalSessionDescriptionInit);
      }) as typeof pc.setLocalDescription;
    };

    try {
      const engine = (targetRoom as unknown as {
        engine?: {
          pcManager?: { publisher?: { pc?: RTCPeerConnection } };
          on?: (event: string, cb: (pub?: { pc?: RTCPeerConnection }) => void) => void;
        };
      }).engine;
      wrapPc(engine?.pcManager?.publisher?.pc);
      engine?.on?.('transportsCreated', (pub) => wrapPc(pub?.pc));
    } catch {
      // Optional hook; safe to skip on mock rooms or older engine internals.
    }
  }
  let diagBitrateCounters = new Map<string, BitrateCounterSnapshot>();

  function startLatencyProbe() {
    stopLatencyProbe();
    resetAdaptiveCounters();
    rttSmoother = createRttSmoother(Date.now());
    diagBitrateCounters.clear();
    latencyTimer = setInterval(async () => {
      if (latencyProbeInFlight) return;
      const r = room;
      if (!r || r.state !== 'connected') return;
      latencyProbeInFlight = true;
      try {
        const engine = r.engine as unknown as EngineLike | undefined;
        const pub = engine?.pcManager?.publisher;
        const sub = engine?.pcManager?.subscriber;
        if (!pub && !sub) return;

        const stNow = get({ subscribe });
        const statsOpen = isStatsPopoverOpen();
        const hasRemoteVideo = Array.from(r.remoteParticipants?.values?.() ?? []).some((p) => {
          const pubs = p.trackPublications?.values?.();
          if (!pubs) return false;
          for (const pub of pubs) {
            if (pub?.kind === Track.Kind.Video && pub.isSubscribed && !pub.isMuted) return true;
          }
          return false;
        });

        const pubStatsPromise = pub ? pub.getStats().catch(() => null) : Promise.resolve(null);
        const pubStats = await pubStatsPromise;
        let activePair = extractActiveCandidatePairStats(pubStats);
        const needSubStats = Boolean(sub) && (statsOpen || hasRemoteVideo || activePair.rttMs === null);
        const subStats = needSubStats ? await sub!.getStats().catch(() => null) : null;

        const now = Date.now();
        // Strictly inspect the ACTIVE selected candidate pair (`transport.selectedCandidatePairId`),
        // falling back to subscriber only if publisher has no active selected pair yet.
        if (activePair.rttMs === null && subStats) {
          const subPair = extractActiveCandidatePairStats(subStats);
          if (subPair.rttMs !== null || activePair.pairId === null) {
            activePair = {
              pairId: activePair.pairId ?? subPair.pairId,
              rttMs: subPair.rttMs,
              availableOutgoingBitrate:
                activePair.availableOutgoingBitrate ?? subPair.availableOutgoingBitrate,
              protocol: activePair.protocol ?? subPair.protocol,
              candidateType: activePair.candidateType ?? subPair.candidateType,
            };
          }
        }

        const smoothed = pushRttSample(rttSmoother, activePair.rttMs, now);
        rttSmoother = smoothed.state;
        const verifiedRttMs = smoothed.smoothedMs;
        const availableOutgoingBitrate = activePair.availableOutgoingBitrate;
        if (availableOutgoingBitrate !== null && Number.isFinite(availableOutgoingBitrate)) {
          lastAvailableOutgoingBitrate = availableOutgoingBitrate;
        }

        const localScreenTrackIds = new Set<string>();
        const localCamTrackIds = new Set<string>();
        const remoteScreenTrackIds = new Set<string>();
        const remoteCamTrackIds = new Set<string>();
        const lpCamTrackId = r.localParticipant?.getTrackPublication(Track.Source.Camera)?.track?.mediaStreamTrack?.id;
        if (lpCamTrackId) localCamTrackIds.add(lpCamTrackId);
        const lpScrTrackId = r.localParticipant?.getTrackPublication(Track.Source.ScreenShare)?.track?.mediaStreamTrack?.id;
        if (lpScrTrackId) localScreenTrackIds.add(lpScrTrackId);
        if (r.remoteParticipants) {
          for (const rp of r.remoteParticipants.values()) {
            const isCompScr = isScreenPublisherIdentity(rp.identity);
            for (const pub of rp.trackPublications?.values?.() ?? []) {
              const tid = pub?.track?.mediaStreamTrack?.id;
              if (!tid || pub.kind !== Track.Kind.Video) continue;
              if (isCompScr || pub.source === Track.Source.ScreenShare) remoteScreenTrackIds.add(tid);
              else if (pub.source === Track.Source.Camera) remoteCamTrackIds.add(tid);
            }
          }
        }

        const outSplit = extractSplitVideoDiags(pubStats, 'outbound', diagBitrateCounters, {
          cameraTrackIds: localCamTrackIds,
          screenTrackIds: localScreenTrackIds,
        });
        const inSplit = extractSplitVideoDiags(subStats, 'inbound', diagBitrateCounters, {
          cameraTrackIds: remoteCamTrackIds,
          screenTrackIds: remoteScreenTrackIds,
        });
        const inboundAudio = extractAudioStreamDiag(subStats, 'inbound', diagBitrateCounters);
        const outboundAudio = extractAudioStreamDiag(pubStats, 'outbound', diagBitrateCounters);
        const webrtcStats: WebRtcDiagnostics = {
          rttMs: verifiedRttMs,
          protocol: activePair.protocol,
          candidateType: activePair.candidateType,
          availableOutgoingKbps:
            availableOutgoingBitrate !== null ? Math.round(availableOutgoingBitrate / 1000) : null,
          outboundVideo: outSplit.best,
          inboundVideo: inSplit.best,
          outboundCamera: outSplit.camera,
          outboundScreen: outSplit.screen,
          inboundCamera: inSplit.camera,
          inboundScreen: inSplit.screen,
          inboundAudio,
          outboundAudio,
          e2eeActive: stNow.isE2ee,
          e2eeEpoch: e2eeKeyIndex,
          updatedAt: now,
        };

        // Route 2 s WebRTC stats updates exclusively to `mediaStatsStore` so
        // unrelated UI trees subscribed to `mediaStore` do not re-render every 2 s.
        updateMediaStats(verifiedRttMs, webrtcStats);

        // 1. Sender-isolated Camera adaptation for simulcast profiles (720p+)
        const camPub = r.localParticipant?.getTrackPublication(Track.Source.Camera);
        const camSender = (camPub?.track as { sender?: RTCRtpSender } | undefined)?.sender;
        const needCamSenderPoll =
          WEBCAM_PROFILES[stNow.cameraQuality].simulcast &&
          stNow.isCameraOn &&
          Boolean(camPub?.track && !camPub.isMuted && camSender) &&
          (statsOpen || activeCameraMode !== 'svc');
        if (needCamSenderPoll && camSender) {
          const camStats = await camSender.getStats().catch(() => pubStats);
          const sample = extractSenderStatsSample(camStats, verifiedRttMs, availableOutgoingBitrate);
          const step = stepUplinkTier(stNow.activeCameraTier, camCounters, sample, now, 'high', { kind: 'camera' });
          camCounters = step.counters;
          if (step.changed && (await applyCameraTierToActiveSender(r, step.nextTier))) {
            update(s => ({ ...s, activeCameraTier: step.nextTier }));
          }
        }

        // 2. Native companion screen-share health sync (detect closed target window/game)
        if (nativeShareActive && !nativeShareUpdating && !nativeShareStatusPollInFlight) {
          if (secondaryLayerRequesters.prune(now)) {
            syncSecondaryLayerTarget();
          }
          nativeShareStatusPollInFlight = true;
          void nativeMediaApi
            .getShareStatus()
            .then((ns) => {
              if (!nativeShareActive || nativeShareUpdating) return;
              if (ns && !ns.active) {
                clearNativeShareLocalState(true);
                void nativeMediaApi.stopShare().catch(() => {});
              } else if (ns && ns.active) {
                // Always route live counters to `mediaStatsStore`; only wake root
                // `mediaStore` subscribers when structural fields actually change (K1).
                updateNativeShareStats(ns);
                if (haveNativeShareStructuralFieldsChanged(get({ subscribe }).nativeShareStatus, ns)) {
                  update((s) => ({ ...s, nativeShareStatus: ns }));
                }
              }
            })
            .catch(() => {})
            .finally(() => {
              nativeShareStatusPollInFlight = false;
            });
        }

        // 3. Sender-isolated WebRTC ScreenShare + Audio adaptation (`adaptive !== false`)
        const screenPub = r.localParticipant?.getTrackPublication(Track.Source.ScreenShare);
        const screenSender = (screenPub?.track as { sender?: RTCRtpSender } | undefined)?.sender;
        if (stNow.isScreenSharing && screenPub?.track && !screenPub.isMuted && screenSender) {
          if (!softwareEncoderWarned && isSoftwareCpuBottleneck(outSplit.best)) {
            softwareEncoderWarned = true;
            toastStore.warning(
              `Yazılımsal kodlayıcı (${outSplit.best?.encoderImplementation ?? 'CPU'}) yüksek CPU nedeniyle yayını kısıtlıyor.`,
            );
          }
          const screenPreset = loadScreenShareQuality();
          if (screenPreset.adaptive !== false) {
            const screenStats = await screenSender.getStats().catch(() => pubStats);
            const sample = extractSenderStatsSample(screenStats, verifiedRttMs, availableOutgoingBitrate);
            const step = stepUplinkTier(stNow.activeScreenShareTier, screenCounters, sample, now, 'high', {
              kind: 'screen',
            });
            screenCounters = step.counters;
            if (step.changed && (await applyScreenShareTierToActiveSender(r, step.nextTier, screenPreset))) {
              update(s => ({ ...s, activeScreenShareTier: step.nextTier }));
            }
          }
        }
      } catch {
        // Probe is best-effort
      } finally {
        latencyProbeInFlight = false;
      }
    }, 2000);
  }

  function stopLatencyProbe() {
    latencyProbeInFlight = false;
    resetAdaptiveCounters();
    rttSmoother = createRttSmoother();
    diagBitrateCounters.clear();
    if (latencyTimer) {
      clearInterval(latencyTimer);
      latencyTimer = null;
    }
  }

  function terminateE2eeWorker(worker: Worker | null | undefined) {
    if (!worker) return;
    try {
      worker.terminate();
    } catch { /* already terminated */ }
  }

  /** Stop every local capture track a disposed room may still hold. */
  function stopLocalTracksOf(targetRoom: Room) {
    const lp = targetRoom.localParticipant;
    if (!lp) return;
    for (const publication of lp.trackPublications.values()) {
      const track = publication.track as { mediaStreamTrack?: MediaStreamTrack } | undefined;
      try {
        track?.mediaStreamTrack?.stop();
      } catch { /* best effort */ }
    }
  }

  /**
   * Tear down a room that either lost the connect race or is being left:
   * terminate its E2EE worker, stop its captures and disconnect it.
   */
  function stopPreviewStream() {
    if (previewStream) {
      previewStream.getTracks().forEach((t) => {
        try { t.stop(); } catch { /* best effort */ }
      });
      previewStream = null;
    }
  }

  function teardownCameraHotplug() {
    clearCameraStallTimer();
    if (cameraMuteTimer) {
      clearTimeout(cameraMuteTimer);
      cameraMuteTimer = null;
    }
    if (cameraHealthyCooldownTimer) {
      clearTimeout(cameraHealthyCooldownTimer);
      cameraHealthyCooldownTimer = null;
    }
    if (activeCameraEndedCleanup) {
      activeCameraEndedCleanup();
      activeCameraEndedCleanup = null;
    }
  }

  function teardownHotplugListeners() {
    if (activeMicEndedCleanup) {
      activeMicEndedCleanup();
      activeMicEndedCleanup = null;
    }
    teardownCameraHotplug();
    if (deviceChangeCleanup) {
      deviceChangeCleanup();
      deviceChangeCleanup = null;
    }
  }

  function normalizeDeviceId(deviceId: string | null | undefined): string | null {
    const trimmed = typeof deviceId === 'string' ? deviceId.trim() : '';
    return trimmed && trimmed !== 'default' ? trimmed : null;
  }

  function setRoomVideoCaptureDevice(targetRoom: Room | null, deviceId: string | null): void {
    if (!targetRoom) return;
    const opts = (targetRoom as unknown as { options?: { videoCaptureDefaults?: VideoCaptureOptions } }).options;
    if (!opts?.videoCaptureDefaults) return;
    const normalizedId = normalizeDeviceId(deviceId);
    if (normalizedId) {
      opts.videoCaptureDefaults.deviceId = { exact: normalizedId };
    } else {
      delete opts.videoCaptureDefaults.deviceId;
    }
  }

  async function dropCameraPublication(targetRoom: Room | null): Promise<void> {
    // Always detach the `ended` listener BEFORE stopping our own track so
    // intentional stops/switches never trigger automatic recovery.
    teardownCameraHotplug();
    const lp = targetRoom?.localParticipant;
    if (!lp) return;
    const pub = typeof lp.getTrackPublication === 'function'
      ? lp.getTrackPublication(Track.Source.Camera)
      : undefined;
    if (pub?.track) {
      try { pub.track.stop(); } catch { /* best effort */ }
      try { pub.track.mediaStreamTrack?.stop(); } catch { /* best effort */ }
      if (typeof lp.unpublishTrack === 'function') {
        await lp.unpublishTrack(pub.track).catch(() => {});
      }
    }
  }

  function wireActiveCameraHotplug(targetRoom: Room): void {
    teardownCameraHotplug();
    const lp = targetRoom.localParticipant;
    const pub = typeof lp?.getTrackPublication === 'function'
      ? lp.getTrackPublication(Track.Source.Camera)
      : undefined;
    const rawTrack = pub?.videoTrack?.mediaStreamTrack ?? pub?.track?.mediaStreamTrack;
    if (!rawTrack || typeof rawTrack.addEventListener !== 'function') return;

    const triggerRecovery = (reason: 'ended' | 'muted' | 'resume') => {
      if (room !== targetRoom || !cameraWantedByUser || cameraHotplugRecoveryInFlight) return;
      if (cameraEndedRetryUsed) {
        cameraWantedByUser = false;
        void dropCameraPublication(targetRoom).finally(() => {
          if (room === targetRoom) syncLocalState();
        });
        toastStore.warning('Kamera bağlantısı koptu.');
        return;
      }
      cameraHotplugRecoveryInFlight = true;
      cameraEndedRetryUsed = true;
      console.warn(`[camera] active camera track ${reason} — attempting single recovery`);
      void (async () => {
        try {
          await new Promise((resolve) => setTimeout(resolve, 300));
          if (room !== targetRoom || !cameraWantedByUser) return;
          await dropCameraPublication(targetRoom);
          if (room !== targetRoom || !cameraWantedByUser) return;
          const recoveryGen = ++cameraGen;
          await enableCamera(undefined, { gen: recoveryGen, fromRecovery: true });
          if (room === targetRoom) syncLocalState();
        } catch (err) {
          console.warn('[camera] single recovery failed:', err);
          cameraWantedByUser = false;
          await dropCameraPublication(targetRoom).catch(() => {});
          if (room === targetRoom) syncLocalState();
          toastStore.warning('Kamera bağlantısı koptu.');
        } finally {
          cameraHotplugRecoveryInFlight = false;
        }
      })();
    };

    const onEnded = () => triggerRecovery('ended');
    const clearMuteTimer = () => {
      if (cameraMuteTimer) {
        clearTimeout(cameraMuteTimer);
        cameraMuteTimer = null;
      }
    };
    const onMute = () => {
      if (room !== targetRoom || !cameraWantedByUser) return;
      clearMuteTimer();
      cameraMuteTimer = setTimeout(() => {
        cameraMuteTimer = null;
        if (typeof document !== 'undefined' && document.hidden) return;
        if (room === targetRoom && cameraWantedByUser && rawTrack.muted) {
          triggerRecovery('muted');
        }
      }, CAMERA_MUTE_RECOVERY_MS);
    };
    const onUnmute = () => {
      clearMuteTimer();
    };
    const onResumeCheck = () => {
      if (typeof document !== 'undefined' && document.hidden) return;
      if (room !== targetRoom || !cameraWantedByUser || cameraHotplugRecoveryInFlight) return;
      if (rawTrack.readyState === 'ended') {
        triggerRecovery('resume');
      } else if (rawTrack.muted) {
        onMute();
      }
    };

    rawTrack.addEventListener('ended', onEnded);
    rawTrack.addEventListener('mute', onMute);
    rawTrack.addEventListener('unmute', onUnmute);
    if (typeof document !== 'undefined') {
      document.addEventListener('visibilitychange', onResumeCheck);
    }
    if (typeof window !== 'undefined') {
      window.addEventListener('online', onResumeCheck);
    }

    // Reset recovery budgets after 30 s of uninterrupted live unmuted video (Y5).
    cameraHealthyCooldownTimer = setTimeout(() => {
      cameraHealthyCooldownTimer = null;
      if (room === targetRoom && cameraWantedByUser && rawTrack.readyState === 'live' && !rawTrack.muted) {
        cameraEndedRetryUsed = false;
        cameraStallFallbackStep = 0;
      }
    }, CAMERA_HEALTHY_COOLDOWN_MS);

    activeCameraEndedCleanup = () => {
      clearMuteTimer();
      rawTrack.removeEventListener('ended', onEnded);
      rawTrack.removeEventListener('mute', onMute);
      rawTrack.removeEventListener('unmute', onUnmute);
      if (typeof document !== 'undefined') {
        document.removeEventListener('visibilitychange', onResumeCheck);
      }
      if (typeof window !== 'undefined') {
        window.removeEventListener('online', onResumeCheck);
      }
    };
  }

  function setRoomAudioCaptureDevice(targetRoom: Room | null, deviceId: string | null): void {
    if (!targetRoom) return;
    const opts = (targetRoom as unknown as { options?: { audioCaptureDefaults?: AudioCaptureOptions } }).options;
    if (opts?.audioCaptureDefaults) {
      opts.audioCaptureDefaults.deviceId = deviceId ? { exact: deviceId } : { ideal: 'default' };
    }
  }

  async function dropMicrophonePublication(targetRoom: Room | null): Promise<void> {
    const lp = targetRoom?.localParticipant;
    if (!lp) return;
    const pub = typeof lp.getTrackPublication === 'function'
      ? lp.getTrackPublication(Track.Source.Microphone)
      : undefined;
    if (pub?.audioTrack) {
      const localAudio = pub.audioTrack as LocalAudioTrack;
      if (typeof localAudio.getProcessor === 'function' && localAudio.getProcessor()) {
        await localAudio.stopProcessor().catch(() => {});
      }
    }
    destroyActiveNsProcessor();
    if (pub?.track && typeof lp.unpublishTrack === 'function') {
      const msTrack = pub.track.mediaStreamTrack;
      await lp.unpublishTrack(pub.track).catch(() => {});
      if (msTrack && msTrack.readyState === 'live') {
        try { msTrack.stop(); } catch { /* best effort */ }
      }
    }
  }

  function isMicrophoneTrackLive(targetRoom: Room): boolean {
    const lp = targetRoom.localParticipant;
    if (!lp) return false;
    if (typeof lp.getTrackPublication === 'function') {
      const pub = lp.getTrackPublication(Track.Source.Microphone);
      if (!pub?.track || pub.isMuted) return false;
      const msTrack = pub.track.mediaStreamTrack;
      return !msTrack || msTrack.readyState === 'live';
    }
    return Boolean(lp.isMicrophoneEnabled);
  }

  function requestedExactDeviceId(opts?: AudioCaptureOptions): string | null {
    const dev = opts?.deviceId;
    if (!dev) return null;
    if (typeof dev === 'string') return normalizeDeviceId(dev);
    if (typeof dev === 'object' && 'exact' in dev && typeof dev.exact === 'string') {
      return normalizeDeviceId(dev.exact);
    }
    return null;
  }

  async function disposeRoomSession(targetRoom: Room | null, worker: Worker | null = null): Promise<void> {
    teardownHotplugListeners();
    terminateE2eeWorker(worker);
    if (!targetRoom) return;
    try {
      stopLocalTracksOf(targetRoom);
    } catch { /* best effort */ }
    try {
      await targetRoom.disconnect();
    } catch { /* already disconnected */ }
    try {
      targetRoom.removeAllListeners();
    } catch { /* best effort */ }
  }

  function isMissingDeviceError(err: unknown): boolean {
    const name = (err as { name?: string } | null)?.name;
    return name === 'NotFoundError' || name === 'OverconstrainedError' || name === 'DevicesNotFoundError';
  }

  /**
   * Enable the microphone cleanly without stale `{ exact }` re-injection from
   * LiveKit `mergeDefaultOptions`: unpublishes dead/muted tracks first, resets
   * `room.options.audioCaptureDefaults.deviceId` on failure, and tries `{ ideal: 'default' }`.
   */
  async function enableMicrophoneWithFallback(
    targetRoom: Room,
    preferred?: AudioCaptureOptions,
  ): Promise<{ ok: boolean; error: unknown | null; fellBackToDefault: boolean }> {
    const lp = targetRoom.localParticipant;
    if (!lp) {
      return { ok: false, error: new Error('Yerel katılımcı hazır değil.'), fellBackToDefault: false };
    }

    const rawBase = preferred ?? audioOpts;
    const explicitId = requestedExactDeviceId(rawBase);
    const base: AudioCaptureOptions = {
      ...rawBase,
      deviceId: explicitId ? { exact: explicitId } : { ideal: 'default' },
    };

    const existingPub = typeof lp.getTrackPublication === 'function'
      ? lp.getTrackPublication(Track.Source.Microphone)
      : undefined;
    if (existingPub) {
      await dropMicrophonePublication(targetRoom);
    }
    setRoomAudioCaptureDevice(targetRoom, explicitId);

    const tryAttempt = async (opts: AudioCaptureOptions): Promise<void> => {
      await lp.setMicrophoneEnabled(true, opts);
      if (!isMicrophoneTrackLive(targetRoom)) {
        throw new Error('Mikrofon yayını oluştu ama canlı ses akışı yok.');
      }
    };

    let lastErr: unknown = null;
    try {
      await tryAttempt(base);
      return { ok: true, error: null, fellBackToDefault: false };
    } catch (err) {
      lastErr = err;
      if (isMissingDeviceError(err)) {
        console.warn('[media] saved microphone is gone, falling back to the default device:', err);
      } else {
        console.warn('[media] microphone enable failed, retrying with fallbacks:', err);
      }
      await dropMicrophonePublication(targetRoom);
    }

    // Clear stale exact constraint on the Room so mergeDefaultOptions cannot inject it back.
    setRoomAudioCaptureDevice(targetRoom, null);

    const attempts: AudioCaptureOptions[] = [];
    if (explicitId) {
      attempts.push({ ...base, deviceId: { ideal: 'default' } });
    }
    attempts.push({ ...FALLBACK_WEBRTC_AUDIO_OPTS, deviceId: { ideal: 'default' } });

    for (const attempt of attempts) {
      try {
        await tryAttempt(attempt);
        return { ok: true, error: null, fellBackToDefault: true };
      } catch (retryErr) {
        lastErr = retryErr;
        console.warn('[media] microphone retry failed:', retryErr);
        await dropMicrophonePublication(targetRoom);
      }
    }
    return { ok: false, error: lastErr, fellBackToDefault: false };
  }

  function wireActiveMicHotplug(targetRoom: Room): void {
    if (activeMicEndedCleanup) {
      activeMicEndedCleanup();
      activeMicEndedCleanup = null;
    }
    const lp = targetRoom.localParticipant;
    const pub = typeof lp?.getTrackPublication === 'function'
      ? lp.getTrackPublication(Track.Source.Microphone)
      : undefined;
    const rawTrack = pub?.audioTrack?.mediaStreamTrack ?? pub?.track?.mediaStreamTrack;
    if (rawTrack && typeof rawTrack.addEventListener === 'function') {
      const onEnded = () => {
        if (room !== targetRoom || hotplugRecovering) return;
        const st = get({ subscribe });
        if (mutedByUser || st.isDeafened || st.isServerMuted || st.isServerDeafened) return;
        hotplugRecovering = true;
        console.warn('[media] active microphone track ended — falling back to default device');
        void switchActiveDeviceInternal('audioinput', null)
          .then((ok) => {
            if (!ok) {
              toastStore.warning('Seçili mikrofon bağlantısı koptu.');
            }
          })
          .catch(() => {})
          .finally(() => {
            hotplugRecovering = false;
          });
      };
      rawTrack.addEventListener('ended', onEnded);
      activeMicEndedCleanup = () => {
        rawTrack.removeEventListener('ended', onEnded);
      };
    }

    if (!deviceChangeCleanup && typeof navigator !== 'undefined' && navigator.mediaDevices?.addEventListener) {
      let debounceTimer: ReturnType<typeof setTimeout> | null = null;
      const onDeviceChange = () => {
        if (debounceTimer) clearTimeout(debounceTimer);
        debounceTimer = setTimeout(() => {
          debounceTimer = null;
          if (room !== targetRoom || hotplugRecovering) return;
          void navigator.mediaDevices
            .enumerateDevices()
            .then(async (list) => {
              if (room !== targetRoom) return;
              const inputs = list.filter((d) => d.kind === 'audioinput');
              const savedId = normalizeDeviceId(currentMicSettings.inputDeviceId);
              const cur = get({ subscribe });
              const micPub = typeof targetRoom.localParticipant?.getTrackPublication === 'function'
                ? targetRoom.localParticipant.getTrackPublication(Track.Source.Microphone)
                : undefined;
              const trackDead = micPub?.track?.mediaStreamTrack?.readyState === 'ended';

              if (savedId && !inputs.some((d) => d.deviceId === savedId)) {
                try {
                  const s = await settingsApi.get();
                  await settingsApi.update({ ...s, inputDeviceId: null });
                  if (typeof window !== 'undefined') {
                    window.dispatchEvent(new CustomEvent('veilanon:settings-updated'));
                  }
                } catch { /* best effort */ }
                if (!mutedByUser && !cur.isDeafened && inputs.length > 0) {
                  await switchActiveDeviceInternal('audioinput', null);
                } else {
                  setRoomAudioCaptureDevice(targetRoom, null);
                }
                return;
              }

              if ((cur.micUnavailable || trackDead) && inputs.length > 0 && !mutedByUser && !cur.isDeafened) {
                const nextId = savedId && inputs.some((d) => d.deviceId === savedId) ? savedId : null;
                await switchActiveDeviceInternal('audioinput', nextId);
              }

              // Camera hotplug: only react to videoinput changes (never touch camera for unrelated audio events).
              const videoInputs = list.filter((d) => d.kind === 'videoinput');
              let savedVideoId: string | null = null;
              try {
                savedVideoId = normalizeDeviceId((await settingsApi.get()).videoDeviceId ?? null);
              } catch { /* ignore */ }
              if (room !== targetRoom) return;
              if (savedVideoId && !videoInputs.some((d) => d.deviceId === savedVideoId)) {
                try {
                  const s = await settingsApi.get();
                  await settingsApi.update({ ...s, videoDeviceId: null });
                  if (typeof window !== 'undefined') {
                    window.dispatchEvent(new CustomEvent('veilanon:settings-updated'));
                  }
                } catch { /* best effort */ }
                setRoomVideoCaptureDevice(targetRoom, null);
                if (
                  cameraWantedByUser &&
                  !cameraHotplugRecoveryInFlight &&
                  !cameraEndedRetryUsed &&
                  videoInputs.length > 0
                ) {
                  cameraHotplugRecoveryInFlight = true;
                  cameraEndedRetryUsed = true;
                  try {
                    await dropCameraPublication(targetRoom);
                    const recoveryGen = ++cameraGen;
                    await enableCamera(null, { gen: recoveryGen, fromRecovery: true });
                    if (room === targetRoom) syncLocalState();
                  } catch {
                    cameraWantedByUser = false;
                    await dropCameraPublication(targetRoom).catch(() => {});
                    if (room === targetRoom) syncLocalState();
                    toastStore.warning('Seçili kamera bağlantısı koptu.');
                  } finally {
                    cameraHotplugRecoveryInFlight = false;
                  }
                }
              }
            })
            .catch(() => {});
        }, 350);
      };
      navigator.mediaDevices.addEventListener('devicechange', onDeviceChange);
      deviceChangeCleanup = () => {
        if (debounceTimer) {
          clearTimeout(debounceTimer);
          debounceTimer = null;
        }
        navigator.mediaDevices.removeEventListener('devicechange', onDeviceChange);
      };
    }
  }

  async function switchActiveDeviceInternal(
    kind: 'audioinput' | 'audiooutput' | 'videoinput',
    deviceId: string | null,
  ): Promise<boolean> {
    if (!room) return false;
    const normalizedId = normalizeDeviceId(deviceId);
    // Selecting a camera while it is off must only persist the choice & clear any
    // stale muted camera publication — never silently turn the camera light on.
    if (kind === 'videoinput' && !get({ subscribe }).isCameraOn) {
      setRoomVideoCaptureDevice(room, normalizedId);
      const stalePub = typeof room.localParticipant?.getTrackPublication === 'function'
        ? room.localParticipant.getTrackPublication(Track.Source.Camera)
        : undefined;
      if (stalePub) {
        await dropCameraPublication(room);
      }
      return true;
    }
    const applyOutputSink = async () => {
      if (kind !== 'audiooutput') return;
      const sinkId = normalizedId ?? 'default';
      if (remoteAudioCtx && typeof (remoteAudioCtx as any).setSinkId === 'function') {
        try {
          await (remoteAudioCtx as any).setSinkId(sinkId);
        } catch { /* AudioContext may not support setSinkId */ }
      }
      if (typeof document === 'undefined') return;
      const elements = document.querySelectorAll<HTMLAudioElement>('audio');
      for (const el of Array.from(elements)) {
        try {
          if (typeof (el as any).setSinkId === 'function') {
            await (el as any).setSinkId(sinkId);
          }
        } catch { /* element may not support sink selection */ }
      }
    };

    if (kind === 'audioinput') {
      const targetRoom = room;
      setRoomAudioCaptureDevice(targetRoom, normalizedId);
      audioOpts = {
        ...(await loadAudioOpts()),
        deviceId: normalizedId ? { exact: normalizedId } : { ideal: 'default' },
      };
      if (room !== targetRoom) return false;

      const cur = get({ subscribe });
      let pttActive = false;
      try {
        pttActive = !!((await settingsApi.get()) as { pushToTalk?: boolean }).pushToTalk;
      } catch { /* default off */ }
      if (room !== targetRoom) return false;

      // User intentionally muted, deafened, or in PTT mode: persist & update defaults without opening mic.
      if (mutedByUser || cur.isDeafened || cur.isServerMuted || cur.isServerDeafened || !cur.canSpeak || pttActive) {
        await dropMicrophonePublication(targetRoom);
        syncLocalState();
        return true;
      }

      const lp = targetRoom.localParticipant;
      const micPub = typeof lp?.getTrackPublication === 'function'
        ? lp.getTrackPublication(Track.Source.Microphone)
        : undefined;
      const hasLiveTrack = isMicrophoneTrackLive(targetRoom);

      // No live track yet or previous hardware failure -> rebuild cleanly with new device.
      if (!hasLiveTrack || cur.micUnavailable || !micPub?.audioTrack) {
        await dropMicrophonePublication(targetRoom);
        const res = await enableMicrophoneWithFallback(targetRoom, audioOpts);
        if (room !== targetRoom) return false;
        if (res.ok) {
          update((s) => ({ ...s, micUnavailable: false, micError: null }));
          await syncMicrophoneNoiseProcessor(targetRoom, currentMicSettings, { forceRebind: true });
          wireActiveMicHotplug(targetRoom);
          startLocalVad();
          syncLocalState();
          return true;
        }
        const errMsg = microphoneErrorText(res.error);
        update((s) => ({ ...s, micUnavailable: true, micError: errMsg }));
        syncLocalState();
        toastStore.error(errMsg);
        return false;
      }

      // Live track exists: detach old AI processor first so it never remains pinned to the old hardware stream.
      const existingTrack = micPub.audioTrack as LocalAudioTrack;
      if (typeof existingTrack.getProcessor === 'function' && existingTrack.getProcessor()) {
        await existingTrack.stopProcessor().catch(() => {});
      }
      destroyActiveNsProcessor();

      try {
        await targetRoom.switchActiveDevice('audioinput', normalizedId ?? 'default');
        if (!isMicrophoneTrackLive(targetRoom)) {
          throw new Error('switched microphone track is not live');
        }
        if (room !== targetRoom) return false;
        update((s) => ({ ...s, micUnavailable: false, micError: null }));
        await syncMicrophoneNoiseProcessor(targetRoom, currentMicSettings, { forceRebind: true });
        wireActiveMicHotplug(targetRoom);
        startLocalVad();
        syncLocalState();
        return true;
      } catch (err) {
        console.warn('LiveKit switchActiveDevice failed (audioinput):', err);
        await dropMicrophonePublication(targetRoom);
        const res = await enableMicrophoneWithFallback(targetRoom, audioOpts);
        if (room !== targetRoom) return false;
        if (res.ok) {
          update((s) => ({ ...s, micUnavailable: false, micError: null }));
          await syncMicrophoneNoiseProcessor(targetRoom, currentMicSettings, { forceRebind: true });
          wireActiveMicHotplug(targetRoom);
          startLocalVad();
          syncLocalState();
          return true;
        }
        const errMsg = microphoneErrorText(res.error);
        update((s) => ({ ...s, micUnavailable: true, micError: errMsg }));
        syncLocalState();
        toastStore.error(errMsg);
        return false;
      }
    }

    if (kind === 'videoinput') {
      const targetRoom = room;
      const myCamGen = ++cameraGen;
      setRoomVideoCaptureDevice(targetRoom, normalizedId);
      update((s) => ({ ...s, isCameraBusy: true }));
      try {
        // Windows Chromium has no virtual `'default'` videoinput deviceId; passing
        // `{ exact: 'default' }` always fails with OverconstrainedError.
        if (normalizedId === null) {
          await dropCameraPublication(targetRoom);
          await new Promise((resolve) => setTimeout(resolve, 150));
          if (room !== targetRoom || cameraGen !== myCamGen) return false;
          cameraWantedByUser = true;
          await enableCamera(null, { gen: myCamGen });
          return true;
        }
        try {
          await targetRoom.switchActiveDevice('videoinput', normalizedId);
          const pub = typeof targetRoom.localParticipant?.getTrackPublication === 'function'
            ? targetRoom.localParticipant.getTrackPublication(Track.Source.Camera)
            : undefined;
          const msTrack = pub?.track?.mediaStreamTrack;
          if (!pub?.track || (msTrack && msTrack.readyState !== 'live')) {
            throw new Error('switched camera track is not live');
          }
          wireActiveCameraHotplug(targetRoom);
          cameraEndedRetryUsed = false;
          cameraStallFallbackStep = 0;
          return true;
        } catch (err) {
          console.warn('LiveKit switchActiveDevice failed (videoinput):', err);
          await dropCameraPublication(targetRoom);
          await new Promise((resolve) => setTimeout(resolve, 150));
          if (room !== targetRoom || cameraGen !== myCamGen) return false;
          cameraWantedByUser = true;
          await enableCamera(normalizedId, { gen: myCamGen });
          return true;
        }
      } catch (cameraErr) {
        cameraWantedByUser = false;
        await dropCameraPublication(targetRoom).catch(() => {});
        console.warn('[camera] device switch failed:', cameraErr);
        toastStore.error(`Kamera değiştirilemedi: ${cameraErrorText(cameraErr)}`);
        return false;
      } finally {
        update((s) => ({ ...s, isCameraBusy: false }));
        if (room === targetRoom) syncLocalState();
      }
    }

    try {
      await room.switchActiveDevice(kind, normalizedId ?? 'default');
      await applyOutputSink();
      return true;
    } catch (err) {
      console.warn(`LiveKit switchActiveDevice failed (${kind}):`, err);
      await applyOutputSink();
      return true;
    }
  }

  /**
   * Enable media E2EE on an already-connected room and expose the *real* local
   * encryption state (a configured key provider alone encrypts nothing). Never
   * throws: a failed enablement must not block the call.
   */
  async function ensureRoomE2ee(targetRoom: Room): Promise<boolean> {
    try {
      if (!targetRoom.localParticipant?.isE2EEEnabled) {
        await targetRoom.setE2EEEnabled(true);
      }
      const localId = targetRoom.localParticipant?.identity;
      const mgr = (targetRoom as any).e2eeManager;
      if (localId && typeof mgr?.setParticipantCryptorEnabled === 'function') {
        mgr.setParticipantCryptorEnabled(true, localId);
      }
    } catch (err) {
      console.warn('[media] could not enable MLS media E2EE:', err);
    }
    const active = Boolean(targetRoom.localParticipant?.isE2EEEnabled);
    if (room === targetRoom) {
      update((s) => ({
        ...s,
        isE2ee: active,
        e2eeScope: active
          ? e2eeScopeLabel || s.e2eeScope
          : 'MLS E2EE etkinleştirilemedi — medya şifrelemesi kapalı',
      }));
    }
    return active;
  }

  function resetState(options: { preserveLocalState?: boolean; preserveDirectCall?: boolean } = {}) {
    const previous = get({ subscribe });
    const preserveLocalState = options.preserveLocalState === true;
    const preserveDirectCall = options.preserveDirectCall === true;
    activeKeyProvider = null;
    e2eeKeyIndex = 0;
    e2eeKeyFingerprint = null;
    e2eeRefreshSeq++;
    e2eeScopeLabel = '';
    cameraGen++;
    cameraWantedByUser = false;
    cameraEndedRetryUsed = false;
    cameraStallFallbackStep = 0;
    cameraHotplugRecoveryInFlight = false;
    screenShareGen++;
    stopPreviewStream();
    nativeShareActive = false;
    nativeShareStarting = false;
    pendingKeyframeOnStart = false;
    nativeShareUpdating = false;
    pendingScreenQuality = null;
    nativeShareStatusPollInFlight = false;
    secondaryLayerRequesters.clear();
    lastSecondaryTargetKey = 'off';
    suppressedScreenOwners.clear();
    screenShareStopRevCounter = 0;
    updateNativeShareStats(null);
    terminateE2eeWorker(activeE2eeWorker);
    activeE2eeWorker = null;
    if (!preserveDirectCall) {
      callPeerId = null;
      activeCallId = null;
      clearDirectCallTimers();
    }
    stopRingSfx();
    teardownHotplugListeners();
    stopLatencyProbe();
    stopLocalVad(true);
    stopSpeakingWatchdog();
    speakingSeenAt.clear();
    remoteDeafenedByUserId.clear();
    destroyActiveNsProcessor();
    if (fallbackTrackAudioCtx) {
      const deadCtx = fallbackTrackAudioCtx;
      fallbackTrackAudioCtx = null;
      if (deadCtx.state !== 'closed') {
        void deadCtx.close().catch(() => {});
      }
    }
    clearAllRemoteAudioGraphs();
    if (!preserveLocalState) mutedByUser = false;

    if (typeof document !== 'undefined') {
      document.querySelectorAll<HTMLAudioElement>('audio[id^="lk-audio-"]').forEach((el) => {
        try {
          el.pause();
          el.srcObject = null;
        } catch { /* best effort */ }
        el.remove();
      });
    }
    if (room?.localParticipant) {
      for (const pub of room.localParticipant.videoTrackPublications.values()) {
        if (pub.videoTrack?.mediaStreamTrack) {
          try { pub.videoTrack.mediaStreamTrack.stop(); } catch { /* best effort */ }
        }
      }
      for (const pub of room.localParticipant.audioTrackPublications.values()) {
        if (pub.audioTrack?.mediaStreamTrack) {
          try { pub.audioTrack.mediaStreamTrack.stop(); } catch { /* best effort */ }
        }
      }
    }
    resetMediaLiveState();
    set({
      isInCall: false,
      channelId: null,
      roomName: null,
      callMode: preserveDirectCall ? previous.callMode : 'idle',
      directCallPhase: preserveDirectCall ? previous.directCallPhase : 'idle',
      directCallPeerId: preserveDirectCall ? (previous.directCallPeerId ?? callPeerId) : null,
      connectionState: 'disconnected',
      isMuted: preserveLocalState ? previous.isMuted : false,
      isDeafened: preserveLocalState ? previous.isDeafened : false,
      isServerMuted: false,
      isServerDeafened: false,
      canSpeak: preserveLocalState ? previous.canSpeak : true,
      isSpeaking: false,
      micUnavailable: false,
      micError: null,
      isCameraOn: false,
      isCameraBusy: false,
      cameraQuality: previous.cameraQuality,
      activeCameraTier: initialTierForPreset(previous.cameraQuality),
      isScreenSharing: false,
      activeScreenShareTier: 'high',
      selectedNativeSource: null,
      nativeShareStatus: null,
      screenShareStopRev: 0,
      connectionQuality: 'unknown',
      viewerDataSaver: previous.viewerDataSaver,
      viewerVideoQuality: previous.viewerVideoQuality,
      isE2ee: false,
      e2eeScope: '',
      latencyMs: null,
      webrtcStats: null,
      activeNoiseSuppression: resolveNoiseSuppressionMode(currentMicSettings),
      participants: [],
    });
  }

  async function sendRoomDataInternal(payload: unknown): Promise<boolean> {
    const r = room;
    const local = r?.localParticipant;
    if (!r || !local || typeof local.publishData !== 'function') return false;
    try {
      const bytes = new TextEncoder().encode(JSON.stringify(payload));
      await local.publishData(bytes, { reliable: true });
      return true;
    } catch (err) {
      console.warn('[media] data-channel publish failed:', err);
      return false;
    }
  }

  async function stopNativeShareBounded(timeoutMs = 6000): Promise<void> {
    const attemptOnce = async (limitMs: number): Promise<'ok' | 'error' | 'timeout'> => {
      let timer: ReturnType<typeof setTimeout> | null = null;
      try {
        return await Promise.race([
          nativeMediaApi.stopShare().then(
            () => 'ok' as const,
            (err) => {
              console.warn('[media] nativeMediaApi.stopShare() failed:', err);
              return 'error' as const;
            },
          ),
          new Promise<'timeout'>((resolve) => {
            timer = setTimeout(() => {
              console.warn(`[media] nativeMediaApi.stopShare() timed out after ${limitMs}ms`);
              resolve('timeout');
            }, limitMs);
          }),
        ]);
      } finally {
        if (timer) clearTimeout(timer);
      }
    };

    const first = await attemptOnce(timeoutMs);
    if (first !== 'ok') {
      console.warn(`[media] retrying nativeMediaApi.stopShare() after ${first}`);
      await attemptOnce(3000);
    }
  }

  function handleRemoteScreenStopped(targetRoom: Room, ownerId: string) {
    const suppressedTrackSids = new Set<string>();
    const matchingParticipants = Array.from(targetRoom.remoteParticipants.values()).filter(
      (p) =>
        p.identity === ownerId ||
        screenPublisherOwnerId(p.identity, p.metadata) === ownerId,
    );
    for (const p of matchingParticipants) {
      for (const pub of p.videoTrackPublications?.values?.() ?? []) {
        if (pub.source !== Track.Source.ScreenShare) continue;
        if (pub.trackSid) suppressedTrackSids.add(pub.trackSid);
        try {
          (pub as RemoteTrackPublication & { setSubscribed?: (v: boolean) => void }).setSubscribed?.(false);
        } catch { /* best effort */ }
        if (pub.track) {
          flushTrackDetachNow(pub.track);
          try {
            pub.track.detach().forEach((el) => {
              try { (el as HTMLMediaElement).pause?.(); } catch { /* ignore */ }
              try { (el as HTMLMediaElement).srcObject = null; } catch { /* ignore */ }
            });
          } catch { /* best effort */ }
        }
      }
      for (const pub of p.audioTrackPublications?.values?.() ?? []) {
        if (pub.source !== Track.Source.ScreenShareAudio) continue;
        try {
          (pub as RemoteTrackPublication & { setSubscribed?: (v: boolean) => void }).setSubscribed?.(false);
        } catch { /* best effort */ }
        const track = pub.track as RemoteTrack | undefined;
        if (track) {
          const trackKey = track.sid || track.mediaStreamTrack?.id || '';
          if (trackKey) disconnectRemoteAudioGraph(trackKey);
          try {
            track.detach().forEach((el) => {
              try { el.pause(); el.srcObject = null; } catch { /* ignore */ }
              el.remove();
            });
          } catch { /* best effort */ }
        }
      }
    }
    suppressedScreenOwners.set(ownerId, {
      stoppedAt: Date.now(),
      suppressedTrackSids,
    });
    bumpScreenShareStopRev();
    updateParticipants();
  }

  return {
    subscribe,

    getRoom() {
      return room;
    },

    isScreenPublicationSuppressed(
      ownerId: string | null | undefined,
      trackSid?: string | null,
    ): boolean {
      return isScreenPublicationSuppressedInternal(ownerId, trackSid);
    },

    /** Subscribe to JSON payloads from the LiveKit data channel. Returns an unsubscribe fn. */
    onRoomData(handler: RoomDataHandler): () => void {
      if (typeof handler !== 'function') return () => {};
      roomDataHandlers.add(handler);
      return () => {
        roomDataHandlers.delete(handler);
      };
    },

    /**
     * Publish a JSON payload on the LiveKit data channel (reliable).
     * Safe when not connected or when the data API is unavailable — returns false.
     */
    async sendRoomData(payload: unknown): Promise<boolean> {
      return await sendRoomDataInternal(payload);
    },

    async joinVoice(
      channelId: string,
      withCamera = false,
      withScreen = false,
      forceDirect = false,
      isSwitch = false,
      directCallOpts?: { peerId: string; initialPhase: DirectCallPhase; callId?: string | null },
    ): Promise<boolean> {
      const current = get({ subscribe });
      const resolvedCallMode: CallMode = directCallOpts || forceDirect ? 'direct_call' : 'voice_channel';
      const resolvedDirectPhase: DirectCallPhase =
        resolvedCallMode === 'direct_call' ? (directCallOpts?.initialPhase ?? 'connected') : 'idle';
      const resolvedPeerId: string | null =
        resolvedCallMode === 'direct_call' ? (directCallOpts?.peerId ?? callPeerId) : null;

      if (current.isInCall && current.channelId === channelId && room) {
        if (withCamera && !room.localParticipant.isCameraEnabled) {
          await enableCamera().catch((err) => {
            console.warn('[camera] enable failed:', err);
            toastStore.error(`Kamera açılamadı: ${cameraErrorText(err)}`);
          });
          syncLocalState();
        }
        return true;
      }

      if (!isSwitch && (room !== null || (current.isInCall && current.channelId && current.channelId !== channelId))) {
        return this.switchVoiceChannel(channelId, withCamera, forceDirect, directCallOpts);
      }

      if (isJoining) {
        if (current.channelId === channelId) return false;
      }
      isJoining = true;
      /** Generation of this connect; a newer join/switch/leave invalidates it. */
      const seq = ++joinSeq;
      void invoke('set_voice_session_active', { active: true }).catch(() => {});

      // Mute/deafen are user intent, not room state: joining or switching must
      // never silently unmute the microphone or clear an active deafen.
      const previousMuted = mutedByUser;
      const previousDeafened = current.isDeafened;

      let targetRoom: Room | null = null;
      let targetWorker: Worker | null = null;
      let keyProvider: MlsE2eeKeyProviderInstance | null = null;
      let joinedBackendVoice = false;
      /** True when the E2EE room/key could not even be created (unsupported browser). */
      let e2eeSetupFailed = false;
      latestVoiceIntent = 'join';

      /**
       * Post-await guard: once a newer generation starts, dispose the half-built
       * session (new room + E2EE worker + tracks) instead of leaving a ghost
       * room/audio behind. If the superseding action was `leaveVoice`, also send
       * a compensating `leave_voice_channel` so backend presence never stays stuck.
       */
      const abortIfStale = async (): Promise<boolean> => {
        if (seq === joinSeq) return false;
        const staleRoom = targetRoom;
        targetRoom = null;
        if (staleRoom && room === staleRoom) room = null;
        if (targetWorker && activeE2eeWorker === targetWorker) activeE2eeWorker = null;
        if (keyProvider && activeKeyProvider === keyProvider) activeKeyProvider = null;
        await disposeRoomSession(staleRoom, targetWorker);
        if (joinedBackendVoice && latestVoiceIntent === 'leave' && !room) {
          joinedBackendVoice = false;
          void nativeMediaApi.stopShare().catch(() => {});
          await invoke('leave_voice_channel').catch(() => {});
        }
        return true;
      };

      stopPreviewStream();
      if (room) {
        const oldRoom = room;
        const oldWorker = activeE2eeWorker;
        room = null;
        activeE2eeWorker = null;
        activeKeyProvider = null;
        resetState({ preserveLocalState: true, preserveDirectCall: Boolean(directCallOpts) });
        await disposeRoomSession(oldRoom, oldWorker);
        if (await abortIfStale()) return false;
      }

      if (resolvedCallMode === 'direct_call') {
        callPeerId = resolvedPeerId;
        if (directCallOpts && directCallOpts.callId !== undefined) {
          activeCallId = directCallOpts.callId;
        }
      } else {
        callPeerId = null;
        activeCallId = null;
      }

      update(s => ({
        ...s,
        isInCall: true,
        channelId,
        callMode: resolvedCallMode,
        directCallPhase: resolvedDirectPhase,
        directCallPeerId: resolvedPeerId,
        connectionState: 'connecting',
        latencyMs: null,
      }));

      try {
        // Determine whether this is a 1:1 DM or a server/group E2EE voice channel.
        const spacesSnapshot = get(spaceStore);
        const dmChannel = spacesSnapshot.dmChannels.find(d => d.id === channelId);
        const isDirectDm = resolvedCallMode === 'direct_call' || Boolean(dmChannel && dmChannel.channelType === 'dm');

        // Run edge token minting + OpenMLS sync/key derivation inside Rust concurrently
        // with local audio settings + noise-suppression warmup.
        const [tokenResp, initialAudioOpts] = await Promise.all([
          invoke<{
            token: string;
            url: string;
            roomName: string;
            isE2ee: boolean;
            e2eeScope: string;
            e2eeKey?: string | null;
            mlsEpoch?: number;
          }>('join_voice_channel', {
            input: {
              channelId,
              withCamera,
              withScreen,
              isDirectCall: resolvedCallMode === 'direct_call',
            }
          }),
          loadAudioOpts(),
        ]);
        joinedBackendVoice = true;
        if (await abortIfStale()) return false;
        audioOpts = initialAudioOpts;

        // Defense-in-depth: if backend returned no key, fetch directly from MLS / DM call-key derivation
        // and refuse silent fallback to unencrypted voice (fail-closed).
        let effectiveE2eeKey = tokenResp.e2eeKey ?? null;
        if (!effectiveE2eeKey) {
          effectiveE2eeKey = await mlsApi.callKey(channelId).catch(() => null);
          if (await abortIfStale()) return false;
        }
        if (!effectiveE2eeKey) {
          await invoke('leave_voice_channel').catch(() => {});
          throw new Error(
            'Şifreli ses anahtarı (E2EE) hazırlanamadı — şifresiz bağlantı güvenlik gereği reddedildi. Lütfen birkaç saniye sonra tekrar deneyin.'
          );
        }
        const effectiveE2eeScope = effectiveE2eeKey
          ? (tokenResp.e2eeScope && tokenResp.e2eeScope !== 'transport-encrypted'
              ? tokenResp.e2eeScope
              : 'MLS media E2EE (odadaki herkes için uçtan uca)')
          : tokenResp.e2eeScope;
        e2eeScopeLabel = effectiveE2eeKey ? effectiveE2eeScope : '';

        const savedScreen = loadScreenShareQuality();
        const roomOpts = {
          adaptiveStream: {
            pixelDensity: 'screen' as const,
            pauseVideoInBackground: false,
          },
          dynacast: true,
          disconnectOnPageLeave: false,
          stopLocalTrackOnUnpublish: true,
          rtcConfig: {
            iceCandidatePoolSize: 4,
            bundlePolicy: 'max-bundle' as RTCBundlePolicy,
            rtcpMuxPolicy: 'require' as RTCRtcpMuxPolicy,
          },
          publishDefaults: {
            dtx: true,
            red: true,
            ...buildWebcamPublishOptions(get({ subscribe }).cameraQuality, 'h264'),
            screenShareEncoding: {
              maxBitrate: screenShareMaxBitrate(savedScreen.resolution, savedScreen.fps),
              maxFramerate: savedScreen.fps,
            },
          },
          videoCaptureDefaults: buildWebcamCaptureOptions(get({ subscribe }).cameraQuality, null),
          audioCaptureDefaults: initialAudioOpts,
        };

        const initialKeyIndex =
          !isDirectDm && Number.isFinite(tokenResp.mlsEpoch)
            ? Math.max(0, Math.trunc(tokenResp.mlsEpoch!))
            : 0;

        const lk = await loadLiveKit();
        if (await abortIfStale()) return false;
        const { Room, RoomEvent, ParticipantEvent } = lk;

        activeKeyProvider = null;
        if (effectiveE2eeKey) {
          const MlsKeyProvider = getMlsE2eeKeyProviderCtor(lk);
          const { default: E2EEWorker } = await import('livekit-client/e2ee-worker?worker');
          if (await abortIfStale()) return false;
          const provider = new MlsKeyProvider();
          const worker = new E2EEWorker();
          keyProvider = provider;
          targetWorker = worker;
          try {
            const e2ee: E2EEOptions = {
              keyProvider: provider,
              worker,
            };
            targetRoom = new Room({ ...roomOpts, e2ee } as any);
            // Install the first call key at the current MLS epoch index (0 for DMs
            // and brand-new channels) then pre-arm E2EE before connect().
            await provider.setKey(base64ToBytes(effectiveE2eeKey), initialKeyIndex);
            await targetRoom.setE2EEEnabled(true).catch(() => {});
          } catch (e2eeSetupErr) {
            console.warn('[media] MLS/DM media E2EE setup failed:', e2eeSetupErr);
            e2eeSetupFailed = true;
            const failedRoom = targetRoom;
            targetRoom = null;
            keyProvider = null;
            if (failedRoom) {
              await disposeRoomSession(failedRoom, worker);
            } else {
              terminateE2eeWorker(worker);
            }
            targetWorker = null;
            await invoke('leave_voice_channel').catch(() => {});
            throw new Error('Uçtan uca şifreleme (E2EE) kurulamadığı için arama güvenlik gereği sonlandırıldı.');
          }
          if (await abortIfStale()) return false;
          if (!e2eeSetupFailed && keyProvider) {
            activeKeyProvider = keyProvider;
            activeE2eeWorker = targetWorker;
            e2eeKeyIndex = initialKeyIndex;
            e2eeKeyFingerprint = effectiveE2eeKey;
          }
        } else {
          targetRoom = new Room(roomOpts as any);
        }

        const r = targetRoom;
        if (!r) throw new Error('Oda oluşturulamadı.');
        installStartBitrateHook(r);

        let reconnectTimer: ReturnType<typeof setTimeout> | null = null;

        const refresh = () => {
          if (room !== r) return;
          syncLocalState();
          updateParticipants();
        };

        const attachAudioTrack = (track: RemoteTrack, participantId: string = '') => {
          if (room !== r) return;
          if (track.kind !== Track.Kind.Audio) return;
          if (typeof document === 'undefined') return;
          // Defense-in-depth: never play our own companion `screen:<ownUserId>` audio.
          if (isOwnScreenPublisher(participantId, r.localParticipant?.identity)) return;
          const matchingRemote = r.remoteParticipants.get(participantId);
          if (
            matchingRemote &&
            isOwnScreenPublisher(matchingRemote.identity, r.localParticipant?.identity, matchingRemote.metadata)
          ) {
            return;
          }

          const volKey = resolveParticipantVolKey(participantId, r);
          const trackKey = track.sid || `${volKey}-${track.source}-${track.mediaStreamTrack?.id || 'audio'}`;
          const elId = `lk-audio-${trackKey}`;
          const isDeafened = get({ subscribe }).isDeafened;

          const ensureWebAudioGain = (audioEl: HTMLAudioElement, outputDeviceId?: string | null): boolean => {
            const mediaTrack = track.mediaStreamTrack;
            if (typeof AudioContext === 'undefined' || !mediaTrack) return false;
            try {
              if (!remoteAudioCtx || remoteAudioCtx.state === 'closed') {
                remoteAudioCtx = new AudioContext();
              }
              if (remoteAudioCtx.state === 'suspended') {
                void remoteAudioCtx.resume().catch(() => {});
              }
              if (outputDeviceId && typeof (remoteAudioCtx as any).setSinkId === 'function') {
                void (remoteAudioCtx as any).setSinkId(outputDeviceId).catch(() => {});
              }
              const existing = remoteAudioGraphs.get(trackKey);
              const effectiveVol = computeEffectiveAudioVolume(track.source, volKey);
              if (existing && existing.trackId === mediaTrack.id) {
                existing.participantId = volKey;
                existing.sourceType = track.source;
                existing.gain.gain.value = isDeafened ? 0 : effectiveVol;
              } else {
                if (existing) disconnectRemoteAudioGraph(trackKey);
                const stream = new MediaStream([mediaTrack]);
                const source = remoteAudioCtx.createMediaStreamSource(stream);
                const gain = remoteAudioCtx.createGain();
                gain.gain.value = isDeafened ? 0 : effectiveVol;
                source.connect(gain);
                gain.connect(remoteAudioCtx.destination);
                remoteAudioGraphs.set(trackKey, {
                  source,
                  gain,
                  trackSid: trackKey,
                  participantId: volKey,
                  sourceType: track.source,
                  trackId: mediaTrack.id,
                });
              }
              audioEl.muted = true;
              audioEl.volume = 0;
              return true;
            } catch (err) {
              console.warn('[media] Web Audio GainNode setup failed, falling back to <audio> volume:', err);
              disconnectRemoteAudioGraph(trackKey);
              return false;
            }
          };

          // Skip re-attaching if this exact track is already cleanly attached and connected in DOM
          const alreadyAttached = track.attachedElements.find(
            (el): el is HTMLAudioElement => el instanceof HTMLAudioElement && el.id === elId && el.isConnected
          );
          if (alreadyAttached) {
            alreadyAttached.dataset.source = track.source;
            if (participantId) alreadyAttached.dataset.participantSid = participantId;
            if (volKey) alreadyAttached.dataset.participantId = volKey;
            if (!ensureWebAudioGain(alreadyAttached)) {
              const eff = computeEffectiveAudioVolume(
                track.source,
                alreadyAttached.dataset.participantId || alreadyAttached.dataset.participantSid || participantId
              );
              alreadyAttached.muted = isDeafened;
              alreadyAttached.volume = Math.min(1, eff);
            }
            return;
          }

          // Properly detach any previously attached elements so Chromium never plays duplicate streams
          disconnectRemoteAudioGraph(trackKey);
          track.detach().forEach((el) => {
            try {
              el.pause();
              el.srcObject = null;
            } catch { /* best effort */ }
            el.remove();
          });
          const old = document.getElementById(elId) as HTMLAudioElement | null;
          if (old) {
            try {
              old.pause();
              old.srcObject = null;
            } catch { /* best effort */ }
            old.remove();
          }

          const audioEl = track.attach();
          audioEl.id = elId;
          audioEl.dataset.source = track.source;
          audioEl.dataset.participantSid = participantId;
          audioEl.dataset.participantId = volKey;
          audioEl.autoplay = true;
          const cachedOutputDeviceId =
            (currentMicSettings as { outputDeviceId?: string | null }).outputDeviceId ?? null;
          const usingGain = ensureWebAudioGain(audioEl, cachedOutputDeviceId);
          if (!usingGain) {
            if (cachedOutputDeviceId && typeof (audioEl as any).setSinkId === 'function') {
              void (audioEl as any).setSinkId(cachedOutputDeviceId).catch(() => {});
            }
            audioEl.muted = isDeafened;
            audioEl.volume = Math.min(1, computeEffectiveAudioVolume(track.source, volKey));
          }
          if (remoteAudioCtx?.state === 'suspended') {
            void remoteAudioCtx.resume().catch(() => {});
          }
          document.body.appendChild(audioEl);
          void audioEl.play().catch(() => {});
          void r.startAudio().catch(() => {});
        };

        const detachAudioTrack = (track: RemoteTrack) => {
          if (track.kind !== Track.Kind.Audio) return;
          const trackKey = track.sid || track.mediaStreamTrack?.id || '';
          if (trackKey) {
            disconnectRemoteAudioGraph(trackKey);
          } else {
            for (const [k, g] of Array.from(remoteAudioGraphs.entries())) {
              if (g.trackId && g.trackId === track.mediaStreamTrack?.id) {
                disconnectRemoteAudioGraph(k);
              }
            }
          }
          track.detach().forEach((el) => {
            try {
              el.pause();
              el.srcObject = null;
            } catch { /* best effort */ }
            el.remove();
          });
          if (typeof document !== 'undefined' && track.sid) {
            const old = document.getElementById(`lk-audio-${track.sid}`) as HTMLAudioElement | null;
            if (old) {
              try {
                old.pause();
                old.srcObject = null;
              } catch { /* best effort */ }
              old.remove();
            }
          }
        };

        const onActiveSpeakersChanged = (speakers: any[]) => {
          if (room !== r) return;
          const activeSpeakers = speakers || [];
          const now = Date.now();
          const lp = r.localParticipant;
          const localSid = lp?.sid ?? '';
          const localIdentity = lp?.identity ?? '';
          const nextRemoteIds = new Set<string>();
          for (const sp of activeSpeakers) {
            const sid = sp?.sid || '';
            const ident = sp?.identity || '';
            const name = sp?.name || '';
            if (isScreenPublisherIdentity(ident)) {
              continue;
            }
            if ((localSid && sid === localSid) || (localIdentity && ident === localIdentity)) {
              continue;
            }
            if (sid) {
              nextRemoteIds.add(sid);
              speakingSeenAt.set(sid, now);
            }
            if (ident) {
              nextRemoteIds.add(ident);
              speakingSeenAt.set(ident, now);
            }
            if (name) {
              nextRemoteIds.add(name);
              speakingSeenAt.set(name, now);
            }
          }
          // Filter out muted remote participants so muted users never light up.
          const currentParts = get({ subscribe }).participants;
          for (const p of currentParts) {
            if (p.isMuted) {
              nextRemoteIds.delete(p.id);
              if (p.userId) nextRemoteIds.delete(p.userId);
              if (p.name) nextRemoteIds.delete(p.name);
            }
          }
          setRemoteSpeakerIds(nextRemoteIds);

          if (!localVadTimer) {
            const speakerSids = new Set(activeSpeakers.map((sp: any) => sp.sid || sp.identity));
            const isLocalSpeaking = lp
              ? lp.isMicrophoneEnabled && (speakerSids.has(lp.sid) || speakerSids.has(lp.identity))
              : false;
            if (isLocalSpeaking) localSpeakingSeenAt = now;
            setLocalSpeaking(get({ subscribe }).isMuted ? false : isLocalSpeaking);
          }
        };

        r.on(RoomEvent.LocalTrackPublished, (publication) => {
          if (room !== r) return;
          if (publication.source === Track.Source.Camera) {
            console.debug('[camera] published', publication.trackSid, publication.source, Boolean(publication.track));
          }
          if (r.state === 'connected' && get({ subscribe }).connectionState !== 'connected') {
            update(s => ({ ...s, isInCall: true, connectionState: 'connected' }));
          }
          refresh();
        });
        r.on(RoomEvent.LocalTrackUnpublished, (publication) => {
          if (room !== r) return;
          if (publication.source === Track.Source.Camera) {
            console.debug('[camera] unpublished', publication.trackSid, publication.source);
          }
          refresh();
        });
        r.on(RoomEvent.TrackMuted, refresh);
        r.on(RoomEvent.TrackUnmuted, refresh);
        // Keep the E2EE badge on the room's real local encryption state instead
        // of the requested/key-presence flag.
        r.on(RoomEvent.ParticipantEncryptionStatusChanged, (enabled: boolean, participant?: Participant) => {
          if (room !== r) return;
          const localIdentity = r.localParticipant?.identity;
          if (participant && localIdentity && participant.identity !== localIdentity) return;
          update((s) => ({ ...s, isE2ee: enabled }));
        });
        r.on(RoomEvent.EncryptionError, (error: Error) => {
          if (room !== r) return;
          console.warn('[media] E2EE encryption error:', error);
          update((s) => ({ ...s, isE2ee: Boolean(r.localParticipant?.isE2EEEnabled) }));
          const msg = String(error?.message ?? '');
          const reason = String((error as { reason?: unknown } | null)?.reason ?? '').toLowerCase();
          // Ignore permanent codec incompatibility errors (never spam key rotation for them).
          if (/not yet supported|\bav1\b|codec/i.test(msg)) return;
          const isKeyOrDecryptError =
            reason === 'missing_key' ||
            reason === 'decrypt_error' ||
            reason === 'invalid_key' ||
            /decrypt|missing\s*key|key\s*set|ratchet|invalid\s*key/i.test(msg);
          if (!isKeyOrDecryptError) return;
          const now = Date.now();
          if (now - lastEncryptionErrorRecoveryAt < ENCRYPTION_ERROR_RECOVERY_COOLDOWN_MS) return;
          const activeChId = get({ subscribe }).channelId;
          if (!activeChId) return;
          lastEncryptionErrorRecoveryAt = now;
          void mediaStore.refreshE2eeKey(activeChId);
        });
        r.on(RoomEvent.ActiveSpeakersChanged, onActiveSpeakersChanged);
        r.on(RoomEvent.DataReceived, (payload: Uint8Array, participant?: RemoteParticipant, _kind?: unknown, topic?: string) => {
          // A stale room must never feed handlers after a channel switch.
          if (room !== r) return;
          dispatchRoomData(payload, participant, topic);
        });
        /**
         * Track-level self-subscription block for our own Rust companion publisher
         * (`screen:<ownUserId>`). Ensures zero audio echo and zero redundant video decode.
         */
        const enforceSelfScreenShareUnsubscribe = (
          p: RemoteParticipant | undefined,
          pub?: RemoteTrackPublication,
        ): boolean => {
          if (!p) return false;
          if (!isOwnScreenPublisher(p.identity, r.localParticipant?.identity, p.metadata)) {
            return false;
          }
          const pubs: RemoteTrackPublication[] = pub
            ? [pub]
            : [
                ...Array.from(p.videoTrackPublications?.values?.() ?? []),
                ...Array.from(p.audioTrackPublications?.values?.() ?? []),
              ];
          for (const targetPub of pubs) {
            try {
              (targetPub as RemoteTrackPublication & { setSubscribed?: (v: boolean) => void }).setSubscribed?.(false);
            } catch { /* best effort */ }
          }
          return true;
        };

        const wireRemoteParticipant = (p: RemoteParticipant) => {
          if (!p) return;
          if (enforceSelfScreenShareUnsubscribe(p)) return;
          if (p.audioTrackPublications) {
            for (const pub of p.audioTrackPublications.values()) {
              if (pub.track) attachAudioTrack(pub.track as RemoteTrack, p.identity || p.sid);
            }
          }
          if (p.videoTrackPublications) {
            for (const pub of p.videoTrackPublications.values()) {
              // On-demand secondary spatial layer (`screen-low`) is NEVER auto-subscribed;
              // healthy viewers must stay strictly on the primary `screen` track.
              if (isLowScreenTrackPublication(pub)) {
                if (pub.isSubscribed) {
                  try {
                    (pub as RemoteTrackPublication & { setSubscribed?: (v: boolean) => void }).setSubscribed?.(false);
                  } catch { /* best effort */ }
                }
                continue;
              }
              if (!pub.isSubscribed) {
                try {
                  (pub as RemoteTrackPublication & { setSubscribed?: (v: boolean) => void }).setSubscribed?.(true);
                } catch { /* best effort */ }
              }
            }
          }
          if (typeof p.on === 'function') {
            p.on(ParticipantEvent.IsSpeakingChanged, (speaking) => {
              if (room !== r) return;
              if (isScreenPublisherIdentity(p.identity)) return;
              if (speaking) speakingSeenAt.set(p.sid, Date.now());
              // Speaking highlights flow through `mediaSpeakingStore` via
              // ActiveSpeakersChanged — never mutate `mediaStore.participants`
              // here so unrelated UI trees stay idle during speech.
            });
          }
        };

        r.on(RoomEvent.ConnectionStateChanged, (lkState) => {
          if (room !== r) return;
          // Let RoomEvent.Reconnecting + reconnectTimer debounce brief drops instead
          // of flipping immediately to 'reconnecting' (or mapping signalReconnecting to disconnected).
          if (lkState === 'reconnecting' || (lkState as string) === 'signalReconnecting') return;
          const mapped =
            lkState === 'connected'
              ? 'connected'
              : lkState === 'connecting'
                ? 'connecting'
                : 'disconnected';
          update(s => ({
            ...s,
            connectionState: mapped,
            ...(mapped === 'connected' ? { isInCall: true } : {}),
          }));
          if (mapped === 'connected') {
            if (reconnectTimer) {
              clearTimeout(reconnectTimer);
              reconnectTimer = null;
            }
            updateParticipants();
          }
        });
        r.on(RoomEvent.TrackPublished, (pub: RemoteTrackPublication, participant?: RemoteParticipant) => {
          if (room !== r) return;
          if (enforceSelfScreenShareUnsubscribe(participant, pub)) return;
          if (pub.source === Track.Source.ScreenShare && participant) {
            const ownerId =
              screenPublisherOwnerId(participant.identity, participant.metadata) ??
              participant.identity;
            if (ownerId && suppressedScreenOwners.has(ownerId)) {
              if (isScreenPublicationSuppressedInternal(ownerId, pub.trackSid)) {
                try {
                  (pub as RemoteTrackPublication & { setSubscribed?: (v: boolean) => void }).setSubscribed?.(false);
                } catch { /* best effort */ }
                return;
              }
              clearSuppressedScreenOwner(ownerId);
            }
          }
          // On-demand secondary spatial layer (`screen-low`) is opt-in only.
          if (isLowScreenTrackPublication(pub)) {
            try {
              (pub as RemoteTrackPublication & { setSubscribed?: (v: boolean) => void }).setSubscribed?.(false);
            } catch { /* best effort */ }
            refresh();
            return;
          }
          if (pub.kind === Track.Kind.Video && !pub.isSubscribed) {
            try {
              (pub as RemoteTrackPublication & { setSubscribed?: (v: boolean) => void }).setSubscribed?.(true);
            } catch { /* best effort */ }
          }
          refresh();
        });
        r.on(RoomEvent.TrackUnpublished, (pub: RemoteTrackPublication) => {
          if (room !== r) return;
          if (pub?.track && pub.kind === Track.Kind.Video) {
            flushTrackDetachNow(pub.track);
          } else if (pub?.track && pub.kind === Track.Kind.Audio) {
            detachAudioTrack(pub.track as RemoteTrack);
          }
          refresh();
        });
        r.on(RoomEvent.ConnectionQualityChanged, (quality, participant) => {
          if (room !== r) return;
          if (!participant || participant.identity === r.localParticipant?.identity) {
            update((s) => ({ ...s, connectionQuality: mapConnectionQuality(quality) }));
          }
        });
        r.on(RoomEvent.ParticipantMetadataChanged, () => {
          if (room !== r) return;
          updateParticipants();
        });
        r.on(RoomEvent.TrackSubscribed, (track: RemoteTrack, pub: RemoteTrackPublication, participant: RemoteParticipant) => {
          if (room !== r) return;
          if (enforceSelfScreenShareUnsubscribe(participant, pub)) {
            detachAudioTrack(track);
            return;
          }
          if (pub.source === Track.Source.ScreenShare && participant) {
            const ownerId =
              screenPublisherOwnerId(participant.identity, participant.metadata) ??
              participant.identity;
            if (ownerId && suppressedScreenOwners.has(ownerId)) {
              if (isScreenPublicationSuppressedInternal(ownerId, pub.trackSid)) {
                try {
                  (pub as RemoteTrackPublication & { setSubscribed?: (v: boolean) => void }).setSubscribed?.(false);
                } catch { /* best effort */ }
                flushTrackDetachNow(track);
                return;
              }
              clearSuppressedScreenOwner(ownerId);
            }
          }
          if (track.source === Track.Source.Camera) {
            console.debug('[camera] published remote', track.sid, track.source);
          }
          // Low, steady playout delay hint strictly on remote VIDEO receivers.
          if (track.kind === Track.Kind.Video) {
            applyVideoPlayoutDelayHint(track, VIDEO_PLAYOUT_DELAY_HINT_SEC);
            if (
              pub.source === Track.Source.ScreenShare &&
              isScreenPublisherIdentity(participant?.identity)
            ) {
              const ownerId = screenPublisherOwnerId(participant?.identity, participant?.metadata);
              if (ownerId) {
                void sendRoomDataInternal({
                  type: 'screen_keyframe_req',
                  targetOwnerId: ownerId,
                }).catch(() => {});
              }
            }
          }
          if (get({ subscribe }).connectionState !== 'connected') {
            update(s => ({ ...s, isInCall: true, connectionState: 'connected' }));
          }
          // Bots publish with a plain LiveKit token (no MLS media key). The
          // SDK normally keys the decryptor off the publication's encryption
          // flag, but force it off for bot identities as a safeguard: running
          // an SFrame decryptor on unencrypted Opus/PCM is a source of harsh
          // digital noise. Human participants keep full E2EE.
          if (participant?.identity?.startsWith('bot-') || participant?.identity?.startsWith('bot:')) {
            const e2ee = r as unknown as {
              e2eeManager?: {
                setParticipantCryptorEnabled?: (enabled: boolean, identity: string) => void;
              };
            };
            try {
              e2ee.e2eeManager?.setParticipantCryptorEnabled?.(false, participant.identity);
            } catch (err) {
              console.warn('[e2ee] bot decryptor bypass failed', err);
            }
          }
          attachAudioTrack(track, participant?.identity || participant?.sid || '');
          refresh();
        });
        r.on(RoomEvent.TrackUnsubscribed, (track: RemoteTrack) => {
          if (room !== r) return;
          if (track.kind === Track.Kind.Video) {
            flushTrackDetachNow(track);
          } else {
            detachAudioTrack(track);
          }
          refresh();
        });
        r.on(RoomEvent.ParticipantConnected, (p) => {
          if (room !== r) return;
          // Never play a duplicate join SFX or wire remote audio for the local user.
          const localIdentity = r.localParticipant?.identity;
          if (
            !p ||
            p === (r.localParticipant as unknown) ||
            (p as { isLocal?: boolean }).isLocal === true ||
            (localIdentity && p.identity === localIdentity)
          ) {
            return;
          }
          // Companion `screen:<userId>` publishers are silent media sidecars:
          // enforce subscription policy & refresh owner sharing state, but NEVER
          // play join SFX or resolve direct-call ringing.
          if (isScreenPublisherIdentity(p.identity)) {
            const ownerId = screenPublisherOwnerId(p.identity, p.metadata);
            if (ownerId) {
              clearSuppressedScreenOwner(ownerId);
            }
            wireRemoteParticipant(p);
            updateParticipants();
            return;
          }
          const liveState = get({ subscribe });
          if (liveState.connectionState !== 'connected') {
            update(s => ({ ...s, isInCall: true, connectionState: 'connected' }));
          }
          wireRemoteParticipant(p);
          if (liveState.callMode === 'direct_call' && liveState.directCallPhase === 'ringing') {
            markDirectCallConnectedInternal(channelId);
          } else {
            stopRingSfx();
            playSfx('join');
          }
          updateParticipants();
        });
        r.on(RoomEvent.ParticipantDisconnected, (p) => {
          const localIdentity = r.localParticipant?.identity;
          if (
            !p ||
            p === (r.localParticipant as unknown) ||
            (p as { isLocal?: boolean }).isLocal === true ||
            (localIdentity && p.identity === localIdentity)
          ) {
            return;
          }
          if (p.audioTrackPublications) {
            for (const pub of p.audioTrackPublications.values()) {
              if (pub.track) detachAudioTrack(pub.track as RemoteTrack);
            }
          }
          if (p.videoTrackPublications) {
            for (const pub of p.videoTrackPublications.values()) {
              if (pub.track) flushTrackDetachNow(pub.track);
            }
          }
          // Companion `screen:<userId>` disconnect must NOT play leave SFX.
          if (isScreenPublisherIdentity(p.identity)) {
            const ownerId = screenPublisherOwnerId(p.identity, p.metadata);
            if (ownerId) {
              clearSuppressedScreenOwner(ownerId);
            }
            updateParticipants();
            return;
          }
          if (p.identity && secondaryLayerRequesters.remove(p.identity)) {
            syncSecondaryLayerTarget();
          }
          if (room === r) {
            playSfx('userLeave');
          }
          updateParticipants();
        });

        let reconnectAttempts = 0;
        const maxReconnectAttempts = 5;

        r.on(RoomEvent.Reconnecting, () => {
          reconnectAttempts++;
          console.info(`LiveKit reconnecting... (attempt ${reconnectAttempts}/${maxReconnectAttempts})`);
          if (reconnectTimer) clearTimeout(reconnectTimer);
          const delay = Math.min(500 * Math.pow(1.5, reconnectAttempts - 1), 3000);
          reconnectTimer = setTimeout(() => {
            if (room === r && r.state !== 'connected') {
              update(s => ({ ...s, connectionState: 'reconnecting' }));
            }
          }, delay);
        });

        r.on(RoomEvent.Reconnected, () => {
          console.info('LiveKit reconnected seamlessly.');
          reconnectAttempts = 0;
          if (reconnectTimer) {
            clearTimeout(reconnectTimer);
            reconnectTimer = null;
          }
          if (room === r) {
            void (async () => {
              const e2eeOk = await ensureRoomE2ee(r);
              if (room !== r) return;
              if (!e2eeOk) {
                toastStore.error('Yeniden bağlanma sonrası E2EE doğrulanamadığı için arama sonlandırıldı.');
                const worker = activeE2eeWorker;
                room = null;
                activeE2eeWorker = null;
                activeKeyProvider = null;
                resetState();
                void nativeMediaApi.stopShare().catch(() => {});
                await disposeRoomSession(r, worker);
                await invoke('leave_voice_channel').catch(() => {});
                return;
              }
              update(s => ({
                ...s,
                connectionState: 'connected',
                isE2ee: Boolean(r.localParticipant?.isE2EEEnabled),
              }));
              refresh();
              syncLocalState();
              resetAdaptiveCounters();
              const latestSt = get({ subscribe });
              if (cameraWantedByUser) {
                const camPub = typeof r.localParticipant?.getTrackPublication === 'function'
                  ? r.localParticipant.getTrackPublication(Track.Source.Camera)
                  : undefined;
                const camLive = Boolean(
                  camPub?.track &&
                  !camPub.isMuted &&
                  (!camPub.track.mediaStreamTrack || camPub.track.mediaStreamTrack.readyState === 'live'),
                );
                if (!camLive) {
                  try {
                    await dropCameraPublication(r);
                    if (room !== r) return;
                    const recGen = ++cameraGen;
                    await enableCamera(undefined, { gen: recGen, fromRecovery: true });
                    if (room === r) syncLocalState();
                  } catch (err) {
                    console.warn('[camera] reconnect recovery failed:', err);
                    cameraWantedByUser = false;
                    await dropCameraPublication(r).catch(() => {});
                    if (room === r) syncLocalState();
                    toastStore.warning('Yeniden bağlanma sonrası kamera geri açılamadı.');
                  }
                } else {
                  wireActiveCameraHotplug(r);
                  void applyCameraTierToActiveSender(r, latestSt.activeCameraTier);
                }
              } else if (latestSt.isCameraOn) {
                void applyCameraTierToActiveSender(r, latestSt.activeCameraTier);
              }
              if (latestSt.isScreenSharing) {
                void applyScreenShareTierToActiveSender(r, latestSt.activeScreenShareTier, loadScreenShareQuality());
              }
              startLatencyProbe();
              void syncMicrophoneNoiseProcessor(r, currentMicSettings);
            })();
          }
        });

        r.on(RoomEvent.Disconnected, () => {
          if (reconnectTimer) {
            clearTimeout(reconnectTimer);
            reconnectTimer = null;
          }
          if (room === r) {
            screenShareGen++;
            const worker = activeE2eeWorker;
            room = null;
            activeE2eeWorker = null;
            activeKeyProvider = null;
            clearDirectCallTimers();
            resetState();
            stopRingSfx();
            playSfx('leave');
            void nativeMediaApi.stopShare().catch(() => {});
            void disposeRoomSession(r, worker);
            void invoke('leave_voice_channel').catch(() => {});
          }
        });

        startSpeakingWatchdog();
        if (pendingLeaveCleanup) {
          await withTimeout(pendingLeaveCleanup, 3_000, 'Önceki ses oturumu temizliği').catch(() => {});
          if (await abortIfStale()) return false;
        }
        // Re-assert voice_session_active after any previous teardown completes so
        // an overlapped leave can never leave the Rust watchdog thinking voice ended.
        void invoke('set_voice_session_active', { active: true }).catch(() => {});
        // Bind `room` before connect so initial ConnectionStateChanged /
        // ParticipantConnected / TrackSubscribed events are not dropped.
        room = r;
        await withTimeout(r.connect(tokenResp.url, tokenResp.token), 20_000, 'Ses sunucusu bağlantısı');
        if (await abortIfStale()) return false;

        // `new Room({ e2ee })` only configures the worker; the media encryption
        // transform is armed by setE2EEEnabled(). This must happen after connect
        // and before the first track is published, otherwise every track is
        // published unencrypted while the UI claims "MLS E2EE".
        let e2eeActive = false;
        if (keyProvider) {
          e2eeActive = await withTimeout(ensureRoomE2ee(r), 5_000, 'E2EE kurulumu').catch(() =>
            Boolean(r.localParticipant?.isE2EEEnabled),
          );
          if (await abortIfStale()) return false;
        }
        if (!keyProvider || !e2eeActive) {
          // FAIL CLOSED: no media may ever be published without SFrame E2EE.
          e2eeSetupFailed = true;
          const failMsg = 'Uçtan uca şifreleme (E2EE) kurulamadığı için arama güvenlik gereği sonlandırıldı.';
          const failedRoom = targetRoom ?? r;
          const failedWorker = targetWorker ?? activeE2eeWorker;
          targetRoom = null;
          targetWorker = null;
          keyProvider = null;
          if (room === failedRoom) room = null;
          if (activeE2eeWorker === failedWorker) activeE2eeWorker = null;
          activeKeyProvider = null;
          resetState();
          void nativeMediaApi.stopShare().catch(() => {});
          await disposeRoomSession(failedRoom, failedWorker);
          await invoke('leave_voice_channel').catch(() => {});
          throw new Error(failMsg);
        }

        let joinSfxPlayed = false;
        const triggerJoinSfxOnce = () => {
          if (joinSfxPlayed) return;
          joinSfxPlayed = true;
          playSfx(isSwitch ? 'userMoved' : 'join');
        };

        setMediaLatencyHint(20);
        update(s => ({
          ...s,
          isInCall: true,
          channelId,
          roomName: tokenResp.roomName,
          connectionState: 'connected',
          isE2ee: e2eeActive,
          e2eeScope: e2eeActive
            ? effectiveE2eeScope
            : keyProvider || e2eeSetupFailed
              ? 'MLS E2EE etkinleştirilemedi — medya şifrelemesi kapalı'
              : tokenResp.e2eeScope,
        }));

        if (r.remoteParticipants) {
          for (const p of r.remoteParticipants.values()) {
            wireRemoteParticipant(p);
          }
        }
        updateParticipants();
        startLatencyProbe();

        // Fire the join/switch SFX immediately on room connection — never wait
        // for slow microphone getUserMedia / AI NS AudioWorklet / camera / screen setup.
        if (resolvedCallMode === 'direct_call' && resolvedDirectPhase === 'ringing') {
          if (get({ subscribe }).directCallPhase === 'ringing' && r.remoteParticipants.size > 0) {
            joinSfxPlayed = true;
            markDirectCallConnectedInternal(channelId);
          }
        } else {
          triggerJoinSfxOnce();
        }

        // Unlock browser autoplay audio policy without blocking post-connect UI or releasing isJoining
        void r.startAudio().catch((err) => {
          console.warn('LiveKit startAudio autoplay info:', err);
        });

        const s = currentMicSettings;
        audioOpts = initialAudioOpts;
        const pttActive = !!(s as { pushToTalk?: boolean }).pushToTalk;
        // Preserve mute/deafen: only open the mic when the user was neither
        // muted nor deafened; PTT keeps ownership of the mic in PTT mode.
        const stNow = get({ subscribe });
        const shouldEnableMic =
          !pttActive &&
          !previousMuted &&
          !previousDeafened &&
          stNow.canSpeak &&
          !stNow.isServerMuted &&
          !stNow.isServerDeafened;
        if (shouldEnableMic && r.localParticipant) {
          const micRes = await withTimeout(
            enableMicrophoneWithFallback(r, audioOpts),
            8_000,
            'Mikrofon başlatma',
          ).catch((err) => ({ ok: false, error: err, fellBackToDefault: false }));
          if (await abortIfStale()) return false;
          if (micRes.ok) {
            update((st) => ({ ...st, micUnavailable: false, micError: null }));
            wireActiveMicHotplug(r);
            void syncMicrophoneNoiseProcessor(r, s).catch(() => {});
          } else {
            const errMsg = microphoneErrorText(micRes.error);
            update((st) => ({ ...st, micUnavailable: true, micError: errMsg }));
            toastStore.warning(errMsg);
          }
        } else {
          update((st) => ({
            ...st,
            micUnavailable: false,
            micError: null,
            activeNoiseSuppression: resolveNoiseSuppressionMode(s),
          }));
        }

        if (withCamera && r.localParticipant) {
          // Publish explicitly instead of going through toggleCamera(): the
          // pre-join preview also sets `isCameraOn`, so a state flip there left
          // "camera on" published as nothing at all.
          cameraWantedByUser = true;
          cameraEndedRetryUsed = false;
          const myCamGen = ++cameraGen;
          await enableCamera(undefined, { gen: myCamGen }).catch((err) => {
            cameraWantedByUser = false;
            console.warn('[camera] auto-enable failed:', err);
            toastStore.error(`Kamera açılamadı: ${cameraErrorText(err)}`);
          });
        }
        if (withScreen && r.localParticipant) {
          await this.startScreenShare().catch(() => {});
        }
        if (await abortIfStale()) return false;

        update(state => ({
          ...state,
          isInCall: true,
          channelId,
          roomName: tokenResp.roomName,
          // Real room state, never the requested/key-presence flag: a failed
          // setE2EEEnabled must not leave an "MLS E2EE" badge on.
          isE2ee: e2eeActive,
          e2eeScope: e2eeActive
            ? effectiveE2eeScope
            : keyProvider || e2eeSetupFailed
              ? 'MLS E2EE etkinleştirilemedi — medya şifrelemesi kapalı'
              : tokenResp.e2eeScope,
          isMuted: pttActive || previousMuted || previousDeafened,
          isDeafened: previousDeafened,
          // From the room's real state, never from the requested flag: a failed
          // camera publish must not be reported as "camera on".
          isCameraOn: r.localParticipant?.isCameraEnabled ?? false,
        }));
        if (previousDeafened) {
          applyAudioVolumesForRoom(r);
        }
        syncLocalState();
        updateParticipants();
        if (resolvedCallMode === 'direct_call' && resolvedDirectPhase === 'ringing') {
          if (get({ subscribe }).directCallPhase === 'ringing' && r.remoteParticipants.size > 0) {
            markDirectCallConnectedInternal(channelId);
          }
        }
        return true;
      } catch (err) {
        if (seq !== joinSeq) {
          // A newer join/switch/leave superseded this attempt: dispose our own
          // session without touching (or reporting on) the new one.
          await abortIfStale();
          return false;
        }
        console.error('Voice join failed:', err);
        const failedRoom = targetRoom;
        targetRoom = null;
        if (failedRoom && room === failedRoom) room = null;
        if (targetWorker && activeE2eeWorker === targetWorker) activeE2eeWorker = null;
        if (keyProvider && activeKeyProvider === keyProvider) activeKeyProvider = null;
        resetState({ preserveLocalState: true });
        await disposeRoomSession(failedRoom, targetWorker);
        if (joinedBackendVoice) {
          joinedBackendVoice = false;
          await invoke('leave_voice_channel').catch(() => {});
        }
        throw err;
      } finally {
        if (seq === joinSeq) isJoining = false;
      }
    },

    /**
     * Start a 1:1 DM call: join the deterministic DM channel's LiveKit room and
     * ring the peer over the realtime broadcast. `channelId` must be supplied by
     * the caller (DM ids are fixed elsewhere — this store never generates ids).
     */
    async startDirectCall(
      peerId: string,
      channelId: string,
      opts: { video?: boolean } = {},
    ): Promise<boolean> {
      if (!peerId) throw new Error('Arama yapılacak kullanıcı bulunamadı.');
      const video = Boolean(opts.video);
      const current = get({ subscribe });

      if (current.isInCall && current.channelId === channelId && current.callMode === 'direct_call') {
        if (video && !current.isCameraOn) await this.toggleCamera();
        return true;
      }

      clearDirectCallTimers();
      const callId = nextCallId();
      lastTimedOutCallId = null;
      callPeerId = peerId;
      activeCallId = callId;
      void invoke('set_voice_session_active', { active: true }).catch(() => {});

      let joined = false;
      try {
        if (current.isInCall) {
          joined = await this.switchVoiceChannel(channelId, video, true, {
            peerId,
            initialPhase: 'ringing',
            callId,
          });
        } else {
          joined = await this.joinVoice(channelId, video, false, true, false, {
            peerId,
            initialPhase: 'ringing',
            callId,
          });
        }
      } catch (err) {
        if (activeCallId === callId) {
          activeCallId = null;
          callPeerId = null;
          clearDirectCallTimers();
        }
        stopRingSfx();
        throw err;
      }

      const latest = get({ subscribe });
      if (
        !joined ||
        !latest.isInCall ||
        latest.channelId !== channelId ||
        latest.callMode !== 'direct_call' ||
        latest.directCallPeerId !== peerId ||
        activeCallId !== callId
      ) {
        return false;
      }

      if (latest.directCallPhase === 'connected' || (room && room.remoteParticipants.size > 0)) {
        markDirectCallConnectedInternal(channelId);
        return true;
      }

      const isStillRinging = () => {
        const st = get({ subscribe });
        return (
          st.isInCall &&
          st.callMode === 'direct_call' &&
          st.directCallPhase === 'ringing' &&
          st.channelId === channelId &&
          st.directCallPeerId === peerId &&
          activeCallId === callId
        );
      };

      try {
        await invoke('broadcast_call_signal', {
          input: { kind: 'call_invite', channelId, peerId, video, callId },
        });
        if (!isStillRinging()) return true;
        startRingSfx('outgoing');

        for (const delayMs of DIRECT_CALL_INVITE_RETRY_DELAYS_MS) {
          const t = setTimeout(() => {
            if (!isStillRinging()) return;
            void invoke('broadcast_call_signal', {
              input: { kind: 'call_invite', channelId, peerId, video, callId },
            }).catch(() => {});
          }, delayMs);
          inviteRetryTimers.push(t);
        }

        outgoingCallTimeoutTimer = setTimeout(() => {
          outgoingCallTimeoutTimer = null;
          if (!isStillRinging()) return;
          lastTimedOutCallId = callId;
          clearDirectCallTimers();
          stopRingSfx();
          void invoke('broadcast_call_signal', {
            input: { kind: 'call_end', channelId, peerId, video, callId },
          }).catch(() => {});
          void this.leaveVoice().catch(() => {});
          toastStore.info('Cevap yok.');
        }, DIRECT_CALL_TIMEOUT_MS);
      } catch (err) {
        toastStore.warning(
          humanizeError(err, 'Aramaya katıldın ama çağrı daveti gönderilemedi.'),
        );
      }
      return true;
    },

    /** Transition an outgoing ringing 1:1 call to connected (stops ring & retries). */
    markDirectCallConnected(channelId?: string) {
      markDirectCallConnectedInternal(channelId);
    },

    /** Accept a 1:1 call cleanly, leaving any active server voice channel first. */
    async acceptDirectCall(
      peerId: string,
      channelId: string,
      video = false,
      callId: string | null = null,
    ): Promise<boolean> {
      if (!peerId || !channelId) return false;
      const current = get({ subscribe });
      if (current.isInCall && current.channelId && current.channelId !== channelId) {
        await this.leaveVoice();
      }
      clearDirectCallTimers();
      stopRingSfx();
      callPeerId = peerId;
      activeCallId = callId ?? null;
      return await this.joinVoice(channelId, video, false, true, false, {
        peerId,
        initialPhase: 'connected',
        callId: callId ?? null,
      });
    },

    /** Active 1:1 call details regardless of whether this client initiated or answered. */
    getDirectCallInfo(): {
      channelId: string;
      peerId: string;
      video: boolean;
      callId: string | null;
    } | null {
      const st = get({ subscribe });
      const peer = st.directCallPeerId ?? callPeerId;
      if (!st.isInCall || st.callMode !== 'direct_call' || !st.channelId || !peer) {
        return null;
      }
      return {
        channelId: st.channelId,
        peerId: peer,
        video: st.isCameraOn,
        callId: activeCallId,
      };
    },

    /** True when the given callId was already terminated by the 35s outgoing timeout. */
    wasDirectCallTimedOut(callId: string | null | undefined): boolean {
      return Boolean(callId && lastTimedOutCallId === callId);
    },

    /** Peer of the 1:1 call this client is in (null outside/before a call). */
    getCallPeerId(): string | null {
      return get({ subscribe }).directCallPeerId ?? callPeerId;
    },

    async leaveVoice() {
      // Invalidate every in-flight connect/switch before tearing the room down,
      // so a slow join cannot re-attach after the user already left.
      latestVoiceIntent = 'leave';
      joinSeq++;
      cameraGen++;
      cameraWantedByUser = false;
      cameraEndedRetryUsed = false;
      screenShareGen++;
      isJoining = false;
      stopPreviewStream();
      teardownCameraHotplug();
      clearDirectCallTimers();
      const r = room;
      const hadActiveShare =
        nativeShareActive || nativeShareStarting || get({ subscribe }).isScreenSharing;
      const worker = activeE2eeWorker;
      room = null;
      activeE2eeWorker = null;
      activeKeyProvider = null;
      resetState();
      stopRingSfx();
      playSfx('leave');
      void invoke('set_voice_session_active', { active: false }).catch(() => {});
      const cleanup = (async () => {
        if (hadActiveShare && r) {
          await broadcastScreenStopped(r);
        }
        await stopNativeShareBounded();
        await disposeRoomSession(r, worker);
        try {
          await invoke('leave_voice_channel');
        } catch { /* idempotent */ }
      })();
      pendingLeaveCleanup = cleanup;
      cleanup.finally(() => {
        if (pendingLeaveCleanup === cleanup) pendingLeaveCleanup = null;
      });
      await cleanup;
    },

    async switchVoiceChannel(
      channelId: string,
      withCamera = false,
      forceDirect = false,
      directCallOpts?: { peerId: string; initialPhase: DirectCallPhase; callId?: string | null },
    ): Promise<boolean> {
      // A switch is a new generation: invalidate in-flight connects and carry
      // the user's mute/deafen state into the new channel. Note we do NOT advance
      // `joinSeq` twice; `joinVoice` below increments `joinSeq` and handles stale guard.
      isJoining = false;
      cameraGen++;
      cameraWantedByUser = false;
      cameraEndedRetryUsed = false;
      screenShareGen++;
      stopPreviewStream();
      teardownCameraHotplug();
      clearDirectCallTimers();
      stopRingSfx();
      const oldRoom = room;
      const hadActiveShare =
        nativeShareActive || nativeShareStarting || get({ subscribe }).isScreenSharing;
      const oldWorker = activeE2eeWorker;
      room = null;
      activeE2eeWorker = null;
      activeKeyProvider = null;
      const prevMode = get({ subscribe }).callMode;
      const resolvedCallMode: CallMode = directCallOpts || forceDirect ? 'direct_call' : 'voice_channel';
      const resolvedDirectPhase: DirectCallPhase =
        resolvedCallMode === 'direct_call' ? (directCallOpts?.initialPhase ?? 'connected') : 'idle';
      const resolvedPeerId: string | null =
        resolvedCallMode === 'direct_call' ? (directCallOpts?.peerId ?? callPeerId) : null;

      resetState({ preserveLocalState: true, preserveDirectCall: Boolean(directCallOpts) });
      update(s => ({
        ...s,
        isInCall: true,
        channelId,
        callMode: resolvedCallMode,
        directCallPhase: resolvedDirectPhase,
        directCallPeerId: resolvedPeerId,
        connectionState: 'connecting',
        latencyMs: null,
      }));

      // When switching from a server voice channel to a 1:1 DM call, emit
      // `leave_voice_channel` BEFORE starting `joinVoice` so it can NEVER race
      // after the new `join_voice_channel` and poison `voice_session_active = false`.
      // When switching between two server voice channels, skip `leave_voice_channel`
      // altogether (peers automatically scrub old channels on `join`/`state`).
      const shouldBroadcastLeave = prevMode === 'voice_channel' && resolvedCallMode !== 'voice_channel';
      if (shouldBroadcastLeave) {
        try {
          await invoke('leave_voice_channel');
        } catch { /* idempotent */ }
      }

      // Overlap old room + native share teardown with new token/MLS setup;
      // `joinVoice` awaits `pendingLeaveCleanup` right before `r.connect()`.
      const prevCleanup = pendingLeaveCleanup;
      const cleanup = (async () => {
        if (prevCleanup) await prevCleanup.catch(() => {});
        if (hadActiveShare && oldRoom) {
          await broadcastScreenStopped(oldRoom);
        }
        await stopNativeShareBounded();
        await disposeRoomSession(oldRoom, oldWorker);
      })();
      pendingLeaveCleanup = cleanup;
      cleanup.finally(() => {
        if (pendingLeaveCleanup === cleanup) pendingLeaveCleanup = null;
      });

      return await this.joinVoice(channelId, withCamera, false, forceDirect, true, directCallOpts);
    },

    async toggleMute() {
      const current = get({ subscribe });
      const nextMuted = !mutedByUser;

      if (!nextMuted && !current.canSpeak) {
        mutedByUser = true;
        toastStore.warning('Bu kanalda konuşma iznin yok');
        return;
      }
      if (!nextMuted && current.isServerMuted) {
        mutedByUser = true;
        toastStore.warning('Sunucu yöneticisi tarafından susturuldun.');
        return;
      }

      mutedByUser = nextMuted;

      const roomRef = room;
      let pttActive = false;
      if (roomRef) {
        try {
          pttActive = !!((await settingsApi.get()) as { pushToTalk?: boolean }).pushToTalk;
        } catch { /* defaults */ }
        if (room !== roomRef) return;
      }

      if (!roomRef || pttActive || get({ subscribe }).isDeafened) {
        // Never force the mic open here: in PTT mode that locks it on, and while
        // deafened the mic must stay off until undeafen.
        update(s => ({ ...s, isMuted: nextMuted || s.isDeafened }));
        playSfx(nextMuted ? 'mute' : 'unmute');
        if (roomRef) syncLocalState();
        return;
      }

      audioOpts = await loadAudioOpts();
      if (room !== roomRef) return;
      try {
        if (nextMuted) {
          await roomRef.localParticipant.setMicrophoneEnabled(false);
          update(s => ({ ...s, isMuted: true }));
        } else {
          const micRes = await enableMicrophoneWithFallback(roomRef, audioOpts);
          if (room !== roomRef) return;
          if (micRes.ok) {
            await syncMicrophoneNoiseProcessor(roomRef, currentMicSettings);
            wireActiveMicHotplug(roomRef);
            update((s) => ({ ...s, isMuted: false, micUnavailable: false, micError: null }));
          } else {
            // Keep user mute intent untouched so picking another mic immediately opens it.
            const errMsg = microphoneErrorText(micRes.error);
            toastStore.error(errMsg);
            update((s) => ({ ...s, isMuted: true, micUnavailable: true, micError: errMsg }));
          }
        }
        playSfx(nextMuted ? 'mute' : 'unmute');
      } catch (err) {
        toastStore.error(humanizeError(err, 'Mikrofon durumu değiştirilemedi.'));
      } finally {
        syncLocalState();
      }
    },

    /** Bas-konuş: tuşa basıldı — mikrofon açılır. */
    async pttPress() {
      const current = get({ subscribe });
      if (!room || current.isDeafened || !current.canSpeak || current.isServerMuted || current.isServerDeafened) return;
      const roomRef = room;
      const micRes = await enableMicrophoneWithFallback(roomRef, audioOpts);
      if (room !== roomRef) return;
      if (micRes.ok) {
        update((s) => ({ ...s, micUnavailable: false, micError: null }));
        await syncMicrophoneNoiseProcessor(roomRef, currentMicSettings).catch(() => {});
        wireActiveMicHotplug(roomRef);
      } else {
        const errMsg = microphoneErrorText(micRes.error);
        update((s) => ({ ...s, micUnavailable: true, micError: errMsg }));
      }
      syncLocalState();
    },

    /** Bas-konuş: tuş bırakıldı — mikrofon kapanır. */
    async pttRelease() {
      const roomRef = room;
      if (!roomRef) return;
      await roomRef.localParticipant.setMicrophoneEnabled(false).catch(() => {});
      if (room === roomRef) syncLocalState();
    },

    /** Kulaklık (deafen): kendi mikrofonunu kapatır ve tüm uzak sesleri susturur. */
    async toggleDeafen() {
      const current = get({ subscribe });
      if (current.isServerDeafened) {
        toastStore.warning('Sunucu yöneticisi tarafından sağırlaştırıldın.');
        return;
      }
      const newDeafened = !current.isDeafened;
      // Deafen implies mic-off in the UI, but must not destroy the user's mute
      // intent: undeafen restores the mic unless the user muted themselves.
      update(s => ({ ...s, isDeafened: newDeafened, isMuted: newDeafened ? true : mutedByUser }));
      playSfx(newDeafened ? 'deafen' : 'undeafen');

      const roomRef = room;
      if (roomRef) {
        if (newDeafened) {
          await roomRef.localParticipant.setMicrophoneEnabled(false).catch(() => {});
        } else {
          // Undeafen: restore the microphone unless the user is (still) muted,
          // and never force it on while PTT owns the mic.
          let pttActive = false;
          try {
            pttActive = !!((await settingsApi.get()) as { pushToTalk?: boolean }).pushToTalk;
          } catch { /* defaults */ }
          if (room !== roomRef) return;
          if (!mutedByUser && !pttActive) {
            audioOpts = await loadAudioOpts();
            if (room !== roomRef) return;
            const micRes = await enableMicrophoneWithFallback(roomRef, audioOpts);
            if (room !== roomRef) return;
            if (micRes.ok) {
              update((s) => ({ ...s, micUnavailable: false, micError: null }));
              await syncMicrophoneNoiseProcessor(roomRef, currentMicSettings).catch(() => {});
              wireActiveMicHotplug(roomRef);
            } else {
              const errMsg = microphoneErrorText(micRes.error);
              update((s) => ({ ...s, micUnavailable: true, micError: errMsg }));
              toastStore.error(errMsg);
            }
          }
        }
        applyAudioVolumesForRoom(roomRef);
      }
      syncLocalState();
    },

    async setSpeakAllowed(allowed: boolean) {
      const current = get({ subscribe });
      if (current.canSpeak === allowed) return;
      update((s) => ({
        ...s,
        canSpeak: allowed,
        isMuted: !allowed ? true : s.isMuted,
        isSpeaking: !allowed ? false : s.isSpeaking,
      }));
      const roomRef = room;
      if (!roomRef) return;
      if (!allowed) {
        await roomRef.localParticipant.setMicrophoneEnabled(false).catch(() => {});
        syncLocalState();
      } else if (!mutedByUser && !current.isDeafened && !current.isServerMuted && !current.isServerDeafened) {
        let pttActive = false;
        try {
          pttActive = !!((await settingsApi.get()) as { pushToTalk?: boolean }).pushToTalk;
        } catch { /* defaults */ }
        if (room !== roomRef || pttActive) return;
        audioOpts = await loadAudioOpts();
        if (room !== roomRef) return;
        const micRes = await enableMicrophoneWithFallback(roomRef, audioOpts);
        if (room !== roomRef) return;
        if (micRes.ok) {
          update((s) => ({ ...s, micUnavailable: false, micError: null }));
          await syncMicrophoneNoiseProcessor(roomRef, currentMicSettings).catch(() => {});
          wireActiveMicHotplug(roomRef);
        } else {
          update((s) => ({ ...s, micUnavailable: true, micError: microphoneErrorText(micRes.error) }));
        }
        syncLocalState();
      }
    },

    async applyServerVoiceModeration(
      action: 'server_mute' | 'server_unmute' | 'server_deafen' | 'server_undeafen' | 'disconnect',
      actorName = 'Bir yönetici',
      spaceId?: string | null,
    ) {
      const current = get({ subscribe });
      if (!current.isInCall || current.callMode !== 'voice_channel') return;
      if (
        spaceId !== undefined &&
        !shouldApplyServerVoiceModeration(current, get(spaceStore).channelsBySpace, spaceId)
      ) {
        return;
      }
      const roomRef = room;

      if (action === 'disconnect') {
        toastStore.warning(`${actorName} ses bağlantını kesti.`);
        await this.leaveVoice();
        return;
      }

      if (action === 'server_mute') {
        update((s) => ({ ...s, isServerMuted: true, isMuted: true, isSpeaking: false }));
        if (roomRef) {
          await roomRef.localParticipant.setMicrophoneEnabled(false).catch(() => {});
          syncLocalState();
        }
        toastStore.warning(`${actorName} seni sunucuda susturdu.`);
        return;
      }

      if (action === 'server_unmute') {
        update((s) => ({ ...s, isServerMuted: false }));
        toastStore.info(`${actorName} sunucu susturmanı kaldırdı.`);
        const latest = get({ subscribe });
        if (roomRef && latest.canSpeak && !mutedByUser && !latest.isDeafened && !latest.isServerDeafened) {
          let pttActive = false;
          try {
            pttActive = !!((await settingsApi.get()) as { pushToTalk?: boolean }).pushToTalk;
          } catch { /* defaults */ }
          if (room === roomRef && !pttActive) {
            audioOpts = await loadAudioOpts();
            if (room === roomRef) {
              const micRes = await enableMicrophoneWithFallback(roomRef, audioOpts);
              if (room === roomRef && micRes.ok) {
                update((s) => ({ ...s, micUnavailable: false, micError: null }));
                await syncMicrophoneNoiseProcessor(roomRef, currentMicSettings).catch(() => {});
                wireActiveMicHotplug(roomRef);
              }
            }
          }
        }
        if (roomRef) syncLocalState();
        return;
      }

      if (action === 'server_deafen') {
        update((s) => ({ ...s, isServerDeafened: true, isDeafened: true, isMuted: true, isSpeaking: false }));
        if (roomRef) {
          await roomRef.localParticipant.setMicrophoneEnabled(false).catch(() => {});
          applyAudioVolumesForRoom(roomRef);
          syncLocalState();
        }
        toastStore.warning(`${actorName} seni sunucuda sağırlaştırdı.`);
        return;
      }

      if (action === 'server_undeafen') {
        update((s) => ({ ...s, isServerDeafened: false, isDeafened: false }));
        if (roomRef) applyAudioVolumesForRoom(roomRef);
        toastStore.info(`${actorName} sunucu sağırlaştırmanı kaldırdı.`);
        const latest = get({ subscribe });
        if (roomRef && latest.canSpeak && !mutedByUser && !latest.isServerMuted) {
          let pttActive = false;
          try {
            pttActive = !!((await settingsApi.get()) as { pushToTalk?: boolean }).pushToTalk;
          } catch { /* defaults */ }
          if (room === roomRef && !pttActive) {
            audioOpts = await loadAudioOpts();
            if (room === roomRef) {
              const micRes = await enableMicrophoneWithFallback(roomRef, audioOpts);
              if (room === roomRef && micRes.ok) {
                update((s) => ({ ...s, micUnavailable: false, micError: null }));
                await syncMicrophoneNoiseProcessor(roomRef, currentMicSettings).catch(() => {});
                wireActiveMicHotplug(roomRef);
              }
            }
          }
        }
        if (roomRef) syncLocalState();
      }
    },

    /**
     * Tek bir kullanıcının mikrofon ses seviyesi (0..2). Deafen'dan bağımsız — sağ tık
     * menüsü ve ses karıştırıcıdan çağrılır. ScreenShareAudio sesini etkilemez.
     */
    setParticipantVolume(participantSid: string, volume: number) {
      const clamped = Math.min(2, Math.max(0, volume));
      const volKey = resolveParticipantVolKey(participantSid);
      participantVolumeMap[volKey] = clamped;
      if (volKey !== participantSid) participantVolumeMap[participantSid] = clamped;
      if (typeof window !== 'undefined') {
        try {
          localStorage.setItem(`veil_voice_vol_${volKey}`, String(clamped));
        } catch { /* ignored */ }
      }
      if (!room) return;
      let p = room.remoteParticipants.get(participantSid);
      if (!p) {
        p = Array.from(room.remoteParticipants.values()).find(
          (x) =>
            x.identity === participantSid ||
            x.sid === participantSid ||
            x.identity.replace(/^bot-/, '') === volKey
        );
      }
      if (p) {
        if (p.sid !== participantSid) {
          participantVolumeMap[p.sid] = clamped;
        }
        const isDeafened = get({ subscribe }).isDeafened;
        const effectiveVol = computeEffectiveAudioVolume(Track.Source.Microphone, volKey);
        try {
          p.setVolume(Math.min(1, effectiveVol), Track.Source.Microphone);
        } catch { /* ignored */ }
        for (const pub of p.audioTrackPublications.values()) {
          if (pub.track && pub.source !== Track.Source.ScreenShareAudio) {
            const trackKey = pub.track.sid || pub.track.mediaStreamTrack?.id || '';
            const graph = trackKey ? remoteAudioGraphs.get(trackKey) : undefined;
            if (graph) {
              graph.participantId = volKey;
              graph.gain.gain.value = isDeafened ? 0 : effectiveVol;
            }
            if (typeof document !== 'undefined' && trackKey) {
              const el = document.getElementById(`lk-audio-${trackKey}`) as HTMLAudioElement | null;
              if (el) {
                if (graph) {
                  el.muted = true;
                  el.volume = 0;
                } else {
                  el.muted = isDeafened;
                  el.volume = Math.min(1, effectiveVol);
                }
              }
            }
          }
        }
      }
    },

    /**
     * Tek bir kullanıcının paylaşılan ekran ses seviyesi (0..2).
     */
    setScreenShareVolume(participantSid: string, volume: number) {
      const clamped = Math.min(2, Math.max(0, volume));
      const volKey = resolveParticipantVolKey(participantSid);
      screenShareVolumeMap[volKey] = clamped;
      if (volKey !== participantSid) screenShareVolumeMap[participantSid] = clamped;
      if (clamped > 0) {
        screenShareLastNonZeroVolMap[volKey] = clamped;
      }
      if (typeof window !== 'undefined') {
        try {
          localStorage.setItem(`veil_screen_vol_${volKey}`, String(clamped));
        } catch { /* ignored */ }
      }
      if (!room) return;
      // Match BOTH the human participant `<userId>` and their companion `screen:<userId>`
      // publisher so the owner's stream volume slider always controls `ScreenShareAudio`.
      const matchedParticipants = Array.from(room.remoteParticipants.values()).filter(
        (x) =>
          x.sid === participantSid ||
          x.identity === participantSid ||
          normalizeVoiceParticipantId(x.identity, x.metadata) === volKey
      );
      if (matchedParticipants.length > 0) {
        const isDeafened = get({ subscribe }).isDeafened;
        const effectiveVol = computeEffectiveAudioVolume(Track.Source.ScreenShareAudio, volKey);
        for (const p of matchedParticipants) {
          if (p.sid !== participantSid) {
            screenShareVolumeMap[p.sid] = clamped;
          }
          try {
            p.setVolume(Math.min(1, effectiveVol), Track.Source.ScreenShareAudio);
          } catch { /* ignored */ }
          for (const pub of p.audioTrackPublications.values()) {
            if (pub.track && pub.source === Track.Source.ScreenShareAudio) {
              const trackKey = pub.track.sid || pub.track.mediaStreamTrack?.id || '';
              const graph = trackKey ? remoteAudioGraphs.get(trackKey) : undefined;
              if (graph) {
                graph.participantId = volKey;
                graph.gain.gain.value = isDeafened ? 0 : effectiveVol;
              }
              if (typeof document !== 'undefined' && trackKey) {
                const el = document.getElementById(`lk-audio-${trackKey}`) as HTMLAudioElement | null;
                if (el) {
                  if (graph) {
                    el.muted = true;
                    el.volume = 0;
                  } else {
                    el.muted = isDeafened;
                    el.volume = Math.min(1, effectiveVol);
                  }
                }
              }
            }
          }
        }
      }
    },

    /** Bir katılımcının paylaşılan ekran ses seviyesi (0..2; bilinmiyorsa 1). */
    getScreenShareVolume(participantSid: string): number {
      return getScreenShareVolumeInternal(participantSid);
    },

    /**
     * Yalnızca katılımcının paylaşılan ekran sesini (Track.Source.ScreenShareAudio) sustur/aç.
     * Mikrofon ses düzeyine (Track.Source.Microphone) dokunmaz. Dönen değer: true -> susturuldu.
     */
    toggleScreenShareMute(participantSid: string): boolean {
      const volKey = resolveParticipantVolKey(participantSid);
      const current = getScreenShareVolumeInternal(volKey);
      if (current > 0) {
        screenShareLastNonZeroVolMap[volKey] = current;
        this.setScreenShareVolume(participantSid, 0);
        return true;
      }
      const restored = screenShareLastNonZeroVolMap[volKey] || 1;
      this.setScreenShareVolume(participantSid, restored);
      return false;
    },

    /** Tüm katılımcıların genel ses seviyesini ayarla (0..1) — hem mikrofon hem ekran paylaşımı sesi. */
    setMasterVolume(volume: number) {
      masterVolume = Math.min(1, Math.max(0, volume));
      if (typeof window !== 'undefined') {
        try {
          localStorage.setItem(MASTER_VOL_KEY, String(masterVolume));
        } catch { /* ignored */ }
      }
      if (!room) return;
      applyAudioVolumesForRoom(room);
    },

    /** Mevcut genel çıktı ses seviyesi (0..1). */
    getMasterVolume(): number {
      return masterVolume;
    },

    /** Bir katılımcının mevcut ses seviyesi (0..2; bilinmiyorsa 1). */
    getParticipantVolume(participantSid: string): number {
      return getParticipantVolumeInternal(participantSid);
    },

    setViewerDataSaver(enabled: boolean) {
      saveViewerDataSaverPref(enabled);
      update((s) => ({ ...s, viewerDataSaver: enabled }));
    },

    setViewerVideoQuality(pref: ViewerVideoQualityPref) {
      saveViewerVideoQualityPref(pref);
      update((s) => ({ ...s, viewerVideoQuality: pref }));
    },

    async setCameraQuality(preset: CameraQualityPreset) {
      const normalized = normalizeWebcamProfile(preset);
      const prev = get({ subscribe });
      const prevSpec = WEBCAM_PROFILES[prev.cameraQuality];
      const nextSpec = WEBCAM_PROFILES[normalized];
      const nextTier = initialTierForPreset(normalized);
      saveCameraQualityPref(normalized);
      camCounters = createAdaptationCounters();
      update(s => ({ ...s, cameraQuality: normalized, activeCameraTier: nextTier }));

      const r = room;
      if (!r || !r.localParticipant?.isCameraEnabled) return;

      const pub = r.localParticipant.getTrackPublication(Track.Source.Camera);
      const msTrack = pub?.track?.mediaStreamTrack;
      const needsRepublish =
        prevSpec.simulcast !== nextSpec.simulcast ||
        prevSpec.height !== nextSpec.height ||
        prevSpec.fps !== nextSpec.fps;

      if (needsRepublish) {
        const myCamGen = ++cameraGen;
        update((s) => ({ ...s, isCameraBusy: true }));
        try {
          await dropCameraPublication(r);
          await enableCamera(undefined, { gen: myCamGen });
        } catch (err) {
          cameraWantedByUser = false;
          toastStore.error(`Kamera kalitesi güncellenemedi: ${cameraErrorText(err)}`);
        } finally {
          update((s) => ({ ...s, isCameraBusy: false }));
          if (room === r) syncLocalState();
        }
        return;
      }

      if (msTrack && 'contentHint' in msTrack) {
        try { msTrack.contentHint = nextSpec.contentHint; } catch { /* unsupported */ }
      }
      await applyCameraTierToActiveSender(r, nextTier);
    },

    async toggleCamera() {
      if (get({ subscribe }).isCameraBusy) return;
      if (!room) {
        // Never spawn an orphaned preview stream while a voice join is in flight.
        if (isJoining) return;
        const previewOn = Boolean(previewStream);
        if (!previewOn) {
          const previewStartGen = joinSeq;
          const myCamGen = ++cameraGen;
          update((st) => ({ ...st, isCameraBusy: true }));
          try {
            const s = await settingsApi.get().catch(() => null);
            if (room || isJoining || joinSeq !== previewStartGen || cameraGen !== myCamGen) return;
            const profileId = get({ subscribe }).cameraQuality;
            const constraints: MediaStreamConstraints = {
              video: buildWebcamMediaTrackConstraints(profileId, s?.videoDeviceId ?? null),
              audio: false,
            };
            let nextStream: MediaStream;
            try {
              nextStream = await navigator.mediaDevices.getUserMedia(constraints);
            } catch (err) {
              if (!s?.videoDeviceId) throw err;
              console.warn('[camera] preview deviceId failed, retrying with default camera:', err);
              nextStream = await navigator.mediaDevices.getUserMedia({
                video: buildWebcamMediaTrackConstraints(profileId, null),
                audio: false,
              });
            }
            if (room || isJoining || joinSeq !== previewStartGen || cameraGen !== myCamGen) {
              nextStream.getTracks().forEach(t => t.stop());
              return;
            }
            stopPreviewStream();
            previewStream = nextStream;
            update(st => ({ ...st, isCameraOn: true }));
          } catch (e) {
            if (!room && cameraGen === myCamGen) {
              update(st => ({ ...st, isCameraOn: false }));
              toastStore.error(`Kamera açılamadı: ${cameraErrorText(e)}`);
            }
          } finally {
            update((st) => ({ ...st, isCameraBusy: false }));
          }
        } else {
          cameraGen++;
          stopPreviewStream();
          update(s => ({ ...s, isCameraOn: false }));
        }
        return;
      }

      const targetRoom = room;
      const lp = targetRoom.localParticipant;
      const myCamGen = ++cameraGen;
      update((s) => ({ ...s, isCameraBusy: true }));
      try {
        const existingPub = typeof lp.getTrackPublication === 'function'
          ? lp.getTrackPublication(Track.Source.Camera)
          : undefined;
        const isLiveCam = Boolean(
          lp.isCameraEnabled && existingPub?.track && !existingPub.isMuted,
        );
        if (isLiveCam) {
          cameraWantedByUser = false;
          cameraEndedRetryUsed = false;
          const sid = existingPub?.trackSid;
          // True unpublish + stop (not mute) so re-enabling always picks up
          // fresh deviceId, resolution, and codec constraints.
          await dropCameraPublication(targetRoom);
          console.info('[camera] unpublished local', sid);
        } else {
          cameraWantedByUser = true;
          cameraEndedRetryUsed = false;
          await enableCamera(undefined, { gen: myCamGen });
        }
      } catch (err) {
        if (room === targetRoom && cameraGen === myCamGen) {
          cameraWantedByUser = false;
          await dropCameraPublication(targetRoom).catch(() => {});
          console.error('[camera] toggle failed:', err);
          toastStore.error(`Kamera değiştirilemedi: ${cameraErrorText(err)}`);
        }
      } finally {
        update((s) => ({ ...s, isCameraBusy: false }));
        if (room === targetRoom) syncLocalState();
      }
    },

    async startScreenShare(options?: ScreenShareOptions) {
      if (!room) return;
      const activeChannelId = get({ subscribe }).channelId;
      if (!activeChannelId) return;
      const shareRoom = room;
      const startGen = joinSeq;
      const myShareGen = ++screenShareGen;
      const nativeSource = options?.nativeSource ?? null;
      if (!nativeSource) {
        toastStore.warning('Lütfen paylaşılacak pencere veya ekranı seçin.');
        return;
      }
      ensureNativeMediaEventListeners();
      const isStale = () =>
        room !== shareRoom || joinSeq !== startGen || screenShareGen !== myShareGen;
      try {
        // Always stop any lingering native companion session unconditionally before starting.
        await stopNativeShareBounded();
        if (isStale()) return;
        if (shareRoom.localParticipant?.isScreenShareEnabled) {
          await shareRoom.localParticipant.setScreenShareEnabled(false).catch(() => {});
        }
        nativeShareActive = false;
        if (isStale()) return;

        const savedQuality = loadScreenShareQuality();
        const captureResolution =
          options?.resolutionPreset !== undefined
            ? resolutionToCapture(options.resolutionPreset)
            : options && 'resolution' in options
              ? options.resolution
              : resolutionToCapture(savedQuality.resolution);
        const rawFps = options?.frameRate ?? savedQuality.fps;
        const frameRate = (rawFps === 60 ? 60 : 30) as ScreenSharePreset['fps'];
        const includeAudio = options?.audio ?? savedQuality.audio;
        const audioMode: 'app' | 'system' | 'none' =
          nativeSource.audioMode ??
          (includeAudio ? (nativeSource.kind === 'window' ? 'app' : 'system') : 'none');

        screenCounters = createAdaptationCounters(Date.now());
        update((s) => ({
          ...s,
          activeScreenShareTier: 'high',
          selectedNativeSource: { ...nativeSource, audioMode },
        }));

        const status = await (async () => {
          nativeShareStarting = true;
          pendingKeyframeOnStart = false;
          try {
            return await nativeMediaApi.startShare({
              channelId: activeChannelId,
              sourceId: nativeSource.id,
              sourceKind: nativeSource.kind,
              sourcePid: nativeSource.pid ?? null,
              width: captureResolution?.width ?? null,
              height: captureResolution?.height ?? null,
              fps: frameRate,
              contentMode: 'motion',
              codecPref: 'auto',
              audioMode,
              estimatedUplinkKbps: null,
              e2eeKeyIndex,
            });
          } finally {
            nativeShareStarting = false;
          }
        })();

        // Room changed, user left voice, or stopScreenShare was clicked while starting (Y4).
        if (isStale()) {
          pendingKeyframeOnStart = false;
          await nativeMediaApi.stopShare().catch(() => {});
          if (screenShareGen === myShareGen) nativeShareActive = false;
          return;
        }

        nativeShareActive = true;
        updateNativeShareStats(status);
        update((s) => ({
          ...s,
          isScreenSharing: true,
          nativeShareStatus: status,
          selectedNativeSource: { ...nativeSource, audioMode },
        }));
        if (pendingKeyframeOnStart) {
          pendingKeyframeOnStart = false;
          void nativeMediaApi.requestKeyframe().catch(() => {});
        }
        syncLocalState();
        playSfx('streamStart');
      } catch (err) {
        if (screenShareGen === myShareGen) {
          nativeShareActive = false;
          nativeShareStarting = false;
          pendingKeyframeOnStart = false;
        }
        await nativeMediaApi.stopShare().catch(() => {});
        if (!isStale()) {
          updateNativeShareStats(null);
          update((s) => ({
            ...s,
            isScreenSharing: Boolean(room?.localParticipant?.isScreenShareEnabled),
            nativeShareStatus: null,
            selectedNativeSource: null,
          }));
          toastStore.error(humanizeMediaError(err, 'screen'));
          syncLocalState();
        }
      }
    },

    /** Live-apply a new quality preset while sharing (coalesced for rapid popover clicks — Y8). */
    async applyScreenShareQuality(quality: ScreenSharePreset) {
      saveScreenShareQuality(quality);
      screenCounters = createAdaptationCounters(Date.now());
      update((s) => ({ ...s, activeScreenShareTier: 'high' }));
      if (!room) return;
      if (nativeShareActive) {
        const mySeq = ++screenQualityUpdateSeq;
        pendingScreenQuality = quality;
        if (screenQualityDrainPromise) {
          await screenQualityDrainPromise;
          return;
        }
        const drain = (async () => {
          nativeShareUpdating = true;
          try {
            while (pendingScreenQuality && nativeShareActive) {
              const target = pendingScreenQuality;
              const reqSeq = screenQualityUpdateSeq;
              pendingScreenQuality = null;
              const res = resolutionToCapture(target.resolution);
              const fps = target.fps === 60 ? 60 : 30;
              try {
                const ns = await nativeMediaApi.updateShareSettings({
                  width: res?.width ?? null,
                  height: res?.height ?? null,
                  fps,
                  audioEnabled: target.audio,
                });
                if (nativeShareActive && reqSeq === screenQualityUpdateSeq) {
                  updateNativeShareStats(ns);
                  update((s) => ({
                    ...s,
                    nativeShareStatus: ns,
                    selectedNativeSource: s.selectedNativeSource
                      ? {
                          ...s.selectedNativeSource,
                          audioMode: target.audio
                            ? s.selectedNativeSource.kind === 'window'
                              ? 'app'
                              : 'system'
                            : 'none',
                        }
                      : null,
                  }));
                }
              } catch (err) {
                if (reqSeq === mySeq || reqSeq === screenQualityUpdateSeq) {
                  toastStore.error(humanizeMediaError(err, 'screen'));
                }
              }
            }
          } finally {
            nativeShareUpdating = false;
          }
        })();
        screenQualityDrainPromise = drain;
        try {
          await drain;
        } finally {
          if (screenQualityDrainPromise === drain) screenQualityDrainPromise = null;
        }
        return;
      }
      const pub = room.localParticipant.getTrackPublication(Track.Source.ScreenShare);
      const ms = pub?.videoTrack?.mediaStreamTrack;
      if (ms) {
        const res = resolutionToCapture(quality.resolution);
        try {
          await ms.applyConstraints({
            ...(res ? { width: res.width, height: res.height } : {}),
            frameRate: quality.fps,
          });
        } catch { /* keep the current capture if the browser refuses */ }
        if ('contentHint' in ms) {
          try {
            ms.contentHint = effectiveContentHint(quality);
          } catch { /* unsupported */ }
        }
        await applyScreenShareTierToActiveSender(room, 'high', quality);
        syncLocalState();
      }
      if (quality.audio) {
        await setScreenAudioSenderBitrate(room, screenShareAudioBitrateForTier('high'));
      }
    },

    async stopScreenShare() {
      const hadNative = nativeShareActive || nativeShareStarting;
      const activeRoom = room;
      screenShareGen++;
      nativeShareActive = false;
      nativeShareStarting = false;
      pendingKeyframeOnStart = false;
      nativeShareUpdating = false;
      pendingScreenQuality = null;
      updateNativeShareStats(null);
      // Optimistically clear UI immediately so a slow/stalled IPC never locks the Stop button.
      update((s) => ({
        ...s,
        isScreenSharing: false,
        nativeShareStatus: null,
        selectedNativeSource: null,
      }));
      try {
        // Layer C + A in parallel: notify viewers immediately over the main room data channel
        // while Rust unpublishes all tracks and closes the companion LiveKit room.
        await Promise.all([
          broadcastScreenStopped(activeRoom),
          stopNativeShareBounded(),
        ]);
        if (room?.localParticipant?.isScreenShareEnabled) {
          await room.localParticipant.setScreenShareEnabled(false);
          // Safety net: ensure ScreenShareAudio is unpublished even if the video track already ended
          const audioPub = room.localParticipant.getTrackPublication(Track.Source.ScreenShareAudio);
          if (audioPub?.track) {
            await room.localParticipant.unpublishTrack(audioPub.track).catch(() => {});
          }
        }
        if (room) syncLocalState();
        if (hadNative || room) {
          playSfx('streamStop');
        }
      } catch (err) {
        toastStore.error(humanizeError(err, 'Ekran paylaşımı durdurulamadı.'));
        if (room) syncLocalState();
      }
    },

    async switchActiveDevice(
      kind: 'audioinput' | 'audiooutput' | 'videoinput',
      deviceId: string | null,
    ): Promise<boolean> {
      return await switchActiveDeviceInternal(kind, deviceId);
    },

    /**
     * Reload noise suppression, AEC, and Post-NS AGC settings and apply them
     * live to the active microphone track without disconnecting the call.
     */
    async applyAudioProcessingSettings() {
      // Re-read settings first so quick-dock toggles take effect immediately.
      const fresh = await settingsApi.get().catch(() => currentMicSettings);
      currentMicSettings = fresh;
      audioOpts = await loadAudioOpts();
      update((st) => ({ ...st, activeNoiseSuppression: resolveNoiseSuppressionMode(fresh) }));
      await syncMicrophoneNoiseProcessor(room, currentMicSettings);
    },

    /**
     * Rotate the media key when the voice channel's MLS epoch advances (e.g. a
     * new member joins mid-call, a Welcome/Commit lands, or the app receives an
     * `mls:commit` / `mls:welcome` / `mls:session-updated` event).
     *
     * The new call key is installed at a *new* key index. Keeping the previous
     * epoch key at its old index is what lets receivers decrypt frames that were
     * already in flight, instead of the hard cut that caused one-way/silent audio.
     */
    async refreshE2eeKey(channelId: string) {
      const current = get({ subscribe });
      const r = room;
      const provider = activeKeyProvider;
      if (!r || !provider || !current.isInCall || current.channelId !== channelId) {
        return;
      }
      // Epoch events can arrive in bursts (welcome + commit + session-updated).
      // Only the newest refresh may install a key, so an older/slower response
      // can never roll the sender back to a previous epoch index.
      const refreshSeq = ++e2eeRefreshSeq;
      const superseded = () =>
        refreshSeq !== e2eeRefreshSeq || room !== r || activeKeyProvider !== provider;
      const delays = [0, 600, 1500];
      let lastErr: unknown = null;
      for (let attempt = 0; attempt < delays.length; attempt++) {
        if (delays[attempt] > 0) {
          await new Promise((res) => setTimeout(res, delays[attempt]));
          if (superseded()) return;
        }
        try {
          const status = await mlsApi.channelStatus(channelId).catch(() => null);
          if (superseded()) return;
          const epoch =
            status && Number.isFinite(status.epoch) ? Math.max(0, Math.trunc(status.epoch)) : null;

          const nextKey = await mlsApi.callKey(channelId);
          if (!nextKey) {
            throw new Error('Boş E2EE arama anahtarı döndü.');
          }
          if (superseded()) return;
          if (nextKey === e2eeKeyFingerprint && (epoch === null || epoch <= e2eeKeyIndex)) {
            const ok = await ensureRoomE2ee(r);
            if (!ok) throw new Error('E2EE room arm check failed');
            return;
          }
          const nextKeyIndex = Math.max(e2eeKeyIndex + 1, epoch ?? 0);
          await provider.setKey(base64ToBytes(nextKey), nextKeyIndex);
          if (superseded()) return;
          e2eeKeyIndex = nextKeyIndex;
          e2eeKeyFingerprint = nextKey;
          if (nativeShareActive) {
            await nativeMediaApi.updateE2eeKey(nextKey, nextKeyIndex);
            if (superseded()) return;
          }
          const ok = await ensureRoomE2ee(r);
          if (!ok) throw new Error('E2EE room arm check failed');
          return;
        } catch (err) {
          lastErr = err;
          if (superseded()) return;
        }
      }
      console.error('MLS voice E2EE key rotation failed after retries — disconnecting', lastErr);
      toastStore.error('Uçtan uca şifreleme (E2EE) anahtarı yenilenemediği için arama sonlandırıldı.');
      const active = room;
      const worker = activeE2eeWorker;
      room = null;
      activeE2eeWorker = null;
      activeKeyProvider = null;
      resetState();
      void nativeMediaApi.stopShare().catch(() => {});
      await disposeRoomSession(active, worker);
      await invoke('leave_voice_channel').catch(() => {});
    },

    setRemoteDeafened(userId: string, deafened: boolean) {
      if (!userId) return;
      const prev = remoteDeafenedByUserId.get(userId) ?? false;
      if (deafened) {
        remoteDeafenedByUserId.set(userId, true);
      } else {
        remoteDeafenedByUserId.delete(userId);
      }
      if (room && prev !== deafened) {
        updateParticipants();
      }
    },

    /** Request or keep alive the sharer's on-demand `screen-low` spatial layer. */
    async requestScreenLowLayer(targetOwnerId: string, profile: LowLayerProfile): Promise<boolean> {
      if (!targetOwnerId) return false;
      return await sendRoomDataInternal({
        type: 'screen_low_layer',
        action: 'request',
        targetOwnerId,
        profile,
      });
    },

    /** Release the viewer's demand for the sharer's `screen-low` spatial layer. */
    async releaseScreenLowLayer(targetOwnerId: string): Promise<boolean> {
      if (!targetOwnerId) return false;
      return await sendRoomDataInternal({
        type: 'screen_low_layer',
        action: 'release',
        targetOwnerId,
      });
    },

    /** Ask a native companion sharer to emit an immediate forced IDR keyframe. */
    async requestScreenKeyframe(targetOwnerId: string): Promise<boolean> {
      if (!targetOwnerId) return false;
      return await sendRoomDataInternal({
        type: 'screen_keyframe_req',
        targetOwnerId,
      });
    },
  };

  function updateParticipants() {
    if (!room) return;
    const allRemotes = Array.from(room.remoteParticipants.values());
    const activeCompanionSharerOwners = new Set<string>();
    for (const p of allRemotes) {
      if (!isScreenPublisherIdentity(p.identity)) continue;
      const ownerId = screenPublisherOwnerId(p.identity, p.metadata);
      if (!ownerId) continue;
      let hasActiveScreenTrack = false;
      if (p.videoTrackPublications) {
        for (const pub of p.videoTrackPublications.values()) {
          if (
            isLiveScreenVideoPublication(pub) &&
            !isScreenPublicationSuppressedInternal(ownerId, pub.trackSid)
          ) {
            hasActiveScreenTrack = true;
            break;
          }
        }
      }
      if (hasActiveScreenTrack) {
        activeCompanionSharerOwners.add(ownerId);
      }
    }

    const parts: ParticipantInfo[] = allRemotes
      .filter((p) => !isScreenPublisherIdentity(p.identity))
      .map(p => {
        let avatarHash: string | null = null;
        let isBot = p.identity?.startsWith('bot-') ?? false;
        let metaDeafened = false;
        try {
          if (p.metadata) {
            const meta = JSON.parse(p.metadata);
            avatarHash = meta.avatarHash || meta.avatar_hash || null;
            if (meta.isBot === true || meta.is_bot === true) isBot = true;
            if (meta.isDeafened === true || meta.is_deafened === true) metaDeafened = true;
          }
        } catch { /* ignore */ }
        const userId = p.identity ? p.identity.replace(/^bot-/, '') : p.sid;
        return {
          id: p.sid,
          userId,
          name: p.name ?? p.identity,
          avatarHash,
          isMuted: !p.isMicrophoneEnabled,
          isDeafened: remoteDeafenedByUserId.get(userId) ?? metaDeafened,
          isSpeaking: p.isSpeaking,
          isVideoOn: p.isCameraEnabled,
          isScreenSharing: Boolean(
            activeCompanionSharerOwners.has(userId) ||
            (p.isScreenShareEnabled && !isScreenPublicationSuppressedInternal(userId))
          ),
          isBot,
        };
      });
    update(s => ({ ...s, participants: parts }));
  }
}

function base64ToBytes(b64: string): Uint8Array {
  const bin = atob(b64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  return bytes;
}

export const mediaStore = createMediaStore();

registerMediaStoreBridge(mediaStore);
registerSessionCleanup('media', () => {
  void mediaStore.leaveVoice().catch(() => {});
});
