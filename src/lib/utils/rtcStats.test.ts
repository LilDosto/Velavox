import { describe, expect, it } from 'vitest';
import {
  createRttSmoother,
  extractActiveCandidatePairStats,
  pushRttSample,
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
});
