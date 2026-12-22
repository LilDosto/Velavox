/**
 * Shared module-level cache & in-flight deduplication for rich link embeds.
 *
 * - Caches both positive embeds (15 min TTL) and negative/empty/failed lookups (5 min TTL)
 *   so un-previewable links (e.g. login-gated Google Drive folders) never re-enter a
 *   loading spinner loop.
 * - Cleans up `inflight` promises and `setTimeout` handles deterministically in `finally`.
 */
import type { EmbedResult } from '$lib/api/tauri';

export const EMBED_POSITIVE_TTL_MS = 15 * 60 * 1000;
export const EMBED_NEGATIVE_TTL_MS = 5 * 60 * 1000;
export const EMBED_CLIENT_TIMEOUT_MS = 6_000;
const MAX_CACHE_ENTRIES = 400;

interface CacheEntry {
  at: number;
  embed: EmbedResult | null;
  negative: boolean;
}

export class EmbedPreviewCoordinator {
  private readonly cache = new Map<string, CacheEntry>();
  private readonly inflight = new Map<string, Promise<EmbedResult | null>>();

  getCached(url: string, now = Date.now()): { hit: true; embed: EmbedResult | null } | { hit: false } {
    const entry = this.cache.get(url);
    if (!entry) return { hit: false };
    const ttl = entry.negative ? EMBED_NEGATIVE_TTL_MS : EMBED_POSITIVE_TTL_MS;
    if (now - entry.at >= ttl) {
      this.cache.delete(url);
      return { hit: false };
    }
    return { hit: true, embed: entry.embed };
  }

  setCached(url: string, embed: EmbedResult | null, now = Date.now()): void {
    if (this.cache.size >= MAX_CACHE_ENTRIES && !this.cache.has(url)) {
      const oldest = this.cache.keys().next().value;
      if (oldest !== undefined) this.cache.delete(oldest);
    }
    const negative = !embed || Boolean(embed.blocked) || Boolean(embed.empty);
    this.cache.set(url, {
      at: now,
      embed: negative ? null : embed,
      negative,
    });
  }

  hasInflight(url: string): boolean {
    return this.inflight.has(url);
  }

  clear(): void {
    this.cache.clear();
    this.inflight.clear();
  }

  async resolve(
    url: string,
    fetcher: (targetUrl: string) => Promise<EmbedResult>,
    timeoutMs = EMBED_CLIENT_TIMEOUT_MS,
  ): Promise<EmbedResult | null> {
    const cached = this.getCached(url);
    if (cached.hit) return cached.embed;

    let pending = this.inflight.get(url);
    if (!pending) {
      pending = (async () => {
        let timer: ReturnType<typeof setTimeout> | null = null;
        try {
          const timeoutPromise = new Promise<never>((_, reject) => {
            timer = setTimeout(() => reject(new Error('embed timeout')), timeoutMs);
          });
          const res = await Promise.race([fetcher(url), timeoutPromise]);
          const usable = res && !res.blocked && !res.empty ? res : null;
          this.setCached(url, usable);
          return usable;
        } catch {
          this.setCached(url, null);
          return null;
        } finally {
          if (timer !== null) {
            clearTimeout(timer);
            timer = null;
          }
          this.inflight.delete(url);
        }
      })();
      this.inflight.set(url, pending);
    }

    return pending;
  }
}

export const sharedEmbedCoordinator = new EmbedPreviewCoordinator();
