/**
 * Offline-first local asset loader & cache for AI Noise Suppression WASM/models.
 *
 * All assets live under `static/audio/` and are served from `'self'` (zero CDN
 * dependencies, 100% compatible with Tauri WebView2 CSP and offline use).
 */

import { isAiNoiseSuppressionMode, type AiNoiseSuppressionEngine, type NoiseSuppressionMode } from './types';

function resolveLocalAssetUrl(path: string): string {
  if (typeof window !== 'undefined' && window.location) {
    try {
      return new URL(path, window.location.origin).href;
    } catch {
      return path;
    }
  }
  return path;
}

export const WORKLET_SCRIPT_PATH = '/audio/noise-suppressor-worklet.js';
const DF3_WASM_PATH = '/audio/deepfilternet3/df_bg.wasm';
const DF3_MODEL_PATH = '/audio/deepfilternet3/deepfilter3_model.tar.gz';
const RNNOISE_SIMD_WASM_PATH = '/audio/rnnoise/rnnoise_simd.wasm';
const RNNOISE_WASM_PATH = '/audio/rnnoise/rnnoise.wasm';

/** Standard 11-byte WASM v128 SIMD capability probe. */
const WASM_SIMD_PROBE = new Uint8Array([
  0, 97, 115, 109, 1, 0, 0, 0, 1, 5, 1, 96, 0, 1, 123, 3, 2, 1, 0, 10, 10, 1, 8, 0, 65, 0, 253, 15,
  253, 98, 11,
]);

let simdSupportedCache: boolean | null = null;

export function supportsWasmSimd(): boolean {
  if (simdSupportedCache !== null) return simdSupportedCache;
  try {
    simdSupportedCache =
      typeof WebAssembly !== 'undefined' &&
      typeof WebAssembly.validate === 'function' &&
      WebAssembly.validate(WASM_SIMD_PROBE);
  } catch {
    simdSupportedCache = false;
  }
  return simdSupportedCache;
}

const bufferCache = new Map<string, Promise<ArrayBuffer>>();
const loadedWorkletContexts = new WeakMap<AudioContext, Promise<void>>();

async function fetchLocalArrayBuffer(path: string): Promise<ArrayBuffer> {
  const cached = bufferCache.get(path);
  if (cached) return cached;

  const url = resolveLocalAssetUrl(path);
  const promise = fetch(url, { credentials: 'same-origin' })
    .then(async (resp) => {
      if (!resp.ok) {
        throw new Error(`Yerel ses modeli yüklenemedi (${resp.status}): ${path}`);
      }
      return resp.arrayBuffer();
    })
    .catch((err) => {
      // Allow retry if a transient failure occurs
      bufferCache.delete(path);
      throw err;
    });

  bufferCache.set(path, promise);
  return promise;
}

/**
 * Register the unified AI noise suppression AudioWorklet once per AudioContext.
 */
export async function ensureNoiseSuppressorWorklet(ctx: AudioContext): Promise<void> {
  if (!ctx.audioWorklet) {
    throw new Error('AudioWorklet bu WebView ortamında desteklenmiyor.');
  }
  const existing = loadedWorkletContexts.get(ctx);
  if (existing) return existing;

  const workletUrl = resolveLocalAssetUrl(WORKLET_SCRIPT_PATH);
  const loadPromise = ctx.audioWorklet.addModule(workletUrl).catch((err) => {
    loadedWorkletContexts.delete(ctx);
    throw err;
  });

  loadedWorkletContexts.set(ctx, loadPromise);
  return loadPromise;
}

export interface EngineAssetBundle {
  wasmBytes: ArrayBuffer;
  modelBytes?: ArrayBuffer;
}

/**
 * Load cached WASM (+ model tarball for DeepFilterNet3) and return fresh
 * ArrayBuffer copies ready for zero-copy transfer to an AudioWorklet.
 */
export async function loadAiEngineAssets(engine: AiNoiseSuppressionEngine): Promise<EngineAssetBundle> {
  if (engine === 'deepfilternet3') {
    const [wasmBuf, modelBuf] = await Promise.all([
      fetchLocalArrayBuffer(DF3_WASM_PATH),
      fetchLocalArrayBuffer(DF3_MODEL_PATH),
    ]);
    return {
      wasmBytes: wasmBuf.slice(0),
      modelBytes: modelBuf.slice(0),
    };
  }

  // RNNoise: prefer SIMD build when supported, fallback to scalar WASM
  const primaryPath = supportsWasmSimd() ? RNNOISE_SIMD_WASM_PATH : RNNOISE_WASM_PATH;
  try {
    const wasmBuf = await fetchLocalArrayBuffer(primaryPath);
    return { wasmBytes: wasmBuf.slice(0) };
  } catch (err) {
    if (primaryPath !== RNNOISE_WASM_PATH) {
      const fallbackBuf = await fetchLocalArrayBuffer(RNNOISE_WASM_PATH);
      return { wasmBytes: fallbackBuf.slice(0) };
    }
    throw err;
  }
}

/**
 * Generate 16 bytes of cryptographic entropy for Rust's getrandom shim inside
 * the AudioWorklet (where globalThis.crypto is unavailable).
 */
export function createWorkletEntropySeed(): Uint8Array {
  const seed = new Uint8Array(16);
  if (typeof crypto !== 'undefined' && typeof crypto.getRandomValues === 'function') {
    crypto.getRandomValues(seed);
  } else {
    for (let i = 0; i < seed.length; i++) {
      seed[i] = Math.floor(Math.random() * 256);
    }
  }
  return seed;
}

/**
 * Best-effort background prefetch so model assets are warm in memory before
 * joining a voice call. Never throws.
 */
export function preloadNoiseSuppressionAssets(mode: NoiseSuppressionMode): void {
  if (!isAiNoiseSuppressionMode(mode)) return;
  if (mode === 'deepfilternet3') {
    void fetchLocalArrayBuffer(DF3_WASM_PATH).catch(() => {});
    void fetchLocalArrayBuffer(DF3_MODEL_PATH).catch(() => {});
  } else {
    const path = supportsWasmSimd() ? RNNOISE_SIMD_WASM_PATH : RNNOISE_WASM_PATH;
    void fetchLocalArrayBuffer(path).catch(() => {});
  }
}
