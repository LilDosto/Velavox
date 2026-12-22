import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import {
  PUBLIC_BANNER_BASE,
  buildPublicBannerUrl,
  isDirectBannerUrl,
  normalizeBannerHash,
  resolveBannerErrorRecovery,
  resolveBannerSource,
  type BannerResolverDeps,
} from './bannerResolver';

function createDeps(overrides: Partial<BannerResolverDeps> = {}) {
  const cache = new Map<string, string>();
  const failedPublic = new Set<string>();

  const deps: BannerResolverDeps = {
    getCached: (h) => cache.get(h),
    setCached: (h, dataUrl) => cache.set(h, dataUrl),
    deleteCached: (h) => {
      cache.delete(h);
    },
    isPublicFailed: (h) => failedPublic.has(h),
    markPublicFailed: (h) => {
      failedPublic.add(h);
    },
    getAvatar: vi.fn(async () => 'data:image/png;base64,Zm9v'),
    getPublicUrl: vi.fn(async (h) => `${PUBLIC_BANNER_BASE}/${h}`),
    publicFallbackDelayMs: 400,
    ...overrides,
  };

  return { deps, cache, failedPublic };
}

describe('bannerResolver', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('normalizes hashes and serves direct URLs synchronously without IPC', () => {
    expect(normalizeBannerHash(null)).toBeNull();
    expect(normalizeBannerHash('   ')).toBeNull();
    expect(normalizeBannerHash('  banner-1.webp  ')).toBe('banner-1.webp');
    expect(isDirectBannerUrl('https://cdn.example.com/b.png')).toBe(true);
    expect(isDirectBannerUrl('data:image/png;base64,abc')).toBe(true);
    expect(isDirectBannerUrl('local-123.png')).toBe(false);

    const { deps } = createDeps();
    const onSrc = vi.fn();
    resolveBannerSource('https://media.giphy.com/media/1/giphy.gif', deps, {
      onSrc,
      onBroken: vi.fn(),
      hasLoaded: () => false,
      isBroken: () => false,
    });

    expect(onSrc).toHaveBeenCalledWith('https://media.giphy.com/media/1/giphy.gif', 'direct');
    expect(deps.getAvatar).not.toHaveBeenCalled();
  });

  it('uses memory cache synchronously before any IPC or timer runs', () => {
    const { deps, cache } = createDeps();
    cache.set('local-abc.webp', 'data:image/webp;base64,cached');
    const onSrc = vi.fn();

    resolveBannerSource('local-abc.webp', deps, {
      onSrc,
      onBroken: vi.fn(),
      hasLoaded: () => false,
      isBroken: () => false,
    });

    expect(onSrc).toHaveBeenCalledWith('data:image/webp;base64,cached', 'cache');
    expect(deps.getAvatar).not.toHaveBeenCalled();
  });

  it('resolves and caches when getAvatar succeeds', async () => {
    const { deps, cache } = createDeps({
      getAvatar: vi.fn(async () => 'data:image/png;base64,okdata'),
    });
    const onSrc = vi.fn();
    const onBroken = vi.fn();

    resolveBannerSource('local-1.png', deps, {
      onSrc,
      onBroken,
      hasLoaded: () => false,
      isBroken: () => false,
    });

    await vi.runAllTicks();
    await Promise.resolve();

    expect(onSrc).toHaveBeenCalledWith('data:image/png;base64,okdata', 'ipc');
    expect(cache.get('local-1.png')).toBe('data:image/png;base64,okdata');
    expect(onBroken).not.toHaveBeenCalled();
  });

  it('falls back to public banner URL when getAvatar returns null or rejects without poisoning failedPublicHashes', async () => {
    // Case 1: getAvatar returns null
    const case1 = createDeps({
      getAvatar: vi.fn(async () => null),
    });
    const onSrc1 = vi.fn();
    resolveBannerSource('local-null.png', case1.deps, {
      onSrc: onSrc1,
      onBroken: vi.fn(),
      hasLoaded: () => false,
      isBroken: () => false,
    });
    await vi.runAllTimersAsync();
    expect(onSrc1).toHaveBeenCalledWith(`${PUBLIC_BANNER_BASE}/local-null.png`, 'public');
    expect(case1.failedPublic.has('local-null.png')).toBe(false);

    // Case 2: getAvatar rejects AND banner_public_url IPC rejects -> buildPublicBannerUrl fallback
    const case2 = createDeps({
      getAvatar: vi.fn(async () => {
        throw new Error('Avatar not found');
      }),
      getPublicUrl: vi.fn(async () => {
        throw new Error('Not configured');
      }),
    });
    const onSrc2 = vi.fn();
    resolveBannerSource('local-err.png', case2.deps, {
      onSrc: onSrc2,
      onBroken: vi.fn(),
      hasLoaded: () => false,
      isBroken: () => false,
    });
    await vi.runAllTimersAsync();
    expect(onSrc2).toHaveBeenCalledWith(buildPublicBannerUrl('local-err.png'), 'public');
    expect(case2.failedPublic.has('local-err.png')).toBe(false);
  });

  it('does not swap img src twice if public URL already loaded cleanly before slow getAvatar resolves', async () => {
    let resolveSlowIpc!: (val: string) => void;
    const { deps, cache } = createDeps({
      getAvatar: vi.fn(
        () =>
          new Promise<string>((resolve) => {
            resolveSlowIpc = resolve;
          })
      ),
      publicFallbackDelayMs: 400,
    });

    let loaded = false;
    const delivered: Array<{ src: string; kind: string }> = [];

    resolveBannerSource('local-slow.png', deps, {
      onSrc(src, kind) {
        delivered.push({ src, kind });
        if (kind === 'public') loaded = true;
      },
      onBroken: vi.fn(),
      hasLoaded: () => loaded,
      isBroken: () => false,
    });

    await vi.advanceTimersByTimeAsync(410);
    expect(delivered).toEqual([{ src: `${PUBLIC_BANNER_BASE}/local-slow.png`, kind: 'public' }]);

    resolveSlowIpc('data:image/png;base64,slowdata');
    await Promise.resolve();
    await Promise.resolve();

    // Still only 1 src assignment — cached for next render without causing a second decode flicker.
    expect(delivered).toHaveLength(1);
    expect(cache.get('local-slow.png')).toBe('data:image/png;base64,slowdata');
  });

  it('marks public hash failed only when an http(s) URL actually fails in <img> and falls back to fresh IPC', async () => {
    const { deps, failedPublic } = createDeps({
      getAvatar: vi.fn(async () => 'data:image/jpeg;base64,recovered'),
    });

    const recovered = await resolveBannerErrorRecovery(
      'local-recover.jpg',
      `${PUBLIC_BANNER_BASE}/local-recover.jpg`,
      false,
      deps,
      () => true
    );

    expect(failedPublic.has('local-recover.jpg')).toBe(true);
    expect(deps.getAvatar).toHaveBeenCalledWith('local-recover.jpg', true);
    expect(recovered).toEqual({ src: 'data:image/jpeg;base64,recovered', kind: 'ipc' });
  });
});
