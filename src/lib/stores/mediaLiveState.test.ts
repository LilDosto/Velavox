import { describe, expect, it } from 'vitest';
import {
  haveNativeShareStructuralFieldsChanged,
  mediaStatsStore,
  resetMediaLiveState,
  setStatsPopoverOpen,
  isStatsPopoverOpen,
  updateNativeShareStats,
} from './mediaLiveState';
import type { NativeShareStatus } from '$lib/api/tauri';

function makeStatus(overrides: Partial<NativeShareStatus> = {}): NativeShareStatus {
  return {
    active: true,
    channelId: 'ch-1',
    sourceId: 'window:0x1',
    codec: 'h264',
    encoderName: 'Intel H.264 MFT',
    zeroCopyD3d11: true,
    audioBackend: 'process_loopback_app',
    width: 1920,
    height: 1080,
    fps: 60,
    bitrateKbps: 6000,
    framesEncoded: 10,
    keyframesSent: 1,
    e2eeEpoch: 0,
    measuredFps: 59,
    measuredBitrateKbps: 5800,
    pausedMinimized: false,
    ...overrides,
  };
}

describe('mediaLiveState native share isolation (K1)', () => {
  it('ignores high-frequency counter increments for root mediaStore structural check', () => {
    const a = makeStatus({ framesEncoded: 10, keyframesSent: 1, measuredFps: 58, measuredBitrateKbps: 5400, bitrateKbps: 6000 });
    const b = makeStatus({ framesEncoded: 130, keyframesSent: 2, measuredFps: 60, measuredBitrateKbps: 6100, bitrateKbps: 5900 });
    expect(haveNativeShareStructuralFieldsChanged(a, b)).toBe(false);

    // Structural changes MUST wake root mediaStore subscribers.
    expect(haveNativeShareStructuralFieldsChanged(a, makeStatus({ width: 1280, height: 720 }))).toBe(true);
    expect(haveNativeShareStructuralFieldsChanged(a, makeStatus({ pausedMinimized: true }))).toBe(true);
    expect(haveNativeShareStructuralFieldsChanged(a, makeStatus({ active: false }))).toBe(true);
    expect(haveNativeShareStructuralFieldsChanged(null, a)).toBe(true);
  });

  it('pushes live counter ticks strictly to mediaStatsStore without duplicate emissions', () => {
    resetMediaLiveState();
    let emissions = 0;
    const unsub = mediaStatsStore.subscribe(() => {
      emissions++;
    });
    emissions = 0; // ignore initial subscribe call

    const s1 = makeStatus({ framesEncoded: 10 });
    updateNativeShareStats(s1);
    expect(emissions).toBe(1);

    // Identical payload must not emit again.
    updateNativeShareStats(makeStatus({ framesEncoded: 10 }));
    expect(emissions).toBe(1);

    // Incremented frame counter emits to mediaStatsStore only.
    updateNativeShareStats(makeStatus({ framesEncoded: 70, measuredFps: 60 }));
    expect(emissions).toBe(2);

    unsub();
    resetMediaLiveState();
  });

  it('ref-counts StatsPopover open state for idle getStats() gating (O1)', () => {
    expect(isStatsPopoverOpen()).toBe(false);
    setStatsPopoverOpen(true);
    setStatsPopoverOpen(true);
    expect(isStatsPopoverOpen()).toBe(true);
    setStatsPopoverOpen(false);
    expect(isStatsPopoverOpen()).toBe(true);
    setStatsPopoverOpen(false);
    expect(isStatsPopoverOpen()).toBe(false);
  });
});
