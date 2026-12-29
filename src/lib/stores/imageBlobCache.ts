/**
 * Reference-counted, byte-budgeted in-memory `blob:` LRU cache for avatars and
 * banners.
 *
 * Security & rendering invariants:
 * - Base64 `data:` URLs are decoded once into binary `Blob` object URLs so V8
 *   does not retain duplicate Base64 strings alongside decoded image bitmaps.
 * - An object URL is NEVER revoked while at least one mounted `<img>` holds a
 *   lease (`refs > 0`). Evicted, replaced, or cleared in-use entries move to
 *   `detachedPendingRevoke` and are revoked as soon as the final consumer calls
 *   `release(url)`.
 */
import { decodeDataUrlToBlob } from './mediaBlobCache';

export interface ImageBlobCacheOptions {
  maxEntries: number;
  maxTotalBytes: number;
  maxSingleEntryBytes?: number;
  createObjectUrl?: (blob: Blob) => string;
  revokeObjectUrl?: (url: string) => void;
}

interface CacheEntry {
  key: string;
  url: string;
  byteSize: number;
  isObjectUrl: boolean;
  refs: number;
}

interface DetachedEntry {
  url: string;
  refs: number;
}

function defaultCreateObjectUrl(blob: Blob): string {
  if (typeof URL !== 'undefined' && typeof URL.createObjectURL === 'function') {
    return URL.createObjectURL(blob);
  }
  throw new Error('URL.createObjectURL unavailable');
}

function defaultRevokeObjectUrl(url: string): void {
  try {
    if (typeof URL !== 'undefined' && typeof URL.revokeObjectURL === 'function') {
      URL.revokeObjectURL(url);
    }
  } catch {
    // Ignore revoke failures in non-browser test environments.
  }
}

export function createRefCountedImageCache(options: ImageBlobCacheOptions) {
  const maxEntries = Math.max(1, options.maxEntries);
  const maxTotalBytes = Math.max(1, options.maxTotalBytes);
  const maxSingleEntryBytes = Math.max(
    1,
    options.maxSingleEntryBytes ?? Math.max(1, Math.floor(maxTotalBytes / 2)),
  );
  const createObjectUrl = options.createObjectUrl ?? defaultCreateObjectUrl;
  const revokeObjectUrl = options.revokeObjectUrl ?? defaultRevokeObjectUrl;

  const cache = new Map<string, CacheEntry>();
  const urlToKey = new Map<string, string>();
  const detachedPendingRevoke = new Map<string, DetachedEntry>();
  let totalBytes = 0;

  function materialize(rawUrl: string): { url: string; byteSize: number; isObjectUrl: boolean } {
    if (rawUrl.startsWith('data:')) {
      const decoded = decodeDataUrlToBlob(rawUrl);
      if (decoded) {
        try {
          const objectUrl = createObjectUrl(decoded.blob);
          return { url: objectUrl, byteSize: decoded.byteSize, isObjectUrl: true };
        } catch {
          // Fallback to raw data URL if object URL creation is unavailable (e.g., SSR/tests).
          return { url: rawUrl, byteSize: rawUrl.length, isObjectUrl: false };
        }
      }
      return { url: rawUrl, byteSize: rawUrl.length, isObjectUrl: false };
    }
    return { url: rawUrl, byteSize: Math.max(64, rawUrl.length), isObjectUrl: false };
  }

  function retireEntry(entry: CacheEntry): void {
    totalBytes = Math.max(0, totalBytes - entry.byteSize);
    if (urlToKey.get(entry.url) === entry.key) {
      urlToKey.delete(entry.url);
    }
    if (!entry.isObjectUrl) return;
    if (entry.refs > 0) {
      detachedPendingRevoke.set(entry.url, { url: entry.url, refs: entry.refs });
    } else {
      revokeObjectUrl(entry.url);
    }
  }

  function evictIfNeeded(skipKey?: string): void {
    while (cache.size > maxEntries || totalBytes > maxTotalBytes) {
      let evicted = false;
      for (const [k, entry] of cache.entries()) {
        // Never revoke an image currently mounted in the DOM or just inserted by put().
        if (k === skipKey || entry.refs > 0) continue;
        cache.delete(k);
        retireEntry(entry);
        evicted = true;
        break;
      }
      // Every cached entry is actively mounted; wait until consumers release leases.
      if (!evicted) break;
    }
  }

  function put(rawKey: string, rawUrl: string): string {
    const key = rawKey.trim();
    if (!key || !rawUrl) return rawUrl;

    const existing = cache.get(key);
    const materialized = materialize(rawUrl);

    if (materialized.byteSize > maxSingleEntryBytes) {
      // Do not cache oversized entries, and do not hold onto an unreferenced oversized blob URL.
      // Return the raw URL directly if we converted a data: URL to avoid leaking an untracked blob URL.
      if (materialized.isObjectUrl) {
        revokeObjectUrl(materialized.url);
        return rawUrl;
      }
      return materialized.url;
    }

    if (existing) {
      cache.delete(key);
      if (existing.url !== materialized.url) {
        retireEntry(existing);
      } else {
        totalBytes = Math.max(0, totalBytes - existing.byteSize);
      }
    }

    const entry: CacheEntry = {
      key,
      url: materialized.url,
      byteSize: materialized.byteSize,
      isObjectUrl: materialized.isObjectUrl,
      refs: existing && existing.url === materialized.url ? existing.refs : 0,
    };
    cache.set(key, entry);
    urlToKey.set(entry.url, key);
    totalBytes += entry.byteSize;
    evictIfNeeded(key);
    return entry.url;
  }

  function peek(rawKey: string): string | undefined {
    const key = rawKey.trim();
    if (!key) return undefined;
    const hit = cache.get(key);
    if (!hit) return undefined;
    cache.delete(key);
    cache.set(key, hit);
    return hit.url;
  }

  function acquire(rawKey: string): string | undefined {
    const key = rawKey.trim();
    if (!key) return undefined;
    const hit = cache.get(key);
    if (!hit) return undefined;
    cache.delete(key);
    cache.set(key, hit);
    hit.refs += 1;
    return hit.url;
  }

  function acquireUrl(url: string): void {
    if (!url) return;
    const key = urlToKey.get(url);
    if (key) {
      const hit = cache.get(key);
      if (hit && hit.url === url) {
        hit.refs += 1;
        return;
      }
    }
    const detached = detachedPendingRevoke.get(url);
    if (detached) {
      detached.refs += 1;
    }
  }

  function release(url: string | null | undefined): void {
    if (!url) return;
    const key = urlToKey.get(url);
    if (key) {
      const hit = cache.get(key);
      if (hit && hit.url === url) {
        hit.refs = Math.max(0, hit.refs - 1);
        if (hit.refs === 0) {
          evictIfNeeded();
        }
        return;
      }
    }
    const detached = detachedPendingRevoke.get(url);
    if (detached) {
      detached.refs = Math.max(0, detached.refs - 1);
      if (detached.refs === 0) {
        detachedPendingRevoke.delete(url);
        revokeObjectUrl(detached.url);
      }
    }
  }

  function remove(rawKey: string): void {
    const key = rawKey.trim();
    if (!key) return;
    const entry = cache.get(key);
    if (!entry) return;
    cache.delete(key);
    retireEntry(entry);
  }

  function clear(): void {
    for (const entry of cache.values()) {
      retireEntry(entry);
    }
    cache.clear();
    urlToKey.clear();
    totalBytes = 0;
  }

  function stats() {
    return {
      entries: cache.size,
      totalBytes,
      pendingRevokes: detachedPendingRevoke.size,
    };
  }

  return {
    put,
    peek,
    acquire,
    acquireUrl,
    release,
    remove,
    clear,
    stats,
  };
}

export const AVATAR_MAX_ENTRIES = 128;
export const AVATAR_MAX_TOTAL_BYTES = 8 * 1024 * 1024;
export const BANNER_MAX_ENTRIES = 32;
export const BANNER_MAX_TOTAL_BYTES = 12 * 1024 * 1024;

export const avatarBlobCache = createRefCountedImageCache({
  maxEntries: AVATAR_MAX_ENTRIES,
  maxTotalBytes: AVATAR_MAX_TOTAL_BYTES,
  maxSingleEntryBytes: 2 * 1024 * 1024,
});

export const bannerBlobCache = createRefCountedImageCache({
  maxEntries: BANNER_MAX_ENTRIES,
  maxTotalBytes: BANNER_MAX_TOTAL_BYTES,
  maxSingleEntryBytes: 4 * 1024 * 1024,
});
