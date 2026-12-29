import type {
  TrackPublishOptions,
  VideoCaptureOptions,
  VideoCodec,
  VideoPreset,
} from 'livekit-client';
import {
  computeCameraUploadPolicy,
  probeHardwareVideoCodecs,
  type VideoCodecId,
} from './bppEngine';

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

export type WebcamProfileId =
  | '360p15'
  | '480p30'
  | '720p30'
  | '720p60'
  | '1080p30'
  | '1080p60';

export interface WebcamProfileSpec {
  id: WebcamProfileId;
  label: string;
  desc: string;
  width: number;
  height: number;
  fps: number;
  maxBitrate: number;
  simulcast: boolean;
  contentHint: 'motion' | 'detail';
  degradationPreference: RTCDegradationPreference;
}

export const DEFAULT_WEBCAM_PROFILE: WebcamProfileId = '1080p60';

export const WEBCAM_PROFILE_ORDER: readonly WebcamProfileId[] = [
  '360p15',
  '480p30',
  '720p30',
  '720p60',
  '1080p30',
  '1080p60',
] as const;

export const WEBCAM_PROFILES: Record<WebcamProfileId, WebcamProfileSpec> = {
  '360p15': {
    id: '360p15',
    label: 'Tasarruf · 360p 15 FPS (400 kbps)',
    desc: 'Zayıf internet ve düşük CPU için 640×360 @ 15 FPS tek akış.',
    width: 640,
    height: 360,
    fps: 15,
    maxBitrate: 400_000,
    simulcast: false,
    contentHint: 'detail',
    degradationPreference: 'balanced',
  },
  '480p30': {
    id: '480p30',
    label: 'Dengeli · 480p 30 FPS (1.0 Mbps)',
    desc: 'Orta bağlantılar için akıcı 854×480 @ 30 FPS tek akış.',
    width: 854,
    height: 480,
    fps: 30,
    maxBitrate: 1_000_000,
    simulcast: false,
    contentHint: 'detail',
    degradationPreference: 'balanced',
  },
  '720p30': {
    id: '720p30',
    label: 'HD · 720p 30 FPS (2.2 Mbps)',
    desc: 'Çok katmanlı simulcast (480p/720p) ile her izleyiciye uyumlu HD.',
    width: 1280,
    height: 720,
    fps: 30,
    maxBitrate: 2_200_000,
    simulcast: true,
    contentHint: 'detail',
    degradationPreference: 'balanced',
  },
  '720p60': {
    id: '720p60',
    label: 'HD Akıcı · 720p 60 FPS (3.2 Mbps)',
    desc: 'Yüksek akıcılık için 1280×720 @ 60 FPS çok katmanlı yayın.',
    width: 1280,
    height: 720,
    fps: 60,
    maxBitrate: 3_200_000,
    simulcast: true,
    contentHint: 'motion',
    degradationPreference: 'balanced',
  },
  '1080p30': {
    id: '1080p30',
    label: 'Full HD · 1080p 30 FPS (4.0 Mbps)',
    desc: 'Yüksek netlikte 1920×1080 @ 30 FPS; 720p/480p sık katmanlı.',
    width: 1920,
    height: 1080,
    fps: 30,
    maxBitrate: 4_000_000,
    simulcast: true,
    contentHint: 'detail',
    degradationPreference: 'balanced',
  },
  '1080p60': {
    id: '1080p60',
    label: 'Full HD Pro · 1080p 60 FPS (5.8 Mbps — Otomatik)',
    desc: 'Sensörün desteklediği en yüksek 16:9 modu; donanım SVC / sık 720p+480p simulcast.',
    width: 1920,
    height: 1080,
    fps: 60,
    maxBitrate: 5_800_000,
    simulcast: true,
    contentHint: 'motion',
    degradationPreference: 'balanced',
  },
};

export const WEBCAM_PROFILE_OPTIONS: WebcamProfileSpec[] = WEBCAM_PROFILE_ORDER.map(
  (id) => WEBCAM_PROFILES[id],
);

const STORAGE_KEY = 'velavox_webcam_profile';
const LEGACY_CAMERA_QUALITY_KEY = 'ldchat_camera_quality';

/**
 * Normalize modern webcam profile IDs and transparently migrate legacy
 * `auto` / `low` / `balanced` / `high` values.
 */
export function normalizeWebcamProfile(raw: unknown): WebcamProfileId {
  if (typeof raw === 'string' && raw in WEBCAM_PROFILES) {
    return raw as WebcamProfileId;
  }
  if (raw === 'low') return '360p15';
  if (raw === 'balanced' || raw === 'high' || raw === 'auto') return DEFAULT_WEBCAM_PROFILE;
  return DEFAULT_WEBCAM_PROFILE;
}

export function getWebcamProfile(id: unknown): WebcamProfileSpec {
  return WEBCAM_PROFILES[normalizeWebcamProfile(id)];
}

export function loadWebcamProfile(): WebcamProfileId {
  if (typeof localStorage === 'undefined') return DEFAULT_WEBCAM_PROFILE;
  try {
    const saved = localStorage.getItem(STORAGE_KEY);
    if (saved) return normalizeWebcamProfile(saved);
    const legacy = localStorage.getItem(LEGACY_CAMERA_QUALITY_KEY);
    if (legacy) return normalizeWebcamProfile(legacy);
  } catch { /* ignore storage restrictions */ }
  return DEFAULT_WEBCAM_PROFILE;
}

export function saveWebcamProfile(profile: WebcamProfileId): void {
  if (typeof localStorage === 'undefined') return;
  try {
    const normalized = normalizeWebcamProfile(profile);
    localStorage.setItem(STORAGE_KEY, normalized);
  } catch { /* ignore */ }
}

/** Return the next lower profile when a webcam driver rejects a higher resolution/FPS. */
export function fallbackWebcamProfile(id: WebcamProfileId): WebcamProfileId | null {
  const idx = WEBCAM_PROFILE_ORDER.indexOf(id);
  if (idx <= 0) return null;
  return WEBCAM_PROFILE_ORDER[idx - 1];
}

/**
 * Build safe `getUserMedia` constraints using `ideal` resolution, frameRate,
 * and 16:9 aspectRatio so webcams without 1080p or 60 FPS gracefully pick the
 * closest supported hardware mode instead of throwing OverconstrainedError.
 */
function normalizeCameraDeviceId(deviceId?: string | null): string | null {
  const trimmed = typeof deviceId === 'string' ? deviceId.trim() : '';
  return trimmed && trimmed !== 'default' ? trimmed : null;
}

export function buildWebcamMediaTrackConstraints(
  profileId: WebcamProfileId,
  deviceId?: string | null,
): MediaTrackConstraints {
  const spec = WEBCAM_PROFILES[normalizeWebcamProfile(profileId)];
  const normalizedId = normalizeCameraDeviceId(deviceId);
  return {
    width: { ideal: spec.width },
    height: { ideal: spec.height },
    frameRate: { ideal: spec.fps },
    aspectRatio: { ideal: 16 / 9 },
    ...(normalizedId ? { deviceId: { exact: normalizedId } } : {}),
  };
}

/** Build LiveKit `VideoCaptureOptions` for the selected webcam profile. */
export function buildWebcamCaptureOptions(
  profileId: WebcamProfileId,
  deviceId: string | null,
): VideoCaptureOptions {
  const spec = WEBCAM_PROFILES[normalizeWebcamProfile(profileId)];
  const normalizedId = normalizeCameraDeviceId(deviceId);
  return {
    resolution: {
      width: spec.width,
      height: spec.height,
      frameRate: spec.fps,
      aspectRatio: 16 / 9,
    },
    ...(normalizedId ? { deviceId: { exact: normalizedId } } : {}),
  };
}

export interface HardwareWebcamCodecResult {
  codec: VideoCodecId;
  mode: 'svc' | 'simulcast' | 'single';
  scalabilityMode?: 'L3T3_KEY' | 'L1T3';
  powerEfficient: boolean;
}

/**
 * Probe WebRTC sender capabilities + MediaCapabilities (`powerEfficient: true`)
 * to pick a GPU hardware-accelerated codec in strict priority order:
 * - Non-E2EE: AV1 -> VP9 -> H.264 -> VP8
 * - E2EE:     VP9 -> H.264 -> VP8 (AV1 is explicitly unsupported by livekit-client JS FrameCryptor)
 *
 * CRITICAL: AV1 is NEVER selected without `powerEfficient: true` verification
 * so older GPUs never fall back to CPU software AV1 encoding, and NEVER selected
 * when `e2eeActive` is true.
 */
export async function detectHardwareWebcamCodec(opts?: {
  lowBandwidth?: boolean;
  e2eeActive?: boolean;
  hardwareAcceleration?: boolean;
}): Promise<HardwareWebcamCodecResult> {
  const hw = await probeHardwareVideoCodecs();
  const lowBw = Boolean(opts?.lowBandwidth);
  const e2eeActive = Boolean(opts?.e2eeActive);
  const hwAccelEnabled = opts?.hardwareAcceleration !== false;

  if (!hwAccelEnabled) {
    if (hw.senderHas.h264) {
      return {
        codec: 'h264',
        mode: lowBw ? 'single' : 'simulcast',
        powerEfficient: false,
      };
    }
    return {
      codec: 'vp8',
      mode: lowBw ? 'single' : 'simulcast',
      powerEfficient: false,
    };
  }

  if (!e2eeActive && hw.senderHas.av1 && hw.av1PowerEfficient) {
    return {
      codec: 'av1',
      mode: 'svc',
      scalabilityMode: lowBw ? 'L1T3' : 'L3T3_KEY',
      powerEfficient: true,
    };
  }

  if (hw.senderHas.vp9 && hw.vp9PowerEfficient) {
    return {
      codec: 'vp9',
      mode: 'svc',
      scalabilityMode: lowBw ? 'L1T3' : 'L3T3_KEY',
      powerEfficient: true,
    };
  }

  if (hw.senderHas.h264) {
    return {
      codec: 'h264',
      mode: lowBw ? 'single' : 'simulcast',
      powerEfficient: hw.h264PowerEfficient,
    };
  }

  return {
    codec: 'vp8',
    mode: lowBw ? 'single' : 'simulcast',
    powerEfficient: false,
  };
}

/**
 * Build LiveKit `TrackPublishOptions` for a webcam profile.
 * - Low bandwidth (< 2.5 Mbps): single stream (or lightweight `L1T3` temporal SVC
 *   on HW AV1/VP9), `simulcast: false`, `backupCodec: false`, face kept crisp at
 *   480p @ 24 FPS (`<= 1.1 Mbps`).
 * - Healthy SVC (HW AV1 / VP9): `scalabilityMode: 'L3T3_KEY'` (3x3 = 9 tiers)
 *   plus H.264 `backupCodec` so receivers without AV1/VP9 decode cleanly.
 * - Healthy simulcast (H.264 / VP8): dense high-clarity layers (`1080p` top +
 *   `720p @ 2.2 Mbps` + `480p @ 900 kbps`).
 */
export function buildWebcamPublishOptions(
  profileId: WebcamProfileId,
  codec: VideoCodec = 'h264',
  opts?: {
    useSvc?: boolean;
    scalabilityMode?: 'L3T3_KEY' | 'L1T3';
    backupCodec?: boolean;
    lowBandwidth?: boolean;
  },
): TrackPublishOptions {
  const spec = WEBCAM_PROFILES[normalizeWebcamProfile(profileId)];
  const lowBw = Boolean(opts?.lowBandwidth);
  const canSvc = Boolean(opts?.useSvc && (codec === 'vp9' || codec === 'av1'));
  const policy = computeCameraUploadPolicy({
    lowBandwidth: lowBw,
    tier: lowBw ? 'low' : 'high',
    targetHeight: spec.height,
    targetFps: spec.fps,
    targetMaxBitrate: spec.maxBitrate,
    supportsHwSvc: canSvc,
  });

  if (canSvc) {
    return {
      simulcast: false,
      videoCodec: codec,
      scalabilityMode: opts?.scalabilityMode ?? policy.scalabilityMode ?? 'L3T3_KEY',
      backupCodec:
        lowBw || opts?.backupCodec === false
          ? false
          : policy.backupCodec
            ? { codec: 'h264' }
            : false,
      videoEncoding: {
        maxBitrate: Math.min(spec.maxBitrate, policy.maxBitrate),
        maxFramerate: Math.min(spec.fps, policy.maxFramerate),
      },
      degradationPreference: 'balanced',
    };
  }

  if (lowBw || !spec.simulcast) {
    return {
      simulcast: false,
      backupCodec: false,
      videoCodec: codec,
      videoEncoding: {
        maxBitrate: lowBw ? Math.min(spec.maxBitrate, policy.maxBitrate) : spec.maxBitrate,
        maxFramerate: lowBw ? Math.min(spec.fps, policy.maxFramerate) : spec.fps,
      },
      degradationPreference: 'balanced',
    };
  }

  const simulcastLayers =
    spec.height >= 1080
      ? [
          makeVideoPreset(854, 480, 900_000, 30),
          makeVideoPreset(1280, 720, 2_200_000, 30),
        ]
      : [makeVideoPreset(854, 480, 900_000, 30)];

  return {
    simulcast: true,
    backupCodec: false,
    videoCodec: codec,
    videoEncoding: {
      maxBitrate: spec.maxBitrate,
      maxFramerate: spec.fps,
    },
    videoSimulcastLayers: simulcastLayers,
    degradationPreference: 'balanced',
  };
}

export type CameraStallDecision =
  | 'healthy'
  | 'ok_alone_dynacast'
  | 'stalled_local'
  | 'stalled_encoder';

/**
 * Pure post-publish camera stall classifier (K5 — dynacast-safe):
 * - If the local capture track stopped or reports 0x0 capture dimensions, intervene
 *   even when alone in the room.
 * - If there are NO real remote viewers (0 non-companion participants), LiveKit
 *   `dynacast` legitimately pauses outbound encoding, so `framesEncoded === 0`
 *   must NEVER trigger a codec fallback or camera shutdown.
 * - When >= 1 real remote viewer is present and the outbound video report still
 *   shows `framesEncoded === 0 && bytesSent === 0`, flag an encoder stall.
 */
export function evaluateCameraStallDecision(input: {
  localTrackLive: boolean;
  localCaptureDimsZero: boolean;
  remoteViewerCount: number;
  hasOutboundVideoReport: boolean;
  framesEncoded: number;
  bytesSent: number;
}): CameraStallDecision {
  if (!input.localTrackLive || input.localCaptureDimsZero) {
    return 'stalled_local';
  }
  if (input.remoteViewerCount <= 0) {
    return 'ok_alone_dynacast';
  }
  if (
    input.hasOutboundVideoReport &&
    input.framesEncoded <= 0 &&
    input.bytesSent <= 0
  ) {
    return 'stalled_encoder';
  }
  return 'healthy';
}
