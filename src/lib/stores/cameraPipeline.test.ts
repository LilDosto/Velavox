import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { get } from 'svelte/store';
import { resetHardwareCodecProbeCache } from '$lib/utils/bppEngine';
import { buildWebcamCaptureOptions } from '$lib/utils/cameraQuality';

type EventHandler = (...args: unknown[]) => void;

const mocks = vi.hoisted(() => {
  const invoke = vi.fn(async (cmd: string) => {
    if (cmd === 'join_voice_channel') {
      return {
        token: 'tok',
        url: 'wss://lk.example.test',
        roomName: 'room-cam-test',
        isE2ee: true,
        e2eeScope: 'MLS media E2EE',
        e2eeKey: btoa('0123456789abcdef0123456789abcdef'),
        mlsEpoch: 1,
      };
    }
    return undefined;
  });

  const mlsApi = {
    callKey: vi.fn(async () => btoa('fedcba9876543210fedcba9876543210')),
    channelStatus: vi.fn(async () => ({ epoch: 2 })),
  };

  const settingsState: { videoDeviceId: string | null } = { videoDeviceId: null };
  const settingsApi = {
    get: vi.fn(async () => ({
      noiseSuppression: false,
      noiseSuppressionMode: 'off',
      echoCancellation: true,
      autoGainControl: true,
      pushToTalk: false,
      inputDeviceId: null,
      outputDeviceId: null,
      videoDeviceId: settingsState.videoDeviceId,
      soundCalls: false,
      mirrorCamera: true,
    })),
    update: vi.fn(async (next: Record<string, unknown>) => {
      settingsState.videoDeviceId = (next.videoDeviceId as string | null) ?? null;
      return next;
    }),
  };

  const nativeMediaApi = {
    stopShare: vi.fn(async () => undefined),
    getShareStatus: vi.fn(async () => ({ active: false })),
    updateE2eeKey: vi.fn(async () => undefined),
    setSecondaryLayer: vi.fn(async () => undefined),
    requestKeyframe: vi.fn(async () => undefined),
    startShare: vi.fn(async () => ({ active: true })),
    updateShareSettings: vi.fn(async () => ({ active: true })),
  };

  const toastStore = {
    info: vi.fn(),
    success: vi.fn(),
    warning: vi.fn(),
    error: vi.fn(),
  };

  interface MockMediaStreamTrack {
    id: string;
    readyState: 'live' | 'ended';
    muted: boolean;
    contentHint: string;
    stop: ReturnType<typeof vi.fn>;
    getSettings: () => Record<string, unknown>;
    addEventListener: ReturnType<typeof vi.fn>;
    removeEventListener: ReturnType<typeof vi.fn>;
    emitEnded: () => void;
    emitMute: () => void;
    emitUnmute: () => void;
    listenerCount: () => number;
  }

  interface MockCamPub {
    trackSid: string;
    source: string;
    isMuted: boolean;
    track: {
      sid: string;
      source: string;
      stop: ReturnType<typeof vi.fn>;
      mediaStreamTrack: MockMediaStreamTrack;
    };
    videoTrack: {
      mediaStreamTrack: MockMediaStreamTrack;
    };
  }

  let camSeq = 0;
  let lastCreatedCamTrack: MockMediaStreamTrack | null = null;
  let currentCamPub: MockCamPub | null = null;
  let setCameraImpl: ((enabled: boolean, cap?: unknown, pub?: unknown) => Promise<MockCamPub | undefined>) | null = null;
  let lastMockRoom: MockRoom | null = null;
  const roomHandlers = new Map<string, EventHandler[]>();

  function makeMockCamTrack(): MockMediaStreamTrack {
    camSeq += 1;
    const endedListeners = new Set<() => void>();
    const muteListeners = new Set<() => void>();
    const unmuteListeners = new Set<() => void>();
    const msTrack: MockMediaStreamTrack = {
      id: `cam-ms-${camSeq}`,
      readyState: 'live',
      muted: false,
      contentHint: '',
      stop: vi.fn(() => {
        msTrack.readyState = 'ended';
      }),
      getSettings: () => ({ deviceId: settingsState.videoDeviceId ?? 'hw-default-cam' }),
      addEventListener: vi.fn((ev: string, fn: () => void) => {
        if (ev === 'ended') endedListeners.add(fn);
        if (ev === 'mute') muteListeners.add(fn);
        if (ev === 'unmute') unmuteListeners.add(fn);
      }),
      removeEventListener: vi.fn((ev: string, fn: () => void) => {
        if (ev === 'ended') endedListeners.delete(fn);
        if (ev === 'mute') muteListeners.delete(fn);
        if (ev === 'unmute') unmuteListeners.delete(fn);
      }),
      emitEnded: () => {
        msTrack.readyState = 'ended';
        for (const fn of Array.from(endedListeners)) fn();
      },
      emitMute: () => {
        msTrack.muted = true;
        for (const fn of Array.from(muteListeners)) fn();
      },
      emitUnmute: () => {
        msTrack.muted = false;
        for (const fn of Array.from(unmuteListeners)) fn();
      },
      listenerCount: () => endedListeners.size,
    };
    lastCreatedCamTrack = msTrack;
    return msTrack;
  }

  function makeMockCamPub(): MockCamPub {
    const msTrack = makeMockCamTrack();
    const sid = `TR_CAM_${camSeq}`;
    return {
      trackSid: sid,
      source: 'camera',
      isMuted: false,
      track: {
        sid,
        source: 'camera',
        stop: vi.fn(() => {
          msTrack.readyState = 'ended';
        }),
        mediaStreamTrack: msTrack,
      },
      videoTrack: {
        mediaStreamTrack: msTrack,
      },
    };
  }

  class MockRoom {
    state = 'disconnected';
    name = 'room-cam-test';
    options: { videoCaptureDefaults: Record<string, unknown>; audioCaptureDefaults: Record<string, unknown> } = {
      videoCaptureDefaults: {},
      audioCaptureDefaults: {},
    };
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
      getTrackPublication: vi.fn((source: string) => {
        if (source === 'camera') return currentCamPub ?? undefined;
        return undefined;
      }),
      setMicrophoneEnabled: vi.fn(async () => undefined),
      setCameraEnabled: vi.fn(async (enabled: boolean, cap?: unknown, pub?: unknown) => {
        if (setCameraImpl) {
          return await setCameraImpl(enabled, cap, pub);
        }
        if (!enabled) {
          if (currentCamPub) currentCamPub.isMuted = true;
          this.localParticipant.isCameraEnabled = false;
          return currentCamPub ?? undefined;
        }
        const created = makeMockCamPub();
        currentCamPub = created;
        this.localParticipant.isCameraEnabled = true;
        this.localParticipant.videoTrackPublications.set(created.trackSid, created);
        return created;
      }),
      setScreenShareEnabled: vi.fn(async () => undefined),
      unpublishTrack: vi.fn(async () => {
        if (currentCamPub) {
          this.localParticipant.videoTrackPublications.delete(currentCamPub.trackSid);
        }
        currentCamPub = null;
        this.localParticipant.isCameraEnabled = false;
      }),
    };
    switchActiveDevice = vi.fn(async () => undefined);
    on = vi.fn((ev: string, fn: EventHandler) => {
      const list = roomHandlers.get(ev) ?? [];
      list.push(fn);
      roomHandlers.set(ev, list);
    });
    off = vi.fn((ev: string, fn: EventHandler) => {
      const list = roomHandlers.get(ev) ?? [];
      roomHandlers.set(ev, list.filter((x) => x !== fn));
    });
    removeAllListeners = vi.fn(() => {
      roomHandlers.clear();
    });
    connect = vi.fn(async () => {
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

  return {
    invoke,
    mlsApi,
    settingsState,
    settingsApi,
    nativeMediaApi,
    toastStore,
    MockRoom,
    MockWorker,
    makeMockCamPub,
    roomHandlers,
    getLastRoom: () => lastMockRoom,
    getCurrentCamPub: () => currentCamPub,
    setCurrentCamPub: (p: MockCamPub | null) => { currentCamPub = p; },
    getLastCamTrack: () => lastCreatedCamTrack,
    setCameraImpl: (fn: typeof setCameraImpl) => { setCameraImpl = fn; },
    reset() {
      camSeq = 0;
      lastCreatedCamTrack = null;
      currentCamPub = null;
      setCameraImpl = null;
      lastMockRoom = null;
      roomHandlers.clear();
      settingsState.videoDeviceId = null;
      invoke.mockClear();
      mlsApi.callKey.mockClear();
      mlsApi.channelStatus.mockClear();
      settingsApi.get.mockClear();
      settingsApi.update.mockClear();
      nativeMediaApi.stopShare.mockClear();
      toastStore.info.mockClear();
      toastStore.success.mockClear();
      toastStore.warning.mockClear();
      toastStore.error.mockClear();
    },
  };
});

vi.mock('@tauri-apps/api/core', () => ({ invoke: mocks.invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('$lib/api/tauri', () => ({
  settingsApi: mocks.settingsApi,
  mlsApi: mocks.mlsApi,
  nativeMediaApi: mocks.nativeMediaApi,
}));
vi.mock('$lib/stores/notifications', () => ({ toastStore: mocks.toastStore }));
vi.mock('$lib/stores/spaces', () => {
  const { readable } = require('svelte/store');
  return { spaceStore: readable({ dmChannels: [], channelsBySpace: {}, spaces: [] }) };
});
vi.mock('$lib/utils/soundEngine', () => ({ playSound: vi.fn() }));
vi.mock('livekit-client/e2ee-worker?worker', () => ({ default: mocks.MockWorker }));
vi.mock('livekit-client', () => ({
  Room: mocks.MockRoom,
  RoomEvent: {
    ConnectionStateChanged: 'connectionStateChanged',
    TrackPublished: 'trackPublished',
    TrackUnpublished: 'trackUnpublished',
    TrackSubscribed: 'trackSubscribed',
    TrackUnsubscribed: 'trackUnsubscribed',
    LocalTrackPublished: 'localTrackPublished',
    LocalTrackUnpublished: 'localTrackUnpublished',
    TrackMuted: 'trackMuted',
    TrackUnmuted: 'trackUnmuted',
    ParticipantConnected: 'participantConnected',
    ParticipantDisconnected: 'participantDisconnected',
    ParticipantMetadataChanged: 'participantMetadataChanged',
    ParticipantEncryptionStatusChanged: 'participantEncryptionStatusChanged',
    EncryptionError: 'encryptionError',
    ConnectionQualityChanged: 'connectionQualityChanged',
    ActiveSpeakersChanged: 'activeSpeakersChanged',
    DataReceived: 'dataReceived',
    Reconnecting: 'reconnecting',
    Reconnected: 'reconnected',
    Disconnected: 'disconnected',
  },
  ParticipantEvent: { IsSpeakingChanged: 'isSpeakingChanged' },
  Track: {
    Source: {
      Camera: 'camera',
      Microphone: 'microphone',
      ScreenShare: 'screen_share',
      ScreenShareAudio: 'screen_share_audio',
      Unknown: 'unknown',
    },
    Kind: { Audio: 'audio', Video: 'video', Unknown: 'unknown' },
  },
  ExternalE2EEKeyProvider: class {
    getOptions = vi.fn(() => ({ ratchetWindowSize: 8 }));
    setKey = vi.fn(async () => undefined);
    setSifTrailer = vi.fn();
    ratchetKey = vi.fn();
    getKeys = vi.fn(() => []);
  },
  VideoQuality: { LOW: 0, MEDIUM: 1, HIGH: 2 },
  ConnectionQuality: { Unknown: 'unknown', Excellent: 'excellent', Good: 'good', Poor: 'poor', Lost: 'lost' },
}));

describe('Camera pipeline regression tests (K1, K2, K3, K6, Y1, O3)', () => {
  beforeEach(() => {
    mocks.reset();
    resetHardwareCodecProbeCache();
    vi.stubGlobal('RTCRtpSender', {
      getCapabilities: () => ({
        codecs: [
          { mimeType: 'video/AV1' },
          { mimeType: 'video/VP9' },
          { mimeType: 'video/H264' },
          { mimeType: 'video/VP8' },
        ],
      }),
    });
    vi.stubGlobal('navigator', {
      mediaCapabilities: {
        encodingInfo: vi.fn(async (cfg: { video: { contentType: string } }) => ({
          supported: true,
          powerEfficient: cfg.video.contentType === 'video/AV1' || cfg.video.contentType === 'video/VP9',
        })),
      },
      mediaDevices: {
        enumerateDevices: vi.fn(async () => []),
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
      },
    });
  });

  afterEach(async () => {
    vi.useRealTimers();
    const { mediaStore } = await import('./media');
    await mediaStore.leaveVoice().catch(() => {});
    resetHardwareCodecProbeCache();
    vi.unstubAllGlobals();
  });

  it('K3: buildWebcamCaptureOptions omits deviceId for null/empty/default', () => {
    expect(buildWebcamCaptureOptions('1080p60', null).deviceId).toBeUndefined();
    expect(buildWebcamCaptureOptions('1080p60', '').deviceId).toBeUndefined();
    expect(buildWebcamCaptureOptions('1080p60', 'default').deviceId).toBeUndefined();
    expect(buildWebcamCaptureOptions('1080p60', 'usb-cam-1').deviceId).toEqual({ exact: 'usb-cam-1' });
  });

  it('K1 + Y1: in an E2EE room on an AV1-capable GPU, camera picks VP9 (never AV1) and stays high-clarity', async () => {
    const { mediaStore } = await import('./media');
    await mediaStore.joinVoice('ch-cam-1');
    const room = mocks.getLastRoom()!;

    await mediaStore.toggleCamera();

    expect(room.localParticipant.setCameraEnabled).toHaveBeenCalledTimes(1);
    const [, capOpts, pubOpts] = room.localParticipant.setCameraEnabled.mock.calls[0] as [
      boolean,
      Record<string, unknown>,
      Record<string, unknown>,
    ];
    expect(capOpts.deviceId).toBeUndefined();
    expect(pubOpts.videoCodec).toBe('vp9');
    expect(pubOpts.videoCodec).not.toBe('av1');
    // Y1: audio-only low BWE must NOT force L1T3 / 480p24 fallback on healthy connections.
    expect(pubOpts.scalabilityMode).toBe('L3T3_KEY');
    expect(get(mediaStore).isCameraOn).toBe(true);
    expect(get(mediaStore).isCameraBusy).toBe(false);
  });

  it('K2: rapid double toggleCamera serializes via isCameraBusy, off unpublishes cleanly, leaveVoice stops late track', async () => {
    const { mediaStore } = await import('./media');
    await mediaStore.joinVoice('ch-cam-2');
    const room = mocks.getLastRoom()!;

    let resolveEnable: ((pub: ReturnType<typeof mocks.makeMockCamPub>) => void) | null = null;
    mocks.setCameraImpl(() => new Promise<ReturnType<typeof mocks.makeMockCamPub>>((resolve) => {
      resolveEnable = resolve;
    }));

    const first = mediaStore.toggleCamera();
    expect(get(mediaStore).isCameraBusy).toBe(true);
    // Second rapid click while busy MUST be ignored.
    const second = mediaStore.toggleCamera();
    await second;
    await vi.waitFor(() => {
      expect(room.localParticipant.setCameraEnabled).toHaveBeenCalledTimes(1);
    });

    const latePub = mocks.makeMockCamPub();
    mocks.setCurrentCamPub(latePub);
    room.localParticipant.isCameraEnabled = true;
    resolveEnable!(latePub);
    await first;

    expect(get(mediaStore).isCameraBusy).toBe(false);
    expect(get(mediaStore).isCameraOn).toBe(true);

    // Turning camera OFF must truly unpublish & stop (never leave a zombie muted track).
    await mediaStore.toggleCamera();
    expect(room.localParticipant.unpublishTrack).toHaveBeenCalledTimes(1);
    expect(latePub.track.stop).toHaveBeenCalled();
    expect(get(mediaStore).isCameraOn).toBe(false);

    // Leaving voice while a camera enable is pending must stop & unpublish the late track.
    let resolveOrphan: ((pub: ReturnType<typeof mocks.makeMockCamPub>) => void) | null = null;
    mocks.setCameraImpl(() => new Promise<ReturnType<typeof mocks.makeMockCamPub>>((resolve) => {
      resolveOrphan = resolve;
    }));
    const pendingOn = mediaStore.toggleCamera();
    await vi.waitFor(() => {
      expect(room.localParticipant.setCameraEnabled).toHaveBeenCalledTimes(2);
    });
    await mediaStore.leaveVoice();
    const orphanPub = mocks.makeMockCamPub();
    resolveOrphan!(orphanPub);
    await pendingOn;
    expect(orphanPub.track.stop).toHaveBeenCalled();
    expect(get(mediaStore).isCameraOn).toBe(false);
    expect(get(mediaStore).isCameraBusy).toBe(false);
  });

  it('K3: switchActiveDevice(videoinput, null) never calls switchActiveDevice with "default"', async () => {
    const { mediaStore } = await import('./media');
    await mediaStore.joinVoice('ch-cam-3');
    const room = mocks.getLastRoom()!;

    await mediaStore.toggleCamera();
    expect(get(mediaStore).isCameraOn).toBe(true);

    const ok = await mediaStore.switchActiveDevice('videoinput', null);
    expect(ok).toBe(true);
    expect(room.switchActiveDevice).not.toHaveBeenCalled();
    expect(room.localParticipant.unpublishTrack).toHaveBeenCalledTimes(1);
    expect(room.localParticipant.setCameraEnabled).toHaveBeenCalledTimes(2);
    const [, capOpts] = room.localParticipant.setCameraEnabled.mock.calls[1] as [
      boolean,
      Record<string, unknown>,
    ];
    expect(capOpts.deviceId).toBeUndefined();
  });

  it('K6: unexpected track ended recovers exactly once; second ended closes cleanly; intentional off removes listener', async () => {
    vi.useFakeTimers();
    const { mediaStore } = await import('./media');
    await mediaStore.joinVoice('ch-cam-6');
    const room = mocks.getLastRoom()!;

    await mediaStore.toggleCamera();
    const firstTrack = mocks.getLastCamTrack()!;
    expect(firstTrack.listenerCount()).toBe(1);

    // 1st unexpected ended -> triggers single automatic recovery after 300ms
    firstTrack.emitEnded();
    await vi.advanceTimersByTimeAsync(350);
    expect(room.localParticipant.setCameraEnabled).toHaveBeenCalledTimes(2);
    const secondTrack = mocks.getLastCamTrack()!;
    expect(secondTrack.id).not.toBe(firstTrack.id);

    // 2nd unexpected ended -> must NOT loop; closes cleanly + warns user
    secondTrack.emitEnded();
    await vi.advanceTimersByTimeAsync(400);
    expect(room.localParticipant.setCameraEnabled).toHaveBeenCalledTimes(2);
    expect(get(mediaStore).isCameraOn).toBe(false);
    expect(mocks.toastStore.warning).toHaveBeenCalledWith('Kamera bağlantısı koptu.');

    // Intentional turn-off must remove the ended listener before stopping track
    await mediaStore.toggleCamera();
    const thirdTrack = mocks.getLastCamTrack()!;
    expect(thirdTrack.listenerCount()).toBe(1);
    await mediaStore.toggleCamera();
    expect(thirdTrack.listenerCount()).toBe(0);
    expect(room.localParticipant.setCameraEnabled).toHaveBeenCalledTimes(3);
  });

  it('O3: EncryptionError ignores AV1/codec errors and rate-limits key refresh to a 20s cooldown', async () => {
    const { mediaStore } = await import('./media');
    await mediaStore.joinVoice('ch-cam-o3');

    const handlers = mocks.roomHandlers.get('encryptionError') ?? [];
    expect(handlers.length).toBe(1);

    // Codec error must NOT trigger key refresh
    handlers[0](new Error('av1 is not yet supported for end to end encryption'));
    await Promise.resolve();
    expect(mocks.mlsApi.callKey).not.toHaveBeenCalled();

    // Key/decrypt error triggers refresh once
    const decryptErr = Object.assign(new Error('missing key for participant'), { reason: 'missing_key' });
    handlers[0](decryptErr);
    await new Promise((r) => setTimeout(r, 20));
    expect(mocks.mlsApi.callKey).toHaveBeenCalledTimes(1);

    // Immediate repeat inside 20s cooldown must NOT trigger another refresh
    handlers[0](decryptErr);
    await new Promise((r) => setTimeout(r, 20));
    expect(mocks.mlsApi.callKey).toHaveBeenCalledTimes(1);
  });

  it('Y5: falls back to unconstrained { video: true } (capOpts === undefined) when all profiles throw OverconstrainedError', async () => {
    const { mediaStore } = await import('./media');
    await mediaStore.joinVoice('ch-cam-y5-over');
    const room = mocks.getLastRoom()!;

    mocks.setCameraImpl(async (_enabled, cap) => {
      if (cap !== undefined) {
        throw Object.assign(new Error('constraint unsupported'), { name: 'OverconstrainedError' });
      }
      const created = mocks.makeMockCamPub();
      mocks.setCurrentCamPub(created);
      room.localParticipant.isCameraEnabled = true;
      room.localParticipant.videoTrackPublications.set(created.trackSid, created);
      return created;
    });

    await mediaStore.toggleCamera();

    const calls = room.localParticipant.setCameraEnabled.mock.calls;
    expect(calls.length).toBeGreaterThanOrEqual(2);
    expect(calls[calls.length - 1][1]).toBeUndefined();
    expect(get(mediaStore).isCameraOn).toBe(true);
    expect(get(mediaStore).isCameraBusy).toBe(false);
  });

  it('Y5: debounced mute recovery cancels on unmute < 2.5s and recovers once after >= 2.5s mute', async () => {
    vi.useFakeTimers();
    const { mediaStore } = await import('./media');
    await mediaStore.joinVoice('ch-cam-y5-mute');
    const room = mocks.getLastRoom()!;

    await mediaStore.toggleCamera();
    const firstTrack = mocks.getLastCamTrack()!;
    expect(room.localParticipant.setCameraEnabled).toHaveBeenCalledTimes(1);

    // Brief mute (< 2.5s) followed by unmute must NOT trigger recovery.
    firstTrack.emitMute();
    await vi.advanceTimersByTimeAsync(1500);
    firstTrack.emitUnmute();
    await vi.advanceTimersByTimeAsync(2000);
    expect(room.localParticipant.setCameraEnabled).toHaveBeenCalledTimes(1);

    // Sustained mute (>= 2.5s) triggers single automatic recovery.
    firstTrack.emitMute();
    await vi.advanceTimersByTimeAsync(3000);
    expect(room.localParticipant.setCameraEnabled).toHaveBeenCalledTimes(2);
    const secondTrack = mocks.getLastCamTrack()!;
    expect(secondTrack.id).not.toBe(firstTrack.id);
  });
});
