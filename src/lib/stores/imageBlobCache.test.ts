import { describe, expect, it } from 'vitest';
import { createRefCountedImageCache } from './imageBlobCache';

const ONE_PIXEL_PNG =
  'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==';

function makeMockCache(opts: { maxEntries: number; maxTotalBytes: number }) {
  let seq = 0;
  const revoked: string[] = [];
  const cache = createRefCountedImageCache({
    maxEntries: opts.maxEntries,
    maxTotalBytes: opts.maxTotalBytes,
    maxSingleEntryBytes: opts.maxTotalBytes,
    createObjectUrl: () => `blob:mock-${++seq}`,
    revokeObjectUrl: (url) => revoked.push(url),
  });
  return { cache, revoked };
}

describe('imageBlobCache', () => {
  it('converts data URLs into blob URLs and protects leased entries from eviction', () => {
    const { cache, revoked } = makeMockCache({
      maxEntries: 2,
      maxTotalBytes: 1024 * 1024,
    });

    const u1 = cache.put('k1', ONE_PIXEL_PNG);
    const u2 = cache.put('k2', ONE_PIXEL_PNG);
    expect(u1).toBe('blob:mock-1');
    expect(u2).toBe('blob:mock-2');

    // Pin k1 as mounted in DOM.
    expect(cache.acquire('k1')).toBe('blob:mock-1');

    // Adding k3 must skip leased k1 and evict unreferenced k2 instead.
    cache.put('k3', ONE_PIXEL_PNG);
    expect(cache.peek('k1')).toBe('blob:mock-1');
    expect(cache.peek('k2')).toBeUndefined();
    expect(cache.peek('k3')).toBe('blob:mock-3');
    expect(revoked).toEqual(['blob:mock-2']);

    // Releasing k1 keeps it cached while within budget.
    cache.release(u1);
    expect(revoked).toEqual(['blob:mock-2']);
  });

  it('defers revoke on remove() and clear() until the last DOM consumer releases its lease', () => {
    const { cache, revoked } = makeMockCache({
      maxEntries: 10,
      maxTotalBytes: 1024 * 1024,
    });

    const u1 = cache.put('avatar-1', ONE_PIXEL_PNG);
    expect(cache.acquire('avatar-1')).toBe(u1);
    expect(cache.acquire('avatar-1')).toBe(u1); // 2 mounted consumers

    cache.remove('avatar-1');
    expect(revoked).toEqual([]);
    expect(cache.stats().pendingRevokes).toBe(1);

    cache.release(u1);
    expect(revoked).toEqual([]);
    expect(cache.stats().pendingRevokes).toBe(1);

    cache.release(u1);
    expect(revoked).toEqual([u1]);
    expect(cache.stats().pendingRevokes).toBe(0);

    // clear() also defers revoke while leased.
    const u2 = cache.put('avatar-2', ONE_PIXEL_PNG);
    cache.acquire('avatar-2');
    cache.clear();
    expect(cache.stats().entries).toBe(0);
    expect(revoked).toEqual([u1]);

    cache.release(u2);
    expect(revoked).toEqual([u1, u2]);
    expect(cache.stats().pendingRevokes).toBe(0);
  });

  it('evicts oldest unreferenced entries when byte budget is exceeded and after release', () => {
    const { cache, revoked } = makeMockCache({
      maxEntries: 10,
      maxTotalBytes: 150, // ONE_PIXEL_PNG is 70 bytes -> fits 2 entries (140 <= 150)
    });

    const u1 = cache.put('a', ONE_PIXEL_PNG);
    const u2 = cache.put('b', ONE_PIXEL_PNG);
    expect(cache.stats().totalBytes).toBe(140);

    // Pin both a and b so inserting c cannot evict yet.
    cache.acquire('a');
    cache.acquire('b');
    const u3 = cache.put('c', ONE_PIXEL_PNG);
    expect(revoked).toEqual([]);
    expect(cache.stats().entries).toBe(3);

    // Releasing a immediately triggers budget eviction of the now-unreferenced entry.
    cache.release(u1);
    expect(revoked).toEqual([u1]);
    expect(cache.stats().entries).toBe(2);
    expect(cache.peek('b')).toBe(u2);
    expect(cache.peek('c')).toBe(u3);
  });
});
