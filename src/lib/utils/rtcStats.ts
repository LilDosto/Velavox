/**
 * Pure WebRTC RTCStatsReport helpers:
 * - Active candidate-pair RTT / bitrate / transport extraction via `transport.selectedCandidatePairId`
 *   (prevents ghost ~1000 ms pings from stale/un-nominated `succeeded` candidate pairs).
 * - Warmup spike filter + 3-sample median smoother.
 * - Live outbound/inbound video diagnostics (codec, resolution, FPS, bitrate, qualityLimitationReason).
 */

export type IceProtocol = 'udp' | 'tcp' | null;
export type IceCandidateKind = 'host' | 'srflx' | 'prflx' | 'relay' | null;

export interface ActiveCandidatePairStats {
  pairId: string | null;
  rttMs: number | null;
  availableOutgoingBitrate: number | null;
  protocol: IceProtocol;
  candidateType: IceCandidateKind;
}

export interface RttSmootherState {
  startedAtMs: number;
  samples: number[];
  lastValidMs: number | null;
}

export interface VideoStreamDiag {
  direction: 'outbound' | 'inbound';
  codec: string | null;
  encoderImplementation: string | null;
  decoderImplementation: string | null;
  width: number | null;
  height: number | null;
  fps: number | null;
  bitrateKbps: number | null;
  qualityLimitationReason: string | null;
  packetLossPct: number | null;
  freezeCount?: number | null;
  framesDropped?: number | null;
  layerCount?: number;
}

export interface AudioStreamDiag {
  direction: 'outbound' | 'inbound';
  codec: string | null;
  bitrateKbps: number | null;
  packetLossPct: number | null;
  jitterMs: number | null;
}

/**
 * True when outbound video is CPU-limited on a software encoder (OpenH264 / libvpx),
 * indicating hardware acceleration is unavailable for the active codec.
 */
export function isSoftwareCpuBottleneck(diag: VideoStreamDiag | null | undefined): boolean {
  if (!diag || diag.direction !== 'outbound') return false;
  if (diag.qualityLimitationReason !== 'cpu') return false;
  const impl = diag.encoderImplementation ?? '';
  return /openh264|libvpx|software/i.test(impl);
}

export interface WebRtcDiagnostics {
  rttMs: number | null;
  protocol: IceProtocol;
  candidateType: IceCandidateKind;
  availableOutgoingKbps: number | null;
  outboundVideo: VideoStreamDiag | null;
  inboundVideo: VideoStreamDiag | null;
  outboundCamera?: VideoStreamDiag | null;
  outboundScreen?: VideoStreamDiag | null;
  inboundCamera?: VideoStreamDiag | null;
  inboundScreen?: VideoStreamDiag | null;
  inboundAudio?: AudioStreamDiag | null;
  outboundAudio?: AudioStreamDiag | null;
  e2eeActive?: boolean;
  e2eeEpoch?: number | null;
  updatedAt: number;
}

export interface BitrateCounterSnapshot {
  bytes: number;
  timestampMs: number;
  packetsLost?: number;
  packetsReceived?: number;
}

export interface VideoTrackHints {
  screenTrackIds?: ReadonlySet<string>;
  cameraTrackIds?: ReadonlySet<string>;
}

export const ICE_WARMUP_FILTER_MS = 3_000;
export const ICE_WARMUP_SPIKE_THRESHOLD_MS = 250;

export function createRttSmoother(startedAtMs = Date.now()): RttSmootherState {
  return {
    startedAtMs,
    samples: [],
    lastValidMs: null,
  };
}

/**
 * Push a newly measured active-pair RTT sample into the 3-sample median smoother.
 * During the first 3 seconds of a call, single ICE/DTLS handshake spikes (>= 250 ms)
 * are ignored so they neither flash red in the UI nor trigger uplink adaptation.
 */
export function pushRttSample(
  state: RttSmootherState,
  rawRttMs: number | null,
  nowMs: number,
): { state: RttSmootherState; smoothedMs: number | null } {
  if (rawRttMs === null || !Number.isFinite(rawRttMs) || rawRttMs < 0) {
    return { state, smoothedMs: state.lastValidMs };
  }

  const clamped = Math.round(rawRttMs);
  const inWarmup = nowMs - state.startedAtMs < ICE_WARMUP_FILTER_MS;
  if (inWarmup && clamped >= ICE_WARMUP_SPIKE_THRESHOLD_MS) {
    return { state, smoothedMs: state.lastValidMs };
  }

  const nextSamples = [...state.samples, clamped].slice(-3);
  const sorted = [...nextSamples].sort((a, b) => a - b);
  const median =
    sorted.length === 2
      ? Math.round((sorted[0] + sorted[1]) / 2)
      : sorted[Math.floor(sorted.length / 2)];

  const nextState: RttSmootherState = {
    startedAtMs: state.startedAtMs,
    samples: nextSamples,
    lastValidMs: median,
  };
  return { state: nextState, smoothedMs: median };
}

function normalizeProtocol(raw: unknown): IceProtocol {
  if (typeof raw !== 'string') return null;
  const low = raw.toLowerCase();
  if (low === 'udp') return 'udp';
  if (low === 'tcp') return 'tcp';
  return null;
}

function normalizeCandidateType(raw: unknown): IceCandidateKind {
  if (typeof raw !== 'string') return null;
  const low = raw.toLowerCase();
  if (low === 'host' || low === 'srflx' || low === 'prflx' || low === 'relay') {
    return low;
  }
  return null;
}

/**
 * Extract RTT, BWE, protocol, and candidate type strictly from the ACTIVE selected
 * `candidate-pair` referenced by `transport.selectedCandidatePairId`.
 * Falls back to a `nominated && state === 'succeeded'` pair only when the report
 * contains no `transport` entry (e.g. minimal mocks). Never trusts an arbitrary
 * un-nominated `state === 'succeeded'` pair.
 */
export function extractActiveCandidatePairStats(
  stats: RTCStatsReport | Iterable<[string, Record<string, unknown>]> | null | undefined,
): ActiveCandidatePairStats {
  const empty: ActiveCandidatePairStats = {
    pairId: null,
    rttMs: null,
    availableOutgoingBitrate: null,
    protocol: null,
    candidateType: null,
  };
  if (!stats) return empty;

  const byId = new Map<string, Record<string, unknown>>();
  let selectedPairId: string | null = null;
  let fallbackNominatedPair: Record<string, unknown> | null = null;

  const visit = (rawReport: unknown, key?: string) => {
    if (!rawReport || typeof rawReport !== 'object') return;
    const report = rawReport as Record<string, unknown>;
    const id = typeof report.id === 'string' ? report.id : key;
    if (id) byId.set(id, report);

    if (
      report.type === 'transport' &&
      typeof report.selectedCandidatePairId === 'string' &&
      report.selectedCandidatePairId.length > 0
    ) {
      // Prefer the transport with active traffic if multiple transports exist
      if (!selectedPairId || (typeof report.bytesSent === 'number' && report.bytesSent > 0)) {
        selectedPairId = report.selectedCandidatePairId;
      }
    }

    if (
      report.type === 'candidate-pair' &&
      report.state === 'succeeded' &&
      (report.selected === true || report.nominated === true)
    ) {
      if (
        !fallbackNominatedPair ||
        (report.selected === true && fallbackNominatedPair.selected !== true)
      ) {
        fallbackNominatedPair = report;
      }
    }
  };

  if (typeof (stats as RTCStatsReport).forEach === 'function') {
    (stats as RTCStatsReport).forEach((value, key) => visit(value, key));
  } else {
    for (const [key, value] of stats as Iterable<[string, Record<string, unknown>]>) {
      visit(value, key);
    }
  }

  const activePair =
    (selectedPairId ? byId.get(selectedPairId) ?? null : null) ?? fallbackNominatedPair;
  if (!activePair) return empty;

  const rttSec = activePair.currentRoundTripTime;
  const rttMs =
    typeof rttSec === 'number' && Number.isFinite(rttSec) && rttSec >= 0
      ? Math.round(rttSec * 1000)
      : null;

  const bwe = activePair.availableOutgoingBitrate;
  const availableOutgoingBitrate =
    typeof bwe === 'number' && Number.isFinite(bwe) && bwe > 0 ? bwe : null;

  const localCand =
    typeof activePair.localCandidateId === 'string'
      ? byId.get(activePair.localCandidateId)
      : undefined;
  const remoteCand =
    typeof activePair.remoteCandidateId === 'string'
      ? byId.get(activePair.remoteCandidateId)
      : undefined;

  const localType = normalizeCandidateType(localCand?.candidateType);
  const remoteType = normalizeCandidateType(remoteCand?.candidateType);
  const candidateType: IceCandidateKind =
    localType === 'relay' || remoteType === 'relay'
      ? 'relay'
      : (localType ?? remoteType);

  const protocol: IceProtocol =
    normalizeProtocol(localCand?.protocol) ??
    normalizeProtocol(localCand?.relayProtocol) ??
    normalizeProtocol(remoteCand?.protocol);

  return {
    pairId: typeof activePair.id === 'string' ? activePair.id : selectedPairId,
    rttMs,
    availableOutgoingBitrate,
    protocol,
    candidateType,
  };
}

function cleanCodecName(mimeType: unknown): string | null {
  if (typeof mimeType !== 'string' || !mimeType) return null;
  const slash = mimeType.indexOf('/');
  return (slash >= 0 ? mimeType.slice(slash + 1) : mimeType).toUpperCase();
}

function buildDiagFromRtpGroup(
  rtpReports: Record<string, unknown>[],
  direction: 'outbound' | 'inbound',
  codecs: Map<string, string>,
  maxFractionLost: number | null,
  prevCounters: Map<string, BitrateCounterSnapshot>,
  keyPrefix: string,
): VideoStreamDiag | null {
  if (rtpReports.length === 0) return null;

  // Pick the highest-resolution active video stream (e.g. top simulcast layer) for metadata.
  let best = rtpReports[0];
  let bestScore = -1;
  for (const r of rtpReports) {
    const w = typeof r.frameWidth === 'number' ? r.frameWidth : 0;
    const h = typeof r.frameHeight === 'number' ? r.frameHeight : 0;
    const bytes =
      typeof (direction === 'outbound' ? r.bytesSent : r.bytesReceived) === 'number'
        ? ((direction === 'outbound' ? r.bytesSent : r.bytesReceived) as number)
        : 0;
    const score = w * h * 1000 + (bytes > 0 ? 1 : 0);
    if (score > bestScore) {
      bestScore = score;
      best = r;
    }
  }

  const width =
    typeof best.frameWidth === 'number' && best.frameWidth > 0 ? Math.round(best.frameWidth) : null;
  const height =
    typeof best.frameHeight === 'number' && best.frameHeight > 0 ? Math.round(best.frameHeight) : null;
  const fps =
    typeof best.framesPerSecond === 'number' && Number.isFinite(best.framesPerSecond)
      ? Math.round(best.framesPerSecond)
      : null;

  // Sum delta bitrates across all active simulcast layers in this group.
  let totalKbps = 0;
  let hasAnyBitrate = false;
  let totalDeltaLost = 0;
  let totalDeltaRecv = 0;
  let hasDeltaPackets = false;
  for (const r of rtpReports) {
    const rawBytes = direction === 'outbound' ? r.bytesSent : r.bytesReceived;
    const rawTs = r.timestamp;
    const counterKey = `${direction}:${String(r.id ?? r.ssrc ?? keyPrefix)}`;
    const prev = prevCounters.get(counterKey);
    const currLost = typeof r.packetsLost === 'number' ? Math.max(0, r.packetsLost) : undefined;
    const currRecv = typeof r.packetsReceived === 'number' ? Math.max(0, r.packetsReceived) : undefined;

    if (typeof rawBytes === 'number' && typeof rawTs === 'number') {
      if (prev && rawTs > prev.timestampMs && rawBytes >= prev.bytes) {
        const dtSec = (rawTs - prev.timestampMs) / 1000;
        if (dtSec > 0.2) {
          totalKbps += ((rawBytes - prev.bytes) * 8) / dtSec / 1000;
          hasAnyBitrate = true;
        }
      }
    }
    if (direction === 'inbound' && currLost !== undefined && currRecv !== undefined) {
      if (
        prev &&
        prev.packetsLost !== undefined &&
        prev.packetsReceived !== undefined &&
        currLost >= prev.packetsLost &&
        currRecv >= prev.packetsReceived
      ) {
        totalDeltaLost += currLost - prev.packetsLost;
        totalDeltaRecv += currRecv - prev.packetsReceived;
        hasDeltaPackets = true;
      }
    }
    if (typeof rawBytes === 'number' && typeof rawTs === 'number') {
      prevCounters.set(counterKey, {
        bytes: rawBytes,
        timestampMs: rawTs,
        packetsLost: currLost,
        packetsReceived: currRecv,
      });
    }
  }
  const bitrateKbps = hasAnyBitrate ? Math.round(totalKbps) : null;

  const codec =
    typeof best.codecId === 'string' ? (codecs.get(best.codecId) ?? null) : null;

  const encoderImplementation =
    direction === 'outbound' &&
    typeof best.encoderImplementation === 'string' &&
    best.encoderImplementation.trim().length > 0
      ? best.encoderImplementation.trim()
      : null;

  const decoderImplementation =
    direction === 'inbound' &&
    typeof best.decoderImplementation === 'string' &&
    best.decoderImplementation.trim().length > 0
      ? best.decoderImplementation.trim()
      : null;

  const qualityLimitationReason =
    direction === 'outbound' && typeof best.qualityLimitationReason === 'string'
      ? best.qualityLimitationReason
      : null;

  let packetLossPct: number | null = null;
  if (direction === 'outbound' && maxFractionLost !== null) {
    packetLossPct = Math.round(maxFractionLost * 1000) / 10;
  } else if (direction === 'inbound') {
    if (hasDeltaPackets) {
      const total = totalDeltaRecv + totalDeltaLost;
      packetLossPct = total > 0 ? Math.round((totalDeltaLost / total) * 1000) / 10 : 0;
    } else if (
      typeof best.packetsLost === 'number' &&
      typeof best.packetsReceived === 'number' &&
      best.packetsReceived + Math.max(0, best.packetsLost) > 0
    ) {
      const total = best.packetsReceived + Math.max(0, best.packetsLost);
      packetLossPct = Math.round((Math.max(0, best.packetsLost) / total) * 1000) / 10;
    }
  }

  const freezeCount =
    direction === 'inbound' && typeof best.freezeCount === 'number' && Number.isFinite(best.freezeCount)
      ? Math.max(0, Math.round(best.freezeCount))
      : null;
  const framesDropped =
    direction === 'inbound' && typeof best.framesDropped === 'number' && Number.isFinite(best.framesDropped)
      ? Math.max(0, Math.round(best.framesDropped))
      : null;

  return {
    direction,
    codec,
    encoderImplementation,
    decoderImplementation,
    width,
    height,
    fps,
    bitrateKbps,
    qualityLimitationReason,
    packetLossPct,
    freezeCount,
    framesDropped,
    layerCount: rtpReports.length,
  };
}

function classifyVideoStreamKind(
  report: Record<string, unknown>,
  mediaSources: Map<string, Record<string, unknown>>,
  hints?: VideoTrackHints,
): 'screen' | 'camera' | 'unknown' {
  const trackId = typeof report.trackIdentifier === 'string' ? report.trackIdentifier : null;
  if (trackId) {
    if (hints?.screenTrackIds?.has(trackId)) return 'screen';
    if (hints?.cameraTrackIds?.has(trackId)) return 'camera';
  }
  const sourceId = typeof report.mediaSourceId === 'string' ? report.mediaSourceId : null;
  const src = sourceId ? mediaSources.get(sourceId) : undefined;
  const contentType = typeof src?.contentType === 'string' ? src.contentType.toLowerCase() : '';
  if (contentType === 'screenshare' || contentType === 'screen') return 'screen';
  const contentHint = typeof report.contentHint === 'string' ? report.contentHint.toLowerCase() : '';
  if (contentHint === 'detail') return 'screen';
  return 'unknown';
}

export function extractVideoStreamDiag(
  stats: RTCStatsReport | null | undefined,
  direction: 'outbound' | 'inbound',
  prevCounters: Map<string, BitrateCounterSnapshot>,
): VideoStreamDiag | null {
  return extractSplitVideoDiags(stats, direction, prevCounters).best;
}

export function extractSplitVideoDiags(
  stats: RTCStatsReport | null | undefined,
  direction: 'outbound' | 'inbound',
  prevCounters: Map<string, BitrateCounterSnapshot>,
  hints?: VideoTrackHints,
): { camera: VideoStreamDiag | null; screen: VideoStreamDiag | null; best: VideoStreamDiag | null } {
  if (!stats) return { camera: null, screen: null, best: null };

  const codecs = new Map<string, string>();
  const mediaSources = new Map<string, Record<string, unknown>>();
  const rtpReports: Record<string, unknown>[] = [];
  let maxFractionLost: number | null = null;

  stats.forEach((raw) => {
    const r = raw as unknown as Record<string, unknown>;
    if (r.type === 'codec' && typeof r.id === 'string') {
      const name = cleanCodecName(r.mimeType);
      if (name) codecs.set(r.id, name);
    } else if (r.type === 'media-source' && typeof r.id === 'string') {
      mediaSources.set(r.id, r);
    } else if (
      r.type === (direction === 'outbound' ? 'outbound-rtp' : 'inbound-rtp') &&
      (r.kind === 'video' || r.mediaType === 'video')
    ) {
      if (direction === 'outbound' && r.active === false) return;
      rtpReports.push(r);
    } else if (
      direction === 'outbound' &&
      r.type === 'remote-inbound-rtp' &&
      (r.kind === 'video' || r.mediaType === 'video') &&
      typeof r.fractionLost === 'number' &&
      Number.isFinite(r.fractionLost)
    ) {
      maxFractionLost = Math.max(maxFractionLost ?? 0, r.fractionLost);
    }
  });

  if (rtpReports.length === 0) return { camera: null, screen: null, best: null };

  const cameraReports: Record<string, unknown>[] = [];
  const screenReports: Record<string, unknown>[] = [];
  for (const r of rtpReports) {
    const kind = classifyVideoStreamKind(r, mediaSources, hints);
    if (kind === 'screen') screenReports.push(r);
    else if (kind === 'camera') cameraReports.push(r);
  }

  const camera = buildDiagFromRtpGroup(cameraReports, direction, codecs, maxFractionLost, prevCounters, 'cam');
  const screen = buildDiagFromRtpGroup(screenReports, direction, codecs, maxFractionLost, prevCounters, 'scr');

  let best: VideoStreamDiag | null = null;
  if (cameraReports.length === 0 && screenReports.length === 0) {
    // Group simulcast layers belonging to the same mid/track for accurate combined bitrate.
    best = buildDiagFromRtpGroup(rtpReports, direction, codecs, maxFractionLost, prevCounters, 'vid');
  } else {
    const pickArea = (d: VideoStreamDiag | null) => (d ? (d.width ?? 0) * (d.height ?? 0) : -1);
    best = pickArea(screen) >= pickArea(camera) ? (screen ?? camera) : (camera ?? screen);
  }

  return { camera, screen, best };
}

export function extractAudioStreamDiag(
  stats: RTCStatsReport | null | undefined,
  direction: 'outbound' | 'inbound',
  prevCounters: Map<string, BitrateCounterSnapshot>,
): AudioStreamDiag | null {
  if (!stats) return null;

  const codecs = new Map<string, string>();
  const rtpReports: Record<string, unknown>[] = [];
  let maxFractionLost: number | null = null;

  stats.forEach((raw) => {
    const r = raw as unknown as Record<string, unknown>;
    if (r.type === 'codec' && typeof r.id === 'string') {
      const name = cleanCodecName(r.mimeType);
      if (name) codecs.set(r.id, name);
    } else if (
      r.type === (direction === 'outbound' ? 'outbound-rtp' : 'inbound-rtp') &&
      (r.kind === 'audio' || r.mediaType === 'audio')
    ) {
      if (direction === 'outbound' && r.active === false) return;
      rtpReports.push(r);
    } else if (
      direction === 'outbound' &&
      r.type === 'remote-inbound-rtp' &&
      (r.kind === 'audio' || r.mediaType === 'audio') &&
      typeof r.fractionLost === 'number' &&
      Number.isFinite(r.fractionLost)
    ) {
      maxFractionLost = Math.max(maxFractionLost ?? 0, r.fractionLost);
    }
  });

  if (rtpReports.length === 0) return null;

  let totalKbps = 0;
  let hasAnyBitrate = false;
  let totalDeltaLost = 0;
  let totalDeltaRecv = 0;
  let hasDeltaPackets = false;
  let maxJitterMs: number | null = null;
  let codec: string | null = null;

  for (const r of rtpReports) {
    if (!codec && typeof r.codecId === 'string') codec = codecs.get(r.codecId) ?? null;
    const rawBytes = direction === 'outbound' ? r.bytesSent : r.bytesReceived;
    const rawTs = r.timestamp;
    const key = `aud:${direction}:${String(r.id ?? r.ssrc ?? 'audio')}`;
    const prev = prevCounters.get(key);
    const currLost = typeof r.packetsLost === 'number' ? Math.max(0, r.packetsLost) : undefined;
    const currRecv = typeof r.packetsReceived === 'number' ? Math.max(0, r.packetsReceived) : undefined;

    if (typeof rawBytes === 'number' && typeof rawTs === 'number') {
      if (prev && rawTs > prev.timestampMs && rawBytes >= prev.bytes) {
        const dtSec = (rawTs - prev.timestampMs) / 1000;
        if (dtSec > 0.2) {
          totalKbps += ((rawBytes - prev.bytes) * 8) / dtSec / 1000;
          hasAnyBitrate = true;
        }
      }
      prevCounters.set(key, {
        bytes: rawBytes,
        timestampMs: rawTs,
        packetsLost: currLost,
        packetsReceived: currRecv,
      });
    }
    if (direction === 'inbound' && currLost !== undefined && currRecv !== undefined) {
      if (
        prev &&
        prev.packetsLost !== undefined &&
        prev.packetsReceived !== undefined &&
        currLost >= prev.packetsLost &&
        currRecv >= prev.packetsReceived
      ) {
        totalDeltaLost += currLost - prev.packetsLost;
        totalDeltaRecv += currRecv - prev.packetsReceived;
        hasDeltaPackets = true;
      }
    }
    if (direction === 'inbound' && typeof r.jitter === 'number' && Number.isFinite(r.jitter)) {
      const ms = Math.round(r.jitter * 1000);
      maxJitterMs = maxJitterMs === null ? ms : Math.max(maxJitterMs, ms);
    }
  }

  let packetLossPct: number | null = null;
  if (direction === 'outbound' && maxFractionLost !== null) {
    packetLossPct = Math.round(maxFractionLost * 1000) / 10;
  } else if (direction === 'inbound' && hasDeltaPackets) {
    const total = totalDeltaRecv + totalDeltaLost;
    packetLossPct = total > 0 ? Math.round((totalDeltaLost / total) * 1000) / 10 : 0;
  }

  return {
    direction,
    codec,
    bitrateKbps: hasAnyBitrate ? Math.round(totalKbps) : null,
    packetLossPct,
    jitterMs: maxJitterMs,
  };
}
