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

function createDeferred<T = void>() {
  let resolve!: (val: T) => void;
  let reject!: (err: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const soundMocks = vi.hoisted(() => ({
  playSound: vi.fn(),
  startRing: vi.fn(),
  stopRing: vi.fn(),
}));

const testHooks = vi.hoisted(() => ({
  micGate: null as { promise: Promise<void>; resolve: () => void } | null,
  lastRoom: null as any,
  micStarted: false,
}));

const tauriMocks = vi.hoisted(() => ({
  invoke: vi.fn(async (cmd: string, args?: unknown) => {
    if (cmd === 'join_voice_channel') {
      const ch = (args as { input?: { channelId?: string } })?.input?.channelId ?? 'ch-voice-1';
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
    options: Record<string, unknown>;
    listeners = new Map<string, Set<(...args: unknown[]) => void>>();
    remoteParticipants = new Map<string, any>();
    micPub: any = null;

    localParticipant = {
      sid: 'local-sid',
      identity: 'me-1',
      name: 'Me',
      isLocal: true,
      isMicrophoneEnabled: false,
      isCameraEnabled: false,
      isScreenShareEnabled: false,
      isE2EEEnabled: false,
      audioTrackPublications: new Map(),
      videoTrackPublications: new Map(),
      trackPublications: new Map(),
      getTrackPublication: (source: string) => (source === 'microphone' ? this.micPub : undefined),
      unpublishTrack: vi.fn(async () => {
        this.micPub = null;
        this.localParticipant.isMicrophoneEnabled = false;
      }),
      setMicrophoneEnabled: vi.fn(async (enabled: boolean) => {
        testHooks.micStarted = true;
        if (!enabled) {
          this.localParticipant.isMicrophoneEnabled = false;
          return null;
        }
        if (testHooks.micGate) {
          await testHooks.micGate.promise;
        }
        const msTrack = {
          readyState: 'live',
          stop: vi.fn(),
          addEventListener: vi.fn(),
          removeEventListener: vi.fn(),
        };
        this.micPub = {
          source: 'microphone',
          trackSid: 'mic-1',
          isMuted: false,
          track: { mediaStreamTrack: msTrack },
          audioTrack: {
            mediaStreamTrack: msTrack,
            applyConstraints: vi.fn(async () => {}),
            getProcessor: () => null,
            stopProcessor: vi.fn(async () => {}),
            setAudioContext: vi.fn(),
            setProcessor: vi.fn(async () => {}),
          },
        };
        this.localParticipant.isMicrophoneEnabled = true;
        return this.micPub;
      }),
      setCameraEnabled: vi.fn(async () => undefined),
      publishData: vi.fn(async () => undefined),
    };

    constructor(opts: Record<string, unknown> = {}) {
      this.options = opts;
      testHooks.lastRoom = this;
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
    emit(event: string, ...args: unknown[]) {
      for (const cb of this.listeners.get(event) ?? []) {
        cb(...args);
      }
    }
    async connect() {
      this.state = 'connected';
    }
    async setE2EEEnabled(enabled: boolean) {
      this.localParticipant.isE2EEEnabled = enabled;
    }
    async startAudio() {}
    async switchActiveDevice() {}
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
  ConnectionQuality: { Excellent: 'excellent', Good: 'good', Poor: 'poor', Lost: 'lost', Unknown: 'unknown' },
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
    Reconnecting: 'reconnecting',
    Reconnected: 'reconnected',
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
  AudioPresets: { speech: {} },
  VideoPresets: {
    h180: { resolution: { width: 320, height: 180 } },
    h360: { resolution: { width: 640, height: 360 } },
    h720: { resolution: { width: 1280, height: 720 } },
  },
  VideoQuality: { LOW: 0, MEDIUM: 1, HIGH: 2 },
}));

vi.mock('$lib/api/tauri', () => ({
  nativeMediaApi: {
    stopShare: vi.fn(async () => undefined),
  },
  settingsApi: {
    get: vi.fn(async () => ({
      inputDeviceId: null,
      outputDeviceId: null,
      noiseSuppression: 'rnnoise',
      pushToTalk: false,
      soundCalls: true,
    })),
    update: vi.fn(async () => undefined),
  },
  mlsApi: {
    callKey: vi.fn(async () => 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA='),
  },
  voiceApi: {
    broadcastSignal: vi.fn(async () => undefined),
    getStates: vi.fn(async () => ({})),
  },
}));

vi.mock('$lib/stores/auth', () => {
  const { writable } = require('svelte/store');
  return {
    authStore: writable({
      identity: { id: 'me-1', username: 'me', displayName: 'Me' },
    }),
  };
});

vi.mock('$lib/stores/spaces', () => {
  const { writable } = require('svelte/store');
  return {
    spaceStore: writable({
      spaces: [],
      channelsBySpace: {},
      dmChannels: [],
    }),
  };
});

vi.mock('$lib/stores/toast', () => ({
  toastStore: { info: vi.fn(), warning: vi.fn(), error: vi.fn(), success: vi.fn() },
}));

vi.mock('$lib/utils/soundEngine', () => soundMocks);

vi.mock('$lib/audio', () => ({
  AiNoiseSuppressionProcessor: class {
    updateConfig() {}
    getStatus() {
      return { requestedMode: 'rnnoise', activeEngine: 'rnnoise' };
    }
    async destroy() {}
  },
  buildMicrophoneCaptureOptions: () => ({
    deviceId: { ideal: 'default' },
    echoCancellation: true,
    noiseSuppression: false,
    autoGainControl: true,
    channelCount: 1,
  }),
  isAiNoiseSuppressionMode: () => true,
  preloadNoiseSuppressionAssets: () => {},
  resolveNoiseSuppressionMode: () => 'rnnoise',
  syncNoiseSuppressionProcessor: vi.fn(async () => undefined),
}));

import { mediaStore } from './media';

async function waitFor(predicate: () => boolean, maxTicks = 50): Promise<void> {
  for (let i = 0; i < maxTicks; i++) {
    if (predicate()) return;
    await new Promise((r) => setTimeout(r, 5));
  }
}

describe('mediaStore join & switch SFX timing', () => {
  beforeEach(async () => {
    testHooks.micGate = null;
    testHooks.lastRoom = null;
    testHooks.micStarted = false;
    await mediaStore.leaveVoice();
    soundMocks.playSound.mockClear();
  });

  afterEach(async () => {
    if (testHooks.micGate) {
      testHooks.micGate.resolve();
      testHooks.micGate = null;
    }
    await mediaStore.leaveVoice();
  });

  it('plays join SFX immediately on room connect before slow microphone/AI-NS setup finishes, and only once', async () => {
    const micGate = createDeferred<void>();
    testHooks.micGate = micGate;

    const joinPromise = mediaStore.joinVoice('ch-voice-1');

    // Wait until the room is connected and mic capture has started (still blocked on micGate).
    await waitFor(() => get(mediaStore).connectionState === 'connected' && testHooks.micStarted);

    // Join SFX must have ALREADY fired while microphone + AI NS are still initializing.
    expect(soundMocks.playSound).toHaveBeenCalledTimes(1);
    expect(soundMocks.playSound).toHaveBeenCalledWith('join');

    // Finish microphone initialization and let joinVoice complete.
    micGate.resolve();
    const ok = await joinPromise;
    expect(ok).toBe(true);

    // Must NOT play a second duplicate join SFX at the end of joinVoice.
    expect(soundMocks.playSound).toHaveBeenCalledTimes(1);
  });

  it('plays userMoved SFX immediately on channel switch before microphone finishes, and only once', async () => {
    await mediaStore.joinVoice('ch-voice-1');
    soundMocks.playSound.mockClear();
    testHooks.micStarted = false;

    const micGate = createDeferred<void>();
    testHooks.micGate = micGate;

    const switchPromise = mediaStore.switchVoiceChannel('ch-voice-2');

    await waitFor(
      () =>
        get(mediaStore).channelId === 'ch-voice-2' &&
        get(mediaStore).connectionState === 'connected' &&
        testHooks.micStarted,
    );

    expect(soundMocks.playSound).toHaveBeenCalledTimes(1);
    expect(soundMocks.playSound).toHaveBeenCalledWith('userMoved');

    micGate.resolve();
    const ok = await switchPromise;
    expect(ok).toBe(true);
    expect(soundMocks.playSound).toHaveBeenCalledTimes(1);
  });

  it('ignores localParticipant ParticipantConnected echoes while still playing join for remote peers', async () => {
    await mediaStore.joinVoice('ch-voice-1');
    expect(soundMocks.playSound).toHaveBeenCalledTimes(1);
    expect(soundMocks.playSound).toHaveBeenLastCalledWith('join');

    const activeRoom = testHooks.lastRoom;
    expect(activeRoom).toBeTruthy();

    // Local echo (matching local identity / isLocal) must NOT trigger a second join SFX.
    activeRoom.emit('participantConnected', {
      sid: 'local-sid',
      identity: 'me-1',
      isLocal: true,
      on: vi.fn(),
      off: vi.fn(),
      audioTrackPublications: new Map(),
      videoTrackPublications: new Map(),
    });
    expect(soundMocks.playSound).toHaveBeenCalledTimes(1);

    // A genuine remote participant joining DOES play the join SFX.
    activeRoom.emit('participantConnected', {
      sid: 'remote-sid',
      identity: 'peer-2',
      isLocal: false,
      on: vi.fn(),
      off: vi.fn(),
      audioTrackPublications: new Map(),
      videoTrackPublications: new Map(),
    });
    expect(soundMocks.playSound).toHaveBeenCalledTimes(2);
    expect(soundMocks.playSound).toHaveBeenLastCalledWith('join');
  });
});
