<script lang="ts">
  import type { EmbedResult } from '$lib/api/tauri';
  import { activeYouTubeVideo } from '$lib/stores/activeYoutube';
  import Icon from '$lib/components/ui/Icon.svelte';

  let { embed }: { embed: EmbedResult } = $props();
  let playing = $state(false);
  let hidden = $state(false);
  const key = $derived(`audio:${embed.url}`);
  const active = $derived($activeYouTubeVideo);

  $effect(() => {
    if (active !== null && active !== key) playing = false;
  });

  function toggle() {
    if (!playing) activeYouTubeVideo.set(key);
    playing = !playing;
  }
</script>

{#if !embed.empty}
  {#if !hidden}
  <div class="audio-card">
    {#if embed.image}<img src={embed.image} alt="" loading="lazy" />{/if}
    <div class="audio-info">
      <div class="audio-title">{embed.title || 'Ses'}</div>
      {#if embed.author}<div class="audio-author">{embed.author}</div>{/if}
      {#if embed.audioUrl && playing}
        <!-- svelte-ignore a11y_media_has_caption -->
        <audio src={embed.audioUrl} controls autoplay style="width:100%;margin-top:6px"></audio>
      {/if}
    </div>
    {#if embed.audioUrl}
      <button type="button" class="audio-toggle" onclick={toggle} aria-label={playing ? 'Durdur' : 'Çal'}>
        <Icon name={playing ? 'pause' : 'play'} size={15} />
      </button>
    {:else if embed.embedUrl}
      <button type="button" class="audio-toggle" onclick={() => (playing = !playing)} aria-label="Oynatıcı">
        <Icon name={playing ? 'pause' : 'play'} size={15} />
      </button>
    {/if}
    <button type="button" class="audio-hide" aria-label="Kartı gizle" onclick={() => (hidden = true)}><Icon name="x" size={11} /></button>
    {#if playing && embed.embedUrl && !embed.audioUrl}
      <iframe class="audio-embed" src={embed.embedUrl} title={embed.title} sandbox="allow-scripts allow-same-origin allow-presentation" referrerpolicy="strict-origin-when-cross-origin" allow="autoplay; encrypted-media" loading="lazy"></iframe>
    {/if}
  </div>
  {/if}
{/if}

<style>
  .audio-card { position: relative; width: min(440px, 100%); margin-top: 7px; display: flex; align-items: center; gap: 9px; padding: 9px; border: 1px solid #252b36; border-radius: 10px; background: #0f1218; color: #e5e7eb; overflow: hidden; flex-wrap: wrap; }
  .audio-card img { width: 48px; height: 48px; border-radius: 6px; object-fit: cover; flex-shrink: 0; }
  .audio-info { flex: 1; min-width: 0; }
  .audio-title { font-size: 12px; font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .audio-author { font-size: 10.5px; color: #8b93a1; margin-top: 2px; }
  .audio-toggle { width: 30px; height: 30px; border-radius: 999px; border: 1px solid #374151; background: #1f2937; color: #e5e7eb; display: inline-flex; align-items: center; justify-content: center; cursor: pointer; }
  .audio-embed { width: 100%; height: 80px; border: 0; border-radius: 7px; background: #05070a; }
  .audio-hide { position: absolute; top: 4px; right: 4px; width: 19px; height: 19px; border: 0; border-radius: 5px; background: transparent; color: #6b7280; display: inline-flex; align-items: center; justify-content: center; cursor: pointer; opacity: 0; }
  .audio-card:hover .audio-hide { opacity: 1; }
</style>
