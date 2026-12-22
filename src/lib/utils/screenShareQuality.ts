export type ScreenShareResolution = '480p' | '720p' | '1080p' | 'source';
export type ScreenShareFps = 15 | 30 | 60;
export type ScreenShareContentHint = 'motion' | 'detail';

export interface ScreenShareQuality {
  resolution: ScreenShareResolution;
  fps: ScreenShareFps;
  contentHint: ScreenShareContentHint;
  audio: boolean;
  adaptive: boolean;
}

const STORAGE_KEY = 'ldchat_screen_quality';

/** Tek içerik ipucu kaynağı: 60 FPS oyun/video, 15/30 FPS kod/ekran metni. */
export function effectiveContentHint(
  quality: Pick<ScreenShareQuality, 'fps'>
): ScreenShareContentHint {
  return quality.fps >= 60 ? 'motion' : 'detail';
}

/**
 * WebRTC degradation preference:
 * - 15 FPS (statik metin/slayt): çözünürlüğü koru (`maintain-resolution`).
 * - 30 / 60 FPS (masaüstü + akıcı hareket/oyun/video): `balanced` ile kare hızının
 *   5–12 FPS'e çakılmasını engelle, keskinlik ve akıcılığı dengeli tut.
 */
export function effectiveDegradationPreference(
  quality: Pick<ScreenShareQuality, 'fps'>
): RTCDegradationPreference {
  return quality.fps >= 30 ? 'balanced' : 'maintain-resolution';
}

export const DEFAULT_SCREEN_SHARE_QUALITY: ScreenShareQuality = {
  resolution: '1080p',
  fps: 30,
  contentHint: 'detail',
  audio: true,
  adaptive: true,
};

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
    return fps >= 60 ? 8_500_000 : fps >= 30 ? 5_500_000 : 2_800_000;
  }
  if (resolution === '1080p') {
    return fps >= 60 ? 7_000_000 : fps >= 30 ? 4_500_000 : 2_200_000;
  }
  if (resolution === '720p') {
    return fps >= 60 ? 4_000_000 : fps >= 30 ? 2_500_000 : 1_200_000;
  }
  return fps >= 60 ? 1_800_000 : fps >= 30 ? 1_200_000 : 700_000;
}

export function qualityLabel(quality: ScreenShareQuality): string {
  const res = quality.resolution === 'source' ? 'Kaynak' : quality.resolution;
  return `${res} • ${quality.fps} FPS`;
}
