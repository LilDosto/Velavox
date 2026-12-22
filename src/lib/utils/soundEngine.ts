/**
 * Velavox — soft, warm UI / voice-channel sound engine.
 *
 * One lazily created AudioContext feeds a single persistent master bus:
 *
 *   osc sine → note gain (envelope) ─┐
 *   osc triangle → harmonic gain ────┴→ lowpass Biquad → master gain → destination
 *
 * Only sine + a whisper of triangle is used — square/sawtooth are never created,
 * so nothing can turn into an old-school harsh beep.
 *
 * WebView2 keeps an AudioContext `suspended` until a real user gesture arrives, and
 * its `resume()` promise can stay pending forever. So every play awaits `resume()`
 * with a short deadline, logs the outcome, and falls back to a synthesized PCM WAV
 * played through an `<audio>` element when Web Audio cannot run.
 */

export type SoundEvent =
  | 'join'
  | 'leave'
  | 'userLeave'
  | 'userMoved'
  | 'mute'
  | 'unmute'
  | 'deafen'
  | 'undeafen'
  | 'message'
  | 'call_ring'
  | 'outgoing_ring'
  | 'streamStart'
  | 'streamStop';

export interface PlaySoundOptions {
  /** Relative level on top of the master volume (1 = event default). */
  volume?: number;
  /** Output device id for this cue; defaults to the module-level sink. */
  sinkId?: string | null;
}

const ENABLED_KEY = 'ldchat_sfx_enabled';
const VOLUME_KEY = 'ldchat_sfx_volume';

const DEFAULT_VOLUME = 0.35;
const MAX_VOLUME = 1;
const ATTACK = 0.006; // 6 ms
const LOWPASS_HZ = 2400;
const HARMONIC = 0.15; // triangle level relative to the sine fundamental (≤ 0.18)
/** Exponential ramps may never touch 0; 0.0001 is the audible-free floor. */
const FLOOR = 0.0001;
/** Scheduling slack after `resume()`, seconds. */
const START_PAD = 0.006;
/** WebView2 can leave `resume()` pending forever — never wait longer than this. */
const RESUME_TIMEOUT_MS = 500;

interface Note {
  /** Fundamental in Hz. */
  f: number;
  /** Offset from the start of the event, seconds. */
  at: number;
  /** Decay length, seconds. */
  dur: number;
  /** Optional glide target for a pitch-bend note. */
  glideTo?: number;
  /** Level relative to the event level. */
  level?: number;
}

interface EventDesign {
  level: number;
  notes: Note[];
}

/**
 * Every cue is 60–160 ms long, tuned to a warm D-major pentatonic-ish palette so
 * nothing clashes when two events land together (join + message, etc.).
 */
const EVENTS: Record<SoundEvent, EventDesign> = {
  // D5 → A5, warm rising fifth (70 ms apart, 160 ms total)
  join: { level: 0.95, notes: [{ f: 587.33, at: 0, dur: 0.07 }, { f: 880.0, at: 0.07, dur: 0.09 }] },
  // A4 → D4, soft falling fourth (150 ms total)
  leave: { level: 0.85, notes: [{ f: 440.0, at: 0, dur: 0.07 }, { f: 293.66, at: 0.07, dur: 0.08 }] },
  // G4 → C4, gentle exit cue for remote participant disconnect
  userLeave: { level: 0.8, notes: [{ f: 392.0, at: 0, dur: 0.06 }, { f: 261.63, at: 0.06, dur: 0.08 }] },
  // D5 → F#5 → A5, soft channel-switch cue
  userMoved: {
    level: 0.85,
    notes: [
      { f: 587.33, at: 0, dur: 0.05 },
      { f: 739.99, at: 0.05, dur: 0.06 },
      { f: 880.0, at: 0.1, dur: 0.07 },
    ],
  },
  // single warm glide down, 80 ms
  mute: { level: 0.8, notes: [{ f: 520, at: 0, dur: 0.08, glideTo: 300 }] },
  // single warm glide up, 90 ms
  unmute: { level: 0.85, notes: [{ f: 380, at: 0, dur: 0.09, glideTo: 620 }] },
  // F4 → C4, quick two-note drop (130 ms)
  deafen: { level: 0.85, notes: [{ f: 349.23, at: 0, dur: 0.06 }, { f: 261.63, at: 0.06, dur: 0.07 }] },
  // C4 → F4, quick two-note rise (130 ms)
  undeafen: { level: 0.85, notes: [{ f: 261.63, at: 0, dur: 0.06 }, { f: 349.23, at: 0.06, dur: 0.07 }] },
  // E5 → B5 double soft bloop, low volume (140 ms)
  message: {
    level: 0.55,
    notes: [{ f: 659.25, at: 0, dur: 0.06 }, { f: 987.77, at: 0.07, dur: 0.07 }],
  },
  // fallback only; `/sounds/incoming-ring.mp3` is preferred when present
  call_ring: {
    level: 0.9,
    notes: [{ f: 659.25, at: 0, dur: 0.12 }, { f: 880.0, at: 0.16, dur: 0.16 }],
  },
  // fallback only; `/sounds/outgoing-ring.mp3` is preferred when present
  outgoing_ring: {
    level: 0.85,
    notes: [{ f: 523.25, at: 0, dur: 0.14 }, { f: 659.25, at: 0.18, dur: 0.16 }],
  },
  // bright three-note rise related to join (160 ms)
  streamStart: {
    level: 0.8,
    notes: [
      { f: 587.33, at: 0, dur: 0.06 },
      { f: 739.99, at: 0.045, dur: 0.06 },
      { f: 880.0, at: 0.09, dur: 0.07 },
    ],
  },
  // bright three-note fall related to leave (160 ms)
  streamStop: {
    level: 0.8,
    notes: [
      { f: 880.0, at: 0, dur: 0.06 },
      { f: 739.99, at: 0.045, dur: 0.06 },
      { f: 587.33, at: 0.09, dur: 0.07 },
    ],
  },
};

/** 0 is a valid volume (silent); `FLOOR` only protects exponential ramps. */
function clampVolume(value: number): number {
  if (!Number.isFinite(value)) return DEFAULT_VOLUME;
  return Math.min(MAX_VOLUME, Math.max(0, value));
}

/**
 * Only the literal stored value `'false'` disables SFX. Legacy sinks wrote `'0'`,
 * `'null'`, `''` or nothing at all — those must stay enabled, otherwise the whole
 * engine silently early-returns and the app looks broken.
 */
function readEnabled(): boolean {
  if (typeof window === 'undefined') return true;
  try {
    const raw = localStorage.getItem(ENABLED_KEY);
    return raw === null || raw.trim().toLowerCase() !== 'false';
  } catch {
    return true;
  }
}

function readVolume(): number {
  if (typeof window === 'undefined') return DEFAULT_VOLUME;
  try {
    const raw = localStorage.getItem(VOLUME_KEY);
    const parsed = raw === null ? NaN : parseFloat(raw);
    // Missing / NaN / negative → default. An explicit 0 is a real setting and
    // must stay silent instead of being ignored.
    return Number.isFinite(parsed) && parsed >= 0 ? clampVolume(parsed) : DEFAULT_VOLUME;
  } catch {
    return DEFAULT_VOLUME;
  }
}

let enabled = readEnabled();
let masterVolume = readVolume();
let soundSink: string | null = null;
let appliedSink: string | null = null;
let outputCache: { ids: Set<string>; at: number } | null = null;
let sinkErrorLogged = false;
let ctx: AudioContext | null = null;
let master: GainNode | null = null;
let fallbackEl: HTMLAudioElement | null = null;
let ringFallbackEl: HTMLAudioElement | null = null;
/** Dedicated muted element used only to unlock playback in the first gesture. */
let primeEl: HTMLAudioElement | null = null;
let fallbackPrimed = false;
let unlockBound = false;
const wavCache = new Map<number, string>();

export function getSoundEnabled(): boolean {
  return enabled;
}

export function getSoundVolume(): number {
  return masterVolume;
}

export function setSoundEnabled(value: boolean): void {
  enabled = !!value;
  if (typeof window !== 'undefined') {
    try {
      localStorage.setItem(ENABLED_KEY, enabled ? 'true' : 'false');
    } catch {
      // storage is best-effort
    }
  }
}

export function setSoundVolume(volume: number): void {
  const next = clampVolume(volume);
  masterVolume = next;
  if (master && ctx && ctx.state !== 'closed') {
    try {
      master.gain.setValueAtTime(next, ctx.currentTime);
    } catch {
      // closed mid-flight
    }
  }
  if (ringFallbackEl && !ringFallbackEl.paused) {
    try {
      ringFallbackEl.volume = next;
    } catch {
      // ignore
    }
  }
  if (typeof window !== 'undefined') {
    try {
      localStorage.setItem(VOLUME_KEY, String(next));
    } catch {
      // storage is best-effort
    }
  }
}

/** Route every synthesized cue to this output device (`null`/`default` = system default). */
export function setSoundSink(sinkId: string | null): void {
  const clean = typeof sinkId === 'string' ? sinkId.trim() : '';
  soundSink = clean && clean !== 'default' ? clean : null;
  // Proactively apply the new sink in the background so subsequent cues can
  // take the zero-latency synchronous playback path without waiting on `setSinkId`.
  if (ctx && !ctxClosed(ctx) && ctx.state === 'running' && soundSink !== appliedSink) {
    void ensureSink(ctx, soundSink).catch(() => {});
  }
}

function normalizeSinkId(wanted: string | null | undefined): string | null {
  const raw = typeof wanted === 'string' ? wanted.trim() : '';
  return raw && raw !== 'default' ? raw : null;
}

function needsSinkChange(c: AudioContext, wanted: string | null | undefined): boolean {
  const setter = (c as AudioContext & { setSinkId?: (id: string) => Promise<void> }).setSinkId;
  if (typeof setter !== 'function') return false;
  return normalizeSinkId(wanted) !== appliedSink;
}

function ctxClosed(c: AudioContext): boolean {
  return c.state === 'closed';
}

/** Persistent master bus — created once per context, connected to destination exactly once. */
function ensureMaster(c: AudioContext): GainNode {
  if (!master) {
    master = c.createGain();
    master.gain.value = clampVolume(masterVolume);
    master.connect(c.destination);
  }
  return master;
}

function getContext(): AudioContext | null {
  if (typeof window === 'undefined') return null;
  if (ctx && ctxClosed(ctx)) {
    ctx = null;
    master = null;
    appliedSink = null;
  }
  if (ctx) return ctx;

  const Ctor =
    window.AudioContext ||
    (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
  if (!Ctor) {
    console.error('[sfx] Web Audio API yok — yalnızca WAV yedeği kullanılabilir');
    return null;
  }

  let created: AudioContext | null = null;
  try {
    created = new Ctor({ latencyHint: 'interactive' });
  } catch {
    try {
      created = new Ctor();
    } catch (err) {
      console.error('[sfx] AudioContext oluşturulamadı', err);
      return null;
    }
  }
  if (!created) return null;
  ctx = created;
  appliedSink = null;
  ensureMaster(created);
  return created;
}

function dropContext(dead: AudioContext): void {
  if (ctx === dead) {
    ctx = null;
    master = null;
    appliedSink = null;
  }
  try {
    void dead.close().catch(() => {});
  } catch {
    // already closed
  }
}

/**
 * One-time global unlock: WebView2 only lets an AudioContext leave `suspended`
 * inside a real user gesture, so the very first pointerdown/keydown anywhere in
 * the app creates and resumes the context.
 */
function bindUnlock(): void {
  if (unlockBound || typeof window === 'undefined') return;
  unlockBound = true;
  const onGesture = () => {
    void unlockAudio();
  };
  window.addEventListener('pointerdown', onGesture, { capture: true, once: true });
  window.addEventListener('keydown', onGesture, { capture: true, once: true });
}

/** Call from a user-gesture handler (test buttons) to make sure audio can start. */
export async function unlockAudio(): Promise<boolean> {
  const c = getContext();
  if (!c) {
    // No Web Audio at all: the WAV fallback is the only path, so warm it inside
    // this gesture instead of waiting for a later (blocked) play().
    primeFallback();
    return false;
  }
  // Start decoding bundled MP3 cues immediately (decodeAudioData works even while
  // the context is suspended) so join/leave/mute cues are hot before resume finishes.
  warmAssets(c);
  const running = await ensureRunning(c);
  console.info('[sfx] unlock', { state: c.state, running });
  // Also warm the fallback path: it is exactly what gets used when Web Audio
  // cannot run, and only a gesture can unlock media playback.
  primeFallback();
  if (!running) {
    console.warn('[sfx] AudioContext hâlâ çalışmıyor; WAV yedeği kullanılacak');
  }
  return running;
}

async function ensureRunning(c: AudioContext): Promise<boolean> {
  if (c.state === 'running') return true;
  try {
    await Promise.race([
      c.resume(),
      new Promise<void>((resolve) => setTimeout(resolve, RESUME_TIMEOUT_MS)),
    ]);
  } catch (err) {
    console.error('[sfx] resume() reddedildi', err);
  }
  // `resume()` mutates state asynchronously; re-read it as the wide enum.
  return (c.state as AudioContextState) === 'running';
}

async function enumerateOutputs(): Promise<Set<string>> {
  const now = Date.now();
  if (outputCache && now - outputCache.at < 5000) return outputCache.ids;
  try {
    const devices = await navigator.mediaDevices.enumerateDevices();
    const ids = new Set(
      devices.filter((d) => d.kind === 'audiooutput' && !!d.deviceId).map((d) => d.deviceId)
    );
    outputCache = { ids, at: now };
    return ids;
  } catch (err) {
    console.error('[sfx] çıkış cihaz listesi okunamadı', err);
    outputCache = { ids: new Set<string>(), at: now };
    return outputCache.ids;
  }
}

/**
 * Apply an output device only when it is provably present in the current device
 * list. `enumerateDevices()` returns entries without ids/labels until microphone
 * permission is granted, so an empty list means "cannot verify", NOT "the saved
 * device was removed" — the saved sink must survive that state instead of being
 * wiped (and silently reset to the default device forever).
 */
async function ensureSink(c: AudioContext, wanted: string | null | undefined): Promise<string | null> {
  const setter = (c as AudioContext & { setSinkId?: (id: string) => Promise<void> }).setSinkId;
  if (typeof setter !== 'function') return null;

  const requested = normalizeSinkId(wanted);
  // Fast path: default output already active — never block on enumerateDevices().
  if (requested === null && appliedSink === null) return null;
  // Fast path: requested sink is already applied on this AudioContext.
  if (requested !== null && requested === appliedSink) return appliedSink;

  const available = await enumerateOutputs();
  let target: string | null = null;
  if (requested) {
    if (available.size === 0) {
      // Permission still missing: keep `soundSink` saved, play on the default
      // output for now, and retry the saved device once ids are visible again.
      if (appliedSink !== null) {
        try {
          await setter.call(c, '');
        } catch (err) {
          logSinkError(err);
          if ((err as { name?: string } | null)?.name === 'InvalidStateError') {
            dropContext(c);
          }
        }
        appliedSink = null;
      }
      return null;
    }
    if (available.has(requested)) {
      target = requested;
    } else {
      console.warn('[sfx] çıkış cihazı listede yok — varsayılan çıkış kullanılacak', requested);
    }
  }
  if (target === appliedSink) return target;

  try {
    await setter.call(c, target ?? '');
    appliedSink = target;
    return target;
  } catch (err) {
    logSinkError(err);
    if ((err as { name?: string } | null)?.name === 'InvalidStateError') {
      console.error('[sfx] çıkış cihazı değiştirilemedi — AudioContext yeniden oluşturulacak');
      dropContext(c);
    }
    appliedSink = null;
    // Never clear `soundSink`: the device may come back, or the id became
    // temporarily inaccessible because labels are hidden.
    return null;
  }
}

function logSinkError(err: unknown): void {
  if (sinkErrorLogged) return;
  sinkErrorLogged = true;
  console.error('[sfx] Çıkış cihazı seçilemedi, varsayılan çıkış kullanılacak.', err);
}

/**
 * Build and start the graph for one cue:
 * osc → harmonic osc gain → note gain (envelope) → lowpass → master → destination.
 * Every node is connected; the master bus is never reconnected.
 */
function schedule(c: AudioContext, design: EventDesign, t0: number): void {
  const bus = ensureMaster(c);

  const filter = c.createBiquadFilter();
  filter.type = 'lowpass';
  filter.frequency.setValueAtTime(LOWPASS_HZ, t0);
  filter.Q.setValueAtTime(0.7, t0);
  filter.connect(bus);

  let live = design.notes.length;
  const release = () => {
    if (--live > 0) return;
    try {
      filter.disconnect();
    } catch {
      // already torn down
    }
  };

  for (const note of design.notes) {
    const t = t0 + note.at;
    const end = t + note.dur;
    const peak = Math.min(1, Math.max(FLOOR, design.level * (note.level ?? 1)));

    const env = c.createGain();
    env.gain.setValueAtTime(FLOOR, t);
    env.gain.linearRampToValueAtTime(peak, t + ATTACK);
    env.gain.exponentialRampToValueAtTime(FLOOR, end);
    env.connect(filter);

    const fundamental = c.createOscillator();
    fundamental.type = 'sine';
    fundamental.frequency.setValueAtTime(note.f, t);
    if (note.glideTo && note.glideTo > 0) {
      fundamental.frequency.exponentialRampToValueAtTime(note.glideTo, t + note.dur * 0.9);
    }
    fundamental.connect(env);

    const harmonic = c.createOscillator();
    harmonic.type = 'triangle';
    harmonic.frequency.setValueAtTime(note.f * 2, t);
    if (note.glideTo && note.glideTo > 0) {
      harmonic.frequency.exponentialRampToValueAtTime(note.glideTo * 2, t + note.dur * 0.9);
    }
    const harmonicGain = c.createGain();
    harmonicGain.gain.setValueAtTime(HARMONIC, t);
    harmonic.connect(harmonicGain);
    harmonicGain.connect(env);

    fundamental.onended = () => {
      try {
        env.disconnect();
        fundamental.disconnect();
        harmonic.disconnect();
        harmonicGain.disconnect();
      } catch {
        // already torn down
      }
      release();
    };

    fundamental.start(t);
    harmonic.start(t);
    fundamental.stop(end + 0.02);
    harmonic.stop(end + 0.02);
  }
}

/** 44.1 kHz / 16-bit / mono sine with a 5 ms attack and exponential decay, ~120 ms. */
function makeWavUrl(freq: number): string {
  const rate = 44100;
  const duration = 0.12;
  const samples = Math.floor(rate * duration);
  const dataBytes = samples * 2;
  const bytes = new Uint8Array(44 + dataBytes);
  const view = new DataView(bytes.buffer);
  const write = (offset: number, text: string) => {
    for (let i = 0; i < text.length; i += 1) bytes[offset + i] = text.charCodeAt(i);
  };

  write(0, 'RIFF');
  view.setUint32(4, 36 + dataBytes, true); // file size - 8
  write(8, 'WAVE');
  write(12, 'fmt ');
  view.setUint32(16, 16, true); // PCM fmt chunk size
  view.setUint16(20, 1, true); // PCM
  view.setUint16(22, 1, true); // mono
  view.setUint32(24, rate, true); // sample rate
  view.setUint32(28, rate * 2, true); // byte rate
  view.setUint16(32, 2, true); // block align
  view.setUint16(34, 16, true); // bits per sample
  write(36, 'data');
  view.setUint32(40, dataBytes, true);

  for (let i = 0; i < samples; i += 1) {
    const t = i / rate;
    const attack = Math.min(1, t / 0.005);
    const decay = Math.exp(-t * 26);
    const sample = Math.sin(2 * Math.PI * freq * t) * attack * decay * 0.85;
    view.setInt16(44 + i * 2, Math.round(Math.max(-1, Math.min(1, sample)) * 32767), true);
  }

  let binary = '';
  for (let i = 0; i < bytes.length; i += 1) binary += String.fromCharCode(bytes[i]);
  return `data:audio/wav;base64,${btoa(binary)}`;
}

function wavUrl(freq: number): string {
  const key = Math.round(freq);
  const cached = wavCache.get(key);
  if (cached) return cached;
  const url = makeWavUrl(key);
  wavCache.set(key, url);
  return url;
}

function ensureFallbackElement(): HTMLAudioElement | null {
  if (typeof window === 'undefined' || typeof Audio === 'undefined') return null;
  if (!fallbackEl) {
    fallbackEl = new Audio();
    fallbackEl.preload = 'auto';
  }
  return fallbackEl;
}

function ensureRingFallbackElement(): HTMLAudioElement | null {
  if (typeof window === 'undefined' || typeof Audio === 'undefined') return null;
  if (!ringFallbackEl) {
    ringFallbackEl = new Audio();
    ringFallbackEl.preload = 'auto';
  }
  return ringFallbackEl;
}

/**
 * A separate element for the one-time unlock. Priming must never share the
 * playback element: `primeFallback()` mutes and pauses its element, which would
 * mute or stop a cue that `playFallback()` is playing at the same time.
 */
function ensurePrimeElement(): HTMLAudioElement | null {
  if (typeof window === 'undefined' || typeof Audio === 'undefined') return null;
  if (!primeEl) {
    primeEl = new Audio();
    primeEl.preload = 'auto';
    primeEl.muted = true;
  }
  return primeEl;
}

/**
 * Warm a dedicated muted element inside the first gesture. `playFallback()` uses
 * its own element, so priming can never mute or stop a cue that is already
 * playing (the shared-element race this replaces).
 */
function primeFallback(): void {
  if (fallbackPrimed) return;
  const el = ensurePrimeElement();
  if (!el) return;
  fallbackPrimed = true;
  try {
    el.muted = true;
    el.src = wavUrl(660);
    void el
      .play()
      .then(() => {
        el.pause();
        el.currentTime = 0;
      })
      .catch(() => {
        // Still inside the unlock attempt; the first real cue will retry.
      });
  } catch {
    // Priming is best effort and must never break the caller.
  }
}

// ── Bundled MP3 cues ───────────────────────────────────────────────────────
// `static/sounds/*.mp3` is served from `/sounds/...` both in dev and in the
// packaged build. Missing files simply fall back to the synthesized design.
const SOUND_FILES: Record<SoundEvent, string> = {
  deafen: 'deaf',
  undeafen: 'non-deaf',
  mute: 'muted',
  unmute: 'non-muted',
  join: 'incoming-user',
  userLeave: 'user-leave',
  userMoved: 'user-moved',
  leave: 'deconnected',
  streamStart: 'screen-share-start',
  streamStop: 'screen-share-cancel',
  call_ring: 'incoming-ring',
  outgoing_ring: 'outgoing-ring',
  message: 'new-message',
};

/** Priority voice-channel SFX pre-fetched at startup and decoded first on unlock. */
const CRITICAL_VOICE_FILES: readonly string[] = [
  SOUND_FILES.join,
  SOUND_FILES.leave,
  SOUND_FILES.userMoved,
  SOUND_FILES.userLeave,
  SOUND_FILES.mute,
  SOUND_FILES.unmute,
  SOUND_FILES.deafen,
  SOUND_FILES.undeafen,
];

function isRingEvent(event: SoundEvent): boolean {
  return event === 'call_ring' || event === 'outgoing_ring';
}

const rawBytesCache = new Map<string, ArrayBuffer | null>();
const rawBytesLoading = new Map<string, Promise<ArrayBuffer | null>>();
const bufferCache = new Map<string, AudioBuffer | null>();
const bufferLoading = new Map<string, Promise<AudioBuffer | null>>();
let ringSource: AudioBufferSourceNode | null = null;
let ringGain: GainNode | null = null;
let ringGen = 0;

function fetchRawBytes(name: string): Promise<ArrayBuffer | null> {
  if (rawBytesCache.has(name)) return Promise.resolve(rawBytesCache.get(name) ?? null);
  const pending = rawBytesLoading.get(name);
  if (pending) return pending;
  if (typeof fetch !== 'function') {
    rawBytesCache.set(name, null);
    return Promise.resolve(null);
  }

  const request = (async (): Promise<ArrayBuffer | null> => {
    try {
      const res = await fetch(`/sounds/${name}.mp3`, { cache: 'force-cache' });
      if (!res.ok) {
        rawBytesCache.set(name, null);
        return null;
      }
      const bytes = await res.arrayBuffer();
      rawBytesCache.set(name, bytes);
      return bytes;
    } catch {
      rawBytesCache.set(name, null);
      return null;
    } finally {
      rawBytesLoading.delete(name);
    }
  })();

  rawBytesLoading.set(name, request);
  return request;
}

/**
 * Pre-fetch critical voice SFX bytes into RAM before any user gesture arrives,
 * and decode them immediately if an AudioContext already exists.
 */
export function preloadVoiceSounds(): void {
  if (typeof window === 'undefined') return;
  if (ctx && !ctxClosed(ctx)) {
    warmAssets(ctx);
    return;
  }
  for (const name of CRITICAL_VOICE_FILES) {
    if (name && !rawBytesCache.has(name) && !rawBytesLoading.has(name)) {
      void fetchRawBytes(name);
    }
  }
}

function loadBuffer(c: AudioContext, name: string): Promise<AudioBuffer | null> {
  if (bufferCache.has(name)) return Promise.resolve(bufferCache.get(name) ?? null);
  const pending = bufferLoading.get(name);
  if (pending) return pending;

  const request = (async (): Promise<AudioBuffer | null> => {
    try {
      const raw = await fetchRawBytes(name);
      if (!raw) {
        bufferCache.set(name, null);
        return null;
      }
      // `decodeAudioData` detaches its ArrayBuffer argument; decode a copy so
      // re-created contexts can still reuse cached bytes without re-fetching.
      const buffer = await c.decodeAudioData(raw.slice(0));
      bufferCache.set(name, buffer);
      return buffer;
    } catch (err) {
      bufferCache.set(name, null);
      console.info('[sfx] özel ses dosyası yok/çözülemedi, sentez kullanılacak', name, err);
      return null;
    } finally {
      bufferLoading.delete(name);
    }
  })();

  bufferLoading.set(name, request);
  return request;
}

/** Warm the bundled cues (critical voice SFX first) as soon as a context exists. */
function warmAssets(c: AudioContext): void {
  const ordered = new Set<string>([...CRITICAL_VOICE_FILES, ...Object.values(SOUND_FILES)]);
  for (const name of ordered) {
    if (name) void loadBuffer(c, name);
  }
}

/** Synchronously start an already-decoded AudioBuffer on a running AudioContext. */
function startDecodedBuffer(
  event: SoundEvent,
  name: string,
  c: AudioContext,
  buffer: AudioBuffer,
  relativeVolume: number,
  expectedRingGen?: number,
): boolean {
  const ring = isRingEvent(event);
  if (ring && expectedRingGen !== undefined && expectedRingGen !== ringGen) {
    return true; // stopped while awaiting decode/resume
  }

  if (ring) stopRingInternal(false);
  const bus = ensureMaster(c);
  bus.gain.setValueAtTime(clampVolume(masterVolume), c.currentTime);

  const source = c.createBufferSource();
  source.buffer = buffer;
  source.loop = ring;
  const cueGain = c.createGain();
  cueGain.gain.value = clampVolume(relativeVolume);
  source.connect(cueGain);
  cueGain.connect(bus);
  source.start(0);
  if (ring) {
    ringSource = source;
    ringGain = cueGain;
    source.onended = () => {
      if (ringSource === source) {
        ringSource = null;
        ringGain = null;
      }
    };
  }
  console.info('[sfx] scheduled', event, {
    mode: 'bundled-mp3',
    file: `/sounds/${name}.mp3`,
    loop: source.loop,
    volume: clampVolume(masterVolume * relativeVolume),
    state: c.state,
  });
  return true;
}

/** Play the bundled MP3 cue if it exists; returns false to use synthesis. */
async function playBundled(
  event: SoundEvent,
  c: AudioContext,
  relativeVolume: number,
  expectedRingGen?: number,
): Promise<boolean> {
  const name = SOUND_FILES[event];
  if (!name) return false;
  const cached = bufferCache.get(name);
  if (cached) {
    return startDecodedBuffer(event, name, c, cached, relativeVolume, expectedRingGen);
  }
  if (bufferCache.has(name)) return false;
  const buffer = await loadBuffer(c, name);
  if (!buffer) return false;
  return startDecodedBuffer(event, name, c, buffer, relativeVolume, expectedRingGen);
}

function stopRingInternal(invalidateGen: boolean): void {
  if (invalidateGen) ringGen++;
  if (ringSource) {
    try {
      ringSource.stop();
      ringSource.disconnect();
    } catch {
      /* already stopped */
    }
    ringSource = null;
  }
  if (ringGain) {
    try {
      ringGain.disconnect();
    } catch {
      /* already disconnected */
    }
    ringGain = null;
  }
  if (ringFallbackEl) {
    try {
      ringFallbackEl.pause();
      ringFallbackEl.currentTime = 0;
    } catch {
      /* ignore */
    }
  }
}

/** Start a looping call ringtone (`incoming` or `outgoing`). */
export function startRing(direction: 'incoming' | 'outgoing', opts?: PlaySoundOptions): void {
  playSound(direction === 'incoming' ? 'call_ring' : 'outgoing_ring', opts);
}

/** Immediately stop any active looping call ringtone. */
export function stopRing(): void {
  stopRingInternal(true);
  console.info('[sfx] stopped ring');
}

/** Stop a looping cue (incoming/outgoing ring). */
export function stopSound(event: SoundEvent = 'call_ring', invalidateGen = true): void {
  if (!isRingEvent(event)) return;
  stopRingInternal(invalidateGen);
  console.info('[sfx] stopped', event);
}

function playFallback(
  event: SoundEvent,
  design: EventDesign,
  opts: PlaySoundOptions | undefined,
  sinkId: string | null,
  expectedRingGen?: number,
): void {
  const ring = isRingEvent(event);
  if (ring && expectedRingGen !== undefined && expectedRingGen !== ringGen) return;

  const el = ring ? ensureRingFallbackElement() : ensureFallbackElement();
  if (!el) {
    console.error('[sfx] yedek ses öğesi oluşturulamadı', event);
    return;
  }
  const note = design.notes[0];
  const volume = clampVolume(masterVolume * (opts?.volume ?? 1));
  const setter = (el as HTMLAudioElement & { setSinkId?: (id: string) => Promise<void> }).setSinkId;
  if (volume <= 0) {
    console.info('[sfx] atlandı: ses seviyesi 0', event);
    return;
  }

  const mp3Name = SOUND_FILES[event];
  const playWav = () => {
    if (ring && expectedRingGen !== undefined && expectedRingGen !== ringGen) return;
    try {
      el.src = wavUrl(note.f);
      el.loop = false;
      el.muted = false;
      el.volume = clampVolume(volume * design.level);
      void el.play().catch((err) => {
        console.error('[sfx] yedek ses çalınamadı', err);
      });
    } catch (err) {
      console.error('[sfx] yedek ses hatası', event, err);
    }
  };

  try {
    if (ring) stopRingInternal(false);
    el.src = mp3Name ? `/sounds/${mp3Name}.mp3` : wavUrl(note.f);
    el.loop = ring && Boolean(mp3Name);
    el.muted = false;
    el.volume = mp3Name ? volume : clampVolume(volume * design.level);
    el.currentTime = 0;
    if (sinkId && typeof setter === 'function') {
      void setter.call(el, sinkId).catch((err) => {
        console.error('[sfx] yedek çıkış cihazı seçilemedi', err);
      });
    }
    console.info('[sfx] scheduled', event, {
      mode: mp3Name ? 'html-audio-mp3' : 'wav-fallback',
      volume: el.volume,
      loop: el.loop,
      sinkId,
    });
    void el.play().catch((err) => {
      if (ring && expectedRingGen !== undefined && expectedRingGen !== ringGen) return;
      if (mp3Name) {
        console.warn('[sfx] HTMLAudio MP3 çalınamadı, WAV yedeğine düşülüyor', event, err);
        playWav();
      } else {
        console.error('[sfx] yedek ses çalınamadı', err);
      }
    });
  } catch (err) {
    console.error('[sfx] yedek ses hatası', event, err);
  }
}

async function play(
  event: SoundEvent,
  design: EventDesign,
  opts?: PlaySoundOptions,
  myRingGen?: number,
): Promise<void> {
  // A 0% volume is a legitimate setting: produce no sound, but never throw and
  // never create an AudioContext only to schedule silence.
  const relVol = clampVolume(opts?.volume ?? 1);
  const volume = clampVolume(masterVolume * relVol);
  if (volume <= 0) {
    console.info('[sfx] atlandı: ses seviyesi 0', event);
    return;
  }

  const c = getContext();
  if (!c) {
    console.error('[sfx] AudioContext yok — yedek ses yoluna geçiliyor', event);
    playFallback(event, design, opts, null, myRingGen);
    return;
  }

  const running = await ensureRunning(c);
  const sinkId = await ensureSink(c, opts?.sinkId !== undefined ? opts.sinkId : soundSink);
  if (myRingGen !== undefined && myRingGen !== ringGen) return;

  console.info('[sfx]', event, { state: c.state, volume, sinkId });

  if (running && c.state === 'running') {
    warmAssets(c);
    if (await playBundled(event, c, relVol, myRingGen)) return;
  }

  if (myRingGen !== undefined && myRingGen !== ringGen) return;
  if (!running || c.state !== 'running') {
    console.warn('[sfx] AudioContext çalışmıyor — yedek ses yoluna geçiliyor', event, { state: c.state });
    playFallback(event, design, opts, sinkId, myRingGen);
    return;
  }

  // All scheduling times are computed AFTER resume(), on the live audio clock.
  const bus = ensureMaster(c);
  bus.gain.setValueAtTime(volume, c.currentTime);
  const t0 = c.currentTime + START_PAD;
  schedule(c, design, t0);

  console.info('[sfx] scheduled', event, {
    mode: 'web-audio',
    start: Number(t0.toFixed(3)),
    notes: design.notes.length,
    state: c.state,
    sinkId,
  });
}

/**
 * Play one UI cue. Safe on the server, safe when audio is disabled or broken:
 * it never throws and never returns a rejected promise.
 */
export function playSound(event: SoundEvent, opts?: PlaySoundOptions): void {
  if (typeof window === 'undefined') return;
  bindUnlock();
  if (!enabled) {
    console.info('[sfx] atlandı: ses efektleri kapalı', event);
    return;
  }
  const design = EVENTS[event];
  if (!design) {
    console.warn('[sfx] bilinmeyen olay', event);
    return;
  }
  const myRingGen = isRingEvent(event) ? ++ringGen : undefined;

  // Zero-latency synchronous fast path: when the AudioContext is already
  // running, no sink change is required, and the cue's buffer (or synth
  // fallback status) is already in memory, schedule immediately with
  // BufferSource.start(0) without awaiting resume(), enumerateDevices(), or decode.
  const relVol = clampVolume(opts?.volume ?? 1);
  const volume = clampVolume(masterVolume * relVol);
  if (volume <= 0) {
    console.info('[sfx] atlandı: ses seviyesi 0', event);
    return;
  }
  const wantedSink = opts?.sinkId !== undefined ? opts.sinkId : soundSink;
  if (ctx && !ctxClosed(ctx) && ctx.state === 'running' && !needsSinkChange(ctx, wantedSink)) {
    const fileName = SOUND_FILES[event];
    if (fileName && bufferCache.has(fileName)) {
      const cached = bufferCache.get(fileName);
      try {
        if (cached) {
          startDecodedBuffer(event, fileName, ctx, cached, relVol, myRingGen);
          return;
        }
        const bus = ensureMaster(ctx);
        bus.gain.setValueAtTime(volume, ctx.currentTime);
        schedule(ctx, design, ctx.currentTime + START_PAD);
        return;
      } catch (err) {
        console.error('[sfx] senkron çalma hatası, yedek yola geçiliyor', event, err);
      }
    }
  }

  void play(event, design, opts, myRingGen).catch((err: unknown) => {
    console.error('[sfx] çalınamadı', event, err);
    playFallback(event, design, opts, appliedSink, myRingGen);
  });
}

// Bind the gesture unlock and warm critical voice SFX bytes on module load.
bindUnlock();
preloadVoiceSounds();
