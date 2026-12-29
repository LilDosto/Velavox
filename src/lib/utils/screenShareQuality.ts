import type { HardwareVideoCodecCaps, VideoCodecId } from './bppEngine';

export type ScreenShareResolution = '480p' | '720p' | '1080p' | 'source';
export type ScreenShareFps = 15 | 30 | 60;
export const UI_SCREEN_SHARE_FPS: Array<30 | 60> = [30, 60];
export const SCREEN_SHARE_QUALITY_EVENT = 'velavox:screen-quality-changed';
export type ScreenShareContentHint = 'motion' | 'detail';
export type ScreenShareCodecPref = 'auto' | 'av1' | 'vp9' | 'h264' | 'vp8';
export type ScreenShareAudioMode = 'app' | 'system' | 'none';
export type CaptureSourceKind = 'window' | 'monitor';

export interface NativeCaptureSource {
  id: string;
  kind: CaptureSourceKind;
  title: string;
  process_name: string | null;
  pid: number | null;
  width: number;
  height: number;
  is_primary: boolean;
  is_minimized: boolean;
  is_elevated?: boolean;
  thumbnail_data_url: string | null;
}

export interface NativeCaptureSourceList {
  monitors: NativeCaptureSource[];
  windows: NativeCaptureSource[];
  wgc_supported: boolean;
  process_loopback_supported: boolean;
}

export interface NativeMediaCapabilities {
  wgc_supported: boolean;
  windows_build: number;
  process_loopback_supported: boolean;
  gpu_adapters: string[];
  hw_encoders: {
    av1: string[];
    vp9: string[];
    h264: string[];
    hevc: string[];
  };
  e2ee_kdf: string;
  livekit_sdk_version: string;
  webrtc_builtin_win_hw_encoder: boolean;
  webrtc_pre_encoded_supported: boolean;
}

export interface NativeCaptureSelection {
  id: string;
  kind: CaptureSourceKind;
  title: string;
  processName: string | null;
  pid: number | null;
  width: number;
  height: number;
  audioMode: ScreenShareAudioMode;
}

export interface ScreenShareQuality {
  resolution: ScreenShareResolution;
  fps: ScreenShareFps;
  contentHint: ScreenShareContentHint;
  audio: boolean;
  adaptive: boolean;
  codec?: ScreenShareCodecPref;
  /** Optional dual-layer simulcast (adds a 720p30 lower layer for weak viewers on 1080p/source). */
  simulcast?: boolean;
  /** Preferred audio mode when sharing a specific window (defaults to 'app'). */
  windowAudioMode?: ScreenShareAudioMode;
  /** Preferred audio mode when sharing an entire monitor (defaults to 'system'). */
  monitorAudioMode?: 'system' | 'none';
}

const STORAGE_KEY = 'ldchat_screen_quality';
const HIDE_LOCAL_PREVIEW_KEY = 'velavox_hide_local_screen_preview';

function normalizeContentHint(raw: unknown): ScreenShareContentHint {
  return raw === 'detail' ? 'detail' : 'motion';
}

/**
 * Respect explicit content mode (`motion` for gaming/video fluidity, `detail`
 * for desktop/code/text sharpness). Defaults to `motion`.
 */
export function effectiveContentHint(
  quality?: Partial<Pick<ScreenShareQuality, 'fps' | 'contentHint'>>
): ScreenShareContentHint {
  return normalizeContentHint(quality?.contentHint);
}

/**
 * WebRTC degradation preference:
 * - `detail` mode (masaüstü/yazı keskinliği): çözünürlüğü koru (`maintain-resolution`).
 * - `motion` mode: 60 FPS'te kare hızını koru (`maintain-framerate`), 30 FPS'te `balanced`,
 *   15 FPS'te `maintain-resolution`.
 */
export function effectiveDegradationPreference(
  quality: Pick<ScreenShareQuality, 'fps'> & Partial<Pick<ScreenShareQuality, 'contentHint'>>
): RTCDegradationPreference {
  if (quality.contentHint === 'detail') return 'maintain-resolution';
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
  windowAudioMode: 'app',
  monitorAudioMode: 'system',
};

function normalizeWindowAudioMode(raw: unknown, legacyAudio?: boolean): ScreenShareAudioMode {
  if (raw === 'app' || raw === 'system' || raw === 'none') return raw;
  if (legacyAudio === false) return 'none';
  return 'app';
}

function normalizeMonitorAudioMode(raw: unknown, legacyAudio?: boolean): 'system' | 'none' {
  if (raw === 'system' || raw === 'none') return raw;
  if (legacyAudio === false) return 'none';
  return 'system';
}

/**
 * Resolve the effective audio mode for the chosen source kind:
 * single `audio` toggle maps windows -> app-only process loopback ('app'),
 * monitors -> 'system' (excluding Velavox itself), off -> 'none'.
 */
export function resolveAudioModeForSource(
  kind: CaptureSourceKind,
  quality?: Partial<Pick<ScreenShareQuality, 'windowAudioMode' | 'monitorAudioMode' | 'audio'>>,
): ScreenShareAudioMode {
  if (quality?.audio === false) return 'none';
  return kind === 'window' ? 'app' : 'system';
}

function normalizeCodec(raw: unknown): ScreenShareCodecPref {
  if (raw === 'auto' || raw === 'av1' || raw === 'vp9' || raw === 'h264' || raw === 'vp8') {
    return raw;
  }
  return 'auto';
}

/**
 * Resolve codec publish priority order for screen sharing.
 *
 * In `auto` mode, follows `AV1 → VP9 → H.264 → VP8`, BUT strictly includes
 * AV1 (and promotes VP9) only when hardware `powerEfficient: true` encoding
 * was verified via `MediaCapabilities.encodingInfo`. Without HW verification
 * (older GPUs / unknown environment), safely falls back to `H.264 → VP9 → VP8`.
 */
export function resolveScreenShareCodecOrder(
  pref?: ScreenShareCodecPref,
  hwCaps?: Partial<HardwareVideoCodecCaps>,
): VideoCodecId[] {
  const normalized = normalizeCodec(pref);
  if (normalized === 'av1') return ['av1', 'vp9', 'h264', 'vp8'];
  if (normalized === 'vp9') return ['vp9', 'h264', 'vp8'];
  if (normalized === 'h264') return ['h264', 'vp9', 'vp8'];
  if (normalized === 'vp8') return ['vp8', 'h264', 'vp9'];

  const order: VideoCodecId[] = [];
  if (hwCaps?.av1PowerEfficient === true) order.push('av1');
  if (hwCaps?.vp9PowerEfficient === true) order.push('vp9');
  order.push('h264');
  if (!order.includes('vp9')) order.push('vp9');
  order.push('vp8');
  return order;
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
  if (raw === 60) return 60;
  return 30;
}

export function loadScreenShareQuality(): ScreenShareQuality {
  if (typeof localStorage === 'undefined') return { ...DEFAULT_SCREEN_SHARE_QUALITY };
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return { ...DEFAULT_SCREEN_SHARE_QUALITY };
    const parsed = JSON.parse(raw) as Partial<ScreenShareQuality>;
    const fps = normalizeFps(parsed.fps);
    const windowAudioMode = normalizeWindowAudioMode(parsed.windowAudioMode, parsed.audio);
    const monitorAudioMode = normalizeMonitorAudioMode(parsed.monitorAudioMode, parsed.audio);
    return {
      resolution: normalizeResolution(parsed.resolution),
      fps,
      contentHint: effectiveContentHint({ fps, contentHint: parsed.contentHint }),
      audio: parsed.audio !== false,
      adaptive: parsed.adaptive !== false,
      codec: normalizeCodec(parsed.codec),
      simulcast: parsed.simulcast === true,
      windowAudioMode,
      monitorAudioMode,
    };
  } catch {
    return { ...DEFAULT_SCREEN_SHARE_QUALITY };
  }
}

export function saveScreenShareQuality(quality: ScreenShareQuality): void {
  if (typeof localStorage === 'undefined') return;
  try {
    const audioEnabled = quality.audio !== false;
    const normalized: ScreenShareQuality = {
      resolution: normalizeResolution(quality.resolution),
      fps: normalizeFps(quality.fps),
      contentHint: effectiveContentHint(quality),
      audio: audioEnabled,
      adaptive: quality.adaptive !== false,
      codec: normalizeCodec(quality.codec),
      simulcast: quality.simulcast === true,
      windowAudioMode: audioEnabled ? 'app' : 'none',
      monitorAudioMode: audioEnabled ? 'system' : 'none',
    };
    localStorage.setItem(STORAGE_KEY, JSON.stringify(normalized));
    if (typeof window !== 'undefined') {
      window.dispatchEvent(new CustomEvent(SCREEN_SHARE_QUALITY_EVENT, { detail: normalized }));
    }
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
    return fps >= 60 ? 14_000_000 : fps >= 30 ? 8_500_000 : 3_500_000;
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
