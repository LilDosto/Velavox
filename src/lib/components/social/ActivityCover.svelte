<script lang="ts">
  import Icon from '$lib/components/ui/Icon.svelte';
  import { coverCandidates } from '$lib/utils/coverCandidates';

  let { url = null, name = '', kind = 'game' }: { url?: string | null; name?: string; kind?: 'game' | 'music' } = $props();
  let candidateIndex = $state(0);
  let failed = $state(false);
  let isLandscape = $state(false);

  const candidates = $derived(coverCandidates(url, name, kind));
  const shownUrl = $derived(candidates[candidateIndex] ?? null);
  const letter = $derived((name.trim()[0] ?? '?').toUpperCase());

  // Re-active reset: a changed cover/name/kind must retry the full candidate list.
  $effect(() => {
    candidates;
    candidateIndex = 0;
    failed = false;
    isLandscape = false;
  });

  function onLoad(event: Event) {
    const img = event.currentTarget as HTMLImageElement;
    isLandscape = img.naturalHeight > 0 && img.naturalWidth / img.naturalHeight > 1.25;
  }

  function advance() {
    if (candidateIndex < candidates.length - 1) {
      candidateIndex += 1;
      isLandscape = false;
    } else {
      failed = true;
    }
  }
</script>

<div class="activity-cover" class:music={kind === 'music'} class:game={kind === 'game'} aria-hidden="true">
  {#if shownUrl && !failed}
    {#if isLandscape}
      <img class="activity-cover-backdrop" src={shownUrl} alt="" aria-hidden="true" />
      <img class="activity-cover-landscape" src={shownUrl} alt="" loading="lazy" onload={onLoad} onerror={advance} />
    {:else}
      <img src={shownUrl} alt="" loading="lazy" onload={onLoad} onerror={advance} />
    {/if}
  {:else}
    <span class="activity-fallback">
      {#if kind === 'music'}<Icon name="music" size={18} />{:else}<span>{letter}</span>{/if}
    </span>
  {/if}
</div>

<style>
  .activity-cover {
    position: relative;
    aspect-ratio: 1 / 1;
    width: 100%;
    overflow: hidden;
    border-radius: 9px;
    border: 1px solid var(--veil-border-subtle);
    background: var(--veil-bg-surface);
    display: flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
  }
  .activity-cover.game { aspect-ratio: 2 / 3; }
  .activity-cover img {
    width: 100%;
    height: 100%;
    object-fit: cover;
    object-position: center;
    display: block;
  }
  .activity-cover img.activity-cover-backdrop {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    object-fit: cover;
    filter: blur(14px) brightness(0.45);
    transform: scale(1.2);
  }
  .activity-cover img.activity-cover-landscape {
    position: relative;
    z-index: 1;
    width: 100%;
    height: 100%;
    object-fit: contain;
    object-position: center;
    display: block;
  }
  .activity-fallback {
    width: 100%;
    height: 100%;
    display: flex;
    align-items: center;
    justify-content: center;
    color: var(--veil-text-muted);
    font-size: 17px;
    font-weight: 700;
    background: var(--veil-bg-overlay);
  }
</style>
