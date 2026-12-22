/**
 * Voice-channel soundboard — shared over the LiveKit data channel.
 *
 * Built-in effects are synthesized locally (sine/triangle + filtered noise,
 * never square/saw — same warm palette as `$lib/utils/soundEngine`), so nothing
 * ships as an asset. Custom clips live in localStorage as data URLs and travel
 * to other participants as base64 in the data-channel message.
 *
 * Wire format:
 *   { type: 'soundboard', id: string, name: string, dataBase64?: string }
 */
import { writable, get } from 'svelte/store';
import { mediaStore } from '$lib/stores/media';
import { toastStore } from '$lib/stores/notifications';
import { settingsApi } from '$lib/api/tauri';
import { invoke } from '@tauri-apps/api/core';
import { registerSessionCleanup } from '$lib/stores/sessionCleanup';

export interface SoundboardEffect {
  id: string;
  name: string;
}

export interface CustomSound {
  id: string;
  name: string;
  dataUrl: string;
}

export interface SoundboardState {
  custom: CustomSound[];
  enabled: boolean;
  volume: number;
  outgoingGain: number;
  incomingGain: number;
}

const CUSTOM_KEY = 'ldchat_soundboard_custom';
const VOLUME_KEY = 'ldchat_soundboard_volume';
const OUT_KEY = 'ldchat_soundboard_out_gain';
const IN_KEY = 'ldchat_soundboard_in_gain';
const STATS_KEY = 'ldchat_soundboard_stats';
const ENABLED_KEY = 'ldchat_soundboard_enabled';

export const MAX_CUSTOM_BYTES = 400 * 1024;
export const MAX_CUSTOM_SECONDS = 5;
export const SEND_COOLDOWN_MS = 3000;
export const INCOMING_SENDER_COOLDOWN_MS = 2500;
export const INCOMING_GLOBAL_WINDOW_MS = 10_000;
export const INCOMING_GLOBAL_MAX_PLAYS = 5;

const lastIncomingBySender = new Map<string, number>();
let recentIncomingTimestamps: number[] = [];

/**
 * Per-sender + global-burst rate limit for incoming soundboard payloads so a
 * malicious/buggy peer on the LiveKit data channel cannot spam audio elements
 * or decode floods.
 */
export function allowIncomingSoundboardEvent(
  senderKey: string,
  nowMs: number = Date.now(),
): boolean {
  const key = senderKey.trim() || 'anonymous';
  const prev = lastIncomingBySender.get(key) ?? 0;
  if (prev > 0 && nowMs - prev < INCOMING_SENDER_COOLDOWN_MS) {
    return false;
  }
  recentIncomingTimestamps = recentIncomingTimestamps.filter(
    (ts) => nowMs - ts < INCOMING_GLOBAL_WINDOW_MS,
  );
  if (recentIncomingTimestamps.length >= INCOMING_GLOBAL_MAX_PLAYS) {
    return false;
  }
  lastIncomingBySender.set(key, nowMs);
  recentIncomingTimestamps.push(nowMs);
  if (lastIncomingBySender.size > 128) {
    for (const [k, ts] of lastIncomingBySender) {
      if (nowMs - ts >= INCOMING_SENDER_COOLDOWN_MS * 4) {
        lastIncomingBySender.delete(k);
      }
    }
  }
  return true;
}

export function resetIncomingSoundboardRateLimit(): void {
  lastIncomingBySender.clear();
  recentIncomingTimestamps = [];
}

/* ── persistence ─────────────────────────────────────────────────────────── */

function readEnabled(): boolean {
  if (typeof window === 'undefined') return true;
  try {
    const raw = localStorage.getItem(ENABLED_KEY);
    return raw === null ? true : raw !== 'false' && raw !== '0';
  } catch {
    return true;
  }
}

function readVolume(): number {
  if (typeof window === 'undefined') return 0.8;
  try {
    const parsed = parseFloat(localStorage.getItem(VOLUME_KEY) ?? '');
    return Number.isFinite(parsed) ? Math.min(1, Math.max(0, parsed)) : 0.8;
  } catch {
    return 0.8;
  }
}

function readCustom(): CustomSound[] {
  if (typeof window === 'undefined') return [];
  try {
    const raw = localStorage.getItem(CUSTOM_KEY);
    const parsed: unknown = raw ? JSON.parse(raw) : [];
    if (!Array.isArray(parsed)) return [];
    return parsed.filter(
      (item): item is CustomSound =>
        !!item &&
        typeof item === 'object' &&
        typeof (item as CustomSound).id === 'string' &&
        typeof (item as CustomSound).name === 'string' &&
        typeof (item as CustomSound).dataUrl === 'string' &&
        (item as CustomSound).dataUrl.startsWith('data:'),
    );
  } catch {
    return [];
  }
}

function persistCustom(list: CustomSound[]): void {
  if (typeof window === 'undefined') return;
  try {
    localStorage.setItem(CUSTOM_KEY, JSON.stringify(list));
  } catch {
    // quota exceeded — the in-memory list still works for this session
  }
}

function readGain(key: string): number {
  if (typeof window === 'undefined') return 0.8;
  try {
    const parsed = parseFloat(localStorage.getItem(key) ?? '');
    return Number.isFinite(parsed) ? Math.min(1, Math.max(0, parsed)) : 0.8;
  } catch {
    return 0.8;
  }
}

export interface SoundStat { count: number; favorite: boolean }

function readStats(): Record<string, SoundStat> {
  if (typeof window === 'undefined') return {};
  try {
    const raw = localStorage.getItem(STATS_KEY);
    const parsed = raw ? JSON.parse(raw) : {};
    return parsed && typeof parsed === 'object' ? parsed : {};
  } catch {
    return {};
  }
}

export const soundboardStats = writable<Record<string, SoundStat>>(readStats());
export const soundboardFavorites = writable<ExternalSound[]>([]);

function persistStats(next: Record<string, SoundStat>) {
  if (typeof window === 'undefined') return;
  try { localStorage.setItem(STATS_KEY, JSON.stringify(next)); } catch { /* quota */ }
}

export function registerSoundboardPlay(id: string): void {
  soundboardStats.update((stats) => {
    const prev = stats[id] ?? { count: 0, favorite: false };
    const next = { ...stats, [id]: { ...prev, count: prev.count + 1 } };
    persistStats(next);
    return next;
  });
  // SQLite is the source of truth; localStorage above keeps the UI instant/offline.
  void invoke<number>('soundboard_register_play', { id }).catch(() => {});
}

export function toggleSoundboardFavorite(id: string, name?: string, url?: string): boolean {
  let favorite = false;
  soundboardStats.update((stats) => {
    const prev = stats[id] ?? { count: 0, favorite: false };
    favorite = !prev.favorite;
    const next = { ...stats, [id]: { ...prev, favorite } };
    persistStats(next);
    return next;
  });
  void invoke<boolean>('soundboard_toggle_favorite', { id, name: name ?? null, url: url ?? null })
    .then((nextFavorite) => {
      soundboardFavorites.update((list) => {
        if (!nextFavorite) return list.filter((f) => f.id !== id);
        if (list.some((f) => f.id === id) || !name || !url) return list;
        return [{ id, name, url }, ...list];
      });
    })
    .catch(() => {});
  return favorite;
}

export function setOutgoingGain(value: number): void {
  const next = Number.isFinite(value) ? Math.min(1, Math.max(0, value)) : 0.8;
  soundboardState.update((s) => ({ ...s, outgoingGain: next }));
  try { localStorage.setItem(OUT_KEY, String(next)); } catch { /* */ }
}

export function setIncomingGain(value: number): void {
  const next = Number.isFinite(value) ? Math.min(1, Math.max(0, value)) : 0.8;
  soundboardState.update((s) => ({ ...s, incomingGain: next }));
  try { localStorage.setItem(IN_KEY, String(next)); } catch { /* */ }
}

export const soundboardState = writable<SoundboardState>({
  custom: readCustom(),
  enabled: readEnabled(),
  volume: readVolume(),
  outgoingGain: readGain(OUT_KEY),
  incomingGain: readGain(IN_KEY),
});

/** Timestamp (ms) until which the local sender is rate-limited. */
export const soundboardCooldownUntil = writable(0);

export function setSoundboardEnabled(value: boolean): void {
  soundboardState.update((s) => ({ ...s, enabled: !!value }));
  if (typeof window === 'undefined') return;
  try {
    localStorage.setItem(ENABLED_KEY, value ? 'true' : 'false');
  } catch {
    // best effort
  }
}

export function setSoundboardVolume(volume: number): void {
  const next = Number.isFinite(volume) ? Math.min(1, Math.max(0, volume)) : 0.8;
  soundboardState.update((s) => ({ ...s, volume: next }));
  if (typeof window === 'undefined') return;
  try {
    localStorage.setItem(VOLUME_KEY, String(next));
  } catch {
    // best effort
  }
}

/* ── audio synthesis (built-ins) ─────────────────────────────────────────── */

interface ToneVoice {
  kind: 'tone';
  f: number;
  to?: number;
  at: number;
  dur: number;
  level?: number;
  harmonic?: number;
}

interface NoiseVoice {
  kind: 'noise';
  at: number;
  dur: number;
  level?: number;
  freq: number;
  q?: number;
  lowpass?: boolean;
}

type Voice = ToneVoice | NoiseVoice;

const RECIPES: Record<string, Voice[]> = {
  // two detuned mid horns, short rising stab
  airhorn: [
    { kind: 'tone', f: 392, to: 466, at: 0, dur: 0.55, level: 0.9, harmonic: 0.35 },
    { kind: 'tone', f: 494, to: 587, at: 0.05, dur: 0.5, level: 0.7, harmonic: 0.3 },
    { kind: 'tone', f: 196, at: 0, dur: 0.5, level: 0.35, harmonic: 0.5 },
  ],
  // soft snare roll, 12 taps over ~900 ms
  drumroll: Array.from({ length: 12 }, (_, i) => ({
    kind: 'noise' as const,
    at: i * 0.075,
    dur: 0.05,
    level: 0.35 + (i / 12) * 0.4,
    freq: 1400,
    q: 0.9,
  })),
  // layered claps, 16 hits over ~1.1 s
  applause: Array.from({ length: 16 }, (_, i) => ({
    kind: 'noise' as const,
    at: i * 0.07 + (i % 3) * 0.012,
    dur: 0.06,
    level: 0.22 + ((i * 7) % 5) * 0.06,
    freq: 2600,
    q: 1.1,
  })),
  // ba-dum-tss
  rimshot: [
    { kind: 'tone', f: 196, at: 0, dur: 0.09, level: 0.6 },
    { kind: 'noise', at: 0.11, dur: 0.06, level: 0.55, freq: 3200, q: 1.4 },
    { kind: 'tone', f: 880, to: 620, at: 0.11, dur: 0.18, level: 0.5, harmonic: 0.2 },
  ],
  // low descending "bruh"
  bruh: [
    { kind: 'tone', f: 190, to: 118, at: 0, dur: 0.42, level: 0.85, harmonic: 0.4 },
    { kind: 'tone', f: 95, to: 72, at: 0.28, dur: 0.55, level: 0.6, harmonic: 0.3 },
  ],
  // warm bell
  ding: [
    { kind: 'tone', f: 880, at: 0, dur: 0.7, level: 0.6, harmonic: 0.25 },
    { kind: 'tone', f: 1320, at: 0.01, dur: 0.45, level: 0.3, harmonic: 0.15 },
    { kind: 'tone', f: 1760, at: 0.02, dur: 0.3, level: 0.16 },
  ],
};

let ctx: AudioContext | null = null;
let noiseBuffer: AudioBuffer | null = null;
let soundSink: string | null = null;

function getContext(): AudioContext | null {
  if (typeof window === 'undefined') return null;
  if (ctx && ctx.state === 'closed') ctx = null;
  if (!ctx) {
    const Ctor =
      window.AudioContext ||
      (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
    if (!Ctor) return null;
    try {
      ctx = new Ctor({ latencyHint: 'interactive' });
    } catch {
      try {
        ctx = new Ctor();
      } catch {
        return null;
      }
    }
  }
  return ctx;
}

function getNoiseBuffer(c: AudioContext): AudioBuffer {
  if (noiseBuffer && noiseBuffer.sampleRate === c.sampleRate) return noiseBuffer;
  const length = Math.floor(c.sampleRate * 1.2);
  const buffer = c.createBuffer(1, length, c.sampleRate);
  const data = buffer.getChannelData(0);
  for (let i = 0; i < length; i++) data[i] = Math.random() * 2 - 1;
  noiseBuffer = buffer;
  return buffer;
}

/** Lazily learn the configured output device so clips follow the call's sink. */
async function resolveSink(): Promise<string | null> {
  if (soundSink) return soundSink;
  try {
    const s = await settingsApi.get();
    soundSink = s.outputDeviceId && s.outputDeviceId !== 'default' ? s.outputDeviceId : null;
  } catch {
    soundSink = null;
  }
  return soundSink;
}

function playRecipe(id: string): void {
  const recipe = RECIPES[id];
  if (!recipe) return;
  const volume = get(soundboardState).volume;
  if (volume <= 0) return;
  const c = getContext();
  if (!c) return;
  if (c.state === 'suspended') void c.resume().catch(() => {});

  void resolveSink().then((sink) => {
    const setter = (c as AudioContext & { setSinkId?: (id: string) => Promise<void> }).setSinkId;
    if (sink && typeof setter === 'function') {
      void setter.call(c, sink).catch(() => {});
    }
  });

  const start = c.currentTime + 0.01;
  try {
    const filter = c.createBiquadFilter();
    filter.type = 'lowpass';
    filter.frequency.value = 3400;
    filter.Q.value = 0.7;

    const master = c.createGain();
    master.gain.value = Math.min(1, volume * 0.55);
    filter.connect(master);
    master.connect(c.destination);

    for (const voice of recipe) {
      const t = start + voice.at;
      if (voice.kind === 'tone') {
        const gain = c.createGain();
        const peak = (voice.level ?? 1) * 0.8;
        gain.gain.setValueAtTime(0.0001, t);
        gain.gain.linearRampToValueAtTime(peak, t + 0.012);
        gain.gain.exponentialRampToValueAtTime(0.0001, t + voice.dur);
        gain.connect(filter);

        const osc = c.createOscillator();
        osc.type = 'sine';
        osc.frequency.setValueAtTime(voice.f, t);
        if (voice.to) osc.frequency.exponentialRampToValueAtTime(voice.to, t + voice.dur * 0.85);
        osc.connect(gain);
        osc.start(t);
        osc.stop(t + voice.dur + 0.03);
        osc.onended = () => {
          try {
            osc.disconnect();
            gain.disconnect();
          } catch {
            // already torn down
          }
        };

        const harmonic = c.createOscillator();
        harmonic.type = 'triangle';
        harmonic.frequency.setValueAtTime(voice.f * 2, t);
        const hGain = c.createGain();
        const hLevel = peak * (voice.harmonic ?? 0.15);
        hGain.gain.setValueAtTime(0.0001, t);
        hGain.gain.linearRampToValueAtTime(hLevel, t + 0.012);
        hGain.gain.exponentialRampToValueAtTime(0.0001, t + voice.dur);
        harmonic.connect(hGain);
        hGain.connect(filter);
        harmonic.start(t);
        harmonic.stop(t + voice.dur + 0.03);
        harmonic.onended = () => {
          try {
            harmonic.disconnect();
            hGain.disconnect();
          } catch {
            // already torn down
          }
        };
        continue;
      }

      const src = c.createBufferSource();
      src.buffer = getNoiseBuffer(c);
      const band = c.createBiquadFilter();
      band.type = voice.lowpass ? 'lowpass' : 'bandpass';
      band.frequency.value = voice.freq;
      band.Q.value = voice.q ?? 1;
      const gain = c.createGain();
      const peak = (voice.level ?? 0.4) * 0.5;
      gain.gain.setValueAtTime(0.0001, t);
      gain.gain.linearRampToValueAtTime(peak, t + 0.008);
      gain.gain.exponentialRampToValueAtTime(0.0001, t + voice.dur);
      src.connect(band);
      band.connect(gain);
      gain.connect(filter);
      src.start(t);
      src.stop(t + voice.dur + 0.02);
      src.onended = () => {
        try {
          src.disconnect();
          band.disconnect();
          gain.disconnect();
        } catch {
          // already torn down
        }
      };
    }
  } catch {
    // audio is always best-effort
  }
}

/* ── playback of received custom clips ───────────────────────────────────── */

const activeAudio = new Set<HTMLAudioElement>();
const activeUrls = new Set<string>();

function cleanupAudio(audio: HTMLAudioElement, url: string): void {
  activeAudio.delete(audio);
  try {
    audio.pause();
    audio.src = '';
  } catch {
    // already gone
  }
  if (activeUrls.delete(url)) {
    try {
      URL.revokeObjectURL(url);
    } catch {
      // already revoked
    }
  }
}

function playClip(dataBase64: string, gain = 1): void {
  const volume = get(soundboardState).volume;
  if (volume <= 0 || typeof window === 'undefined') return;
  let bytes: Uint8Array;
  try {
    bytes = base64ToBytes(dataBase64);
  } catch {
    return;
  }
  if (bytes.byteLength === 0) return;
  const isWav =
    bytes.byteLength > 4 &&
    bytes[0] === 0x52 &&
    bytes[1] === 0x49 &&
    bytes[2] === 0x46 &&
    bytes[3] === 0x46;
  const blob = new Blob([bytes], { type: isWav ? 'audio/wav' : 'audio/mpeg' });
  const url = URL.createObjectURL(blob);
  const audio = new Audio(url);
  audio.volume = Math.min(1, Math.max(0, volume * gain));
  activeAudio.add(audio);
  activeUrls.add(url);

  const sinkSetter = (audio as HTMLAudioElement & { setSinkId?: (id: string) => Promise<void> })
    .setSinkId;
  if (typeof sinkSetter === 'function') {
    void resolveSink().then((sink) => {
      if (!sink) return;
      void sinkSetter.call(audio, sink).catch(() => {});
    });
  }

  audio.onended = () => cleanupAudio(audio, url);
  audio.onerror = () => cleanupAudio(audio, url);
  void audio.play().catch(() => cleanupAudio(audio, url));
}

function base64ToBytes(b64: string): Uint8Array {
  const clean = b64.includes(',') ? b64.slice(b64.indexOf(',') + 1) : b64;
  const bin = atob(clean.replace(/\s+/g, ''));
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  return bytes;
}

/* ── send / receive ──────────────────────────────────────────────────────── */

let cooldownUntil = 0;
let initialized = false;

function beginCooldown(): boolean {
  const now = Date.now();
  if (now < cooldownUntil) return false;
  cooldownUntil = now + SEND_COOLDOWN_MS;
  soundboardCooldownUntil.set(cooldownUntil);
  return true;
}

export function cooldownRemainingMs(): number {
  return Math.max(0, cooldownUntil - Date.now());
}

interface SoundboardPayload {
  type: 'soundboard';
  id: string;
  name: string;
  url?: string;
  dataBase64?: string;
  gain?: number;
}

async function publish(payload: SoundboardPayload): Promise<void> {
  if (!get(mediaStore).isInCall) {
    toastStore.warning('Ses tahtası için önce sesli kanala katıl.');
    return;
  }
  if (!beginCooldown()) {
    const secs = Math.ceil(cooldownRemainingMs() / 1000);
    toastStore.info(`Ses tahtası bekleme süresi: ${secs} sn`);
    return;
  }
  const ok = await mediaStore.sendRoomData(payload);
  if (!ok) {
    toastStore.warning('Ses tahtası gönderilemedi (veri kanalı kullanılamıyor).');
  }
}

export interface ExternalSound {
  id: string;
  name: string;
  url: string;
}

let previewAudio: HTMLAudioElement | null = null;

export function stopExternalPreview(): void {
  if (!previewAudio) return;
  try { previewAudio.pause(); previewAudio.currentTime = 0; } catch { /* */ }
  previewAudio = null;
}

export function stopAllSoundboardAudio(): void {
  stopExternalPreview();
  for (const audio of Array.from(activeAudio)) {
    try { audio.pause(); audio.currentTime = 0; } catch { /* */ }
  }
  activeAudio.clear();
  for (const url of Array.from(activeUrls)) {
    try { URL.revokeObjectURL(url); } catch { /* */ }
  }
  activeUrls.clear();
  resetIncomingSoundboardRateLimit();
}

registerSessionCleanup('soundboard', stopAllSoundboardAudio);

function playUrl(url: string, volume: number, incoming: boolean): void {
  if (previewAudio) {
    try { previewAudio.pause(); } catch { /* */ }
  }
  const audio = new Audio(url);
  previewAudio = audio;
  audio.volume = Math.min(1, Math.max(0, volume));
  void resolveSink().then((sink) => {
    const setter = (audio as HTMLAudioElement & { setSinkId?: (id: string) => Promise<void> }).setSinkId;
    if (sink && typeof setter === 'function') void setter.call(audio, sink).catch(() => {});
  });
  audio.onended = () => { if (previewAudio === audio) previewAudio = null; };
  audio.onerror = () => {
    if (previewAudio === audio) previewAudio = null;
    if (!incoming) toastStore.error('Ses çalınamadı.');
  };
  void audio.play().catch(() => {});
}

export async function playExternal(item: ExternalSound): Promise<void> {
  const board = get(soundboardState);
  if (!board.enabled) return;
  if (get(mediaStore).isInCall && cooldownRemainingMs() > 0) {
    toastStore.info(`Ses tahtası bekleme süresi: ${Math.ceil(cooldownRemainingMs() / 1000)} sn`);
    return;
  }
  // Local preview obeys "Benim Sesim"; remote playback uses the receiver's
  // incoming gain (see handlePayload).
  playUrl(item.url, board.volume, false);
  registerSoundboardPlay(item.id);
  await publish({ type: 'soundboard', id: item.id, name: item.name, url: item.url, gain: board.volume });
}

export async function triggerCustom(id: string): Promise<void> {
  const sound = get(soundboardState).custom.find((s) => s.id === id);
  if (!sound) return;
  const board = get(soundboardState);
  if (!board.enabled) return;
  if (get(mediaStore).isInCall && cooldownRemainingMs() > 0) {
    toastStore.info(`Ses tahtası bekleme süresi: ${Math.ceil(cooldownRemainingMs() / 1000)} sn`);
    return;
  }
  const dataBase64 = sound.dataUrl.slice(sound.dataUrl.indexOf(',') + 1);
  playClip(dataBase64, 1);
  registerSoundboardPlay(sound.id);
  await publish({ type: 'soundboard', id: sound.id, name: sound.name, dataBase64, gain: board.volume });
}

function isAllowedSoundboardUrl(rawUrl: string): boolean {
  try {
    const parsed = new URL(rawUrl);
    if (parsed.protocol !== 'https:') return false;
    const host = parsed.hostname.toLowerCase();
    return (
      host === 'myinstants.com' ||
      host.endsWith('.myinstants.com') ||
      host === 'ttmadethat.shop' ||
      host === 'api.80-253-246-50.sslip.io'
    );
  } catch {
    return false;
  }
}

function handlePayload(
  payload: unknown,
  meta?: { participantSid?: string | null; senderIdentity?: string | null },
): void {
  if (!payload || typeof payload !== 'object') return;
  const data = payload as Partial<SoundboardPayload>;
  if (data.type !== 'soundboard' || typeof data.id !== 'string') return;
  const board = get(soundboardState);
  if (!board.enabled || board.volume <= 0) return;
  if (get(mediaStore).isDeafened) return;
  const senderKey = meta?.senderIdentity || meta?.participantSid || 'anonymous';
  if (!allowIncomingSoundboardEvent(senderKey)) return;
  if (typeof data.url === 'string' && isAllowedSoundboardUrl(data.url)) {
    playUrl(data.url, board.volume, true);
    return;
  }
  if (typeof data.dataBase64 === 'string' && data.dataBase64.length > 0) {
    if (data.dataBase64.length > MAX_CUSTOM_BYTES * 1.5) return;
    playClip(data.dataBase64, 1);
  }
}

/** Subscribe to the room data channel once; safe to call repeatedly. */
export function initSoundboard(): void {
  if (initialized) return;
  initialized = true;
  mediaStore.onRoomData((payload, meta) => handlePayload(payload, meta));
  void invoke<Array<{ id: string; name: string; url: string }>>('soundboard_favorites')
    .then((rows) => {
      if (Array.isArray(rows)) soundboardFavorites.set(rows.map((r) => ({ id: r.id, name: r.name, url: r.url })));
    })
    .catch(() => {});
  void invoke<Array<{ id: string; playCount: number; favorite: boolean }>>('soundboard_stats')
    .then((rows) => {
      if (!Array.isArray(rows) || rows.length === 0) return;
      soundboardStats.update((stats) => {
        const next = { ...stats };
        for (const row of rows) {
          if (!row || typeof row.id !== 'string') continue;
          next[row.id] = { count: row.playCount ?? 0, favorite: !!row.favorite };
        }
        persistStats(next);
        return next;
      });
    })
    .catch(() => {});
  if (typeof window !== 'undefined') {
    // Output device changed in settings — re-read the sink on the next clip.
    window.addEventListener('veilanon:settings-updated', () => {
      soundSink = null;
    });
  }
}

/* ── custom sounds (localStorage + validation) ───────────────────────────── */

export type AddCustomResult = { ok: true; sound: CustomSound } | { ok: false; error: string };

function readAsDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(typeof reader.result === 'string' ? reader.result : '');
    reader.onerror = () => reject(reader.error ?? new Error('Dosya okunamadı'));
    reader.readAsDataURL(file);
  });
}

function probeDuration(url: string): Promise<number | null> {
  return new Promise((resolve) => {
    if (typeof Audio === 'undefined') {
      resolve(null);
      return;
    }
    const probe = new Audio();
    let settled = false;
    const finish = (value: number | null) => {
      if (settled) return;
      settled = true;
      probe.onloadedmetadata = null;
      probe.onerror = null;
      probe.src = '';
      resolve(value);
    };
    probe.preload = 'metadata';
    probe.onloadedmetadata = () => {
      finish(Number.isFinite(probe.duration) ? probe.duration : null);
    };
    probe.onerror = () => finish(null);
    probe.src = url;
    setTimeout(() => finish(null), 4000);
  });
}

export async function addCustomSound(file: File): Promise<AddCustomResult> {
  const lower = file.name.toLowerCase();
  const looksAudio =
    /\.(mp3|wav)$/.test(lower) || ['audio/mpeg', 'audio/mp3', 'audio/wav', 'audio/x-wav', 'audio/wave'].includes(file.type);
  if (!looksAudio) {
    return { ok: false, error: 'Yalnızca .mp3 veya .wav dosyaları eklenebilir.' };
  }
  if (file.size > MAX_CUSTOM_BYTES) {
    return { ok: false, error: 'Dosya çok büyük (en fazla 400 KB).' };
  }

  let dataUrl = '';
  try {
    dataUrl = await readAsDataUrl(file);
  } catch {
    return { ok: false, error: 'Dosya okunamadı.' };
  }
  if (!dataUrl.startsWith('data:')) {
    return { ok: false, error: 'Dosya okunamadı.' };
  }

  const duration = await probeDuration(dataUrl);
  if (duration !== null && duration > MAX_CUSTOM_SECONDS + 0.05) {
    return { ok: false, error: 'Ses en fazla 5 saniye olabilir.' };
  }

  const sound: CustomSound = {
    id: `custom-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 7)}`,
    name: file.name.replace(/\.(mp3|wav)$/i, '').slice(0, 40) || 'Özel ses',
    dataUrl,
  };
  soundboardState.update((s) => {
    const custom = [sound, ...s.custom].slice(0, 24);
    persistCustom(custom);
    return { ...s, custom };
  });
  return { ok: true, sound };
}

export function removeCustomSound(id: string): void {
  soundboardState.update((s) => {
    const custom = s.custom.filter((c) => c.id !== id);
    persistCustom(custom);
    return { ...s, custom };
  });
}
