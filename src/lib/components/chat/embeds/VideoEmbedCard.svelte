<script lang="ts">
  import { invoke } from '@tauri-apps/api/core';
  import type { EmbedResult, YouTubeStreamResult } from '$lib/api/tauri';
  import { activeYouTubeVideo } from '$lib/stores/activeYoutube';
  import Icon from '$lib/components/ui/Icon.svelte';
  import { tick } from 'svelte';

  let { embed }: { embed: EmbedResult } = $props();
  let playing = $state(false);
  let loading = $state(false);
  let stream = $state<YouTubeStreamResult | null>(null);
  let videoEl = $state<HTMLVideoElement | null>(null);
  let failed = $state(false);
  const key = $derived(`embed:${embed.url}`);
  const active = $derived($activeYouTubeVideo);

  $effect(() => {
    if (active !== null && active !== key && playing) close();
  });

  async function play() {
    if (loading) return;
    loading = true;
    failed = false;
    activeYouTubeVideo.set(key);
    try {
      if (embed.kind === 'youtube' && embed.videoId) {
        stream = await invoke<YouTubeStreamResult>('resolve_youtube_stream', {
          videoId: embed.videoId,
        });
      }
      playing = true;
      await tick();
      if (videoEl && embed.start > 0) videoEl.currentTime = embed.start;
    } catch {
      failed = true;
      playing = false;
    } finally {
      loading = false;
    }
  }

  function close() {
    if (videoEl) {
      videoEl.pause();
      videoEl.removeAttribute('src');
      videoEl.load();
    }
    playing = false;
    if ($activeYouTubeVideo === key) activeYouTubeVideo.set(null);
  }
</script>

{#if !embed.empty}
  <div class="embed-card">
    {#if playing}
      <div class="embed-stage">
        {#if embed.kind === 'youtube' && stream?.mode === 'embed'}
          <iframe src={stream.embedUrl} title={embed.title} sandbox="allow-scripts allow-same-origin allow-presentation" referrerpolicy="strict-origin-when-cross-origin" allow="autoplay; encrypted-media; picture-in-picture; fullscreen" allowfullscreen></iframe>
        {:else if embed.videoUrl || (embed.kind === 'youtube' && stream?.streamUrl)}
          <!-- svelte-ignore a11y_media_has_caption -->
          <video
            bind:this={videoEl}
            src={embed.kind === 'youtube' ? stream?.streamUrl ?? undefined : embed.videoUrl ?? undefined}
            controls
            autoplay
            playsinline
            preload="metadata"
            onerror={() => { failed = true; }}
          ></video>
        {:else if embed.embedUrl}
          <iframe src={embed.embedUrl} title={embed.title} sandbox="allow-scripts allow-same-origin allow-presentation" referrerpolicy="strict-origin-when-cross-origin" allow="autoplay; encrypted-media; fullscreen" allowfullscreen></iframe>
        {:else}
          <div class="embed-failed">Oynatıcı açılamadı.</div>
        {/if}
        <button type="button" class="embed-close" title="Kapat" aria-label="Kapat" onclick={close}><Icon name="x" size={12} /></button>
      </div>
    {:else}
      <button type="button" class="embed-cover" onclick={play} aria-label="Oynat">
        {#if embed.image}<img src={embed.image} alt="" loading="lazy" />{/if}
        <span class="embed-play"><Icon name="play" size={18} /></span>
        {#if loading}<span class="embed-loading"><span class="veil-spinner veil-spinner-sm"></span></span>{/if}
      </button>
    {/if}
    <div class="embed-meta">
      <div class="embed-title" title={embed.title}>{embed.title || embed.siteName || 'Medya'}</div>
      {#if embed.author}<div class="embed-author">{embed.author}</div>{/if}
      {#if failed}<div class="embed-error">Oynatıcı yüklenemedi.</div>{/if}
    </div>
  </div>
{/if}

<style>
  .embed-card { width: min(440px, 100%); margin-top: 7px; border: 1px solid #252b36; border-radius: 10px; background: #0f1218; overflow: hidden; color: #e5e7eb; }
  .embed-cover { position: relative; display: block; width: 100%; aspect-ratio: 16 / 9; padding: 0; border: 0; background: #05070a; cursor: pointer; overflow: hidden; }
  .embed-cover img { width: 100%; height: 100%; object-fit: cover; display: block; opacity: .9; }
  .embed-play { position: absolute; inset: 0; margin: auto; width: 44px; height: 44px; border-radius: 999px; display: inline-flex; align-items: center; justify-content: center; background: rgba(220, 38, 38, .92); color: #fff; }
  .embed-loading { position: absolute; inset: 0; display: flex; align-items: center; justify-content: center; background: rgba(0,0,0,.35); }
  .embed-stage { position: relative; background: #000; aspect-ratio: 16 / 9; }
  .embed-stage video, .embed-stage iframe { width: 100%; height: 100%; display: block; border: 0; background: #000; }
  .embed-close { position: absolute; top: 6px; right: 6px; width: 23px; height: 23px; border: 1px solid rgba(255,255,255,.18); border-radius: 6px; background: rgba(0,0,0,.55); color: #fff; display: inline-flex; align-items: center; justify-content: center; cursor: pointer; }
  .embed-meta { padding: 7px 9px 8px; min-width: 0; }
  .embed-title { font-size: 12px; font-weight: 600; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .embed-author { margin-top: 2px; font-size: 10.5px; color: #8b93a1; }
  .embed-error, .embed-failed { padding: 9px; font-size: 11px; color: #f59e0b; }
</style>
