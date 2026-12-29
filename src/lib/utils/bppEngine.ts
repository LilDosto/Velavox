/**
 * Smart AV1 + BPP (Bits-Per-Pixel) Screen Share & Camera Quality Engine.
 *
 * Pure, unit-testable module governing:
 * 1. Hardware codec probing (`powerEfficient: true` via MediaCapabilities —
 *    NEVER selects software CPU AV1 on older GPUs).
 * 2. Content-aware BPP scaling (`detail` keeps 1080p sharp text at 12-15 FPS;
 *    `motion` steps 1080p60 -> 720p30 -> 540p24 instead of muddy macroblocks).
 * 3. Weak-uplink protector (< 2.5 Mbps disables simulcast & backupCodec and
 *    keeps camera faces sharp at 480p @ 20-24 FPS with voice headroom).
 * 4. Dynamic `x-google-start-bitrate` SDP injection (3500-5000 kbps on fiber;
 *    800-1200 kbps on weak links to avoid bufferbloat).
 */

import type { LiveConnectionQuality, UplinkTier } from './mediaAdaptation';

export type VideoCodecId = 'av1' | 'vp9' | 'h264' | 'vp8';

export const LOW_BANDWIDTH_THRESHOLD_BPS = 2_500_000;
export const HIGH_BANDWIDTH_THRESHOLD_BPS = 4_500_000;

/** Relative bitrate efficiency factor (lower = sharper per bit). */
export const CODEC_BPP_FACTOR: Record<VideoCodecId, number> = {
  av1: 0.65,
  vp9: 0.78,
  h264: 1.0,
  vp8: 1.15,
};

export interface HardwareVideoCodecCaps {
  av1PowerEfficient: boolean;
  vp9PowerEfficient: boolean;
  h264PowerEfficient: boolean;
  senderHas: Record<VideoCodecId, boolean>;
}

let cachedHwCaps: HardwareVideoCodecCaps | null = null;
let cachedHwCapsPromise: Promise<HardwareVideoCodecCaps> | null = null;

export function resetHardwareCodecProbeCache(): void {
  cachedHwCaps = null;
  cachedHwCapsPromise = null;
}

/**
 * Probe WebRTC sender codec support + `navigator.mediaCapabilities.encodingInfo`
 * for `powerEfficient: true` hardware acceleration.
 *
 * CRITICAL: `av1PowerEfficient` is `true` ONLY when `supported && powerEfficient`.
 * If `mediaCapabilities.encodingInfo` is absent or throws, returns `false`.
 */
export async function probeHardwareVideoCodecs(): Promise<HardwareVideoCodecCaps> {
  if (cachedHwCaps) return cachedHwCaps;
  if (cachedHwCapsPromise) return cachedHwCapsPromise;

  cachedHwCapsPromise = (async () => {
    const senderCaps =
      typeof RTCRtpSender !== 'undefined' && typeof RTCRtpSender.getCapabilities === 'function'
        ? RTCRtpSender.getCapabilities('video')?.codecs ?? []
        : [];
    const supportedMimes = new Set(senderCaps.map((c) => c.mimeType.toLowerCase()));
    const hasSender = (mime: string) =>
      supportedMimes.size === 0 || supportedMimes.has(mime.toLowerCase());

    const senderHas: Record<VideoCodecId, boolean> = {
      av1: hasSender('video/av1'),
      vp9: hasSender('video/vp9'),
      h264: hasSender('video/h264'),
      vp8: hasSender('video/vp8'),
    };

    const probeHw = async (contentType: string): Promise<boolean> => {
      try {
        const mc = typeof navigator !== 'undefined' ? navigator.mediaCapabilities : undefined;
        if (!mc || typeof mc.encodingInfo !== 'function') return false;
        const res = await mc.encodingInfo({
          type: 'webrtc',
          video: {
            contentType,
            width: 1920,
            height: 1080,
            bitrate: 4_000_000,
            framerate: 30,
          },
        });
        return Boolean(res?.supported && res?.powerEfficient);
      } catch {
        return false;
      }
    };

    const [av1PowerEfficient, vp9PowerEfficient, h264PowerEfficient] = await Promise.all([
      senderHas.av1 ? probeHw('video/AV1') : Promise.resolve(false),
      senderHas.vp9 ? probeHw('video/VP9') : Promise.resolve(false),
      senderHas.h264 ? probeHw('video/H264') : Promise.resolve(false),
    ]);

    const result: HardwareVideoCodecCaps = {
      av1PowerEfficient,
      vp9PowerEfficient,
      h264PowerEfficient,
      senderHas,
    };
    cachedHwCaps = result;
    return result;
  })();

  return cachedHwCapsPromise;
}

export function isLowBandwidthUplink(input: {
  availableOutgoingBitrate?: number | null;
  connectionQuality?: LiveConnectionQuality;
  saveData?: boolean;
  downlinkMbps?: number | null;
}): boolean {
  if (input.saveData === true) return true;
  if (input.connectionQuality === 'poor' || input.connectionQuality === 'lost') return true;
  if (
    typeof input.availableOutgoingBitrate === 'number' &&
    Number.isFinite(input.availableOutgoingBitrate) &&
    input.availableOutgoingBitrate > 0 &&
    input.availableOutgoingBitrate < LOW_BANDWIDTH_THRESHOLD_BPS
  ) {
    return true;
  }
  if (
    typeof input.downlinkMbps === 'number' &&
    Number.isFinite(input.downlinkMbps) &&
    input.downlinkMbps > 0 &&
    input.downlinkMbps < 2.5
  ) {
    return true;
  }
  return false;
}

export interface BppScreenTargetInput {
  availableBps: number | null;
  maxBudgetBps: number;
  sourceWidth: number;
  sourceHeight: number;
  targetFps: 15 | 30 | 60;
  contentHint: 'motion' | 'detail';
  codec: VideoCodecId;
  tier: UplinkTier;
}

export interface BppScreenTargetResult {
  maxBitrate: number;
  maxFramerate: number;
  scaleResolutionDownBy: number;
  degradationPreference: RTCDegradationPreference;
  usableBps: number;
  effectiveBps: number;
}

/**
 * Compute BPP-optimal screen share encoding parameters.
 * - Reserves ~28% + 128 kbps headroom when upload is constrained (< 2.5 Mbps)
 *   so voice chat and ping never degrade.
 * - `detail` preserves 1080p (`scaleResolutionDownBy = 1`) down to 600 kbps
 *   by throttling FPS into 12-15 so text stays razor sharp.
 * - `motion` trades resolution (1080p60 -> 720p30 -> 540p24 -> 480p20) to
 *   prevent muddy motion blocks on weak links.
 */
export function computeBppScreenTarget(input: BppScreenTargetInput): BppScreenTargetResult {
  const srcH = Math.max(240, Math.round(input.sourceHeight || 1080));
  const rawMax = Math.max(350_000, Math.round(input.maxBudgetBps));
  const hasConstrainedUpload =
    typeof input.availableBps === 'number' &&
    Number.isFinite(input.availableBps) &&
    input.availableBps > 0 &&
    input.availableBps < LOW_BANDWIDTH_THRESHOLD_BPS;

  const usableBps = hasConstrainedUpload
    ? Math.max(350_000, Math.min(rawMax, Math.round(input.availableBps! * 0.72 - 128_000)))
    : rawMax;

  const factor = CODEC_BPP_FACTOR[input.codec] ?? 1.0;

  if (input.contentHint === 'detail') {
    const tierCappedBps =
      input.tier === 'high'
        ? usableBps
        : input.tier === 'balanced'
          ? Math.min(usableBps, Math.max(1_200_000, Math.round(rawMax * 0.78)))
          : input.tier === 'low'
            ? Math.min(usableBps, Math.max(850_000, Math.round(rawMax * 0.52)))
            : Math.min(usableBps, Math.max(550_000, Math.round(rawMax * 0.34)));

    const effectiveBps = Math.round(tierCappedBps / factor);

    let scaleResolutionDownBy = 1.0;
    let maxFramerate = Math.min(input.targetFps, 30);

    if (effectiveBps >= 2_500_000 && input.tier === 'high') {
      scaleResolutionDownBy = 1.0;
      maxFramerate = Math.min(input.targetFps, 30);
    } else if (effectiveBps >= 1_200_000) {
      // Preserve crisp 1080p text at 15 FPS.
      scaleResolutionDownBy = 1.0;
      maxFramerate = Math.min(input.targetFps, 15);
    } else if (effectiveBps >= 600_000) {
      // Still keep 1080p text readable by dropping FPS to 12.
      scaleResolutionDownBy = 1.0;
      maxFramerate = Math.min(input.targetFps, 12);
    } else {
      scaleResolutionDownBy = 1.5;
      maxFramerate = Math.min(input.targetFps, 10);
    }

    return {
      maxBitrate: tierCappedBps,
      maxFramerate,
      scaleResolutionDownBy,
      degradationPreference: 'maintain-resolution',
      usableBps: tierCappedBps,
      effectiveBps,
    };
  }

  // `motion` mode: protect fluid motion and avoid blocky 1080p60 mud.
  const tierCappedBps =
    input.tier === 'high'
      ? usableBps
      : input.tier === 'balanced'
        ? Math.min(usableBps, Math.max(1_600_000, Math.round(rawMax * 0.72)))
        : input.tier === 'low'
          ? Math.min(usableBps, Math.max(950_000, Math.round(rawMax * 0.45)))
          : Math.min(usableBps, Math.max(600_000, Math.round(rawMax * 0.28)));

  const effectiveBps = Math.round(tierCappedBps / factor);

  let scaleResolutionDownBy = 1.0;
  let maxFramerate: number = input.targetFps;

  if (input.tier === 'high' && effectiveBps >= HIGH_BANDWIDTH_THRESHOLD_BPS) {
    scaleResolutionDownBy = 1.0;
    maxFramerate = input.targetFps;
  } else if (input.tier === 'balanced' || effectiveBps >= LOW_BANDWIDTH_THRESHOLD_BPS) {
    if (input.targetFps >= 60 && srcH >= 1080) {
      // Step 1080p60 cleanly to 720p60 rather than starving pixels.
      scaleResolutionDownBy = Math.round((srcH / 720) * 100) / 100;
      maxFramerate = 60;
    } else {
      scaleResolutionDownBy = 1.0;
      maxFramerate = Math.min(input.targetFps, 30);
    }
  } else if (effectiveBps >= 1_200_000 || input.tier === 'low') {
    scaleResolutionDownBy = Math.max(1.0, Math.round((srcH / 720) * 100) / 100);
    maxFramerate = Math.min(input.targetFps, 30);
  } else if (effectiveBps >= 600_000) {
    scaleResolutionDownBy = Math.max(1.0, Math.round((srcH / 540) * 100) / 100);
    maxFramerate = Math.min(input.targetFps, 24);
  } else {
    scaleResolutionDownBy = Math.max(1.0, Math.round((srcH / 480) * 100) / 100);
    maxFramerate = Math.min(input.targetFps, 20);
  }

  return {
    maxBitrate: tierCappedBps,
    maxFramerate,
    scaleResolutionDownBy,
    degradationPreference: input.targetFps >= 60 ? 'maintain-framerate' : 'balanced',
    usableBps: tierCappedBps,
    effectiveBps,
  };
}

export interface CameraUploadPolicy {
  simulcast: boolean;
  backupCodec: boolean;
  targetHeight: number;
  maxFramerate: number;
  maxBitrate: number;
  scalabilityMode?: 'L1T3' | 'L3T3_KEY';
}

/**
 * Bad-internet camera protection:
 * - On weak uplinks (< 2.5 Mbps or `low`/`ultraLow` tiers): disable simulcast
 *   and `backupCodec`, keep faces crisp at 480p @ 20-24 FPS (single stream or
 *   lightweight L1T3 temporal SVC on HW AV1/VP9).
 * - On healthy uplinks: automatically target 720p/1080p @ 30-60 FPS.
 */
export function computeCameraUploadPolicy(input: {
  lowBandwidth: boolean;
  tier: UplinkTier;
  targetHeight: number;
  targetFps: number;
  targetMaxBitrate: number;
  supportsHwSvc: boolean;
}): CameraUploadPolicy {
  if (input.lowBandwidth || input.tier === 'low' || input.tier === 'ultraLow') {
    const isUltraLow = input.tier === 'ultraLow';
    return {
      simulcast: false,
      backupCodec: false,
      targetHeight: 480,
      maxFramerate: isUltraLow ? 20 : 24,
      maxBitrate: isUltraLow ? 750_000 : 1_100_000,
      ...(input.supportsHwSvc ? { scalabilityMode: 'L1T3' as const } : {}),
    };
  }

  if (input.supportsHwSvc) {
    return {
      simulcast: false,
      backupCodec: true,
      targetHeight: input.targetHeight,
      maxFramerate: input.targetFps,
      maxBitrate: input.targetMaxBitrate,
      scalabilityMode: 'L3T3_KEY',
    };
  }

  return {
    simulcast: input.targetHeight >= 720,
    backupCodec: false,
    targetHeight: input.targetHeight,
    maxFramerate: input.targetFps,
    maxBitrate: input.targetMaxBitrate,
  };
}

/**
 * Dynamic start bitrate (kbps) for `x-google-start-bitrate`:
 * - Weak link (< 2.5 Mbps / poor / lost / saveData): 800-1200 kbps (no bufferbloat!)
 * - Medium link (2.5-4.5 Mbps): 1800-2500 kbps
 * - High / fiber link (>= 4.5 Mbps or healthy unknown): 3500-5000 kbps
 */
export function computeStartBitrateKbps(input: {
  estimatedUplinkBps?: number | null;
  connectionQuality?: LiveConnectionQuality;
  saveData?: boolean;
  targetMaxBitrateBps?: number;
}): number {
  const est = input.estimatedUplinkBps;
  const hasEst = typeof est === 'number' && Number.isFinite(est) && est > 0;
  const targetKbps =
    typeof input.targetMaxBitrateBps === 'number' && input.targetMaxBitrateBps > 0
      ? Math.round(input.targetMaxBitrateBps / 1000)
      : 5000;

  if (
    input.saveData === true ||
    input.connectionQuality === 'poor' ||
    input.connectionQuality === 'lost' ||
    (hasEst && est! < LOW_BANDWIDTH_THRESHOLD_BPS)
  ) {
    const raw = hasEst ? Math.round((est! * 0.55) / 1000) : 1000;
    return Math.max(800, Math.min(1200, raw));
  }

  if (hasEst && est! < HIGH_BANDWIDTH_THRESHOLD_BPS) {
    const raw = Math.round((est! * 0.6) / 1000);
    return Math.max(1800, Math.min(2500, raw));
  }

  // Fiber / high bandwidth (or healthy unknown link).
  return Math.max(3500, Math.min(5000, targetKbps >= 3500 ? targetKbps : 4000));
}

const NON_MEDIA_VIDEO_CODECS = new Set(['rtx', 'red', 'ulpfec', 'flexfec-03', 'cn', 'telephone-event']);

/**
 * Inject or update `x-google-start-bitrate=<kbps>` on every real video codec
 * inside `m=video` sections of an SDP offer. Audio, RTX/FEC, and ICE/DTLS lines
 * remain completely untouched.
 */
export function injectStartBitrateSdp(sdp: string, startBitrateKbps: number): string {
  const kbps = Math.max(300, Math.min(12_000, Math.round(startBitrateKbps)));
  if (!sdp || !sdp.includes('m=video')) return sdp;

  const newline = sdp.includes('\r\n') ? '\r\n' : '\n';
  const lines = sdp.split(/\r?\n/);

  // Pass 1: discover real video payload types inside each `m=video` section.
  let inVideo = false;
  const videoPts = new Set<string>();
  const rtpmapLineIndex = new Map<string, number>();

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (line.startsWith('m=')) {
      inVideo = line.startsWith('m=video ');
      continue;
    }
    if (!inVideo) continue;
    const match = line.match(/^a=rtpmap:(\d+)\s+([^/\s]+)/i);
    if (match) {
      const pt = match[1];
      const codec = match[2].toLowerCase();
      if (!NON_MEDIA_VIDEO_CODECS.has(codec)) {
        videoPts.add(pt);
        rtpmapLineIndex.set(pt, i);
      }
    }
  }

  if (videoPts.size === 0) return sdp;

  // Pass 2: update existing `a=fmtp:<pt>` lines for video payloads.
  const handledPts = new Set<string>();
  for (let i = 0; i < lines.length; i++) {
    const match = lines[i].match(/^a=fmtp:(\d+)\s+(.*)$/i);
    if (!match || !videoPts.has(match[1])) continue;
    const pt = match[1];
    const params = match[2].trim();
    handledPts.add(pt);
    if (/x-google-start-bitrate=\d+/i.test(params)) {
      lines[i] = `a=fmtp:${pt} ${params.replace(/x-google-start-bitrate=\d+/i, `x-google-start-bitrate=${kbps}`)}`;
    } else {
      lines[i] = `a=fmtp:${pt} ${params};x-google-start-bitrate=${kbps}`;
    }
  }

  // Pass 3: add `a=fmtp:<pt>` right after `a=rtpmap:<pt>` for video payloads lacking one.
  const missing = Array.from(videoPts)
    .filter((pt) => !handledPts.has(pt))
    .map((pt) => ({ pt, idx: rtpmapLineIndex.get(pt) ?? -1 }))
    .filter((entry) => entry.idx >= 0)
    .sort((a, b) => b.idx - a.idx);

  for (const entry of missing) {
    lines.splice(entry.idx + 1, 0, `a=fmtp:${entry.pt} x-google-start-bitrate=${kbps}`);
  }

  return lines.join(newline);
}
