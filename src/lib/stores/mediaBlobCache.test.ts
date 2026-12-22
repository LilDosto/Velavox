import { describe, expect, it } from 'vitest';
import {
  createMediaBlobCache,
  makeMediaCacheKey,
  MediaLoadCancelledError,
} from './mediaBlobCache';

function deferred<T>() {
  let resolve!: (val: T) => void;
  let reject!: (err: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe('mediaBlobCache', () => {
  it('promotes touched entries in LRU order and revokes evicted URLs on count overflow', () => {
    const revoked: string[] = [];
    const cache = createMediaBlobCache({
      maxEntries: 2,
      maxTotalBytes: 1024 * 1024,
      revokeObjectUrl: (url) => revoked.push(url),
    });

    cache.set('k1', { url: 'blob:1', mimeType: 'image/png', byteSize: 100 });
    cache.set('k2', { url: 'blob:2', mimeType: 'image/png', byteSize: 100 });
    // Touch k1 so k2 becomes the least recently used entry.
    expect(cache.get('k1')?.url).toBe('blob:1');

    cache.set('k3', { url: 'blob:3', mimeType: 'image/png', byteSize: 100 });

    expect(cache.peek('k1')?.url).toBe('blob:1');
    expect(cache.peek('k2')).toBeNull();
    expect(cache.peek('k3')?.url).toBe('blob:3');
    expect(revoked).toEqual(['blob:2']);
  });

  it('evicts oldest entries when byte budget is exceeded and skips oversized single entries', () => {
    const revoked: string[] = [];
    const cache = createMediaBlobCache({
      maxEntries: 10,
      maxTotalBytes: 250,
      maxSingleEntryBytes: 200,
      revokeObjectUrl: (url) => revoked.push(url),
    });

    cache.set('a', { url: 'blob:a', mimeType: 'image/jpeg', byteSize: 120 });
    cache.set('b', { url: 'blob:b', mimeType: 'image/jpeg', byteSize: 120 });
    // Adding c (120 bytes -> 360 > 250) must evict both a and b? Actually 360-120=240 <= 250, so only a is evicted!
    cache.set('c', { url: 'blob:c', mimeType: 'image/jpeg', byteSize: 120 });
    expect(revoked).toEqual(['blob:a']);
    expect(cache.stats().totalBytes).toBe(240);

    // Oversized > 200 bytes must bypass cache without evicting b or c.
    const oversized = cache.set('huge', {
      url: 'blob:huge',
      mimeType: 'video/mp4',
      byteSize: 201,
    });
    expect(oversized.cached).toBe(false);
    expect(cache.peek('huge')).toBeNull();
    expect(cache.peek('b')?.url).toBe('blob:b');
    expect(cache.peek('c')?.url).toBe('blob:c');
    expect(revoked).toEqual(['blob:a']);
  });

  it('deduplicates concurrent acquires for the same key and respects maxConcurrency=4', async () => {
    const revoked: string[] = [];
    const cache = createMediaBlobCache({
      maxEntries: 20,
      maxTotalBytes: 10 * 1024 * 1024,
      maxConcurrency: 4,
      revokeObjectUrl: (url) => revoked.push(url),
    });

    // Dedup check on same key
    let callsForSameKey = 0;
    const sharedDef = deferred<{ url: string; mimeType: string; byteSize: number }>();
    const h1 = cache.acquire(makeMediaCacheKey('f1', 'files/c/1.bin'), () => {
      callsForSameKey += 1;
      return sharedDef.promise;
    });
    const h2 = cache.acquire(makeMediaCacheKey('f1', 'files/c/1.bin'), () => {
      callsForSameKey += 1;
      return sharedDef.promise;
    });
    expect(callsForSameKey).toBe(1);
    sharedDef.resolve({ url: 'blob:f1', mimeType: 'image/webp', byteSize: 64 });
    const [r1, r2] = await Promise.all([h1.promise, h2.promise]);
    expect(r1.url).toBe('blob:f1');
    expect(r2.url).toBe('blob:f1');

    // Concurrency limiter (max 4 active across 8 queued keys + cancellation of queued task)
    let activeNow = 0;
    let peakActive = 0;
    const gates: Array<{ id: number; def: ReturnType<typeof deferred<{ url: string; mimeType: string; byteSize: number }>> }> = [];
    const handles: ReturnType<typeof cache.acquire>[] = [];

    for (let i = 0; i < 8; i += 1) {
      const def = deferred<{ url: string; mimeType: string; byteSize: number }>();
      gates.push({ id: i, def });
      const handle = cache.acquire(`batch-${i}`, async () => {
        activeNow += 1;
        peakActive = Math.max(peakActive, activeNow);
        try {
          return await def.promise;
        } finally {
          activeNow -= 1;
        }
      });
      handles.push(handle);
    }

    await Promise.resolve();
    expect(cache.stats().activeLoads).toBe(4);
    expect(cache.stats().queuedLoads).toBe(4);
    expect(peakActive).toBe(4);

    // Cancel a still-queued handle (#7) before any active load finishes.
    handles[7].cancel();
    await expect(handles[7].promise).rejects.toBeInstanceOf(MediaLoadCancelledError);
    expect(cache.stats().queuedLoads).toBe(3);

    for (let i = 0; i < 7; i += 1) {
      gates[i].def.resolve({ url: `blob:batch-${i}`, mimeType: 'image/png', byteSize: 10 });
    }
    await Promise.all(handles.slice(0, 7).map((h) => h.promise));
    expect(peakActive).toBe(4);
    expect(cache.stats().activeLoads).toBe(0);
    expect(cache.stats().entries).toBe(8); // f1 + batch-0..6
  });

  it('revokes all cached URLs and discards in-flight results on clear()', async () => {
    const revoked: string[] = [];
    const cache = createMediaBlobCache({
      revokeObjectUrl: (url) => revoked.push(url),
    });

    cache.set('saved', { url: 'blob:saved', mimeType: 'image/png', byteSize: 50 });
    const inFlightDef = deferred<{ url: string; mimeType: string; byteSize: number }>();
    const pendingHandle = cache.acquire('in-flight', () => inFlightDef.promise);

    cache.clear();
    expect(cache.stats().entries).toBe(0);
    expect(cache.stats().totalBytes).toBe(0);
    expect(revoked).toEqual(['blob:saved']);

    // Resolving an IPC call after clear() must revoke the orphaned blob URL and reject.
    inFlightDef.resolve({ url: 'blob:late', mimeType: 'image/png', byteSize: 50 });
    await expect(pendingHandle.promise).rejects.toBeInstanceOf(MediaLoadCancelledError);
    expect(cache.peek('in-flight')).toBeNull();
    expect(revoked).toEqual(['blob:saved', 'blob:late']);
  });
});
