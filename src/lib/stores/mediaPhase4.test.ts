import { beforeEach, describe, expect, it, vi } from 'vitest';
import { get } from 'svelte/store';

const mocks = vi.hoisted(() => {
  let joinVoiceResolver: ((val: unknown) => void) | null = null;
  const invoke = vi.fn((cmd: string, _args?: unknown) => {
    if (cmd === 'join_voice_channel') {
      return new Promise((resolve) => {
        joinVoiceResolver = resolve;
      });
    }
    return Promise.resolve(undefined);
  });

  const createdScreenTracks: Array<{
    source: string;
    kind: string;
    stop: ReturnType<typeof vi.fn>;
    mediaStreamTrack: {
      stop: ReturnType<typeof vi.fn>;
      contentHint: string;
      onended: (() => void) | null;
      getSettings: () => Record<string, unknown>;
    };
  }> = [];

  let screenTracksResolver: ((tracks: typeof createdScreenTracks) => void) | null = null;
  let nativeStartShareResolver: ((status: unknown) => void) | null = null;
  const nativeMediaApi = {
    probeCapabilities: vi.fn(async () => null),
    listSources: vi.fn(async () => ({ monitors: [], windows: [], wgc_supported: true, process_loopback_supported: true })),
    releasePreviewResources: vi.fn(async () => undefined),
    startShare: vi.fn(
      () =>
        new Promise((resolve) => {
          nativeStartShareResolver = resolve;
        }),
    ),
    stopShare: vi.fn(async () => undefined),
    updateShareSettings: vi.fn(async (_input?: { width?: number | null; height?: number | null; fps: number; audioEnabled: boolean }) => ({
      active: true,
      channelId: 'ch-live-upd' as string | null,
      sourceId: 'monitor:1' as string | null,
      codec: 'h264' as string | null,
      encoderName: 'Intel HW H264' as string | null,
      zeroCopyD3d11: true,
      audioBackend: 'process_loopback_system_no_self' as string | null,
      width: 2560,
      height: 1440,
      fps: 60,
      bitrateKbps: 10000,
      framesEncoded: 10,
      keyframesSent: 2,
      e2eeEpoch: 1,
    })),
    requestKeyframe: vi.fn(async () => undefined),
    updateE2eeKey: vi.fn(async () => undefined),
    setSecondaryLayer: vi.fn(async () => ({
      active: true,
      channelId: null,
      sourceId: null,
      codec: 'av1',
      encoderName: 'Intel HW AV1',
      zeroCopyD3d11: true,
      audioBackend: null,
      width: 1920,
      height: 1080,
      fps: 60,
      bitrateKbps: 6000,
      framesEncoded: 1,
      keyframesSent: 1,
      e2eeEpoch: 0,
      secondaryActive: false,
      secondaryWidth: 0,
      secondaryHeight: 0,
      secondaryFps: 0,
    })),
    getShareStatus: vi.fn(async () => ({
      active: false,
      channelId: null,
      sourceId: null,
      codec: null,
      encoderName: null,
      zeroCopyD3d11: false,
      audioBackend: null,
      width: 0,
      height: 0,
      fps: 0,
      bitrateKbps: 0,
      framesEncoded: 0,
      keyframesSent: 0,
      e2eeEpoch: 0,
    })),
  };
  let failNextConnect = false;
  let lastMockRoom: MockRoom | null = null;
  const roomHandlers = new Map<string, Array<(...args: unknown[]) => void>>();

  class MockRoom {
    state = 'disconnected';
    name = 'mock-room';
    remoteParticipants = new Map();
    localParticipant = {
      sid: 'local-sid',
      identity: 'me-1',
      name: 'Me',
      isMicrophoneEnabled: false,
      isCameraEnabled: false,
      isScreenShareEnabled: false,
      isE2EEEnabled: true,
      audioTrackPublications: new Map(),
      videoTrackPublications: new Map(),
      trackPublications: new Map(),
      getTrackPublication: vi.fn(() => undefined),
      setMicrophoneEnabled: vi.fn(async () => undefined),
      setCameraEnabled: vi.fn(async () => undefined),
      setScreenShareEnabled: vi.fn(async () => undefined),
      createScreenTracks: vi.fn(
        () =>
          new Promise((resolve) => {
            screenTracksResolver = resolve;
          }),
      ),
      publishTrack: vi.fn(async () => undefined),
      unpublishTrack: vi.fn(async () => undefined),
      publishData: vi.fn(async (_bytes: Uint8Array, _opts?: { reliable?: boolean }) => undefined),
    };
    on = vi.fn((ev: string, fn: (...args: unknown[]) => void) => {
      const list = roomHandlers.get(ev) ?? [];
      list.push(fn);
      roomHandlers.set(ev, list);
    });
    off = vi.fn((ev: string, fn: (...args: unknown[]) => void) => {
      const list = roomHandlers.get(ev) ?? [];
      roomHandlers.set(ev, list.filter((x) => x !== fn));
    });
    removeAllListeners = vi.fn(() => {
      roomHandlers.clear();
    });
    connect = vi.fn(async () => {
      if (failNextConnect) {
        failNextConnect = false;
        throw new Error('livekit handshake failed');
      }
      this.state = 'connected';
    });
    disconnect = vi.fn(async () => {
      this.state = 'disconnected';
    });
    startAudio = vi.fn(async () => undefined);
    setE2EEEnabled = vi.fn(async () => undefined);
    constructor() {
      lastMockRoom = this;
      roomHandlers.clear();
    }
  }

  class MockWorker {
    terminate = vi.fn();
    postMessage = vi.fn();
  }

  class MockKeyProvider {
    setKey = vi.fn(async () => undefined);
    onSetEncryptionKey = vi.fn();
    getOptions = vi.fn(() => ({ ratchetWindowSize: 2, failureTolerance: -1 }));
  }

  const playSound = vi.fn();
  const mlsCallKey = vi.fn(async () => 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=');
  const mlsChannelStatus = vi.fn(async () => ({ epoch: 1 }));

  return {
    invoke,
    MockRoom,
    MockWorker,
    MockKeyProvider,
    createdScreenTracks,
    nativeMediaApi,
    playSound,
    mlsCallKey,
    mlsChannelStatus,
    getLastRoom: () => lastMockRoom,
    emitRoom(ev: string, ...args: unknown[]) {
      const list = roomHandlers.get(ev) ?? [];
      for (const fn of list) fn(...args);
    },
    resolveJoinVoice(val: unknown) {
      const r = joinVoiceResolver;
      joinVoiceResolver = null;
      r?.(val);
    },
    resolveScreenTracks(tracks: typeof createdScreenTracks) {
      const r = screenTracksResolver;
      screenTracksResolver = null;
      r?.(tracks);
    },
    resolveNativeStartShare(status: unknown) {
      const r = nativeStartShareResolver;
      nativeStartShareResolver = null;
      r?.(status);
    },
    failNextConnectOnce() {
      failNextConnect = true;
    },
  };
});

vi.mock('@tauri-apps/api/core', () => ({ invoke: mocks.invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('livekit-client', () => ({
  Room: mocks.MockRoom,
  RoomEvent: {
    Connected: 'connected',
    Reconnecting: 'reconnecting',
    Reconnected: 'reconnected',
    Disconnected: 'disconnected',
    ConnectionStateChanged: 'connectionStateChanged',
    ConnectionQualityChanged: 'connectionQualityChanged',
    ParticipantConnected: 'participantConnected',
    ParticipantDisconnected: 'participantDisconnected',
    ParticipantMetadataChanged: 'participantMetadataChanged',
    TrackPublished: 'trackPublished',
    TrackUnpublished: 'trackUnpublished',
    TrackSubscribed: 'trackSubscribed',
    TrackUnsubscribed: 'trackUnsubscribed',
    TrackMuted: 'trackMuted',
    TrackUnmuted: 'trackUnmuted',
    LocalTrackPublished: 'localTrackPublished',
    LocalTrackUnpublished: 'localTrackUnpublished',
    ActiveSpeakersChanged: 'activeSpeakersChanged',
    DataReceived: 'dataReceived',
    ParticipantEncryptionStatusChanged: 'participantEncryptionStatusChanged',
    EncryptionError: 'encryptionError',
  },
  Track: {
    Kind: { Audio: 'audio', Video: 'video' },
    Source: {
      Microphone: 'microphone',
      Camera: 'camera',
      ScreenShare: 'screen_share',
      ScreenShareAudio: 'screen_share_audio',
    },
  },
  ParticipantEvent: {
    IsSpeakingChanged: 'isSpeakingChanged',
  },
  VideoPreset: class {
    constructor(
      public width: number,
      public height: number,
      public maxBitrate: number,
      public maxFps?: number,
    ) {}
  },
  VideoPresets: {
    h720: { resolution: { width: 1280, height: 720, frameRate: 30 } },
  },
  AudioPresets: {
    musicHighQualityStereo: { maxBitrate: 128_000 },
  },
  ConnectionQuality: {
    Excellent: 'excellent',
    Good: 'good',
    Poor: 'poor',
    Lost: 'lost',
    Unknown: 'unknown',
  },
  VideoQuality: { LOW: 0, MEDIUM: 1, HIGH: 2 },
  ExternalE2EEKeyProvider: mocks.MockKeyProvider,
}));
vi.mock('livekit-client/e2ee-worker?worker', () => ({
  default: mocks.MockWorker,
}));
vi.mock('$lib/api/tauri', () => ({
  settingsApi: {
    get: vi.fn(async () => ({
      audioInputDeviceId: null,
      audioOutputDeviceId: null,
      videoDeviceId: null,
      noiseSuppression: 'off',
      echoCancellation: true,
      autoGainControl: true,
      pushToTalk: true,
    })),
  },
  mlsApi: {
    callKey: mocks.mlsCallKey,
    channelStatus: mocks.mlsChannelStatus,
  },
  nativeMediaApi: mocks.nativeMediaApi,
}));
vi.mock('$lib/utils/soundEngine', () => ({
  playSound: mocks.playSound,
  stopSound: vi.fn(),
  startRing: vi.fn(),
  stopRing: vi.fn(),
  unlockAudioEngine: vi.fn(),
}));
vi.mock('$lib/utils/noiseSuppression', () => ({
  createNoiseSuppressionProcessor: vi.fn(async () => null),
  destroyNoiseSuppressionProcessor: vi.fn(async () => undefined),
  resolveNoiseSuppressionMode: vi.fn(() => 'off'),
}));

import { mediaStore } from './media';
import { getRegisteredSessionCleanupKeys, runSessionCleanup } from './sessionCleanup';
import {
  detachVideoElementImmediately,
  flushTrackDetachNow,
  getPendingTrackDetachCount,
  scheduleTrackDetach,
} from '$lib/utils/videoTrackHandoff';

describe('Phase 4 — P1-6 LiveKit cancellation & hardware track cleanup', () => {
  beforeEach(async () => {
    vi.clearAllMocks();
    await mediaStore.leaveVoice();
    mocks.invoke.mockClear();
  });

  it('registers media cleanup hook with sessionCleanup so sign-out leaves voice', async () => {
    expect(getRegisteredSessionCleanupKeys()).toContain('media');
    runSessionCleanup();
    await new Promise((r) => setTimeout(r, 0));
    expect(mocks.invoke).toHaveBeenCalledWith('leave_voice_channel');
  });

  it('sends compensating leave_voice_channel when joinVoice is cancelled after backend join', async () => {
    const joinPromise = mediaStore.joinVoice('ch-race-1');
    // User leaves before `join_voice_channel` finishes
    const leavePromise = mediaStore.leaveVoice();
    await leavePromise;

    mocks.invoke.mockClear();
    mocks.resolveJoinVoice({
      token: 'tok',
      url: 'wss://lk.test',
      roomName: 'ch-race-1',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 0,
    });

    const joined = await joinPromise;
    expect(joined).toBe(false);
    expect(get(mediaStore).isInCall).toBe(false);
    expect(mediaStore.getRoom()).toBeNull();
    expect(mocks.invoke).toHaveBeenCalledWith('leave_voice_channel');
  });

  it('stops native share immediately when room changes during nativeMediaApi.startShare await', async () => {
    const joinPromise = mediaStore.joinVoice('ch-screen-1');
    mocks.resolveJoinVoice({
      token: 'tok',
      url: 'wss://lk.test',
      roomName: 'ch-screen-1',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 0,
    });
    expect(await joinPromise).toBe(true);

    const sharePromise = mediaStore.startScreenShare({
      audio: true,
      nativeSource: {
        id: 'window:100',
        kind: 'window',
        title: 'Game',
        processName: 'game.exe',
        pid: 1234,
        width: 1920,
        height: 1080,
        audioMode: 'app',
      },
    });
    await new Promise((r) => setTimeout(r, 0));
    expect(mocks.getLastRoom()?.localParticipant.createScreenTracks).not.toHaveBeenCalled();

    await mediaStore.leaveVoice();
    mocks.resolveNativeStartShare({
      active: true,
      channelId: 'ch-screen-1',
      sourceId: 'window:100',
      codec: 'av1',
      encoderName: 'Intel HW AV1',
      zeroCopyD3d11: true,
      audioBackend: 'wasapi-process-loopback',
      width: 1920,
      height: 1080,
      fps: 60,
      bitrateKbps: 6000,
      framesEncoded: 1,
      keyframesSent: 1,
      e2eeEpoch: 0,
    });
    await sharePromise;

    expect(mocks.nativeMediaApi.stopShare).toHaveBeenCalled();
    expect(get(mediaStore).isScreenSharing).toBe(false);
    expect(get(mediaStore).nativeShareStatus).toBeNull();
  });

  it('blocks self-subscription on own companion screen:<ownUserId> audio and video tracks', async () => {
    const joinPromise = mediaStore.joinVoice('ch-self-sub');
    mocks.resolveJoinVoice({
      token: 'tok',
      url: 'wss://lk.test',
      roomName: 'ch-self-sub',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 0,
    });
    expect(await joinPromise).toBe(true);
    mocks.playSound.mockClear();

    const videoPub = { kind: 'video', source: 'screen_share', isMuted: false, isSubscribed: true, setSubscribed: vi.fn() };
    const audioPub = { kind: 'audio', source: 'screen_share_audio', isMuted: false, isSubscribed: true, setSubscribed: vi.fn() };
    const ownCompanion = {
      sid: 'sid-screen-me',
      identity: 'screen:me-1',
      name: 'Me',
      metadata: JSON.stringify({ kind: 'screen_publisher', owner_user_id: 'me-1' }),
      isMicrophoneEnabled: false,
      isCameraEnabled: false,
      isScreenShareEnabled: true,
      isSpeaking: false,
      videoTrackPublications: new Map([['v1', videoPub]]),
      audioTrackPublications: new Map([['a1', audioPub]]),
      on: vi.fn(),
      off: vi.fn(),
    };

    mocks.getLastRoom()?.remoteParticipants.set('screen:me-1', ownCompanion);
    mocks.emitRoom('participantConnected', ownCompanion);
    expect(videoPub.setSubscribed).toHaveBeenCalledWith(false);
    expect(audioPub.setSubscribed).toHaveBeenCalledWith(false);
    expect(mocks.playSound).not.toHaveBeenCalled();

    // TrackPublished for a new track on own companion is also unsubscribed immediately.
    const lateAudioPub = { kind: 'audio', source: 'screen_share_audio', isMuted: false, isSubscribed: true, setSubscribed: vi.fn() };
    mocks.emitRoom('trackPublished', lateAudioPub, ownCompanion);
    expect(lateAudioPub.setSubscribed).toHaveBeenCalledWith(false);

    // Companion never appears in participants list.
    expect(get(mediaStore).participants).toHaveLength(0);
  });

  it('merges remote screen:<userId> silently into owner state and routes ScreenShareAudio volume', async () => {
    const joinPromise = mediaStore.joinVoice('ch-merge');
    mocks.resolveJoinVoice({
      token: 'tok',
      url: 'wss://lk.test',
      roomName: 'ch-merge',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 0,
    });
    expect(await joinPromise).toBe(true);

    const human = {
      sid: 'sid-u2',
      identity: 'user-2',
      name: 'Ayse',
      metadata: '{}',
      isMicrophoneEnabled: true,
      isCameraEnabled: false,
      isScreenShareEnabled: false,
      isSpeaking: false,
      videoTrackPublications: new Map(),
      audioTrackPublications: new Map(),
      setVolume: vi.fn(),
      on: vi.fn(),
      off: vi.fn(),
    };
    const companion = {
      sid: 'sid-screen-u2',
      identity: 'screen:user-2',
      name: 'Ayse',
      metadata: JSON.stringify({ kind: 'screen_publisher', owner_user_id: 'user-2' }),
      isMicrophoneEnabled: false,
      isCameraEnabled: false,
      isScreenShareEnabled: true,
      isSpeaking: false,
      videoTrackPublications: new Map([
        ['vs1', { kind: 'video', source: 'screen_share', isMuted: false, isSubscribed: true, setSubscribed: vi.fn() }],
      ]),
      audioTrackPublications: new Map([
        ['as1', { kind: 'audio', source: 'screen_share_audio', isMuted: false, isSubscribed: true, track: null }],
      ]),
      setVolume: vi.fn(),
      on: vi.fn(),
      off: vi.fn(),
    };

    const r = mocks.getLastRoom()!;
    r.remoteParticipants.set('user-2', human);
    mocks.emitRoom('participantConnected', human);
    mocks.playSound.mockClear();

    r.remoteParticipants.set('screen:user-2', companion);
    mocks.emitRoom('participantConnected', companion);
    expect(mocks.playSound).not.toHaveBeenCalled();

    const parts = get(mediaStore).participants;
    expect(parts).toHaveLength(1);
    expect(parts[0].userId).toBe('user-2');
    expect(parts[0].isScreenSharing).toBe(true);

    // Owner volume slider controls companion ScreenShareAudio!
    mediaStore.setScreenShareVolume('user-2', 0.4);
    expect(companion.setVolume).toHaveBeenCalledWith(0.4, 'screen_share_audio');

    // Companion disconnect is silent and clears owner's isScreenSharing flag.
    r.remoteParticipants.delete('screen:user-2');
    mocks.emitRoom('participantDisconnected', companion);
    expect(mocks.playSound).not.toHaveBeenCalled();
    expect(get(mediaStore).participants[0].isScreenSharing).toBe(false);
  });

  it('rotates native share E2EE key live on MLS epoch advance without stopping share', async () => {
    const joinPromise = mediaStore.joinVoice('ch-e2ee-rot');
    mocks.resolveJoinVoice({
      token: 'tok',
      url: 'wss://lk.test',
      roomName: 'ch-e2ee-rot',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 1,
    });
    expect(await joinPromise).toBe(true);

    const sharePromise = mediaStore.startScreenShare({
      audio: false,
      nativeSource: {
        id: 'monitor:1',
        kind: 'monitor',
        title: 'Primary Display',
        processName: null,
        pid: null,
        width: 1920,
        height: 1080,
        audioMode: 'none',
      },
    });
    await new Promise((r) => setTimeout(r, 0));
    mocks.resolveNativeStartShare({
      active: true,
      channelId: 'ch-e2ee-rot',
      sourceId: 'monitor:1',
      codec: 'av1',
      encoderName: 'Intel HW AV1',
      zeroCopyD3d11: true,
      audioBackend: null,
      width: 1920,
      height: 1080,
      fps: 60,
      bitrateKbps: 6000,
      framesEncoded: 1,
      keyframesSent: 1,
      e2eeEpoch: 1,
    });
    await sharePromise;
    mocks.nativeMediaApi.stopShare.mockClear();

    const nextKey = 'BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=';
    mocks.mlsChannelStatus.mockResolvedValueOnce({ epoch: 2 });
    mocks.mlsCallKey.mockResolvedValueOnce(nextKey);

    await mediaStore.refreshE2eeKey('ch-e2ee-rot');
    expect(mocks.nativeMediaApi.updateE2eeKey).toHaveBeenCalledWith(nextKey, 2);
    expect(mocks.nativeMediaApi.stopShare).not.toHaveBeenCalled();
  });

  it('sets playoutDelayHint strictly on remote video receiver in TrackSubscribed', async () => {
    const joinPromise = mediaStore.joinVoice('ch-playout');
    mocks.resolveJoinVoice({
      token: 'tok',
      url: 'wss://lk.test',
      roomName: 'ch-playout',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 0,
    });
    expect(await joinPromise).toBe(true);

    const remote = {
      sid: 'sid-u3',
      identity: 'screen:user-3',
      metadata: JSON.stringify({ kind: 'screen_publisher', owner_user_id: 'user-3' }),
    };
    const videoReceiver: { playoutDelayHint?: number } = {};
    const audioReceiver: { playoutDelayHint?: number } = {};

    mocks.emitRoom(
      'trackSubscribed',
      { kind: 'video', source: 'screen_share', sid: 'tv1', receiver: videoReceiver },
      { kind: 'video', source: 'screen_share' },
      remote,
    );
    mocks.emitRoom(
      'trackSubscribed',
      { kind: 'audio', source: 'screen_share_audio', sid: 'ta1', receiver: audioReceiver, detach: () => [], attachedElements: [] },
      { kind: 'audio', source: 'screen_share_audio' },
      remote,
    );

    expect(videoReceiver.playoutDelayHint).toBe(0.1);
    expect(audioReceiver.playoutDelayHint).toBeUndefined();
  });

  it('never auto-subscribes healthy viewers to on-demand screen-low track', async () => {
    const joinPromise = mediaStore.joinVoice('ch-low-guard');
    mocks.resolveJoinVoice({
      token: 'tok',
      url: 'wss://lk.test',
      roomName: 'ch-low-guard',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 0,
    });
    expect(await joinPromise).toBe(true);

    const lowPub = {
      kind: 'video',
      source: 'screen_share',
      trackName: 'screen-low',
      isMuted: false,
      isSubscribed: false,
      setSubscribed: vi.fn(),
    };
    const remoteCompanion = {
      sid: 'sid-screen-u9',
      identity: 'screen:user-9',
      metadata: JSON.stringify({ kind: 'screen_publisher', owner_user_id: 'user-9' }),
    };

    mocks.emitRoom('trackPublished', lowPub, remoteCompanion);
    expect(lowPub.setSubscribed).toHaveBeenCalledWith(false);
  });

  it('activates secondary layer on DataReceived request and disables on release/disconnect', async () => {
    const joinPromise = mediaStore.joinVoice('ch-sec-sig');
    mocks.resolveJoinVoice({
      token: 'tok',
      url: 'wss://lk.test',
      roomName: 'ch-sec-sig',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 1,
    });
    expect(await joinPromise).toBe(true);

    const sharePromise = mediaStore.startScreenShare({
      audio: false,
      nativeSource: {
        id: 'monitor:1',
        kind: 'monitor',
        title: 'Primary',
        processName: null,
        pid: null,
        width: 1920,
        height: 1080,
        audioMode: 'none',
      },
    });
    await new Promise((r) => setTimeout(r, 0));
    mocks.resolveNativeStartShare({
      active: true,
      channelId: 'ch-sec-sig',
      sourceId: 'monitor:1',
      codec: 'av1',
      encoderName: 'Intel HW AV1',
      zeroCopyD3d11: true,
      audioBackend: null,
      width: 1920,
      height: 1080,
      fps: 60,
      bitrateKbps: 6000,
      framesEncoded: 1,
      keyframesSent: 1,
      e2eeEpoch: 1,
      secondaryActive: false,
      secondaryWidth: 0,
      secondaryHeight: 0,
      secondaryFps: 0,
    });
    await sharePromise;
    mocks.nativeMediaApi.setSecondaryLayer.mockClear();

    const viewer = {
      sid: 'sid-v1',
      identity: 'viewer-1',
      metadata: '{}',
      audioTrackPublications: new Map(),
      videoTrackPublications: new Map(),
      on: vi.fn(),
      off: vi.fn(),
    };
    const enc = (obj: unknown) => new TextEncoder().encode(JSON.stringify(obj));

    mocks.emitRoom(
      'dataReceived',
      enc({ type: 'screen_low_layer', action: 'request', targetOwnerId: 'me-1', profile: '480p30' }),
      viewer,
    );
    expect(mocks.nativeMediaApi.setSecondaryLayer).toHaveBeenCalledWith({
      enabled: true,
      maxHeight: 480,
      fps: 30,
    });

    mocks.nativeMediaApi.setSecondaryLayer.mockClear();
    mocks.emitRoom('participantDisconnected', viewer);
    expect(mocks.nativeMediaApi.setSecondaryLayer).toHaveBeenCalledWith({
      enabled: false,
      maxHeight: null,
      fps: null,
    });
  });

  it('M1: switchVoiceChannel (voice_channel -> voice_channel) does not emit global leave_voice_channel', async () => {
    const firstJoin = mediaStore.joinVoice('ch-voice-1');
    mocks.resolveJoinVoice({
      token: 'tok-1',
      url: 'wss://lk.test',
      roomName: 'ch-voice-1',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 0,
    });
    expect(await firstJoin).toBe(true);

    mocks.invoke.mockClear();
    const switchPromise = mediaStore.switchVoiceChannel('ch-voice-2', false);
    // Wait a tick for joinVoice to invoke join_voice_channel
    await new Promise((r) => setTimeout(r, 0));
    mocks.resolveJoinVoice({
      token: 'tok-2',
      url: 'wss://lk.test',
      roomName: 'ch-voice-2',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 0,
    });
    expect(await switchPromise).toBe(true);

    const leaveCalls = mocks.invoke.mock.calls.filter(([cmd]) => cmd === 'leave_voice_channel');
    expect(leaveCalls).toHaveLength(0);
    expect(get(mediaStore).channelId).toBe('ch-voice-2');
  });

  it('M2: joinVoice catch sends compensating leave_voice_channel when room.connect rejects after backend join', async () => {
    mocks.failNextConnectOnce();
    const joinPromise = mediaStore.joinVoice('ch-fail-connect');
    mocks.resolveJoinVoice({
      token: 'tok-fail',
      url: 'wss://lk.test',
      roomName: 'ch-fail-connect',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 0,
    });
    await expect(joinPromise).rejects.toThrow('livekit handshake failed');
    expect(mocks.invoke).toHaveBeenCalledWith('leave_voice_channel');
    expect(get(mediaStore).isInCall).toBe(false);
  });

  it('calls nativeMediaApi.stopShare unconditionally on leaveVoice, switchVoiceChannel, Disconnected, and startScreenShare', async () => {
    const joinPromise = mediaStore.joinVoice('ch-uncond-1');
    mocks.resolveJoinVoice({
      token: 'tok-u1',
      url: 'wss://lk.test',
      roomName: 'ch-uncond-1',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 2,
    });
    expect(await joinPromise).toBe(true);

    // 1. startScreenShare stops any lingering native session first even when nativeShareActive is false.
    mocks.nativeMediaApi.stopShare.mockClear();
    const sharePromise = mediaStore.startScreenShare({
      audio: true,
      nativeSource: {
        id: 'monitor:1',
        kind: 'monitor',
        title: 'Primary',
        processName: null,
        pid: null,
        width: 2560,
        height: 1440,
        audioMode: 'system',
      },
    });
    await new Promise((r) => setTimeout(r, 0));
    expect(mocks.nativeMediaApi.stopShare).toHaveBeenCalledTimes(1);
    mocks.resolveNativeStartShare({
      active: true,
      channelId: 'ch-uncond-1',
      sourceId: 'monitor:1',
      codec: 'h264',
      encoderName: 'Intel HW H264',
      zeroCopyD3d11: true,
      audioBackend: 'process_loopback_system_no_self',
      width: 2560,
      height: 1440,
      fps: 60,
      bitrateKbps: 10000,
      framesEncoded: 1,
      keyframesSent: 1,
      e2eeEpoch: 2,
    });
    await sharePromise;

    // 2. Live popover update calls nativeMediaApi.updateShareSettings and preserves source native null dims.
    mocks.nativeMediaApi.updateShareSettings.mockClear();
    await mediaStore.applyScreenShareQuality({
      resolution: 'source',
      fps: 60,
      contentHint: 'motion',
      audio: false,
      adaptive: true,
    });
    expect(mocks.nativeMediaApi.updateShareSettings).toHaveBeenCalledWith({
      width: null,
      height: null,
      fps: 60,
      audioEnabled: false,
    });

    // 3. Viewer keyframe request triggers nativeMediaApi.requestKeyframe.
    mocks.nativeMediaApi.requestKeyframe.mockClear();
    const viewer = {
      sid: 'sid-vkf',
      identity: 'viewer-kf',
      metadata: '{}',
      audioTrackPublications: new Map(),
      videoTrackPublications: new Map(),
      on: vi.fn(),
      off: vi.fn(),
    };
    mocks.emitRoom(
      'dataReceived',
      new TextEncoder().encode(JSON.stringify({ type: 'screen_keyframe_req', targetOwnerId: 'me-1' })),
      viewer,
    );
    expect(mocks.nativeMediaApi.requestKeyframe).toHaveBeenCalledTimes(1);

    // 4. Disconnected calls stopShare unconditionally.
    await mediaStore.stopScreenShare();
    mocks.nativeMediaApi.stopShare.mockClear();
    mocks.emitRoom('disconnected');
    expect(mocks.nativeMediaApi.stopShare).toHaveBeenCalledTimes(1);

    // 5. leaveVoice & switchVoiceChannel call stopShare unconditionally even when nativeShareActive is false.
    const j2 = mediaStore.joinVoice('ch-uncond-2');
    mocks.resolveJoinVoice({
      token: 'tok-u2',
      url: 'wss://lk.test',
      roomName: 'ch-uncond-2',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 0,
    });
    expect(await j2).toBe(true);
    mocks.nativeMediaApi.stopShare.mockClear();
    const sw = mediaStore.switchVoiceChannel('ch-uncond-3');
    await new Promise((r) => setTimeout(r, 0));
    mocks.resolveJoinVoice({
      token: 'tok-u3',
      url: 'wss://lk.test',
      roomName: 'ch-uncond-3',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 0,
    });
    expect(await sw).toBe(true);
    expect(mocks.nativeMediaApi.stopShare).toHaveBeenCalledTimes(1);

    mocks.nativeMediaApi.stopShare.mockClear();
    await mediaStore.leaveVoice();
    expect(mocks.nativeMediaApi.stopShare).toHaveBeenCalledTimes(1);
  });

  it('forwards explicit resolutionPreset (source/1080p) and fps without audio-only uplink throttling', async () => {
    const store = new Map<string, string>([
      [
        'ldchat_screen_quality',
        JSON.stringify({ resolution: '720p', fps: 30, contentHint: 'motion', audio: true, adaptive: true }),
      ],
    ]);
    vi.stubGlobal('localStorage', {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => void store.set(k, String(v)),
      removeItem: (k: string) => void store.delete(k),
      clear: () => store.clear(),
    });
    try {
      const joinPromise = mediaStore.joinVoice('ch-explicit-res');
      mocks.resolveJoinVoice({
        token: 'tok-exp',
        url: 'wss://lk.test',
        roomName: 'ch-explicit-res',
        isE2ee: true,
        e2eeScope: 'MLS',
        e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
        mlsEpoch: 1,
      });
      expect(await joinPromise).toBe(true);

      // 1. Explicit 'source' @ 60 FPS must send width: null, height: null, fps: 60, estimatedUplinkKbps: null
      mocks.nativeMediaApi.startShare.mockClear();
      const srcShare = mediaStore.startScreenShare({
        resolutionPreset: 'source',
        resolution: undefined,
        frameRate: 60,
        audio: true,
        nativeSource: {
          id: 'window:777',
          kind: 'window',
          title: 'Netflix — Zen Browser',
          processName: 'zen.exe',
          pid: 4242,
          width: 1920,
          height: 1080,
          audioMode: 'app',
        },
      });
      await new Promise((r) => setTimeout(r, 0));
      expect(mocks.nativeMediaApi.startShare).toHaveBeenCalledWith(
        expect.objectContaining({
          width: null,
          height: null,
          fps: 60,
          estimatedUplinkKbps: null,
        }),
      );
      mocks.resolveNativeStartShare({
        active: true,
        channelId: 'ch-explicit-res',
        sourceId: 'window:777',
        codec: 'h264',
        encoderName: 'Intel HW H264',
        zeroCopyD3d11: true,
        audioBackend: 'wasapi-process-loopback',
        width: 1920,
        height: 1080,
        fps: 60,
        bitrateKbps: 8000,
        framesEncoded: 1,
        keyframesSent: 1,
        e2eeEpoch: 1,
      });
      await srcShare;

      // 2. Explicit '1080p' @ 60 FPS must send width: 1920, height: 1080, fps: 60, estimatedUplinkKbps: null
      mocks.nativeMediaApi.startShare.mockClear();
      const fhdShare = mediaStore.startScreenShare({
        resolutionPreset: '1080p',
        resolution: { width: 1920, height: 1080 },
        frameRate: 60,
        audio: false,
        nativeSource: {
          id: 'window:777',
          kind: 'window',
          title: 'Netflix — Zen Browser',
          processName: 'zen.exe',
          pid: 4242,
          width: 2560,
          height: 1440,
          audioMode: 'none',
        },
      });
      await new Promise((r) => setTimeout(r, 0));
      expect(mocks.nativeMediaApi.startShare).toHaveBeenCalledWith(
        expect.objectContaining({
          width: 1920,
          height: 1080,
          fps: 60,
          estimatedUplinkKbps: null,
        }),
      );
      mocks.resolveNativeStartShare({
        active: true,
        channelId: 'ch-explicit-res',
        sourceId: 'window:777',
        codec: 'h264',
        encoderName: 'Intel HW H264',
        zeroCopyD3d11: true,
        audioBackend: null,
        width: 1920,
        height: 1080,
        fps: 60,
        bitrateKbps: 8000,
        framesEncoded: 1,
        keyframesSent: 1,
        e2eeEpoch: 1,
      });
      await fhdShare;
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('Y4: stopScreenShare while startScreenShare is pending cancels late startShare response', async () => {
    const joinPromise = mediaStore.joinVoice('ch-y4');
    mocks.resolveJoinVoice({
      token: 'tok-y4',
      url: 'wss://lk.test',
      roomName: 'ch-y4',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 1,
    });
    expect(await joinPromise).toBe(true);

    mocks.nativeMediaApi.stopShare.mockClear();
    const startPromise = mediaStore.startScreenShare({
      resolutionPreset: '1080p',
      frameRate: 60,
      audio: true,
      nativeSource: {
        id: 'window:500',
        kind: 'window',
        title: 'Game',
        processName: 'game.exe',
        pid: 500,
        width: 1920,
        height: 1080,
        audioMode: 'app',
      },
    });
    await new Promise((r) => setTimeout(r, 0));

    // User clicks Stop BEFORE startShare IPC resolves.
    await mediaStore.stopScreenShare();
    mocks.nativeMediaApi.stopShare.mockClear();

    mocks.resolveNativeStartShare({
      active: true,
      channelId: 'ch-y4',
      sourceId: 'window:500',
      codec: 'h264',
      encoderName: 'Intel HW H264',
      zeroCopyD3d11: true,
      audioBackend: 'process_loopback_app',
      width: 1920,
      height: 1080,
      fps: 60,
      bitrateKbps: 8000,
      framesEncoded: 1,
      keyframesSent: 1,
      e2eeEpoch: 1,
    });
    await startPromise;

    expect(mocks.nativeMediaApi.stopShare).toHaveBeenCalledTimes(1);
    expect(get(mediaStore).isScreenSharing).toBe(false);
    expect(get(mediaStore).nativeShareStatus).toBeNull();
  });

  it('Y8: rapid applyScreenShareQuality calls coalesce and keep newest status', async () => {
    const joinPromise = mediaStore.joinVoice('ch-y8');
    mocks.resolveJoinVoice({
      token: 'tok-y8',
      url: 'wss://lk.test',
      roomName: 'ch-y8',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 1,
    });
    expect(await joinPromise).toBe(true);

    const startPromise = mediaStore.startScreenShare({
      resolutionPreset: '720p',
      frameRate: 30,
      audio: false,
      nativeSource: {
        id: 'monitor:1',
        kind: 'monitor',
        title: 'Primary',
        processName: null,
        pid: null,
        width: 2560,
        height: 1440,
        audioMode: 'none',
      },
    });
    await new Promise((r) => setTimeout(r, 0));
    mocks.resolveNativeStartShare({
      active: true,
      channelId: 'ch-y8',
      sourceId: 'monitor:1',
      codec: 'h264',
      encoderName: 'Intel HW H264',
      zeroCopyD3d11: true,
      audioBackend: null,
      width: 1280,
      height: 720,
      fps: 30,
      bitrateKbps: 2500,
      framesEncoded: 1,
      keyframesSent: 1,
      e2eeEpoch: 1,
    });
    await startPromise;

    const firstCall: {
      resolve: ((v: {
        active: boolean;
        channelId: string | null;
        sourceId: string | null;
        codec: string | null;
        encoderName: string | null;
        zeroCopyD3d11: boolean;
        audioBackend: string | null;
        width: number;
        height: number;
        fps: number;
        bitrateKbps: number;
        framesEncoded: number;
        keyframesSent: number;
        e2eeEpoch: number;
      }) => void) | null;
    } = { resolve: null };
    const calls: Array<{ width?: number | null; fps: number }> = [];
    mocks.nativeMediaApi.updateShareSettings.mockImplementation(
      (input?: { width?: number | null; height?: number | null; fps: number; audioEnabled: boolean }) => {
        calls.push({ width: input?.width, fps: input?.fps ?? 0 });
        if (calls.length === 1) {
          return new Promise((r) => {
            firstCall.resolve = r;
          });
        }
        return Promise.resolve({
          active: true,
          channelId: 'ch-y8',
          sourceId: 'monitor:1',
          codec: 'h264',
          encoderName: 'Intel HW H264',
          zeroCopyD3d11: true,
          audioBackend: null,
          width: 2560,
          height: 1440,
          fps: 60,
          bitrateKbps: 14000,
          framesEncoded: 10,
          keyframesSent: 2,
          e2eeEpoch: 1,
        });
      },
    );

    const p1 = mediaStore.applyScreenShareQuality({ resolution: '1080p', fps: 30, contentHint: 'motion', audio: false, adaptive: true });
    const p2 = mediaStore.applyScreenShareQuality({ resolution: '720p', fps: 60, contentHint: 'motion', audio: false, adaptive: true });
    const p3 = mediaStore.applyScreenShareQuality({ resolution: 'source', fps: 60, contentHint: 'motion', audio: false, adaptive: true });

    await new Promise((r) => setTimeout(r, 0));
    expect(calls).toHaveLength(1);
    firstCall.resolve?.({
      active: true,
      channelId: 'ch-y8',
      sourceId: 'monitor:1',
      codec: 'h264',
      encoderName: 'Intel HW H264',
      zeroCopyD3d11: true,
      audioBackend: null,
      width: 1920,
      height: 1080,
      fps: 30,
      bitrateKbps: 5000,
      framesEncoded: 5,
      keyframesSent: 1,
      e2eeEpoch: 1,
    });
    await Promise.all([p1, p2, p3]);

    // p2 ('720p @ 60') was coalesced away; only p1 and final p3 ran.
    expect(calls).toEqual([
      { width: 1920, fps: 30 },
      { width: null, fps: 60 },
    ]);
    expect(get(mediaStore).nativeShareStatus?.width).toBe(2560);
    expect(get(mediaStore).nativeShareStatus?.fps).toBe(60);
  });

  it('K7: refreshE2eeKey failure disconnect path calls nativeMediaApi.stopShare()', async () => {
    vi.useFakeTimers();
    try {
      const joinPromise = mediaStore.joinVoice('ch-k7');
      mocks.resolveJoinVoice({
        token: 'tok-k7',
        url: 'wss://lk.test',
        roomName: 'ch-k7',
        isE2ee: true,
        e2eeScope: 'MLS',
        e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
        mlsEpoch: 1,
      });
      expect(await joinPromise).toBe(true);

      mocks.mlsCallKey.mockRejectedValue(new Error('mls unavailable'));
      mocks.nativeMediaApi.stopShare.mockClear();

      const rotPromise = mediaStore.refreshE2eeKey('ch-k7');
      await vi.runAllTimersAsync();
      await rotPromise;

      expect(mocks.nativeMediaApi.stopShare).toHaveBeenCalled();
      expect(get(mediaStore).isInCall).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it('K7: screen_keyframe_req arriving while nativeShareStarting is true is queued and flushes after startShare resolves', async () => {
    const joinPromise = mediaStore.joinVoice('ch-k7-start-kf');
    mocks.resolveJoinVoice({
      token: 'tok-k7-kf',
      url: 'wss://lk.test',
      roomName: 'ch-k7-start-kf',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 1,
    });
    expect(await joinPromise).toBe(true);

    const startPromise = mediaStore.startScreenShare({
      resolutionPreset: '1080p',
      frameRate: 60,
      audio: false,
      nativeSource: {
        id: 'monitor:1',
        kind: 'monitor',
        title: 'Primary',
        processName: null,
        pid: null,
        width: 1920,
        height: 1080,
        audioMode: 'none',
      },
    });
    await new Promise((r) => setTimeout(r, 0));

    mocks.nativeMediaApi.requestKeyframe.mockClear();
    const viewer = {
      sid: 'sid-early',
      identity: 'viewer-early',
      metadata: '{}',
      audioTrackPublications: new Map(),
      videoTrackPublications: new Map(),
      on: vi.fn(),
      off: vi.fn(),
    };
    mocks.emitRoom(
      'dataReceived',
      new TextEncoder().encode(JSON.stringify({ type: 'screen_keyframe_req', targetOwnerId: 'me-1' })),
      viewer,
    );
    expect(mocks.nativeMediaApi.requestKeyframe).toHaveBeenCalledTimes(1);

    mocks.nativeMediaApi.requestKeyframe.mockClear();
    mocks.resolveNativeStartShare({
      active: true,
      channelId: 'ch-k7-start-kf',
      sourceId: 'monitor:1',
      codec: 'h264',
      encoderName: 'Intel HW H264',
      zeroCopyD3d11: true,
      audioBackend: null,
      width: 1920,
      height: 1080,
      fps: 60,
      bitrateKbps: 8000,
      framesEncoded: 1,
      keyframesSent: 1,
      e2eeEpoch: 1,
    });
    await startPromise;

    expect(mocks.nativeMediaApi.requestKeyframe).toHaveBeenCalledTimes(1);
  });

  it('v1.5.5: TrackSubscribed requests screen keyframe without relying on `this` binding', async () => {
    const { joinVoice } = mediaStore;
    const joinPromise = joinVoice('ch-unbound-kf');
    mocks.resolveJoinVoice({
      token: 'tok-unbound',
      url: 'wss://lk.test',
      roomName: 'ch-unbound-kf',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 1,
    });
    expect(await joinPromise).toBe(true);

    const room = mocks.getLastRoom()!;
    room.localParticipant.publishData.mockClear();
    const companion = {
      sid: 'sid-comp',
      identity: 'screen:peer-owner',
      metadata: JSON.stringify({ ownerId: 'peer-owner' }),
      audioTrackPublications: new Map(),
      videoTrackPublications: new Map(),
      on: vi.fn(),
      off: vi.fn(),
    };
    const track = { kind: 'video', source: 'screen_share', sid: 'tv-comp' };
    const pub = { kind: 'video', source: 'screen_share', isSubscribed: true, isMuted: false, setSubscribed: vi.fn() };

    expect(() => mocks.emitRoom('trackSubscribed', track, pub, companion)).not.toThrow();
    await new Promise((r) => setTimeout(r, 0));

    expect(room.localParticipant.publishData).toHaveBeenCalledTimes(1);
    const [encoded] = room.localParticipant.publishData.mock.calls[0];
    expect(JSON.parse(new TextDecoder().decode(encoded))).toEqual({
      type: 'screen_keyframe_req',
      targetOwnerId: 'peer-owner',
    });
  });

  it('v1.5.5: stopScreenShare clears UI optimistically before slow/stalled stopShare IPC resolves', async () => {
    const joinPromise = mediaStore.joinVoice('ch-opt-stop');
    mocks.resolveJoinVoice({
      token: 'tok-opt-stop',
      url: 'wss://lk.test',
      roomName: 'ch-opt-stop',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 1,
    });
    expect(await joinPromise).toBe(true);

    const startPromise = mediaStore.startScreenShare({
      resolutionPreset: '1080p',
      frameRate: 60,
      audio: false,
      nativeSource: {
        id: 'monitor:1',
        kind: 'monitor',
        title: 'Primary',
        processName: null,
        pid: null,
        width: 1920,
        height: 1080,
        audioMode: 'none',
      },
    });
    await new Promise((r) => setTimeout(r, 0));
    mocks.resolveNativeStartShare({
      active: true,
      channelId: 'ch-opt-stop',
      sourceId: 'monitor:1',
      codec: 'h264',
      encoderName: 'Intel HW H264',
      zeroCopyD3d11: true,
      audioBackend: null,
      width: 1920,
      height: 1080,
      fps: 60,
      bitrateKbps: 8000,
      framesEncoded: 1,
      keyframesSent: 1,
      e2eeEpoch: 1,
    });
    await startPromise;
    expect(get(mediaStore).isScreenSharing).toBe(true);

    vi.useFakeTimers();
    try {
      mocks.nativeMediaApi.stopShare.mockImplementationOnce(() => new Promise(() => {}));
      const stopPromise = mediaStore.stopScreenShare();

      // Must clear immediately BEFORE the IPC promise resolves or times out.
      expect(get(mediaStore).isScreenSharing).toBe(false);
      expect(get(mediaStore).nativeShareStatus).toBeNull();
      expect(get(mediaStore).selectedNativeSource).toBeNull();

      await vi.advanceTimersByTimeAsync(6200);
      await stopPromise;
      expect(get(mediaStore).isScreenSharing).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it('v1.5.5: K1 structural status check never suppresses startScreenShare, stopScreenShare, or ns.active=false teardown', async () => {
    vi.useFakeTimers();
    try {
      const joinPromise = mediaStore.joinVoice('ch-k1-teardown');
      await Promise.resolve();
      await Promise.resolve();
      mocks.resolveJoinVoice({
        token: 'tok-k1-td',
        url: 'wss://lk.test',
        roomName: 'ch-k1-td',
        isE2ee: true,
        e2eeScope: 'MLS',
        e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
        mlsEpoch: 1,
      });
      await vi.advanceTimersByTimeAsync(100);
      expect(await joinPromise).toBe(true);

      const room = mocks.getLastRoom() as unknown as {
        state: string;
        engine?: { pcManager?: { publisher?: { getStats: () => Promise<Map<string, unknown>> } } };
      };
      room.state = 'connected';
      room.engine = { pcManager: { publisher: { getStats: async () => new Map() } } };

      const startPromise = mediaStore.startScreenShare({
        resolutionPreset: '720p',
        frameRate: 30,
        audio: false,
        nativeSource: {
          id: 'monitor:1',
          kind: 'monitor',
          title: 'Primary',
          processName: null,
          pid: null,
          width: 1280,
          height: 720,
          audioMode: 'none',
        },
      });
      await vi.advanceTimersByTimeAsync(10);
      mocks.resolveNativeStartShare({
        active: true,
        channelId: 'ch-k1-teardown',
        sourceId: 'monitor:1',
        codec: 'h264',
        encoderName: 'Intel HW H264',
        zeroCopyD3d11: true,
        audioBackend: null,
        width: 1280,
        height: 720,
        fps: 30,
        bitrateKbps: 2500,
        framesEncoded: 5,
        keyframesSent: 1,
        e2eeEpoch: 1,
      });
      await startPromise;
      expect(get(mediaStore).isScreenSharing).toBe(true);

      mocks.nativeMediaApi.getShareStatus.mockResolvedValue({
        active: false,
        channelId: null,
        sourceId: null,
        codec: null,
        encoderName: null,
        zeroCopyD3d11: false,
        audioBackend: null,
        width: 0,
        height: 0,
        fps: 0,
        bitrateKbps: 0,
        framesEncoded: 0,
        keyframesSent: 0,
        e2eeEpoch: 0,
      });
      await vi.advanceTimersByTimeAsync(2500);
      expect(get(mediaStore).isScreenSharing).toBe(false);
      expect(get(mediaStore).nativeShareStatus).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it('v1.5.6: stopScreenShare broadcasts screen_stopped, retries failed stopShare, and viewers immediately clear tile & srcObject', async () => {
    const joinPromise = mediaStore.joinVoice('ch-stop-3layer');
    mocks.resolveJoinVoice({
      token: 'tok-stop3',
      url: 'wss://lk.test',
      roomName: 'ch-stop-3layer',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 1,
    });
    expect(await joinPromise).toBe(true);

    const r = mocks.getLastRoom()!;
    // 1. Sender: start then stop — verify screen_stopped data-channel message + retry on stopShare failure.
    const sharePromise = mediaStore.startScreenShare({
      audio: true,
      nativeSource: {
        id: 'window:42',
        kind: 'window',
        title: 'App',
        processName: 'app.exe',
        pid: 42,
        width: 1920,
        height: 1080,
        audioMode: 'app',
      },
    });
    await new Promise((res) => setTimeout(res, 0));
    mocks.resolveNativeStartShare({
      active: true,
      channelId: 'ch-stop-3layer',
      sourceId: 'window:42',
      codec: 'h264',
      encoderName: 'Intel HW H264',
      zeroCopyD3d11: true,
      audioBackend: 'process_loopback_app',
      width: 1920,
      height: 1080,
      fps: 60,
      bitrateKbps: 6000,
      framesEncoded: 10,
      keyframesSent: 2,
      e2eeEpoch: 1,
    });
    await sharePromise;

    r.localParticipant.publishData.mockClear();
    mocks.nativeMediaApi.stopShare.mockClear();
    mocks.nativeMediaApi.stopShare
      .mockRejectedValueOnce(new Error('transient ipc error'))
      .mockResolvedValueOnce(undefined);

    await mediaStore.stopScreenShare();

    expect(mocks.nativeMediaApi.stopShare).toHaveBeenCalledTimes(2);
    expect(r.localParticipant.publishData).toHaveBeenCalledTimes(1);
    const [sentBytes] = r.localParticipant.publishData.mock.calls[0];
    const sentMsg = JSON.parse(new TextDecoder().decode(sentBytes));
    expect(sentMsg.type).toBe('screen_stopped');
    expect(sentMsg.ownerId).toBe('me-1');

    // 2. Viewer: remote `screen:user-7` is live with a video element + deferred handoff scheduled.
    const fakeVideoEl = { srcObject: { id: 'stream-1' }, pause: vi.fn() } as unknown as HTMLVideoElement;
    const remoteVideoTrack = {
      kind: 'video',
      sid: 'TR_remote_screen_1',
      mediaStreamTrack: { readyState: 'live' },
      detach: vi.fn(() => [fakeVideoEl]),
    };
    const remoteVideoPub = {
      trackSid: 'TR_remote_screen_1',
      kind: 'video',
      source: 'screen_share',
      isMuted: false,
      isSubscribed: true,
      track: remoteVideoTrack,
      setSubscribed: vi.fn(),
    };
    const human = {
      sid: 'sid-u7',
      identity: 'user-7',
      name: 'Deniz',
      metadata: '{}',
      isMicrophoneEnabled: true,
      isCameraEnabled: false,
      isScreenShareEnabled: false,
      isSpeaking: false,
      videoTrackPublications: new Map(),
      audioTrackPublications: new Map(),
      on: vi.fn(),
      off: vi.fn(),
    };
    const companion = {
      sid: 'sid-screen-u7',
      identity: 'screen:user-7',
      name: 'Deniz',
      metadata: JSON.stringify({ kind: 'screen_publisher', owner_user_id: 'user-7' }),
      isMicrophoneEnabled: false,
      isCameraEnabled: false,
      isScreenShareEnabled: true,
      isSpeaking: false,
      videoTrackPublications: new Map([['TR_remote_screen_1', remoteVideoPub]]),
      audioTrackPublications: new Map(),
      on: vi.fn(),
      off: vi.fn(),
    };
    r.remoteParticipants.set('user-7', human);
    r.remoteParticipants.set('screen:user-7', companion);
    mocks.emitRoom('participantConnected', human);
    mocks.emitRoom('participantConnected', companion);
    expect(get(mediaStore).participants[0].isScreenSharing).toBe(true);
    expect(mediaStore.isScreenPublicationSuppressed('user-7', 'TR_remote_screen_1')).toBe(false);

    // Schedule a deferred handoff to prove `screen_stopped` bypasses the 150ms delay immediately.
    scheduleTrackDetach(remoteVideoTrack, fakeVideoEl, 150);
    expect(getPendingTrackDetachCount()).toBe(1);

    const enc = (obj: unknown) => new TextEncoder().encode(JSON.stringify(obj));

    // Spoofed `screen_stopped` from another user is ignored.
    mocks.emitRoom('dataReceived', enc({ type: 'screen_stopped', ownerId: 'user-7' }), {
      sid: 'sid-attacker',
      identity: 'attacker-9',
    });
    expect(mediaStore.isScreenPublicationSuppressed('user-7', 'TR_remote_screen_1')).toBe(false);

    // Authentic `screen_stopped` from `user-7` clears tile, unsubscribes, flushes handoff, and nulls srcObject immediately.
    const revBefore = get(mediaStore).screenShareStopRev;
    mocks.emitRoom('dataReceived', enc({ type: 'screen_stopped', ownerId: 'user-7' }), human);
    expect(get(mediaStore).screenShareStopRev).toBeGreaterThan(revBefore);
    expect(remoteVideoPub.setSubscribed).toHaveBeenCalledWith(false);
    expect(getPendingTrackDetachCount()).toBe(0);
    expect(fakeVideoEl.srcObject).toBeNull();
    expect(mediaStore.isScreenPublicationSuppressed('user-7', 'TR_remote_screen_1')).toBe(true);
    expect(get(mediaStore).participants[0].isScreenSharing).toBe(false);

    // Brand-new trackSid from `user-7` immediately lifts suppression so re-sharing works without delay.
    expect(mediaStore.isScreenPublicationSuppressed('user-7', 'TR_remote_screen_2')).toBe(false);
    const newPub = {
      trackSid: 'TR_remote_screen_2',
      kind: 'video',
      source: 'screen_share',
      isMuted: false,
      isSubscribed: false,
      setSubscribed: vi.fn(),
    };
    companion.videoTrackPublications.set('TR_remote_screen_2', newPub as unknown as typeof remoteVideoPub);
    mocks.emitRoom('trackPublished', newPub, companion);
    expect(newPub.setSubscribed).toHaveBeenCalledWith(true);
    expect(get(mediaStore).participants[0].isScreenSharing).toBe(true);
  });

  it('v1.5.6: audio-only screen:<userId> never marks owner as sharing and TrackUnpublished/ParticipantDisconnected flush handoff immediately', async () => {
    const joinPromise = mediaStore.joinVoice('ch-ghost-guard');
    mocks.resolveJoinVoice({
      token: 'tok-ghost',
      url: 'wss://lk.test',
      roomName: 'ch-ghost-guard',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 1,
    });
    expect(await joinPromise).toBe(true);
    const r = mocks.getLastRoom()!;

    const human = {
      sid: 'sid-u8',
      identity: 'user-8',
      name: 'Mert',
      metadata: '{}',
      isMicrophoneEnabled: true,
      isCameraEnabled: false,
      isScreenShareEnabled: false,
      isSpeaking: false,
      videoTrackPublications: new Map(),
      audioTrackPublications: new Map(),
      on: vi.fn(),
      off: vi.fn(),
    };
    const audioOnlyCompanion = {
      sid: 'sid-screen-u8',
      identity: 'screen:user-8',
      name: 'Mert',
      metadata: JSON.stringify({ kind: 'screen_publisher', owner_user_id: 'user-8' }),
      isMicrophoneEnabled: false,
      isCameraEnabled: false,
      // Stale flag true, but NO live video publication (only audio).
      isScreenShareEnabled: true,
      isSpeaking: false,
      videoTrackPublications: new Map(),
      audioTrackPublications: new Map([
        ['a1', { kind: 'audio', source: 'screen_share_audio', isMuted: false, isSubscribed: true, track: null }],
      ]),
      on: vi.fn(),
      off: vi.fn(),
    };
    r.remoteParticipants.set('user-8', human);
    r.remoteParticipants.set('screen:user-8', audioOnlyCompanion);
    mocks.emitRoom('participantConnected', human);
    mocks.emitRoom('participantConnected', audioOnlyCompanion);
    expect(get(mediaStore).participants[0].isScreenSharing).toBe(false);

    // TrackUnpublished immediately flushes pending deferred detach and nulls srcObject.
    const el1 = { srcObject: { id: 's1' }, pause: vi.fn() } as unknown as HTMLVideoElement;
    const t1 = { kind: 'video', sid: 'tv-unpub', detach: vi.fn() };
    scheduleTrackDetach(t1, el1, 150);
    expect(getPendingTrackDetachCount()).toBe(1);
    mocks.emitRoom('trackUnpublished', { kind: 'video', track: t1 });
    expect(getPendingTrackDetachCount()).toBe(0);
    expect(el1.srcObject).toBeNull();

    // Direct helper test: detachVideoElementImmediately clears srcObject synchronously.
    const el2 = { srcObject: { id: 's2' }, pause: vi.fn() } as unknown as HTMLVideoElement;
    const t2 = { detach: vi.fn() };
    scheduleTrackDetach(t2, el2, 150);
    detachVideoElementImmediately(t2, el2);
    expect(getPendingTrackDetachCount()).toBe(0);
    expect(el2.srcObject).toBeNull();
    expect(t2.detach).toHaveBeenCalledWith(el2);

    // flushTrackDetachNow without el flushes all pending elements for that track.
    const el3 = { srcObject: { id: 's3' }, pause: vi.fn() } as unknown as HTMLVideoElement;
    const t3 = { detach: vi.fn() };
    scheduleTrackDetach(t3, el3, 150);
    flushTrackDetachNow(t3);
    expect(getPendingTrackDetachCount()).toBe(0);
    expect(el3.srcObject).toBeNull();
  });

  it('v1.5.7: switchVoiceChannel never fires leave_voice_channel after join_voice_channel (no voice_session_active poison)', async () => {
    const firstJoin = mediaStore.joinVoice('ch-dm-1', false, false, true);
    mocks.resolveJoinVoice({
      token: 'tok-dm-1',
      url: 'wss://lk.test',
      roomName: 'ch-dm-1',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 0,
    });
    expect(await firstJoin).toBe(true);

    // Switch from direct_call -> voice_channel (the exact flow that hit the race in v1.5.6 live logs).
    mocks.invoke.mockClear();
    const switchPromise = mediaStore.switchVoiceChannel('ch-voice-after-dm', false, false);
    await new Promise((r) => setTimeout(r, 0));
    mocks.resolveJoinVoice({
      token: 'tok-v2',
      url: 'wss://lk.test',
      roomName: 'ch-voice-after-dm',
      isE2ee: true,
      e2eeScope: 'MLS',
      e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
      mlsEpoch: 0,
    });
    expect(await switchPromise).toBe(true);

    const cmdOrder = mocks.invoke.mock.calls.map(([cmd]) => cmd);
    const joinIdx = cmdOrder.indexOf('join_voice_channel');
    const lastLeaveIdx = cmdOrder.lastIndexOf('leave_voice_channel');
    expect(joinIdx).toBeGreaterThanOrEqual(0);
    expect(lastLeaveIdx).toBeLessThan(joinIdx);
    // set_voice_session_active(true) is also re-asserted after pendingLeaveCleanup.
    const activeCalls = mocks.invoke.mock.calls.filter(
      ([cmd, args]) => cmd === 'set_voice_session_active' && (args as { active?: boolean })?.active === true,
    );
    expect(activeCalls.length).toBeGreaterThanOrEqual(2);
  });
});
