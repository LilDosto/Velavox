/**
 * LD Chat — Unified Real-Time AI Noise Suppression AudioWorkletProcessor
 *
 * Signal Pipeline (strictly enforces the 3 audio engineering rules):
 *   1. Input track already has Hardware/WebRTC AEC enabled, and WebRTC NS/AGC disabled.
 *   2. Sample-rate handling:
 *        - Fast path at 48 kHz: direct 480-sample (10 ms) FIFO ring buffer.
 *        - Non-48 kHz (e.g. 44.1 kHz / 96 kHz): stateful linear resampler -> 48 kHz -> 480-sample frames -> resample back.
 *   3. AI Noise Suppression (48 kHz mono, 480 samples/frame):
 *        - 'deepfilternet3': DeepFilterNet3 WASM (df_bg.wasm + deepfilter3_model.tar.gz)
 *        - 'rnnoise':        RNNoise WASM (rnnoise_simd.wasm / rnnoise.wasm)
 *   4. Post-NS Software AGC + Soft-Knee Limiter (strictly AFTER AI NS, never before!).
 *
 * Zero external imports, zero CDN calls, zero eval/Function — 100% offline Tauri WebView2 safe.
 */

const AI_SAMPLE_RATE = 48000;
const AI_FRAME_SIZE = 480;
const RNNOISE_SCALE = 32767.0;
const RNNOISE_INV_SCALE = 1.0 / 32767.0;

// ── UTF-8 decoder fallback (AudioWorkletGlobalScope may omit TextDecoder) ───

function decodeUtf8(bytes) {
  if (typeof TextDecoder !== 'undefined') {
    try {
      return new TextDecoder('utf-8', { ignoreBOM: true, fatal: false }).decode(bytes);
    } catch {
      // Fall through to manual decoder
    }
  }
  let out = '';
  let i = 0;
  const len = bytes.length;
  while (i < len) {
    const b0 = bytes[i++];
    if (b0 < 0x80) {
      out += String.fromCharCode(b0);
    } else if ((b0 & 0xe0) === 0xc0 && i < len) {
      const b1 = bytes[i++] & 0x3f;
      out += String.fromCharCode(((b0 & 0x1f) << 6) | b1);
    } else if ((b0 & 0xf0) === 0xe0 && i + 1 < len) {
      const b1 = bytes[i++] & 0x3f;
      const b2 = bytes[i++] & 0x3f;
      out += String.fromCharCode(((b0 & 0x0f) << 12) | (b1 << 6) | b2);
    } else if ((b0 & 0xf8) === 0xf0 && i + 2 < len) {
      const b1 = bytes[i++] & 0x3f;
      const b2 = bytes[i++] & 0x3f;
      const b3 = bytes[i++] & 0x3f;
      const cp = (((b0 & 0x07) << 18) | (b1 << 12) | (b2 << 6) | b3) - 0x10000;
      out += String.fromCharCode(0xd800 | (cp >> 10), 0xdc00 | (cp & 0x3ff));
    }
  }
  return out;
}

// ── Seeded PRNG crypto shim for Rust getrandom inside AudioWorklet ──────────

function createWorkletCryptoShim(seedBytes) {
  let s0 = 0x9e3779b9;
  let s1 = 0x85ebca6b;
  let s2 = 0xc2b2ae35;
  let s3 = 0x27d4eb2f;
  if (seedBytes && seedBytes.length >= 16) {
    const view = new DataView(seedBytes.buffer, seedBytes.byteOffset, seedBytes.byteLength);
    s0 = (view.getUint32(0, true) ^ s0) >>> 0;
    s1 = (view.getUint32(4, true) ^ s1) >>> 0;
    s2 = (view.getUint32(8, true) ^ s2) >>> 0;
    s3 = (view.getUint32(12, true) ^ s3) >>> 0;
  } else {
    s0 = ((Math.random() * 0xffffffff) >>> 0) ^ s0;
    s1 = ((Math.random() * 0xffffffff) >>> 0) ^ s1;
  }
  const nextU32 = () => {
    const t = s1 << 9;
    let r = (s1 * 5) | 0;
    r = ((r << 7) | (r >>> 25)) * 9;
    s2 ^= s0;
    s3 ^= s1;
    s1 ^= s2;
    s0 ^= s3;
    s2 ^= t;
    s3 = (s3 << 11) | (s3 >>> 21);
    return r >>> 0;
  };
  return {
    getRandomValues(typedArray) {
      if (!typedArray || !typedArray.buffer) return typedArray;
      const u8 = new Uint8Array(typedArray.buffer, typedArray.byteOffset, typedArray.byteLength);
      let i = 0;
      while (i < u8.length) {
        const rnd = nextU32();
        u8[i++] = rnd & 0xff;
        if (i < u8.length) u8[i++] = (rnd >>> 8) & 0xff;
        if (i < u8.length) u8[i++] = (rnd >>> 16) & 0xff;
        if (i < u8.length) u8[i++] = (rnd >>> 24) & 0xff;
      }
      return typedArray;
    },
  };
}

// ── Float32 FIFO Ring Buffer ────────────────────────────────────────────────

class Float32RingBuffer {
  constructor(capacity) {
    this.buf = new Float32Array(capacity);
    this.capacity = capacity;
    this.readIdx = 0;
    this.writeIdx = 0;
    this.length = 0;
  }

  clear() {
    this.readIdx = 0;
    this.writeIdx = 0;
    this.length = 0;
  }

  pushSample(v) {
    if (this.length >= this.capacity) {
      // Drop oldest sample on overflow to keep latency bounded
      this.readIdx = (this.readIdx + 1) % this.capacity;
      this.length--;
    }
    this.buf[this.writeIdx] = v;
    this.writeIdx = (this.writeIdx + 1) % this.capacity;
    this.length++;
  }

  pushArray(arr, count = arr.length) {
    for (let i = 0; i < count; i++) {
      this.pushSample(arr[i]);
    }
  }

  pushZeros(count) {
    for (let i = 0; i < count; i++) {
      this.pushSample(0);
    }
  }

  popSample() {
    if (this.length === 0) return 0;
    const v = this.buf[this.readIdx];
    this.readIdx = (this.readIdx + 1) % this.capacity;
    this.length--;
    return v;
  }

  peekSample() {
    if (this.length === 0) return 0;
    return this.buf[this.readIdx];
  }

  popInto(dest, count = dest.length) {
    const n = Math.min(count, this.length);
    for (let i = 0; i < n; i++) {
      dest[i] = this.buf[this.readIdx];
      this.readIdx = (this.readIdx + 1) % this.capacity;
    }
    this.length -= n;
    for (let i = n; i < count; i++) {
      dest[i] = 0;
    }
    return n;
  }
}

// ── DeepFilterNet3 WASM Runner (isolated per processor instance) ────────────

class DeepFilterNet3Runner {
  constructor() {
    this.wasm = null;
    this.statePtr = 0;
    this.frameSize = AI_FRAME_SIZE;
    this._getF32 = null;
    this._takeObject = null;
    this._releaseClosure = null;
  }

  static async create(wasmBytes, modelBytes, attenLimDb, postFilterBeta, entropySeed) {
    const runner = new DeepFilterNet3Runner();

    // Isolated wasm-bindgen heap per instance (clean GC on destroy)
    const heap = new Array(128).fill(undefined);
    heap.push(undefined, null, true, false);
    let heapNext = heap.length;

    const getObject = (idx) => heap[idx];
    const dropObject = (idx) => {
      if (idx < 132) return;
      heap[idx] = heapNext;
      heapNext = idx;
    };
    const takeObject = (idx) => {
      const ret = getObject(idx);
      dropObject(idx);
      return ret;
    };
    const addHeapObject = (obj) => {
      if (heapNext === heap.length) heap.push(heap.length + 1);
      const idx = heapNext;
      heapNext = heap[idx];
      heap[idx] = obj;
      return idx;
    };

    let wasm = null;
    let cachedU8 = null;
    let cachedF32 = null;
    const getU8 = () => {
      if (cachedU8 === null || cachedU8.byteLength === 0) {
        cachedU8 = new Uint8Array(wasm.memory.buffer);
      }
      return cachedU8;
    };
    const getF32 = () => {
      if (cachedF32 === null || cachedF32.byteLength === 0) {
        cachedF32 = new Float32Array(wasm.memory.buffer);
      }
      return cachedF32;
    };
    const getStr = (ptr, len) => {
      const p = ptr >>> 0;
      return decodeUtf8(getU8().subarray(p, p + len));
    };

    const handleError = (fn, args) => {
      try {
        return fn.apply(null, args);
      } catch (err) {
        wasm.__wbindgen_exn_store(addHeapObject(err));
      }
    };

    const cryptoShim = createWorkletCryptoShim(entropySeed);
    const workletGlobal = { crypto: cryptoShim };
    workletGlobal.self = workletGlobal;
    workletGlobal.globalThis = workletGlobal;

    const imports = {
      wbg: {
        __wbindgen_object_drop_ref(arg0) {
          takeObject(arg0);
        },
        __wbg_crypto_566d7465cdbb6b7a(arg0) {
          const obj = getObject(arg0);
          return addHeapObject((obj && obj.crypto) || cryptoShim);
        },
        __wbindgen_is_object(arg0) {
          const val = getObject(arg0);
          return typeof val === 'object' && val !== null;
        },
        __wbg_process_dc09a8c7d59982f6(arg0) {
          const obj = getObject(arg0);
          return addHeapObject(obj ? obj.process : undefined);
        },
        __wbg_versions_d98c6400c6ca2bd8(arg0) {
          const obj = getObject(arg0);
          return addHeapObject(obj ? obj.versions : undefined);
        },
        __wbg_node_caaf83d002149bd5(arg0) {
          const obj = getObject(arg0);
          return addHeapObject(obj ? obj.node : undefined);
        },
        __wbindgen_is_string(arg0) {
          return typeof getObject(arg0) === 'string';
        },
        __wbg_require_94a9da52636aacbf() {
          return handleError(() => {
            throw new Error('require unavailable in AudioWorklet');
          }, arguments);
        },
        __wbindgen_is_function(arg0) {
          return typeof getObject(arg0) === 'function';
        },
        __wbindgen_string_new(arg0, arg1) {
          return addHeapObject(getStr(arg0, arg1));
        },
        __wbg_msCrypto_0b84745e9245cdf6() {
          return addHeapObject(undefined);
        },
        __wbg_randomFillSync_290977693942bf03() {
          return handleError((arg0, arg1) => {
            cryptoShim.getRandomValues(takeObject(arg1));
          }, arguments);
        },
        __wbg_getRandomValues_260cc23a41afad9a() {
          return handleError((arg0, arg1) => {
            const target = getObject(arg0);
            if (target && typeof target.getRandomValues === 'function') {
              target.getRandomValues(getObject(arg1));
            } else {
              cryptoShim.getRandomValues(getObject(arg1));
            }
          }, arguments);
        },
        // Avoid new Function / eval — getrandom only calls `new Function("return this")`
        __wbg_newnoargs_e258087cd0daa0ea() {
          return addHeapObject(() => workletGlobal);
        },
        __wbg_new_63b92bc8671ed464(arg0) {
          return addHeapObject(new Uint8Array(getObject(arg0)));
        },
        __wbg_new_9efabd6b6d2ce46d(arg0) {
          return addHeapObject(new Float32Array(getObject(arg0)));
        },
        __wbg_buffer_12d079cc21e14bdb(arg0) {
          return addHeapObject(getObject(arg0).buffer);
        },
        __wbg_newwithbyteoffsetandlength_aa4a17c33a06e5cb(arg0, arg1, arg2) {
          return addHeapObject(new Uint8Array(getObject(arg0), arg1 >>> 0, arg2 >>> 0));
        },
        __wbg_newwithlength_e9b4878cebadb3d3(arg0) {
          return addHeapObject(new Uint8Array(arg0 >>> 0));
        },
        __wbg_set_a47bac70306a19a7(arg0, arg1, arg2) {
          getObject(arg0).set(getObject(arg1), arg2 >>> 0);
        },
        __wbg_subarray_a1f73cd4b5b42fe1(arg0, arg1, arg2) {
          return addHeapObject(getObject(arg0).subarray(arg1 >>> 0, arg2 >>> 0));
        },
        __wbg_newwithbyteoffsetandlength_4a659d079a1650e0(arg0, arg1, arg2) {
          return addHeapObject(new Float32Array(getObject(arg0), arg1 >>> 0, arg2 >>> 0));
        },
        __wbg_self_ce0dbfc45cf2f5be() {
          return handleError(() => addHeapObject(workletGlobal), arguments);
        },
        __wbg_window_c6fb939a7f436783() {
          return handleError(() => addHeapObject(workletGlobal), arguments);
        },
        __wbg_globalThis_d1e6af4856ba331b() {
          return handleError(() => addHeapObject(workletGlobal), arguments);
        },
        __wbg_global_207b558942527489() {
          return handleError(() => addHeapObject(workletGlobal), arguments);
        },
        __wbindgen_is_undefined(arg0) {
          return getObject(arg0) === undefined;
        },
        __wbg_call_27c0f87801dedf93() {
          return handleError((arg0, arg1) => addHeapObject(getObject(arg0).call(getObject(arg1))), arguments);
        },
        __wbindgen_object_clone_ref(arg0) {
          return addHeapObject(getObject(arg0));
        },
        __wbg_call_b3ca7c6051f9bec1() {
          return handleError(
            (arg0, arg1, arg2) => addHeapObject(getObject(arg0).call(getObject(arg1), getObject(arg2))),
            arguments
          );
        },
        __wbindgen_memory() {
          return addHeapObject(wasm.memory);
        },
        __wbindgen_throw(arg0, arg1) {
          throw new Error(getStr(arg0, arg1));
        },
      },
    };

    // Async off-thread compilation (avoids V8 sync-compile limits & audio thread stalls)
    const instantiated = await WebAssembly.instantiate(wasmBytes, imports);
    const instance = instantiated instanceof WebAssembly.Instance ? instantiated : instantiated.instance;
    wasm = instance.exports;
    runner.wasm = wasm;
    runner._getF32 = getF32;
    runner._takeObject = takeObject;
    runner._releaseClosure = () => {
      wasm = null;
      cachedU8 = null;
      cachedF32 = null;
      heap.length = 0;
    };

    const modelU8 = modelBytes instanceof Uint8Array ? modelBytes : new Uint8Array(modelBytes);
    const modelPtr = runner.wasm.__wbindgen_malloc(modelU8.length, 1) >>> 0;
    getU8().set(modelU8, modelPtr);
    const atten = typeof attenLimDb === 'number' ? attenLimDb : 100.0;
    runner.statePtr = runner.wasm.df_create(modelPtr, modelU8.length, atten) >>> 0;
    if (!runner.statePtr) {
      runner.destroy();
      throw new Error('DeepFilterNet3 df_create returned null state');
    }
    runner.frameSize = runner.wasm.df_get_frame_length(runner.statePtr) >>> 0;
    if (typeof postFilterBeta === 'number' && postFilterBeta > 0) {
      runner.wasm.df_set_post_filter_beta(runner.statePtr, postFilterBeta);
    }
    return runner;
  }

  setAttenLim(db) {
    if (this.wasm && this.statePtr) {
      this.wasm.df_set_atten_lim(this.statePtr, db);
    }
  }

  setPostFilterBeta(beta) {
    if (this.wasm && this.statePtr) {
      this.wasm.df_set_post_filter_beta(this.statePtr, beta);
    }
  }

  processFrame(inFrame, outFrame) {
    const ptr = this.wasm.__wbindgen_malloc(inFrame.length * 4, 4) >>> 0;
    this._getF32().set(inFrame, ptr >>> 2);
    const retIdx = this.wasm.df_process_frame(this.statePtr, ptr, inFrame.length);
    const result = this._takeObject(retIdx);
    if (result && result.length >= outFrame.length) {
      outFrame.set(result.subarray(0, outFrame.length));
    } else {
      outFrame.set(inFrame);
    }
    return -1; // DeepFilterNet3 doesn't return explicit VAD prob
  }

  destroy() {
    // Drop references so V8 reclaims the isolated WASM instance + linear memory cleanly
    // (Note: libDF wasm df_create returns TractState*, not DFState*, so do not call __wbg_dfstate_free)
    this.statePtr = 0;
    this.wasm = null;
    this._getF32 = null;
    this._takeObject = null;
    if (this._releaseClosure) {
      this._releaseClosure();
      this._releaseClosure = null;
    }
  }
}

// ── RNNoise WASM Runner (zero-bloat direct instantiation) ───────────────────

class RnnoiseRunner {
  constructor() {
    this.exports = null;
    this.memory = null;
    this.frameSize = AI_FRAME_SIZE;
    this.statePtr = 0;
    this.inPtr = 0;
    this.outPtr = 0;
  }

  static async create(wasmBytes) {
    const runner = new RnnoiseRunner();
    let mem = null;
    const imports = {
      env: {
        emscripten_memcpy_big(dest, src, num) {
          const d = dest >>> 0;
          const s = src >>> 0;
          const n = num >>> 0;
          new Uint8Array(mem.buffer).copyWithin(d, s, s + n);
        },
        emscripten_resize_heap(requestedSize) {
          const req = requestedSize >>> 0;
          const cur = mem.buffer.byteLength;
          const pages = Math.ceil((req - cur) / 65536);
          if (pages <= 0) return 1;
          try {
            mem.grow(pages);
            return 1;
          } catch {
            return 0;
          }
        },
        __assert_fail() {
          throw new Error('RNNoise WASM assertion failed');
        },
      },
    };

    const instantiated = await WebAssembly.instantiate(wasmBytes, imports);
    const instance = instantiated instanceof WebAssembly.Instance ? instantiated : instantiated.instance;
    runner.exports = instance.exports;
    mem = runner.exports.memory;
    runner.memory = mem;

    if (typeof runner.exports.__wasm_call_ctors === 'function') {
      runner.exports.__wasm_call_ctors();
    }

    runner.frameSize = runner.exports.rnnoise_get_frame_size() >>> 0;
    runner.statePtr = runner.exports.rnnoise_create(0) >>> 0;
    runner.inPtr = runner.exports.malloc(runner.frameSize * 4) >>> 0;
    runner.outPtr = runner.exports.malloc(runner.frameSize * 4) >>> 0;

    if (!runner.statePtr || !runner.inPtr || !runner.outPtr) {
      runner.destroy();
      throw new Error('RNNoise allocation failed');
    }
    return runner;
  }

  processFrame(inFrame, outFrame) {
    const f32 = new Float32Array(this.memory.buffer);
    const inOff = this.inPtr >>> 2;
    const outOff = this.outPtr >>> 2;
    const n = this.frameSize;

    for (let i = 0; i < n; i++) {
      f32[inOff + i] = inFrame[i] * RNNOISE_SCALE;
    }
    const vadProb = this.exports.rnnoise_process_frame(this.statePtr, this.outPtr, this.inPtr);
    const f32Out = new Float32Array(this.memory.buffer);
    for (let i = 0; i < n; i++) {
      outFrame[i] = f32Out[outOff + i] * RNNOISE_INV_SCALE;
    }
    return vadProb;
  }

  destroy() {
    if (!this.exports) return;
    try {
      if (this.statePtr) this.exports.rnnoise_destroy(this.statePtr);
      if (this.inPtr) this.exports.free(this.inPtr);
      if (this.outPtr) this.exports.free(this.outPtr);
    } catch {
      // Ignore cleanup errors
    }
    this.statePtr = 0;
    this.inPtr = 0;
    this.outPtr = 0;
    this.exports = null;
    this.memory = null;
  }
}

// ── Post-NS Software AGC + Soft-Knee Limiter ────────────────────────────────
// Strictly runs AFTER AI Noise Suppression so background noise is never amplified.

class PostNsAgc {
  constructor() {
    this.gain = 1.0;
    this.prevGain = 1.0;
    this.targetRms = 0.14; // ~ -17 dBFS natural voice loudness
    this.minGain = 0.25;   // -12 dB max attenuation
    this.maxGain = 4.2;    // +12.5 dB max boost
    this.speechGateRms = 0.008; // ~ -42 dBFS floor (do not pump silence)
    this.attackAlpha = 0.25;    // Fast gain reduction on sudden loud peaks
    this.releaseAlpha = 0.04;   // Smooth gain recovery on quiet speech
    this.idleDecay = 0.004;     // Slowly return toward 1.0 during long silence
  }

  reset() {
    this.gain = 1.0;
    this.prevGain = 1.0;
  }

  processFrame(frame, vadProb) {
    let sumSq = 0;
    const n = frame.length;
    for (let i = 0; i < n; i++) {
      const s = frame[i];
      sumSq += s * s;
    }
    const rms = Math.sqrt(sumSq / n);

    const isSpeech = vadProb >= 0 ? (vadProb > 0.35 && rms > 0.006) || rms > 0.018 : rms > this.speechGateRms;

    if (isSpeech && rms > 1e-6) {
      let desired = this.targetRms / rms;
      if (desired < this.minGain) desired = this.minGain;
      if (desired > this.maxGain) desired = this.maxGain;
      const alpha = desired < this.gain ? this.attackAlpha : this.releaseAlpha;
      this.gain += alpha * (desired - this.gain);
    } else {
      // Gently drift back toward unity gain during silence so noise floor isn't boosted
      this.gain += this.idleDecay * (1.0 - this.gain);
    }

    const startGain = this.prevGain;
    const deltaGain = (this.gain - startGain) / n;
    this.prevGain = this.gain;

    // Apply smoothly ramped gain + soft-knee tanh limiter at 0.85 (-1.4 dBFS)
    for (let i = 0; i < n; i++) {
      const g = startGain + deltaGain * i;
      let y = frame[i] * g;
      if (!Number.isFinite(y)) {
        y = 0;
      } else if (y > 0.85) {
        y = 0.85 + 0.14 * Math.tanh((y - 0.85) / 0.14);
      } else if (y < -0.85) {
        y = -0.85 - 0.14 * Math.tanh((-y - 0.85) / 0.14);
      }
      frame[i] = y;
    }
    return this.gain;
  }
}

// ── Main AudioWorkletProcessor ──────────────────────────────────────────────

class AiNoiseSuppressorProcessor extends AudioWorkletProcessor {
  constructor(options) {
    super();

    const opts = (options && options.processorOptions) || {};
    this.engineName = opts.engine || 'deepfilternet3';
    this.agcEnabled = opts.agcEnabled !== false;
    this.bypass = Boolean(opts.bypass);
    this.destroyed = false;
    this.ready = false;
    this.faulted = false;
    this.initSeq = 0;

    this.runner = null;
    this.agc = new PostNsAgc();

    // Sample-rate & resampling setup (AudioWorklet global `sampleRate`)
    this.ctxSampleRate = typeof sampleRate === 'number' && sampleRate > 0 ? sampleRate : AI_SAMPLE_RATE;
    this.needsResample = this.ctxSampleRate !== AI_SAMPLE_RATE;
    this.inRatio = this.ctxSampleRate / AI_SAMPLE_RATE;
    this.outRatio = AI_SAMPLE_RATE / this.ctxSampleRate;
    this.inPhase = 0;
    this.outPhase = 0;
    this.prevInSample = 0;
    this.prevOutSample = 0;

    // Ring buffers (48 kHz domain)
    this.inQueue = new Float32RingBuffer(8192);
    this.outQueue = new Float32RingBuffer(8192);
    this.aiInFrame = new Float32Array(AI_FRAME_SIZE);
    this.aiOutFrame = new Float32Array(AI_FRAME_SIZE);
    this.scratchOut = new Float32Array(128);

    // Pre-prime output ring buffer so 128-sample WebAudio quanta never underrun 480-sample AI frames
    this._primeOutputBuffer();

    // Telemetry accumulators (emitted every ~12 frames / 120ms)
    this.frameCounter = 0;
    this.procTimeAccMs = 0;
    this.inRmsAcc = 0;
    this.outRmsAcc = 0;
    this.lastVadProb = -1;

    this.port.onmessage = (event) => this._handleMessage(event.data);

    // Initialize asynchronously if WASM bytes were passed via processorOptions
    if (opts.wasmBytes) {
      void this._initEngine(opts);
    }
  }

  _primeOutputBuffer() {
    this.inQueue.clear();
    this.outQueue.clear();
    this.inPhase = 0;
    this.outPhase = 0;
    this.prevInSample = 0;
    this.prevOutSample = 0;
    const primeSamples = this.needsResample
      ? Math.ceil(AI_FRAME_SIZE + this.outRatio * 256)
      : AI_FRAME_SIZE;
    this.outQueue.pushZeros(primeSamples);
  }

  async _initEngine(cfg) {
    const mySeq = ++this.initSeq;
    const targetEngine = cfg.engine || 'deepfilternet3';
    this.ready = false;

    try {
      let nextRunner;
      if (targetEngine === 'deepfilternet3') {
        if (!cfg.wasmBytes || !cfg.modelBytes) {
          throw new Error('DeepFilterNet3 requires both wasmBytes and modelBytes');
        }
        nextRunner = await DeepFilterNet3Runner.create(
          cfg.wasmBytes,
          cfg.modelBytes,
          cfg.attenLimDb ?? 100.0,
          cfg.postFilterBeta ?? 0.02,
          cfg.entropySeed
        );
      } else if (targetEngine === 'rnnoise') {
        if (!cfg.wasmBytes) {
          throw new Error('RNNoise requires wasmBytes');
        }
        nextRunner = await RnnoiseRunner.create(cfg.wasmBytes);
      } else {
        throw new Error(`Unknown AI NS engine: ${targetEngine}`);
      }

      // Discard stale runner if destroy() or a newer init arrived while compiling
      if (this.destroyed || mySeq !== this.initSeq) {
        nextRunner.destroy();
        return;
      }

      if (this.runner) {
        this.runner.destroy();
      }
      this.runner = nextRunner;
      this.engineName = targetEngine;
      this.agc.reset();
      this._primeOutputBuffer();
      this.ready = true;
      this.faulted = false;

      this.port.postMessage({
        type: 'ready',
        engine: this.engineName,
        frameSize: this.runner.frameSize,
        sampleRate: this.ctxSampleRate,
        resampled: this.needsResample,
      });
    } catch (err) {
      if (this.destroyed || mySeq !== this.initSeq) {
        return;
      }
      this.ready = false;
      this.faulted = true;
      this.port.postMessage({
        type: 'error',
        engine: targetEngine,
        message: err instanceof Error ? err.message : String(err),
      });
    }
  }

  _handleMessage(msg) {
    if (!msg || typeof msg !== 'object') return;
    if (msg.type === 'destroy') {
      this.initSeq++;
      this.destroyed = true;
      this.ready = false;
      if (this.runner) {
        this.runner.destroy();
        this.runner = null;
      }
      return;
    }
    if (msg.type === 'init') {
      void this._initEngine(msg);
      return;
    }
    if (msg.type === 'config') {
      if (typeof msg.agcEnabled === 'boolean') {
        this.agcEnabled = msg.agcEnabled;
        if (!this.agcEnabled) this.agc.reset();
      }
      if (typeof msg.bypass === 'boolean') {
        if (this.bypass !== msg.bypass) {
          this.bypass = msg.bypass;
          this._primeOutputBuffer();
        }
      }
      if (typeof msg.attenLimDb === 'number' && this.runner && typeof this.runner.setAttenLim === 'function') {
        this.runner.setAttenLim(msg.attenLimDb);
      }
      if (typeof msg.postFilterBeta === 'number' && this.runner && typeof this.runner.setPostFilterBeta === 'function') {
        this.runner.setPostFilterBeta(msg.postFilterBeta);
      }
    }
  }

  _pushInputResampled(inputChannel) {
    const len = inputChannel.length;
    if (!this.needsResample) {
      this.inQueue.pushArray(inputChannel, len);
      return;
    }
    // Linear interpolation from ctxSampleRate -> 48000 Hz with cross-quantum phase continuity.
    // Virtual sample index 0 is prevInSample, indices 1..len are inputChannel[0..len-1].
    let pos = this.inPhase;
    const step = this.inRatio;
    while (pos < len) {
      const idx = Math.floor(pos);
      const frac = pos - idx;
      const s0 = idx === 0 ? this.prevInSample : inputChannel[idx - 1];
      const s1 = inputChannel[idx];
      this.inQueue.pushSample(s0 + (s1 - s0) * frac);
      pos += step;
    }
    this.inPhase = pos - len;
    this.prevInSample = inputChannel[len - 1];
  }

  _popOutputResampled(dest, count) {
    if (!this.needsResample) {
      this.outQueue.popInto(dest, count);
      return;
    }
    // Linear interpolation from 48000 Hz -> ctxSampleRate.
    // `outPhase` is a fractional read cursor: it may legitimately exceed 1 after
    // advancing by `step` (e.g. 1.088 at 44.1 kHz), but it must never *survive*
    // an underrun as a stale large value — that made the next loop drain and
    // swallow the freshly arriving frames (silence after any dropout). The
    // cursor is therefore wrapped into [0, 1) and reset on every underrun.
    const step = this.outRatio;
    for (let i = 0; i < count; i++) {
      while (this.outPhase >= 1.0) {
        if (this.outQueue.length === 0) {
          // Underrun: drop the accumulated fractional phase instead of letting
          // it grow unbounded; the held sample fades out for continuity.
          this.outPhase = 0;
          break;
        }
        this.prevOutSample = this.outQueue.popSample();
        this.outPhase -= 1.0;
      }
      if (!(this.outPhase >= 0) || !(this.outPhase < 1.0)) {
        this.outPhase = 0;
      }
      if (this.outQueue.length === 0) {
        // No frame available: reset the fractional cursor so the next incoming
        // frame starts at interpolation phase 0, and fade the held sample out.
        this.outPhase = 0;
        dest[i] = this.prevOutSample;
        this.prevOutSample *= 0.5;
        continue;
      }
      const nextSample = this.outQueue.peekSample();
      dest[i] = this.prevOutSample + (nextSample - this.prevOutSample) * this.outPhase;
      this.outPhase += step;
    }
    if (!Number.isFinite(this.outPhase) || this.outPhase < 0) {
      this.outPhase = 0;
    }
    // Normalise the read cursor so the stored phase is always in [0, 1), even
    // when the last sample advanced it past 1 (44.1 kHz) or the queue ran dry.
    while (this.outPhase >= 1.0 && this.outQueue.length > 0) {
      this.prevOutSample = this.outQueue.popSample();
      this.outPhase -= 1.0;
    }
    if (!(this.outPhase >= 0) || !(this.outPhase < 1.0)) {
      this.outPhase = 0;
    }
  }

  _runAiFrames() {
    while (this.inQueue.length >= AI_FRAME_SIZE) {
      this.inQueue.popInto(this.aiInFrame, AI_FRAME_SIZE);

      // Measure raw input RMS for telemetry
      let inSumSq = 0;
      for (let i = 0; i < AI_FRAME_SIZE; i++) {
        const v = this.aiInFrame[i];
        inSumSq += v * v;
      }
      const inRms = Math.sqrt(inSumSq / AI_FRAME_SIZE);

      const t0 = typeof performance !== 'undefined' ? performance.now() : 0;
      let vadProb = -1;
      try {
        vadProb = this.runner.processFrame(this.aiInFrame, this.aiOutFrame);
      } catch (err) {
        this.faulted = true;
        this.ready = false;
        this.aiOutFrame.set(this.aiInFrame);
        this.port.postMessage({
          type: 'error',
          engine: this.engineName,
          message: err instanceof Error ? err.message : String(err),
        });
      }
      const t1 = typeof performance !== 'undefined' ? performance.now() : 0;

      // Stage 2: Post-NS Software AGC + Soft Limiter (strictly AFTER AI NS!)
      if (this.agcEnabled && !this.faulted) {
        this.agc.processFrame(this.aiOutFrame, vadProb);
      } else {
        // Still sanitize and soft-clip even when AGC is disabled
        for (let i = 0; i < AI_FRAME_SIZE; i++) {
          let y = this.aiOutFrame[i];
          if (!Number.isFinite(y)) y = 0;
          else if (y > 1) y = 1;
          else if (y < -1) y = -1;
          this.aiOutFrame[i] = y;
        }
      }

      let outSumSq = 0;
      for (let i = 0; i < AI_FRAME_SIZE; i++) {
        const v = this.aiOutFrame[i];
        outSumSq += v * v;
      }
      const outRms = Math.sqrt(outSumSq / AI_FRAME_SIZE);

      this.outQueue.pushArray(this.aiOutFrame, AI_FRAME_SIZE);

      this.frameCounter++;
      this.procTimeAccMs += Math.max(0, t1 - t0);
      this.inRmsAcc += inRms;
      this.outRmsAcc += outRms;
      this.lastVadProb = vadProb;

      if (this.frameCounter >= 12) {
        const inv = 1 / this.frameCounter;
        this.port.postMessage({
          type: 'telemetry',
          engine: this.engineName,
          sampleRate: this.ctxSampleRate,
          resampled: this.needsResample,
          avgFrameMs: this.procTimeAccMs * inv,
          inputRms: this.inRmsAcc * inv,
          outputRms: this.outRmsAcc * inv,
          gainDb: 20 * Math.log10(Math.max(0.01, this.agcEnabled ? this.agc.gain : 1.0)),
          vadProb: this.lastVadProb,
        });
        this.frameCounter = 0;
        this.procTimeAccMs = 0;
        this.inRmsAcc = 0;
        this.outRmsAcc = 0;
      }
    }
  }

  process(inputs, outputs) {
    if (this.destroyed) {
      return false;
    }

    const input = inputs[0];
    const output = outputs[0];
    if (!output || output.length === 0) {
      return true;
    }

    if (!input || input.length === 0 || !input[0] || input[0].length === 0) {
      for (let ch = 0; ch < output.length; ch++) {
        output[ch].fill(0);
      }
      // Reset the stateful resampler across silence so a stale fractional phase
      // or an old FIFO tail can never bleed into the next active quantum.
      this.inQueue.clear();
      this.outQueue.clear();
      this.inPhase = 0;
      this.outPhase = 0;
      this.prevInSample = 0;
      this.prevOutSample = 0;
      return true;
    }

    const inCh = input[0];
    const frames = inCh.length;

    // Passthrough while initializing, bypassed, or faulted — microphone audio NEVER breaks!
    if (!this.ready || this.bypass || this.faulted || !this.runner) {
      for (let ch = 0; ch < output.length; ch++) {
        output[ch].set(inCh);
      }
      return true;
    }

    if (this.scratchOut.length !== frames) {
      this.scratchOut = new Float32Array(frames);
    }

    this._pushInputResampled(inCh);
    this._runAiFrames();
    this._popOutputResampled(this.scratchOut, frames);

    // Output denoised mono cleanly to all output channels
    for (let ch = 0; ch < output.length; ch++) {
      output[ch].set(this.scratchOut);
    }

    return true;
  }
}

registerProcessor('ld-ai-noise-suppressor', AiNoiseSuppressorProcessor);
