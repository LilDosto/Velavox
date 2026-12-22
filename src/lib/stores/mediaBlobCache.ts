/**
 * Session-only in-memory LRU cache and bounded concurrency loader for decrypted
 * E2EE media `blob:` URLs.
 *
 * Security invariant: plaintext bytes and `blob:` URLs NEVER touch disk or
 * `localStorage`; all object URLs are revoked on LRU eviction or session sign-out.
 */

export const DEFAULT_MAX_ENTRIES = 150;
export const DEFAULT_MAX_TOTAL_BYTES = 150 * 1024 * 1024;
export const DEFAULT_MAX_SINGLE_ENTRY_BYTES = 25 * 1024 * 1024;
export const DEFAULT_MAX_CONCURRENCY = 4;

export interface CachedMediaEntry {
  url: string;
  mimeType: string;
  byteSize: number;
  cached: boolean;
}

export interface MediaCachePayload {
  url: string;
  mimeType: string;
  byteSize: number;
}

export interface MediaLoadHandle {
  promise: Promise<CachedMediaEntry>;
  cancel: () => void;
}

export interface MediaBlobCacheOptions {
  maxEntries?: number;
  maxTotalBytes?: number;
  maxSingleEntryBytes?: number;
  maxConcurrency?: number;
  revokeObjectUrl?: (url: string) => void;
}

export class MediaLoadCancelledError extends Error {
  constructor(message = 'Media load cancelled') {
    super(message);
    this.name = 'MediaLoadCancelledError';
  }
}

export function makeMediaCacheKey(fileId: string, storagePath?: string | null): string {
  const cleanId = fileId.trim();
  const cleanPath = storagePath?.trim();
  return cleanPath ? `${cleanId}:${cleanPath}` : cleanId;
}

export function decodeDataUrlToBlob(
  dataUrl: string,
  resolveMime?: (rawMime: string) => string,
): { blob: Blob; mimeType: string; byteSize: number } | null {
  try {
    const commaIdx = dataUrl.indexOf(',');
    if (commaIdx < 0) return null;
    const header = dataUrl.slice(0, commaIdx);
    const body = dataUrl.slice(commaIdx + 1);
    const match = header.match(/:(.*?);/);
    const rawMime = match ? match[1] : 'application/octet-stream';
    const mimeType = resolveMime ? resolveMime(rawMime) : rawMime;
    const binary = atob(body);
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i += 1) {
      bytes[i] = binary.charCodeAt(i);
    }
    return {
      blob: new Blob([bytes], { type: mimeType }),
      mimeType,
      byteSize: bytes.byteLength,
    };
  } catch {
    return null;
  }
}

function defaultRevokeObjectUrl(url: string): void {
  try {
    if (typeof URL !== 'undefined' && typeof URL.revokeObjectURL === 'function') {
      URL.revokeObjectURL(url);
    }
  } catch {
    // Ignore revoke failures on non-browser test globals.
  }
}

interface SharedLoad {
  key: string;
  gen: number;
  waiters: number;
  started: boolean;
  loader: () => Promise<MediaCachePayload>;
  promise: Promise<CachedMediaEntry>;
  resolve: (entry: CachedMediaEntry) => void;
  reject: (err: unknown) => void;
}

export function createMediaBlobCache(options: MediaBlobCacheOptions = {}) {
  const maxEntries = Math.max(1, options.maxEntries ?? DEFAULT_MAX_ENTRIES);
  const maxTotalBytes = Math.max(1, options.maxTotalBytes ?? DEFAULT_MAX_TOTAL_BYTES);
  const maxSingleEntryBytes = Math.max(
    1,
    options.maxSingleEntryBytes ?? DEFAULT_MAX_SINGLE_ENTRY_BYTES,
  );
  const maxConcurrency = Math.max(1, options.maxConcurrency ?? DEFAULT_MAX_CONCURRENCY);
  const revokeObjectUrl = options.revokeObjectUrl ?? defaultRevokeObjectUrl;

  const cache = new Map<string, CachedMediaEntry>();
  const inFlight = new Map<string, SharedLoad>();
  const queue: SharedLoad[] = [];

  let totalBytes = 0;
  let activeCount = 0;
  let generation = 0;

  function safeRevoke(url: string | null | undefined): void {
    if (!url) return;
    revokeObjectUrl(url);
  }

  function peek(key: string): CachedMediaEntry | null {
    if (!key) return null;
    return cache.get(key) ?? null;
  }

  function get(key: string): CachedMediaEntry | null {
    if (!key) return null;
    const hit = cache.get(key);
    if (!hit) return null;
    // Promote to MRU position.
    cache.delete(key);
    cache.set(key, hit);
    return hit;
  }

  function evictIfNeeded(): void {
    while (cache.size > maxEntries || totalBytes > maxTotalBytes) {
      const oldestKey = cache.keys().next().value;
      if (oldestKey === undefined) break;
      const oldest = cache.get(oldestKey);
      cache.delete(oldestKey);
      if (oldest) {
        totalBytes = Math.max(0, totalBytes - oldest.byteSize);
        safeRevoke(oldest.url);
      }
    }
  }

  function set(key: string, payload: MediaCachePayload): CachedMediaEntry {
    const byteSize = Math.max(0, Math.floor(payload.byteSize));
    if (!key || byteSize > maxSingleEntryBytes) {
      return {
        url: payload.url,
        mimeType: payload.mimeType,
        byteSize,
        cached: false,
      };
    }

    const existing = cache.get(key);
    if (existing) {
      totalBytes = Math.max(0, totalBytes - existing.byteSize);
      cache.delete(key);
      if (existing.url !== payload.url) {
        safeRevoke(existing.url);
      }
    }

    const stored: CachedMediaEntry = {
      url: payload.url,
      mimeType: payload.mimeType,
      byteSize,
      cached: true,
    };
    cache.set(key, stored);
    totalBytes += byteSize;
    evictIfNeeded();
    return stored;
  }

  function evict(key: string): void {
    const entry = cache.get(key);
    if (!entry) return;
    cache.delete(key);
    totalBytes = Math.max(0, totalBytes - entry.byteSize);
    safeRevoke(entry.url);
  }

  function pump(): void {
    while (activeCount < maxConcurrency && queue.length > 0) {
      const task = queue.shift();
      if (!task) break;
      if (task.gen !== generation || task.waiters <= 0) {
        if (inFlight.get(task.key) === task) {
          inFlight.delete(task.key);
        }
        task.reject(new MediaLoadCancelledError());
        continue;
      }

      task.started = true;
      activeCount += 1;

      let loaderPromise: Promise<MediaCachePayload>;
      try {
        loaderPromise = Promise.resolve(task.loader());
      } catch (err) {
        loaderPromise = Promise.reject(err);
      }

      loaderPromise
        .then(
          (res) => {
            if (task.gen !== generation) {
              safeRevoke(res.url);
              task.reject(new MediaLoadCancelledError());
              return;
            }
            const stored = set(task.key, res);
            task.resolve(stored);
          },
          (err) => {
            task.reject(err);
          },
        )
        .finally(() => {
          if (inFlight.get(task.key) === task) {
            inFlight.delete(task.key);
          }
          activeCount = Math.max(0, activeCount - 1);
          pump();
        });
    }
  }

  function acquire(
    key: string,
    loader: () => Promise<MediaCachePayload>,
  ): MediaLoadHandle {
    const hit = get(key);
    if (hit) {
      return {
        promise: Promise.resolve(hit),
        cancel: () => {},
      };
    }

    let shared = inFlight.get(key);
    if (shared) {
      shared.waiters += 1;
    } else {
      let resolve!: (entry: CachedMediaEntry) => void;
      let reject!: (err: unknown) => void;
      const promise = new Promise<CachedMediaEntry>((res, rej) => {
        resolve = res;
        reject = rej;
      });
      // Prevent unhandled rejection warnings when canceled before a consumer awaits.
      promise.catch(() => {});

      shared = {
        key,
        gen: generation,
        waiters: 1,
        started: false,
        loader,
        promise,
        resolve,
        reject,
      };
      inFlight.set(key, shared);
      queue.push(shared);
      pump();
    }

    const boundTask = shared;
    let cancelledByCaller = false;
    const cancel = () => {
      if (cancelledByCaller) return;
      cancelledByCaller = true;
      boundTask.waiters = Math.max(0, boundTask.waiters - 1);
      if (boundTask.waiters === 0 && !boundTask.started) {
        const idx = queue.indexOf(boundTask);
        if (idx >= 0) queue.splice(idx, 1);
        if (inFlight.get(key) === boundTask) {
          inFlight.delete(key);
        }
        boundTask.reject(new MediaLoadCancelledError());
      }
    };

    const callerPromise = boundTask.promise.then((entry) => {
      if (cancelledByCaller) {
        throw new MediaLoadCancelledError();
      }
      return entry;
    });

    return { promise: callerPromise, cancel };
  }

  function clear(): void {
    generation += 1;
    const pending = queue.splice(0, queue.length);
    for (const task of pending) {
      if (inFlight.get(task.key) === task) {
        inFlight.delete(task.key);
      }
      task.reject(new MediaLoadCancelledError());
    }
    inFlight.clear();
    for (const entry of cache.values()) {
      safeRevoke(entry.url);
    }
    cache.clear();
    totalBytes = 0;
  }

  function stats() {
    return {
      entries: cache.size,
      totalBytes,
      activeLoads: activeCount,
      queuedLoads: queue.length,
    };
  }

  return {
    peek,
    get,
    set,
    evict,
    acquire,
    clear,
    stats,
  };
}

const defaultCache = createMediaBlobCache();

export const peekCachedMedia = defaultCache.peek;
export const getCachedMedia = defaultCache.get;
export const putCachedMedia = defaultCache.set;
export const evictMediaEntry = defaultCache.evict;
export const acquireMediaBlob = defaultCache.acquire;
export const clearMediaBlobCache = defaultCache.clear;
export const getMediaBlobCacheStats = defaultCache.stats;
