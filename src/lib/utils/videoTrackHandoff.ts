/**
 * Deferred `<video>` detach registry for zero-flash Voice <-> PiP handoffs (K6).
 *
 * When a user navigates from a voice stage into a text channel (mounting
 * `FloatingVideoPiP`), the old `<video>` element unmounts slightly before the
 * new element attaches. Calling `track.detach(oldEl)` synchronously drops the
 * attached-element count to 0 and makes LiveKit `adaptiveStream` pause the
 * remote track. Deferring detach briefly — and flushing immediately when the
 * new `<video>` attaches — keeps the track active continuously without leaving
 * double/orphan elements or calling `track.stop()`.
 */

export interface DetachableVideoTrack {
  detach: (el?: HTMLMediaElement) => unknown;
}

interface PendingDetachEntry {
  track: DetachableVideoTrack;
  el: HTMLVideoElement;
  timer: ReturnType<typeof setTimeout>;
}

const pendingByTrack = new WeakMap<object, Map<HTMLVideoElement, PendingDetachEntry>>();
const activeEntries = new Set<PendingDetachEntry>();

function runDetachOnly(entry: PendingDetachEntry): void {
  activeEntries.delete(entry);
  const map = pendingByTrack.get(entry.track);
  if (map) {
    map.delete(entry.el);
    if (map.size === 0) pendingByTrack.delete(entry.track);
  }
  try {
    entry.track.detach(entry.el);
  } catch { /* best effort */ }
  try {
    entry.el.srcObject = null;
  } catch { /* best effort */ }
}

export function scheduleTrackDetach(
  track: DetachableVideoTrack | null | undefined,
  el: HTMLVideoElement | null | undefined,
  delayMs = 150,
): void {
  if (!track || !el) return;
  let map = pendingByTrack.get(track);
  if (!map) {
    map = new Map();
    pendingByTrack.set(track, map);
  }
  const existing = map.get(el);
  if (existing) {
    clearTimeout(existing.timer);
    activeEntries.delete(existing);
    map.delete(el);
  }
  const entry: PendingDetachEntry = {
    track,
    el,
    timer: setTimeout(() => runDetachOnly(entry), delayMs),
  };
  map.set(el, entry);
  activeEntries.add(entry);
}

export function cancelPendingTrackDetach(
  track: DetachableVideoTrack | null | undefined,
  el: HTMLVideoElement | null | undefined,
): void {
  if (!track || !el) return;
  const map = pendingByTrack.get(track);
  const existing = map?.get(el);
  if (!existing) return;
  clearTimeout(existing.timer);
  activeEntries.delete(existing);
  map?.delete(el);
  if (map && map.size === 0) pendingByTrack.delete(track);
}

/**
 * Call right AFTER `track.attach(newEl)` so LiveKit sees >= 1 attached element
 * at all times. Cancels any pending detach on `newEl` and immediately flushes
 * pending detaches for any other `<video>` element holding the same track.
 */
export function completeTrackAttach(
  track: DetachableVideoTrack | null | undefined,
  newEl: HTMLVideoElement | null | undefined,
): void {
  if (!track || !newEl) return;
  cancelPendingTrackDetach(track, newEl);
  const map = pendingByTrack.get(track);
  if (!map) return;
  for (const [oldEl, entry] of Array.from(map.entries())) {
    if (oldEl === newEl) continue;
    clearTimeout(entry.timer);
    runDetachOnly(entry);
  }
}

export function flushTrackDetachNow(
  track: DetachableVideoTrack | null | undefined,
  el?: HTMLVideoElement | null,
): void {
  if (!track) return;
  const map = pendingByTrack.get(track);
  if (map) {
    if (el) {
      const entry = map.get(el);
      if (entry) {
        clearTimeout(entry.timer);
        runDetachOnly(entry);
      }
    } else {
      for (const entry of Array.from(map.values())) {
        clearTimeout(entry.timer);
        runDetachOnly(entry);
      }
    }
  }
  if (el) {
    try {
      track.detach(el);
    } catch { /* best effort */ }
    try {
      el.pause?.();
    } catch { /* best effort */ }
    try {
      el.srcObject = null;
    } catch { /* best effort */ }
  }
}

export function detachVideoElementImmediately(
  track: DetachableVideoTrack | null | undefined,
  el: HTMLVideoElement | null | undefined,
): void {
  if (track && el) {
    flushTrackDetachNow(track, el);
    return;
  }
  if (track) {
    flushTrackDetachNow(track);
  }
  if (el) {
    try {
      el.pause?.();
    } catch { /* best effort */ }
    try {
      el.srcObject = null;
    } catch { /* best effort */ }
  }
}

export function flushAllPendingTrackDetaches(): void {
  for (const entry of Array.from(activeEntries)) {
    clearTimeout(entry.timer);
    runDetachOnly(entry);
  }
}

export function getPendingTrackDetachCount(): number {
  return activeEntries.size;
}
