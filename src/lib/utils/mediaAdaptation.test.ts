import { describe, it, expect } from 'vitest';
import { VideoQuality } from 'livekit-client';
import {
  applySimulcastTierToEncodings,
  applyVideoPlayoutDelayHint,
  buildCameraPublishOptions,
  buildScreenSharePublishOptions,
  createAdaptationCounters,
  createSubscriberHysteresisState,
  resolveSubscriberVideoQuality,
  screenShareAudioBitrateForTier,
  stepSubscriberVideoQuality,
  stepUplinkTier,
  SUBSCRIBER_STEP_UP_DWELL_MS,
  VIDEO_PLAYOUT_DELAY_HINT_SEC,
} from './mediaAdaptation';

describe('mediaAdaptation', () => {
  it('sets screenShareEncoding (not videoEncoding), single-stream H.264, and balanced degradation for 30/60 FPS', () => {
    const opts = buildScreenSharePublishOptions({ resolution: '1080p', fps: 60 }, 'h264');
    expect(opts.simulcast).toBe(false);
    expect(opts.backupCodec).toBe(false);
    expect(opts.videoCodec).toBe('h264');
    expect(opts.videoEncoding).toBeUndefined();
    expect(opts.screenShareEncoding).toEqual({ maxBitrate: 8_000_000, maxFramerate: 60 });
    expect(opts.degradationPreference).toBe('maintain-framerate');

    const midOpts = buildScreenSharePublishOptions({ resolution: '720p', fps: 30 }, 'vp8');
    expect(midOpts.screenShareEncoding).toEqual({ maxBitrate: 2_500_000, maxFramerate: 30 });
    expect(midOpts.degradationPreference).toBe('balanced');

    const staticOpts = buildScreenSharePublishOptions({ resolution: '1080p', fps: 15 }, 'h264');
    expect(staticOpts.screenShareEncoding).toEqual({ maxBitrate: 2_200_000, maxFramerate: 15 });
    expect(staticOpts.degradationPreference).toBe('maintain-resolution');
  });

  it('builds 3-layer camera simulcast with maintain-framerate', () => {
    const opts = buildCameraPublishOptions('balanced', 'h264', false);
    expect(opts.simulcast).toBe(true);
    expect(opts.videoCodec).toBe('h264');
    expect(opts.degradationPreference).toBe('maintain-framerate');
    expect(opts.videoSimulcastLayers).toHaveLength(2);
    expect(opts.videoEncoding).toEqual({ maxBitrate: 1_250_000, maxFramerate: 30 });
  });

  it('toggles upper simulcast layers off cleanly under low/ultraLow congestion without clobbering base layer', () => {
    const camEncodings: RTCRtpEncodingParameters[] = [
      { rid: 'q', active: true, scaleResolutionDownBy: 4 },
      { rid: 'h', active: true, scaleResolutionDownBy: 2 },
      { rid: 'f', active: true, scaleResolutionDownBy: 1 },
    ];
    applySimulcastTierToEncodings(camEncodings, 'camera', 'low', 1_800_000, 30);
    expect(camEncodings[0].active).toBe(true);
    expect(camEncodings[0].maxBitrate).toBe(160_000);
    expect(camEncodings[1].active).toBe(true);
    expect(camEncodings[2].active).toBe(false);

    applySimulcastTierToEncodings(camEncodings, 'camera', 'ultraLow', 1_800_000, 30);
    expect(camEncodings[0].active).toBe(true);
    expect(camEncodings[0].maxBitrate).toBe(750_000);
    expect(camEncodings[0].maxFramerate).toBe(20);
    expect(camEncodings[1].active).toBe(false);
    expect(camEncodings[2].active).toBe(false);

    const screenEncodings: RTCRtpEncodingParameters[] = [
      { rid: 'q', active: true, scaleResolutionDownBy: 2 },
      { rid: 'f', active: true, scaleResolutionDownBy: 1 },
    ];
    applySimulcastTierToEncodings(screenEncodings, 'screen', 'ultraLow', 2_200_000, 30);
    expect(screenEncodings[0].active).toBe(true);
    expect(screenEncodings[0].maxFramerate).toBe(20);
    expect(screenEncodings[1].active).toBe(false);
  });

  it('applies hysteresis to step down quickly on congestion and recover cautiously when healthy', () => {
    let tier: 'ultraLow' | 'low' | 'balanced' | 'high' = 'high';
    let counters = createAdaptationCounters();
    const congested = {
      bandwidthLimited: true,
      cpuLimited: false,
      hasNoneLimitation: false,
      fractionLost: 0.08,
      rttMs: 280,
      availableOutgoingBitrate: 450_000,
    };

    // 1st congested tick: holds
    let res = stepUplinkTier(tier, counters, congested, 10_000, 'high');
    expect(res.changed).toBe(false);
    counters = res.counters;

    // 2nd consecutive congested tick: drops high -> balanced
    res = stepUplinkTier(tier, counters, congested, 12_000, 'high');
    expect(res.changed).toBe(true);
    expect(res.nextTier).toBe('balanced');
    tier = res.nextTier;
    counters = res.counters;

    // Cooldown prevents immediate drop inside 6s even with 2 ticks
    res = stepUplinkTier(tier, counters, congested, 14_000, 'high');
    res = stepUplinkTier(tier, res.counters, congested, 16_000, 'high');
    expect(res.changed).toBe(false);

    // Past cooldown (6s after 12_000 = 18_000), balanced -> low on next congested tick
    res = stepUplinkTier(tier, res.counters, congested, 19_000, 'high');
    expect(res.changed).toBe(true);
    expect(res.nextTier).toBe('low');
    tier = res.nextTier;
    counters = res.counters;

    // Healthy recovery needs 5 consecutive healthy ticks AND 10s cooldown
    const healthy = {
      bandwidthLimited: false,
      cpuLimited: false,
      hasNoneLimitation: true,
      fractionLost: 0,
      rttMs: 40,
      availableOutgoingBitrate: 2_500_000,
    };
    let t = 25_000;
    for (let i = 0; i < 4; i++) {
      res = stepUplinkTier(tier, counters, healthy, t, 'high');
      expect(res.changed).toBe(false);
      counters = res.counters;
      t += 2_000;
    }
    res = stepUplinkTier(tier, counters, healthy, t, 'high');
    expect(res.changed).toBe(true);
    expect(res.nextTier).toBe('balanced');
  });

  it('scales screen-share audio bitrate down under weak uplink and selects appropriate subscriber layers', () => {
    expect(screenShareAudioBitrateForTier('high')).toBe(160_000);
    expect(screenShareAudioBitrateForTier('balanced')).toBe(128_000);
    expect(screenShareAudioBitrateForTier('low')).toBe(96_000);
    expect(screenShareAudioBitrateForTier('ultraLow')).toBe(64_000);

    expect(
      resolveSubscriberVideoQuality({
        focused: true,
        compact: false,
        isPiP: false,
        viewerDataSaver: false,
        connectionQuality: 'excellent',
        isScreenShare: false,
      }),
    ).toBe(VideoQuality.HIGH);

    // Exiting focus to grid/compact releases HIGH lock
    expect(
      resolveSubscriberVideoQuality({
        focused: false,
        compact: false,
        isPiP: false,
        viewerDataSaver: false,
        connectionQuality: 'excellent',
        isScreenShare: false,
      }),
    ).toBe(VideoQuality.MEDIUM);

    expect(
      resolveSubscriberVideoQuality({
        focused: false,
        compact: false,
        isPiP: false,
        viewerDataSaver: false,
        connectionQuality: 'excellent',
        isScreenShare: true,
      }),
    ).toBe(VideoQuality.HIGH);

    expect(
      resolveSubscriberVideoQuality({
        focused: false,
        compact: true,
        isPiP: false,
        viewerDataSaver: false,
        connectionQuality: 'good',
        isScreenShare: true,
      }),
    ).toBe(VideoQuality.LOW);

    // PiP always prefers LOW
    expect(
      resolveSubscriberVideoQuality({
        focused: true,
        compact: false,
        isPiP: true,
        viewerDataSaver: false,
        connectionQuality: 'excellent',
        isScreenShare: true,
      }),
    ).toBe(VideoQuality.LOW);

    // Data saver / poor link keeps focused screen share legible at MEDIUM and cameras at LOW
    expect(
      resolveSubscriberVideoQuality({
        focused: true,
        compact: false,
        isPiP: false,
        viewerDataSaver: true,
        connectionQuality: 'excellent',
        isScreenShare: true,
      }),
    ).toBe(VideoQuality.MEDIUM);
    expect(
      resolveSubscriberVideoQuality({
        focused: true,
        compact: false,
        isPiP: false,
        viewerDataSaver: false,
        connectionQuality: 'poor',
        isScreenShare: false,
      }),
    ).toBe(VideoQuality.LOW);
  });

  it('protects screen share during initial 10s warmup and recovers from low -> high without BWE deadlock', () => {
    const startedAt = 10_000;
    let counters = createAdaptationCounters(startedAt);
    let tier: 'ultraLow' | 'low' | 'balanced' | 'high' = 'high';

    // During first 10s warmup, even initial low BWE + congestion must NOT downgrade screen share.
    const initialSample = {
      bandwidthLimited: true,
      cpuLimited: false,
      hasNoneLimitation: false,
      fractionLost: 0.06,
      rttMs: 40,
      availableOutgoingBitrate: 300_000,
    };
    for (let t = startedAt + 2_000; t < startedAt + 10_000; t += 2_000) {
      const res = stepUplinkTier(tier, counters, initialSample, t, 'high', { kind: 'screen' });
      expect(res.changed).toBe(false);
      expect(res.nextTier).toBe('high');
      counters = res.counters;
    }

    // After warmup, low GCC availableOutgoingBitrate ALONE (with 0% loss & no limitation) must NOT downgrade.
    const healthyLowBwe = {
      bandwidthLimited: false,
      cpuLimited: false,
      hasNoneLimitation: true,
      fractionLost: 0,
      rttMs: 32,
      availableOutgoingBitrate: 420_000,
    };
    let r = stepUplinkTier(tier, counters, healthyLowBwe, startedAt + 12_000, 'high', { kind: 'screen' });
    r = stepUplinkTier(r.nextTier, r.counters, healthyLowBwe, startedAt + 14_000, 'high', { kind: 'screen' });
    expect(r.changed).toBe(false);
    expect(r.nextTier).toBe('high');

    // Recovering from `low` -> `balanced` -> `high` succeeds even when `availableOutgoingBitrate`
    // stays capped by the throttled maxBitrate (no BWE recovery deadlock).
    tier = 'low';
    counters = createAdaptationCounters(startedAt);
    counters.lastAdaptAt = startedAt + 15_000;
    let t = startedAt + 20_000;
    for (let i = 0; i < 4; i++) {
      r = stepUplinkTier(tier, counters, healthyLowBwe, t, 'high', { kind: 'screen' });
      expect(r.changed).toBe(false);
      counters = r.counters;
      t += 2_000;
    }
    r = stepUplinkTier(tier, counters, healthyLowBwe, t, 'high', { kind: 'screen' });
    expect(r.changed).toBe(true);
    expect(r.nextTier).toBe('balanced');
    tier = r.nextTier;
    counters = r.counters;

    t += 4_000;
    for (let i = 0; i < 4; i++) {
      r = stepUplinkTier(tier, counters, healthyLowBwe, t, 'high', { kind: 'screen' });
      expect(r.changed).toBe(false);
      counters = r.counters;
      t += 2_000;
    }
    r = stepUplinkTier(tier, counters, healthyLowBwe, t, 'high', { kind: 'screen' });
    expect(r.changed).toBe(true);
    expect(r.nextTier).toBe('high');
  });

  it('applies subscriber quality hysteresis: immediate step-down, 10s dwell before step-up', () => {
    let state = createSubscriberHysteresisState(VideoQuality.HIGH);

    // Step-down happens immediately (0 ms delay)
    let res = stepSubscriberVideoQuality(state, VideoQuality.LOW, 'poor', 1_000);
    expect(res.quality).toBe(VideoQuality.LOW);
    expect(res.pendingUpgradeMs).toBeNull();
    state = res.state;

    // Never steps UP while connection is poor/lost
    res = stepSubscriberVideoQuality(state, VideoQuality.HIGH, 'poor', 2_000);
    expect(res.quality).toBe(VideoQuality.LOW);
    expect(res.pendingUpgradeMs).toBeNull();
    state = res.state;

    // Starts dwell timer when connection becomes good
    res = stepSubscriberVideoQuality(state, VideoQuality.HIGH, 'good', 10_000);
    expect(res.quality).toBe(VideoQuality.LOW);
    expect(res.pendingUpgradeMs).toBe(SUBSCRIBER_STEP_UP_DWELL_MS);
    state = res.state;

    // Still holds LOW before 10 s dwell expires
    res = stepSubscriberVideoQuality(state, VideoQuality.HIGH, 'excellent', 19_999);
    expect(res.quality).toBe(VideoQuality.LOW);
    expect(res.pendingUpgradeMs).toBe(1);
    state = res.state;

    // Poor dip resets dwell timer
    res = stepSubscriberVideoQuality(state, VideoQuality.LOW, 'poor', 19_500);
    expect(res.quality).toBe(VideoQuality.LOW);
    state = res.state;

    // Restart dwell from 20_000 -> promotes at 30_000
    res = stepSubscriberVideoQuality(state, VideoQuality.HIGH, 'good', 20_000);
    expect(res.quality).toBe(VideoQuality.LOW);
    state = res.state;

    res = stepSubscriberVideoQuality(state, VideoQuality.HIGH, 'good', 30_000);
    expect(res.quality).toBe(VideoQuality.HIGH);
    expect(res.pendingUpgradeMs).toBeNull();
  });

  it('applies playoutDelayHint strictly to remote video receivers and never touches audio', () => {
    const videoReceiver: { playoutDelayHint?: number } = {};
    const audioReceiver: { playoutDelayHint?: number } = {};

    expect(
      applyVideoPlayoutDelayHint({ kind: 'video', receiver: videoReceiver }, VIDEO_PLAYOUT_DELAY_HINT_SEC),
    ).toBe(true);
    expect(videoReceiver.playoutDelayHint).toBe(0.1);

    expect(
      applyVideoPlayoutDelayHint({ kind: 'audio', receiver: audioReceiver }, VIDEO_PLAYOUT_DELAY_HINT_SEC),
    ).toBe(false);
    expect(audioReceiver.playoutDelayHint).toBeUndefined();

    expect(applyVideoPlayoutDelayHint({ kind: 'video' })).toBe(false);
    expect(applyVideoPlayoutDelayHint(null)).toBe(false);
  });

  it('bypasses 10s step-up dwell on layout expansion while still guarding poor connections (O2)', () => {
    const lowState = createSubscriberHysteresisState(VideoQuality.LOW);
    const snapped = stepSubscriberVideoQuality(
      lowState,
      VideoQuality.HIGH,
      'excellent',
      1_000,
      undefined,
      { bypassDwell: true },
    );
    expect(snapped.quality).toBe(VideoQuality.HIGH);
    expect(snapped.pendingUpgradeMs).toBeNull();

    const guarded = stepSubscriberVideoQuality(
      lowState,
      VideoQuality.HIGH,
      'poor',
      1_000,
      undefined,
      { bypassDwell: true },
    );
    expect(guarded.quality).toBe(VideoQuality.LOW);
  });
});
