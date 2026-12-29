import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { get } from 'svelte/store';

const tauriMocks = vi.hoisted(() => {
  const invoke = vi.fn(async (_cmd: string, _args?: unknown): Promise<unknown> => undefined);
  const listen = vi.fn(async (_ev: string, _cb: unknown) => () => {});
  return { invoke, listen };
});

vi.mock('@tauri-apps/api/core', () => ({ invoke: tauriMocks.invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: tauriMocks.listen }));
vi.mock('livekit-client/e2ee-worker?worker', () => ({
  default: class {
    terminate = vi.fn();
    postMessage = vi.fn();
  },
}));
vi.mock('$lib/api/tauri', () => ({
  nativeMediaApi: {
    stopShare: vi.fn(async () => undefined),
  },
  settingsApi: {
    get: vi.fn(async () => ({
      audioInputDeviceId: null,
      audioOutputDeviceId: null,
      videoDeviceId: null,
      noiseSuppression: 'off',
      echoCancellation: true,
      autoGainControl: true,
      soundCalls: false,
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

import {
  registerSessionCleanup,
  runSessionCleanup,
} from './sessionCleanup';
import {
  allowIncomingSoundboardEvent,
  resetIncomingSoundboardRateLimit,
  INCOMING_SENDER_COOLDOWN_MS,
  INCOMING_GLOBAL_WINDOW_MS,
  INCOMING_GLOBAL_MAX_PLAYS,
} from './soundboard';
import {
  mediaStatsStore,
  mediaSpeakingStore,
  mediaCallActiveStore,
  updateMediaStats,
  setLocalSpeaking,
  setRemoteSpeakerIds,
  isRemoteSpeaking,
  resetMediaLiveState,
} from './mediaLiveState';
import { shouldApplyServerVoiceModeration } from '$lib/utils/voiceModeration';

describe('Phase 4 — P1-6 session cleanup registry', () => {
  it('invokes registered teardown hooks and isolates throwing hooks', () => {
    const order: string[] = [];
    const unregA = registerSessionCleanup('test-throw', () => {
      order.push('throw');
      throw new Error('boom');
    });
    const unregB = registerSessionCleanup('test-ok', () => {
      order.push('ok');
    });

    try {
      const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
      runSessionCleanup();
      warnSpy.mockRestore();
      expect(order).toContain('throw');
      expect(order).toContain('ok');
    } finally {
      unregA();
      unregB();
    }
  });
});

describe('Phase 4 — P1-7 async listener race cleanup in callStore', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    (globalThis as unknown as { window: Record<string, unknown> }).window = {
      __TAURI_INTERNALS__: {},
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    };
  });

  afterEach(() => {
    delete (globalThis as unknown as { window?: unknown }).window;
  });

  it('immediately calls late-resolved unlisten when disposed before listen() settles', async () => {
    let resolveListen!: (fn: () => void) => void;
    const lateUnlisten = vi.fn();
    tauriMocks.listen.mockImplementation((ev: string) => {
      if (ev === 'veilanon:broadcast') {
        return new Promise<() => void>((resolve) => {
          resolveListen = resolve;
        });
      }
      return Promise.resolve(() => {});
    });

    const { callStore } = await import('./call');
    const initPromise = callStore.init();
    callStore.dispose();
    resolveListen(lateUnlisten);
    await initPromise;

    expect(lateUnlisten).toHaveBeenCalledTimes(1);
  });
});

describe('Phase 4 — P1-8 high-frequency mediaLiveState isolation', () => {
  beforeEach(() => {
    resetMediaLiveState();
  });

  it('tracks WebRTC stats & speaking state independently and resets cleanly', () => {
    updateMediaStats(42, {
      rttMs: 42,
      protocol: 'udp',
      candidateType: 'host',
      availableOutgoingKbps: 4500,
      outboundVideo: null,
      inboundVideo: null,
      updatedAt: 1000,
    });
    expect(get(mediaStatsStore).latencyMs).toBe(42);
    expect(get(mediaStatsStore).webrtcStats?.protocol).toBe('udp');

    setLocalSpeaking(true);
    setRemoteSpeakerIds(new Set(['sid-1', 'alice']));
    expect(get(mediaSpeakingStore).local).toBe(true);
    expect(isRemoteSpeaking(get(mediaSpeakingStore), 'sid-1')).toBe(true);
    expect(isRemoteSpeaking(get(mediaSpeakingStore), 'bob')).toBe(false);

    resetMediaLiveState();
    expect(get(mediaStatsStore).latencyMs).toBeNull();
    expect(get(mediaStatsStore).webrtcStats).toBeNull();
    expect(get(mediaSpeakingStore).local).toBe(false);
    expect(get(mediaSpeakingStore).remoteIds.size).toBe(0);
    expect(get(mediaCallActiveStore)).toBe(false);
  });

  it('shouldApplyServerVoiceModeration stays decoupled from livekit-client', () => {
    expect(
      shouldApplyServerVoiceModeration(
        { isInCall: true, callMode: 'voice_channel', channelId: 'ch-voice-1' },
        { 'sp-1': [{ id: 'ch-voice-1' }] },
        'sp-1',
      ),
    ).toBe(true);
    expect(
      shouldApplyServerVoiceModeration(
        { isInCall: true, callMode: 'direct_call', channelId: 'ch-dm-1' },
        { 'sp-1': [{ id: 'ch-dm-1' }] },
        'sp-1',
      ),
    ).toBe(false);
  });
});

describe('Phase 4 — P2 soundboard per-sender & global burst rate limiting', () => {
  beforeEach(() => {
    resetIncomingSoundboardRateLimit();
  });

  it('throttles rapid repeats per sender while allowing distinct senders up to the global burst cap', () => {
    const t0 = 100_000;
    expect(allowIncomingSoundboardEvent('peer-a', t0)).toBe(true);
    // Same sender within cooldown -> blocked
    expect(allowIncomingSoundboardEvent('peer-a', t0 + INCOMING_SENDER_COOLDOWN_MS - 100)).toBe(false);
    // Distinct senders within cooldown -> allowed up to global cap
    for (let i = 1; i < INCOMING_GLOBAL_MAX_PLAYS; i++) {
      expect(allowIncomingSoundboardEvent(`peer-${i}`, t0 + i * 100)).toBe(true);
    }
    // Global burst cap reached -> even a brand-new sender is blocked
    expect(allowIncomingSoundboardEvent('peer-overflow', t0 + 900)).toBe(false);

    // After sender cooldown + global window elapses -> allowed again
    expect(
      allowIncomingSoundboardEvent('peer-a', t0 + INCOMING_GLOBAL_WINDOW_MS + 50),
    ).toBe(true);
  });
});
