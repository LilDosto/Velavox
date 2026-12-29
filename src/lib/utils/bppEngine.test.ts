import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  computeBppScreenTarget,
  computeCameraUploadPolicy,
  computeStartBitrateKbps,
  injectStartBitrateSdp,
  isLowBandwidthUplink,
  probeHardwareVideoCodecs,
  resetHardwareCodecProbeCache,
} from './bppEngine';
import { resolveScreenShareCodecOrder } from './screenShareQuality';
import { detectHardwareWebcamCodec } from './cameraQuality';
import { buildScreenSharePublishOptions } from './mediaAdaptation';

afterEach(() => {
  resetHardwareCodecProbeCache();
  vi.unstubAllGlobals();
});

describe('bppEngine — hardware AV1 priority, BPP scaling, weak-link protection & SDP start-bitrate', () => {
  it('picks AV1 only when mediaCapabilities.encodingInfo confirms powerEfficient: true', async () => {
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

    // Case 1: AV1 supported but software-only (powerEfficient: false) -> MUST fall back to HW VP9.
    vi.stubGlobal('navigator', {
      mediaCapabilities: {
        encodingInfo: vi.fn(async (cfg: { video: { contentType: string } }) => ({
          supported: true,
          powerEfficient: cfg.video.contentType === 'video/VP9' || cfg.video.contentType === 'video/H264',
        })),
      },
    });
    const noHwAv1 = await probeHardwareVideoCodecs();
    expect(noHwAv1.av1PowerEfficient).toBe(false);
    expect(noHwAv1.vp9PowerEfficient).toBe(true);
    expect(resolveScreenShareCodecOrder('auto', noHwAv1)).toEqual(['vp9', 'h264', 'vp8']);
    expect((await detectHardwareWebcamCodec()).codec).toBe('vp9');

    // Case 2: True HW AV1 (powerEfficient: true) -> AV1 wins first place.
    resetHardwareCodecProbeCache();
    vi.stubGlobal('navigator', {
      mediaCapabilities: {
        encodingInfo: vi.fn(async (cfg: { video: { contentType: string } }) => ({
          supported: true,
          powerEfficient: cfg.video.contentType === 'video/AV1' || cfg.video.contentType === 'video/VP9',
        })),
      },
    });
    const withHwAv1 = await probeHardwareVideoCodecs();
    expect(withHwAv1.av1PowerEfficient).toBe(true);
    expect(resolveScreenShareCodecOrder('auto', withHwAv1)).toEqual(['av1', 'vp9', 'h264', 'vp8']);
    const camAv1 = await detectHardwareWebcamCodec({ lowBandwidth: false });
    expect(camAv1).toMatchObject({ codec: 'av1', mode: 'svc', scalabilityMode: 'L3T3_KEY', powerEfficient: true });
    // Weak link switches HW AV1 to lightweight temporal SVC L1T3.
    const camAv1Low = await detectHardwareWebcamCodec({ lowBandwidth: true });
    expect(camAv1Low).toMatchObject({ codec: 'av1', mode: 'svc', scalabilityMode: 'L1T3', powerEfficient: true });

    // K1: E2EE active MUST NEVER select AV1 (FrameCryptor throws on AV1 frames).
    const camE2ee = await detectHardwareWebcamCodec({ lowBandwidth: false, e2eeActive: true });
    expect(camE2ee.codec).toBe('vp9');
    expect(camE2ee.codec).not.toBe('av1');

    // O4: hardwareAcceleration === false skips HW AV1/VP9 SVC and falls back to H.264/VP8 simulcast.
    const camNoHw = await detectHardwareWebcamCodec({
      lowBandwidth: false,
      e2eeActive: true,
      hardwareAcceleration: false,
    });
    expect(camNoHw).toMatchObject({ codec: 'h264', mode: 'simulcast', powerEfficient: false });
  });

  it('keeps 1080p sharp at 12-15 FPS in detail mode and steps down motion mode cleanly on poor links', () => {
    const detailWeak = computeBppScreenTarget({
      availableBps: 1_500_000,
      maxBudgetBps: 5_000_000,
      sourceWidth: 1920,
      sourceHeight: 1080,
      targetFps: 30,
      contentHint: 'detail',
      codec: 'h264',
      tier: 'low',
    });
    expect(detailWeak.scaleResolutionDownBy).toBe(1.0);
    expect(detailWeak.maxFramerate).toBeGreaterThanOrEqual(12);
    expect(detailWeak.maxFramerate).toBeLessThanOrEqual(15);
    expect(detailWeak.degradationPreference).toBe('maintain-resolution');
    // Upload headroom protects voice/ping (< 1.5 Mbps raw).
    expect(detailWeak.maxBitrate).toBeLessThan(1_100_000);

    const motionLow = computeBppScreenTarget({
      availableBps: 2_000_000,
      maxBudgetBps: 8_000_000,
      sourceWidth: 1920,
      sourceHeight: 1080,
      targetFps: 60,
      contentHint: 'motion',
      codec: 'h264',
      tier: 'low',
    });
    expect(motionLow.scaleResolutionDownBy).toBeCloseTo(1.5, 2); // 1080 -> 720
    expect(motionLow.maxFramerate).toBe(30);

    const motionUltraLow = computeBppScreenTarget({
      availableBps: 1_200_000,
      maxBudgetBps: 8_000_000,
      sourceWidth: 1920,
      sourceHeight: 1080,
      targetFps: 60,
      contentHint: 'motion',
      codec: 'h264',
      tier: 'ultraLow',
    });
    expect(motionUltraLow.scaleResolutionDownBy).toBeCloseTo(2.0, 2); // 1080 -> 540
    expect(motionUltraLow.maxFramerate).toBe(24);
  });

  it('disables simulcast & backupCodec below 2.5 Mbps and keeps cameras at 480p @ 20-24 FPS', () => {
    expect(isLowBandwidthUplink({ availableOutgoingBitrate: 1_900_000 })).toBe(true);
    expect(isLowBandwidthUplink({ availableOutgoingBitrate: 6_000_000, connectionQuality: 'excellent' })).toBe(false);

    const screenLowOpts = buildScreenSharePublishOptions(
      { resolution: '1080p', fps: 60, simulcast: true, contentHint: 'motion' },
      'av1',
      { lowBandwidth: true, useSvc: true, backupCodec: true },
    );
    expect(screenLowOpts.simulcast).toBe(false);
    expect(screenLowOpts.backupCodec).toBe(false);
    expect(screenLowOpts.scalabilityMode).toBe('L1T3');

    const screenHealthyOpts = buildScreenSharePublishOptions(
      { resolution: '1080p', fps: 60, simulcast: false, contentHint: 'motion' },
      'av1',
      { lowBandwidth: false, useSvc: true, backupCodec: true },
    );
    expect(screenHealthyOpts.backupCodec).toEqual({ codec: 'h264' });

    const camLow = computeCameraUploadPolicy({
      lowBandwidth: true,
      tier: 'low',
      targetHeight: 1080,
      targetFps: 60,
      targetMaxBitrate: 5_800_000,
      supportsHwSvc: false,
    });
    expect(camLow).toMatchObject({ simulcast: false, backupCodec: false, targetHeight: 480, maxFramerate: 24 });

    const camUltraLow = computeCameraUploadPolicy({
      lowBandwidth: true,
      tier: 'ultraLow',
      targetHeight: 1080,
      targetFps: 60,
      targetMaxBitrate: 5_800_000,
      supportsHwSvc: true,
    });
    expect(camUltraLow).toMatchObject({
      simulcast: false,
      backupCodec: false,
      targetHeight: 480,
      maxFramerate: 20,
      scalabilityMode: 'L1T3',
    });
  });

  it('computes dynamic x-google-start-bitrate and patches only real video codecs in SDP', () => {
    const fiberStart = computeStartBitrateKbps({
      estimatedUplinkBps: 20_000_000,
      connectionQuality: 'excellent',
      targetMaxBitrateBps: 8_000_000,
    });
    expect(fiberStart).toBeGreaterThanOrEqual(3500);
    expect(fiberStart).toBeLessThanOrEqual(5000);

    const weakStart = computeStartBitrateKbps({
      estimatedUplinkBps: 1_500_000,
      connectionQuality: 'poor',
      targetMaxBitrateBps: 8_000_000,
    });
    expect(weakStart).toBeGreaterThanOrEqual(800);
    expect(weakStart).toBeLessThanOrEqual(1200);

    const sdp = [
      'v=0',
      'm=audio 9 UDP/TLS/RTP/SAVPF 111',
      'a=rtpmap:111 opus/48000/2',
      'a=fmtp:111 minptime=10;useinbandfec=1',
      'm=video 9 UDP/TLS/RTP/SAVPF 96 97 98 99',
      'a=rtpmap:96 AV1/90000',
      'a=rtpmap:97 rtx/90000',
      'a=fmtp:97 apt=96',
      'a=rtpmap:98 H264/90000',
      'a=fmtp:98 level-asymmetry-allowed=1;packetization-mode=1',
      'a=rtpmap:99 VP9/90000',
      'a=fmtp:99 profile-id=0;x-google-start-bitrate=300',
    ].join('\r\n');

    const patched = injectStartBitrateSdp(sdp, 4200);
    expect(patched).toContain('a=fmtp:111 minptime=10;useinbandfec=1\r\n');
    expect(patched).toContain('a=fmtp:96 x-google-start-bitrate=4200');
    expect(patched).toContain('a=fmtp:97 apt=96\r\n');
    expect(patched).toContain('a=fmtp:98 level-asymmetry-allowed=1;packetization-mode=1;x-google-start-bitrate=4200');
    expect(patched).toContain('a=fmtp:99 profile-id=0;x-google-start-bitrate=4200');
  });
});
