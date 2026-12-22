export const PUBLIC_BANNER_BASE =
  'https://api.80-253-246-50.sslip.io/storage/v1/object/public/banners';

export type BannerSourceKind = 'direct' | 'cache' | 'ipc' | 'public';

export interface BannerResolverDeps {
  getCached: (hash: string) => string | undefined;
  setCached: (hash: string, dataUrl: string) => void;
  deleteCached: (hash: string) => void;
  isPublicFailed: (hash: string) => boolean;
  markPublicFailed: (hash: string) => void;
  getAvatar: (hash: string, refresh: boolean) => Promise<string | null | undefined>;
  getPublicUrl: (hash: string) => Promise<string | null | undefined>;
  publicFallbackDelayMs?: number;
}

export interface BannerResolverCallbacks {
  onSrc: (src: string, kind: BannerSourceKind) => void;
  onBroken: () => void;
  hasLoaded: () => boolean;
  isBroken: () => boolean;
}

export function normalizeBannerHash(hash: unknown): string | null {
  if (typeof hash !== 'string') return null;
  const trimmed = hash.trim();
  return trimmed.length > 0 ? trimmed : null;
}

export function isDirectBannerUrl(cleanHash: string): boolean {
  return /^(data:|https?:\/\/)/i.test(cleanHash);
}

export function buildPublicBannerUrl(cleanHash: string): string {
  const clean = cleanHash.trim().replace(/^[/\\]+/, '');
  if (!clean || clean.includes('..') || isDirectBannerUrl(clean)) {
    return '';
  }
  const encodedPath = clean.split('/').map(encodeURIComponent).join('/');
  return `${PUBLIC_BANNER_BASE}/${encodedPath}`;
}

async function resolvePublicBannerUrl(
  cleanHash: string,
  deps: Pick<BannerResolverDeps, 'isPublicFailed' | 'getPublicUrl'>
): Promise<string | null> {
  if (deps.isPublicFailed(cleanHash)) return null;
  try {
    const ipcUrl = await deps.getPublicUrl(cleanHash);
    if (typeof ipcUrl === 'string' && ipcUrl.trim().length > 0) {
      return ipcUrl.trim();
    }
  } catch {
    // Transient IPC error must not poison `failedPublicHashes` or hide public fallback.
  }
  const direct = buildPublicBannerUrl(cleanHash);
  return direct || null;
}

/**
 * Resolves a banner hash or URL cleanly without double-swapping `<img>.src` once
 * a source has finished decoding (`hasLoaded() === true`).
 */
export function resolveBannerSource(
  cleanHash: string,
  deps: BannerResolverDeps,
  callbacks: BannerResolverCallbacks
): { cancel(): void } {
  if (isDirectBannerUrl(cleanHash)) {
    callbacks.onSrc(cleanHash, 'direct');
    return { cancel() {} };
  }

  const cached = deps.getCached(cleanHash);
  if (cached) {
    callbacks.onSrc(cached, 'cache');
    return { cancel() {} };
  }

  let cancelled = false;
  let settledSrc = false;
  const fallbackDelay = deps.publicFallbackDelayMs ?? 400;

  const deliver = (src: string, kind: BannerSourceKind) => {
    if (cancelled) return;
    if (callbacks.hasLoaded() && !callbacks.isBroken() && settledSrc) {
      return;
    }
    settledSrc = true;
    callbacks.onSrc(src, kind);
  };

  const tryPublicFallback = async (markBrokenIfMissing: boolean): Promise<boolean> => {
    if (cancelled) return false;
    const publicUrl = await resolvePublicBannerUrl(cleanHash, deps);
    if (cancelled) return false;
    if (publicUrl) {
      deliver(publicUrl, 'public');
      return true;
    }
    if (markBrokenIfMissing) {
      callbacks.onBroken();
    }
    return false;
  };

  const retryIpcFresh = async (): Promise<boolean> => {
    try {
      const retried = await deps.getAvatar(cleanHash, true);
      if (cancelled) return false;
      if (typeof retried === 'string' && retried.trim().length > 0) {
        deps.setCached(cleanHash, retried);
        deliver(retried, 'ipc');
        return true;
      }
    } catch {
      // Handled below via onBroken.
    }
    return false;
  };

  const fallbackTimer = setTimeout(() => {
    if (!cancelled && !settledSrc && !deps.isPublicFailed(cleanHash)) {
      void tryPublicFallback(false);
    }
  }, fallbackDelay);

  deps
    .getAvatar(cleanHash, false)
    .then(async (dataUrl) => {
      clearTimeout(fallbackTimer);
      if (cancelled) return;
      if (typeof dataUrl === 'string' && dataUrl.trim().length > 0) {
        deps.setCached(cleanHash, dataUrl);
        deliver(dataUrl, 'ipc');
        return;
      }
      if (await tryPublicFallback(false)) return;
      if (!(await retryIpcFresh()) && !cancelled) {
        callbacks.onBroken();
      }
    })
    .catch(async () => {
      clearTimeout(fallbackTimer);
      if (cancelled) return;
      if (await tryPublicFallback(false)) return;
      if (!(await retryIpcFresh()) && !cancelled) {
        callbacks.onBroken();
      }
    });

  return {
    cancel() {
      cancelled = true;
      clearTimeout(fallbackTimer);
    },
  };
}

/**
 * Handles `<img>` decode/network failures without looping: marks public hashes failed
 * only after `<img>` actually failed on an http(s) URL, then recovers via fresh IPC or public URL.
 */
export async function resolveBannerErrorRecovery(
  cleanHash: string,
  failedSrc: string | null,
  alreadyRetried: boolean,
  deps: Pick<
    BannerResolverDeps,
    'deleteCached' | 'isPublicFailed' | 'markPublicFailed' | 'setCached' | 'getAvatar' | 'getPublicUrl'
  >,
  isCurrent: () => boolean
): Promise<{ src: string; kind: 'ipc' | 'public' } | null> {
  if (failedSrc && /^https?:\/\//i.test(failedSrc)) {
    deps.markPublicFailed(cleanHash);
  }
  if (alreadyRetried || isDirectBannerUrl(cleanHash)) {
    return null;
  }
  deps.deleteCached(cleanHash);
  try {
    const dataUrl = await deps.getAvatar(cleanHash, true);
    if (!isCurrent()) return null;
    if (typeof dataUrl === 'string' && dataUrl.trim().length > 0) {
      deps.setCached(cleanHash, dataUrl);
      return { src: dataUrl, kind: 'ipc' };
    }
  } catch {
    if (!isCurrent()) return null;
  }
  const publicUrl = await resolvePublicBannerUrl(cleanHash, deps);
  if (!isCurrent()) return null;
  if (publicUrl) {
    return { src: publicUrl, kind: 'public' };
  }
  return null;
}
