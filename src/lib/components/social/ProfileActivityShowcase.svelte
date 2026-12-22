<script module lang="ts">
  import type { ActivitySummary } from '$lib/api/tauri';

  /** History is independent from a live presence session. */
  export function hasActivityContent(value: ActivitySummary | null): boolean {
    return Boolean(
      value &&
        (value.recentGames?.length ||
          value.topGames?.length ||
          value.recentTracks?.length ||
          value.topTracks?.length),
    );
  }
</script>

<script lang="ts">
  import ActivityCover from './ActivityCover.svelte';
  import Icon from '$lib/components/ui/Icon.svelte';

  let { summary }: { summary: ActivitySummary | null } = $props();
  let selectedTab = $state<'games' | 'music'>('games');
  // Shared sub-filter: switching Oyun/Müzik keeps "recent" or "top".
  let filter = $state<'recent' | 'top'>('recent');

  function formatMinutes(minutes: number): string {
    if (!minutes || minutes < 1) return '1 dk’dan az';
    if (minutes < 60) return `${minutes} dk`;
    const hours = Math.floor(minutes / 60);
    const rest = minutes % 60;
    return rest > 0 ? `${hours}s ${rest}dk` : `${hours}s`;
  }

  function formatTrackTime(seconds: number): string {
    if (!seconds) return '';
    return new Date(seconds * 1000).toLocaleDateString('tr-TR', { day: 'numeric', month: 'short' });
  }

  const hasGames = $derived((summary?.recentGames?.length ?? 0) > 0 || (summary?.topGames?.length ?? 0) > 0);
  const hasMusic = $derived((summary?.recentTracks?.length ?? 0) > 0 || (summary?.topTracks?.length ?? 0) > 0);
  const hasTopGames = $derived((summary?.topGames?.length ?? 0) > 0);
  const hasTopTracks = $derived((summary?.topTracks?.length ?? 0) > 0);

  const activeTab = $derived(
    !hasGames && hasMusic ? 'music' : !hasMusic && hasGames ? 'games' : selectedTab,
  );
  const topAvailable = $derived(activeTab === 'games' ? hasTopGames : hasTopTracks);
  const effectiveFilter = $derived(filter === 'top' && !topAvailable ? 'recent' : filter);
</script>

{#if hasActivityContent(summary)}
  <section class="activity-showcase" aria-label="Oyun ve müzik aktivitesi">
    <div class="activity-tabs" role="tablist" aria-label="Aktivite türü">
      <button type="button" class="activity-tab" class:active={activeTab === 'games'} disabled={!hasGames} onclick={() => (selectedTab = 'games')}>
        <Icon name="gamepad" size={14} /><span>Oyun</span>
      </button>
      <button type="button" class="activity-tab" class:active={activeTab === 'music'} disabled={!hasMusic} onclick={() => (selectedTab = 'music')}>
        <Icon name="music" size={14} /><span>Müzik</span>
      </button>
    </div>

    <div class="activity-subtabs" role="tablist" aria-label="Liste filtresi">
      <button type="button" class="activity-subtab" class:active={effectiveFilter === 'recent'} onclick={() => (filter = 'recent')}>
        {activeTab === 'games' ? 'Son Oynananlar' : 'Son Dinlenenler'}
      </button>
      <button type="button" class="activity-subtab" class:active={effectiveFilter === 'top'} disabled={!topAvailable} onclick={() => (filter = 'top')}>
        {activeTab === 'games' ? 'En Çok Oynananlar' : 'En Çok Dinlenenler'}
      </button>
    </div>

    {#if activeTab === 'games'}
      <div class="activity-grid">
        {#each (effectiveFilter === 'top' ? summary?.topGames ?? [] : summary?.recentGames ?? []).slice(0, 3) as game, index (game.name)}
          <div class="game-card">
            {#if effectiveFilter === 'top'}<span class="rank-badge">#{index + 1}</span>{/if}
            <div class="game-poster"><ActivityCover url={game.coverUrl} name={game.name} kind="game" /></div>
            <div class="game-name" title={game.name}>{game.name}</div>
            <div class="game-time">{formatMinutes(game.totalMinutes)}</div>
          </div>
        {/each}
      </div>
    {:else}
      <div class="track-list">
        {#each (effectiveFilter === 'top' ? summary?.topTracks ?? [] : summary?.recentTracks ?? []).slice(0, 3) as track, index (track.title + '|' + track.artist)}
          <div class="track-row">
            {#if effectiveFilter === 'top'}<span class="track-rank">#{index + 1}</span>{/if}
            <div class="track-cover"><ActivityCover url={track.artUrl} name={track.title} kind="music" /></div>
            <div class="track-meta">
              <div class="track-title" title={track.title}>{track.title}</div>
              <div class="track-artist" title={track.artist}>{track.artist}</div>
            </div>
            <span class="track-aside">{effectiveFilter === 'top' ? `${track.playCount}x` : formatTrackTime(track.playedAt)}</span>
          </div>
        {/each}
      </div>
    {/if}
  </section>
{/if}

<style>
  .activity-showcase { margin-top: 12px; display: flex; flex-direction: column; gap: 10px; color: inherit; }
  .activity-tabs {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 4px;
    padding: 4px;
    border-radius: 12px;
    border: 1px solid color-mix(in srgb, currentColor 12%, transparent);
    background: color-mix(in srgb, currentColor 7%, transparent);
    backdrop-filter: blur(10px);
  }
  .activity-tab {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 6px;
    height: 30px;
    border: 0;
    border-radius: 8px;
    background: transparent;
    color: color-mix(in srgb, currentColor 70%, transparent);
    font-size: 13px;
    font-weight: 600;
    letter-spacing: -.01em;
    cursor: pointer;
    transition: background .15s ease, color .15s ease;
  }
  .activity-tab:hover:not(:disabled) { color: currentColor; background: color-mix(in srgb, currentColor 7%, transparent); }
  .activity-tab.active { background: color-mix(in srgb, currentColor 14%, transparent); color: inherit; box-shadow: 0 1px 3px rgba(0, 0, 0, .25); }
  .activity-tab:disabled { opacity: .35; cursor: not-allowed; }
  .activity-grid { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 12px; align-items: start; }
  .game-card { position: relative; min-width: 0; }
  .game-poster {
    border-radius: 12px;
    overflow: hidden;
    box-shadow: 0 0 0 1px rgba(255, 255, 255, .10), 0 4px 14px rgba(0, 0, 0, .35);
    transition: transform .18s ease, box-shadow .18s ease;
  }
  .game-card:hover .game-poster { transform: scale(1.02); box-shadow: 0 8px 22px rgba(0, 0, 0, .45); }
  .game-name {
    margin-top: 7px;
    font-size: 13px;
    font-weight: 600;
    line-height: 1.3;
    color: inherit;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .game-time { margin-top: 2px; font-size: 11.5px; font-weight: 500; color: color-mix(in srgb, currentColor 65%, transparent); font-variant-numeric: tabular-nums; }
  .rank-badge {
    position: absolute;
    top: 7px;
    left: 7px;
    z-index: 2;
    min-width: 20px;
    height: 20px;
    padding: 0 5px;
    border-radius: 6px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    background: color-mix(in srgb, currentColor 22%, transparent);
    border: 1px solid color-mix(in srgb, currentColor 22%, transparent);
    color: inherit;
    font-size: 10px;
    font-weight: 700;
    backdrop-filter: blur(6px);
  }
  .track-list { display: flex; flex-direction: column; gap: 6px; }
  .track-row {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 8px;
    border-radius: 12px;
    border: 1px solid color-mix(in srgb, currentColor 10%, transparent);
    background: color-mix(in srgb, currentColor 6%, transparent);
    transition: background .15s ease;
  }
  .track-row:hover { background: color-mix(in srgb, currentColor 10%, transparent); }
  .track-cover { width: 40px; height: 40px; flex-shrink: 0; }
  .track-cover :global(.activity-cover) { width: 40px; height: 40px; border-radius: 8px; }
  .track-meta { min-width: 0; flex: 1; }
  .track-title {
    font-size: 13px;
    font-weight: 600;
    color: inherit;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .track-artist {
    margin-top: 1px;
    font-size: 11.5px;
    color: color-mix(in srgb, currentColor 65%, transparent);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .activity-grid { grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 12px; }
  .activity-subtabs { display: flex; align-items: center; gap: 4px; padding: 0 2px; margin-top: -2px; flex-wrap: nowrap; }
  .activity-subtab {
    border: 0; background: transparent; color: color-mix(in srgb, currentColor 62%, transparent);
    font-size: 11.5px; font-weight: 500; padding: 3px 8px; border-radius: 7px; cursor: pointer;
    white-space: nowrap; transition: background .15s ease, color .15s ease;
  }
  .activity-subtab.active { background: color-mix(in srgb, currentColor 12%, transparent); color: inherit; font-weight: 600; }
  .activity-subtab:disabled { opacity: .35; cursor: not-allowed; }
  .track-rank { flex-shrink: 0; min-width: 22px; font-size: 11px; font-weight: 700; color: color-mix(in srgb, currentColor 70%, transparent); }
  .track-aside { flex-shrink: 0; font-size: 10.5px; font-weight: 600; color: color-mix(in srgb, currentColor 72%, transparent); font-variant-numeric: tabular-nums; }
</style>