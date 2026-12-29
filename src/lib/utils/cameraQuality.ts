import type {
  TrackPublishOptions,
  VideoCaptureOptions,
  VideoCodec,
  VideoPreset,
} from 'livekit-client';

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
export function buildWebcamMediaTrackConstraints(
  profileId: WebcamProfileId,
  deviceId?: string | null,
): MediaTrackConstraints {
  const spec = WEBCAM_PROFILES[normalizeWebcamProfile(profileId)];
  return {
    width: { ideal: spec.width },
    height: { ideal: spec.height },
    frameRate: { ideal: spec.fps },
    aspectRatio: { ideal: 16 / 9 },
    ...(deviceId ? { deviceId: { exact: deviceId } } : {}),
  };
}

/** Build LiveKit `VideoCaptureOptions` for the selected webcam profile. */
export function buildWebcamCaptureOptions(
  profileId: WebcamProfileId,
  deviceId: string | null,
): VideoCaptureOptions {
  const spec = WEBCAM_PROFILES[normalizeWebcamProfile(profileId)];
  return {
    resolution: {
      width: spec.width,
      height: spec.height,
      frameRate: spec.fps,
      aspectRatio: 16 / 9,
    },
    deviceId: deviceId ? { exact: deviceId } : { ideal: 'default' },
  };
}

export interface HardwareWebcamCodecResult {
  codec: 'av1' | 'vp9' | 'h264' | 'vp8';
  mode: 'svc' | 'simulcast';
  scalabilityMode?: 'L3T3_KEY';
  powerEfficient: boolean;
}

/**
 * Probe WebRTC sender capabilities + MediaCapabilities (`powerEfficient: true`)
 * to pick a GPU hardware-accelerated codec:
 * - Priority 1: Hardware-accelerated VP9 or AV1 with 9-layer SVC (`L3T3_KEY`).
 * - Priority 2: Hardware-accelerated H.264 (or VP8 fallback) with dense simulcast.
 */
export async function detectHardwareWebcamCodec(): Promise<HardwareWebcamCodecResult> {
  const senderCaps =
    typeof RTCRtpSender !== 'undefined' && typeof RTCRtpSender.getCapabilities === 'function'
      ? RTCRtpSender.getCapabilities('video')?.codecs ?? []
      : [];
  const supportedMimes = new Set(senderCaps.map((c) => c.mimeType.toLowerCase()));
  const hasSenderCodec = (mime: string) =>
    supportedMimes.size === 0 || supportedMimes.has(mime.toLowerCase());

  const probeHwEncode = async (contentType: string): Promise<boolean> => {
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
      return Boolean(res.supported && res.powerEfficient);
    } catch {
      return false;
    }
  };

  // Priority 1: Hardware-accelerated VP9 or AV1 SVC (L3T3_KEY: 3 res x 3 FPS = 9 smooth tiers)
  if (hasSenderCodec('video/vp9') && (await probeHwEncode('video/VP9'))) {
    return { codec: 'vp9', mode: 'svc', scalabilityMode: 'L3T3_KEY', powerEfficient: true };
  }
  if (hasSenderCodec('video/av1') && (await probeHwEncode('video/AV1'))) {
    return { codec: 'av1', mode: 'svc', scalabilityMode: 'L3T3_KEY', powerEfficient: true };
  }

  // Priority 2: Hardware-accelerated H.264 simulcast (universal GPU decode + dense layers)
  if (hasSenderCodec('video/h264')) {
    const hwH264 = await probeHwEncode('video/H264');
    return { codec: 'h264', mode: 'simulcast', powerEfficient: hwH264 };
  }

  return { codec: 'vp8', mode: 'simulcast', powerEfficient: false };
}

/**
 * Build LiveKit `TrackPublishOptions` for a webcam profile.
 * - SVC mode (hardware VP9 / AV1): `scalabilityMode: 'L3T3_KEY'` (3x3 = 9 tiers)
 *   plus H.264 `backupCodec` so receivers without VP9/AV1 hardware decode seamlessly.
 * - Simulcast mode (H.264 / VP8): dense high-clarity layers (`1080p` top +
 *   `720p @ 2.2 Mbps` + `480p @ 900 kbps`; never drops to blurry 360p mud).
 */
export function buildWebcamPublishOptions(
  profileId: WebcamProfileId,
  codec: VideoCodec = 'h264',
  opts?: { useSvc?: boolean; backupCodec?: boolean },
): TrackPublishOptions {
  const spec = WEBCAM_PROFILES[normalizeWebcamProfile(profileId)];
  const useSvc = Boolean(opts?.useSvc && (codec === 'vp9' || codec === 'av1'));

  if (useSvc) {
    return {
      simulcast: false,
      videoCodec: codec,
      scalabilityMode: 'L3T3_KEY',
      backupCodec: opts?.backupCodec === false ? false : { codec: 'h264' },
      videoEncoding: {
        maxBitrate: spec.maxBitrate,
        maxFramerate: spec.fps,
      },
      degradationPreference: 'balanced',
    };
  }

  if (!spec.simulcast) {
    return {
      simulcast: false,
      backupCodec: false,
      videoCodec: codec,
      videoEncoding: {
        maxBitrate: spec.maxBitrate,
        maxFramerate: spec.fps,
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
