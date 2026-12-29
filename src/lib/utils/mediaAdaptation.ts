import type {
  ConnectionQuality,
  TrackPublishOptions,
  VideoCodec,
  VideoPreset,
  VideoQuality,
} from 'livekit-client';

// Mirror LiveKit wire enums locally so cameraQuality / mediaAdaptation do not
// force `livekit-client` into the initial eager bundle.
const LK_VIDEO_QUALITY = {
  LOW: 0 as VideoQuality,
  MEDIUM: 1 as VideoQuality,
  HIGH: 2 as VideoQuality,
} as const;

const LK_CONN_QUALITY = {
  Excellent: 'excellent',
  Good: 'good',
  Poor: 'poor',
  Lost: 'lost',
} as const;

function makeVideoPreset(
  width: number,
  height: number,
  maxBitrate: number,
  maxFramerate: number,
): VideoPreset {
  return {
    width,
    height,
    aspectRatio: width / height,
    encoding: { maxBitrate, maxFramerate },
  } as VideoPreset;
}
import {
  effectiveDegradationPreference,
  screenShareMaxBitrate,
  type ScreenShareFps,
  type ScreenShareQuality,
  type ScreenShareResolution,
} from './screenShareQuality';

export type UplinkTier = 'ultraLow' | 'low' | 'balanced' | 'high';
export type LiveConnectionQuality = 'excellent' | 'good' | 'poor' | 'lost' | 'unknown';
export type ViewerVideoQualityPref = 'auto' | 'high' | 'medium' | 'low';

export interface SenderStatsSample {
  bandwidthLimited: boolean;
  cpuLimited: boolean;
  hasNoneLimitation: boolean;
  fractionLost: number;
  rttMs: number | null;
  availableOutgoingBitrate: number | null;
}

export interface AdaptationCounters {
  congestedTicks: number;
  healthyTicks: number;
  lastAdaptAt: number;
  /** Timestamp when the track/session started; used to skip downgrades during initial GCC ramp-up. */
  startedAtMs: number;
}

export interface StepUplinkOptions {
  kind?: 'camera' | 'screen';
  /** Minimum warmup duration before allowing downgrades (default 10s for screen share, 0 for camera). */
  warmupMs?: number;
}

export const SCREEN_SHARE_WARMUP_MS = 10_000;

export const TIER_ORDER: readonly UplinkTier[] = ['ultraLow', 'low', 'balanced', 'high'] as const;

export const CAMERA_TIER_BITRATES: Record<UplinkTier, { maxBitrate: number; maxFramerate: number }> = {
  ultraLow: { maxBitrate: 220_000, maxFramerate: 15 },
  low: { maxBitrate: 500_000, maxFramerate: 24 },
  balanced: { maxBitrate: 1_250_000, maxFramerate: 30 },
  high: { maxBitrate: 1_800_000, maxFramerate: 30 },
};

export function createAdaptationCounters(startedAtMs = 0): AdaptationCounters {
  return { congestedTicks: 0, healthyTicks: 0, lastAdaptAt: 0, startedAtMs };
}

export function mapConnectionQuality(q: ConnectionQuality | string | undefined): LiveConnectionQuality {
  switch (q) {
    case LK_CONN_QUALITY.Excellent:
      return 'excellent';
    case LK_CONN_QUALITY.Good:
      return 'good';
    case LK_CONN_QUALITY.Poor:
      return 'poor';
    case LK_CONN_QUALITY.Lost:
      return 'lost';
    default:
      return 'unknown';
  }
}

export function clampTier(tier: UplinkTier, maxTier: UplinkTier): UplinkTier {
  const idx = TIER_ORDER.indexOf(tier);
  const maxIdx = TIER_ORDER.indexOf(maxTier);
  return idx > maxIdx ? maxTier : tier;
}

/**
 * Camera 3-layer simulcast publish options (180p / 360p / 720p).
 * Works cleanly with E2EE + `dynacast: true` + `adaptiveStream` so weak-downlink
 * viewers receive 180p/360p and unread upper layers automatically pause on the SFU.
 */
export function buildCameraPublishOptions(
  tier: UplinkTier,
  codec: VideoCodec = 'h264',
  lowCaptureOnly = false,
): TrackPublishOptions {
  const primary = CAMERA_TIER_BITRATES[tier];
  const simulcastLayers = lowCaptureOnly
    ? [makeVideoPreset(320, 180, 160_000, 15)]
    : [
        makeVideoPreset(320, 180, 160_000, 15),
        makeVideoPreset(640, 360, 500_000, 24),
      ];

  return {
    simulcast: true,
    videoCodec: codec,
    videoEncoding: {
      maxBitrate: primary.maxBitrate,
      maxFramerate: primary.maxFramerate,
    },
    videoSimulcastLayers: simulcastLayers,
    degradationPreference: 'maintain-framerate',
  };
}

export function computeScreenShareLowerLayer(
  resolution: ScreenShareResolution,
  fps: ScreenShareFps,
): VideoPreset {
  if (resolution === '480p') {
    return makeVideoPreset(426, 240, 220_000, Math.min(fps, 15));
  }
  if (resolution === '720p') {
    return makeVideoPreset(640, 360, fps >= 60 ? 550_000 : 350_000, Math.min(fps, 24));
  }
  // 1080p / source -> sharp 540p base layer for weak connections, grid tiles, and PiP
  return makeVideoPreset(960, 540, fps >= 60 ? 900_000 : 550_000, Math.min(fps, 30));
}

/**
 * Screen share publish options.
 * - Defaults to `simulcast: false` + `backupCodec: false` for minimal GPU/E2EE
 *   overhead and sharpest single-stream clarity.
 * - When `quality.simulcast === true` on 1080p/source shares, adds a 720p30
 *   (~1.8 Mbps) lower layer so weak-connection viewers never stall.
 * - Sets `screenShareEncoding` (NOT `videoEncoding` — fixing livekit-client ignoring
 *   `videoEncoding` for ScreenShare and defaulting to 15 FPS).
 */
export function buildScreenSharePublishOptions(
  quality: Pick<ScreenShareQuality, 'resolution' | 'fps' | 'simulcast'>,
  codec: VideoCodec = 'h264',
): TrackPublishOptions {
  const maxBitrate = screenShareMaxBitrate(quality.resolution, quality.fps);
  const enableSimulcast =
    quality.simulcast === true &&
    (quality.resolution === '1080p' || quality.resolution === 'source');

  return {
    simulcast: enableSimulcast,
    backupCodec: false,
    videoCodec: codec,
    screenShareEncoding: {
      maxBitrate,
      maxFramerate: quality.fps,
    },
    ...(enableSimulcast
      ? { screenShareSimulcastLayers: [makeVideoPreset(1280, 720, 1_800_000, 30)] }
      : {}),
    degradationPreference: effectiveDegradationPreference(quality),
  };
}

/**
 * Adjust per-layer `active` / `maxBitrate` / `maxFramerate` safely on an active
 * WebRTC RTCRtpSender without changing `scaleResolutionDownBy` (avoids pipeline resets).
 */
export function applySimulcastTierToEncodings(
  encodings: RTCRtpEncodingParameters[],
  kind: 'camera' | 'screen',
  tier: UplinkTier,
  targetMaxBitrate: number,
  targetMaxFps: number,
): RTCRtpEncodingParameters[] {
  if (encodings.length === 0) return encodings;

  if (kind === 'camera') {
    if (encodings.length >= 3) {
      // Ordered [q (180p), h (360p), f (720p)]
      const [q, h, f] = [encodings[0], encodings[1], encodings[2]];
      q.active = true;
      q.maxBitrate = tier === 'ultraLow' ? 220_000 : 160_000;
      q.maxFramerate = 15;

      h.active = tier !== 'ultraLow';
      h.maxBitrate = tier === 'high' ? 500_000 : tier === 'balanced' ? 450_000 : 500_000;
      h.maxFramerate = 24;

      f.active = tier === 'high' || tier === 'balanced';
      f.maxBitrate = tier === 'high' ? 1_800_000 : 1_250_000;
      f.maxFramerate = 30;
    } else if (encodings.length === 2) {
      const [low, high] = [encodings[0], encodings[1]];
      low.active = true;
      low.maxBitrate = tier === 'ultraLow' ? 220_000 : 160_000;
      low.maxFramerate = 15;

      high.active = tier !== 'ultraLow';
      high.maxBitrate = tier === 'high' ? 600_000 : 480_000;
      high.maxFramerate = 24;
    } else {
      const cfg = CAMERA_TIER_BITRATES[tier];
      encodings[0].active = true;
      encodings[0].maxBitrate = cfg.maxBitrate;
      encodings[0].maxFramerate = cfg.maxFramerate;
    }
    return encodings;
  }

  // Screen share
  if (encodings.length >= 2) {
    const base = encodings[0];
    const top = encodings[encodings.length - 1];
    const baseBudget = Math.min(1_200_000, Math.max(450_000, Math.round(targetMaxBitrate * 0.35)));

    if (tier === 'ultraLow') {
      base.active = true;
      base.maxBitrate = Math.min(750_000, baseBudget);
      base.maxFramerate = Math.min(targetMaxFps, 15);
      // Keep top layer softly disabled only in ultraLow; recovery probes re-enable it.
      for (let i = 1; i < encodings.length; i++) {
        encodings[i].active = false;
      }
      return encodings;
    }

    base.active = true;
    base.maxBitrate = tier === 'low' ? Math.min(800_000, baseBudget) : Math.min(1_200_000, baseBudget);
    base.maxFramerate = Math.min(targetMaxFps, tier === 'high' ? 30 : 24);

    top.active = true;
    if (tier === 'high') {
      top.maxBitrate = targetMaxBitrate;
      top.maxFramerate = targetMaxFps;
    } else if (tier === 'balanced') {
      top.maxBitrate = Math.max(1_200_000, Math.round(targetMaxBitrate * 0.75));
      top.maxFramerate = targetMaxFps;
    } else {
      // 'low': trim top bitrate moderately while preserving 30 FPS smoothness
      top.maxBitrate = Math.max(900_000, Math.round(targetMaxBitrate * 0.5));
      top.maxFramerate = targetMaxFps >= 60 ? 30 : targetMaxFps;
    }
    return encodings;
  }

  // Single screen-share stream (primary mode)
  const single = encodings[0];
  single.active = true;
  if (tier === 'high') {
    single.maxBitrate = targetMaxBitrate;
    single.maxFramerate = targetMaxFps;
  } else if (tier === 'balanced') {
    single.maxBitrate = Math.max(1_200_000, Math.round(targetMaxBitrate * 0.75));
    single.maxFramerate = targetMaxFps;
  } else if (tier === 'low') {
    single.maxBitrate = Math.max(850_000, Math.round(targetMaxBitrate * 0.5));
    single.maxFramerate = targetMaxFps >= 60 ? 30 : targetMaxFps;
  } else {
    single.maxBitrate = Math.max(550_000, Math.round(targetMaxBitrate * 0.3));
    single.maxFramerate = Math.min(targetMaxFps, 15);
  }
  return encodings;
}

function minOutgoingForTier(tier: UplinkTier): number {
  switch (tier) {
    case 'high':
      return 900_000;
    case 'balanced':
      return 550_000;
    case 'low':
      return 280_000;
    case 'ultraLow':
      return 0;
  }
}

function upgradeOutgoingThreshold(fromTier: UplinkTier): number {
  switch (fromTier) {
    case 'ultraLow':
      return 450_000;
    case 'low':
      return 850_000;
    case 'balanced':
      return 1_450_000;
    case 'high':
      return Number.POSITIVE_INFINITY;
  }
}

/**
 * Hysteresis-protected uplink tier state machine:
 * - Screen share enforces an initial warmup window (default 10s) so GCC ramp-up
 *   never falsely downgrades high-speed connections.
 * - Screen share congestion requires real packet loss (`>= 5%`), active encoder
 *   limitation (`bandwidth` / `cpu`), or sustained verified high RTT (`>= 280 ms`),
 *   and recovery does NOT deadlock on `availableOutgoingBitrate` being capped by
 *   the current throttled `maxBitrate`.
 * - Drops after 2 consecutive congested samples (~4s) with a 6s cooldown.
 * - Recovers after 5 consecutive healthy samples (~10s) with a 10s cooldown.
 */
export function stepUplinkTier(
  currentTier: UplinkTier,
  counters: AdaptationCounters,
  sample: SenderStatsSample,
  nowMs: number,
  maxTier: UplinkTier = 'high',
  options?: StepUplinkOptions,
): { nextTier: UplinkTier; counters: AdaptationCounters; changed: boolean } {
  const clamped = clampTier(currentTier, maxTier);
  if (clamped !== currentTier) {
    return {
      nextTier: clamped,
      counters: {
        congestedTicks: 0,
        healthyTicks: 0,
        lastAdaptAt: nowMs,
        startedAtMs: counters.startedAtMs,
      },
      changed: true,
    };
  }

  const nextCounters: AdaptationCounters = { ...counters };
  const idx = TIER_ORDER.indexOf(currentTier);
  const maxIdx = TIER_ORDER.indexOf(maxTier);
  const isScreen = options?.kind === 'screen';
  const warmupMs = options?.warmupMs ?? (isScreen ? SCREEN_SHARE_WARMUP_MS : 0);
  const inWarmup = warmupMs > 0 && counters.startedAtMs > 0 && nowMs - counters.startedAtMs < warmupMs;

  // Screen share: ignore low initial `availableOutgoingBitrate` estimates (GCC starts
  // around ~300 kbps and stops probing above throttled `maxBitrate`). Require genuine
  // encoder limitation, packet loss, or sustained verified high RTT.
  const isCongested = isScreen
    ? sample.bandwidthLimited ||
      sample.cpuLimited ||
      sample.fractionLost >= 0.05 ||
      (sample.rttMs !== null && sample.rttMs >= 280)
    : sample.bandwidthLimited ||
      sample.cpuLimited ||
      sample.fractionLost >= 0.05 ||
      (sample.rttMs !== null && sample.rttMs >= 240) ||
      (sample.availableOutgoingBitrate !== null &&
        sample.availableOutgoingBitrate < minOutgoingForTier(currentTier));

  // Screen share recovery does NOT gate on `availableOutgoingBitrate >= upgradeOutgoingThreshold`:
  // once throttled to low/ultraLow, WebRTC GCC will not probe above the active maxBitrate cap,
  // which previously trapped senders permanently in low/ultraLow even on gigabit links.
  const isHealthy = isScreen
    ? !sample.bandwidthLimited &&
      !sample.cpuLimited &&
      sample.fractionLost < 0.015 &&
      (sample.rttMs === null || sample.rttMs < 180)
    : !sample.bandwidthLimited &&
      !sample.cpuLimited &&
      (sample.hasNoneLimitation || sample.rttMs !== null || sample.availableOutgoingBitrate !== null) &&
      sample.fractionLost < 0.015 &&
      (sample.rttMs === null || sample.rttMs < 140) &&
      (sample.availableOutgoingBitrate === null ||
        sample.availableOutgoingBitrate >= upgradeOutgoingThreshold(currentTier));

  if (isCongested) {
    if (inWarmup) {
      nextCounters.congestedTicks = 0;
      nextCounters.healthyTicks = 0;
      return { nextTier: currentTier, counters: nextCounters, changed: false };
    }
    nextCounters.congestedTicks += 1;
    nextCounters.healthyTicks = 0;
    if (idx > 0 && nextCounters.congestedTicks >= 2 && nowMs - counters.lastAdaptAt >= 6_000) {
      nextCounters.congestedTicks = 0;
      nextCounters.lastAdaptAt = nowMs;
      return { nextTier: TIER_ORDER[idx - 1], counters: nextCounters, changed: true };
    }
    return { nextTier: currentTier, counters: nextCounters, changed: false };
  }

  if (isHealthy) {
    nextCounters.healthyTicks += 1;
    nextCounters.congestedTicks = 0;
    if (idx < maxIdx && nextCounters.healthyTicks >= 5 && nowMs - counters.lastAdaptAt >= 10_000) {
      nextCounters.healthyTicks = 0;
      nextCounters.lastAdaptAt = nowMs;
      return { nextTier: TIER_ORDER[idx + 1], counters: nextCounters, changed: true };
    }
    return { nextTier: currentTier, counters: nextCounters, changed: false };
  }

  nextCounters.congestedTicks = 0;
  nextCounters.healthyTicks = 0;
  return { nextTier: currentTier, counters: nextCounters, changed: false };
}

export function screenShareAudioBitrateForTier(tier: UplinkTier): number {
  switch (tier) {
    case 'high':
      return 160_000;
    case 'balanced':
      return 128_000;
    case 'low':
      return 96_000;
    case 'ultraLow':
      return 64_000;
  }
}

export function extractSenderStatsSample(
  senderStats: RTCStatsReport | null | undefined,
  roomRttMs: number | null,
  availableOutgoingBitrate: number | null,
): SenderStatsSample {
  let bandwidthLimited = false;
  let cpuLimited = false;
  let hasNoneLimitation = false;
  let fractionLost = 0;

  senderStats?.forEach((rawReport) => {
    const report = rawReport as unknown as Record<string, unknown>;
    if (report.type === 'outbound-rtp' && (report.kind === 'video' || report.mediaType === 'video')) {
      if (report.active === false) return;
      if (report.qualityLimitationReason === 'bandwidth') {
        bandwidthLimited = true;
      } else if (report.qualityLimitationReason === 'cpu') {
        cpuLimited = true;
      } else if (report.qualityLimitationReason === 'none') {
        hasNoneLimitation = true;
      }
    }
    if (
      report.type === 'remote-inbound-rtp' &&
      (report.kind === 'video' || report.mediaType === 'video') &&
      typeof report.fractionLost === 'number'
    ) {
      if (report.fractionLost > fractionLost) {
        fractionLost = report.fractionLost;
      }
    }
  });

  return {
    bandwidthLimited,
    cpuLimited,
    hasNoneLimitation,
    fractionLost,
    rttMs: roomRttMs,
    availableOutgoingBitrate,
  };
}

/**
 * Determine optimal subscribed video layer based on manual viewer override,
 * layout visibility, PiP state, connection health, and user Data Saver preference.
 */
export function resolveSubscriberVideoQuality(opts: {
  focused: boolean;
  compact: boolean;
  isPiP: boolean;
  viewerDataSaver: boolean;
  viewerQualityPref?: ViewerVideoQualityPref;
  connectionQuality: LiveConnectionQuality;
  isScreenShare: boolean;
}): VideoQuality {
  if (opts.viewerQualityPref === 'high') return LK_VIDEO_QUALITY.HIGH;
  if (opts.viewerQualityPref === 'medium') return LK_VIDEO_QUALITY.MEDIUM;
  if (opts.viewerQualityPref === 'low') return LK_VIDEO_QUALITY.LOW;

  if (opts.isPiP) {
    return LK_VIDEO_QUALITY.LOW;
  }
  if (opts.viewerDataSaver) {
    return opts.focused && opts.isScreenShare ? LK_VIDEO_QUALITY.MEDIUM : LK_VIDEO_QUALITY.LOW;
  }
  if (opts.connectionQuality === 'poor' || opts.connectionQuality === 'lost') {
    return opts.focused && opts.isScreenShare ? LK_VIDEO_QUALITY.MEDIUM : LK_VIDEO_QUALITY.LOW;
  }
  if (opts.focused) {
    return LK_VIDEO_QUALITY.HIGH;
  }
  if (opts.compact) {
    return LK_VIDEO_QUALITY.LOW;
  }
  // Visible non-compact screen shares on stage (equal grid / split DM view) always
  // request HIGH so text/gameplay never stays blurry on a 540p lower layer.
  if (opts.isScreenShare) {
    return LK_VIDEO_QUALITY.HIGH;
  }
  return LK_VIDEO_QUALITY.MEDIUM;
}
