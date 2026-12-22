<script lang="ts">
  import type { EmbedResult } from '$lib/api/tauri';
  import { linkGuardStore } from '$lib/stores/linkGuard';
  import Icon from '$lib/components/ui/Icon.svelte';

  let { embed }: { embed: EmbedResult } = $props();
  let imageFailed = $state(false);
  let hidden = $state(false);

  function open() {
    void linkGuardStore.request(embed.url);
  }
</script>

{#if !embed.empty}
  {#if !hidden}
  <div class="social-card" role="link" tabindex="0" onclick={open} onkeydown={(e) => { if (e.key === 'Enter') open(); }}>
    {#if embed.image && !imageFailed}
      <img class="social-image" src={embed.image} alt="" loading="lazy" onerror={() => (imageFailed = true)} />
    {/if}
    <div class="social-body">
      <div class="social-head">
        {#if embed.siteName}<span class="social-site">{embed.siteName}</span>{/if}
        {#if embed.badge}<span class="social-badge">{embed.badge}</span>{/if}
      </div>
      <div class="social-title">{embed.title || 'Bağlantı önizlemesi'}</div>
      {#if embed.description}<p class="social-desc">{embed.description}</p>{/if}
      {#if embed.author}<div class="social-author">{embed.author}</div>{/if}
    </div>
    <span class="social-open" aria-hidden="true"><Icon name="external-link" size={13} /></span>
    <button type="button" class="social-hide" aria-label="Kartı gizle" onclick={(e) => { e.stopPropagation(); hidden = true; }}><Icon name="x" size={11} /></button>
  </div>
  {/if}
{/if}

<style>
  .social-card { position: relative; width: min(440px, 100%); margin-top: 7px; display: flex; gap: 10px; padding: 9px; border: 1px solid #252b36; border-radius: 10px; background: #0f1218; color: #e5e7eb; cursor: pointer; overflow: hidden; }
  .social-card:hover { border-color: #3a4352; background: #121722; }
  .social-image { width: 82px; height: 82px; border-radius: 7px; object-fit: cover; flex-shrink: 0; background: #05070a; }
  .social-body { min-width: 0; flex: 1; }
  .social-head { display: flex; align-items: center; gap: 6px; min-height: 14px; }
  .social-site { font-size: 9.5px; font-weight: 700; letter-spacing: .04em; text-transform: uppercase; color: #8b93a1; }
  .social-badge { font-size: 9.5px; font-weight: 700; color: #fbbf24; }
  .social-title { margin-top: 3px; font-size: 12px; font-weight: 600; line-height: 1.3; overflow: hidden; display: -webkit-box; -webkit-line-clamp: 2; line-clamp: 2; -webkit-box-orient: vertical; }
  .social-desc { margin: 3px 0 0; font-size: 10.5px; line-height: 1.35; color: #9aa3af; overflow: hidden; display: -webkit-box; -webkit-line-clamp: 2; line-clamp: 2; -webkit-box-orient: vertical; }
  .social-author { margin-top: 3px; font-size: 10px; color: #8b93a1; }
  .social-open { position: absolute; right: 8px; bottom: 8px; color: #6b7280; }
  .social-hide { position: absolute; top: 4px; right: 4px; width: 19px; height: 19px; border: 0; border-radius: 5px; background: transparent; color: #6b7280; display: inline-flex; align-items: center; justify-content: center; cursor: pointer; opacity: 0; }
  .social-card:hover .social-hide { opacity: 1; }
</style>

