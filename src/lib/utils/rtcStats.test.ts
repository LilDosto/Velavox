import { describe, expect, it } from 'vitest';
import {
  createRttSmoother,
  extractActiveCandidatePairStats,
  extractAudioStreamDiag,
  extractSplitVideoDiags,
  pushRttSample,
  type BitrateCounterSnapshot,
} from './rtcStats';

describe('rtcStats', () => {
  it('reads RTT/protocol strictly from transport.selectedCandidatePairId and ignores stale 1000ms succeeded pairs', () => {
    const fakeReport = new Map<string, Record<string, unknown>>([
      [
        'T01',
        {
          id: 'T01',
          type: 'transport',
          selectedCandidatePairId: 'CP_ACTIVE_UDP',
          bytesSent: 150_000,
        },
      ],
      [
        'LC_UDP',
        {
          id: 'LC_UDP',
          type: 'local-candidate',
          protocol: 'udp',
          candidateType: 'srflx',
        },
      ],
      [
        'RC_UDP',
        {
          id: 'RC_UDP',
          type: 'remote-candidate',
          protocol: 'udp',
          candidateType: 'host',
        },
      ],
      [
        'LC_RELAY',
        {
          id: 'LC_RELAY',
          type: 'local-candidate',
          protocol: 'tcp',
          candidateType: 'relay',
        },
      ],
      [
        'CP_ACTIVE_UDP',
        {
          id: 'CP_ACTIVE_UDP',
          type: 'candidate-pair',
          state: 'succeeded',
          nominated: true,
          localCandidateId: 'LC_UDP',
          remoteCandidateId: 'RC_UDP',
          currentRoundTripTime: 0.032,
          availableOutgoingBitrate: 9_200_000,
        },
      ],
      // Stale secondary pair that appears LATER in iteration order with a 1000ms ghost RTT
      [
        'CP_STALE_RELAY',
        {
          id: 'CP_STALE_RELAY',
          type: 'candidate-pair',
          state: 'succeeded',
          nominated: false,
          localCandidateId: 'LC_RELAY',
          remoteCandidateId: 'RC_UDP',
          currentRoundTripTime: 1.012,
          availableOutgoingBitrate: 120_000,
        },
      ],
    ]);

    const res = extractActiveCandidatePairStats(fakeReport);
    expect(res.pairId).toBe('CP_ACTIVE_UDP');
    expect(res.rttMs).toBe(32);
    expect(res.availableOutgoingBitrate).toBe(9_200_000);
    expect(res.protocol).toBe('udp');
    expect(res.candidateType).toBe('srflx');
  });

  it('ignores initial ICE/DTLS warmup spikes and smooths single-sample outliers with 3-sample median', () => {
    let smoother = createRttSmoother(1_000);

    // 1000ms spike during first 3s warmup is ignored
    let out = pushRttSample(smoother, 1020, 2_500);
    expect(out.smoothedMs).toBeNull();
    smoother = out.state;

    // Healthy sample even during warmup is accepted immediately
    out = pushRttSample(smoother, 34, 3_000);
    expect(out.smoothedMs).toBe(34);
    smoother = out.state;

    // Post-warmup normal sample
    out = pushRttSample(smoother, 38, 5_000);
    expect(out.smoothedMs).toBe(36);
    smoother = out.state;

    // Isolated 980ms spike is rejected by 3-sample median ([34, 38, 980] -> 38)
    out = pushRttSample(smoother, 980, 7_000);
    expect(out.smoothedMs).toBe(38);
    smoother = out.state;

    // Window [38, 980, 40] -> median 40
    out = pushRttSample(smoother, 40, 9_000);
    expect(out.smoothedMs).toBe(40);
    smoother = out.state;

    // Window [980, 40, 36] -> median 40; next sample [40, 36, 38] -> median 38
    out = pushRttSample(smoother, 36, 11_000);
    expect(out.smoothedMs).toBe(40);
    smoother = out.state;

    out = pushRttSample(smoother, 38, 13_000);
    expect(out.smoothedMs).toBe(38);
  });

  it('computes interval-delta inbound packet loss, sums simulcast layers, and splits camera vs screen (Y6)', () => {
    const counters = new Map<string, BitrateCounterSnapshot>();

    const outReport1 = new Map<string, Record<string, unknown>>([
      ['codec_h264', { id: 'codec_h264', type: 'codec', mimeType: 'video/H264' }],
      [
        'out_cam_lo',
        {
          id: 'out_cam_lo',
          type: 'outbound-rtp',
          kind: 'video',
          active: true,
          trackIdentifier: 'cam-1',
          codecId: 'codec_h264',
          frameWidth: 854,
          frameHeight: 480,
          framesPerSecond: 30,
          bytesSent: 100_000,
          timestamp: 1000,
        },
      ],
      [
        'out_cam_hi',
        {
          id: 'out_cam_hi',
          type: 'outbound-rtp',
          kind: 'video',
          active: true,
          trackIdentifier: 'cam-1',
          codecId: 'codec_h264',
          frameWidth: 1280,
          frameHeight: 720,
          framesPerSecond: 30,
          bytesSent: 400_000,
          timestamp: 1000,
        },
      ],
      [
        'out_scr',
        {
          id: 'out_scr',
          type: 'outbound-rtp',
          kind: 'video',
          active: true,
          trackIdentifier: 'scr-1',
          codecId: 'codec_h264',
          frameWidth: 1920,
          frameHeight: 1080,
          framesPerSecond: 60,
          bytesSent: 1_000_000,
          timestamp: 1000,
        },
      ],
    ]) as unknown as RTCStatsReport;

    const hints = {
      cameraTrackIds: new Set(['cam-1']),
      screenTrackIds: new Set(['scr-1']),
    };
    extractSplitVideoDiags(outReport1, 'outbound', counters, hints);

    const outReport2 = new Map<string, Record<string, unknown>>([
      ['codec_h264', { id: 'codec_h264', type: 'codec', mimeType: 'video/H264' }],
      [
        'out_cam_lo',
        {
          id: 'out_cam_lo',
          type: 'outbound-rtp',
          kind: 'video',
          active: true,
          trackIdentifier: 'cam-1',
          codecId: 'codec_h264',
          frameWidth: 854,
          frameHeight: 480,
          framesPerSecond: 30,
          bytesSent: 150_000, // +50k bytes / 1s = 400 kbps
          timestamp: 2000,
        },
      ],
      [
        'out_cam_hi',
        {
          id: 'out_cam_hi',
          type: 'outbound-rtp',
          kind: 'video',
          active: true,
          trackIdentifier: 'cam-1',
          codecId: 'codec_h264',
          frameWidth: 1280,
          frameHeight: 720,
          framesPerSecond: 30,
          bytesSent: 650_000, // +250k bytes / 1s = 2000 kbps
          timestamp: 2000,
        },
      ],
      [
        'out_scr',
        {
          id: 'out_scr',
          type: 'outbound-rtp',
          kind: 'video',
          active: true,
          trackIdentifier: 'scr-1',
          codecId: 'codec_h264',
          frameWidth: 1920,
          frameHeight: 1080,
          framesPerSecond: 60,
          bytesSent: 1_500_000, // +500k bytes / 1s = 4000 kbps
          timestamp: 2000,
        },
      ],
    ]) as unknown as RTCStatsReport;

    const splitOut = extractSplitVideoDiags(outReport2, 'outbound', counters, hints);
    expect(splitOut.camera?.layerCount).toBe(2);
    expect(splitOut.camera?.bitrateKbps).toBe(2400);
    expect(splitOut.screen?.bitrateKbps).toBe(4000);

    // Inbound delta packet loss: 50 lifetime losses earlier must yield 0.0% on a clean interval!
    const in1 = new Map<string, Record<string, unknown>>([
      ['codec_vp9', { id: 'codec_vp9', type: 'codec', mimeType: 'video/VP9' }],
      [
        'in_scr',
        {
          id: 'in_scr',
          type: 'inbound-rtp',
          kind: 'video',
          trackIdentifier: 'scr-1',
          codecId: 'codec_vp9',
          frameWidth: 1920,
          frameHeight: 1080,
          framesPerSecond: 60,
          bytesReceived: 500_000,
          packetsReceived: 1000,
          packetsLost: 50,
          freezeCount: 2,
          framesDropped: 5,
          timestamp: 1000,
        },
      ],
    ]) as unknown as RTCStatsReport;
    extractSplitVideoDiags(in1, 'inbound', counters, hints);

    const in2 = new Map<string, Record<string, unknown>>([
      ['codec_vp9', { id: 'codec_vp9', type: 'codec', mimeType: 'video/VP9' }],
      [
        'in_scr',
        {
          id: 'in_scr',
          type: 'inbound-rtp',
          kind: 'video',
          trackIdentifier: 'scr-1',
          codecId: 'codec_vp9',
          frameWidth: 1920,
          frameHeight: 1080,
          framesPerSecond: 60,
          bytesReceived: 1_000_000,
          packetsReceived: 1500,
          packetsLost: 50, // zero NEW losses in this interval!
          freezeCount: 2,
          framesDropped: 6,
          timestamp: 2000,
        },
      ],
    ]) as unknown as RTCStatsReport;
    const splitIn = extractSplitVideoDiags(in2, 'inbound', counters, hints);
    expect(splitIn.screen?.packetLossPct).toBe(0);
    expect(splitIn.screen?.freezeCount).toBe(2);
    expect(splitIn.screen?.framesDropped).toBe(6);

    // Audio jitter & delta packet loss
    const aud1 = new Map<string, Record<string, unknown>>([
      ['codec_opus', { id: 'codec_opus', type: 'codec', mimeType: 'audio/opus' }],
      [
        'aud_in',
        {
          id: 'aud_in',
          type: 'inbound-rtp',
          kind: 'audio',
          codecId: 'codec_opus',
          bytesReceived: 10_000,
          packetsReceived: 100,
          packetsLost: 2,
          jitter: 0.015,
          timestamp: 1000,
        },
      ],
    ]) as unknown as RTCStatsReport;
    extractAudioStreamDiag(aud1, 'inbound', counters);
    const aud2 = new Map<string, Record<string, unknown>>([
      ['codec_opus', { id: 'codec_opus', type: 'codec', mimeType: 'audio/opus' }],
      [
        'aud_in',
        {
          id: 'aud_in',
          type: 'inbound-rtp',
          kind: 'audio',
          codecId: 'codec_opus',
          bytesReceived: 18_000,
          packetsReceived: 198,
          packetsLost: 4, // 2 lost out of 100 total delta = 2.0%
          jitter: 0.018,
          timestamp: 2000,
        },
      ],
    ]) as unknown as RTCStatsReport;
    const audDiag = extractAudioStreamDiag(aud2, 'inbound', counters);
    expect(audDiag?.codec).toBe('OPUS');
    expect(audDiag?.jitterMs).toBe(18);
    expect(audDiag?.packetLossPct).toBe(2);
  });
});
