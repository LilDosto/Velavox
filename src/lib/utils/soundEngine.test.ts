import { beforeEach, describe, expect, it, vi } from 'vitest';

describe('soundEngine zero-latency fast path', () => {
  let startCalls: Array<unknown[]>;
  let resumeSpy: ReturnType<typeof vi.fn>;
  let enumerateSpy: ReturnType<typeof vi.fn>;
  let setSinkSpy: ReturnType<typeof vi.fn>;
  let decodeSpy: ReturnType<typeof vi.fn>;

  beforeEach(() => {
    vi.resetModules();
    startCalls = [];
    resumeSpy = vi.fn(async () => {});
    enumerateSpy = vi.fn(async () => []);
    setSinkSpy = vi.fn(async () => {});
    decodeSpy = vi.fn(async () => ({ duration: 0.16, length: 7056, numberOfChannels: 1, sampleRate: 44100 }));

    const mockStorage = new Map<string, string>();
    class MockAudioContext {
      state: AudioContextState = 'running';
      currentTime = 0;
      destination = {};
      resume = resumeSpy;
      setSinkId = setSinkSpy;
      decodeAudioData = decodeSpy;
      createGain() {
        return {
          gain: {
            value: 1,
            setValueAtTime: vi.fn(),
            linearRampToValueAtTime: vi.fn(),
            exponentialRampToValueAtTime: vi.fn(),
          },
          connect: vi.fn(),
          disconnect: vi.fn(),
        };
      }
      createBufferSource() {
        return {
          buffer: null as unknown,
          loop: false,
          onended: null as (() => void) | null,
          connect: vi.fn(),
          disconnect: vi.fn(),
          stop: vi.fn(),
          start: (...args: unknown[]) => {
            startCalls.push(args);
          },
        };
      }
      close = vi.fn(async () => {
        this.state = 'closed';
      });
    }

    Object.defineProperty(globalThis, 'localStorage', {
      value: {
        getItem: (k: string) => mockStorage.get(k) ?? null,
        setItem: (k: string, v: string) => {
          mockStorage.set(k, v);
        },
      },
      configurable: true,
    });
    Object.defineProperty(globalThis, 'window', {
      value: {
        AudioContext: MockAudioContext,
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
      },
      configurable: true,
    });
    Object.defineProperty(globalThis, 'navigator', {
      value: {
        mediaDevices: {
          enumerateDevices: enumerateSpy,
        },
      },
      configurable: true,
    });
    Object.defineProperty(globalThis, 'fetch', {
      value: vi.fn(async () => ({
        ok: true,
        arrayBuffer: async () => new Uint8Array([1, 2, 3, 4]).buffer,
      })),
      configurable: true,
    });
  });

  it('starts pre-decoded join buffer synchronously with start(0) without awaiting resume() or enumerateDevices()', async () => {
    const engine = await import('./soundEngine');
    // Simulate first user gesture unlocking & pre-decoding voice SFX buffers.
    await engine.unlockAudio();
    // Let background pre-decode settle.
    await new Promise((r) => setTimeout(r, 10));

    startCalls.length = 0;
    resumeSpy.mockClear();
    enumerateSpy.mockClear();
    setSinkSpy.mockClear();

    // Synchronous call — NO await after playSound('join')!
    engine.playSound('join');

    expect(startCalls).toHaveLength(1);
    expect(startCalls[0]).toEqual([0]);
    expect(resumeSpy).not.toHaveBeenCalled();
    expect(enumerateSpy).not.toHaveBeenCalled();
    expect(setSinkSpy).not.toHaveBeenCalled();
  });
});
