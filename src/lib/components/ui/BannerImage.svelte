<script lang="ts" module>
  // Public bucket origin. Banners are public by design, so this URL is a
  // synchronous, dependency-free render path beside the IPC/local cache.
  const bannerMemoryCache = new Map<string, string>();
  const failedPublicHashes = new Set<string>();
  const MAX_BANNER_CACHE = 128;

  export function cacheBanner(hash: string, dataUrl: string) {
    if (hash && dataUrl) {
      const key = hash.trim();
      if (bannerMemoryCache.has(key)) bannerMemoryCache.delete(key);
      while (bannerMemoryCache.size >= MAX_BANNER_CACHE) {
        const oldest = bannerMemoryCache.keys().next().value;
        if (oldest === undefined) break;
        bannerMemoryCache.delete(oldest);
      }
      bannerMemoryCache.set(key, dataUrl);
    }
  }

  export function removeBannerCache(hash: string | null | undefined) {
    if (hash) {
      const key = hash.trim();
      bannerMemoryCache.delete(key);
      failedPublicHashes.delete(key);
    }
  }

  export function clearBannerCache() {
    bannerMemoryCache.clear();
    failedPublicHashes.clear();
  }
</script>

<script lang="ts">
  import { identityApi } from '$lib/api/tauri';
  import { invoke } from '@tauri-apps/api/core';
  import { getGiphyStillUrl, isAnimatedGifUrl } from '$lib/utils/giphy';
  import {
    isDirectBannerUrl,
    normalizeBannerHash,
    resolveBannerErrorRecovery,
    resolveBannerSource,
    type BannerResolverDeps,
  } from '$lib/utils/bannerResolver';

  let {
    hash = null,
    alt = '',
    class: className = '',
    animate = false,
  }: {
    hash?: string | null;
    alt?: string;
    class?: string;
    /** GIF bannerı sürekli oynat; varsayılan yalnızca durağan kare + hover. */
    animate?: boolean;
  } = $props();

  let resolvedSrc = $state<string | null>(null);
  // Only the current <img> failed to decode; the banner hash and last good
  // image are kept so a transient error can never erase the banner.
  let imgBroken = $state(false);
  let lastGoodSrc = $state<string | null>(null);
  let decodeRetried = $state(false);
  // Non-reactive tracker so reading/updating `lastHash` inside `$effect` never
  // turns `$effect` into a self-retriggering loop that cancels in-flight loads.
  let lastHash: string | null = null;
  let loadedForCurrentHash = false;
  let hoverAnimated = $state(false);

  const stillSrc = $derived(resolvedSrc ? getGiphyStillUrl(resolvedSrc) : null);
  const isAnimated = $derived(!!resolvedSrc && isAnimatedGifUrl(resolvedSrc));
  // Render strictly from resolved memory/IPC cache (or explicit fallback on failure)
  // so the <img> does not swap src twice or loop on a broken public URL.
  const baseSrc = $derived(animate ? resolvedSrc : stillSrc);
  const displaySrc = $derived(imgBroken && lastGoodSrc ? lastGoodSrc : baseSrc);
  const showHoverAnimated = $derived(!animate && isAnimated && hoverAnimated && !!resolvedSrc && resolvedSrc !== displaySrc);

  const bannerResolverDeps: BannerResolverDeps = {
    getCached: (key) => bannerMemoryCache.get(key),
    setCached: cacheBanner,
    deleteCached: (key) => bannerMemoryCache.delete(key),
    isPublicFailed: (key) => failedPublicHashes.has(key),
    markPublicFailed: (key) => failedPublicHashes.add(key),
    getAvatar: (key, refresh) => identityApi.getAvatar(key, refresh),
    getPublicUrl: (key) => invoke<string>('banner_public_url', { hash: key }),
  };

  function handleImgError() {
    const errorHash = lastHash;
    const failedSrc = resolvedSrc;
    if (!errorHash) {
      imgBroken = true;
      return;
    }
    const wasRetried = decodeRetried;
    decodeRetried = true;
    loadedForCurrentHash = false;
    void resolveBannerErrorRecovery(
      errorHash,
      failedSrc,
      wasRetried,
      bannerResolverDeps,
      () => lastHash === errorHash
    ).then((recovered) => {
      if (lastHash !== errorHash) return;
      if (recovered) {
        resolvedSrc = recovered.src;
        imgBroken = false;
      } else {
        imgBroken = true;
      }
    });
  }

  $effect(() => {
    const cleanHash = normalizeBannerHash(hash);
    if (cleanHash === lastHash) {
      return;
    }
    lastHash = cleanHash;
    imgBroken = false;
    decodeRetried = false;
    hoverAnimated = false;
    loadedForCurrentHash = false;
    lastGoodSrc = null;

    if (!cleanHash) {
      resolvedSrc = null;
      return;
    }

    if (isDirectBannerUrl(cleanHash)) {
      resolvedSrc = cleanHash;
      return;
    }

    const cached = bannerMemoryCache.get(cleanHash);
    if (cached) {
      resolvedSrc = cached;
      return;
    }

    resolvedSrc = null;
    const handle = resolveBannerSource(cleanHash, bannerResolverDeps, {
      onSrc(src) {
        if (lastHash !== cleanHash) return;
        resolvedSrc = src;
        imgBroken = false;
      },
      onBroken() {
        if (lastHash !== cleanHash) return;
        imgBroken = true;
      },
      hasLoaded: () => loadedForCurrentHash,
      isBroken: () => imgBroken,
    });
    return () => handle.cancel();
  });
</script>

<div
  class="veil-banner-wrapper {className}"
  role="presentation"
  onmouseenter={() => { if (isAnimated) hoverAnimated = true; }}
  onmouseleave={() => { hoverAnimated = false; }}
>
  <div class="veil-banner-fallback" aria-hidden="true"></div>
  {#if displaySrc}
    <img
      src={displaySrc}
      {alt}
      loading="eager"
      class="veil-banner-img loaded"
      onload={() => {
        if (!imgBroken) {
          loadedForCurrentHash = true;
          lastGoodSrc = displaySrc;
        }
      }}
      onerror={handleImgError}
    />
    {#if showHoverAnimated}
      <img
        src={resolvedSrc}
        alt=""
        aria-hidden="true"
        loading="eager"
        class="veil-banner-img veil-banner-anim loaded"
      />
    {/if}
  {/if}
  <div class="veil-banner-gradient" aria-hidden="true"></div>
</div>

<style>
  .veil-banner-wrapper {
    width: 100%;
    height: 100%;
    min-height: 100px;
    position: relative;
    overflow: hidden;
    display: block;
    background-color: var(--veil-bg-surface, #1e1f22);
  }
  .veil-banner-wrapper:global(.veil-channel-banner) {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    min-height: 0;
    max-height: none;
    aspect-ratio: auto;
    padding: 0;
    margin: 0;
  }
  .veil-banner-fallback {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    background:
      radial-gradient(120% 160% at 15% 0%, var(--veil-brand-subtle, rgba(88, 101, 242, 0.15)), transparent 55%),
      linear-gradient(160deg, var(--veil-bg-surface, #2b2d31), var(--veil-bg-void, #111214));
    z-index: var(--z-base);
  }
  .veil-banner-wrapper img {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    max-width: none;
    max-height: none;
    object-fit: cover;
    object-position: center center;
    display: block;
    opacity: 1;
    z-index: var(--z-base);
    transition: opacity 0.2s ease;
  }
  .veil-banner-wrapper img.veil-banner-anim {
    position: absolute;
    inset: 0;
    z-index: calc(var(--z-base) + 1);
  }
  .veil-banner-gradient {
    position: absolute;
    inset: 0;
    z-index: var(--z-base);
    pointer-events: none;
    background: linear-gradient(to top, rgba(20, 24, 31, 0.8), transparent);
  }
  .veil-banner-wrapper:global(.veil-channel-banner) .veil-banner-gradient {
    display: none;
  }
</style>
