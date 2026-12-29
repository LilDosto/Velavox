import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { get, writable } from 'svelte/store';

const tauriMocks = vi.hoisted(() => {
  const invoke = vi.fn(async (cmd: string, args?: unknown) => {
    if (cmd === 'join_voice_channel') {
      const ch = (args as { input?: { channelId?: string } })?.input?.channelId ?? 'ch-1';
      return {
        token: 'mock-lk-jwt',
        url: 'wss://lk.example.test',
        roomName: `channel-${ch}`,
        isE2ee: true,
        e2eeScope: 'X25519 + HKDF DM media E2EE',
        e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
        mlsEpoch: 0,
      };
    }
    return undefined;
  });

  const broadcastHandlers = new Set<(event: { payload: Record<string, unknown> }) => void>();
  const listen = vi.fn(async (eventName: string, cb: (event: { payload: Record<string, unknown> }) => void) => {
    if (eventName === 'veilanon:broadcast') {
      broadcastHandlers.add(cb);
      return () => {
        broadcastHandlers.delete(cb);
      };
    }
    return () => {};
  });

  return { invoke, listen, broadcastHandlers };
});

const soundMocks = vi.hoisted(() => ({
  startRing: vi.fn(),
  stopRing: vi.fn(),
  playSound: vi.fn(),
  stopSound: vi.fn(),
  unlockAudioEngine: vi.fn(),
}));

const livekitMocks = vi.hoisted(() => {
  const rooms: Array<{
    state: string;
    name: string;
    remoteParticipants: Map<string, { identity: string; sid: string; name?: string; metadata?: string; isMicrophoneEnabled?: boolean; isCameraEnabled?: boolean; isSpeaking?: boolean; audioTrackPublications?: Map<string, unknown>; videoTrackPublications?: Map<string, unknown>; trackPublications?: Map<string, unknown>; on?: () => void; off?: () => void }>;
    localParticipant: {
      sid: string;
      identity: string;
      name: string;
      isMicrophoneEnabled: boolean;
      isCameraEnabled: boolean;
      isScreenShareEnabled: boolean;
      isE2EEEnabled: boolean;
      audioTrackPublications: Map<string, unknown>;
      videoTrackPublications: Map<string, unknown>;
      trackPublications: Map<string, unknown>;
      setMicrophoneEnabled: ReturnType<typeof vi.fn>;
      setCameraEnabled: ReturnType<typeof vi.fn>;
      publishData: ReturnType<typeof vi.fn>;
    };
    emit: (event: string, ...args: unknown[]) => void;
    disconnect: ReturnType<typeof vi.fn>;
  }> = [];

  class MockRoom {
    state = 'disconnected';
    name = 'mock-room';
    listeners = new Map<string, Set<(...args: unknown[]) => void>>();
    remoteParticipants = new Map();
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
      setMicrophoneEnabled: vi.fn(async (enabled: boolean) => {
        this.localParticipant.isMicrophoneEnabled = enabled;
      }),
      setCameraEnabled: vi.fn(async (enabled: boolean) => {
        this.localParticipant.isCameraEnabled = enabled;
      }),
      publishData: vi.fn(async () => undefined),
    };

    constructor() {
      rooms.push(this as unknown as (typeof rooms)[number]);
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

    disconnect = vi.fn(async () => {
      this.state = 'disconnected';
    });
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
    width: number;
    height: number;
    encoding: { maxBitrate: number; maxFramerate: number };
    constructor(width: number, height: number, maxBitrate = 500_000, maxFramerate = 30) {
      this.width = width;
      this.height = height;
      this.encoding = { maxBitrate, maxFramerate };
    }
  }

  return { rooms, MockRoom, MockKeyProvider, MockVideoPreset };
});

vi.mock('@tauri-apps/api/core', () => ({
  invoke: tauriMocks.invoke,
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: tauriMocks.listen,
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
    Reconnecting: 'reconnecting',
    Reconnected: 'reconnected',
    Disconnected: 'disconnected',
    ConnectionQualityChanged: 'connectionQualityChanged',
    ParticipantMetadataChanged: 'participantMetadataChanged',
  },
  ParticipantEvent: {
    TrackMuted: 'trackMuted',
    TrackUnmuted: 'trackUnmuted',
  },
  Track: {
    Kind: { Audio: 'audio', Video: 'video' },
    Source: { Camera: 'camera', Microphone: 'microphone', ScreenShare: 'screen_share', ScreenShareAudio: 'screen_share_audio' },
  },
  AudioPresets: { speech: {} },
  VideoPresets: {
    h180: { resolution: { width: 320, height: 180 } },
    h360: { resolution: { width: 640, height: 360 } },
    h720: { resolution: { width: 1280, height: 720 } },
  },
  VideoQuality: { LOW: 0, MEDIUM: 1, HIGH: 2 },
}));

vi.mock('livekit-client/e2ee-worker?worker', () => ({
  default: class MockE2EEWorker {
    terminate() {}
  },
}));

vi.mock('$lib/utils/soundEngine', () => soundMocks);

vi.mock('$lib/stores/auth', () => ({
  authStore: writable({
    identity: {
      id: 'me-1',
      username: 'me',
      displayName: 'Me',
      avatarHash: null,
    },
  }),
}));

vi.mock('$lib/api/tauri', () => ({
  nativeMediaApi: {
    stopShare: vi.fn(async () => undefined),
  },
  settingsApi: {
    get: vi.fn(async () => ({
      soundCalls: true,
      noiseSuppression: 'off',
      pushToTalk: false,
    })),
    update: vi.fn(async () => undefined),
  },
  mlsApi: {
    callKey: vi.fn(async () => 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA='),
  },
  spaceApi: {
    list: vi.fn(async () => []),
  },
  channelApi: {
    list: vi.fn(async () => []),
  },
  dmApi: {
    list: vi.fn(async () => []),
    open: vi.fn(async () => ({ id: 'dm-1' })),
  },
}));

import {
  mediaStore,
  shouldApplyServerVoiceModeration,
  DIRECT_CALL_INVITE_RETRY_DELAYS_MS,
  DIRECT_CALL_TIMEOUT_MS,
} from './media';
import { callStore, incomingCall } from './call';
import { spaceStore, type Channel } from './spaces';
import { toastStore } from './notifications';

function installBrowserShims() {
  const store = new Map<string, string>();
  const mockStorage = {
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
    },
    configurable: true,
  });
}

function makeDmChannel(id = 'dm-1', peerId = 'peer-1'): Channel {
  return {
    id,
    spaceId: null,
    name: 'Peer One',
    channelType: 'dm',
    position: 0,
    isNsfw: false,
    isE2ee: true,
    unreadCount: 0,
    mentioned: false,
    mentionCount: 0,
    lastMessageId: null,
    lastReadMessageId: null,
    lastReadAt: 0,
    topic: null,
    slowModeSeconds: 0,
    avatarHash: null,
    peerId,
    onlineStatus: 'online',
    isPrivate: false,
  };
}

function makeVoiceChannel(id = 'vc-1', spaceId = 'sp-1'): Channel {
  return {
    id,
    spaceId,
    name: 'Genel Ses',
    channelType: 'voice',
    position: 0,
    isNsfw: false,
    isE2ee: false,
    unreadCount: 0,
    mentioned: false,
    mentionCount: 0,
    lastMessageId: null,
    lastReadMessageId: null,
    lastReadAt: 0,
    topic: null,
    slowModeSeconds: 0,
    avatarHash: null,
    peerId: null,
    onlineStatus: null,
    isPrivate: false,
  };
}

function emitBroadcast(payload: Record<string, unknown>) {
  for (const cb of tauriMocks.broadcastHandlers) {
    cb({ payload });
  }
}

function callSignalsOfKind(kind: string) {
  return tauriMocks.invoke.mock.calls
    .filter(([cmd, args]) => cmd === 'broadcast_call_signal' && (args as { input?: { kind?: string } })?.input?.kind === kind)
    .map(([, args]) => (args as { input: { kind: string; channelId: string; peerId: string; video: boolean; callId?: string } }).input);
}

describe('Paket 1: 1:1 call isolation, signaling & moderation guards', () => {
  beforeEach(async () => {
    vi.useFakeTimers();
    installBrowserShims();
    tauriMocks.invoke.mockClear();
    tauriMocks.listen.mockClear();
    tauriMocks.broadcastHandlers.clear();
    soundMocks.startRing.mockClear();
    soundMocks.stopRing.mockClear();
    soundMocks.playSound.mockClear();
    livekitMocks.rooms.length = 0;

    callStore.dispose();
    await mediaStore.leaveVoice();
    spaceStore.reset();
    for (const t of get(toastStore)) toastStore.remove(t.id);
    tauriMocks.invoke.mockClear();
    soundMocks.startRing.mockClear();
    soundMocks.stopRing.mockClear();
    soundMocks.playSound.mockClear();

    await callStore.init();
  });

  afterEach(async () => {
    callStore.dispose();
    await mediaStore.leaveVoice();
    vi.useRealTimers();
  });

  it('preserves directCallPeerId and direct_call mode when switching from a server voice channel', async () => {
    spaceStore.setChannels('sp-1', [makeVoiceChannel('vc-1', 'sp-1')]);
    spaceStore.setDmChannels([makeDmChannel('dm-1', 'peer-1')]);

    await mediaStore.joinVoice('vc-1');
    expect(get(mediaStore).callMode).toBe('voice_channel');

    const started = await mediaStore.startDirectCall('peer-1', 'dm-1', { video: false });
    expect(started).toBe(true);

    const state = get(mediaStore);
    expect(state.isInCall).toBe(true);
    expect(state.channelId).toBe('dm-1');
    expect(state.callMode).toBe('direct_call');
    expect(state.directCallPhase).toBe('ringing');
    expect(state.directCallPeerId).toBe('peer-1');
    expect(mediaStore.getCallPeerId()).toBe('peer-1');

    const joinCall = tauriMocks.invoke.mock.calls.find(
      ([cmd, args]) => cmd === 'join_voice_channel' && (args as { input?: { channelId?: string } })?.input?.channelId === 'dm-1',
    );
    expect((joinCall?.[1] as { input?: { isDirectCall?: boolean } })?.input?.isDirectCall).toBe(true);
  });

  it('never sends call_invite when leaveVoice cancels startDirectCall mid-join (abortIfStale)', async () => {
    spaceStore.setDmChannels([makeDmChannel('dm-1', 'peer-1')]);

    let releaseJoin!: () => void;
    const defaultImpl = tauriMocks.invoke.getMockImplementation()!;
    tauriMocks.invoke.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          releaseJoin = () =>
            resolve({
              token: 'mock-lk-jwt',
              url: 'wss://lk.example.test',
              roomName: 'channel-dm-1',
              isE2ee: true,
              e2eeScope: 'X25519 + HKDF DM media E2EE',
              e2eeKey: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
              mlsEpoch: 0,
            });
        }),
    );

    const pendingCall = mediaStore.startDirectCall('peer-1', 'dm-1');
    await Promise.resolve();
    await mediaStore.leaveVoice();
    releaseJoin();

    const started = await pendingCall;
    expect(started).toBe(false);
    expect(callSignalsOfKind('call_invite')).toHaveLength(0);

    tauriMocks.invoke.mockImplementation(defaultImpl);
  });

  it('retries call_invite at +3s/+7s with same callId and sends call_end + leaves at 35s timeout', async () => {
    spaceStore.setDmChannels([makeDmChannel('dm-1', 'peer-1')]);

    await mediaStore.startDirectCall('peer-1', 'dm-1');
    expect(callSignalsOfKind('call_invite')).toHaveLength(1);
    const firstCallId = callSignalsOfKind('call_invite')[0]?.callId;
    expect(firstCallId).toBeTruthy();

    await vi.advanceTimersByTimeAsync(DIRECT_CALL_INVITE_RETRY_DELAYS_MS[0]);
    expect(callSignalsOfKind('call_invite')).toHaveLength(2);
    expect(callSignalsOfKind('call_invite')[1]?.callId).toBe(firstCallId);

    await vi.advanceTimersByTimeAsync(DIRECT_CALL_INVITE_RETRY_DELAYS_MS[1] - DIRECT_CALL_INVITE_RETRY_DELAYS_MS[0]);
    expect(callSignalsOfKind('call_invite')).toHaveLength(3);
    expect(callSignalsOfKind('call_invite')[2]?.callId).toBe(firstCallId);

    const remainingMs = DIRECT_CALL_TIMEOUT_MS - DIRECT_CALL_INVITE_RETRY_DELAYS_MS[1];
    await vi.advanceTimersByTimeAsync(remainingMs);

    expect(callSignalsOfKind('call_end')).toHaveLength(1);
    expect(callSignalsOfKind('call_end')[0]?.callId).toBe(firstCallId);
    expect(get(mediaStore).isInCall).toBe(false);
    expect(get(mediaStore).callMode).toBe('idle');
    expect(get(toastStore).some((t) => t.message.includes('Cevap yok'))).toBe(true);
  });

  it('transitions to connected on call_accept and on legacy ParticipantConnected, cancelling 35s timeout', async () => {
    spaceStore.setDmChannels([makeDmChannel('dm-1', 'peer-1')]);

    await mediaStore.startDirectCall('peer-1', 'dm-1');
    const callId = callSignalsOfKind('call_invite')[0]?.callId;

    emitBroadcast({
      type: 'call_accept',
      channelId: 'dm-1',
      targetId: 'me-1',
      fromUserId: 'peer-1',
      video: false,
      callId,
    });

    expect(get(mediaStore).directCallPhase).toBe('connected');
    await vi.advanceTimersByTimeAsync(DIRECT_CALL_TIMEOUT_MS + 1_000);
    expect(get(mediaStore).isInCall).toBe(true);
    expect(callSignalsOfKind('call_end')).toHaveLength(0);

    // Separate check for <= v1.2.13 peers that connect to LiveKit without sending call_accept
    await mediaStore.leaveVoice();
    tauriMocks.invoke.mockClear();
    await mediaStore.startDirectCall('peer-1', 'dm-1');
    expect(get(mediaStore).directCallPhase).toBe('ringing');

    const activeRoom = livekitMocks.rooms[livekitMocks.rooms.length - 1];
    activeRoom.emit('participantConnected', { identity: 'peer-1', sid: 'peer-sid' });
    expect(get(mediaStore).directCallPhase).toBe('connected');

    await vi.advanceTimersByTimeAsync(DIRECT_CALL_TIMEOUT_MS + 1_000);
    expect(callSignalsOfKind('call_end')).toHaveLength(0);
  });

  it('merges simultaneous same-channel glare without sending call_decline', async () => {
    spaceStore.setDmChannels([makeDmChannel('dm-1', 'peer-1')]);

    await mediaStore.startDirectCall('peer-1', 'dm-1');
    emitBroadcast({
      type: 'call_invite',
      channelId: 'dm-1',
      targetId: 'me-1',
      fromUserId: 'peer-1',
      fromUsername: 'peer1',
      fromDisplayName: 'Peer One',
      video: false,
      callId: 'peer-glare-call-1',
    });

    expect(callSignalsOfKind('call_decline')).toHaveLength(0);
    expect(callSignalsOfKind('call_accept')).toHaveLength(1);
    expect(get(mediaStore).isInCall).toBe(true);
    expect(get(mediaStore).directCallPhase).toBe('connected');
  });

  it('deduplicates repeated call_invite retries and ignores call_decline/call_end for another targetId', async () => {
    emitBroadcast({
      type: 'call_invite',
      channelId: 'dm-1',
      targetId: 'me-1',
      fromUserId: 'peer-1',
      fromUsername: 'peer1',
      fromDisplayName: 'Peer One',
      video: false,
      callId: 'retry-call-1',
    });
    expect(get(incomingCall)?.callId).toBe('retry-call-1');

    // Retry while ringing must not reset banner or re-trigger sound
    await vi.advanceTimersByTimeAsync(100);
    soundMocks.startRing.mockClear();
    emitBroadcast({
      type: 'call_invite',
      channelId: 'dm-1',
      targetId: 'me-1',
      fromUserId: 'peer-1',
      fromUsername: 'peer1',
      fromDisplayName: 'Peer One',
      video: false,
      callId: 'retry-call-1',
    });
    expect(soundMocks.startRing).not.toHaveBeenCalled();

    // Decline once -> duplicate retry with same callId must be ignored
    callStore.decline();
    expect(get(incomingCall)).toBeNull();
    expect(callSignalsOfKind('call_decline')).toHaveLength(1);

    emitBroadcast({
      type: 'call_invite',
      channelId: 'dm-1',
      targetId: 'me-1',
      fromUserId: 'peer-1',
      fromUsername: 'peer1',
      fromDisplayName: 'Peer One',
      video: false,
      callId: 'retry-call-1',
    });
    expect(get(incomingCall)).toBeNull();

    // Active outgoing call ignores call_decline/call_end addressed to someone else
    spaceStore.setDmChannels([makeDmChannel('dm-1', 'peer-1')]);
    await mediaStore.startDirectCall('peer-1', 'dm-1');
    emitBroadcast({
      type: 'call_decline',
      channelId: 'dm-1',
      targetId: 'other-user',
      fromUserId: 'peer-1',
      video: false,
    });
    emitBroadcast({
      type: 'call_end',
      channelId: 'dm-1',
      targetId: 'other-user',
      fromUserId: 'peer-1',
      video: false,
    });
    expect(get(mediaStore).isInCall).toBe(true);
  });

  it('shows incoming 1:1 call while in a server voice channel and cleanly switches on accept', async () => {
    spaceStore.setChannels('sp-1', [makeVoiceChannel('vc-1', 'sp-1')]);
    await mediaStore.joinVoice('vc-1');
    expect(get(mediaStore).callMode).toBe('voice_channel');

    emitBroadcast({
      type: 'call_invite',
      channelId: 'dm-9',
      targetId: 'me-1',
      fromUserId: 'peer-9',
      fromUsername: 'peer9',
      fromDisplayName: 'Peer Nine',
      video: false,
      callId: 'incoming-while-vc',
    });

    expect(callSignalsOfKind('call_decline')).toHaveLength(0);
    expect(get(incomingCall)?.channelId).toBe('dm-9');

    await callStore.accept();
    const state = get(mediaStore);
    expect(state.isInCall).toBe(true);
    expect(state.channelId).toBe('dm-9');
    expect(state.callMode).toBe('direct_call');
    expect(state.directCallPhase).toBe('connected');
    expect(state.directCallPeerId).toBe('peer-9');
    expect(callSignalsOfKind('call_accept')).toHaveLength(1);
    expect(tauriMocks.invoke).toHaveBeenCalledWith('leave_voice_channel');
  });

  it('blocks server voice moderation during 1:1 direct calls and across mismatched spaces', async () => {
    const vc = makeVoiceChannel('vc-1', 'sp-1');
    const dm = makeDmChannel('dm-1', 'peer-1');
    const channelsBySpace = { 'sp-1': [vc] };
    spaceStore.setChannels('sp-1', [vc]);
    spaceStore.setDmChannels([dm]);

    // 1. Guard rejects direct_call
    expect(
      shouldApplyServerVoiceModeration(
        { isInCall: true, callMode: 'direct_call', channelId: 'dm-1' },
        channelsBySpace,
        'sp-1',
      ),
    ).toBe(false);

    // 2. Guard rejects mismatched spaceId in voice_channel
    expect(
      shouldApplyServerVoiceModeration(
        { isInCall: true, callMode: 'voice_channel', channelId: 'vc-1' },
        channelsBySpace,
        'sp-other',
      ),
    ).toBe(false);

    // 3. Guard accepts matching voice_channel
    expect(
      shouldApplyServerVoiceModeration(
        { isInCall: true, callMode: 'voice_channel', channelId: 'vc-1' },
        channelsBySpace,
        'sp-1',
      ),
    ).toBe(true);

    // 4. applyServerVoiceModeration is a no-op during direct_call
    await mediaStore.startDirectCall('peer-1', 'dm-1');
    await mediaStore.applyServerVoiceModeration('disconnect', 'EvilMod', 'sp-1');
    expect(get(mediaStore).isInCall).toBe(true);
    expect(get(mediaStore).callMode).toBe('direct_call');
  });
});
