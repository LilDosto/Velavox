import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { get } from 'svelte/store';

function installGlobals() {
  const store = new Map<string, string>();
  const mockStorage: Storage = {
    get length() {
      return store.size;
    },
    key: (i: number) => [...store.keys()][i] ?? null,
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => {
      store.set(k, v);
    },
    removeItem: (k: string) => {
      store.delete(k);
    },
    clear: () => {
      store.clear();
    },
  };
  Object.defineProperty(globalThis, 'localStorage', { value: mockStorage, configurable: true });
  Object.defineProperty(globalThis, 'window', {
    value: {
      __TAURI_INTERNALS__: {},
      localStorage: mockStorage,
      addEventListener() {},
      removeEventListener() {},
      dispatchEvent() {
        return true;
      },
    },
    configurable: true,
  });
}

installGlobals();

const testState = vi.hoisted(() => ({
  savedInputDeviceId: null as string | null,
  failingDeviceIds: new Set<string>(),
  captureCalls: [] as Array<{ effectiveDeviceId: unknown; passedDeviceId: unknown }>,
  unpublishCalls: 0,
  stopProcessorCalls: 0,
  switchActiveDeviceCalls: [] as string[],
}));

const tauriMocks = vi.hoisted(() => ({
  invoke: vi.fn(async (cmd: string, args?: unknown) => {
    if (cmd === 'join_voice_channel') {
      const ch = (args as { input?: { channelId?: string } })?.input?.channelId ?? 'ch-1';
      return {
        token: 'mock-lk-jwt',
        url: 'wss://lk.example.test',
        roomName: `channel-${ch}`,
        isE2ee: true,
        e2eeScope: 'MLS media E2EE',
        e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
        mlsEpoch: 0,
      };
    }
    return undefined;
  }),
  listen: vi.fn(async () => () => {}),
}));

const livekitMocks = vi.hoisted(() => {
  class MockRoom {
    state = 'disconnected';
    name = 'mock-room';
    options: { audioCaptureDefaults?: { deviceId?: unknown } };
    listeners = new Map<string, Set<(...args: unknown[]) => void>>();
    remoteParticipants = new Map();
    micPub: any = null;

    localParticipant = {
      sid: 'local-sid',
      identity: 'me-1',
      name: 'Me',
      isMicrophoneEnabled: false,
      isCameraEnabled: false,
      isScreenShareEnabled: false,
      isE2EEEnabled: false,
      audioTrackPublications: new Map(),
      videoTrackPublications: new Map(),
      trackPublications: new Map(),
      getTrackPublication: (source: string) => {
        if (source === 'microphone') return this.micPub;
        return undefined;
      },
      unpublishTrack: vi.fn(async () => {
        testState.unpublishCalls += 1;
        this.micPub = null;
        this.localParticipant.isMicrophoneEnabled = false;
      }),
      setMicrophoneEnabled: vi.fn(async (enabled: boolean, opts?: { deviceId?: unknown }) => {
        if (!enabled) {
          this.localParticipant.isMicrophoneEnabled = false;
          if (this.micPub) this.micPub.isMuted = true;
          return this.micPub;
        }
        // Simulate LiveKit SDK mergeDefaultOptions behavior: missing/undefined
        // opts.deviceId inherits room.options.audioCaptureDefaults.deviceId!
        const effectiveDeviceId =
          opts?.deviceId !== undefined
            ? opts.deviceId
            : this.options.audioCaptureDefaults?.deviceId;
        testState.captureCalls.push({
          effectiveDeviceId,
          passedDeviceId: opts?.deviceId,
        });

        const exactId =
          typeof effectiveDeviceId === 'object' && effectiveDeviceId && 'exact' in effectiveDeviceId
            ? String((effectiveDeviceId as { exact: string }).exact)
            : null;
        const targetKey = exactId ?? 'default';
        if (testState.failingDeviceIds.has(targetKey)) {
          throw Object.assign(new Error(`Device ${targetKey} not found`), { name: 'NotFoundError' });
        }

        const processor = {
          getStatus: () => ({ requestedMode: 'webrtc', activeEngine: 'webrtc' }),
          updateConfig: () => {},
          destroy: vi.fn(async () => {}),
        };
        const msTrack = {
          readyState: 'live',
          stop: vi.fn(() => {
            msTrack.readyState = 'ended';
          }),
          addEventListener: vi.fn(),
          removeEventListener: vi.fn(),
        };
        this.micPub = {
          source: 'microphone',
          trackSid: `mic-${targetKey}`,
          isMuted: false,
          track: { mediaStreamTrack: msTrack },
          audioTrack: {
            mediaStreamTrack: msTrack,
            applyConstraints: vi.fn(async () => {}),
            getProcessor: () => (this.micPub?._hasProc ? processor : null),
            stopProcessor: vi.fn(async () => {
              testState.stopProcessorCalls += 1;
              if (this.micPub) this.micPub._hasProc = false;
            }),
            setAudioContext: vi.fn(),
            setProcessor: vi.fn(async () => {
              if (this.micPub) this.micPub._hasProc = true;
            }),
          },
          _hasProc: true,
        };
        this.localParticipant.isMicrophoneEnabled = true;
        return this.micPub;
      }),
      setCameraEnabled: vi.fn(async () => undefined),
      publishData: vi.fn(async () => undefined),
    };

    constructor(opts?: { audioCaptureDefaults?: { deviceId?: unknown } }) {
      this.options = {
        audioCaptureDefaults: opts?.audioCaptureDefaults
          ? { ...opts.audioCaptureDefaults }
          : undefined,
      };
    }

    on(event: string, cb: (...args: unknown[]) => void) {
      let set = this.listeners.get(event);
      if (!set) {
        set = new Set();
        this.listeners.set(event, set);
      }
      set.add(cb);
    }
    off(event: string, cb: (...args: unknown[]) => void) {
      this.listeners.get(event)?.delete(cb);
    }
    async connect() {
      this.state = 'connected';
    }
    async setE2EEEnabled(enabled: boolean) {
      this.localParticipant.isE2EEEnabled = enabled;
    }
    async startAudio() {}
    async switchActiveDevice(kind: string, deviceId: string) {
      if (kind === 'audioinput') {
        testState.switchActiveDeviceCalls.push(deviceId);
        if (testState.failingDeviceIds.has(deviceId)) {
          throw Object.assign(new Error(`Switch to ${deviceId} failed`), { name: 'NotFoundError' });
        }
      }
    }
    disconnect = vi.fn(async () => {
      this.state = 'disconnected';
    });
    removeAllListeners() {
      this.listeners.clear();
    }
  }

  class MockKeyProvider {
    private options = { ratchetWindowSize: 8 };
    getOptions() {
      return this.options;
    }
    onSetEncryptionKey() {}
    async setKey() {}
  }

  class MockVideoPreset {
    constructor(public width: number, public height: number) {}
  }

  return { MockRoom, MockKeyProvider, MockVideoPreset };
});

vi.mock('@tauri-apps/api/core', () => ({ invoke: tauriMocks.invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: tauriMocks.listen }));
vi.mock('livekit-client/e2ee-worker?worker', () => ({
  default: class MockWorker {
    terminate() {}
  },
}));
vi.mock('livekit-client', () => ({
  Room: livekitMocks.MockRoom,
  ExternalE2EEKeyProvider: livekitMocks.MockKeyProvider,
  VideoPreset: livekitMocks.MockVideoPreset,
  ConnectionQuality: {
    Excellent: 'excellent',
    Good: 'good',
    Poor: 'poor',
    Lost: 'lost',
    Unknown: 'unknown',
  },
  RoomEvent: {
    LocalTrackPublished: 'localTrackPublished',
    LocalTrackUnpublished: 'localTrackUnpublished',
    TrackMuted: 'trackMuted',
    TrackUnmuted: 'trackUnmuted',
    ParticipantEncryptionStatusChanged: 'participantEncryptionStatusChanged',
    EncryptionError: 'encryptionError',
    ActiveSpeakersChanged: 'activeSpeakersChanged',
    DataReceived: 'dataReceived',
    TrackSubscribed: 'trackSubscribed',
    TrackUnsubscribed: 'trackUnsubscribed',
    ParticipantConnected: 'participantConnected',
    ParticipantDisconnected: 'participantDisconnected',
    ConnectionStateChanged: 'connectionStateChanged',
    ConnectionQualityChanged: 'connectionQualityChanged',
    Disconnected: 'disconnected',
  },
  ParticipantEvent: { IsSpeakingChanged: 'isSpeakingChanged' },
  Track: {
    Kind: { Audio: 'audio', Video: 'video' },
    Source: {
      Camera: 'camera',
      Microphone: 'microphone',
      ScreenShare: 'screen_share',
      ScreenShareAudio: 'screen_share_audio',
    },
  },
  AudioPresets: { musicHighQualityStereo: {} },
  VideoPresets: {
    h720: { resolution: { width: 1280, height: 720, frameRate: 30 } },
  },
  VideoQuality: { LOW: 0, MEDIUM: 1, HIGH: 2 },
}));

vi.mock('$lib/api/tauri', () => ({
  nativeMediaApi: {
    stopShare: vi.fn(async () => undefined),
  },
  settingsApi: {
    get: vi.fn(async () => ({
      inputDeviceId: testState.savedInputDeviceId,
      noiseSuppressionMode: 'webrtc',
      echoCancellation: true,
      autoGainControl: true,
      pushToTalk: false,
      outputVolume: 100,
    })),
    update: vi.fn(async () => {}),
  },
  mlsApi: {
    callKey: vi.fn(async () => 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA='),
  },
}));

vi.mock('$lib/stores/notifications', () => ({
  toastStore: {
    info: vi.fn(),
    success: vi.fn(),
    warning: vi.fn(),
    error: vi.fn(),
  },
}));

vi.mock('$lib/stores/spaces', () => {
  const { writable } = require('svelte/store');
  return {
    spaceStore: writable({
      spaces: [],
      channelsBySpace: {},
      dmChannels: [{ id: 'ch-dm-1', channelType: 'dm', peerId: 'peer-1', name: 'Peer 1' }],
    }),
  };
});

vi.mock('$lib/utils/soundEngine', () => ({ playSound: vi.fn() }));

vi.mock('$lib/audio', () => ({
  AiNoiseSuppressionProcessor: class {
    updateConfig() {}
    getStatus() {
      return { requestedMode: 'webrtc', activeEngine: 'webrtc' };
    }
    async destroy() {}
  },
  buildMicrophoneCaptureOptions: (s?: { inputDeviceId?: string | null } | null) => ({
    deviceId:
      s?.inputDeviceId && s.inputDeviceId !== 'default'
        ? { exact: s.inputDeviceId }
        : { ideal: 'default' },
    echoCancellation: true,
    noiseSuppression: true,
    autoGainControl: true,
    channelCount: 1,
  }),
  isAiNoiseSuppressionMode: () => false,
  preloadNoiseSuppressionAssets: () => {},
  resolveNoiseSuppressionMode: () => 'webrtc',
}));

import { mediaStore } from './media';

describe('mediaStore microphone fallback and device switching', () => {
  beforeEach(async () => {
    await mediaStore.leaveVoice();
    testState.savedInputDeviceId = null;
    testState.failingDeviceIds.clear();
    testState.captureCalls = [];
    testState.unpublishCalls = 0;
    testState.stopProcessorCalls = 0;
    testState.switchActiveDeviceCalls = [];
    vi.clearAllMocks();
  });

  afterEach(async () => {
    await mediaStore.leaveVoice();
  });

  it('clears stale exact audioCaptureDefaults.deviceId so fallback reaches { ideal: "default" } cleanly', async () => {
    testState.savedInputDeviceId = 'dead-mic';
    testState.failingDeviceIds.add('dead-mic');

    await mediaStore.joinVoice('ch-mic-1');

    expect(testState.captureCalls.length).toBeGreaterThanOrEqual(2);
    expect(testState.captureCalls[0].effectiveDeviceId).toEqual({ exact: 'dead-mic' });
    expect(testState.captureCalls[1].effectiveDeviceId).toEqual({ ideal: 'default' });

    const room = mediaStore.getRoom() as unknown as {
      options: { audioCaptureDefaults?: { deviceId?: unknown } };
    };
    expect(room.options.audioCaptureDefaults?.deviceId).toEqual({ ideal: 'default' });
    const st = get(mediaStore);
    expect(st.micUnavailable).toBe(false);
    expect(st.micError).toBeNull();
    expect(st.isMuted).toBe(false);
  });

  it('opens a working microphone when switching devices after initial micUnavailable failure without user mute', async () => {
    testState.savedInputDeviceId = 'dead-mic';
    testState.failingDeviceIds.add('dead-mic');
    testState.failingDeviceIds.add('default');

    await mediaStore.joinVoice('ch-mic-2');

    let st = get(mediaStore);
    expect(st.micUnavailable).toBe(true);
    expect(st.micError).toBeTruthy();
    expect(st.isMuted).toBe(true);

    // Plug in / pick a working USB microphone while unmuted-by-intent
    testState.savedInputDeviceId = 'usb-mic-2';
    const switched = await mediaStore.switchActiveDevice('audioinput', 'usb-mic-2');
    expect(switched).toBe(true);

    st = get(mediaStore);
    expect(st.micUnavailable).toBe(false);
    expect(st.micError).toBeNull();
    expect(st.isMuted).toBe(false);
    expect(testState.captureCalls.some((c) => JSON.stringify(c.effectiveDeviceId) === JSON.stringify({ exact: 'usb-mic-2' }))).toBe(true);
  });

  it('never turns mic on when user intentionally muted, while updating audioCaptureDefaults for next unmute or default switch', async () => {
    await mediaStore.joinVoice('ch-mic-3');
    await mediaStore.toggleMute();
    testState.captureCalls = [];

    testState.savedInputDeviceId = 'usb-mic-2';
    const switched = await mediaStore.switchActiveDevice('audioinput', 'usb-mic-2');
    expect(switched).toBe(true);
    expect(get(mediaStore).isMuted).toBe(true);
    expect(testState.captureCalls).toHaveLength(0);

    const room = mediaStore.getRoom() as unknown as {
      options: { audioCaptureDefaults?: { deviceId?: unknown } };
    };
    expect(room.options.audioCaptureDefaults?.deviceId).toEqual({ exact: 'usb-mic-2' });

    // Switching back to system default clears exact deviceId constraint
    testState.savedInputDeviceId = null;
    await mediaStore.switchActiveDevice('audioinput', null);
    expect(room.options.audioCaptureDefaults?.deviceId).toEqual({ ideal: 'default' });
  });

  it('detaches active processor before switching live hardware microphone', async () => {
    await mediaStore.joinVoice('ch-mic-4');
    const room = mediaStore.getRoom() as unknown as { micPub: { _hasProc: boolean } };
    room.micPub._hasProc = true;
    const beforeSwitch = testState.stopProcessorCalls;

    testState.savedInputDeviceId = 'usb-mic-2';
    const switched = await mediaStore.switchActiveDevice('audioinput', 'usb-mic-2');
    expect(switched).toBe(true);
    expect(testState.stopProcessorCalls).toBeGreaterThan(beforeSwitch);
    expect(testState.switchActiveDeviceCalls).toContain('usb-mic-2');
  });
});
