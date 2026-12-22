/**
 * AI Noise Suppression types, mode metadata, and settings resolution.
 *
 * Mirrors Rust `NoiseSuppressionMode` (`#[serde(rename_all = "snake_case")]`)
 * in `src-tauri/src/state.rs`.
 */

export type NoiseSuppressionMode = 'off' | 'webrtc' | 'rnnoise' | 'deepfilternet3';

export type AiNoiseSuppressionEngine = 'deepfilternet3' | 'rnnoise';

export interface NoiseSuppressionTelemetry {
  engine: AiNoiseSuppressionEngine;
  sampleRate: number;
  resampled: boolean;
  avgFrameMs: number;
  inputRms: number;
  outputRms: number;
  gainDb: number;
  vadProb: number;
}

export interface NoiseSuppressionStatus {
  requestedMode: NoiseSuppressionMode;
  activeEngine: AiNoiseSuppressionEngine | 'webrtc' | 'off';
  fallbackReason: string | null;
  sampleRate: number;
  resampled: boolean;
  agcActive: boolean;
}

export interface NoiseSuppressionProcessorConfig {
  mode: AiNoiseSuppressionEngine;
  /** Post-NS Software AGC + Soft Limiter (runs strictly AFTER AI NS). Default: true */
  agcEnabled?: boolean;
  /** DeepFilterNet3 attenuation limit in dB (100 = full suppression). Default: 100 */
  attenLimDb?: number;
  /** DeepFilterNet3 post-filter beta (0..0.05). Default: 0.02 */
  postFilterBeta?: number;
  /** Called if requested AI engine falls back to RNNoise or WebRTC */
  onFallback?: (
    from: AiNoiseSuppressionEngine,
    to: AiNoiseSuppressionEngine | 'webrtc',
    reason: string,
  ) => void;
  /** Periodic lightweight DSP telemetry (~8 Hz) */
  onTelemetry?: (telemetry: NoiseSuppressionTelemetry) => void;
}

export interface NoiseSuppressionModeOption {
  value: NoiseSuppressionMode;
  label: string;
  description: string;
  badge: string;
}

export const NOISE_SUPPRESSION_MODE_OPTIONS: NoiseSuppressionModeOption[] = [
  {
    value: 'rnnoise',
    label: 'RNNoise AI (Varsayılan — Dengeli)',
    description:
      '48 kHz ultra hafif yapay zeka filtresi (~%1 CPU). Fan, dip gürültüsü ve temel klavye sesleri için düşük sistem yüküyle çalışır.',
    badge: 'AI Hafif · 48 kHz',
  },
  {
    value: 'deepfilternet3',
    label: 'DeepFilterNet3 AI (En Yüksek Kalite)',
    description:
      '48 kHz tam bant sinir ağı (Krisp alternatifi). Mekanik klavye, fare tıklaması, kapı sesi ve arka plan konuşmalarını sesini bozmadan temizler.',
    badge: 'AI Ultra · 48 kHz',
  },
  {
    value: 'webrtc',
    label: 'Standart (Tarayıcı WebRTC)',
    description:
      'Temel yerleşik WebRTC gürültü bastırma. Eski sistemlerde veya AI motoru devre dışı bırakılmak istendiğinde kullanılır.',
    badge: 'Temel',
  },
  {
    value: 'off',
    label: 'Kapalı (Ham Mikrofon)',
    description:
      'Gürültü bastırma uygulanmaz. Stüdyo mikrofonları veya harici DSP kullananlar için ham giriş.',
    badge: 'Kapalı',
  },
];

const VALID_MODES = new Set<string>(['off', 'webrtc', 'rnnoise', 'deepfilternet3']);

export function isAiNoiseSuppressionMode(
  mode: NoiseSuppressionMode,
): mode is AiNoiseSuppressionEngine {
  return mode === 'deepfilternet3' || mode === 'rnnoise';
}

/**
 * Resolve effective NoiseSuppressionMode from AppSettings with full
 * backward compatibility for legacy `noiseSuppression: boolean` settings.
 */
export function resolveNoiseSuppressionMode(
  settings?: {
    noiseSuppressionMode?: NoiseSuppressionMode | string | null;
    noiseSuppression?: boolean | null;
  } | null,
): NoiseSuppressionMode {
  const raw = settings?.noiseSuppressionMode;
  if (typeof raw === 'string' && VALID_MODES.has(raw)) {
    return raw as NoiseSuppressionMode;
  }
  if (settings?.noiseSuppression === false) {
    return 'off';
  }
  return 'rnnoise';
}
