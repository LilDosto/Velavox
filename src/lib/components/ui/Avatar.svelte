<script lang="ts" module>
  import { avatarBlobCache } from '$lib/stores/imageBlobCache';

  export function cacheAvatar(hash: string, dataUrl: string): string {
    if (hash && dataUrl) {
      return avatarBlobCache.put(hash, dataUrl);
    }
    return dataUrl;
  }

  export function clearAvatarCache() {
    avatarBlobCache.clear();
  }
</script>

<script lang="ts">
  import { identityApi } from '$lib/api/tauri';
  import { getGiphyStillUrl, isAnimatedGifUrl } from '$lib/utils/giphy';

  let {
    name = 'veilanon',
    size = 'md',
    src = null,
    hash = null,
    presence = null,
    speaking = false,
    themeColor = null,
    animate = false,
  }: {
    name?: string;
    size?: 'sm' | 'md' | 'lg' | 'xl' | '2xl';
    src?: string | null | undefined;
    hash?: string | null | undefined;
    presence?: 'online' | 'away' | 'dnd' | 'offline' | 'invisible' | null | undefined;
    /** Konuşma halkası — tema vurgu renginde dış çerçeve (ses kanalları). */
    speaking?: boolean;
    /** Konuşma halkası rengi (rol rengi veya tema rengi). */
    themeColor?: string | null;
    /** GIF avatarı sürekli oynat; varsayılan yalnızca durağan kare + hover. */
    animate?: boolean;
  } = $props();

  const PUBLIC_AVATAR_BASE = 'https://api.80-253-246-50.sslip.io/storage/v1/object/public/avatars';
  const PUBLIC_FILES_AVATAR_BASE = 'https://api.80-253-246-50.sslip.io/storage/v1/object/public/files/avatars';
  let resolvedSrc = $state<string | null>(null);
  let resolveFailed = $state(false);
  let publicFallbackStage = $state<0 | 1 | 2>(0);
  let hoverAnimated = $state(false);

  const initials = $derived((name ?? 'veilanon').trim().slice(0, 2).toUpperCase() || 'V');
  const directSrc = $derived(
    src ||
    (hash && (hash.startsWith('http://') || hash.startsWith('https://') || hash.startsWith('data:'))
      ? hash
      : null)
  );
  const publicFallbackSrc = $derived.by(() => {
    if (!hash || typeof hash !== 'string') return null;
    const clean = hash.trim();
    if (!clean || /^(data:|https?:)/.test(clean)) return null;
    if (publicFallbackStage === 0) return `${PUBLIC_AVATAR_BASE}/${encodeURIComponent(clean)}`;
    if (publicFallbackStage === 1) return `${PUBLIC_FILES_AVATAR_BASE}/${encodeURIComponent(clean)}`;
    return null;
  });
  const imgSrc = $derived(resolvedSrc ?? directSrc ?? publicFallbackSrc);
  const isAnimated = $derived(!!imgSrc && isAnimatedGifUrl(imgSrc));
  const stillSrc = $derived(imgSrc ? getGiphyStillUrl(imgSrc) : null);
  const showAnimated = $derived(isAnimated && (animate || hoverAnimated));

  function handleImgError() {
    if (!resolvedSrc && !directSrc && publicFallbackStage === 0) {
      publicFallbackStage = 1;
      return;
    }
    publicFallbackStage = 2;
    resolveFailed = true;
  }

  // Avatar dosyaları IPC üzerinden data URL olarak yüklenir (yerel önbellek + Supabase).
  $effect(() => {
    void src;
    resolvedSrc = null;
    resolveFailed = false;
    publicFallbackStage = 0;
    hoverAnimated = false;
    if (!hash || typeof hash !== 'string' || !hash.trim()) {
      return;
    }
    const cleanHash = hash.trim();
    if (cleanHash.startsWith('http://') || cleanHash.startsWith('https://') || cleanHash.startsWith('data:')) {
      resolvedSrc = cleanHash;
      resolveFailed = false;
      return;
    }

    let leasedUrl: string | null = null;
    const releaseLease = () => {
      if (leasedUrl) {
        avatarBlobCache.release(leasedUrl);
        leasedUrl = null;
      }
    };

    const cached = avatarBlobCache.acquire(cleanHash);
    if (cached) {
      leasedUrl = cached;
      resolvedSrc = cached;
      resolveFailed = false;
      return releaseLease;
    }

    let cancelled = false;
    identityApi.getAvatar(cleanHash).then((dataUrl) => {
      if (!cancelled && dataUrl) {
        const resolved = cacheAvatar(cleanHash, dataUrl);
        avatarBlobCache.acquireUrl(resolved);
        leasedUrl = resolved;
        resolvedSrc = resolved;
        resolveFailed = false;
        publicFallbackStage = 0;
      }
    }).catch(() => {
      if (!cancelled) resolveFailed = true;
    });
    return () => {
      cancelled = true;
      releaseLease();
    };
  });

  const presenceLabel = $derived(
    presence === 'online'
      ? 'Çevrimiçi'
      : presence === 'away'
        ? 'Uzakta'
        : presence === 'dnd'
          ? 'Rahatsız etmeyin'
          : presence === 'offline'
            ? 'Çevrimdışı'
            : presence === 'invisible'
              ? 'Görünmez'
              : null
  );
</script>

<div
  class="veil-avatar veil-avatar-{size} {(imgSrc && !resolveFailed) ? '' : 'veil-avatar-fallback'}"
  class:has-presence={presence}
  class:speaking
  style={speaking && themeColor ? `--speaking-color: ${themeColor};` : ''}
  role="img"
  aria-label={name}
  onmouseenter={() => { if (isAnimated) hoverAnimated = true; }}
  onmouseleave={() => { hoverAnimated = false; }}
>
  <div class="veil-avatar-inner">
    {#if imgSrc && !resolveFailed}
      {#if showAnimated}
        <img class="veil-avatar-img" src={stillSrc} alt={name} loading="lazy" decoding="async" onerror={handleImgError} />
        <img class="veil-avatar-img veil-avatar-anim" src={imgSrc} alt="" aria-hidden="true" loading="lazy" decoding="async" />
      {:else}
        <img class="veil-avatar-img" src={stillSrc} alt={name} loading="lazy" decoding="async" onerror={handleImgError} />
      {/if}
    {:else}
      {initials}
    {/if}
  </div>
  {#if presence}
    <span class="veil-presence {presence}" aria-hidden="true"></span>
    <span class="veil-sr-only">{presenceLabel}</span>
  {/if}
</div>

<style>
  .veil-avatar-inner {
    width: 100%;
    height: 100%;
    border-radius: inherit;
    overflow: hidden;
    display: flex;
    align-items: center;
    justify-content: center;
    position: relative;
  }
  .veil-avatar-img {
    width: 100%;
    height: 100%;
    object-fit: cover;
    border-radius: inherit;
    display: block;
  }
  .veil-avatar-anim {
    position: absolute;
    inset: 0;
  }
  .veil-avatar.speaking {
    box-shadow: 0 0 0 2px #10b981;
  }
  .veil-sr-only {
    position: absolute;
    width: 1px;
    height: 1px;
    padding: 0;
    margin: -1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
    border: 0;
  }
</style>
