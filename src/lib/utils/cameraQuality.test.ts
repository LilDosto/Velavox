import { describe, expect, it } from 'vitest';
import { VideoQuality } from 'livekit-client';
import {
  DEFAULT_WEBCAM_PROFILE,
  WEBCAM_PROFILES,
  buildWebcamMediaTrackConstraints,
  buildWebcamPublishOptions,
  evaluateCameraStallDecision,
  fallbackWebcamProfile,
  normalizeWebcamProfile,
} from './cameraQuality';
import {
  buildScreenSharePublishOptions,
  resolveSubscriberVideoQuality,
} from './mediaAdaptation';
import { screenShareMaxBitrate } from './screenShareQuality';
import { extractVideoStreamDiag } from './rtcStats';

describe('cameraQuality automatic high-clarity SVC/Simulcast webcam profiles', () => {
  it('defaults to automatic 1080p60 high-clarity with balanced degradation across tiers', () => {
    expect(DEFAULT_WEBCAM_PROFILE).toBe('1080p60');
    expect(WEBCAM_PROFILES['720p30']).toMatchObject({ width: 1280, height: 720, fps: 30, maxBitrate: 2_200_000, simulcast: true, degradationPreference: 'balanced' });
    expect(WEBCAM_PROFILES['720p60']).toMatchObject({ width: 1280, height: 720, fps: 60, maxBitrate: 3_200_000, simulcast: true, contentHint: 'motion', degradationPreference: 'balanced' });
    expect(WEBCAM_PROFILES['1080p30']).toMatchObject({ width: 1920, height: 1080, fps: 30, maxBitrate: 4_000_000, simulcast: true, degradationPreference: 'balanced' });
    expect(WEBCAM_PROFILES['1080p60']).toMatchObject({ width: 1920, height: 1080, fps: 60, maxBitrate: 5_800_000, simulcast: true, contentHint: 'motion', degradationPreference: 'balanced' });
  });

  it('migrates legacy camera quality keys cleanly', () => {
    expect(normalizeWebcamProfile('low')).toBe('360p15');
    expect(normalizeWebcamProfile('auto')).toBe('1080p60');
    expect(normalizeWebcamProfile('balanced')).toBe('1080p60');
    expect(normalizeWebcamProfile('high')).toBe('1080p60');
    expect(normalizeWebcamProfile('1080p30')).toBe('1080p30');
  });

  it('uses ideal capture constraints and steps down gracefully on OverconstrainedError', () => {
    const constraints = buildWebcamMediaTrackConstraints('1080p60', 'cam-1');
    expect(constraints.width).toEqual({ ideal: 1920 });
    expect(constraints.height).toEqual({ ideal: 1080 });
    expect(constraints.frameRate).toEqual({ ideal: 60 });
    expect(constraints.aspectRatio).toEqual({ ideal: 16 / 9 });
    expect(constraints.deviceId).toEqual({ exact: 'cam-1' });

    // K3: Default/empty camera selection must omit deviceId completely (never 'default').
    expect(buildWebcamMediaTrackConstraints('1080p60', null).deviceId).toBeUndefined();
    expect(buildWebcamMediaTrackConstraints('1080p60', 'default').deviceId).toBeUndefined();
    expect(buildWebcamMediaTrackConstraints('1080p60', '').deviceId).toBeUndefined();

    expect(fallbackWebcamProfile('1080p60')).toBe('1080p30');
    expect(fallbackWebcamProfile('1080p30')).toBe('720p60');
    expect(fallbackWebcamProfile('720p60')).toBe('720p30');
    expect(fallbackWebcamProfile('720p30')).toBe('480p30');
    expect(fallbackWebcamProfile('480p30')).toBe('360p15');
    expect(fallbackWebcamProfile('360p15')).toBeNull();
  });

  it('builds 9-layer L3T3_KEY SVC with H.264 backupCodec for hardware VP9/AV1 and dense 480p+720p simulcast for H.264', () => {
    const svcOpts = buildWebcamPublishOptions('1080p60', 'vp9', { useSvc: true, backupCodec: true });
    expect(svcOpts.simulcast).toBe(false);
    expect(svcOpts.videoCodec).toBe('vp9');
    expect(svcOpts.scalabilityMode).toBe('L3T3_KEY');
    expect(svcOpts.backupCodec).toEqual({ codec: 'h264' });
    expect(svcOpts.degradationPreference).toBe('balanced');

    const h264Opts = buildWebcamPublishOptions('1080p60', 'h264');
    expect(h264Opts.simulcast).toBe(true);
    expect(h264Opts.videoEncoding).toEqual({ maxBitrate: 5_800_000, maxFramerate: 60 });
    expect(h264Opts.videoSimulcastLayers?.map((l) => l.height)).toEqual([480, 720]);
    expect(h264Opts.videoSimulcastLayers?.map((l) => l.encoding.maxBitrate)).toEqual([900_000, 2_200_000]);
    expect(h264Opts.degradationPreference).toBe('balanced');
  });

  it('extracts inbound decoderImplementation from WebRTC RTCStatsReport', () => {
    const mockReport = new Map<string, Record<string, unknown>>([
      ['c1', { id: 'c1', type: 'codec', mimeType: 'video/H264' }],
      [
        'in1',
        {
          id: 'in1',
          type: 'inbound-rtp',
          kind: 'video',
          codecId: 'c1',
          decoderImplementation: 'MediaFoundation',
          frameWidth: 1920,
          frameHeight: 1080,
          framesPerSecond: 60,
          bytesReceived: 900_000,
          timestamp: 2000,
          packetsLost: 0,
          packetsReceived: 500,
        },
      ],
    ]);
    const diag = extractVideoStreamDiag(
      mockReport as unknown as RTCStatsReport,
      'inbound',
      new Map(),
    );
    expect(diag?.decoderImplementation).toBe('MediaFoundation');
    expect(diag?.encoderImplementation).toBeNull();
  });
});

describe('extended screen share tiers, optional simulcast, and viewer quality overrides', () => {
  it('supports extended screen share bitrates and optional 720p30 simulcast lower layer', () => {
    expect(screenShareMaxBitrate('720p', 15)).toBe(1_200_000);
    expect(screenShareMaxBitrate('720p', 30)).toBe(2_500_000);
    expect(screenShareMaxBitrate('720p', 60)).toBe(4_200_000);
    expect(screenShareMaxBitrate('1080p', 30)).toBe(5_000_000);
    expect(screenShareMaxBitrate('1080p', 60)).toBe(8_000_000);
    expect(screenShareMaxBitrate('source', 30)).toBe(8_500_000);
    expect(screenShareMaxBitrate('source', 60)).toBe(14_000_000);

    const single = buildScreenSharePublishOptions({ resolution: '1080p', fps: 60, simulcast: false });
    expect(single.simulcast).toBe(false);
    expect(single.screenShareSimulcastLayers).toBeUndefined();

    const multi = buildScreenSharePublishOptions({ resolution: '1080p', fps: 60, simulcast: true });
    expect(multi.simulcast).toBe(true);
    expect(multi.screenShareSimulcastLayers?.length).toBe(1);
    expect(multi.screenShareSimulcastLayers?.[0].height).toBe(720);
  });

  it('maps manual viewer quality overrides and automatic adaptive layout rules', () => {
    expect(
      resolveSubscriberVideoQuality({
        focused: false,
        compact: true,
        isPiP: false,
        viewerDataSaver: false,
        viewerQualityPref: 'high',
        connectionQuality: 'good',
        isScreenShare: true,
      }),
    ).toBe(VideoQuality.HIGH);

    expect(
      resolveSubscriberVideoQuality({
        focused: true,
        compact: false,
        isPiP: false,
        viewerDataSaver: false,
        viewerQualityPref: 'medium',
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
        viewerQualityPref: 'low',
        connectionQuality: 'excellent',
        isScreenShare: false,
      }),
    ).toBe(VideoQuality.LOW);

    expect(
      resolveSubscriberVideoQuality({
        focused: true,
        compact: false,
        isPiP: false,
        viewerDataSaver: false,
        viewerQualityPref: 'auto',
        connectionQuality: 'good',
        isScreenShare: true,
      }),
    ).toBe(VideoQuality.HIGH);
  });

  it('protects alone dynacast cameras from false stall alarms while catching dead tracks and viewer stalls (K5)', () => {
    // Alone in room: framesEncoded === 0 is expected under LiveKit dynacast.
    expect(
      evaluateCameraStallDecision({
        localTrackLive: true,
        localCaptureDimsZero: false,
        remoteViewerCount: 0,
        hasOutboundVideoReport: true,
        framesEncoded: 0,
        bytesSent: 0,
      }),
    ).toBe('ok_alone_dynacast');

    // Alone in room with dead local track MUST still trigger local recovery.
    expect(
      evaluateCameraStallDecision({
        localTrackLive: false,
        localCaptureDimsZero: false,
        remoteViewerCount: 0,
        hasOutboundVideoReport: false,
        framesEncoded: 0,
        bytesSent: 0,
      }),
    ).toBe('stalled_local');

    // Remote viewer present with 0 encoded frames and 0 bytes MUST trigger codec fallback.
    expect(
      evaluateCameraStallDecision({
        localTrackLive: true,
        localCaptureDimsZero: false,
        remoteViewerCount: 1,
        hasOutboundVideoReport: true,
        framesEncoded: 0,
        bytesSent: 0,
      }),
    ).toBe('stalled_encoder');

    // Remote viewer present with real encoded frames is healthy.
    expect(
      evaluateCameraStallDecision({
        localTrackLive: true,
        localCaptureDimsZero: false,
        remoteViewerCount: 1,
        hasOutboundVideoReport: true,
        framesEncoded: 120,
        bytesSent: 400_000,
      }),
    ).toBe('healthy');
  });
});
