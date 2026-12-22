/**
 * Real-time AI Noise Suppression TrackProcessor & Mic Test Pipeline.
 *
 * Enforces the 3 critical voice DSP engineering rules:
 *   1. Pipeline order: Mic -> AEC (echoCancellation) -> AI NS -> Post-NS Software AGC + Limiter
 *      (never AGC before AI NS!)
 *   2. Sample rate & frame size: 48 kHz mono, 480 samples (10 ms) for DeepFilterNet3 & RNNoise,
 *      with dedicated 48 kHz AudioContext + built-in AudioWorklet linear resampler fallback if
 *      the OS audio backend runs at 44.1 kHz / 96 kHz.
 *   3. No double-filtering: WebRTC `noiseSuppression: false` & `voiceIsolation: false` &
 *      `autoGainControl: false` whenever an AI noise suppression mode is active.
 */

import type { AudioCaptureOptions, AudioProcessorOptions, Track, TrackProcessor } from 'livekit-client';
import {
  createWorkletEntropySeed,
  ensureNoiseSuppressorWorklet,
  loadAiEngineAssets,
} from './assets';
import {
  isAiNoiseSuppressionMode,
  resolveNoiseSuppressionMode,
  type AiNoiseSuppressionEngine,
  type NoiseSuppressionMode,
  type NoiseSuppressionProcessorConfig,
  type NoiseSuppressionStatus,
  type NoiseSuppressionTelemetry,
} from './types';

const TARGET_SAMPLE_RATE = 48000;
const WORKLET_PROCESSOR_NAME = 'ld-ai-noise-suppressor';
const WORKLET_INIT_TIMEOUT_MS = 8000;

export interface MicSettingsLike {
  inputDeviceId?: string | null;
  echoCancellation?: boolean;
  noiseSuppression?: boolean;
  noiseSuppressionMode?: NoiseSuppressionMode | string | null;
  autoGainControl?: boolean;
}

/**
 * Single source of truth for microphone capture constraints across LiveKit calls
 * and the Settings Mic Test.
 *
 * Strictly enforces:
 *   - AI modes (`deepfilternet3`, `rnnoise`): AEC enabled per user setting,
 *     WebRTC `noiseSuppression: false`, `voiceIsolation: false`, `autoGainControl: false`
 *     (Post-NS AGC runs inside the AudioWorklet AFTER AI NS!), mono 48 kHz.
 *   - `webrtc` mode: WebRTC `noiseSuppression: true`, `autoGainControl` per setting.
 *   - `off` mode: WebRTC `noiseSuppression: false`, `autoGainControl` per setting.
 */
export function buildMicrophoneCaptureOptions(
  settings?: MicSettingsLike | null,
  options?: { exactDevice?: boolean },
): AudioCaptureOptions {
  const mode = resolveNoiseSuppressionMode(settings);
  const aiActive = isAiNoiseSuppressionMode(mode);
  const aec = settings?.echoCancellation ?? true;
  const agc = settings?.autoGainControl ?? true;
  const rawDeviceId = settings?.inputDeviceId?.trim() || undefined;
  const deviceId =
    rawDeviceId && rawDeviceId !== 'default'
      ? options?.exactDevice === false
        ? { ideal: rawDeviceId }
        : { exact: rawDeviceId }
      : { ideal: 'default' };

  if (aiActive) {
    return {
      deviceId,
      echoCancellation: aec,
      noiseSuppression: false,
      autoGainControl: false,
      voiceIsolation: false,
      channelCount: 1,
      sampleRate: { ideal: TARGET_SAMPLE_RATE },
    };
  }

  return {
    deviceId,
    echoCancellation: aec,
    noiseSuppression: mode === 'webrtc',
    autoGainControl: agc,
    channelCount: 1,
    sampleRate: { ideal: TARGET_SAMPLE_RATE },
  };
}

/**
 * Create a 48 kHz AudioContext when possible; fall back to default sample rate
 * (handled seamlessly by our worklet's stateful linear resampler).
 */
function createOptimalAudioContext(): AudioContext {
  const AudioCtx =
    window.AudioContext ||
    (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
  if (!AudioCtx) {
    throw new Error('Web Audio API (AudioContext) bu ortamda kullanılamıyor.');
  }
  try {
    return new AudioCtx({ sampleRate: TARGET_SAMPLE_RATE, latencyHint: 'interactive' });
  } catch {
    return new AudioCtx({ latencyHint: 'interactive' });
  }
}

async function safeResumeContext(ctx: AudioContext): Promise<void> {
  if (ctx.state === 'suspended') {
    await Promise.race([
      ctx.resume().catch(() => {}),
      new Promise<void>((resolve) => setTimeout(resolve, 400)),
    ]);
  }
}

interface WorkletMessage {
  type: 'ready' | 'error' | 'telemetry';
  engine?: AiNoiseSuppressionEngine;
  frameSize?: number;
  sampleRate?: number;
  resampled?: boolean;
  message?: string;
  avgFrameMs?: number;
  inputRms?: number;
  outputRms?: number;
  gainDb?: number;
  vadProb?: number;
}

/**
 * LiveKit `TrackProcessor<Track.Kind.Audio>` implementing:
 *   AEC-captured track -> AI NS AudioWorklet (DeepFilterNet3 / RNNoise @ 48 kHz / 480)
 *                      -> Post-NS Software AGC + Soft Limiter
 *                      -> MediaStreamAudioDestinationNode -> `processedTrack`
 *
 * Supports hot-swapping engines (`deepfilternet3` <-> `rnnoise`), toggling Post-NS AGC live,
 * automatic DeepFilterNet3 -> RNNoise fallback, and leak-free disposal.
 */
export class AiNoiseSuppressionProcessor
  implements TrackProcessor<Track.Kind.Audio, AudioProcessorOptions>
{
  public readonly name = 'ld-ai-noise-suppression';
  public processedTrack?: MediaStreamTrack;

  private requestedEngine: AiNoiseSuppressionEngine;
  private activeEngine: AiNoiseSuppressionEngine;
  private agcEnabled: boolean;
  private attenLimDb: number;
  private postFilterBeta: number;
  private bypass = false;
  private fallbackReason: string | null = null;
  private onFallback?: NoiseSuppressionProcessorConfig['onFallback'];
  private onTelemetry?: NoiseSuppressionProcessorConfig['onTelemetry'];

  private audioContext: AudioContext | null = null;
  private ownsAudioContext = false;
  private sourceNode: MediaStreamAudioSourceNode | null = null;
  private workletNode: AudioWorkletNode | null = null;
  private destinationNode: MediaStreamAudioDestinationNode | null = null;
  private isDestroyed = false;
  private resampled = false;
  private activeSampleRate = TARGET_SAMPLE_RATE;

  private pendingReadyResolve: ((msg: WorkletMessage) => void) | null = null;
  private pendingReadyReject: ((err: Error) => void) | null = null;
  private runtimeFallbackAttempted = false;

  constructor(config: NoiseSuppressionProcessorConfig) {
    this.requestedEngine = config.mode;
    this.activeEngine = config.mode;
    this.agcEnabled = config.agcEnabled ?? true;
    this.attenLimDb = config.attenLimDb ?? 100.0;
    this.postFilterBeta = config.postFilterBeta ?? 0.02;
    this.onFallback = config.onFallback;
    this.onTelemetry = config.onTelemetry;
  }

  public getStatus(): NoiseSuppressionStatus {
    return {
      requestedMode: this.requestedEngine,
      activeEngine: this.activeEngine,
      fallbackReason: this.fallbackReason,
      sampleRate: this.activeSampleRate,
      resampled: this.resampled,
      agcActive: this.agcEnabled,
    };
  }

  public async init(opts: AudioProcessorOptions): Promise<void> {
    this.isDestroyed = false;
    this.runtimeFallbackAttempted = false;
    this.fallbackReason = null;

    await this.teardownGraph(false);

    // Prefer reusing LiveKit's AudioContext ONLY if it already runs at 48 kHz;
    // on restart() where opts.audioContext may be omitted by LiveKit, reuse our
    // existing open AudioContext so we never leak an owned AudioContext.
    const incomingCtx =
      opts.audioContext &&
      opts.audioContext.sampleRate === TARGET_SAMPLE_RATE &&
      opts.audioContext.state !== 'closed'
        ? opts.audioContext
        : null;

    if (incomingCtx) {
      if (this.audioContext && this.audioContext !== incomingCtx && this.ownsAudioContext) {
        const oldCtx = this.audioContext;
        this.audioContext = null;
        this.ownsAudioContext = false;
        if (oldCtx.state !== 'closed') {
          await oldCtx.close().catch(() => {});
        }
      }
      this.audioContext = incomingCtx;
      this.ownsAudioContext = false;
    } else if (this.audioContext && this.audioContext.state !== 'closed') {
      // Keep existing open AudioContext across restart() without leaking
    } else {
      if (this.audioContext && this.ownsAudioContext && this.audioContext.state !== 'closed') {
        await this.audioContext.close().catch(() => {});
      }
      this.audioContext = createOptimalAudioContext();
      this.ownsAudioContext = true;
    }

    await safeResumeContext(this.audioContext);
    await ensureNoiseSuppressorWorklet(this.audioContext);

    if (this.isDestroyed) {
      await this.teardownGraph(true);
      return;
    }

    const inputStream = new MediaStream([opts.track]);
    this.sourceNode = this.audioContext.createMediaStreamSource(inputStream);

    this.workletNode = new AudioWorkletNode(this.audioContext, WORKLET_PROCESSOR_NAME, {
      numberOfInputs: 1,
      numberOfOutputs: 1,
      outputChannelCount: [1],
      channelCount: 1,
      channelCountMode: 'explicit',
      channelInterpretation: 'speakers',
      processorOptions: {
        engine: this.requestedEngine,
        agcEnabled: this.agcEnabled,
        bypass: this.bypass,
      },
    });

    this.workletNode.port.onmessage = (ev: MessageEvent<WorkletMessage>) => {
      this.handleWorkletMessage(ev.data);
    };

    this.destinationNode = this.audioContext.createMediaStreamDestination();
    this.destinationNode.channelCount = 1;

    this.sourceNode.connect(this.workletNode);
    this.workletNode.connect(this.destinationNode);

    const outTrack = this.destinationNode.stream.getAudioTracks()[0];
    if (outTrack) {
      try {
        outTrack.contentHint = 'speech';
      } catch {
        // Not all WebViews allow setting contentHint
      }
    }
    this.processedTrack = outTrack;

    // Load & initialize the requested AI engine (with automatic DeepFilterNet3 -> RNNoise fallback)
    try {
      await this.loadAndActivateEngine(this.requestedEngine);
    } catch (primaryErr) {
      const primaryReason = primaryErr instanceof Error ? primaryErr.message : String(primaryErr);
      if (this.requestedEngine === 'deepfilternet3' && !this.isDestroyed) {
        console.warn('[AI-NS] DeepFilterNet3 init failed, falling back to RNNoise:', primaryReason);
        this.fallbackReason = primaryReason;
        try {
          await this.loadAndActivateEngine('rnnoise');
          this.onFallback?.('deepfilternet3', 'rnnoise', primaryReason);
          return;
        } catch (rnnoiseErr) {
          await this.destroy();
          throw rnnoiseErr;
        }
      }
      await this.destroy();
      throw primaryErr;
    }
  }

  public async restart(opts: AudioProcessorOptions): Promise<void> {
    await this.init(opts);
  }

  /**
   * Hot-swap between `deepfilternet3` and `rnnoise` without rebuilding the
   * Web Audio graph or interrupting the LiveKit audio track.
   */
  public async switchEngine(nextEngine: AiNoiseSuppressionEngine): Promise<void> {
    this.requestedEngine = nextEngine;
    if (!this.workletNode || this.isDestroyed) return;
    try {
      await this.loadAndActivateEngine(nextEngine);
      this.fallbackReason = null;
    } catch (err) {
      const reason = err instanceof Error ? err.message : String(err);
      if (nextEngine === 'deepfilternet3') {
        console.warn('[AI-NS] DeepFilterNet3 hot-swap failed, falling back to RNNoise:', reason);
        this.fallbackReason = reason;
        await this.loadAndActivateEngine('rnnoise');
        this.onFallback?.('deepfilternet3', 'rnnoise', reason);
      } else {
        throw err;
      }
    }
  }

  /** Update Post-NS AGC / bypass / DeepFilterNet3 tuning live with zero interruption. */
  public updateConfig(patch: {
    agcEnabled?: boolean;
    bypass?: boolean;
    attenLimDb?: number;
    postFilterBeta?: number;
  }): void {
    if (typeof patch.agcEnabled === 'boolean') this.agcEnabled = patch.agcEnabled;
    if (typeof patch.bypass === 'boolean') this.bypass = patch.bypass;
    if (typeof patch.attenLimDb === 'number') this.attenLimDb = patch.attenLimDb;
    if (typeof patch.postFilterBeta === 'number') this.postFilterBeta = patch.postFilterBeta;
    if (this.workletNode && !this.isDestroyed) {
      this.workletNode.port.postMessage({
        type: 'config',
        agcEnabled: this.agcEnabled,
        bypass: this.bypass,
        attenLimDb: this.attenLimDb,
        postFilterBeta: this.postFilterBeta,
      });
    }
  }

  public async destroy(): Promise<void> {
    this.isDestroyed = true;
    this.rejectPendingReady(new Error('Processor destroyed'));
    await this.teardownGraph(true);
  }

  private async loadAndActivateEngine(engine: AiNoiseSuppressionEngine): Promise<void> {
    if (!this.workletNode || this.isDestroyed) {
      throw new Error('AudioWorklet node is not active');
    }

    const assets = await loadAiEngineAssets(engine);
    if (!this.workletNode || this.isDestroyed) {
      throw new Error('Processor destroyed during asset load');
    }

    const transferables: Transferable[] = [assets.wasmBytes];
    if (assets.modelBytes) {
      transferables.push(assets.modelBytes);
    }

    const readyPromise = new Promise<WorkletMessage>((resolve, reject) => {
      this.rejectPendingReady(new Error('Superseded by new engine init'));
      const timer = setTimeout(() => {
        if (this.pendingReadyReject === wrappedReject) {
          this.pendingReadyResolve = null;
          this.pendingReadyReject = null;
          reject(new Error(`${engine} WASM başlatma zaman aşımına uğradı.`));
        }
      }, WORKLET_INIT_TIMEOUT_MS);

      const wrappedResolve = (msg: WorkletMessage) => {
        clearTimeout(timer);
        this.pendingReadyResolve = null;
        this.pendingReadyReject = null;
        resolve(msg);
      };
      const wrappedReject = (err: Error) => {
        clearTimeout(timer);
        this.pendingReadyResolve = null;
        this.pendingReadyReject = null;
        reject(err);
      };

      this.pendingReadyResolve = wrappedResolve;
      this.pendingReadyReject = wrappedReject;
    });

    this.workletNode.port.postMessage(
      {
        type: 'init',
        engine,
        wasmBytes: assets.wasmBytes,
        modelBytes: assets.modelBytes,
        attenLimDb: this.attenLimDb,
        postFilterBeta: this.postFilterBeta,
        entropySeed: createWorkletEntropySeed(),
      },
      transferables,
    );

    const readyMsg = await readyPromise;
    this.activeEngine = readyMsg.engine ?? engine;
    this.activeSampleRate = readyMsg.sampleRate ?? this.audioContext?.sampleRate ?? TARGET_SAMPLE_RATE;
    this.resampled = Boolean(readyMsg.resampled);
  }

  private handleWorkletMessage(msg: WorkletMessage): void {
    if (!msg || typeof msg !== 'object') return;

    if (msg.type === 'ready') {
      this.pendingReadyResolve?.(msg);
      return;
    }

    if (msg.type === 'error') {
      const errText = msg.message || 'AudioWorklet runtime error';
      if (this.pendingReadyReject) {
        this.pendingReadyReject(new Error(errText));
        return;
      }
      // Post-init runtime fault: try automatic fallback to RNNoise so audio stays clean
      if (
        !this.runtimeFallbackAttempted &&
        this.activeEngine === 'deepfilternet3' &&
        !this.isDestroyed
      ) {
        this.runtimeFallbackAttempted = true;
        this.fallbackReason = errText;
        console.warn('[AI-NS] DeepFilterNet3 runtime fault, switching to RNNoise:', errText);
        void this.loadAndActivateEngine('rnnoise')
          .then(() => {
            this.onFallback?.('deepfilternet3', 'rnnoise', errText);
          })
          .catch(() => {
            this.onFallback?.('deepfilternet3', 'webrtc', errText);
          });
      } else {
        this.onFallback?.(this.activeEngine, 'webrtc', errText);
      }
      return;
    }

    if (msg.type === 'telemetry' && this.onTelemetry) {
      this.onTelemetry({
        engine: msg.engine ?? this.activeEngine,
        sampleRate: msg.sampleRate ?? this.activeSampleRate,
        resampled: Boolean(msg.resampled),
        avgFrameMs: msg.avgFrameMs ?? 0,
        inputRms: msg.inputRms ?? 0,
        outputRms: msg.outputRms ?? 0,
        gainDb: msg.gainDb ?? 0,
        vadProb: msg.vadProb ?? -1,
      });
    }
  }

  private rejectPendingReady(err: Error): void {
    if (this.pendingReadyReject) {
      const rej = this.pendingReadyReject;
      this.pendingReadyResolve = null;
      this.pendingReadyReject = null;
      rej(err);
    }
  }

  private async teardownGraph(closeOwnedContext: boolean): Promise<void> {
    if (this.workletNode) {
      try {
        this.workletNode.port.postMessage({ type: 'destroy' });
      } catch {
        // Ignore if port already closed
      }
      this.workletNode.port.onmessage = null;
      try {
        this.workletNode.disconnect();
      } catch {
        // Ignore
      }
      this.workletNode = null;
    }

    if (this.sourceNode) {
      try {
        this.sourceNode.disconnect();
      } catch {
        // Ignore
      }
      this.sourceNode = null;
    }

    if (this.destinationNode) {
      try {
        this.destinationNode.disconnect();
      } catch {
        // Ignore
      }
      this.destinationNode = null;
    }

    if (this.processedTrack) {
      try {
        this.processedTrack.stop();
      } catch {
        // Ignore
      }
      this.processedTrack = undefined;
    }

    if (closeOwnedContext && this.audioContext) {
      const ctx = this.audioContext;
      const shouldClose = this.ownsAudioContext;
      this.audioContext = null;
      this.ownsAudioContext = false;
      if (shouldClose && ctx.state !== 'closed') {
        await ctx.close().catch(() => {});
      }
    }
  }
}

// ── Standalone Mic Test Pipeline (for AudioVideoSettings.svelte) ────────────

export interface MicTestPipeline {
  /** Analyser measuring the FINAL output level (post-AI-NS + post-AGC) */
  analyser: AnalyserNode;
  /** Current effective engine/status */
  status: NoiseSuppressionStatus;
  /** Toggle hear-yourself loopback cleanly */
  setLoopback(enabled: boolean): void;
  /** Toggle Post-NS AGC live during test */
  setAgcEnabled(enabled: boolean): void;
  /** Toggle raw bypass live for instant A/B comparison */
  setBypass(bypass: boolean): void;
  /** Hot-switch AI engine during test if already in AI mode */
  switchAiEngine(engine: AiNoiseSuppressionEngine): Promise<void>;
  /** Tear down AudioContext, worklet, loopback, and hardware mic tracks */
  stop(): Promise<void>;
}

/**
 * Start a full microphone test running the exact same DSP pipeline used in live calls,
 * including optional hear-yourself loopback and live telemetry for before/after comparison.
 */
export async function createMicTestPipeline(
  settings: MicSettingsLike,
  callbacks?: {
    onTelemetry?: (t: NoiseSuppressionTelemetry) => void;
    onFallback?: (
      from: AiNoiseSuppressionEngine,
      to: AiNoiseSuppressionEngine | 'webrtc',
      reason: string,
    ) => void;
  },
): Promise<MicTestPipeline> {
  const mode = resolveNoiseSuppressionMode(settings);
  const captureOpts = buildMicrophoneCaptureOptions(settings, { exactDevice: true });

  let rawStream: MediaStream;
  try {
    rawStream = await navigator.mediaDevices.getUserMedia({ audio: captureOpts as MediaTrackConstraints });
  } catch {
    // Fallback if selected deviceId is no longer connected
    const relaxed = buildMicrophoneCaptureOptions({ ...settings, inputDeviceId: null });
    rawStream = await navigator.mediaDevices.getUserMedia({ audio: relaxed as MediaTrackConstraints });
  }

  const rawTrack = rawStream.getAudioTracks()[0];
  if (!rawTrack) {
    rawStream.getTracks().forEach((t) => t.stop());
    throw new Error('Mikrofon ses kanalı alınamadı.');
  }

  const ctx = createOptimalAudioContext();
  await safeResumeContext(ctx);

  let processor: AiNoiseSuppressionProcessor | null = null;
  let activeTrack: MediaStreamTrack = rawTrack;
  let status: NoiseSuppressionStatus = {
    requestedMode: mode,
    activeEngine: mode,
    fallbackReason: null,
    sampleRate: ctx.sampleRate,
    resampled: ctx.sampleRate !== TARGET_SAMPLE_RATE,
    agcActive: settings.autoGainControl ?? true,
  };

  if (isAiNoiseSuppressionMode(mode)) {
    const proc = new AiNoiseSuppressionProcessor({
      mode,
      agcEnabled: settings.autoGainControl ?? true,
      onTelemetry: callbacks?.onTelemetry,
      onFallback: callbacks?.onFallback,
    });
    try {
      await proc.init({
        kind: 'audio' as Track.Kind.Audio,
        track: rawTrack,
        audioContext: ctx,
      });
      processor = proc;
      if (proc.processedTrack) {
        activeTrack = proc.processedTrack;
      }
      status = proc.getStatus();
    } catch (err) {
      const reason = err instanceof Error ? err.message : String(err);
      // Graceful fallback to browser WebRTC NS so mic test still works!
      await rawTrack
        .applyConstraints({
          echoCancellation: settings.echoCancellation ?? true,
          noiseSuppression: true,
          autoGainControl: settings.autoGainControl ?? true,
        })
        .catch(() => {});
      status = {
        requestedMode: mode,
        activeEngine: 'webrtc',
        fallbackReason: reason,
        sampleRate: ctx.sampleRate,
        resampled: false,
        agcActive: settings.autoGainControl ?? true,
      };
      callbacks?.onFallback?.(mode, 'webrtc', reason);
    }
  }

  const outputStream = new MediaStream([activeTrack]);
  const meterSource = ctx.createMediaStreamSource(outputStream);
  const analyser = ctx.createAnalyser();
  analyser.fftSize = 512;
  analyser.smoothingTimeConstant = 0.35;
  meterSource.connect(analyser);

  // Optional loopback gain node (muted = 0 by default so speakers don't howl)
  const loopbackGain = ctx.createGain();
  loopbackGain.gain.value = 0;
  let loopbackConnected = false;

  return {
    analyser,
    get status() {
      return processor ? processor.getStatus() : status;
    },
    setLoopback(enabled: boolean) {
      if (enabled && !loopbackConnected) {
        meterSource.connect(loopbackGain);
        loopbackGain.connect(ctx.destination);
        loopbackGain.gain.setTargetAtTime(0.85, ctx.currentTime, 0.02);
        loopbackConnected = true;
      } else if (!enabled && loopbackConnected) {
        loopbackGain.gain.setTargetAtTime(0, ctx.currentTime, 0.02);
        try {
          meterSource.disconnect(loopbackGain);
          loopbackGain.disconnect();
        } catch {
          // Ignore
        }
        loopbackConnected = false;
      }
    },
    setAgcEnabled(enabled: boolean) {
      processor?.updateConfig({ agcEnabled: enabled });
    },
    setBypass(bypass: boolean) {
      processor?.updateConfig({ bypass });
    },
    async switchAiEngine(engine: AiNoiseSuppressionEngine) {
      if (processor) {
        await processor.switchEngine(engine);
      }
    },
    async stop() {
      if (loopbackConnected) {
        try {
          meterSource.disconnect(loopbackGain);
          loopbackGain.disconnect();
        } catch {
          // Ignore
        }
        loopbackConnected = false;
      }
      try {
        meterSource.disconnect();
      } catch {
        // Ignore
      }
      if (processor) {
        await processor.destroy();
        processor = null;
      }
      rawStream.getTracks().forEach((t) => {
        try {
          t.stop();
        } catch {
          // Ignore
        }
      });
      if (ctx.state !== 'closed') {
        await ctx.close().catch(() => {});
      }
    },
  };
}
