<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import { detectDomains } from '$lib/utils/domainDetector';
  import { linkGuardStore } from '$lib/stores/linkGuard';
  import { privacyToolsApi, type EmbedResult } from '$lib/api/tauri';
  import { richEmbedsEnabled } from '$lib/stores/richEmbeds';
  import { trustedDomainsStore } from '$lib/stores/trustedDomains';
  import { isKnownPlatform } from '$lib/utils/richEmbeds';
  import { isGifOrDirectMediaUrl } from '$lib/utils/mediaUrl';
  import { sharedEmbedCoordinator } from '$lib/utils/embedPreviewState';
  import VideoEmbedCard from './VideoEmbedCard.svelte';
  import SocialEmbedCard from './SocialEmbedCard.svelte';
  import AudioEmbedCard from './AudioEmbedCard.svelte';
  import Icon from '$lib/components/ui/Icon.svelte';
  import { parseYouTubeUrl } from '$lib/utils/youtube';

  let { content = '' }: { content?: string } = $props();

  interface Item {
    url: string;
    embed: EmbedResult | null;
    loading: boolean;
    unknown: boolean;
    error: boolean;
    attempted: boolean;
  }

  let items = $state<Item[]>([]);
  let lastContent = '';
  let alive = true;
  let contentSeq = 0;

  onDestroy(() => {
    alive = false;
  });

  const DIRECT = /\.(mp4|webm|mov|mp3|wav|ogg|gif)(\?|#|$)/i;

  function isInvite(url: string): boolean {
    try { const u = new URL(url); return u.hostname.endsWith('ttmadethat.shop') && u.pathname.startsWith('/invite/'); } catch { return false; }
  }

  function isKnown(url: string): boolean {
    if (DIRECT.test(url)) return true;
    return isKnownPlatform(url);
  }

  function level(url: string): string {
    return linkGuardStore.level(url);
  }

  function patch(url: string, fn: (item: Item) => Item): void {
    items = items.map((item) => (item.url === url ? fn(item) : item));
  }

  async function resolve(url: string, enrich = false, seq = contentSeq): Promise<void> {
    if (isGifOrDirectMediaUrl(url)) return;
    const current = untrack(() => items).find((item) => item.url === url);
    if (!current || current.loading || (current.embed && !enrich)) return;

    const cached = sharedEmbedCoordinator.getCached(url);
    if (cached.hit) {
      patch(url, (item) => ({
        ...item,
        embed: cached.embed ?? item.embed,
        unknown: false,
        error: false,
        loading: false,
        attempted: true,
      }));
      return;
    }

    patch(url, (item) => ({ ...item, loading: !item.embed, error: false, attempted: true }));
    try {
      const embed = await sharedEmbedCoordinator.resolve(url, (u) => privacyToolsApi.resolveEmbed(u));
      if (!alive || seq !== contentSeq) return;
      if (!embed) {
        // No usable metadata or timeout: hide spinner and remember negative attempt.
        patch(url, (item) => ({
          ...item,
          embed: item.embed,
          unknown: false,
          error: false,
          loading: false,
          attempted: true,
        }));
        return;
      }
      patch(url, (item) => ({
        ...item,
        embed,
        loading: false,
        unknown: false,
        error: false,
        attempted: true,
      }));
    } catch {
      if (!alive || seq !== contentSeq) return;
      patch(url, (item) => ({
        ...item,
        unknown: false,
        error: false,
        loading: false,
        attempted: true,
      }));
    }
  }

  $effect(() => {
    const text = content;
    const trustedRevision = $trustedDomainsStore;
    const enabled = $richEmbedsEnabled;
    void trustedRevision;
    if (text === lastContent) {
      // A domain may become trusted after initial render; read `items` untracked
      // so settling `loading: false` never re-triggers this effect in a loop.
      const snapshot = untrack(() => items);
      for (const item of snapshot) {
        if (!item.embed && !item.loading && !item.attempted && level(item.url) === 'safe') {
          void resolve(item.url, false, contentSeq);
        }
      }
      return;
    }
    lastContent = text;
    const mySeq = ++contentSeq;
    items = [];
    if (!enabled || !text) return;
    const urls: string[] = [];
    for (const domain of detectDomains(text)) {
      if (domain.suppressed || isGifOrDirectMediaUrl(domain.url) || isInvite(domain.url)) continue;
      if (!urls.includes(domain.url)) urls.push(domain.url);
      if (urls.length >= 2) break;
    }
    const next: Item[] = [];
    const pending: Array<{ url: string; enrich: boolean }> = [];
    for (const url of urls) {
      if (level(url) === 'dangerous') continue;
      const known = isKnown(url);
      const safe = level(url) === 'safe';
      const yt = parseYouTubeUrl(url);
      const fastEmbed: EmbedResult | null = yt
        ? {
            kind: 'youtube',
            url,
            title: 'YouTube videosu',
            author: 'YouTube',
            image: `https://i.ytimg.com/vi/${yt.videoId}/hqdefault.jpg`,
            videoId: yt.videoId,
            start: yt.start,
            embedUrl: `https://www.youtube-nocookie.com/embed/${yt.videoId}?autoplay=1&rel=0`,
            blocked: false,
            empty: false,
          }
        : null;
      const cached = !fastEmbed ? sharedEmbedCoordinator.getCached(url) : { hit: false as const };
      if (cached.hit) {
        next.push({
          url,
          embed: cached.embed,
          loading: false,
          unknown: false,
          error: false,
          attempted: true,
        });
      } else {
        next.push({
          url,
          embed: fastEmbed,
          loading: false,
          unknown: !known && !safe,
          error: false,
          attempted: false,
        });
        if (known || safe) pending.push({ url, enrich: Boolean(fastEmbed) });
      }
    }
    items = next;
    for (const { url, enrich } of pending) void resolve(url, enrich, mySeq);
  });
</script>

{#if $richEmbedsEnabled && items.length > 0}
  <div class="message-embeds">
    {#each items as item (item.url)}
      {#if item.embed}
        {#if item.embed.kind === 'youtube' || item.embed.kind === 'video' || item.embed.kind === 'twitch' || item.embed.kind === 'kick' || ((item.embed.kind === 'tiktok' || item.embed.kind === 'x' || item.embed.kind === 'reddit') && !!item.embed.videoUrl)}
          <VideoEmbedCard embed={item.embed} />
        {:else if item.embed.kind === 'spotify' || item.embed.kind === 'soundcloud' || item.embed.kind === 'audio'}
          <AudioEmbedCard embed={item.embed} />
        {:else}
          <SocialEmbedCard embed={item.embed} />
        {/if}
      {:else if item.loading}
        <div class="embed-pending"><span class="veil-spinner veil-spinner-sm"></span><span>Önizleme yükleniyor…</span></div>
      {:else if item.unknown}
        <button type="button" class="embed-load" onclick={() => void resolve(item.url)}>
          <Icon name="link" size={12} /> Önizlemeyi yükle
        </button>
      {/if}
    {/each}
  </div>
{/if}

<style>
  .message-embeds { display: flex; flex-direction: column; align-items: flex-start; gap: 2px; }
  .embed-pending { display: inline-flex; align-items: center; gap: 6px; margin-top: 7px; padding: 7px 9px; border: 1px solid #252b36; border-radius: 8px; background: #0f1218; color: #8b93a1; font-size: 10.5px; }
  .embed-load { display: inline-flex; align-items: center; gap: 5px; margin-top: 7px; padding: 5px 9px; border: 1px solid #2b3340; border-radius: 7px; background: #141a22; color: #9ca3af; font-size: 10.5px; cursor: pointer; }
  .embed-load:hover { color: #e5e7eb; border-color: #3b4555; }
</style>
