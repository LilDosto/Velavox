export type ScreenShareResolution = '480p' | '720p' | '1080p' | 'source';
export type ScreenShareFps = 15 | 30 | 60;
export type ScreenShareContentHint = 'motion' | 'detail';
export type ScreenShareCodecPref = 'auto' | 'h264' | 'vp8' | 'vp9';

export interface ScreenShareQuality {
  resolution: ScreenShareResolution;
  fps: ScreenShareFps;
  contentHint: ScreenShareContentHint;
  audio: boolean;
  adaptive: boolean;
  codec?: ScreenShareCodecPref;
  /** Optional dual-layer simulcast (adds a 720p30 lower layer for weak viewers on 1080p/source). */
  simulcast?: boolean;
}

const STORAGE_KEY = 'ldchat_screen_quality';
const HIDE_LOCAL_PREVIEW_KEY = 'velavox_hide_local_screen_preview';

/**
 * Use `motion` for live screen sharing so Chromium's hardware H.264/WebRTC
 * encoder does not collapse game motion into low-FPS / blocky slide coding.
 */
export function effectiveContentHint(
  _quality?: Pick<ScreenShareQuality, 'fps'>
): ScreenShareContentHint {
  return 'motion';
}

/**
 * WebRTC degradation preference:
 * - 60 FPS (akıcı oyun/video): kare hızını koru (`maintain-framerate`).
 * - 30 FPS (oyun + genel masaüstü): keskinlik ve akıcılığı dengeli tut (`balanced`).
 * - 15 FPS (statik metin/slayt): çözünürlüğü koru (`maintain-resolution`).
 */
export function effectiveDegradationPreference(
  quality: Pick<ScreenShareQuality, 'fps'>
): RTCDegradationPreference {
  if (quality.fps >= 60) return 'maintain-framerate';
  return quality.fps >= 30 ? 'balanced' : 'maintain-resolution';
}

export const DEFAULT_SCREEN_SHARE_QUALITY: ScreenShareQuality = {
  resolution: '1080p',
  fps: 30,
  contentHint: 'motion',
  audio: true,
  adaptive: true,
  codec: 'auto',
  simulcast: false,
};

function normalizeCodec(raw: unknown): ScreenShareCodecPref {
  if (raw === 'auto' || raw === 'h264' || raw === 'vp8' || raw === 'vp9') {
    return raw;
  }
  return 'auto';
}

/**
 * Resolve codec publish priority order for screen sharing.
 * Allows switching away from H.264 on GPUs/drivers where Media Foundation
 * falls back to software OpenH264 under game load.
 */
export function resolveScreenShareCodecOrder(
  pref?: ScreenShareCodecPref,
): Array<'h264' | 'vp8' | 'vp9'> {
  const normalized = normalizeCodec(pref);
  if (normalized === 'vp8') return ['vp8', 'h264', 'vp9'];
  if (normalized === 'vp9') return ['vp9', 'h264', 'vp8'];
  return ['h264', 'vp8', 'vp9'];
}

export function loadHideLocalScreenPreview(): boolean {
  if (typeof localStorage === 'undefined') return false;
  try {
    return localStorage.getItem(HIDE_LOCAL_PREVIEW_KEY) === '1';
  } catch {
    return false;
  }
}

export function saveHideLocalScreenPreview(hidden: boolean): void {
  if (typeof localStorage === 'undefined') return;
  try {
    localStorage.setItem(HIDE_LOCAL_PREVIEW_KEY, hidden ? '1' : '0');
  } catch { /* storage may be unavailable */ }
}

function normalizeResolution(raw: unknown): ScreenShareResolution {
  if (raw === '480p' || raw === '720p' || raw === '1080p' || raw === 'source') {
    return raw;
  }
  return DEFAULT_SCREEN_SHARE_QUALITY.resolution;
}

function normalizeFps(raw: unknown): ScreenShareFps {
  if (raw === 15 || raw === 30 || raw === 60) {
    return raw;
  }
  return DEFAULT_SCREEN_SHARE_QUALITY.fps;
}

export function loadScreenShareQuality(): ScreenShareQuality {
  if (typeof localStorage === 'undefined') return { ...DEFAULT_SCREEN_SHARE_QUALITY };
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return { ...DEFAULT_SCREEN_SHARE_QUALITY };
    const parsed = JSON.parse(raw) as Partial<ScreenShareQuality>;
    const fps = normalizeFps(parsed.fps);
    return {
      resolution: normalizeResolution(parsed.resolution),
      fps,
      contentHint: effectiveContentHint({ fps }),
      audio: parsed.audio !== false,
      adaptive: parsed.adaptive !== false,
      codec: normalizeCodec(parsed.codec),
      simulcast: parsed.simulcast === true,
    };
  } catch {
    return { ...DEFAULT_SCREEN_SHARE_QUALITY };
  }
}

export function saveScreenShareQuality(quality: ScreenShareQuality): void {
  if (typeof localStorage === 'undefined') return;
  try {
    const normalized: ScreenShareQuality = {
      resolution: normalizeResolution(quality.resolution),
      fps: normalizeFps(quality.fps),
      contentHint: effectiveContentHint(quality),
      audio: quality.audio !== false,
      adaptive: quality.adaptive !== false,
      codec: normalizeCodec(quality.codec),
      simulcast: quality.simulcast === true,
    };
    localStorage.setItem(STORAGE_KEY, JSON.stringify(normalized));
  } catch { /* storage may be unavailable */ }
}

/** Capture resolution for `getDisplayMedia`; `source` keeps the native monitor size. */
export function resolutionToCapture(
  resolution: ScreenShareResolution
): { width: number; height: number } | undefined {
  if (resolution === '480p') return { width: 854, height: 480 };
  if (resolution === '720p') return { width: 1280, height: 720 };
  if (resolution === '1080p') return { width: 1920, height: 1080 };
  return undefined;
}

/** High-clarity bitrate budgets per resolution & frame rate (headroom for fiber + GCC). */
export function screenShareMaxBitrate(
  resolution: ScreenShareResolution,
  fps: ScreenShareFps
): number {
  if (resolution === 'source') {
    return fps >= 60 ? 12_000_000 : fps >= 30 ? 6_500_000 : 2_800_000;
  }
  if (resolution === '1080p') {
    return fps >= 60 ? 8_000_000 : fps >= 30 ? 5_000_000 : 2_200_000;
  }
  if (resolution === '720p') {
    return fps >= 60 ? 4_200_000 : fps >= 30 ? 2_500_000 : 1_200_000;
  }
  return fps >= 60 ? 1_800_000 : fps >= 30 ? 1_200_000 : 700_000;
}

export function qualityLabel(quality: ScreenShareQuality): string {
  const res = quality.resolution === 'source' ? 'Kaynak' : quality.resolution;
  return `${res} • ${quality.fps} FPS`;
}
