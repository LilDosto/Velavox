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
  let failNextConnect = false;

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
    };
    on = vi.fn();
    off = vi.fn();
    removeAllListeners = vi.fn();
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

  return {
    invoke,
    MockRoom,
    MockWorker,
    MockKeyProvider,
    createdScreenTracks,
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
    callKey: vi.fn(async () => 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA='),
  },
}));
vi.mock('$lib/utils/soundEngine', () => ({
  playSound: vi.fn(),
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

  it('stops newly created screen tracks when room changes during createScreenTracks await', async () => {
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

    const sharePromise = mediaStore.startScreenShare({ audio: false });
    // Yield once so createScreenTracks is awaited
    await Promise.resolve();
    await mediaStore.leaveVoice();

    const track = {
      source: 'screen_share',
      kind: 'video',
      stop: vi.fn(),
      mediaStreamTrack: {
        stop: vi.fn(),
        contentHint: '',
        onended: null,
        getSettings: () => ({}),
      },
    };
    mocks.resolveScreenTracks([track]);
    await sharePromise;

    expect(track.stop).toHaveBeenCalled();
    expect(track.mediaStreamTrack.stop).toHaveBeenCalled();
    expect(get(mediaStore).isScreenSharing).toBe(false);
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
});
