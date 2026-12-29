import { describe, it, expect, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import {
  DEFAULT_SCREEN_SHARE_QUALITY,
  effectiveContentHint,
  effectiveDegradationPreference,
  loadHideLocalScreenPreview,
  loadScreenShareQuality,
  saveHideLocalScreenPreview,
  saveScreenShareQuality,
  resolutionToCapture,
  resolveAudioModeForSource,
  resolveScreenShareCodecOrder,
  screenShareMaxBitrate,
  qualityLabel,
} from './screenShareQuality';
import { buildScreenSharePublishOptions } from './mediaAdaptation';
import { mediaStatsStore, resetMediaLiveState, updateMediaStats } from '$lib/stores/mediaLiveState';
import { extractVideoStreamDiag, isSoftwareCpuBottleneck } from './rtcStats';

describe('screenShareQuality', () => {
  it('uses sensible adaptive 1080p30 motion defaults without choking low links', () => {
    expect(DEFAULT_SCREEN_SHARE_QUALITY).toEqual({
      resolution: '1080p',
      fps: 30,
      contentHint: 'motion',
      audio: true,
      adaptive: true,
      codec: 'auto',
      simulcast: false,
      windowAudioMode: 'app',
      monitorAudioMode: 'system',
    });
  });

  it('respects explicit motion and detail contentHint and degradation preferences', () => {
    expect(effectiveContentHint({ fps: 15 })).toBe('motion');
    expect(effectiveContentHint({ fps: 30, contentHint: 'motion' })).toBe('motion');
    expect(effectiveContentHint({ fps: 60, contentHint: 'detail' })).toBe('detail');

    expect(effectiveDegradationPreference({ fps: 15 })).toBe('maintain-resolution');
    expect(effectiveDegradationPreference({ fps: 30 })).toBe('balanced');
    expect(effectiveDegradationPreference({ fps: 60 })).toBe('maintain-framerate');
    expect(effectiveDegradationPreference({ fps: 60, contentHint: 'detail' })).toBe('maintain-resolution');
  });

  it('builds single-stream hardware H.264 publish options with simulcast disabled', () => {
    const opts1080p60 = buildScreenSharePublishOptions({ resolution: '1080p', fps: 60 });
    expect(opts1080p60.simulcast).toBe(false);
    expect(opts1080p60.backupCodec).toBe(false);
    expect(opts1080p60.videoCodec).toBe('h264');
    expect(opts1080p60.screenShareEncoding).toEqual({
      maxBitrate: 8_000_000,
      maxFramerate: 60,
    });
    expect(opts1080p60.degradationPreference).toBe('maintain-framerate');

    const opts720p30 = buildScreenSharePublishOptions({ resolution: '720p', fps: 30 });
    expect(opts720p30.screenShareEncoding).toEqual({
      maxBitrate: 2_500_000,
      maxFramerate: 30,
    });
    expect(opts720p30.degradationPreference).toBe('balanced');
  });

  it('persists local screen share preview hide preference safely', () => {
    const store = new Map<string, string>();
    vi.stubGlobal('localStorage', {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => { store.set(k, v); },
    });
    try {
      saveHideLocalScreenPreview(true);
      expect(loadHideLocalScreenPreview()).toBe(true);
      saveHideLocalScreenPreview(false);
      expect(loadHideLocalScreenPreview()).toBe(false);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('deduplicates unchanged mediaStatsStore updates to avoid redundant UI renders', () => {
    resetMediaLiveState();
    const spy = vi.fn();
    const unsub = mediaStatsStore.subscribe(spy);
    spy.mockClear();

    const diag = {
      rttMs: 24,
      protocol: 'udp' as const,
      candidateType: 'host' as const,
      availableOutgoingKbps: 6500,
      outboundVideo: {
        direction: 'outbound' as const,
        codec: 'H264',
        encoderImplementation: 'MediaFoundation',
        decoderImplementation: null,
        width: 1920,
        height: 1080,
        fps: 60,
        bitrateKbps: 6200,
        packetLossPct: 0,
        qualityLimitationReason: 'none',
      },
      inboundVideo: null,
      updatedAt: 1000,
    };

    updateMediaStats(24, diag);
    expect(spy).toHaveBeenCalledTimes(1);

    // Same stats with newer updatedAt must NOT trigger another subscriber notification.
    updateMediaStats(24, { ...diag, updatedAt: 3000 });
    expect(spy).toHaveBeenCalledTimes(1);

    // Real metric change MUST notify subscribers.
    updateMediaStats(28, { ...diag, rttMs: 28, updatedAt: 5000 });
    expect(spy).toHaveBeenCalledTimes(2);

    unsub();
    resetMediaLiveState();
  });

  it('supports 480p, 720p, 1080p, and source capture resolutions and bitrates', () => {
    expect(resolutionToCapture('480p')).toEqual({ width: 854, height: 480 });
    expect(resolutionToCapture('720p')).toEqual({ width: 1280, height: 720 });
    expect(resolutionToCapture('1080p')).toEqual({ width: 1920, height: 1080 });
    expect(resolutionToCapture('source')).toBeUndefined();

    expect(screenShareMaxBitrate('480p', 15)).toBe(700_000);
    expect(screenShareMaxBitrate('720p', 30)).toBe(2_500_000);
    expect(screenShareMaxBitrate('720p', 60)).toBe(4_200_000);
    expect(screenShareMaxBitrate('1080p', 30)).toBe(5_000_000);
    expect(screenShareMaxBitrate('1080p', 60)).toBe(8_000_000);
    expect(screenShareMaxBitrate('source', 30)).toBe(8_500_000);
    expect(screenShareMaxBitrate('source', 60)).toBe(14_000_000);
    expect(qualityLabel({ ...DEFAULT_SCREEN_SHARE_QUALITY, resolution: 'source', fps: 15 })).toBe('Kaynak • 15 FPS');
  });

  it('configures WebView2 background/occlusion and GPU hardware encode/decode flags in tauri.conf.json', () => {
    const confPath = resolve(process.cwd(), 'src-tauri/tauri.conf.json');
    const conf = JSON.parse(readFileSync(confPath, 'utf8'));
    const args: string = conf.app.windows[0].additionalBrowserArgs ?? '';
    expect(args).toContain('--disable-background-timer-throttling');
    expect(args).toContain('--disable-backgrounding-occluded-windows');
    expect(args).toContain('--disable-renderer-backgrounding');
    expect(args).toContain('--ignore-gpu-blocklist');
    expect(args).toContain('--enable-accelerated-video-decode');
    expect(args).toContain('--enable-accelerated-video-encode');
    expect(args).toContain('MediaFoundationD3D11VideoCapture');
    expect(conf.identifier).toBe('com.ldchat.desktop');
  });

  it('resolves user screen share codec priority and detects software CPU encoder bottlenecks', () => {
    expect(resolveScreenShareCodecOrder('auto')).toEqual(['h264', 'vp9', 'vp8']);
    expect(resolveScreenShareCodecOrder('av1')).toEqual(['av1', 'vp9', 'h264', 'vp8']);
    expect(resolveScreenShareCodecOrder('vp8')).toEqual(['vp8', 'h264', 'vp9']);
    expect(resolveScreenShareCodecOrder('vp9')).toEqual(['vp9', 'h264', 'vp8']);
    expect(resolveScreenShareCodecOrder('h264')).toEqual(['h264', 'vp9', 'vp8']);

    const mockReport = new Map<string, Record<string, unknown>>([
      ['c1', { id: 'c1', type: 'codec', mimeType: 'video/H264' }],
      [
        'out1',
        {
          id: 'out1',
          type: 'outbound-rtp',
          kind: 'video',
          active: true,
          codecId: 'c1',
          encoderImplementation: 'OpenH264',
          frameWidth: 1280,
          frameHeight: 720,
          framesPerSecond: 12,
          bytesSent: 500_000,
          timestamp: 2000,
          qualityLimitationReason: 'cpu',
        },
      ],
    ]);
    const counters = new Map([['outbound:out1', { bytes: 250_000, timestampMs: 1000 }]]);
    const diag = extractVideoStreamDiag(
      mockReport as unknown as RTCStatsReport,
      'outbound',
      counters,
    );
    expect(diag?.encoderImplementation).toBe('OpenH264');
    expect(diag?.qualityLimitationReason).toBe('cpu');
    expect(diag?.bitrateKbps).toBe(2000);
    expect(isSoftwareCpuBottleneck(diag)).toBe(true);
    expect(
      isSoftwareCpuBottleneck({ ...diag!, encoderImplementation: 'MediaFoundation' }),
    ).toBe(false);
    expect(
      isSoftwareCpuBottleneck({ ...diag!, qualityLimitationReason: 'none' }),
    ).toBe(false);
  });

  it('defaults window audio to app-only loopback, monitor audio to system, and persists picker preferences', () => {
    const store = new Map<string, string>();
    const prevStorage = globalThis.localStorage;
    Object.defineProperty(globalThis, 'localStorage', {
      configurable: true,
      value: {
        getItem: (k: string) => store.get(k) ?? null,
        setItem: (k: string, v: string) => { store.set(k, v); },
        removeItem: (k: string) => { store.delete(k); },
      },
    });
    try {
      expect(resolveAudioModeForSource('window', {})).toBe('app');
      expect(resolveAudioModeForSource('monitor', {})).toBe('system');
      expect(resolveAudioModeForSource('window', { audio: false })).toBe('none');
      expect(resolveAudioModeForSource('monitor', { audio: false })).toBe('none');
      expect(resolveAudioModeForSource('monitor', { audio: true })).toBe('system');

      // Legacy 15 FPS migrates cleanly to 30 FPS for the simplified picker/popover UI.
      saveScreenShareQuality({
        ...DEFAULT_SCREEN_SHARE_QUALITY,
        resolution: 'source',
        fps: 15,
        audio: false,
      });
      const migrated = loadScreenShareQuality();
      expect(migrated.fps).toBe(30);
      expect(migrated.audio).toBe(false);
      expect(migrated.windowAudioMode).toBe('none');
      expect(migrated.monitorAudioMode).toBe('none');

      saveScreenShareQuality({
        ...DEFAULT_SCREEN_SHARE_QUALITY,
        resolution: 'source',
        fps: 60,
        contentHint: 'detail',
        codec: 'av1',
        audio: true,
      });
      const loaded = loadScreenShareQuality();
      expect(loaded.resolution).toBe('source');
      expect(loaded.fps).toBe(60);
      expect(loaded.contentHint).toBe('detail');
      expect(loaded.codec).toBe('av1');
      expect(loaded.audio).toBe(true);
      expect(loaded.windowAudioMode).toBe('app');
      expect(loaded.monitorAudioMode).toBe('system');
    } finally {
      Object.defineProperty(globalThis, 'localStorage', {
        configurable: true,
        value: prevStorage,
      });
    }
  });
});
